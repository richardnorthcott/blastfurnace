// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Agents asking for secrets (feature `agents.secret_requests`) end to end:
//! a real server, people, a node and the stand-in agent of `tests_acp`.

use crate::acp::run::{work, Outcome};
use crate::acp::{AcpConfig, AgentConfig};
use crate::secrets::desk::{sweep, Desk};
use crate::tests::{client, err, http, ok, start_server};
use crate::tests_acp::{floor_run, node_run, register, result_body, start, until};
use crate::Client;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Has what JSON, URLs and shells escape.
const VALUE: &str = "zq7/Kp+4 \"Wm9=xR2&vT\\8nLc";

struct World {
    url: String,
    sd: tempfile::TempDir,
    dir: tempfile::TempDir,
    aiko: Client,
    ken: Client,
    node: Client,
    space: String,
    repo: PathBuf,
    cfg: AcpConfig,
}

/// Ken is the server's first account, so its admin, and an admin of the
/// space; Aiko asks the agents, and only she may answer.
fn world() -> World {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let ken = client(&dir, "ken");
    let aiko = client(&dir, "aiko");
    let node = client(&dir, "builder");
    register(&ken, &url, "ken", false);
    register(&aiko, &url, "aiko", false);
    register(&node, &url, "builder", true);
    let space = ok(
        &ken,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("aiko", "member"), ("builder", "agent")] {
        ok(
            &ken,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    let repo = dir.path().join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "stand-in".into(),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: [
                "--exact",
                "tests_acp::acp_stand_in_agent",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ]
            .map(String::from)
            .to_vec(),
            vars: [("ACP_STAND_IN".to_string(), "1".to_string())]
                .into_iter()
                .collect(),
            handles: vec!["builder".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.repos.insert(space.clone(), repo.clone());
    cfg.resolve().unwrap();
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Build Mac", "runners": cfg.runners()}),
    );
    ok(&aiko, json!({"action": "sync"}));
    World {
        url,
        sd,
        dir,
        aiko,
        ken,
        node,
        space,
        repo,
        cfg,
    }
}

impl World {
    /// The node works on `run` in a thread, as its worker does.
    fn work(&self, run: &str) -> std::thread::JoinHandle<Outcome> {
        let row = node_run(&self.node, run);
        let (cfg, dir) = (self.cfg.clone(), self.dir.path().join("builder"));
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work(&node, &row, &cfg.agents[0].clone(), &cfg).unwrap()
        })
    }

    /// The one request waiting for Aiko.
    fn asked(&self) -> Value {
        let mut out = Value::Null;
        until("the request", || {
            let all = ok(
                &self.aiko,
                json!({"action": "secret_requests", "state": "pending"}),
            );
            out = all[0].clone();
            ok(&self.aiko, json!({"action": "sync"}));
            let runs = ok(&self.aiko, json!({"action": "runs", "limit": 200}));
            assert_ne!(runs[0]["state"], "failed", "{}", runs[0]);
            out.is_object()
        });
        out
    }

    fn server(&self) -> blastfurnace_engine::Store {
        blastfurnace_engine::Store::open(&self.sd.path().join("server.db"), &[9u8; 32]).unwrap()
    }

    /// A run that is under way on the node, with no worker behind it.
    fn running(&self) -> Value {
        let run = start(&self.aiko, &self.space, "Deploy the site");
        let row = node_run(&self.node, &run);
        ok(
            &self.node,
            json!({"action": "run", "run": run, "post": row["post"], "agent": row["agent"]["id"], "state": "running"}),
        );
        row
    }

    fn api(&self, token: &str, method: &str, path: &str, body: &Value) -> (u16, String) {
        let r = http()
            .request(method.parse().unwrap(), format!("{}{path}", self.url))
            .bearer_auth(token)
            .json(body)
            .send()
            .unwrap();
        (r.status().as_u16(), r.text().unwrap_or_default())
    }
}

