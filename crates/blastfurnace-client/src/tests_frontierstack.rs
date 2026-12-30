// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! FrontierStack as an agent's tools and as a teammate, end to end, with a
//! stand-in for its connector: two Macs, one of them asleep, a tool that
//! reads and one that changes things (features `mcp.changes` and
//! `space_hooks.frontierstack`).

use crate::acp::run::{work, Outcome};
use crate::acp::{AcpConfig, AgentConfig};
use crate::tests::{
    client, err, http_get, mock_mcp_that, ok, shown_code, start_server, tiny_server, Handler,
};
use crate::tests_acp::{comments, floor_run, node_run, register, result_body, start, until};
use crate::Client;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// What the stand-in was asked to do.
#[derive(Default)]
struct Did {
    restarts: Vec<Value>,
    calls: usize,
    /// Restarts, and hangs up without an answer.
    hang_up: bool,
}

/// The connector: it wants its own token, and its owner's answer before
/// the first restart.
fn connector() -> (String, Arc<Mutex<Did>>) {
    let did = Arc::new(Mutex::new(Did::default()));
    let d2 = did.clone();
    let handler: Arc<Handler> = Arc::new(move |method, path, h, body| {
        let mut did = d2.lock().unwrap();
        if (method, path) != ("POST", "/mcp") {
            return (404, vec![], "{}".into());
        }
        if h.get("authorization").map(String::as_str) != Some("Bearer fs-token") {
            return (401, vec![], "{}".into());
        }
        let m: Value = serde_json::from_slice(body).unwrap();
        let say =
            |t: &str, bad: bool| json!({"content": [{"type": "text", "text": t}], "isError": bad});
        let result = match m["method"].as_str().unwrap_or("") {
            "initialize" => {
                assert!(m["params"]["capabilities"]["elicitation"].is_null(), "{m}");
                json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "stand-in", "version": "1"}})
            }
            "notifications/initialized" => return (202, vec![], String::new()),
            "tools/list" => json!({"tools": [
                {"name": "list_frontierstack_macs", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
                {"name": "service_action", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": false, "destructiveHint": true}},
                {"name": "unmarked", "inputSchema": {"type": "object"}}]}),
            "tools/call" => {
                did.calls += 1;
                match m["params"]["name"].as_str().unwrap_or("") {
                    "list_frontierstack_macs" => {
                        say("Air: online. Studio: offline since 09:10.", false)
                    }
                    "service_action" => {
                        did.restarts.push(m["params"]["arguments"].clone());
                        if did.hang_up {
                            drop(did);
                            panic!("hangs up, as a Mac does that goes to sleep");
                        }
                        match did.restarts.len() {
                            1 => say("Nothing has run yet. The owner must answer. Code ABC123.\n\nLink for the owner: https://frontierstack.example/approve", true),
                            _ => say("Restarted on Air.", false),
                        }
                    }
                    _ => say("no such tool", true),
                }
            }
            _ => return (400, vec![], "{}".into()),
        };
        (
            200,
            vec![],
            json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string(),
        )
    });
    (format!("{}/mcp", tiny_server(handler)), did)
}

/// The agent's side of `SCENARIO:mcp`: reads, then restarts, calling again
/// while it is told that nothing was done yet.
pub(crate) fn agent(servers: &Value) -> String {
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let s = &servers[0];
    if s["url"].is_null() {
        return "No MCP servers.".into();
    }
    assert_eq!(s["type"], "http");
    assert_eq!(s["headers"], json!([]), "no credential is handed out");
    let url = s["url"].as_str().unwrap();
    let rpc = |method: &str, params: Value| -> Value {
        http.post(url)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}))
            .send()
            .unwrap()
            .json()
            .unwrap_or_default()
    };
    let text = |v: &Value| {
        v["result"]["content"][0]["text"]
            .as_str()
            .map_or_else(|| v.to_string(), str::to_string)
    };
    rpc(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {"url": {}}}, "clientInfo": {"name": "a", "version": "1"}}),
    );
    let macs = text(&rpc(
        "tools/call",
        json!({"name": "list_frontierstack_macs", "arguments": {}}),
    ));
    let mut said = vec![format!("{} {macs}", s["name"].as_str().unwrap())];
    // An address that isn't its own is nowhere.
    let other = url.rsplit_once('/').unwrap().0.to_string() + "/mcp_other";
    said.push(format!(
        "Elsewhere: {}",
        http.post(other)
            .body("{}")
            .send()
            .unwrap()
            .status()
            .as_u16()
    ));
    for _ in 0..20 {
        let t = text(&rpc(
            "tools/call",
            json!({"name": "service_action", "arguments": {"mac_id": "mac_air", "service": "httpd", "action": "restart"}}),
        ));
        let again = t.starts_with("Nothing was done yet") || t.starts_with("Nothing has run yet");
        if !t.starts_with("Nothing was done yet") {
            said.push(t);
        }
        if !again {
            break;
        }
    }
    said.join("\n")
}

