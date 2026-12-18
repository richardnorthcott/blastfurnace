// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management end to end (sprints): a real server, an admin and a
//! member, each with their own replica.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

const DAY: i64 = 86_400_000;

fn register(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password"}),
    );
}

/// A server, Aiko (owner of a project space) and Ken (a member).
pub(crate) fn setup() -> (
    String,
    tempfile::TempDir,
    tempfile::TempDir,
    Client,
    Client,
    String,
) {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko");
    register(&ken, &url, "ken");
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Launch", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    (url, sd, dir, aiko, ken, space)
}

pub(crate) fn task(c: &Client, space: &str, title: &str, extra: Value) -> String {
    let mut req = json!({"action": "task", "space": space, "title": title});
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    ok(c, req)["task"].as_str().unwrap().to_string()
}

pub(crate) fn task_row(c: &Client, space: &str, id: &str) -> Value {
    let all = ok(
        c,
        json!({"action": "tasks", "space": space, "include_closed": true}),
    );
    all.as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("no task {id} in {all}"))
        .clone()
}

#[test]
fn sprints_plan_close_and_sync() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let now = blastfurnace_proto::now_ms();
    let s1 = ok(
        &aiko,
        json!({"action": "sprint_save", "space": space, "name": "Sprint 1", "start": now - DAY,
               "end": now + 13 * DAY, "goal": "Ship the beta"}),
    )["sprint"]
        .as_str()
        .unwrap()
        .to_string();
    let s2 = ok(
        &aiko,
        json!({"action": "sprint_save", "space": space, "name": "Sprint 2", "start": now + 14 * DAY,
               "end": now + 28 * DAY}),
    )["sprint"]
        .as_str()
        .unwrap()
        .to_string();

    // Members can't manage sprints; a bad sprint is refused.
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "sprint_save", "space": space, "name": "Mine", "start": now, "end": now + DAY}),
    );
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    let e = err(
        &aiko,
        json!({"action": "sprint_save", "space": space, "name": "Backwards", "start": now, "end": now - DAY}),
    );
    assert!(e["error"].as_str().unwrap().contains("ends after"), "{e}");

    // Members plan tasks into a sprint.
    let a = task(&ken, &space, "Write the docs", json!({"sprint": s1}));
    let b = task(&ken, &space, "Fix the build", json!({}));
    ok(
        &ken,
        json!({"action": "task_update", "task": b, "sprint": s1}),
    );
    let c = task(&aiko, &space, "Polish", json!({"sprint": s1}));
    ok(
        &ken,
        json!({"action": "task_status", "task": a, "status": "done"}),
    );
    let e = err(
        &ken,
        json!({"action": "task_update", "task": b, "sprint": "sp_nosuchsprint"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no such sprint"),
        "{e}"
    );

    // Aiko's replica sees Ken's planning.
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(task_row(&aiko, &space, &b)["sprint"], s1.as_str());
    let sp = ok(&aiko, json!({"action": "sprints", "space": space}));
    assert_eq!(sp[0]["id"], s1.as_str());
    assert_eq!(sp[0]["state"], "active");
    assert_eq!(sp[0]["goal"], "Ship the beta");
    assert_eq!(sp[1]["state"], "planned");
    assert_eq!(sp[0]["velocity"]["planned"], 3, "{sp}");
    assert_eq!(sp[0]["velocity"]["done"], 1);

    // Closing hands the open tasks to Sprint 2; velocity still counts them.
    ok(
        &aiko,
        json!({"action": "sprint_close", "id": s1, "move_open_to": s2}),
    );
    ok(&ken, json!({"action": "sync"}));
    let sp = ok(&ken, json!({"action": "sprints", "space": space}));
    assert_eq!(sp[0]["state"], "closed", "{sp}");
    assert_eq!(sp[0]["velocity"]["planned"], 3);
    assert_eq!(sp[0]["velocity"]["done"], 1);
    assert_eq!(sp[0]["velocity"]["carried"], 2);
    assert_eq!(sp[1]["velocity"]["planned"], 2);
    for t in [&b, &c] {
        assert_eq!(task_row(&ken, &space, t)["sprint"], s2.as_str());
    }
    assert_eq!(task_row(&ken, &space, &a)["sprint"], s1.as_str());
    // A task can't be handed to a closed sprint; null sends it to the backlog.
    let e = err(
        &aiko,
        json!({"action": "sprint_close", "id": s2, "move_open_to": s1}),
    );
    assert!(e["error"].as_str().unwrap().contains("closed"), "{e}");
    ok(
        &ken,
        json!({"action": "task_update", "task": c, "sprint": null}),
    );
    assert!(task_row(&ken, &space, &c)["sprint"].is_null());
}
