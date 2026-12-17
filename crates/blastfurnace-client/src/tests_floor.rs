// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Forge Floor end to end: a real server, people, two agents and a node.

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

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect()
}

fn one(c: &Client, run: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    let all = ok(c, json!({"action": "runs", "limit": 200}));
    all.as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .unwrap_or(Value::Null)
}

fn node_state(node: &Client, run: &str) -> Option<String> {
    ok(node, json!({"action": "sync"}));
    let runs = ok(node, json!({"action": "node_runs"}));
    runs.as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .map(|r| r["state"].as_str().unwrap().to_string())
}

#[test]
fn forge_floor_starts_controls_and_reviews_runs() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mai = client(&dir, "mai");
    let builder = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&mai, &url, "mai", false);
    register(&builder, &url, "builder", true);
    let checker = client(&dir, "checker");
    register(&checker, &url, "checker", true);

    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [
        ("ken", "member"),
        ("builder", "agent"),
        ("checker", "agent"),
    ] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    // Mai's own closed space, which Aiko can't read.
    let secret = ok(
        &mai,
        json!({"action": "create_space", "name": "Mai's", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &mai,
        json!({"action": "add_member", "space": secret, "handle": "builder", "role": "agent"}),
    );
    // The builder's Mac takes work in both.
    ok(&builder, json!({"action": "sync"}));
    let node = ok(
        &builder,
        json!({"action": "offer_node", "name": "Build Mac", "runners": ["claude-code"]}),
    )["node"]
        .as_str()
        .unwrap()
        .to_string();

    // Only agents can be started, and only ones in the space.
    ok(&aiko, json!({"action": "sync"}));
    err(
        &aiko,
        json!({"action": "agent_start", "space": space, "ask": "Hi", "agents": ["@ken"]}),
    );
    err(
        &mai,
        json!({"action": "agent_start", "space": secret, "ask": "Hi", "agents": ["@checker"]}),
    );

    // One ask, two agents: one Request post, one comment, two queued runs.
    let started = ok(
        &aiko,
        json!({"action": "agent_start", "space": space, "ask": "Fix the flaky login test\nIt fails one run in ten.",
               "agents": ["@builder", "checker"], "node": "any"}),
    );
    let post = started["post"].as_str().unwrap().to_string();
    let runs: Vec<String> = started["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect();
    assert_eq!(runs.len(), 2);
    assert_eq!(started["node"], node.as_str());
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["title"], "Fix the flaky login test");
    assert_eq!(tree["card"]["post_type"], "request");
    let comments = tree["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1, "{tree}");
    let ask = comments[0]["body"].as_str().unwrap();
    assert!(ask.starts_with("@builder @checker Fix"), "{ask}");
    let (r1, r2) = (runs[0].clone(), runs[1].clone());

    // Mai asks the builder something in her own space.
    let mine = ok(
        &mai,
        json!({"action": "agent_start", "space": secret, "ask": "Secret work", "agents": ["builder"]}),
    );
    let secret_run = mine["runs"][0].as_str().unwrap().to_string();

    // The listing: both queued, newest first, with node and runner; nothing
    // from Mai's space.
    let all = ok(&aiko, json!({"action": "runs"}));
    assert_eq!(ids(&all), vec![r2.clone(), r1.clone()], "{all}");
    let first = &all[1];
    assert_eq!(first["state"], "queued");
    assert_eq!(first["space_name"], "Osaka app");
    assert_eq!(first["post_title"], "Fix the flaky login test");
    assert_eq!(first["agent"]["handle"], "builder");
    assert_eq!(first["requested_by"]["handle"], "aiko");
    assert_eq!(first["node_name"], "Build Mac");
    assert_eq!(first["runner"], "claude-code");
    assert!(first.get("review").is_none());
    assert!(!ids(&all).contains(&secret_run));
    assert_eq!(
        ids(&ok(&mai, json!({"action": "runs", "space": secret}))),
        vec![secret_run.clone()]
    );
    // Filters and pages.
    assert_eq!(
        ok(&aiko, json!({"action": "runs", "state": "active"}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(ok(&aiko, json!({"action": "runs", "state": "done"}))
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        ids(&ok(&aiko, json!({"action": "runs", "agent": "@checker"}))),
        vec![r2.clone()]
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(
        ok(&ken, json!({"action": "runs"}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(ok(&ken, json!({"action": "runs", "mine": true}))
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        ok(
            &aiko,
            json!({"action": "runs", "mine": true, "space": space})
        )
        .as_array()
        .unwrap()
        .len(),
        2
    );
    let page1 = ok(&aiko, json!({"action": "runs", "limit": 1}));
    assert_eq!(ids(&page1), vec![r2.clone()]);
    let page2 = ok(
        &aiko,
        json!({"action": "runs", "limit": 1, "before": page1[0]["seq"]}),
    );
    assert_eq!(ids(&page2), vec![r1.clone()]);
    assert!(ok(
        &aiko,
        json!({"action": "runs", "limit": 1, "before": page2[0]["seq"]})
    )
    .as_array()
    .unwrap()
    .is_empty());
    err(&aiko, json!({"action": "runs", "state": "sleeping"}));

    // Ken neither asked, runs the space nor owns the node: refused.
    let e = err(
        &ken,
        json!({"action": "run_control", "run": r1, "do": "pause"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    // Nor can he sign the change himself.
    err(
        &ken,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "paused"}),
    );

    // Pause: the node sees it on its next poll and can't carry on.
    let p = ok(
        &aiko,
        json!({"action": "run_control", "run": r1, "do": "pause"}),
    );
    assert_eq!(p["state"], "paused");
    assert_eq!(node_state(&builder, &r1).as_deref(), Some("paused"));
    err(
        &builder,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "running"}),
    );
    err(
        &aiko,
        json!({"action": "run_control", "run": r1, "do": "pause"}),
    );
    assert_eq!(one(&aiko, &r1)["state"], "paused");
    assert_eq!(
        ids(&ok(&aiko, json!({"action": "runs", "state": "paused"}))),
        vec![r1.clone()]
    );
    // The change reached Ken's device on the long-poll, and the activity says so.
    ok(&ken, json!({"action": "sync"}));
    let act = ok(&ken, json!({"action": "activity"}));
    assert!(
        act["happenings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["text"].as_str().unwrap().starts_with("paused work")),
        "{act}"
    );
    // Resume: queued again; the node takes it up.
    let p = ok(
        &aiko,
        json!({"action": "run_control", "run": r1, "do": "resume"}),
    );
    assert_eq!(p["state"], "queued");
    assert_eq!(node_state(&builder, &r1).as_deref(), Some("queued"));
    ok(
        &builder,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "running",
               "steps": [{"text": "Reproduce", "state": "running"}]}),
    );

    // Stop: the node drops it and can't report on it.
    let p = ok(
        &aiko,
        json!({"action": "run_control", "run": r2, "do": "stop"}),
    );
    assert_eq!(p["state"], "cancelled");
    assert_eq!(node_state(&builder, &r2), None);
    ok(&checker, json!({"action": "sync"}));
    err(
        &builder,
        json!({"action": "run", "run": r2, "post": post, "agent": "checker", "state": "running"}),
    );
    assert_eq!(one(&aiko, &r2)["state"], "cancelled");
    // Retry: queued again, on any node taking work.
    let p = ok(
        &aiko,
        json!({"action": "run_control", "run": r2, "do": "retry", "node": "any"}),
    );
    assert_eq!(p["state"], "queued");
    assert_eq!(node_state(&builder, &r2).as_deref(), Some("queued"));
    err(
        &aiko,
        json!({"action": "run_control", "run": r2, "do": "retry"}),
    );

    // The builder finishes run 1, with a plan as an artifact.
    let result = ok(
        &builder,
        json!({"action": "comment", "post": post, "body": "Fixed: the test waited on a timer."}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &builder,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "done",
               "result_comment": result, "steps": [{"text": "Reproduce", "state": "done"}],
               "artifacts": [{"kind": "plan", "title": "Plan", "url": "https://example.com/plan.md"}]}),
    );
    // Bad artifacts are refused.
    err(
        &builder,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "done",
               "artifacts": [{"kind": "poem", "title": "x", "url": "https://example.com"}]}),
    );
    let r = one(&aiko, &r1);
    assert_eq!(r["state"], "review", "{r}");
    assert_eq!(r["review"]["state"], "pending");
    let kinds: Vec<&str> = r["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["plan", "result"], "{r}");
    assert_eq!(r["steps"][0]["state"], "done");
    assert_eq!(
        ids(&ok(&aiko, json!({"action": "review_inbox"}))),
        vec![r1.clone()]
    );
    assert_eq!(
        ids(&ok(&aiko, json!({"action": "runs", "state": "review"}))),
        vec![r1.clone()]
    );
    ok(&ken, json!({"action": "sync"}));
    assert!(ok(&ken, json!({"action": "review_inbox"}))
        .as_array()
        .unwrap()
        .is_empty());
    let e = err(
        &ken,
        json!({"action": "run_review", "run": r1, "verdict": "accept"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    err(
        &aiko,
        json!({"action": "run_review", "run": r2, "verdict": "accept"}),
    );

    // Sent back: the note is the new ask, and the run is queued again.
    let sb = ok(
        &aiko,
        json!({"action": "run_review", "run": r1, "verdict": "send_back", "note": "Add a regression test too."}),
    );
    assert_eq!(sb["state"], "queued");
    let again = sb["request_comment"].as_str().unwrap().to_string();
    let r = one(&aiko, &r1);
    assert_eq!(r["state"], "queued");
    assert_eq!(r["request_comment"], again.as_str());
    assert_eq!(r["review"]["state"], "sent_back");
    assert_eq!(r["review"]["note"], "Add a regression test too.");
    assert_eq!(r["review"]["by"]["handle"], "aiko");
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert!(tree
        .to_string()
        .contains("@builder Add a regression test too."));
    assert!(ok(&aiko, json!({"action": "review_inbox"}))
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(node_state(&builder, &r1).as_deref(), Some("queued"));

    // Done again: waiting for review again; accepted.
    let result2 = ok(
        &builder,
        json!({"action": "comment", "post": post, "parent": again, "body": "Added the test."}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &builder,
        json!({"action": "run", "run": r1, "post": post, "agent": "builder", "state": "done", "result_comment": result2}),
    );
    assert_eq!(one(&aiko, &r1)["review"]["state"], "pending");
    let acc = ok(
        &aiko,
        json!({"action": "run_review", "run": r1, "verdict": "accept", "note": "Thanks"}),
    );
    assert_eq!(acc["review"], "accepted");
    let r = one(&aiko, &r1);
    assert_eq!(r["state"], "done");
    assert_eq!(r["review"]["state"], "accepted");
    assert!(ok(&aiko, json!({"action": "review_inbox"}))
        .as_array()
        .unwrap()
        .is_empty());
    ok(&ken, json!({"action": "sync"}));
    let act = ok(&ken, json!({"action": "activity"}));
    assert!(act.to_string().contains("accepted the work"), "{act}");

    // Over HTTP, for clients with no replica: the same views, and the ops to sign.
    let sess = aiko.require_session().unwrap();
    let list = aiko
        .get(
            &sess,
            "/v1/runs?mine=true&limit=1",
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    assert!(list["next_before"].is_i64(), "{list}");
    let list = aiko
        .get(
            &sess,
            "/v1/runs?limit=200",
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(!list.to_string().contains(&secret_run));
    assert!(list["next_before"].is_null());
    let inbox = aiko
        .get(
            &sess,
            "/v1/reviews/inbox",
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(inbox["runs"].as_array().unwrap().is_empty());
    let ksess = ken.require_session().unwrap();
    let e = ken
        .post(
            &ksess,
            &format!("/v1/runs/{r2}/control"),
            &json!({"do": "pause"}),
        )
        .unwrap_err();
    assert!(e.to_string().contains("only who asked"), "{e}");
    let plan = aiko
        .post(
            &sess,
            &format!("/v1/runs/{r2}/control"),
            &json!({"do": "pause"}),
        )
        .unwrap();
    assert_eq!(plan["state"], "paused");
    let sign = plan["sign"].as_array().unwrap();
    assert_eq!(sign.len(), 1);
    for s in sign {
        let op: blastfurnace_proto::Op = serde_json::from_value(s["op"].clone()).unwrap();
        aiko.submit(s["space"].as_str().unwrap(), op).unwrap();
    }
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(one(&aiko, &r2)["state"], "paused");
    // Ken's long-poll carries the signed change.
    let evs = ken
        .get(
            &ksess,
            "/v1/events?since=0&limit=1000",
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    assert!(evs.to_string().contains("\"run_review\""), "{evs}");
    let start = aiko
        .post(
            &sess,
            "/v1/agents/start",
            &json!({"space": space, "ask": "Write release notes", "agents": ["builder", "checker"], "post": post}),
        )
        .unwrap();
    assert_eq!(start["post"], post.as_str());
    assert_eq!(start["runs"].as_array().unwrap().len(), 2);
    // An existing post: just the comment and the runs.
    assert_eq!(start["sign"].as_array().unwrap().len(), 3);
    let rv = aiko
        .post(
            &sess,
            &format!("/v1/runs/{r1}/review"),
            &json!({"verdict": "send_back", "note": "One more"}),
        )
        .unwrap();
    assert_eq!(rv["sign"].as_array().unwrap().len(), 2);
}