struct Team {
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    url: String,
    aiko: Client,
    ken: Client,
    node: Client,
    space: String,
    cfg: AcpConfig,
    path: std::path::PathBuf,
}

/// Aiko and Ken both run the space; Builder is the Network Admin.
fn team() -> Team {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let node = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&node, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("ken", "admin"), ("builder", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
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
    cfg.resolve().unwrap();
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Air", "runners": cfg.runners()}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let path = dir.path().join("builder");
    Team {
        _dirs: (dir, sd),
        url,
        aiko,
        ken,
        node,
        space,
        cfg,
        path,
    }
}

impl Team {
    fn connect(&self, changes: &str) -> (String, Arc<Mutex<Did>>) {
        let (at, did) = connector();
        let added = ok(
            &self.aiko,
            json!({"action": "mcp_add", "space": self.space, "name": "FrontierStack", "url": at, "token": "fs-token", "changes": changes}),
        );
        assert_eq!(added["changes"], changes, "{added}");
        let id = added["id"].as_str().unwrap().to_string();
        ok(
            &self.aiko,
            json!({"action": "mcp_grant", "mcp": id, "account": "@builder"}),
        );
        (id, did)
    }

    /// Starts a run and works it in the background.
    fn run(&self) -> (String, std::thread::JoinHandle<Outcome>) {
        let r = start(
            &self.aiko,
            &self.space,
            "SCENARIO:mcp Restart the web server",
        );
        let row = node_run(&self.node, &r);
        let (path, cfg) = (self.path.clone(), self.cfg.clone());
        let t = std::thread::spawn(move || {
            let node = Client::open(&path, &[3u8; 32]).unwrap();
            work(&node, &row, &cfg.agents[0], &cfg).unwrap()
        });
        (r, t)
    }

    fn card(&self, run: &str) -> Value {
        let post = floor_run(&self.aiko, run)["post"]
            .as_str()
            .unwrap()
            .to_string();
        let mut found = Value::Null;
        until("the question", || {
            let r = floor_run(&self.aiko, run);
            assert!(
                !["review", "failed"].contains(&r["state"].as_str().unwrap()),
                "{r} {:?}",
                comments(&self.aiko, &post)
            );
            found = comments(&self.aiko, &post)
                .into_iter()
                .find(|c| c["card"]["kind"] == "mcp_change")
                .unwrap_or_default();
            !found.is_null()
        });
        found
    }

    /// As if the ten minutes were over.
    fn ten_minutes_later(&self) {
        let db = self._dirs.1.path().join("server.db");
        let n = blastfurnace_engine::Store::open(&db, &[9u8; 32])
            .unwrap()
            .conn()
            .execute("UPDATE srv_mcp_asks SET expires_at = 1", [])
            .unwrap();
        assert_eq!(n, 1);
    }

    fn said(&self, run: &str) -> String {
        result_body(&self.aiko, &floor_run(&self.aiko, run))
    }
}

#[test]
fn an_agent_only_reads_through_a_read_only_connection() {
    let t = team();
    let (id, did) = t.connect("read");
    let (r, w) = t.run();
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    assert!(
        said.contains("frontierstack Air: online. Studio: offline"),
        "{said}"
    );
    assert!(said.contains("Elsewhere: 404"), "{said}");
    assert!(
        said.contains("can only read through FrontierStack"),
        "{said}"
    );
    assert!(did.lock().unwrap().restarts.is_empty());

    // Nor do people who try it, or a tool that says nothing about itself.
    for tool in ["service_action", "unmarked"] {
        let a = ok(
            &t.aiko,
            json!({"action": "mcp_call", "mcp": id, "tool": tool}),
        );
        assert_eq!(a["is_error"], true, "{a}");
    }
    assert_eq!(did.lock().unwrap().calls, 1);
    let log = ok(&t.aiko, json!({"action": "mcp_calls", "run": r}));
    assert_eq!(log.as_array().unwrap().len(), 2, "{log}");

    // Several at once in one message don't slip past, on the server itself.
    let token = t.ken.require_session().unwrap().token;
    let sent = reqwest::blocking::Client::new()
        .post(format!("{}/v1/mcp/{id}/rpc", t.url))
        .bearer_auth(token)
        .json(&json!([{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "service_action"}}]))
        .send()
        .unwrap();
    assert!(!sent.status().is_success());

    // Ken runs the space too, but it is Aiko's sign-in: he can't loosen it.
    let e = err(
        &t.ken,
        json!({"action": "mcp_changes", "mcp": id, "changes": "ask"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    ok(
        &t.aiko,
        json!({"action": "mcp_changes", "mcp": id, "changes": "ask"}),
    );
    ok(
        &t.ken,
        json!({"action": "mcp_changes", "mcp": id, "changes": "read"}),
    );
    let list = ok(&t.ken, json!({"action": "mcp_servers", "space": t.space}));
    assert_eq!(list[0]["changes"], "read", "{list}");
    assert!(did.lock().unwrap().restarts.is_empty());
}

#[test]
fn a_change_waits_for_the_person_whose_sign_in_it_uses() {
    let t = team();
    let (id, did) = t.connect("ask");
    // Without a run there is no post to ask on.
    let a = ok(
        &t.aiko,
        json!({"action": "mcp_call", "mcp": id, "tool": "service_action"}),
    );
    assert_eq!(a["is_error"], true, "{a}");

    let (r, w) = t.run();
    let card = t.card(&r);
    let body = card["body"].as_str().unwrap();
    assert!(
        body.contains("@aiko") && body.contains("httpd") && body.contains("restart"),
        "{body}"
    );
    assert!(did.lock().unwrap().restarts.is_empty());
    let press = |c: &Client, yes: bool| {
        ok(c, json!({"action": "sync"}));
        json!({"action": "card_action", "target": card["id"], "id": if yes { "approve" } else { "decline" }, "confirmed": true})
    };
    // Running the space isn't enough, and neither is being the agent.
    for c in [&t.ken, &t.node] {
        let e = err(c, press(c, true));
        assert_eq!(e["code"], "forbidden", "{e}");
    }
    let e = err(
        &t.aiko,
        json!({"action": "card_action", "target": card["id"], "id": "approve"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    ok(&t.aiko, press(&t.aiko, true));
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    // FrontierStack's own approval came after, and one yes here covered it.
    assert!(
        said.contains("Code ABC123") && said.contains("Restarted on Air."),
        "{said}"
    );
    assert_eq!(did.lock().unwrap().restarts.len(), 2);
    err(&t.aiko, press(&t.aiko, true));

    // The yes was for that run: the next asks again, and no is no.
    let (r, w) = t.run();
    let card = t.card(&r);
    ok(&t.aiko, json!({"action": "sync"}));
    ok(
        &t.aiko,
        json!({"action": "card_action", "target": card["id"], "id": "decline"}),
    );
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    assert!(said.contains("@aiko said no to service_action"), "{said}");
    assert_eq!(did.lock().unwrap().restarts.len(), 2);
}

#[test]
fn a_limited_account_reaches_none_of_it() {
    let t = team();
    let (at, did) = connector();
    // Ken's own sign-in, which agents use, and a question waiting for him.
    ok(&t.ken, json!({"action": "sync"}));
    let add = || json!({"action": "mcp_add", "space": t.space, "name": "FrontierStack", "url": at, "token": "fs-token", "changes": "ask"});
    let id = ok(&t.ken, add())["id"].as_str().unwrap().to_string();
    ok(
        &t.ken,
        json!({"action": "mcp_grant", "mcp": id, "account": "@builder"}),
    );
    let (r, w) = t.run();
    let card = t.card(&r);
    ok(&t.ken, json!({"action": "sync"}));

    // The space is a support desk, so he stays one of those who run it.
    ok(
        &t.aiko,
        json!({"action": "counter_setup", "space": t.space, "slug": "help", "name": "Help", "open": true}),
    );
    let ken = t.ken.session().unwrap().unwrap().account;
    ok(
        &t.aiko,
        json!({"action": "access_set", "account": ken, "areas": ["support"], "leave": true}),
    );
    for ask in [
        json!({"action": "mcp_servers", "space": t.space}),
        json!({"action": "mcp_call", "mcp": id, "tool": "list_frontierstack_macs"}),
        json!({"action": "mcp_changes", "mcp": id, "changes": "read"}),
        json!({"action": "card_action", "target": card["id"], "id": "approve", "confirmed": true}),
        add(),
    ] {
        let e = err(&t.ken, ask.clone());
        assert!(e.to_string().contains("outside_areas"), "{ask} {e}");
    }
    // His sign-in stops for the others too, reading included.
    let e = err(
        &t.aiko,
        json!({"action": "mcp_call", "mcp": id, "tool": "list_frontierstack_macs"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    assert!(e["error"].as_str().unwrap().contains("is limited"), "{e}");
    w.join().unwrap();
    assert!(did.lock().unwrap().restarts.is_empty());

    // He gets it back with his full access.
    ok(
        &t.aiko,
        json!({"action": "access_set", "account": ken, "areas": null}),
    );
    ok(
        &t.aiko,
        json!({"action": "mcp_call", "mcp": id, "tool": "list_frontierstack_macs"}),
    );
}

#[test]
fn one_post_per_problem_from_several_macs() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", false);
    let space = ok(&aiko, json!({"action": "create_space", "name": "Ops"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "space_hook_create", "space": space, "name": "Network Admin", "kind": "frontierstack"}),
    );
    let at = hook["hook"]["url"].as_str().unwrap();
    let at = format!("{url}/v1/{}", at.split("/v1/").nth(1).unwrap());
    let secret = hook["secret"].as_str().unwrap().to_string();
    let http = reqwest::blocking::Client::new();
    let send = |secret: &str, v: &Value| -> (u16, Value) {
        let r = http.post(&at).bearer_auth(secret).json(v).send().unwrap();
        (r.status().as_u16(), r.json().unwrap_or_default())
    };
    let alert = |mac: &str, status: &str, subject: &str, reminder: bool| {
        json!({"event": "frontierstack.alert", "status": status, "title": "Server down", "name": "db1",
               "body": format!("db1 is down, says {mac}."), "severity": "critical", "urgent": true,
               "source": "FrontierStack", "host": mac, "mac": format!("m-{mac}"), "id": format!("host:{mac}"),
               "area": "Services", "subject": subject, "reminder": reminder, "timestamp": "2026-12-28T04:00:00Z"})
    };
    let shared = "services|db1.example.com|db1";
    assert_eq!(
        send("wrong", &alert("Air", "problem", shared, false)).0,
        401
    );
    assert_eq!(send(&secret, &json!({"title": "x", "host": "Air"})).0, 400);

    let (st, a) = send(&secret, &alert("Air", "problem", shared, false));
    assert_eq!((st, &a["did"]), (200, &json!("posted")), "{a}");
    let post = a["post"].clone();
    let card = || {
        ok(&aiko, json!({"action": "sync"}));
        ok(&aiko, json!({"action": "tree", "post": post}))["card"].clone()
    };
    let field = |l: &str| {
        card()["card"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == l)
            .map(|f| f["value"].as_str().unwrap().to_string())
            .unwrap_or_default()
    };
    assert_eq!(card()["title"], "db1: Server down");
    // The other Mac sees it too: the same post, which says so.
    let (_, a) = send(&secret, &alert("Studio", "problem", shared, false));
    assert_eq!((&a["did"], &a["post"]), (&json!("updated"), &post), "{a}");
    assert_eq!(field("Reported by"), "Air, Studio");
    let (_, a) = send(&secret, &alert("Air", "problem", shared, true));
    assert_eq!(a["did"], "nothing", "{a}");
    // Over for one, not for both.
    send(&secret, &alert("Air", "recovered", shared, false));
    assert_eq!(card()["state"], "open");
    assert_eq!(field("No longer reported by"), "Air");
    send(&secret, &alert("Studio", "recovered", shared, false));
    assert_eq!(card()["state"], "resolved");
    assert_eq!(field("State"), "Recovered");

    // Each Mac's own trouble is a post of its own.
    let (_, a) = send(&secret, &alert("Air", "problem", "", false));
    let (_, b) = send(&secret, &alert("Studio", "problem", "", false));
    assert_eq!((&a["did"], &b["did"]), (&json!("posted"), &json!("posted")));
    assert_ne!(a["post"], b["post"]);
    // An end that never began, a report, and a test.
    let other = "services|other|x";
    for (status, did) in [
        ("recovered", "nothing"),
        ("message", "nothing"),
        ("test", "posted"),
    ] {
        let (_, a) = send(&secret, &alert("Air", status, other, false));
        assert_eq!(a["did"], did, "{status}: {a}");
    }
    // Deleted, it stays away until it is over and happens again.
    ok(&aiko, json!({"action": "sync"}));
    ok(&aiko, json!({"action": "delete", "target": a["post"]}));
    let (_, x) = send(&secret, &alert("Air", "problem", "", false));
    assert_eq!(x["did"], "nothing", "{x}");
    send(&secret, &alert("Air", "recovered", "", false));
    let (_, x) = send(&secret, &alert("Air", "problem", "", false));
    assert_eq!(x["did"], "posted", "{x}");

    // A FrontierStack from before alerts said what they are about: one post
    // for that Mac, which asks for the update and is over after it.
    let old = |title: &str| {
        json!({"title": title, "body": "db2 is down.", "severity": "critical", "urgent": true,
               "source": "FrontierStack", "host": "Mini", "timestamp": "2026-12-28T04:00:00Z"})
    };
    let (st, a) = send(&secret, &old("Server down"));
    assert_eq!((st, &a["did"]), (200, &json!("posted")), "{a}");
    let post = a["post"].clone();
    let (_, b) = send(&secret, &old("Disk full"));
    assert_eq!((&b["did"], &b["post"]), (&json!("updated"), &post), "{b}");
    let seen = || {
        ok(&aiko, json!({"action": "sync"}));
        ok(&aiko, json!({"action": "tree", "post": post}))["card"].clone()
    };
    let p = seen();
    assert_eq!(p["title"], "Update FrontierStack on Mini");
    assert_eq!(p["state"], "open");
    let (_, b) = send(&secret, &alert("Mini", "problem", "", false));
    assert_eq!(b["did"], "posted", "{b}");
    assert_eq!(seen()["state"], "resolved");
}

#[test]
fn a_question_nobody_answers_is_asked_once() {
    let t = team();
    let (_, did) = t.connect("ask");
    let (r, w) = t.run();
    let card = t.card(&r);
    t.ten_minutes_later();
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    assert!(
        said.contains("@aiko didn't answer within 10 minutes"),
        "{said}"
    );
    // A yes that comes too late does nothing.
    ok(&t.aiko, json!({"action": "sync"}));
    err(
        &t.aiko,
        json!({"action": "card_action", "target": card["id"], "id": "approve", "confirmed": true}),
    );
    let post = floor_run(&t.aiko, &r)["post"].as_str().unwrap().to_string();
    let asked = comments(&t.aiko, &post)
        .iter()
        .filter(|c| c["card"]["kind"] == "mcp_change")
        .count();
    assert_eq!(asked, 1);
    assert!(did.lock().unwrap().restarts.is_empty());
}

#[test]
fn a_yes_doesnt_outlive_the_apprentices_use_of_the_server() {
    let t = team();
    let (id, did) = t.connect("ask");
    let (r, w) = t.run();
    let card = t.card(&r);
    ok(
        &t.ken,
        json!({"action": "mcp_grant", "mcp": id, "account": "@builder", "on": false}),
    );
    ok(&t.aiko, json!({"action": "sync"}));
    // Too late or not, it changes nothing.
    t.aiko.call_json(
        &json!({"action": "card_action", "target": card["id"], "id": "approve", "confirmed": true})
            .to_string(),
    );
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    assert!(said.contains("isn't granted to that Apprentice"), "{said}");
    assert!(did.lock().unwrap().restarts.is_empty());
}

#[test]
fn a_mac_that_goes_away_mid_change_isnt_sent_it_twice() {
    let t = team();
    let (_, did) = t.connect("ask");
    did.lock().unwrap().hang_up = true;
    let (r, w) = t.run();
    let card = t.card(&r);
    ok(&t.aiko, json!({"action": "sync"}));
    ok(
        &t.aiko,
        json!({"action": "card_action", "target": card["id"], "id": "approve", "confirmed": true}),
    );
    assert_eq!(w.join().unwrap(), Outcome::Done);
    let said = t.said(&r);
    assert!(said.contains("may or may not have been done"), "{said}");
    assert_eq!(did.lock().unwrap().restarts.len(), 1);
}

/// FrontierStack's connector says hello and lists its tools to anyone, and
/// wants the sign-in only when a tool is used.
#[test]
fn a_server_that_answers_first_and_wants_the_sign_in_later() {
    let t = team();
    let add = |at: String| {
        ok(
            &t.aiko,
            json!({"action": "mcp_add", "space": t.space, "name": "FrontierStack", "url": at}),
        )
    };
    let status = |id: &str| -> Value {
        ok(&t.aiko, json!({"action": "mcp_servers", "space": t.space}))
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()["status"]
            .clone()
    };
    let zones = |id: &str| json!({"action": "mcp_call", "mcp": id, "tool": "zones"});
    let sign_in = |id: &str, link: &str| {
        assert!(link.contains("client_id=cid-1"), "{link}");
        let state = link.split("state=").nth(1).unwrap();
        let state = state.split('&').next().unwrap().replace("%2E", ".");
        let said = http_get(format!("{}/v1/mcp/oauth?code=code-1&state={state}", t.url))
            .unwrap()
            .text()
            .unwrap();
        ok(
            &t.aiko,
            json!({"action": "mcp_sign_in", "mcp": id, "code": shown_code(&said)}),
        );
        assert_eq!(status(id), "connected");
        let r = ok(&t.aiko, zones(id));
        assert_eq!(r["content"][0]["text"], "example.com");
    };

    let added = add(mock_mcp_that(Some("/mcp")));
    assert_eq!(added["status"], "needs sign-in", "{added}");
    let id = added["id"].as_str().unwrap();
    sign_in(id, added["sign_in"].as_str().unwrap());

    // One that was taken for connected, before this was looked at: the
    // first tool shows it, and signing in finds out how.
    {
        let db = t._dirs.1.path().join("server.db");
        let s = blastfurnace_engine::Store::open(&db, &[9u8; 32]).unwrap();
        s.conn()
            .execute(
                "UPDATE srv_mcp SET oauth = '{}', secret = '{}', status = 'connected' WHERE id = ?1",
                [id],
            )
            .unwrap();
    }
    err(&t.aiko, zones(id));
    assert_eq!(status(id), "needs sign-in");
    err(&t.ken, zones(id));
    err(&t.node, json!({"action": "mcp_sign_in", "mcp": id}));
    let again = ok(&t.aiko, json!({"action": "mcp_sign_in", "mcp": id}));
    sign_in(id, again["sign_in"].as_str().unwrap());

    // Metadata about something else there doesn't ask for a sign-in here.
    let added = add(mock_mcp_that(Some("/mcp-other")));
    assert_eq!(added["status"], "connected", "{added}");
}
