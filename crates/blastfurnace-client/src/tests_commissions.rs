// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Commissions end to end: a real server, people, an agent and its node.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

fn text(v: &Value) -> String {
    v.as_str().unwrap().to_string()
}

fn get(c: &Client, id: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "commissions", "commission": id}))[0].clone()
}

fn start(c: &Client, space: &str, cm: &str, ask: &str) -> (String, String) {
    let v = ok(
        c,
        json!({"action": "agent_start", "space": space, "ask": ask, "agents": ["@builder"], "commission": cm}),
    );
    assert_eq!(v["commission"], cm);
    (text(&v["runs"][0]), text(&v["post"]))
}

fn set(run: &str, post: &str, state: &str) -> Value {
    json!({"action": "run", "run": run, "post": post, "agent": "builder", "state": state})
}

fn finish(node: &Client, run: &str, post: &str) {
    ok(node, json!({"action": "sync"}));
    ok(node, set(run, post, "running"));
    let c = ok(
        node,
        json!({"action": "comment", "post": post, "body": "All done"}),
    );
    let mut done = set(run, post, "done");
    done["result_comment"] = c["comment"].clone();
    ok(node, done);
}

fn node_state(node: &Client, run: &str) -> String {
    ok(node, json!({"action": "sync"}));
    ok(node, json!({"action": "node_runs"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .map(|r| text(&r["state"]))
        .unwrap_or_default()
}

#[test]
fn commissions_end_to_end() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let [aiko, ken, mai, builder, yuki] =
        ["aiko", "ken", "mai", "builder", "yuki"].map(|h| client(&dir, h));
    for (c, h) in [
        (&aiko, "aiko"),
        (&ken, "ken"),
        (&mai, "mai"),
        (&yuki, "yuki"),
    ] {
        register(c, &url, h, false);
    }
    register(&builder, &url, "builder", true);
    let space = text(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
        )["space"],
    );
    for (h, role) in [("ken", "member"), ("mai", "member"), ("builder", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    ok(&builder, json!({"action": "sync"}));
    ok(
        &builder,
        json!({"action": "offer_node", "name": "Build Mac", "runners": ["claude-code"]}),
    );
    for c in [&ken, &mai, &aiko] {
        ok(c, json!({"action": "sync"}));
    }

    // Ken makes one; Aiko's home post and owner can be given by handle.
    let cm = text(
        &ok(
            &ken,
            json!({"action": "commission", "space": space, "title": "Version 2", "brief": "Ship it by Friday"}),
        )["commission"],
    );
    let v = get(&ken, &cm);
    assert_eq!(v["status"], "empty", "{v}");
    assert_eq!(v["owner"]["handle"], "ken");
    assert_eq!(v["space_name"], "Osaka app");
    assert_eq!(v["can_manage"], true);

    // Runs start in it, in the same go, and say which one they're in.
    let (r1, p1) = start(&ken, &space, &cm, "Write the notes");
    let (r2, p2) = {
        ok(&mai, json!({"action": "sync"}));
        start(&mai, &space, &cm, "Draw the icon")
    };
    let v = get(&ken, &cm);
    assert_eq!(
        (v["status"].clone(), v["counts"]["queued"].clone()),
        (json!("queued"), json!(2))
    );
    let runs = ok(&ken, json!({"action": "runs", "commission": cm}));
    assert_eq!(runs.as_array().unwrap().len(), 2);
    assert_eq!(
        runs[0]["commission"],
        json!({"id": cm, "title": "Version 2"})
    );

    // Pause: Ken's own only, and it says whose it couldn't.
    let out = ok(
        &ken,
        json!({"action": "commission_control", "commission": cm, "do": "pause"}),
    );
    assert_eq!(out["changed"], json!([r1]), "{out}");
    assert_eq!(out["refused"][0]["run"], r2);
    assert!(out["refused"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("who asked"));
    assert_eq!(node_state(&builder, &r1), "paused");
    assert_eq!(node_state(&builder, &r2), "queued");
    let out = ok(
        &ken,
        json!({"action": "commission_control", "commission": cm, "do": "resume"}),
    );
    assert_eq!(
        (&out["changed"], &out["refused"]),
        (&json!([r1]), &json!([]))
    );

    // Mai has no say over the commission; Yuki doesn't see there is one.
    for req in [
        json!({"action": "commission", "commission": cm, "title": "Mine"}),
        json!({"action": "commission_control", "commission": cm, "do": "stop"}),
        json!({"action": "commission_review", "commission": cm, "verdict": "accept"}),
        json!({"action": "commission_run", "commission": cm, "run": r1, "on": false}),
    ] {
        let e = err(&mai, req.clone());
        assert_eq!(e["code"], "forbidden", "{req}: {e}");
        let e = err(&yuki, req.clone());
        assert_eq!(e["code"], "not_found", "{req}: {e}");
    }
    assert_eq!(ok(&yuki, json!({"action": "commissions"})), json!([]));

    // Accepting waits for the work.
    let e = err(
        &ken,
        json!({"action": "commission_review", "commission": cm, "verdict": "accept"}),
    );
    assert!(e.to_string().contains("aren't finished"), "{e}");

    // The node picks r2 up, and Ken stops the commission before it signs
    // that it started: the server refuses, so it never does.
    let gate = ok(&builder, json!({"action": "ai_borrow_check", "run": r2}));
    assert_eq!(gate["allowed"], true, "{gate}");
    let out = ok(
        &ken,
        json!({"action": "commission_control", "commission": cm, "do": "stop"}),
    );
    assert_eq!(out["changed"], json!([r1]), "{out}");
    assert_eq!(out["refused"][0]["run"], r2, "{out}");
    let e = err(&builder, set(&r2, &p2, "running"));
    assert!(e.to_string().contains("commission is stopped"), "{e}");
    // When it comes back it holds the run, and asking says to wait.
    assert_eq!(node_state(&builder, &r2), "paused");
    let gate = ok(&builder, json!({"action": "ai_borrow_check", "run": r2}));
    assert_eq!(
        (&gate["allowed"], &gate["wait"]),
        (&json!(false), &json!(true))
    );
    let v = get(&mai, &cm);
    assert_eq!(v["status"], "stopped");
    assert_eq!(v["stopped"]["by"]["handle"], "ken");
    assert_eq!(v["stopped"]["can_resume"], false);
    let held = v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == r2)
        .unwrap();
    assert_eq!(held["held"], true);
    // Mai can't start another there (that would resume it).
    let e = err(
        &mai,
        json!({"action": "agent_start", "space": space, "ask": "More", "agents": ["builder"], "commission": cm}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    // Ken's new run does resume it; his cancelled one is retried, the same run.
    let (r3, p3) = start(&ken, &space, &cm, "Check the links");
    let v = get(&ken, &cm);
    assert!(v.get("stopped").is_none(), "{v}");
    ok(
        &ken,
        json!({"action": "run_control", "run": r1, "do": "retry"}),
    );
    let v = get(&ken, &cm);
    assert_eq!(v["runs"].as_array().unwrap().len(), 3);
    assert_eq!(v["counts"]["queued"], 3);

    for (r, p) in [(&r1, &p1), (&r2, &p2), (&r3, &p3)] {
        finish(&builder, r, p);
    }
    let v = get(&ken, &cm);
    assert_eq!(v["status"], "review", "{v}");
    assert_eq!(v["review"]["state"], "pending");

    // Sent back: the one named, queued again with the note.
    let out = ok(
        &ken,
        json!({"action": "commission_review", "commission": cm, "verdict": "send_back",
               "runs": [r3], "note": "Two links are dead"}),
    );
    assert_eq!(out["reviewed"], json!([r3]), "{out}");
    let v = get(&ken, &cm);
    assert_eq!(v["status"], "queued", "{v}");
    assert_eq!(v["review"]["state"], "sent_back");
    assert_eq!(v["review"]["note"], "Two links are dead");
    finish(&builder, &r3, &p3);

    // An agent can't: not with its own account, nor through MCP with a
    // person's, where it may only look.
    get(&builder, &cm);
    let e = err(
        &builder,
        json!({"action": "commission_review", "commission": cm, "verdict": "accept"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    let e = err(
        &builder,
        json!({"action": "commission", "space": space, "title": "Mine"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    let tools = crate::mcp::tools();
    let named = |n: &str| tools.iter().find(|t| t["name"] == n);
    assert!(named("commissions").is_some());
    for n in [
        "commission",
        "commission_run",
        "commission_control",
        "commission_review",
    ] {
        assert!(named(n).is_none(), "{n}");
    }
    assert!(named("agent_start").unwrap()["inputSchema"]["properties"]
        .get("commission")
        .is_none());
    let called = crate::mcp::handle(
        &ken,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "agent_start",
            "arguments": {"space": space, "ask": "x", "agents": ["builder"], "commission": cm}}}),
        &crate::mcp::Access {
            grants: crate::capability::Grants::all(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(called["result"]["isError"], true, "{called}");

    // Ken accepts: his own results are accepted with it, Mai's is hers.
    let out = ok(
        &ken,
        json!({"action": "commission_review", "commission": cm, "verdict": "accept", "note": "Good"}),
    );
    let mut reviewed: Vec<String> = out["reviewed"]
        .as_array()
        .unwrap()
        .iter()
        .map(text)
        .collect();
    reviewed.sort();
    let mut mine = vec![r1.clone(), r3.clone()];
    mine.sort();
    assert_eq!(reviewed, mine, "{out}");
    assert_eq!(out["refused"][0]["run"], r2);
    assert_eq!(get(&ken, &cm)["status"], "review");
    ok(&mai, json!({"action": "sync"}));
    ok(
        &mai,
        json!({"action": "run_review", "run": r2, "verdict": "accept"}),
    );
    let v = get(&ken, &cm);
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(v["review"]["state"], "accepted");
    assert_eq!(v["review"]["by"]["handle"], "ken");

    // Put away, it's listed only when asked for.
    ok(
        &ken,
        json!({"action": "commission", "commission": cm, "archived": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(ok(&ken, json!({"action": "commissions"})), json!([]));
    assert_eq!(
        ok(&ken, json!({"action": "commissions", "archived": true}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn commissions_over_http() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let builder = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&builder, &url, "builder", true);
    let space = text(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Web", "kind": "closed"}),
        )["space"],
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "builder", "role": "agent"}),
    );
    let sess = aiko.require_session().unwrap();
    // Signs what an answer asks for, as the web client does.
    let sign = |out: &Value| {
        for x in out["sign"].as_array().unwrap() {
            let op = serde_json::from_value(x["op"].clone()).unwrap();
            aiko.submit_now(x["space"].as_str().unwrap(), op).unwrap();
        }
    };
    let post = |path: &str, b: Value| {
        let v = aiko.post(&sess, path, &b).unwrap();
        sign(&v);
        v
    };
    let cm = text(
        &post(
            "/v1/commissions",
            json!({"space": space, "title": "From the web"}),
        )["commission"],
    );
    let v = post(
        "/v1/agents/start",
        json!({"space": space, "ask": "Go", "agents": ["builder"], "commission": cm}),
    );
    let run = text(&v["runs"][0]);
    let control = |what: &str| {
        post(
            &format!("/v1/commissions/{cm}/control"),
            json!({ "do": what }),
        )
    };
    // The stop first, then the runs.
    let v = control("stop");
    assert_eq!(v["again"], true, "{v}");
    assert_eq!(v["sign"].as_array().unwrap().len(), 1);
    let v = control("stop");
    assert_eq!(v["changed"], json!([run]), "{v}");
    let list = aiko
        .get(
            &sess,
            &format!("/v1/commissions?space={space}&status=stopped"),
            std::time::Duration::from_secs(20),
        )
        .unwrap();
    assert_eq!(list["commissions"][0]["counts"]["stopped"], 1, "{list}");
    let v = post(
        &format!("/v1/commissions/{cm}/runs"),
        json!({"runs": [run], "on": false}),
    );
    assert_eq!(v["sign"].as_array().unwrap().len(), 1, "{v}");
    let e = aiko
        .post(
            &sess,
            &format!("/v1/commissions/{cm}/review"),
            &json!({"verdict": "accept"}),
        )
        .unwrap_err();
    assert!(e.to_string().contains("no runs"), "{e}");
}

/// In an encrypted space the members read the words; the server holds the
/// shape (which runs, whose, stopped or not) and still enforces a stop.
#[test]
fn commissions_in_an_encrypted_space() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let builder = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&builder, &url, "builder", true);
    let space = text(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
        )["space"],
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "builder", "role": "agent"}),
    );
    for c in [&aiko, &builder, &aiko] {
        ok(c, json!({"action": "sync"}));
    }
    let cm = text(
        &ok(
            &aiko,
            json!({"action": "commission", "space": space, "title": "Operation tango", "brief": "foxtrot by noon"}),
        )["commission"],
    );
    let (run, post) = start(&aiko, &space, &cm, "Begin");
    let v = get(&builder, &cm);
    assert_eq!(v["title"], "Operation tango", "{v}");
    assert_eq!(v["brief"], "foxtrot by noon");
    ok(
        &aiko,
        json!({"action": "commission_control", "commission": cm, "do": "stop"}),
    );
    // Cancelled, and nothing put there starts either.
    let e = err(&builder, set(&run, &post, "running"));
    assert_eq!(e["code"], "forbidden", "{e}");
    let v = get(&builder, &cm);
    assert_eq!(
        (&v["title"], &v["status"]),
        (&json!("Operation tango"), &json!("stopped"))
    );
    ok(
        &aiko,
        json!({"action": "commission_control", "commission": cm, "do": "resume"}),
    );
    ok(
        &aiko,
        json!({"action": "run_control", "run": run, "do": "retry"}),
    );
    finish(&builder, &run, &post);
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "commission_review", "commission": cm, "verdict": "accept", "note": "quebec is clear"}),
    );
    let v = get(&builder, &cm);
    assert_eq!(v["review"]["note"], "quebec is clear", "{v}");
    let held = super::tests_e2ee::server_text(sd.path());
    assert!(held.contains(&cm), "the server still has the commission");
    for word in ["tango", "foxtrot", "quebec"] {
        assert!(!held.contains(word), "the server can read {word}");
    }
}
