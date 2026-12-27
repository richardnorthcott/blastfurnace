// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Versions (milestones) and putting tasks off, end to end
//! (`tasks.versions`): a real server, an admin and a member.

use crate::tests::{err, ok};
use crate::tests_projects::{setup, task, task_row};
use crate::Client;
use serde_json::{json, Value};

const DAY: i64 = 86_400_000;

fn version(c: &Client, space: &str, name: &str, extra: Value) -> String {
    let mut req = json!({"action": "version_save", "space": space, "name": name});
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    ok(c, req)["version"].as_str().unwrap().to_string()
}

/// (name, state) of the space's versions, in order.
fn states(c: &Client, space: &str) -> Vec<(String, String)> {
    ok(c, json!({"action": "project_versions", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// The titles `tasks` lists, sorted.
fn listed(c: &Client, space: &str, extra: Value) -> Vec<String> {
    let mut req = json!({"action": "tasks", "space": space});
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    let mut out: Vec<String> = ok(c, req)
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn sync(c: &Client) {
    ok(c, json!({"action": "sync"}));
}

#[test]
fn tasks_wait_for_their_version_and_come_back() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let now = blastfurnace_proto::now_ms();
    // Made out of order; the numbers decide.
    let v2 = version(&aiko, &space, "2.0", json!({}));
    let v11 = version(&aiko, &space, "1.1", json!({"target": now - DAY}));
    let v1 = version(&aiko, &space, "1.0", json!({"note": "First release"}));
    let v101 = version(&aiko, &space, "1.0.1", json!({}));
    let waiting = [
        ("1.0", "current"),
        ("1.0.1", "waiting"),
        ("1.1", "waiting"),
        ("2.0", "waiting"),
    ];
    assert_eq!(states(&aiko, &space), pairs(&waiting));
    let e = err(
        &aiko,
        json!({"action": "version_save", "space": space, "name": "1.1"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("already a version"),
        "{e}"
    );

    // Members put tasks off, but don't manage versions.
    sync(&ken);
    assert_eq!(states(&ken, &space), pairs(&waiting));
    let e = err(
        &ken,
        json!({"action": "version_save", "space": space, "name": "3.0"}),
    );
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    let ship = task(&ken, &space, "Ship it", json!({"version": v1}));
    let dark = task(&ken, &space, "Dark mode", json!({"due": now - 2 * DAY}));
    let fix = task(&ken, &space, "Small fix", json!({"status": "doing"}));
    let big = task(&ken, &space, "Rewrite", json!({}));
    for (t, until) in [(&dark, "1.1"), (&fix, v101.as_str()), (&big, "2.0")] {
        let r = ok(
            &ken,
            json!({"action": "task_put_off", "task": t, "version": until}),
        );
        assert_eq!(r["later"], true, "{r}");
    }
    // Under way before, to do again now.
    let row = ok(
        &ken,
        json!({"action": "tasks", "space": space, "version": v101}),
    );
    assert_eq!(row[0]["status"], "todo", "{row}");
    assert_eq!(row[0]["version_name"], "1.0.1", "{row}");

    // Off everyone's lists, but not lost, and not late.
    sync(&aiko);
    for c in [&aiko, &ken] {
        assert_eq!(listed(c, &space, json!({})), ["Ship it"]);
        assert_eq!(
            listed(c, &space, json!({"include_later": true})),
            ["Dark mode", "Rewrite", "Ship it", "Small fix"]
        );
        assert_eq!(listed(c, &space, json!({"version": v2})), ["Rewrite"]);
        let g = ok(c, json!({"action": "gantt", "space": space}));
        let d = g["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == dark)
            .unwrap()
            .clone();
        assert_eq!((&d["late"], &d["later"]), (&json!(false), &json!(true)));
        assert_eq!(g["versions"].as_array().unwrap().len(), 4);
    }
    // Views leave them out too, unless they are of that version.
    let view = |f: Value| {
        let v = ok(
            &aiko,
            json!({"action": "view_set", "space": space, "name": "V", "filter": f}),
        )["view"]
            .clone();
        ok(&aiko, json!({"action": "view_tasks", "view": v}))["tasks"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(view(json!({})), 1);
    assert_eq!(view(json!({"version": v11})), 1);

    // Two at once: 1.1 starts early, and its task is late again.
    ok(
        &aiko,
        json!({"action": "version_save", "id": v11, "started": true}),
    );
    assert_eq!(listed(&aiko, &space, json!({})), ["Dark mode", "Ship it"]);
    ok(
        &aiko,
        json!({"action": "version_save", "id": v11, "started": false}),
    );

    // Releasing 1.0 with work open: it goes to 1.0.1, whose turn it is.
    let e = err(&ken, json!({"action": "version_release", "id": v1}));
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    let r = ok(&aiko, json!({"action": "version_release", "id": v1}));
    assert_eq!(
        (&r["moved_on"], &r["moved_to"]),
        (&json!(1), &json!(v101)),
        "{r}"
    );
    sync(&ken);
    assert_eq!(listed(&ken, &space, json!({})), ["Ship it", "Small fix"]);
    assert_eq!(task_row(&ken, &space, &ship)["version"], json!(v101));
    assert_eq!(
        states(&ken, &space)[..3],
        pairs(&[
            ("1.0", "released"),
            ("1.0.1", "current"),
            ("1.1", "waiting")
        ])
    );
    // Not onto a version that's out, and only once.
    let e = err(
        &ken,
        json!({"action": "task_put_off", "task": big, "version": "1.0"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("already released"),
        "{e}"
    );
    err(&aiko, json!({"action": "version_release", "id": v1}));

    // Named, kept and unset open tasks.
    ok(
        &aiko,
        json!({"action": "version_release", "id": v101, "open_tasks": "2.0"}),
    );
    assert_eq!(listed(&aiko, &space, json!({"version": v2})).len(), 3);
    assert_eq!(listed(&aiko, &space, json!({})), ["Dark mode"]);
    ok(
        &aiko,
        json!({"action": "version_release", "id": v11, "open_tasks": "none"}),
    );
    assert_eq!(task_row(&aiko, &space, &dark)["version"], Value::Null);
    // The last one has nothing after it: its tasks stay, in sight.
    let r = ok(&aiko, json!({"action": "version_release", "id": v2}));
    assert_eq!((&r["moved_on"], &r["moved_to"]), (&json!(0), &Value::Null));
    assert_eq!(listed(&aiko, &space, json!({})).len(), 4);
    // And back.
    ok(
        &aiko,
        json!({"action": "version_release", "id": v2, "reopen": true}),
    );
    assert_eq!(states(&aiko, &space)[3].1, "current");

    // Undone by hand.
    ok(
        &ken,
        json!({"action": "task_update", "task": big, "version": null}),
    );
    assert_eq!(task_row(&ken, &space, &big)["version"], Value::Null);
}

#[test]
fn epics_have_versions_and_parts_follow_what_they_are_part_of() {
    let (_url, _sd, _dir, aiko, _ken, space) = setup();
    let ios = task(&aiko, &space, "iPhone app", json!({"kind": "epic"}));
    let one = version(&aiko, &space, "1.0", json!({}));
    let two = version(&aiko, &space, "2.0", json!({}));
    // The epic counts its own versions, whatever the space is up to.
    let e1 = version(&aiko, &space, "1.0", json!({"epic": ios}));
    let e2 = version(&aiko, &space, "1.1", json!({"epic": ios}));
    let own = ok(
        &aiko,
        json!({"action": "project_versions", "space": space, "epic": ios}),
    );
    assert_eq!(own.as_array().unwrap().len(), 2);
    assert_eq!(own[0]["state"], "current");
    assert_eq!(own[1]["state"], "waiting");
    let widget = task(&aiko, &space, "Widget", json!({"parent": ios}));
    // By name, the epic's 1.1 and 1.0 come first.
    let r = ok(
        &aiko,
        json!({"action": "task_put_off", "task": widget, "version": "1.1"}),
    );
    assert_eq!(r["version"], json!(e2));
    let r = ok(
        &aiko,
        json!({"action": "task_put_off", "task": widget, "version": "1.0"}),
    );
    assert_eq!((&r["version"], &r["later"]), (&json!(e1), &json!(false)));
    ok(
        &aiko,
        json!({"action": "task_update", "task": widget, "version": null}),
    );

    // Putting the epic off puts its parts off, unless they are under way,
    // in a sprint, or meant for another version.
    let part = task(&aiko, &space, "Part", json!({"parent": widget}));
    let busy = task(
        &aiko,
        &space,
        "Busy",
        json!({"parent": ios, "status": "doing"}),
    );
    let soon = task(
        &aiko,
        &space,
        "Soon",
        json!({"parent": ios, "version": one}),
    );
    let now = blastfurnace_proto::now_ms();
    let sprint = ok(
        &aiko,
        json!({"action": "sprint_save", "space": space, "name": "S", "start": now, "end": now + DAY}),
    )["sprint"]
        .clone();
    task(
        &aiko,
        &space,
        "Planned",
        json!({"parent": ios, "sprint": sprint}),
    );
    ok(
        &aiko,
        json!({"action": "task_put_off", "task": ios, "version": two}),
    );
    assert_eq!(
        listed(&aiko, &space, json!({})),
        ["Busy", "Planned", "Soon"]
    );
    let _ = (part, busy, soon);

    // A goal linked to a version counts its tasks, those that inherit it
    // too, each once.
    let goal = ok(
        &aiko,
        json!({"action": "goal", "space": space, "title": "On every phone"}),
    )["goal"]
        .clone();
    ok(
        &aiko,
        json!({"action": "goal_link", "goal": goal, "target": two}),
    );
    ok(
        &aiko,
        json!({"action": "goal_link", "goal": goal, "target": widget}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": widget, "status": "done"}),
    );
    let g = ok(&aiko, json!({"action": "goals", "goal": goal}));
    assert_eq!(
        (&g[0]["tasks_total"], &g[0]["tasks_done"]),
        (&json!(5), &json!(1)),
        "{g}"
    );
    assert_eq!(g[0]["links"][0]["kind"], "version");
    assert_eq!(g[0]["links"][0]["title"], "2.0");
    let v = ok(&aiko, json!({"action": "project_versions", "space": space}));
    let v2 = v
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == json!(two))
        .unwrap();
    assert_eq!(v2["goals"], json!([goal]));
    assert_eq!(v2["progress"], 20);

    // A version of another space, or of a plain task, is refused.
    let other = ok(
        &aiko,
        json!({"action": "create_space", "name": "Other", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let far = version(&aiko, &other, "9", json!({}));
    err(
        &aiko,
        json!({"action": "task_update", "task": widget, "version": far}),
    );
    err(
        &aiko,
        json!({"action": "version_save", "space": space, "name": "x", "epic": widget}),
    );
}
