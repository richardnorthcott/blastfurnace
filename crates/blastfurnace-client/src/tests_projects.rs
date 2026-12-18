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

#[test]
fn custom_fields_are_checked_and_synced() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let fid = |v: &Value| v["field"].as_str().unwrap().to_string();
    let points = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Points", "type": "number"}),
    ));
    let area = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Area", "type": "select",
               "options": ["Web", "iOS"]}),
    ));
    let tags = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Platforms", "type": "multi",
               "options": ["mac", "linux", "windows"]}),
    ));
    let who = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Reviewer", "type": "person"}),
    ));
    let link = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Spec", "type": "url"}),
    ));
    let due = fid(&ok(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Freeze", "type": "date"}),
    ));
    // Members don't define fields; options only on select and multi.
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "field_def_save", "space": space, "name": "Mine", "type": "text"}),
    );
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    err(
        &aiko,
        json!({"action": "field_def_save", "space": space, "name": "Bad", "type": "text", "options": ["a"]}),
    );
    let e = err(
        &aiko,
        json!({"action": "field_def_save", "id": points, "type": "text"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("type can't change"),
        "{e}"
    );

    let t = task(&ken, &space, "Checkout", json!({}));
    let reviewer = task_row(&aiko, &space, &t)["created_by"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "task_fields_set", "task": t, "values": {points: 5, area: "Web",
               tags: ["mac", "linux"], who: reviewer, link: "https://example.com/spec",
               due: "2027-02-28"}}),
    );
    // Wrong types, unknown options and fields, refused links and strangers.
    for (k, v) in [
        (&points, json!("five")),
        (&area, json!("Android")),
        (&tags, json!(["mac", "mac"])),
        (&who, json!("a_nobody")),
        (&link, json!("javascript:alert(1)")),
        (&due, json!("2027-02-30")),
    ] {
        let e = err(
            &ken,
            json!({"action": "task_fields_set", "task": t, "values": {k.as_str(): v}}),
        );
        assert!(e["error"].as_str().unwrap().contains("invalid"), "{k} {e}");
    }
    let e = err(
        &ken,
        json!({"action": "task_fields_set", "task": t, "values": {"fd_nosuchfield": 1}}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no such field"),
        "{e}"
    );
    // Null removes one value; the rest stay.
    ok(
        &ken,
        json!({"action": "task_fields_set", "task": t, "values": {due: null}}),
    );

    ok(&aiko, json!({"action": "sync"}));
    let row = task_row(&aiko, &space, &t);
    assert_eq!(row["fields"][&points], 5, "{row}");
    assert_eq!(row["fields"][&area], "Web");
    assert_eq!(row["fields"][&tags], json!(["mac", "linux"]));
    assert!(row["fields"].get(&due).is_none());
    // An older app re-saving the task (status only) keeps its values.
    ok(
        &aiko,
        json!({"action": "task_status", "task": t, "status": "doing"}),
    );
    assert_eq!(task_row(&aiko, &space, &t)["fields"][&points], 5);
    let defs = ok(&ken, json!({"action": "field_defs", "space": space}));
    assert_eq!(defs.as_array().unwrap().len(), 6, "{defs}");
    assert_eq!(defs[1]["options"], json!(["Web", "iOS"]));

    // Removing a field drops its values everywhere.
    ok(&aiko, json!({"action": "field_def_delete", "id": points}));
    ok(&ken, json!({"action": "sync"}));
    let row = task_row(&ken, &space, &t);
    assert!(row["fields"].get(&points).is_none(), "{row}");
    assert_eq!(row["fields"][&area], "Web");
}

