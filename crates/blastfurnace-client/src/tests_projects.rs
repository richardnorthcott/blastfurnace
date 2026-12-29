// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management end to end (sprints): a real server, an admin and a
//! member, each with their own replica.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

const DAY: i64 = 86_400_000;

pub(crate) fn register(c: &Client, url: &str, handle: &str) {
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
    let a = task(
        &ken,
        &space,
        "Write the docs",
        json!({"sprint": s1, "estimate_minutes": 60}),
    );
    let b = task(&ken, &space, "Fix the build", json!({}));
    ok(
        &ken,
        json!({"action": "task_update", "task": b, "sprint": s1}),
    );
    let c = task(
        &aiko,
        &space,
        "Polish",
        json!({"sprint": s1, "estimate_minutes": 30}),
    );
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
    assert_eq!(sp[0]["velocity"]["done_minutes"], 60);
    assert_eq!(sp[0]["velocity"]["planned_minutes"], 90, "{sp}");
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
    let reviewer = task_row(&ken, &space, &t)["created_by"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "task_fields_set", "task": t, "values": {points.clone(): 5, area.clone(): "Web",
               tags.clone(): ["mac", "linux"], who.clone(): reviewer, link.clone(): "https://example.com/spec",
               due.clone(): "2027-02-28"}}),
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
        json!({"action": "task_fields_set", "task": t, "values": {due.clone(): null}}),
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
    let t = task(
        &ken,
        &space,
        "Release",
        json!({"due": now - DAY, "owner": "ken", "estimate_minutes": 120}),
    );
    // Workload plans open tasks only: a custom status's category decides.
    let planned = |c: &Client| -> Value {
        let w = ok(
            c,
            json!({"action": "workload", "space": space, "since": now - 3 * DAY, "until": now + DAY}),
        );
        w.as_array()
            .unwrap()
            .iter()
            .map(|p| p["planned_minutes"].clone())
            .find(|m| m != &json!(0))
            .unwrap_or(json!(0))
    };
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
    assert_eq!(planned(&ken), 120);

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
    assert_eq!(planned(&aiko), 0);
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
    let a = task(
        &ken,
        &space,
        "Cart",
        json!({"parent": epic, "estimate_minutes": 45}),
    );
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
    assert!(
        row["rollup"]["estimate_minutes"].as_i64().unwrap() >= 45,
        "{row}"
    );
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
        estimate_minutes: None,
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
        estimate_minutes: None,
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

#[test]
fn budgets_count_spend_and_forecast() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let none = ok(&ken, json!({"action": "budget", "space": space}));
    assert!(none["amount"].is_null(), "{none}");
    let e = err(
        &ken,
        json!({"action": "budget_set", "space": space, "amount": 500}),
    );
    assert!(e["error"].as_str().unwrap().contains("space admins"), "{e}");
    for bad in [
        json!({"action": "budget_set", "space": space, "amount": -5}),
        json!({"action": "budget_set", "space": space, "amount": 5, "currency": "dollars"}),
        json!({"action": "budget_set", "space": space, "amount": 5, "period": "week"}),
    ] {
        let e = err(&aiko, bad);
        assert!(e["error"].as_str().unwrap().contains("invalid"), "{e}");
    }
    let b = ok(
        &aiko,
        json!({"action": "budget_set", "space": space, "amount": 1000, "currency": "usd", "period": "month"}),
    );
    assert_eq!(b["currency"], "USD");
    let start = b["period_start"].as_i64().unwrap();
    let end = b["period_end"].as_i64().unwrap();
    // Ken's spend this month counts; last month's and other currencies don't.
    ok(
        &ken,
        json!({"action": "spend_add", "vendor": "Figma", "kind": "saas", "amount": 100, "currency": "USD", "space": space}),
    );
    ok(
        &ken,
        json!({"action": "spend_add", "vendor": "Old", "kind": "saas", "amount": 400, "currency": "USD",
               "space": space, "at": start - 1}),
    );
    ok(
        &ken,
        json!({"action": "spend_add", "vendor": "Miro", "kind": "saas", "amount": 50, "currency": "EUR", "space": space}),
    );
    let b = ok(&ken, json!({"action": "budget", "space": space}));
    let now = blastfurnace_proto::now_ms();
    assert_eq!(b["amount"], 1000.0, "{b}");
    assert_eq!(b["spent"], 100.0);
    assert_eq!(b["remaining"], 900.0);
    assert_eq!(b["other_currencies"]["EUR"], 50.0);
    let want = 100.0 * (end - start) as f64 / (now - start).max(1) as f64;
    let got = b["forecast"].as_f64().unwrap();
    assert!(
        got >= 100.0 && (got - want).abs() / want < 0.01,
        "{got} vs {want}"
    );
    assert_eq!(b["forecast_over"], got > 1000.0);
    // A total budget counts from when it was set, and forecasts what's spent.
    let b = ok(
        &aiko,
        json!({"action": "budget_set", "space": space, "amount": 120, "period": "total"}),
    );
    assert!(b["period_end"].is_null());
    assert_eq!(b["forecast"], b["spent"]);
    ok(
        &aiko,
        json!({"action": "budget_set", "space": space, "amount": null}),
    );
    assert!(ok(&ken, json!({"action": "budget", "space": space}))["amount"].is_null());
}