/// The value, and how JSON, URLs and base64 write it.
fn forms(value: &str) -> Vec<String> {
    use base64::Engine as _;
    let e = base64::engine::general_purpose::STANDARD_NO_PAD;
    let mut out = vec![value.to_string()];
    let j = serde_json::to_string(value).unwrap();
    out.push(j[1..j.len() - 1].into());
    let twice = serde_json::to_string(&j).unwrap();
    out.push(twice[3..twice.len() - 3].into());
    for lead in 0..3usize {
        let b = [vec![b'='; lead], value.as_bytes().to_vec()].concat();
        let t = e.encode(&b);
        out.push(t[4..b.len() / 3 * 4].into());
    }
    out.push(hex::encode(value));
    out
}

fn holds(bytes: &[u8], what: &[String]) -> bool {
    what.iter()
        .any(|w| bytes.windows(w.len()).any(|x| x == w.as_bytes()))
}

/// Every cell of every table with one of `what` in it, as `table.column`.
fn cells(c: &rusqlite::Connection, what: &[String]) -> Vec<String> {
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut out = vec![];
    let mut seen = 0;
    for t in tables {
        let Ok(mut st) = c.prepare(&format!("SELECT * FROM \"{t}\"")) else {
            continue;
        };
        let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
        let mut rows = st.query([]).unwrap();
        while let Ok(Some(r)) = rows.next() {
            for (i, n) in names.iter().enumerate() {
                use rusqlite::types::ValueRef::{Blob, Text};
                if let Ok(Text(b) | Blob(b)) = r.get_ref(i) {
                    seen += 1;
                    if holds(b, what) {
                        out.push(format!("{t}.{n}"));
                    }
                }
            }
        }
    }
    assert!(seen > 100, "the tables were read: {seen}");
    out
}

/// Every file under `dir` with one of `what` in it.
fn files(dir: &Path, what: &[String], out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let t = e.file_type().unwrap();
        if t.is_dir() {
            files(&e.path(), what, out);
        } else if t.is_file() && std::fs::read(e.path()).is_ok_and(|b| holds(&b, what)) {
            out.push(e.path());
        }
    }
}

impl World {
    /// Nothing anyone can look in has the value: tables of the server and of
    /// every replica, files, logs, audit log, search, export.
    fn assert_nowhere(&self, value: &str) {
        let what = forms(value);
        assert_eq!(cells(self.server().conn(), &what), Vec::<String>::new());
        let mut found = vec![];
        files(self.sd.path(), &what, &mut found);
        for c in [&self.aiko, &self.ken, &self.node] {
            ok(c, json!({"action": "sync"}));
            let hits = c.with_store(|s| Ok(cells(s.conn(), &what))).unwrap();
            assert_eq!(hits, Vec::<String>::new());
            files(c.dir(), &what, &mut found);
            for l in ok(c, json!({"action": "logs"})).as_array().unwrap() {
                let path = l["path"].as_str().unwrap();
                let t = ok(c, json!({"action": "log_read", "path": path}));
                assert!(!holds(t.to_string().as_bytes(), &what), "{path}: {t}");
            }
            let s = ok(c, json!({"action": "search", "query": "zq7"}));
            assert!(!holds(s.to_string().as_bytes(), &what), "{s}");
        }
        assert_eq!(found, Vec::<PathBuf>::new());
        let audit = ok(&self.ken, json!({"action": "admin_audit"})).to_string();
        assert!(!holds(audit.as_bytes(), &what));
        for w in ["DEPLOY_KEY", "zebra"] {
            assert!(!audit.contains(w), "nor its name or purpose: {audit}");
        }
        let j = ok(
            &self.ken,
            json!({"action": "space_export", "space": self.space}),
        );
        let mut path = String::new();
        until("the export", || {
            match serde_json::from_str::<Value>(&self.ken.call_json(
                &json!({"action": "space_export_download", "export": j["export"], "save_to": self.dir.path()}).to_string(),
            ))
            .unwrap()["result"]["path"]
                .as_str()
            {
                Some(p) => path = p.into(),
                None => return false,
            }
            true
        });
        let all = crate::tests_parity2::unzip(Path::new(&path));
        assert!(all.len() > 3);
        for (name, b) in all {
            assert!(!holds(&b, &what), "the export's {name}");
        }
    }
}