#[test]
fn custom_statuses_drive_doneness() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let sid = |v: &Value| v["status"].as_str().unwrap().to_string();
    let review = sid(&ok(
        &aiko,
        json!({"action": "status_def_save", "space": space, "name": "In review",
               "category": "doing", "color": "#FF9F0A"}),
    ));
    let shipped = sid(&ok(
        &aiko,
        json!({"action": "status_def_save", "space": space, "name": "Shipped", "category": "done"}),
    ));
    let e = err(
        &aiko,
        json!({"action": "status_def_save", "space": space, "name": "Bad", "category": "done", "color": "red"}),
    );
    assert!(e["error"].as_str().unwrap().contains("#rrggbb"), "{e}");
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "status_def_save", "space": space, "name": "Mine", "category": "todo"}),
    );
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    let defs = ok(&ken, json!({"action": "status_defs", "space": space}));
    let names: Vec<&str> = defs
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["To do", "In review", "Shipped", "Cancelled"],
        "{defs}"
    );

    // An overdue task, linked to a goal.
    let now = blastfurnace_proto::now_ms();
    let t = task(&ken, &space, "Release", json!({"due": now - DAY}));
    let goal = ok(
        &aiko,
        json!({"action": "goal", "space": space, "title": "Launch"}),
    )["goal"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "goal_link", "goal": goal, "target": t}),
    );
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "task_status", "task": t, "status": review}),
    );
    let row = task_row(&ken, &space, &t);
    assert_eq!(row["status"], "doing");
    assert_eq!(row["status_name"], "In review");
    let g = ok(&ken, json!({"action": "gantt", "space": space}));
    assert_eq!(g["tasks"][0]["late"], true, "{g}");

    // Shipped counts as done: off the open list, not late, the goal full.
    ok(
        &ken,
        json!({"action": "task_status", "task": t, "status": shipped}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let row = task_row(&aiko, &space, &t);
    assert_eq!(row["status"], "done");
    assert_eq!(row["status_id"], shipped.as_str());
    let open = ok(&aiko, json!({"action": "tasks", "space": space}));
    assert!(open.as_array().unwrap().is_empty(), "{open}");
    let g = ok(&aiko, json!({"action": "gantt", "space": space}));
    assert_eq!(g["tasks"][0]["late"], false, "{g}");
    let goals = ok(&aiko, json!({"action": "goals", "space": space}));
    assert_eq!(goals[0]["progress"], 100, "{goals}");

    // Moving the status to another category moves its tasks with it.
    ok(
        &aiko,
        json!({"action": "status_def_save", "id": shipped, "category": "doing"}),
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(task_row(&ken, &space, &t)["status"], "doing");
    // A built-in status drops the custom one.
    ok(
        &ken,
        json!({"action": "task_status", "task": t, "status": "todo"}),
    );
    let row = task_row(&ken, &space, &t);
    assert_eq!(row["status"], "todo");
    assert!(row["status_id"].is_null(), "{row}");
    let e = err(
        &ken,
        json!({"action": "task_status", "task": t, "status": "st_nosuchstatus"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no such status"),
        "{e}"
    );
}

#[test]
fn epics_roll_up_and_refuse_loops() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let epic = task(&aiko, &space, "Checkout v2", json!({"kind": "epic"}));
    ok(&ken, json!({"action": "sync"}));
    let a = task(&ken, &space, "Cart", json!({"parent": epic}));
    let b = task(&ken, &space, "Payment", json!({"parent": epic}));
    let b1 = task(&ken, &space, "Card form", json!({"parent": b}));
    let c = task(&ken, &space, "Receipts", json!({}));
    ok(
        &ken,
        json!({"action": "task_update", "task": c, "parent": epic}),
    );
    let x = task(&ken, &space, "Dropped", json!({"parent": epic}));
    ok(
        &ken,
        json!({"action": "task_status", "task": a, "status": "done"}),
    );
    ok(
        &ken,
        json!({"action": "task_status", "task": b1, "status": "done"}),
    );
    ok(
        &ken,
        json!({"action": "task_status", "task": x, "status": "cancelled"}),
    );

    // Loops, itself, and tasks elsewhere are refused.
    let e = err(
        &ken,
        json!({"action": "task_update", "task": epic, "parent": b1}),
    );
    assert!(e["error"].as_str().unwrap().contains("loop"), "{e}");
    let e = err(
        &ken,
        json!({"action": "task_update", "task": b, "parent": b}),
    );
    assert!(e["error"].as_str().unwrap().contains("own parent"), "{e}");
    let other = ok(
        &aiko,
        json!({"action": "create_space", "name": "Elsewhere", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let far = task(&aiko, &other, "Far away", json!({}));
    let e = err(
        &aiko,
        json!({"action": "task_update", "task": a, "parent": far}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("another space"),
        "{e}"
    );

    // Aiko's replica rolls the epic up: Cart, Payment, Card form, Receipts.
    ok(&aiko, json!({"action": "sync"}));
    let row = task_row(&aiko, &space, &epic);
    assert_eq!(row["kind"], "epic");
    assert_eq!(row["rollup"]["total"], 4, "{row}");
    assert_eq!(row["rollup"]["done"], 2);
    assert_eq!(row["rollup"]["progress"], 50);
    let child = task_row(&aiko, &space, &b1);
    assert_eq!(child["parent"], b.as_str());
    assert_eq!(child["kind"], "task");
    assert!(child.get("rollup").is_none());
    // Taking a task out of the epic.
    ok(
        &ken,
        json!({"action": "task_update", "task": c, "parent": null}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(task_row(&aiko, &space, &epic)["rollup"]["total"], 3);
}

#[test]
fn repeating_tasks_come_back_once() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    // Due Friday 2026-12-18 09:00 UTC, every weekday until mid-January.
    let due = 1_797_584_400_000;
    let t = task(
        &ken,
        &space,
        "Stand-up notes",
        json!({"due": due, "labels": ["ops"],
               "repeat": {"every": "weekday", "interval": 1, "until": due + 30 * DAY}}),
    );
    let e = err(
        &ken,
        json!({"action": "task_update", "task": t, "repeat": {"every": "fortnight"}}),
    );
    assert!(e["error"].as_str().unwrap().contains("invalid"), "{e}");
    ok(&aiko, json!({"action": "sync"}));

    // Ken marks it done: his device makes the next one, due Monday.
    let out = ok(
        &ken,
        json!({"action": "task_status", "task": t, "status": "done"}),
    );
    let next = out["next"].as_str().unwrap().to_string();
    assert_eq!(next, blastfurnace_proto::projects::occurrence_id(&t, 1));
    // Aiko marks it done too, from a replica that hadn't heard: the same
    // occurrence, not a second one.
    let out = ok(
        &aiko,
        json!({"action": "task_status", "task": t, "status": "done"}),
    );
    assert_eq!(out["next"], next.as_str());
    // A device that makes the occurrence again (offline, say) changes
    // nothing: the engine keeps the first.
    let space_id = space.clone();
    let dup = blastfurnace_proto::Op::TaskSet {
        task: next.clone(),
        post: task_row(&aiko, &space, &t)["post"].as_str().unwrap().into(),
        comment: None,
        title: "A copy".into(),
        owner: None,
        due: Some(due),
        status: blastfurnace_proto::TaskStatus::Todo,
        priority: 0,
        labels: vec![],
        start: None,
        milestone: None,
        depends_on: None,
        clear: vec![],
        work: blastfurnace_proto::projects::TaskWork {
            repeat_of: Some(t.clone()),
            occurrence: Some(1),
            ..Default::default()
        },
    };
    aiko.submit_now(&space_id, dup).unwrap();
    // And a made-up id for an occurrence is refused.
    let bad = blastfurnace_proto::Op::TaskSet {
        task: "t_000000000000000000000000".into(),
        post: task_row(&aiko, &space, &t)["post"].as_str().unwrap().into(),
        comment: None,
        title: "Fake".into(),
        owner: None,
        due: None,
        status: blastfurnace_proto::TaskStatus::Todo,
        priority: 0,
        labels: vec![],
        start: None,
        milestone: None,
        depends_on: None,
        clear: vec![],
        work: blastfurnace_proto::projects::TaskWork {
            repeat_of: Some(t.clone()),
            occurrence: Some(2),
            ..Default::default()
        },
    };
    assert!(aiko.submit_now(&space_id, bad).is_err());

    ok(&ken, json!({"action": "sync"}));
    for c in [&aiko, &ken] {
        let all = ok(
            c,
            json!({"action": "tasks", "space": space, "include_closed": true}),
        );
        assert_eq!(all.as_array().unwrap().len(), 2, "{all}");
        let n = task_row(c, &space, &next);
        assert_eq!(n["title"], "Stand-up notes");
        assert_eq!(n["status"], "todo");
        assert_eq!(n["due"], due + 3 * DAY, "Friday to Monday");
        assert_eq!(n["labels"], json!(["ops"]));
        assert_eq!(n["repeat_of"], t.as_str());
        assert_eq!(n["occurrence"], 1);
        assert_eq!(n["repeat"]["every"], "weekday");
    }
    // Done again, again once: the third is due Tuesday.
    let out = ok(
        &ken,
        json!({"action": "task_status", "task": next, "status": "done"}),
    );
    let third = out["next"].as_str().unwrap().to_string();
    assert_eq!(third, blastfurnace_proto::projects::occurrence_id(&t, 2));
    assert_eq!(task_row(&ken, &space, &third)["due"], due + 4 * DAY);
    // Reopening and finishing again makes nothing new.
    ok(
        &ken,
        json!({"action": "task_status", "task": next, "status": "todo"}),
    );
    let out = ok(
        &ken,
        json!({"action": "task_status", "task": next, "status": "done"}),
    );
    assert_eq!(out["next"], third.as_str());
    // Stopping the repeat: done is just done.
    ok(
        &ken,
        json!({"action": "task_update", "task": third, "repeat": null}),
    );
    let out = ok(
        &ken,
        json!({"action": "task_status", "task": third, "status": "done"}),
    );
    assert!(out.get("next").is_none(), "{out}");
}