/// Jira Cloud's API for a project with an epic, a story in a sprint under
/// it, custom fields and a status of its own.
fn mock_jira() -> (String, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    // Whether 1.1 is out.
    let out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let is_out = out.clone();
    let handler: std::sync::Arc<crate::tests::Handler> = std::sync::Arc::new(
        move |method, path, _h, _body| {
            let (p, _q) = path.split_once('?').unwrap_or((path, ""));
            let review = json!({"id": "10100", "name": "In Review",
                "statusCategory": {"key": "indeterminate"}});
            let sprint = json!([
                {"id": 3, "name": "Sprint 3", "state": "closed", "startDate": "2026-11-23T09:00:00.000Z",
                 "endDate": "2026-12-07T09:00:00.000Z"},
                {"id": 4, "name": "Sprint 4", "state": "active", "goal": "Checkout",
                 "startDate": "2026-12-07T09:00:00.000Z", "endDate": "2026-12-21T09:00:00.000Z"}]);
            let version = |id: &str, name: &str, released: bool| {
                json!({"id": id, "name": name,
                "released": released, "archived": false, "releaseDate": "2027-01-31"})
            };
            let v11 = version(
                "301",
                "1.1",
                is_out.load(std::sync::atomic::Ordering::SeqCst),
            );
            let epic = json!({"id": "20001", "key": "SHOP-1", "fields": {
                "summary": "Checkout v2", "issuetype": {"name": "Epic", "hierarchyLevel": 1},
                "status": {"id": "1", "name": "To Do", "statusCategory": {"key": "new"}},
                "labels": [], "updated": "2026-12-17T01:00:00.000+0000"}});
            let story = json!({"id": "20002", "key": "SHOP-2", "fields": {
                "summary": "Card form", "issuetype": {"name": "Story", "hierarchyLevel": 0},
                "parent": {"id": "20001", "key": "SHOP-1"},
                "status": review, "labels": ["web"], "duedate": "2026-12-20",
                "fixVersions": [version("302", "2.0", false), version("300", "1.0", true), v11.clone()],
                "customfield_10020": sprint, "customfield_10016": 5,
                "customfield_10050": {"value": "Web"},
                "customfield_10051": [{"value": "mac"}, {"value": "linux"}],
                "updated": "2026-12-17T02:00:00.000+0000"}});
            let out = match (method, p) {
                ("GET", "/rest/api/3/project/search") => {
                    json!({"values": [{"id": "10001", "key": "SHOP", "name": "Shop"}], "isLast": true})
                }
                ("GET", "/rest/api/3/project/10001/versions") => {
                    json!([v11, version("303", "9.0", false)])
                }
                ("GET", "/rest/api/3/project/10001/statuses") => {
                    json!([{"name": "Story", "statuses": [
                    {"id": "1", "name": "To Do", "statusCategory": {"key": "new"}}, review,
                    {"id": "5", "name": "Done", "statusCategory": {"key": "done"}}]}])
                }
                ("GET", "/rest/api/3/field") => json!([
                    {"id": "summary", "name": "Summary", "custom": false},
                    {"id": "customfield_10020", "name": "Sprint", "custom": true,
                     "schema": {"type": "array", "items": "json", "custom": "com.pyxis.greenhopper.jira:gh-sprint"}},
                    {"id": "customfield_10016", "name": "Story point estimate", "custom": true,
                     "schema": {"type": "number", "custom": "com.pyxis.greenhopper.jira:jsw-story-points"}},
                    {"id": "customfield_10050", "name": "Area", "custom": true,
                     "schema": {"type": "option", "custom": "com.atlassian.jira.plugin.system.customfieldtypes:select"}},
                    {"id": "customfield_10051", "name": "Platforms", "custom": true,
                     "schema": {"type": "array", "items": "option", "custom": "com.atlassian.jira.plugin.system.customfieldtypes:multiselect"}}]),
                ("POST", "/rest/api/3/search/jql") => {
                    json!({"issues": [story, epic], "isLast": true})
                }
                ("GET", p) if p.ends_with("/comment") => json!({"comments": []}),
                _ => return (404, vec![], "{}".into()),
            };
            (200, vec![], out.to_string())
        },
    );
    (crate::tests::tiny_server(handler), out)
}

