// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sandboxes end to end against the Boat stand-in (feature `sandboxes`):
//! a real server, whose sandboxes the test moves step by step, people, an
//! agent, and a Gitea repository played by the stand-in. Nothing here
//! reaches Boat, Docker or any forge.

use crate::tests::{client, err, ok};
use crate::Client;
use blastfurnace_server::sandboxes::{manager, standin};
use blastfurnace_server::Shared;
use serde_json::{json, Value};
use std::sync::Arc;

/// An obviously fake AI key, to see that it never shows.
const AI_KEY: &str = "sk-standin-fake-ai-key-0000";

struct World {
    url: String,
    srv: Shared,
    db: std::path::PathBuf,
    rt: Arc<tokio::runtime::Runtime>,
    fake: Arc<standin::Fake>,
    boat: String,
    _sd: tempfile::TempDir,
    dir: tempfile::TempDir,
    aiko: Client,
    ken: Client,
    builder: Client,
    space: String,
    provider: String,
}

fn new_server(db: &std::path::Path) -> Shared {
    let store = blastfurnace_engine::Store::open(db, &[9u8; 32]).unwrap();
    blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap()
}

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn world(usd_month: Value) -> World {
    let sd = tempfile::tempdir().unwrap();
    let db = sd.path().join("server.db");
    let srv = new_server(&db);
    manager::manual(&srv);
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let l = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let s2 = srv.clone();
    rt.spawn(async move { blastfurnace_server::serve(s2, l, None).await });
    let (boat, fake) = rt.block_on(standin::start()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let [aiko, ken, builder] = ["aiko", "ken", "builder"].map(|h| client(&dir, h));
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&builder, &url, "builder", true);
    let space = text(&ok(&aiko, json!({"action": "create_space", "name": "Team"}))["space"]);
    for (h, role) in [
        ("ken", "member"),
        ("builder", "agent"),
        ("furnace", "agent"),
    ] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "anthropic", "key": AI_KEY}),
    );
    // The stand-in's repository, connected to the space.
    let web = boat.trim_end_matches("/api/v1").to_string();
    let aiko_id = srv
        .with_store(|s| Ok(s.account_by_handle("aiko")?.unwrap().id))
        .unwrap();
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_hooks(id, space, forge, secret, created_by, created_at, repo, repo_url, api_token)
             VALUES ('h_standin', ?1, 'gitea', 'x', ?2, 0, ?3, ?4, ?5)",
            rusqlite::params![
                space,
                aiko_id,
                standin::REPO,
                format!("{web}/{}", standin::REPO),
                standin::FORGE_TOKEN
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let p = ok(
        &aiko,
        json!({"action": "sandbox_connect", "provider": "boat", "name": "Boat", "api_key": standin::KEY,
               "base": boat, "limits": {"usd_month": usd_month, "minutes_per_run": 120, "running": 5}}),
    );
    let provider = text(&p["id"]);
    for c in [&aiko, &ken, &builder] {
        ok(c, json!({"action": "sync"}));
    }
    World {
        url,
        srv,
        db,
        rt,
        fake,
        boat,
        _sd: sd,
        dir,
        aiko,
        ken,
        builder,
        space,
        provider,
    }
}

impl World {
    fn start(&self, c: &Client, extra: Value) -> Result<Value, Value> {
        let mut sb = json!({"provider": self.provider});
        for (k, v) in extra.as_object().into_iter().flatten() {
            sb[k] = v.clone();
        }
        let req = json!({"action": "agent_start", "space": self.space, "ask": "Add some notes",
                         "agents": ["@builder"], "sandbox": sb});
        let out: Value = serde_json::from_str(&c.call_json(&req.to_string())).unwrap();
        if out["ok"] == true {
            Ok(out["result"].clone())
        } else {
            Err(out)
        }
    }

