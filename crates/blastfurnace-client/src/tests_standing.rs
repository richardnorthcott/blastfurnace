// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Standing work (feature `workflows.standing`), end to end: the triage
//! track, what waits for a person's yes, and the ways it stops. The pull
//! request track is in `forge_flow_tests.rs`, beside its stand-in forge.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

/// Aiko, who runs "Ops" with @furnace, the agent Scout and a machine
/// taking work.
fn ops(url: &str, dir: &tempfile::TempDir) -> (Client, Client, String) {
    let aiko = client(dir, "aiko");
    let scout = client(dir, "scout");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &scout,
        json!({"action": "register", "server": url, "handle": "scout", "name": "Scout", "password": "an agent's long password", "agent": true}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for h in ["furnace", "scout"] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": "agent"}),
        );
    }
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "offer_node", "name": "Aiko's Mac", "runners": []}),
    );
    (aiko, scout, space)
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn tree(c: &Client, post: &str) -> String {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tree", "post": post})).to_string()
}

fn post(c: &Client, space: &str, title: &str) -> String {
    let id = ok(
        c,
        json!({"action": "post", "space": space, "title": title, "body": "x"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(c, json!({"action": "sync"}));
    id
}

fn save(c: &Client, space: &str, name: &str, w: Value) -> String {
    ok(
        c,
        json!({"action": "workflow_save", "space": space, "name": name, "workflow": w}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn the_triage_track_asks_the_agent_about_new_tasks_only() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, scout, space) = ops(&url, &dir);
    let v = ok(&aiko, json!({"action": "standing", "space": space}));
    assert_eq!(
        (&v["level"], &v["stopped"]),
        (&json!("work"), &json!(false))
    );
    assert!(
        v["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["on"] == false),
        "{v}"
    );
    // It needs an agent of the space, and a person to turn it on.
    let on = |agent: &str| json!({"action": "standing_track", "space": space, "track": "triage", "on": true, "agent": agent});
    err(
        &aiko,
        json!({"action": "standing_track", "space": space, "track": "triage", "on": true}),
    );
    err(&aiko, on("aiko"));
    err(&aiko, on("furnace"));
    err(&scout, on("scout"));
    let v = ok(&aiko, on("scout"));
    assert_eq!(v["tracks"][0]["on"], true, "{v}");
    assert_eq!(v["tracks"][0]["agent"], "scout", "{v}");
    let wf = v["tracks"][0]["workflows"][0].as_str().unwrap().to_string();

    let p = post(&aiko, &space, "Login fails");
    let t = ok(
        &aiko,
        json!({"action": "task", "post": p, "title": "Login fails on Safari"}),
    );
    let task = t["task"]
        .as_str()
        .unwrap_or_else(|| panic!("{t}"))
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    wait_for("Scout to be asked", || {
        tree(&aiko, &p).contains("A new task came in: “Login fails on Safari”")
    });
    // Changing the task isn't a new one; nor is one an agent makes.
    ok(
        &aiko,
        json!({"action": "task", "post": p, "task": task, "title": "Login fails on Safari", "priority": 2}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(&scout, json!({"action": "sync"}));
    ok(
        &scout,
        json!({"action": "task", "post": p, "title": "Made by the agent"}),
    );
    ok(&scout, json!({"action": "sync"}));
    // A second task by a person comes after both, so once it has run they
    // were looked at.
    ok(
        &aiko,
        json!({"action": "task", "post": p, "title": "Second one"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    wait_for("the second task", || {
        tree(&aiko, &p).contains("A new task came in: “Second one”")
    });
    assert!(!tree(&aiko, &p).contains("came in: “Made by the agent”"));
    let runs = ok(&aiko, json!({"action": "workflow_runs", "id": wf}));
    assert_eq!(runs.as_array().unwrap().len(), 2, "{runs}");

    // Off again.
    let v = ok(
        &aiko,
        json!({"action": "standing_track", "space": space, "track": "triage", "on": false}),
    );
    assert_eq!(v["tracks"][0]["on"], false, "{v}");
}

#[test]
fn agents_sort_reports_but_people_turn_them_away() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, scout, space) = ops(&url, &dir);
    ok(
        &aiko,
        json!({"action": "triage_set", "space": space, "on": true}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let p = post(&aiko, &space, "Reports");
    ok(&scout, json!({"action": "sync"}));
    // An agent's task waits in triage. Without the track, it may take it
    // back itself.
    let early = ok(
        &scout,
        json!({"action": "task", "post": p, "title": "Never mind"}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&scout, json!({"action": "sync"}));
    ok(
        &scout,
        json!({"action": "task_triage", "task": early, "decision": "decline"}),
    );
    ok(&scout, json!({"action": "sync"}));
    ok(&aiko, json!({"action": "sync"}));
    let q = ok(&aiko, json!({"action": "triage", "space": space}));
    assert!(!q.to_string().contains("Never mind"), "{q}");
    let task = ok(
        &scout,
        json!({"action": "task", "post": p, "title": "Crash on start"}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&scout, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "standing_track", "space": space, "track": "triage", "on": true, "agent": "scout"}),
    );
    // The device takes it; the host refuses it.
    for req in [
        json!({"action": "task_triage", "task": task, "decision": "decline"}),
        json!({"action": "sync"}),
    ] {
        scout.call_json(&req.to_string());
    }
    ok(&aiko, json!({"action": "sync"}));
    let q = ok(&aiko, json!({"action": "triage", "space": space}));
    assert!(q.to_string().contains("Crash on start"), "{q}");
    ok(
        &aiko,
        json!({"action": "task_triage", "task": task, "decision": "decline"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let q = ok(&aiko, json!({"action": "triage", "space": space}));
    assert!(!q.to_string().contains("Crash on start"), "{q}");
}

#[test]
fn a_step_waits_for_a_persons_yes_once() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, scout, space) = ops(&url, &dir);
    let ken = client(&dir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken", "role": "member"}),
    );
    let p = post(&aiko, &space, "Release");
    let v = ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "level": "suggest"}),
    );
    assert_eq!(v["level"], "suggest");
    let steps = json!([{"do": "comment", "body": "First words"}, {"do": "comment", "body": "Second words"}]);
    let wf = save(
        &aiko,
        &space,
        "Announce",
        json!({"trigger": {"on": "manual"}, "steps": steps, "standing": true, "max_per_day": 5}),
    );
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": wf, "post": p}),
    );
    let id = r["log"][0]["approval"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string();
    let t = tree(&aiko, &p);
    assert!(
        t.contains("workflow_approval") && t.contains("workflow_answer"),
        "{t}"
    );
    let waiting = |c: &Client| {
        ok(c, json!({"action": "workflow_approvals", "space": space}))
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!((waiting(&aiko), waiting(&ken)), (1, 0));
    // Not Ken, who doesn't run the space, and never an agent, even one that
    // does.
    let answer =
        |id: &str, yes: bool| json!({"action": "workflow_answer", "approval": id, "approve": yes});
    err(&ken, answer(&id, true));
    err(&scout, answer(&id, true));
    // An older app saves the workflow without the new settings: it stays
    // standing work.
    ok(
        &aiko,
        json!({"action": "workflow_save", "id": wf, "space": space, "name": "Announce",
               "workflow": {"trigger": {"on": "manual"}, "steps": steps}}),
    );
    let l = ok(&aiko, json!({"action": "workflows", "space": space}));
    assert_eq!(l[0]["workflow"]["standing"], true, "{l}");
    assert_eq!(l[0]["workflow"]["max_per_day"], 5, "{l}");

    // Yes to the first: it is said, and the second asks.
    let r = ok(&aiko, answer(&id, true));
    assert_eq!(r["result"]["ok"], true, "{r}");
    let second = r["result"]["log"][1]["approval"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string();
    let comments = |c: &Client| crate::tests::comment_bodies(c, &p);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(
        comments(&aiko)
            .iter()
            .filter(|b| *b == "First words")
            .count(),
        1
    );
    assert!(!comments(&aiko).iter().any(|b| b == "Second words"));
    // Once.
    err(&aiko, answer(&id, true));
    // No to the second.
    ok(&aiko, answer(&second, false));
    err(&aiko, answer(&second, true));
    ok(&aiko, json!({"action": "sync"}));
    assert!(!comments(&aiko).iter().any(|b| b == "Second words"));
    let runs = ok(&aiko, json!({"action": "workflow_runs", "id": wf}));
    assert_eq!(
        runs.as_array().unwrap().len(),
        1,
        "one run throughout: {runs}"
    );
    assert!(runs.to_string().contains("declined by @aiko"), "{runs}");

    // At `work`, only what reaches outside waits.
    ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "level": "work"}),
    );
    let wf = save(
        &aiko,
        &space,
        "Tell others",
        json!({"trigger": {"on": "manual"}, "standing": true,
               "steps": [{"do": "comment", "body": "Third words"}, {"do": "call_url", "url": "https://hooks.example/x"}]}),
    );
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": wf, "post": p}),
    );
    assert_eq!(r["log"][0]["result"], "commented", "{r}");
    assert!(r["log"][1]["approval"].is_string(), "{r}");
    let sim = ok(
        &aiko,
        json!({"action": "workflow_simulate", "id": wf, "post": p}),
    );
    assert_eq!(sim["steps"][0]["asks_first"], false, "{sim}");
    assert_eq!(sim["steps"][1]["asks_first"], true, "{sim}");
}

#[test]
fn stopping_a_space_stops_every_workflow() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, scout, space) = ops(&url, &dir);
    let p = post(&aiko, &space, "Work");
    let ask = save(
        &aiko,
        &space,
        "Ask",
        json!({"trigger": {"on": "manual"}, "steps": [{"do": "ask_agent", "agent": "scout", "prompt": "look"}]}),
    );
    let out = save(
        &aiko,
        &space,
        "Out",
        json!({"trigger": {"on": "manual"}, "standing": true, "max_per_day": 1,
               "steps": [{"do": "call_url", "url": "https://hooks.example/x"}]}),
    );
    ok(
        &aiko,
        json!({"action": "workflow_run", "id": ask, "post": p}),
    );
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": out, "post": p}),
    );
    let id = r["log"][0]["approval"].as_str().unwrap().to_string();

    err(
        &scout,
        json!({"action": "standing_set", "space": space, "stopped": true}),
    );
    let v = ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "stopped": true}),
    );
    assert_eq!(v["stopped"], true, "{v}");
    assert_eq!(v["stopped_by"]["handle"], "aiko", "{v}");
    assert_eq!(v["runs_stopped"], 1, "the queued run: {v}");
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": ask, "post": p}),
    );
    assert!(r["skipped"].as_str().unwrap().contains("stopped"), "{r}");
    let e = err(
        &aiko,
        json!({"action": "workflow_answer", "approval": id, "approve": true}),
    );
    assert!(e.to_string().contains("stopped"), "{e}");

    // Started again: the question can be answered, and the day's limit holds.
    ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "stopped": false}),
    );
    ok(
        &aiko,
        json!({"action": "workflow_answer", "approval": id, "approve": false}),
    );
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": out, "post": p}),
    );
    assert_eq!(r["skipped"], "ran 1 times in 24 hours", "{r}");
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": ask, "post": p}),
    );
    assert_eq!(r["ok"], true, "{r}");
}