#[test]
fn a_secret_reaches_the_agent_and_nowhere_else() {
    let w = world();
    let run = start(&w.aiko, &w.space, "SCENARIO:secret-leak Deploy the site");
    let worker = w.work(&run);
    let q = w.asked();
    assert_eq!(q["run"], run.as_str(), "{q}");
    assert_eq!(q["name"], "DEPLOY_KEY");
    assert_eq!(q["purpose"], "To deploy the zebra site");
    assert_eq!(q["agent"]["handle"], "builder");
    assert_eq!(q["node_name"], "Build Mac");
    assert_eq!(q["node_owner"]["handle"], "builder");
    assert_eq!(q["yours"], false, "the machine is someone else's");
    assert_eq!(q["state"], "pending");
    assert!(q.get("problem").is_none(), "{q}");
    // The run says that it waits, not for what.
    until("the run to wait", || {
        floor_run(&w.aiko, &run)["state"] == "waiting"
    });
    let row = floor_run(&w.aiko, &run).to_string();
    assert!(row.contains(crate::secrets::WAITING), "{row}");
    assert!(
        !row.contains("DEPLOY_KEY") && !row.contains("zebra"),
        "{row}"
    );
    // Neither the space's admin nor the agent sees it or answers it.
    for c in [&w.ken, &w.node] {
        assert_eq!(ok(c, json!({"action": "secret_requests"})), json!([]));
        err(
            c,
            json!({"action": "secret_answer", "request": q["id"], "value": "something else"}),
        );
        err(c, json!({"action": "secret_decline", "request": q["id"]}));
    }
    let a = ok(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": VALUE, "node_key": q["node_key"]}),
    );
    assert_eq!(a, json!({"request": q["id"], "state": "granted"}));
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    // It worked with the value, said it everywhere, and it came out nowhere.
    let r = floor_run(&w.aiko, &run);
    let body = result_body(&w.aiko, &r);
    assert!(
        body.contains("Deployed with [private value removed]"),
        "{body}"
    );
    assert!(body.contains("Terminal: same"), "as a variable too: {body}");
    assert_eq!(
        std::fs::read_to_string(w.repo.join("deploy.env")).unwrap(),
        format!("KEY={VALUE}\n"),
        "the agent had the value itself"
    );
    w.assert_nowhere(VALUE);
    // Closed: no second answer, and nothing left waiting.
    err(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": "something else"}),
    );
    let audit = ok(&w.ken, json!({"action": "admin_audit"})).to_string();
    for (what, run) in [
        ("secret_requested", &run),
        ("secret_granted", &run),
        ("secret_delivered", &run),
    ] {
        assert!(
            audit.contains(what) && audit.contains(run.as_str()),
            "{what}: {audit}"
        );
    }
}