    /// Moves every sandbox along until `done` says so.
    fn drive(&self, mut done: impl FnMut(&World) -> bool) {
        for _ in 0..200 {
            manager::tick(&self.srv, true).unwrap();
            if done(self) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        panic!("sandboxes didn't get there: {}", self.rows());
    }

    fn rows(&self) -> Value {
        ok(&self.aiko, json!({"action": "sandboxes"}))
    }

    fn row(&self, run: &str) -> Value {
        self.rows()
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["run"] == run)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn phase(&self, run: &str) -> String {
        self.srv
            .with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT phase FROM srv_sandboxes WHERE run = ?1 ORDER BY created_at DESC LIMIT 1",
                    [run],
                    |r| r.get::<_, String>(0),
                )?)
            })
            .unwrap_or_default()
    }

    fn sql(&self, q: &str, run: &str) {
        self.srv
            .with_store(|s| {
                s.conn().execute(q, [run])?;
                Ok(())
            })
            .unwrap();
    }

    fn run_state(&self, run: &str) -> String {
        self.srv
            .with_store(|s| Ok(s.run(run)?.map(|r| r.state).unwrap_or_default()))
            .unwrap()
    }

    fn spend(&self) -> Vec<Value> {
        ok(&self.aiko, json!({"action": "spend_lines"}))
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| l["kind"] == "sandbox")
            .collect()
    }
}

fn run_of(v: &Value) -> String {
    text(&v["runs"][0])
}

#[test]
fn a_cloud_sandbox_works_pushes_is_deleted_and_paid_for() {
    let w = world(json!(5.0));
    w.fake.knobs().dollars = Some(0.0123);
    // The agent prints the AI key: it mustn't reach the thread.
    w.fake.knobs().agent =
        "cat > /dev/null\nprintf 'hello\\n' > NOTES.md\necho \"Done. key=$ANTHROPIC_API_KEY\"\n"
            .to_string();
    let rows = ok(
        &w.aiko,
        json!({"action": "sandbox_providers", "space": w.space}),
    );
    let boat = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == w.provider)
        .unwrap()
        .clone();
    assert_eq!(boat["can_start"], true, "{boat}");
    assert_eq!(boat["status"], "ready");
    assert!(
        boat.to_string().find(standin::KEY).is_none(),
        "the key is never answered"
    );
    let kinds: Vec<String> = boat["sends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| text(&s["kind"]))
        .collect();
    assert!(
        kinds.contains(&"code".into()) && kinds.contains(&"ai_key".into()),
        "{boat}"
    );
    let check = ok(
        &w.aiko,
        json!({"action": "sandbox_check", "space": w.space, "agents": ["@builder"], "sandbox": {"provider": w.provider, "minutes": 60}}),
    );
    assert_eq!(check["can_start"], true, "{check}");
    assert_eq!(check["usd_estimate"], json!(0.04));

    let run = run_of(&w.start(&w.aiko, json!({"minutes": 60})).unwrap());
    w.drive(|w| w.phase(&run) == "done");
    assert_eq!(w.run_state(&run), "done");
    // Made as asked: no account secrets, no snapshots, closed to the internet, labelled.
    let made = w.fake.creates.lock().unwrap()[0].clone();
    assert_eq!(made["noEnv"], true);
    assert_eq!(made["snapshots"], false);
    assert_eq!(made["network"]["inbound"], "boat-only");
    assert!(made["ttlSeconds"].as_u64().unwrap() > 3600);
    assert!(made["labels"]["blastfurnace.sandbox"]
        .as_str()
        .unwrap()
        .starts_with("sb_"));
    // Deleted, not stopped.
    assert!(w.fake.live().is_empty());
    // Pushed by the server to a new branch; no forge token went in.
    let pushes = w.fake.pushes.lock().unwrap().clone();
    assert_eq!(pushes.len(), 1);
    assert!(pushes[0].0.starts_with("blastfurnace/"));
    assert_eq!(pushes[0].1["files"][0]["path"], "NOTES.md");
    assert_eq!(pushes[0].1["files"][0]["operation"], "create");
    let row = w.row(&run);
    assert_eq!(row["state"], "gone", "{row}");
    assert_eq!(row["left"]["pushed"], true, "{row}");
    assert_eq!(row["usd"], json!(0.01));
    assert_eq!(row["estimated"], false);
    // The thread got the answer, without the key.
    ok(&w.aiko, json!({"action": "sync"}));
    let all = ok(&w.aiko, json!({"action": "runs", "space": w.space}));
    let r = all
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == run)
        .unwrap()
        .clone();
    assert_eq!(r["sandbox"]["state"], "gone", "{r}");
    assert_eq!(r["left"]["pushed"], true, "{r}");
    let tree = ok(&w.aiko, json!({"action": "tree", "post": r["post"]}));
    assert!(tree.to_string().contains("Done."), "{tree}");
    assert!(!tree.to_string().contains(AI_KEY), "{tree}");
    // One spend line, its estimate replaced by what Boat charged.
    let lines = w.spend();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["vendor"], "boat");
    assert_eq!(lines[0]["item"], "default");
    assert_eq!(lines[0]["estimated"], false);
    assert_eq!(lines[0]["amount"], json!(0.0123));
    assert_eq!(lines[0]["run"], json!(run));
}