#[test]
fn jira_sync_fills_sprints_epics_fields_and_statuses() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let (base, is_out) = mock_jira();
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "jira", "token": "jt-1",
               "email": "aiko@shop.test", "project": "SHOP", "base": base}),
    );
    // Twice: the second sync changes nothing.
    for _ in 0..2 {
        ok(
            &aiko,
            json!({"action": "tool_sync", "connection": added["id"]}),
        );
    }
    ok(&ken, json!({"action": "sync"}));
    let all = ok(
        &ken,
        json!({"action": "tasks", "space": space, "include_closed": true}),
    );
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    let by = |t: &str| all.iter().find(|x| x["title"] == t).unwrap().clone();
    let (epic, story) = (by("Checkout v2"), by("Card form"));
    assert_eq!(epic["kind"], "epic");
    assert_eq!(epic["rollup"]["total"], 1, "{epic}");
    assert_eq!(story["parent"], epic["id"]);
    assert_eq!(story["status"], "doing");
    assert_eq!(story["status_name"], "In Review");
    assert_eq!(story["labels"], json!(["web"]));

    let sprints = ok(&ken, json!({"action": "sprints", "space": space}));
    assert_eq!(sprints.as_array().unwrap().len(), 1, "{sprints}");
    assert_eq!(sprints[0]["name"], "Sprint 4");
    assert_eq!(sprints[0]["goal"], "Checkout");
    assert_eq!(story["sprint"], sprints[0]["id"]);

    // Of the versions it names, the earliest one not out. It puts nothing
    // off by itself, and one no issue here is in isn't brought.
    let versions = |c: &Client| ok(c, json!({"action": "project_versions", "space": space}));
    let v = versions(&ken);
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    assert_eq!(
        (&v[0]["name"], &v[0]["state"], &v[0]["started"]),
        (&json!("1.1"), &json!("current"), &json!(true))
    );
    assert!(v[0]["target"].as_i64().unwrap() > 0);
    assert_eq!(story["version"], v[0]["id"]);
    // Released there, though no issue changed.
    is_out.store(true, std::sync::atomic::Ordering::SeqCst);
    ok(
        &aiko,
        json!({"action": "tool_sync", "connection": added["id"]}),
    );
    ok(&ken, json!({"action": "sync"}));
    let v = versions(&ken);
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "1.1" && v["state"] == "released"),
        "{v}"
    );

    let defs = ok(&ken, json!({"action": "field_defs", "space": space}));
    let def = |n: &str| {
        defs.as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == n)
            .unwrap_or_else(|| panic!("no field {n} in {defs}"))
            .clone()
    };
    let (points, area, plats) = (def("Story point estimate"), def("Area"), def("Platforms"));
    assert_eq!(points["type"], "number");
    assert_eq!(area["type"], "select");
    assert_eq!(area["options"], json!(["Web"]));
    assert_eq!(plats["type"], "multi");
    assert_eq!(story["fields"][points["id"].as_str().unwrap()], 5);
    assert_eq!(story["fields"][area["id"].as_str().unwrap()], "Web");
    assert_eq!(
        story["fields"][plats["id"].as_str().unwrap()],
        json!(["mac", "linux"])
    );
    let statuses = ok(&ken, json!({"action": "status_defs", "space": space}));
    let names: Vec<&str> = statuses
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"In Review") && names.contains(&"To Do"),
        "{statuses}"
    );
}