#[test]
fn a_no_is_told_and_a_turn_that_ended_goes_on() {
    let w = world();
    let run = start(&w.aiko, &w.space, "SCENARIO:secret-leak Deploy the site");
    let worker = w.work(&run);
    let q = w.asked();
    ok(
        &w.aiko,
        json!({"action": "secret_decline", "request": q["id"]}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    let body = result_body(&w.aiko, &floor_run(&w.aiko, &run));
    assert!(body.contains("No key: declined"), "{body}");

    // An agent that stops to wait is told in its next turn.
    let run = start(&w.aiko, &w.space, "SCENARIO:secret-turn Deploy the site");
    let worker = w.work(&run);
    let q = w.asked();
    ok(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": VALUE, "as": "file"}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    let body = result_body(&w.aiko, &floor_run(&w.aiko, &run));
    assert!(body.contains("DEPLOY_KEY: granted"), "{body}");
    w.assert_nowhere(VALUE);
}

#[test]
fn the_file_goes_when_the_run_is_stopped_or_the_worker_was_killed() {
    let w = world();
    let run = start(&w.aiko, &w.space, "SCENARIO:secret-hold Deploy the site");
    let worker = w.work(&run);
    let q = w.asked();
    ok(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": VALUE}),
    );
    let told = w.repo.join("has-it.txt");
    until("the agent to have it", || {
        std::fs::read_to_string(&told).is_ok_and(|t| !t.is_empty())
    });
    let folder = PathBuf::from(std::fs::read_to_string(&told).unwrap());
    assert_eq!(
        std::fs::read_to_string(folder.join("DEPLOY_KEY")).unwrap(),
        VALUE
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("DEPLOY_KEY")), 0o600);
    }
    // Another worker of this library starting now leaves it alone.
    sweep(&w.node).unwrap();
    assert!(folder.join("DEPLOY_KEY").exists());
    ok(
        &w.aiko,
        json!({"action": "run_control", "run": run, "do": "stop"}),
    );
    worker.join().unwrap();
    assert!(!folder.exists(), "gone with the run");
    w.assert_nowhere(VALUE);

    // Killed: nothing of the worker runs, not even its clean-up.
    let row = w.running();
    let id = row["id"].as_str().unwrap();
    let home = w.node.dir().join("work").join(format!(".{id}.home"));
    std::fs::create_dir_all(&home).unwrap();
    let desk = Desk::open(&w.node, &row, &w.space, &home, vec![], false);
    let folder = PathBuf::from(desk.var().unwrap().1);
    std::fs::write(folder.join("DEPLOY_KEY"), VALUE).unwrap();
    std::mem::forget(desk);
    sweep(&w.node).unwrap();
    assert!(
        folder.exists(),
        "its lock is still held in this process, as a live worker's is"
    );
    let marker = w.node.dir().join("work").join(format!(".{id}.desk"));
    // The lock goes with the process: the same marker, not held.
    std::fs::remove_file(&marker).unwrap();
    std::fs::write(&marker, "").unwrap();
    sweep(&w.node).unwrap();
    assert!(!home.exists() && !marker.exists());
}

#[test]
fn an_agent_with_no_worker_asks_from_its_own_device() {
    let w = world();
    let row = w.running();
    let run = row["id"].as_str().unwrap();
    let ask = |c: &Client, run: &str, name: &str| {
        serde_json::from_str::<Value>(&c.call_json(
            &json!({"action": "secret_request", "run": run, "name": name, "purpose": "To deploy the zebra site"}).to_string(),
        ))
        .unwrap()
    };
    // Not Aiko, nor the space's admin, for the agent's run.
    for c in [&w.aiko, &w.ken] {
        ok(c, json!({"action": "sync"}));
        assert_eq!(ask(c, run, "DEPLOY_KEY")["code"], "forbidden");
    }
    assert_eq!(ask(&w.node, run, "deploy key")["code"], "invalid");
    let q = ask(&w.node, run, "DEPLOY_KEY");
    assert_eq!(q["result"]["state"], "pending", "{q}");
    let id = &q["result"]["request"];
    let again = ask(&w.node, run, "DEPLOY_KEY");
    assert!(
        again["error"].as_str().unwrap().starts_with("conflict"),
        "{again}"
    );
    assert_eq!(floor_run(&w.aiko, run)["state"], "waiting");
    let seen = w.asked();
    assert_eq!(&seen["id"], id);
    // A request other than the one that was read isn't answered.
    let e = err(
        &w.aiko,
        json!({"action": "secret_answer", "request": id, "value": VALUE, "node_key": "another"}),
    );
    assert!(!holds(e.to_string().as_bytes(), &forms(VALUE)), "{e}");
    assert!(e["error"].as_str().unwrap().starts_with("conflict"), "{e}");
    let e = err(
        &w.aiko,
        json!({"action": "secret_answer", "request": id, "value": "short"}),
    );
    assert_eq!(e["code"], "invalid", "{e}");
    ok(
        &w.aiko,
        json!({"action": "secret_answer", "request": id, "value": VALUE}),
    );
    // Sealed on the server until it is taken, then not even that.
    let held = |w: &World| -> i64 {
        w.server()
            .conn()
            .query_row(
                "SELECT count(*) FROM srv_secret_requests WHERE ct IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(held(&w), 1);
    assert_eq!(
        cells(w.server().conn(), &forms(VALUE)),
        Vec::<String>::new()
    );
    let s = ok(
        &w.node,
        json!({"action": "secret_status", "request": id, "wait": 20}),
    );
    assert_eq!((&s["state"], &s["as"]), (&json!("granted"), &json!("env")));
    assert!(
        !s.to_string().contains("zq7"),
        "the value isn't in an answer: {s}"
    );
    assert_eq!(held(&w), 0);
    let path = PathBuf::from(s["path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), VALUE);
    assert_eq!(floor_run(&w.aiko, run)["state"], "running");
    // What it posts is cleaned; a file with the value isn't sent.
    ok(
        &w.node,
        json!({"action": "comment", "post": row["post"], "body": format!("I used {VALUE}")}),
    );
    let leak = w.dir.path().join("notes.txt");
    std::fs::write(&leak, format!("key: {VALUE}")).unwrap();
    let e = err(
        &w.node,
        json!({"action": "comment", "post": row["post"], "body": "Notes", "files": [leak]}),
    );
    assert!(e.to_string().contains("private"), "{e}");
    std::fs::remove_file(&leak).unwrap();
    ok(
        &w.node,
        json!({"action": "run", "run": run, "post": row["post"], "agent": row["agent"]["id"], "state": "done"}),
    );
    ok(&w.node, json!({"action": "sync"}));
    assert!(!path.exists(), "gone with the run");
    err(&w.node, json!({"action": "secret_status", "request": id}));
    w.assert_nowhere(VALUE);
    // The run is over: it can't ask any more.
    let e = ask(&w.node, run, "OTHER_KEY");
    assert!(e["error"].as_str().unwrap().starts_with("conflict"), "{e}");
}

#[test]
fn another_run_node_or_person_gets_nothing() {
    let w = world();
    let row = w.running();
    let run = row["id"].as_str().unwrap();
    // Another agent in the space, with a run of its own.
    let scout = client(&w.dir, "scout");
    register(&scout, &w.url, "scout", true);
    ok(&w.ken, json!({"action": "sync"}));
    ok(
        &w.ken,
        json!({"action": "add_member", "space": w.space, "handle": "scout", "role": "agent"}),
    );
    ok(&scout, json!({"action": "sync"}));
    let ask = |c: &Client, run: &str| {
        serde_json::from_str::<Value>(&c.call_json(
            &json!({"action": "secret_request", "run": run, "name": "DEPLOY_KEY", "purpose": "To deploy"}).to_string(),
        ))
        .unwrap()
    };
    assert_eq!(ask(&scout, run)["code"], "forbidden");
    let id = ask(&w.node, run)["result"]["request"]
        .as_str()
        .unwrap()
        .to_string();
    // The server refuses them too, whatever their own app does.
    for c in [&scout, &w.ken, &w.aiko] {
        let s = c.require_session().unwrap();
        let e = c
            .post(&s, &format!("/v1/secrets/{id}/take"), &json!({}))
            .unwrap_err();
        assert!(e.to_string().starts_with("not found"), "{e}");
    }
    let sealed = json!({"as": "env", "enc": "AAAA", "ct": "AAAA"});
    for c in [&scout, &w.ken, &w.node] {
        let s = c.require_session().unwrap();
        for what in ["answer", "decline"] {
            let e = c
                .post(&s, &format!("/v1/secrets/{id}/{what}"), &sealed)
                .unwrap_err();
            assert!(e.to_string().starts_with("not found"), "{what}: {e}");
        }
        assert_eq!(
            c.get(&s, "/v1/secrets", Duration::from_secs(20)).unwrap(),
            json!([])
        );
    }
    // Tokens of apps and admin keys get nowhere near it, whatever they may
    // do; Ken's reaches every scope there is.
    let all = ["post", "comment", "task", "upload", "read", "sms"];
    let t = ok(
        &w.ken,
        json!({"action": "integration_token_create", "name": "App", "spaces": [w.space], "scopes": all}),
    );
    let k = ok(
        &w.ken,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    let mine = ok(
        &w.aiko,
        json!({"action": "integration_token_create", "name": "Mine", "spaces": [w.space], "scopes": ["post", "comment", "task", "upload", "read"]}),
    );
    for token in [&t["token"], &k["key"], &mine["token"]] {
        for (m, path) in [
            ("GET", "/v1/secrets".to_string()),
            ("POST", "/v1/secrets".into()),
            ("POST", format!("/v1/secrets/{id}/answer")),
            ("POST", format!("/v1/secrets/{id}/decline")),
            ("POST", format!("/v1/secrets/{id}/take")),
        ] {
            let (st, body) = w.api(token.as_str().unwrap(), m, &path, &sealed);
            assert!(matches!(st, 401 | 403), "{m} {path}: {st} {body}");
        }
    }
    // Nor an assistant connected over MCP.
    let tools = crate::mcp::tools();
    for a in ["secret_requests", "secret_answer", "secret_decline"] {
        assert!(!tools.iter().any(|t| t["name"] == a), "{a}");
        // Nor by calling one that isn't listed.
        let called = crate::mcp::handle(
            &w.aiko,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": a, "arguments": {"request": id, "value": VALUE}}}),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(called["result"]["isError"], true, "{called}");
    }
    // An answer sealed by someone else, put in the server's table by
    // someone who controls it, isn't taken for Aiko's.
    let q = w.asked();
    let from = w.server();
    let asked: blastfurnace_proto::secrets::Ask = serde_json::from_str(
        &from
            .conn()
            .query_row(
                "SELECT ask FROM srv_secret_requests WHERE id = ?1",
                [&id],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(q["node_key"], asked.key.as_str());
    let s = asked
        .seal(
            &w.ken.device_key().unwrap(),
            blastfurnace_proto::secrets::Form::Env,
            "planted by the admin",
            blastfurnace_proto::now_ms(),
        )
        .unwrap();
    let ken = w.ken.require_session().unwrap().device;
    from.conn()
        .execute(
            "UPDATE srv_secret_requests SET state = 'granted', form = 'env', enc = ?2, ct = ?3, answered_from = ?4 WHERE id = ?1",
            rusqlite::params![id, s.enc, s.ct, ken],
        )
        .unwrap();
    let s = ok(
        &w.node,
        json!({"action": "secret_status", "request": id, "wait": 5}),
    );
    assert_eq!(s["state"], "refused", "{s}");
    assert!(s["path"].is_null(), "{s}");
}

#[test]
fn stopping_or_moving_a_run_closes_its_request() {
    let w = world();
    let row = w.running();
    let run = row["id"].as_str().unwrap();
    let ask = json!({"action": "secret_request", "run": run, "name": "DEPLOY_KEY", "purpose": "To deploy"});
    let id = ok(&w.node, ask)["request"].clone();
    ok(
        &w.aiko,
        json!({"action": "run_control", "run": run, "do": "stop"}),
    );
    let e = err(
        &w.aiko,
        json!({"action": "secret_answer", "request": id, "value": VALUE}),
    );
    assert_eq!(e["code"], "not_found", "{e}");

    // A person who has left the space is no longer asked.
    let row = w.running();
    let ask = json!({"action": "secret_request", "run": row["id"], "name": "DEPLOY_KEY", "purpose": "To deploy"});
    let id = ok(&w.node, ask)["request"].clone();
    let s = w.aiko.require_session().unwrap();
    ok(
        &w.ken,
        json!({"action": "remove_member", "space": w.space, "handle": "aiko"}),
    );
    let e = w
        .aiko
        .post(
            &s,
            &format!("/v1/secrets/{}/decline", id.as_str().unwrap()),
            &json!({}),
        )
        .unwrap_err();
    assert!(e.to_string().starts_with("not found"), "{e}");
}

#[test]
fn a_policy_that_names_credentials_and_runs_no_person_asked_for_are_refused() {
    let w = world();
    let ask = |run: &Value, name: &str| {
        serde_json::from_str::<Value>(&w.node.call_json(
            &json!({"action": "secret_request", "run": run, "name": name, "purpose": "To deploy"})
                .to_string(),
        ))
        .unwrap()
    };
    ok(
        &w.ken,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": w.space, "credentials": ["DEPLOY_KEY"]}),
    );
    let row = w.running();
    let e = ask(&row["id"], "ROOT_PASSWORD");
    assert_eq!(e["code"], "forbidden", "{e}");
    assert!(e.to_string().contains("policy"), "{e}");
    assert_eq!(ask(&row["id"], "DEPLOY_KEY")["ok"], true);

    // Someone from another company's server can't be asked from here.
    let aiko = w.aiko.require_session().unwrap().account;
    let host = w.server();
    host.conn()
        .execute(
            "INSERT INTO fed_accounts(account, home) VALUES (?1, 'beta.example')",
            [&aiko],
        )
        .unwrap();
    let e = ask(&row["id"], "DEPLOY_KEY");
    assert!(e.to_string().contains("another server"), "{e}");
    host.conn().execute("DELETE FROM fed_accounts", []).unwrap();

    // A run the agent started by itself: there is no one to ask.
    let made = ok(
        &w.node,
        json!({"action": "run", "post": row["post"], "agent": row["agent"]["id"], "state": "running"}),
    );
    let e = ask(&made["run"], "DEPLOY_KEY");
    assert_eq!(e["code"], "forbidden", "{e}");
    assert!(e.to_string().contains("no person"), "{e}");
}

/// Someone with only Aiko's password adds a device and has it ask her.
#[test]
fn a_device_of_yours_that_you_havent_approved_gets_nothing() {
    let w = world();
    let other = client(&w.dir, "aiko-2");
    ok(
        &other,
        json!({"action": "sign_in", "server": w.url, "handle": "aiko", "password": "a long enough password"}),
    );
    ok(&other, json!({"action": "sync"}));
    ok(
        &other,
        json!({"action": "offer_node", "name": "Aiko's laptop", "runners": ["shell"]}),
    );
    let started = ok(
        &other,
        json!({"action": "agent_start", "space": w.space, "ask": "Deploy", "agents": ["builder"], "node": "here"}),
    );
    let run = &started["runs"][0];
    let row = node_run(&other, run.as_str().unwrap());
    ok(
        &other,
        json!({"action": "run", "run": run, "post": row["post"], "agent": row["agent"]["id"], "state": "running"}),
    );
    ok(
        &other,
        json!({"action": "secret_request", "run": run, "name": "DEPLOY_KEY", "purpose": "To deploy"}),
    );
    ok(&w.aiko, json!({"action": "sync"}));
    let q = w.asked();
    assert_eq!(q["yours"], true);
    assert!(q["problem"].as_str().unwrap().contains("approved"), "{q}");
    let e = err(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": VALUE}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
}

/// A server, or someone with only the password, adds a device to the
/// agent's account: Aiko's device sees that its owner didn't approve it.
#[test]
fn a_machine_its_owner_hasnt_approved_gets_nothing() {
    let w = world();
    let other = client(&w.dir, "builder-2");
    ok(
        &other,
        json!({"action": "sign_in", "server": w.url, "handle": "builder", "password": "a long enough password"}),
    );
    ok(&other, json!({"action": "sync"}));
    ok(
        &other,
        json!({"action": "offer_node", "name": "Build Mac", "runners": ["shell"]}),
    );
    ok(&w.aiko, json!({"action": "sync"}));
    let node = other.require_session().unwrap().device;
    let started = ok(
        &w.aiko,
        json!({"action": "agent_start", "space": w.space, "ask": "Deploy", "agents": ["builder"], "node": node}),
    );
    let run = &started["runs"][0];
    let row = node_run(&other, run.as_str().unwrap());
    ok(
        &other,
        json!({"action": "run", "run": run, "post": row["post"], "agent": row["agent"]["id"], "state": "running"}),
    );
    ok(
        &other,
        json!({"action": "secret_request", "run": run, "name": "DEPLOY_KEY", "purpose": "To deploy"}),
    );
    ok(&w.aiko, json!({"action": "sync"}));
    let q = w.asked();
    assert_eq!(q["yours"], false);
    assert!(q["problem"].as_str().unwrap().contains("approved"), "{q}");
    let e = err(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": VALUE}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
}

/// A key file's text arrives byte for byte, as a file and as a variable,
/// and none of its lines get out.
#[test]
fn line_breaks_are_kept_exactly() {
    let w = world();
    let line = "zq7KMTU5PQUJDREVGR0hJSktMTU5PUVJTVFVWV1hZWg";
    let value = format!("-----BEGIN KEY-----\r\n{line}\n\n  indented\n-----END KEY-----\n\n");
    let run = start(&w.aiko, &w.space, "SCENARIO:secret-leak Deploy the site");
    let worker = w.work(&run);
    let q = w.asked();
    ok(
        &w.aiko,
        json!({"action": "secret_answer", "request": q["id"], "value": value, "as": "env"}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    assert_eq!(
        std::fs::read_to_string(w.repo.join("deploy.env")).unwrap(),
        format!("KEY={value}\n")
    );
    // The stand-in compares its variable with the file, byte for byte.
    let body = result_body(&w.aiko, &floor_run(&w.aiko, &run));
    assert!(body.contains("Terminal: same"), "{body}");
    w.assert_nowhere(line);
}