#[test]
fn limits_hold_under_concurrent_starts_and_roll_over_with_the_month() {
    // One default-size hour is $0.036: two don't fit in $0.05.
    let w = world(json!(0.05));
    let (a, b) = std::thread::scope(|sc| {
        let a = sc.spawn(|| w.start(&w.aiko, json!({"minutes": 60})));
        let b = sc.spawn(|| w.start(&w.ken, json!({"minutes": 60})));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1, "{a:?} {b:?}");
    let e = a.err().or(b.err()).unwrap();
    assert!(e.to_string().contains("limit"), "{e}");
    // A size whose price isn't known never starts under a monthly limit;
    // and nothing past the limit starts afterwards either.
    let e = w.start(&w.aiko, json!({"minutes": 60})).unwrap_err();
    assert!(e.to_string().contains("limit"), "{e}");
    let rows = ok(
        &w.aiko,
        json!({"action": "sandbox_providers", "space": w.space}),
    );
    let p = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == w.provider)
        .unwrap()
        .clone();
    // A short start still fits, so the provider can start; what's used or
    // reserved shows.
    assert_eq!(p["used"]["running"], 1, "{p}");
    assert_eq!(p["sizes"][1]["usd_per_hour"], json!(0.036), "{p}");
    // Last month's sandbox doesn't count this month.
    let month_ago = blastfurnace_proto::now_ms() - 40 * 86_400_000;
    w.srv
        .with_store(|s| {
            s.conn().execute(
                "UPDATE srv_sandboxes SET created_at = ?1, started_at = ?1, ends_at = ?1 + 3600000, ended_at = ?1 + 3600000,
                                          phase = 'done', state = 'gone', cost = 36000",
                [month_ago],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(w.start(&w.aiko, json!({"minutes": 60})).is_ok());
}

#[test]
fn a_restart_an_unclear_create_and_failed_deletions_leave_nothing_behind() {
    let w = world(json!(5.0));
    // Boat makes it, but the answer is lost: no second sandbox.
    w.fake.knobs().create_unsure = 1;
    w.fake.knobs().fail_deletes = 2;
    w.fake.knobs().agent = "cat > /dev/null\nsleep 600\n".into();
    let run = run_of(&w.start(&w.aiko, json!({})).unwrap());
    w.drive(|w| w.phase(&run) == "working");
    assert_eq!(w.fake.live().len(), 1);
    // The server restarts: a new one on the same database carries on.
    let srv2 = new_server(&w.db);
    manager::manual(&srv2);
    manager::reconcile(&srv2).unwrap();
    assert_eq!(w.fake.live().len(), 1, "reconcile keeps what is in use");
    w.sql(
        "UPDATE srv_sandboxes SET stop = 'Stopped for the test' WHERE run = ?1",
        &run,
    );
    // Deletion fails twice: shown as failed and still running, then gone.
    let mut seen_failed = false;
    for _ in 0..100 {
        manager::tick(&srv2, true).unwrap();
        let r = w.row(&run);
        if r["state"] == "failed" && r["still_running"] == true {
            seen_failed = true;
        }
        if w.phase(&run) == "done" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(seen_failed);
    assert_eq!(w.phase(&run), "done");
    assert!(w.fake.live().is_empty());
    assert_eq!(w.fake.creates.lock().unwrap().len(), 1);
    // One made by a crash we never recorded: deleted.
    let instance = w
        .srv
        .with_store(|s| blastfurnace_server::sandboxes::instance(s))
        .unwrap();
    let orphan = w.fake.plant(
        [
            ("blastfurnace.server".to_string(), instance),
            ("blastfurnace.sandbox".to_string(), "sb_unknown".to_string()),
        ]
        .into(),
    );
    manager::reconcile(&w.srv).unwrap();
    assert!(!w.fake.live().contains(&orphan));
}

#[test]
fn the_time_limit_saves_the_work_with_or_without_a_push() {
    let w = world(json!(5.0));
    w.fake.knobs().agent = "cat > /dev/null\necho changed > main.txt\nsleep 600\n".into();
    for fail_push in [false, true] {
        w.fake.knobs().fail_push = fail_push;
        let run = run_of(&w.start(&w.aiko, json!({})).unwrap());
        w.drive(|w| w.phase(&run) == "working");
        // Its time is nearly up.
        w.sql(
            "UPDATE srv_sandboxes SET ends_at = strftime('%s','now') * 1000 + 30000 WHERE run = ?1",
            &run,
        );
        w.drive(|w| w.phase(&run) == "done");
        let row = w.row(&run);
        assert_eq!(w.run_state(&run), "failed");
        if fail_push {
            assert_eq!(row["left"]["pushed"], false, "{row}");
            assert_eq!(row["left"]["uncommitted"], true, "{row}");
            assert!(
                row["left"]["patch"].as_str().unwrap().starts_with("f_"),
                "{row}"
            );
        } else {
            assert_eq!(row["left"]["pushed"], true, "{row}");
            assert!(row["left"]["branch"]
                .as_str()
                .unwrap()
                .starts_with("blastfurnace/"));
        }
    }
    assert!(w.fake.live().is_empty());
}

#[test]
fn starts_that_must_be_refused_are() {
    let w = world(json!(5.0));
    // A skill that isn't approved and granted to the agent.
    let e = w.start(&w.aiko, json!({"skills": ["deploy"]})).unwrap_err();
    assert!(e.to_string().contains("deploy"), "{e}");
    let c = ok(
        &w.aiko,
        json!({"action": "sandbox_check", "space": w.space, "agents": ["builder"], "sandbox": {"provider": w.provider, "skills": ["deploy"]}}),
    );
    assert_eq!(c["can_start"], false);
    // An agent can't start a paid one unless the provider allows it.
    let e = w.start(&w.builder, json!({})).unwrap_err();
    assert!(e.to_string().contains("agent"), "{e}");
    // No network: an agent in a cloud sandbox needs its AI.
    let e = w.start(&w.aiko, json!({"network": "none"})).unwrap_err();
    assert!(e.to_string().contains("network"), "{e}");
    // Agents and connectors never connect providers.
    let e = err(
        &w.builder,
        json!({"action": "sandbox_connect", "provider": "boat", "api_key": standin::KEY, "base": w.boat,
               "limits": {"usd_month": 1}}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    let e = err(
        &w.ken,
        json!({"action": "sandbox_disconnect", "id": w.provider}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    // An encrypted space doesn't send its code or words to a cloud.
    let sealed = text(
        &ok(
            &w.aiko,
            json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
        )["space"],
    );
    ok(
        &w.aiko,
        json!({"action": "add_member", "space": sealed, "handle": "builder", "role": "agent"}),
    );
    let req = json!({"action": "agent_start", "space": sealed, "ask": "x", "agents": ["builder"],
                     "sandbox": {"provider": w.provider}});
    let e = err(&w.aiko, req);
    assert!(e.to_string().contains("encrypted"), "{e}");
    // An MCP caller is an agent, even on a person's account.
    let mcp = crate::mcp::handle(
        &w.aiko,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "agent_start", "arguments":
            {"space": w.space, "ask": "x", "agents": ["builder"], "sandbox": {"provider": w.provider}}}}),
    );
    let mcp = format!("{mcp:?}");
    assert!(mcp.contains("An agent starts a sandbox only"), "{mcp}");
    // When the admin allows agents, the person's run they work on is who asked.
    ok(
        &w.aiko,
        json!({"action": "sandbox_update", "id": w.provider, "limits": {"agents_may_start": true}}),
    );
    let e = w.start(&w.builder, json!({})).unwrap_err();
    assert!(e.to_string().contains("person asked for"), "{e}");
    let _ = (&w.url, &w.rt, &w.dir);
}

#[test]
fn a_revoked_skill_or_a_stopped_commission_ends_the_sandbox() {
    let w = world(json!(5.0));
    w.fake.knobs().agent = "cat > /dev/null\nsleep 600\n".into();
    // The run's skill is required; here it's "approved" for the start by
    // the test, then gone when the sandbox prepares.
    let run = run_of(&w.start(&w.aiko, json!({})).unwrap());
    let id: String = w
        .srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT id FROM srv_sandboxes WHERE run = ?1", [&run], |r| {
                    r.get(0)
                })?)
        })
        .unwrap();
    w.srv
        .with_store(|s| {
            s.meta_set(&format!("sandbox_skills:{id}"), "[\"deploy\"]")?;
            Ok(())
        })
        .unwrap();
    w.drive(|w| w.phase(&run) == "done");
    assert_eq!(w.run_state(&run), "failed");
    assert!(
        w.row(&run)["error"]
            .as_str()
            .unwrap_or("")
            .contains("deploy"),
        "{}",
        w.row(&run)
    );
    assert!(w.fake.live().is_empty());

    // Stopping a commission stops its sandboxes.
    let cm = text(
        &ok(
            &w.aiko,
            json!({"action": "commission", "space": w.space, "title": "V2", "brief": "Ship"}),
        )["commission"],
    );
    let req = json!({"action": "agent_start", "space": w.space, "ask": "Go", "agents": ["builder"],
                     "commission": cm, "sandbox": {"provider": w.provider}});
    let run = run_of(&ok(&w.aiko, req));
    w.drive(|w| w.phase(&run) == "working");
    ok(
        &w.aiko,
        json!({"action": "commission_control", "commission": cm, "do": "stop"}),
    );
    w.drive(|w| w.phase(&run) == "done");
    assert_eq!(w.run_state(&run), "stopped");
    assert!(w.fake.live().is_empty());
    let est = ok(&w.aiko, json!({"action": "commissions", "commission": cm}));
    assert!(est[0]["usd_estimate"].is_number(), "{est}");
}