#[test]
fn tasks_have_numbers_keys_and_links() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let a = task(&aiko, &space, "Write the brief", json!({}));
    let b = task(&ken, &space, "Draw the plan", json!({}));
    let c = task(&aiko, &space, "Draw the plan again", json!({}));
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    // The same numbers on both copies, in the order the server took them.
    for who in [&aiko, &ken] {
        assert_eq!(task_row(who, &space, &a)["number"], 1);
        assert_eq!(task_row(who, &space, &b)["key"], "LAU-2");
        assert_eq!(task_row(who, &space, &c)["number"], 3);
    }
    // A prefix of the space's own; refused when it isn't one.
    err(
        &aiko,
        json!({"action": "update_space", "space": space, "task_prefix": "1x"}),
    );
    err(
        &ken,
        json!({"action": "update_space", "space": space, "task_prefix": "WEB"}),
    );
    ok(
        &aiko,
        json!({"action": "update_space", "space": space, "task_prefix": "web"}),
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(task_row(&ken, &space, &b)["key"], "WEB-2");
    let found = ok(&ken, json!({"action": "task_find", "key": "web-2"}));
    assert_eq!(found["id"], b.as_str());
    assert_eq!(
        ok(
            &ken,
            json!({"action": "task_find", "key": "#3", "space": space})
        )["id"],
        c.as_str()
    );
    err(&ken, json!({"action": "task_find", "key": "WEB-99"}));

    // Links by key: related on both, duplicate closes the repeat.
    ok(
        &ken,
        json!({"action": "task_link", "task": "WEB-1", "other": "WEB-2", "link": "related"}),
    );
    ok(
        &ken,
        json!({"action": "task_link", "task": c, "other": "WEB-2", "link": "duplicate"}),
    );
    err(
        &ken,
        json!({"action": "task_link", "task": c, "other": c, "link": "related"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let rb = task_row(&aiko, &space, &b);
    let links = rb["links"].as_array().unwrap();
    assert_eq!(links.len(), 2, "{rb}");
    assert!(links
        .iter()
        .any(|l| l["key"] == "WEB-1" && l["link"] == "related"));
    assert!(links
        .iter()
        .any(|l| l["key"] == "WEB-3" && l["link"] == "duplicated_by"));
    let rc = task_row(&aiko, &space, &c);
    assert_eq!(rc["status"], "cancelled");
    assert_eq!(rc["links"][0]["link"], "duplicate");
    ok(
        &aiko,
        json!({"action": "task_link", "task": "WEB-2", "other": "WEB-1", "link": "related", "remove": true}),
    );
    assert_eq!(task_row(&aiko, &space, &a)["links"], json!([]));
    // A new task after all that still takes the next number.
    let d = task(&ken, &space, "Ship", json!({}));
    assert_eq!(task_row(&ken, &space, &d)["key"], "WEB-4");
}

#[test]
fn pull_requests_that_name_tasks_move_them() {
    use crate::tests::{deliver, mock_pr_forge, pr_payload};
    let (url, _sd, _dir, aiko, _ken, space) = setup();
    let (forge, _prs, _seen) = mock_pr_forge();
    let repo = "enfour/launch";
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea", "repo_url": format!("{forge}/{repo}")}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    let send = |event: &str, body: Value| {
        assert_eq!(
            deliver(&url, &hook_url, Some(&secret), event, &body),
            200,
            "{event} {body}"
        );
    };
    let fix = task(&aiko, &space, "Fix login", json!({}));
    let docs = task(&aiko, &space, "Write docs", json!({}));
    let other = task(&aiko, &space, "Unrelated", json!({}));
    // Review moves nothing here; merging moves what it finishes.
    ok(
        &aiko,
        json!({"action": "forge_settings", "space": space, "task_on_review": "none"}),
    );
    err(
        &aiko,
        json!({"action": "forge_settings", "space": space, "task_on_open": "shipped"}),
    );
    send(
        "pull_request",
        pr_payload(
            repo,
            7,
            "sha7",
            json!({"title": "Fixes LAU-1, see lau-2", "body": "", "head": {"ref": "ken/lau-1-login", "sha": "sha7"}}),
        ),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(task_row(&aiko, &space, &fix)["status"], "doing");
    assert_eq!(task_row(&aiko, &space, &docs)["status"], "doing");
    assert_eq!(task_row(&aiko, &space, &other)["status"], "todo");
    let ch = ok(&aiko, json!({"action": "task_changes", "task": fix}));
    assert_eq!(ch["changes"][0]["closes"], true, "{ch}");
    let pulls = ok(&aiko, json!({"action": "pull_requests", "space": space}));
    assert_eq!(pulls[0]["tasks"].as_array().unwrap().len(), 2, "{pulls}");
    let mut merged = pr_payload(
        repo,
        7,
        "sha7",
        json!({"title": "Fixes LAU-1, see lau-2", "merged": true, "merged_by": {"login": "ken"}}),
    );
    merged["action"] = json!("closed");
    send("pull_request", merged);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(task_row(&aiko, &space, &fix)["status"], "done");
    // Only named, not finished: it stays where it was.
    assert_eq!(task_row(&aiko, &space, &docs)["status"], "doing");
    let st = ok(&aiko, json!({"action": "forge_settings", "space": space}));
    assert_eq!(st["task_on_review"], "none");
    assert_eq!(st["task_on_merge"], "done");
}

#[test]
fn task_history_and_shared_views() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let a = task(&aiko, &space, "Fix login", json!({"priority": 2}));
    let b = task(&aiko, &space, "Write docs", json!({"labels": ["docs"]}));
    let c = task(&aiko, &space, "Old idea", json!({}));
    ok(
        &aiko,
        json!({"action": "task", "task": a, "post": task_row(&aiko, &space, &a)["post"], "title": "Fix login", "owner": "ken", "priority": 1}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": a, "status": "doing"}),
    );
    ok(
        &aiko,
        json!({"action": "task_link", "task": c, "other": a, "link": "duplicate"}),
    );
    ok(&ken, json!({"action": "sync"}));

    // History: made, changed (owner and priority), status, linked.
    let h = ok(&ken, json!({"action": "task_history", "task": "LAU-1"}));
    let e = h["entries"].as_array().unwrap();
    assert_eq!(e[0]["kind"], "created", "{h}");
    assert_eq!(e[0]["by"]["handle"], "aiko", "{h}");
    let fields: Vec<&str> = e
        .iter()
        .flat_map(|x| x["changes"].as_array().into_iter().flatten())
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert!(
        fields.contains(&"owner") && fields.contains(&"priority") && fields.contains(&"status"),
        "{h}"
    );
    assert_eq!(e.last().unwrap()["link"], "duplicated_by", "{h}");
    assert!(h["time_in_status"]["todo"].as_i64().is_some(), "{h}");
    assert!(h["time_in_status"]["doing"].as_i64().is_some(), "{h}");
    let hc = ok(&aiko, json!({"action": "task_history", "task": c}));
    assert_eq!(hc["entries"][1]["changes"][0]["to"], "cancelled", "{hc}");

    // A view everyone shares: Ken's open tasks, grouped by priority.
    let v = ok(
        &aiko,
        json!({"action": "view_set", "space": space, "name": "Mine", "filter": {"owners": ["me"]}, "group_by": "priority"}),
    )["view"]
        .as_str()
        .unwrap()
        .to_string();
    err(
        &aiko,
        json!({"action": "view_set", "space": space, "name": "Bad", "sort": "colour"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let vt = ok(&ken, json!({"action": "view_tasks", "view": v}));
    assert_eq!(vt["tasks"].as_array().unwrap().len(), 1, "{vt}");
    assert_eq!(vt["tasks"][0]["id"], a, "{vt}");
    // Priority 1 is low: P2 (3, urgent, would be P0).
    assert_eq!(vt["groups"][0]["key"], "P2", "{vt}");
    // The same view shows Aiko her own: none.
    let va = ok(&aiko, json!({"action": "view_tasks", "view": v}));
    assert!(va["tasks"].as_array().unwrap().is_empty(), "{va}");

    // Ken follows it; Ken can't change Aiko's view, Aiko can.
    ok(&ken, json!({"action": "view_follow", "view": v}));
    let views = ok(&ken, json!({"action": "views", "space": space}));
    assert_eq!(views[0]["followed"], true, "{views}");
    err(
        &ken,
        json!({"action": "view_set", "view": v, "name": "Ken's"}),
    );
    ok(
        &aiko,
        json!({"action": "view_set", "view": v, "filter": {"labels": ["docs"]}, "sort": "title"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let vt = ok(&ken, json!({"action": "view_tasks", "view": v}));
    assert_eq!(vt["tasks"][0]["id"], b, "{vt}");
    assert_eq!(vt["view"]["name"], "Mine", "{vt}");
    // Closed tasks only when asked.
    let all = ok(
        &aiko,
        json!({"action": "view_set", "space": space, "name": "All", "filter": {"include_closed": true}, "group_by": "status"}),
    )["view"]
        .as_str()
        .unwrap()
        .to_string();
    let vt = ok(&aiko, json!({"action": "view_tasks", "view": all}));
    assert_eq!(vt["tasks"].as_array().unwrap().len(), 3, "{vt}");
    ok(&aiko, json!({"action": "view_remove", "view": all}));
    err(&aiko, json!({"action": "view_tasks", "view": all}));
    let views = ok(&aiko, json!({"action": "views"}));
    assert_eq!(views.as_array().unwrap().len(), 1, "{views}");
}

#[test]
fn sorting_by_priority_puts_urgent_first() {
    let (_url, _sd, _dir, aiko, _ken, space) = setup();
    let low = task(&aiko, &space, "Low", json!({"priority": 1}));
    let none = task(&aiko, &space, "None", json!({}));
    let urgent = task(&aiko, &space, "Urgent", json!({"priority": 3}));
    let high = task(&aiko, &space, "High", json!({"priority": 2}));
    let v = ok(
        &aiko,
        json!({"action": "view_set", "space": space, "name": "By priority", "sort": "priority", "group_by": "priority"}),
    )["view"]
        .as_str()
        .unwrap()
        .to_string();
    let vt = ok(&aiko, json!({"action": "view_tasks", "view": v}));
    let ids: Vec<&str> = vt["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [urgent.as_str(), high.as_str(), low.as_str(), none.as_str()],
        "{vt}"
    );
    let keys: Vec<&str> = vt["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    for k in ["P0", "P1", "P2", "no priority"] {
        assert!(keys.contains(&k), "{vt}");
    }
}

#[test]
fn triage_holds_tasks_from_agents() {
    let (url, _sd, dir, aiko, ken, space) = setup();
    let bot = crate::tests::client(&dir, "bot");
    register(&bot, &url, "bot");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "bot", "role": "agent"}),
    );
    ok(&bot, json!({"action": "sync"}));
    // Off: the agent's task is an ordinary one.
    let before = task(&bot, &space, "Before triage", json!({}));
    err(
        &ken,
        json!({"action": "triage_set", "space": space, "on": true}),
    );
    ok(
        &aiko,
        json!({"action": "triage_set", "space": space, "on": true, "rota": ["aiko", "@ken"], "rota_days": 7,
            "rules": [{"labels": ["spam"], "decision": "decline"},
                      {"text": "outage", "decision": "accept", "owner": "ken", "priority": 1}]}),
    );
    ok(&bot, json!({"action": "sync"}));
    let held = task(&bot, &space, "Customer asks for export", json!({}));
    let spam = task(&bot, &space, "Buy now", json!({"labels": ["spam"]}));
    let outage = task(&bot, &space, "Outage in Osaka", json!({}));
    let mine = task(&ken, &space, "Ken's own", json!({}));
    ok(&aiko, json!({"action": "sync"}));

    let q = ok(&aiko, json!({"action": "triage", "space": space}));
    let ids: Vec<&str> = q["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![held.as_str()], "{q}");
    assert_eq!(q["settings"]["on"], true, "{q}");
    assert!(
        ["aiko", "ken"].contains(&q["settings"]["on_duty"]["handle"].as_str().unwrap()),
        "{q}"
    );
    // Rules decided the others; the space's list leaves the held one out.
    let listed = ok(
        &aiko,
        json!({"action": "tasks", "space": space, "include_closed": true}),
    );
    let has = |id: &str| listed.as_array().unwrap().iter().any(|t| t["id"] == id);
    assert!(
        has(&before) && has(&mine) && has(&outage) && has(&spam) && !has(&held),
        "{listed}"
    );
    assert_eq!(task_row(&aiko, &space, &spam)["status"], "cancelled");
    let o = task_row(&aiko, &space, &outage);
    assert_eq!(
        (o["owner"]["handle"].as_str(), o["priority"].as_i64()),
        (Some("ken"), Some(1)),
        "{o}"
    );

    // Snooze hides it for now; accept takes it in.
    let later = blastfurnace_proto::now_ms() + 3_600_000;
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "task_triage", "task": held, "decision": "snooze", "until": later}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let q = ok(&aiko, json!({"action": "triage", "space": space}));
    assert!(q["tasks"].as_array().unwrap().is_empty(), "{q}");
    let q = ok(
        &aiko,
        json!({"action": "triage", "space": space, "snoozed": true}),
    );
    assert_eq!(q["tasks"][0]["triage_until"], later, "{q}");
    ok(
        &aiko,
        json!({"action": "task_triage", "task": held, "decision": "accept"}),
    );
    assert!(has(&held) || task_row(&aiko, &space, &held)["triage"].is_null());
    err(
        &aiko,
        json!({"action": "task_triage", "task": held, "decision": "decline"}),
    );

    // A duplicate leaves triage closed.
    let dup = task(&bot, &space, "Customer asks for export again", json!({}));
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "task_triage", "task": dup, "decision": "duplicate", "of": held}),
    );
    let d = task_row(&aiko, &space, &dup);
    assert_eq!(d["status"], "cancelled", "{d}");
    assert!(d["triage"].is_null(), "{d}");
}

#[test]
fn subtask_rules_and_sprint_schedule_settings() {
    let (_url, _sd, _dir, aiko, ken, space) = setup();
    let parent = task(&aiko, &space, "Launch", json!({}));
    let a = task(&aiko, &space, "Part A", json!({}));
    let b = task(&aiko, &space, "Part B", json!({}));
    let c = task(&aiko, &space, "Part C", json!({}));
    for t in [&a, &b, &c] {
        ok(
            &aiko,
            json!({"action": "task_update", "task": t, "parent": parent}),
        );
    }
    // Off: nothing closes anything.
    ok(
        &aiko,
        json!({"action": "task_status", "task": a, "status": "done"}),
    );
    assert_eq!(task_row(&aiko, &space, &parent)["status"], "todo");
    err(
        &ken,
        json!({"action": "task_rules_set", "space": space, "close_parent": true}),
    );
    ok(
        &aiko,
        json!({"action": "task_rules_set", "space": space, "close_parent": true, "close_subtasks": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    // One cancelled, the last done: the parent is done, on both copies.
    ok(
        &ken,
        json!({"action": "task_status", "task": b, "status": "cancelled"}),
    );
    assert_eq!(task_row(&ken, &space, &parent)["status"], "todo");
    ok(
        &ken,
        json!({"action": "task_status", "task": c, "status": "done"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(task_row(&ken, &space, &parent)["status"], "done");
    assert_eq!(task_row(&aiko, &space, &parent)["status"], "done");

    // A parent cancelled cancels its open subtasks.
    let p2 = task(&aiko, &space, "Rebrand", json!({}));
    let d = task(&aiko, &space, "Logo", json!({}));
    let e = task(&aiko, &space, "Colours", json!({}));
    ok(
        &aiko,
        json!({"action": "task_update", "task": d, "parent": p2}),
    );
    ok(
        &aiko,
        json!({"action": "task_update", "task": e, "parent": p2}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": e, "status": "done"}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": p2, "status": "cancelled"}),
    );
    assert_eq!(task_row(&aiko, &space, &d)["status"], "cancelled");
    assert_eq!(task_row(&aiko, &space, &e)["status"], "done");

    // The schedule: kept, with its next sprints' times.
    err(
        &aiko,
        json!({"action": "sprint_schedule_set", "space": space, "length_days": 14}),
    );
    ok(
        &aiko,
        json!({"action": "sprint_schedule_set", "space": space, "length_days": 7, "cooldown_days": 2,
            "anchor": "2026-01-05", "time_zone": "Asia/Tokyo", "ahead": 2}),
    );
    ok(&ken, json!({"action": "sync"}));
    let st = ok(&ken, json!({"action": "plan_settings", "space": space}));
    let sc = &st["schedule"];
    assert_eq!(
        (sc["on"].as_bool(), sc["length_days"].as_u64()),
        (Some(true), Some(7)),
        "{st}"
    );
    assert_eq!(sc["windows"].as_array().unwrap().len(), 3, "{st}");
    assert_eq!(st["close_parent"], true, "{st}");
    // @furnace is in the space to make the sprints.
    let members = ok(&aiko, json!({"action": "members", "space": space}));
    assert!(members.to_string().contains("furnace"), "{members}");
    ok(
        &aiko,
        json!({"action": "sprint_schedule_set", "space": space, "on": false}),
    );
    let st = ok(&aiko, json!({"action": "plan_settings", "space": space}));
    assert_eq!(st["schedule"]["on"], false, "{st}");
    assert_eq!(st["schedule"]["cooldown_days"], 2, "{st}");
}
