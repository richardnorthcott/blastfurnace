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
    for _ in 0..3 {
        ok(
            &aiko,
            json!({"action": "workflow_run", "id": ask, "post": p}),
        );
    }
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": out, "post": p}),
    );
    let id = r["log"][0]["approval"].as_str().unwrap().to_string();
    // Of the three runs asked for, one stays queued, one is under way (its
    // node says what it's doing, so its summary no longer names the
    // workflow) and one is paused.
    ok(&aiko, json!({"action": "sync"}));
    let runs: Vec<(String, String, String)> = aiko
        .with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT id, post, agent FROM runs WHERE space = ?1 ORDER BY created_at, id",
            )?;
            let v = q
                .query_map([&space], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(v)
        })
        .unwrap();
    assert_eq!(runs.len(), 3, "{runs:?}");
    let (run, post_id, agent) = runs[1].clone();
    aiko.submit_now(
        &space,
        blastfurnace_proto::Op::RunSet {
            run,
            post: post_id,
            request_comment: None,
            agent,
            state: blastfurnace_proto::RunState::Running,
            steps: vec![],
            summary: Some("Reading the logs".into()),
            result_comment: None,
            node: None,
        },
    )
    .unwrap();
    ok(
        &aiko,
        json!({"action": "run_control", "run": runs[2].0, "do": "pause"}),
    );
    let states = |c: &Client| -> Vec<String> {
        ok(c, json!({"action": "sync"}));
        runs.iter()
            .map(|(id, _, _)| {
                c.with_store(|s| {
                    Ok(s.conn()
                        .query_row("SELECT state FROM runs WHERE id = ?1", [id], |r| r.get(0))?)
                })
                .unwrap()
            })
            .collect()
    };
    assert_eq!(states(&aiko), ["queued", "running", "paused"]);
    let own = ok(
        &aiko,
        json!({"action": "agent_start", "space": space, "post": p, "ask": "mine", "agents": ["scout"]}),
    )["runs"][0]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| panic!("a run id"));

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
    assert_eq!(v["runs_stopped"], 3, "queued, under way and paused: {v}");
    assert_eq!(v["runs_under_way"], 0, "{v}");
    assert_eq!(states(&aiko), ["stopped", "stopped", "stopped"]);
    // A run a person asked for isn't the workflows'.
    let own_state = |c: &Client| -> String {
        c.with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT state FROM runs WHERE id = ?1", [&own], |r| r.get(0))?)
        })
        .unwrap()
    };
    assert_eq!(own_state(&aiko), "queued");
    // Its node can't carry on with a stopped one while the stop holds.
    err(
        &aiko,
        json!({"action": "run", "run": runs[1].0, "post": p, "agent": "scout", "state": "running"}),
    );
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

    // Started again: the question that waited was dropped, so nothing it
    // asked for goes ahead, and the day's limit holds.
    ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "stopped": false}),
    );
    let e = err(
        &aiko,
        json!({"action": "workflow_answer", "approval": id, "approve": true}),
    );
    assert!(e.to_string().contains("stopped already"), "{e}");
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

#[test]
fn an_agent_that_runs_the_space_cant_let_standing_work_loose() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _scout, space) = ops(&url, &dir);
    let pilot = client(&dir, "pilot");
    ok(
        &pilot,
        json!({"action": "register", "server": url, "handle": "pilot", "name": "Pilot", "password": "another agent's password", "agent": true}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "pilot", "role": "admin"}),
    );
    ok(&pilot, json!({"action": "sync"}));
    // Off until a person turns it on.
    let v = ok(&pilot, json!({"action": "standing", "space": space}));
    assert!(
        v["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["on"] == false),
        "{v}"
    );
    let e = err(
        &pilot,
        json!({"action": "standing_track", "space": space, "track": "pull_requests", "on": true, "agent": "scout"}),
    );
    assert!(e.to_string().contains("not an agent"), "{e}");
    ok(
        &aiko,
        json!({"action": "standing_set", "space": space, "level": "suggest"}),
    );
    err(
        &pilot,
        json!({"action": "standing_set", "space": space, "level": "work"}),
    );
    // It may stop the space's workflows, but not start them again.
    ok(
        &pilot,
        json!({"action": "standing_set", "space": space, "stopped": true}),
    );
    err(
        &pilot,
        json!({"action": "standing_set", "space": space, "stopped": false}),
    );
    let v = ok(&aiko, json!({"action": "standing", "space": space}));
    assert_eq!(
        (&v["level"], &v["stopped"]),
        (&json!("suggest"), &json!(true)),
        "{v}"
    );
    // A person can turn it off again.
    ok(
        &aiko,
        json!({"action": "standing_track", "space": space, "track": "pull_requests", "on": false}),
    );
}

#[test]
fn a_button_answers_only_the_question_it_was_put_on() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _scout, space) = ops(&url, &dir);
    let p = post(&aiko, &space, "Release");
    let wf = save(
        &aiko,
        &space,
        "Tell others",
        json!({"trigger": {"on": "manual"}, "standing": true,
               "steps": [{"do": "call_url", "url": "https://hooks.example/x"}]}),
    );
    let r = ok(
        &aiko,
        json!({"action": "workflow_run", "id": wf, "post": p}),
    );
    let id = r["log"][0]["approval"].as_str().unwrap().to_string();
    // Anyone can put a card on a post: a card elsewhere with a button for
    // this question can't answer it.
    let other = post(&aiko, &space, "Harmless");
    let e = err(
        &aiko,
        json!({"action": "workflow_answer", "approval": id, "approve": true, "post": other}),
    );
    assert!(e.to_string().contains("isn't on the question"), "{e}");
    ok(
        &aiko,
        json!({"action": "workflow_answer", "approval": id, "approve": false, "post": p}),
    );
}