/// Isolation (feature `isolation`): server floors a space can't loosen,
/// agents never setting a policy, the setting kept to admins, and starts
/// refused when no node can meet the minimum.
#[test]
fn isolation_floors_policies_and_refusals() {
    let w = world(json!(null));
    // The setting: a new server never runs without isolation.
    let st = ok(&w.ken, json!({"action": "isolation_settings"}));
    assert_eq!(st["minimum"], "account");
    assert_eq!(st["allow_none"], false);
    assert_eq!(st["can_change"], false);
    assert_eq!(
        ok(&w.aiko, json!({"action": "isolation_settings"}))["can_change"],
        true
    );
    let e = err(&w.ken, json!({"action": "isolation_set", "minimum": "vm"}));
    assert!(e.to_string().contains("forbidden"), "{e}");
    let e = err(
        &w.aiko,
        json!({"action": "isolation_set", "minimum": "none"}),
    );
    assert!(e.to_string().contains("allow_none"), "{e}");
    let st = ok(
        &w.aiko,
        json!({"action": "isolation_set", "minimum": "process"}),
    );
    assert_eq!(st["minimum"], "process");

    // The server's floor for every agent, then a looser space policy.
    ok(
        &w.aiko,
        json!({"action": "agent_policy_set", "agent": "*", "network": "none", "max_minutes": 30,
               "credentials": ["GITHUB_TOKEN"]}),
    );
    ok(
        &w.aiko,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": w.space, "network": "open",
               "max_minutes": 600, "credentials": ["GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY"],
               "files": {"write": ["src"]}}),
    );
    let p = ok(
        &w.ken,
        json!({"action": "agent_policy", "agent": "@builder", "space": w.space}),
    );
    assert_eq!(p["policy"]["network"], "open", "the space's own, as set");
    assert_eq!(p["effective"]["network"], "none", "the floor holds");
    assert_eq!(p["effective"]["max_minutes"], 30);
    assert_eq!(p["effective"]["credentials"], json!(["GITHUB_TOKEN"]));
    assert_eq!(
        p["effective"]["files"]["write"],
        json!(["src"]),
        "the space tightened it"
    );
    assert_eq!(p["effective"]["isolation_min"], "process");
    assert_eq!(p["floor"], "process");
    assert_eq!(p["credentials_available"], json!(["GITHUB_TOKEN"]));

    // An agent never sets a policy: not its own, not over MCP, not
    // server-wide.
    let e = err(
        &w.builder,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": w.space, "network": "open"}),
    );
    assert!(
        e.to_string().contains("own policy") || e.to_string().contains("agent"),
        "{e}"
    );
    let e = err(
        &w.builder,
        json!({"action": "agent_policy_set", "agent": "*", "network": "open"}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    let mcp = crate::mcp::handle(
        &w.aiko,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "agent_policy_set",
            "arguments": {"agent": "@builder", "space": w.space, "network": "open"}}}),
    );
    let mcp = format!("{mcp:?}");
    // Not even offered as a tool over MCP.
    assert!(mcp.contains("no tool called agent_policy_set"), "{mcp}");
    // A member who isn't an admin can't either.
    let e = err(
        &w.ken,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": w.space, "network": "open"}),
    );
    assert!(e.to_string().contains("admins"), "{e}");
    let p = ok(
        &w.aiko,
        json!({"action": "agent_policy", "agent": "@builder", "space": w.space}),
    );
    assert_eq!(p["effective"]["network"], "none");

    // No node here can keep a run apart: the check says so before
    // anything starts.
    let c = ok(
        &w.aiko,
        json!({"action": "sandbox_check", "space": w.space, "agents": ["@builder"], "ask": "x"}),
    );
    assert_eq!(c["can_start"], false, "{c}");
    assert!(c["reason"].as_str().unwrap().contains("process"), "{c}");
    // A node that offers sandbox-exec meets it.
    ok(
        &w.ken,
        json!({"action": "offer_node", "name": "Mac", "runners": ["shell"], "space": w.space,
               "isolation": [{"level": "process", "backend": "sandbox-exec", "ready": true,
                              "gaps": ["can't cap memory"]}]}),
    );
    ok(&w.aiko, json!({"action": "sync"}));
    let nodes = ok(&w.aiko, json!({"action": "nodes", "space": w.space}));
    let mac = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "Mac")
        .unwrap();
    assert_eq!(mac["isolation"][0]["backend"], "sandbox-exec");
    let c = ok(
        &w.aiko,
        json!({"action": "sandbox_check", "space": w.space, "agents": ["@builder"], "ask": "x"}),
    );
    assert_eq!(c["can_start"], true, "{c}");
    assert_eq!(c["isolation"], "process");
    assert_eq!(
        c["enforced_preview"]["isolation"]["backend"],
        "sandbox-exec"
    );
    assert_eq!(c["gaps"][0]["text"], "can't cap memory");

    // The start itself holds to the policy, not only the check; nothing is
    // created.
    let e = w.start(&w.aiko, json!({})).unwrap_err();
    assert!(e.to_string().contains("no network"), "{e}");
    let floor = |f: Value| {
        let mut r = json!({"action": "agent_policy_set", "agent": "*"});
        for (k, v) in f.as_object().unwrap() {
            r[k] = v.clone();
        }
        ok(&w.aiko, r);
    };
    floor(json!({"max_minutes": 30}));
    let e = w.start(&w.aiko, json!({"minutes": 45})).unwrap_err();
    assert!(e.to_string().contains("at most 30 minutes"), "{e}");
    // The space's policy names other credentials, not the AI's key.
    let e = w.start(&w.aiko, json!({"minutes": 10})).unwrap_err();
    assert!(e.to_string().contains("doesn't name"), "{e}");
    assert!(w.fake.creates.lock().unwrap().is_empty());
}
