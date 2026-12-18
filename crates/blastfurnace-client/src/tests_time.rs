// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Time tracking and workload end to end: a real server and three people,
//! each with their own replica.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;

/// Registers and answers the account id.
fn register(c: &Client, url: &str, handle: &str) -> String {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password"}),
    )["account"]
        .as_str()
        .unwrap()
        .to_string()
}

fn id(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_string()
}

fn sync(cs: &[&Client]) {
    for c in cs {
        ok(c, json!({"action": "sync"}));
    }
}

fn minutes_of(rows: &Value, key: &str) -> i64 {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .map(|r| r["minutes"].as_i64().unwrap())
        .unwrap_or(0)
}

#[test]
fn time_tracking_and_workload() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    // Aiko is the first account, so a server admin.
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mai = client(&dir, "mai");
    register(&aiko, &url, "aiko");
    let ken_id = register(&ken, &url, "ken");
    let mai_id = register(&mai, &url, "mai");
    let caps = ok(&aiko, json!({"action": "capabilities"}));
    for f in ["\"time\"", "\"workload\""] {
        assert!(caps.to_string().contains(f), "{caps}");
    }
    // Studio: everyone. Back office: Aiko and Ken only.
    let studio = id(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Studio", "kind": "closed"}),
        ),
        "space",
    );
    let office = id(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Back office", "kind": "closed"}),
        ),
        "space",
    );
    for h in ["ken", "mai"] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": studio, "handle": h}),
        );
    }
    ok(
        &aiko,
        json!({"action": "add_member", "space": office, "handle": "ken"}),
    );
    let plan = id(
        &ok(
            &aiko,
            json!({"action": "post", "space": studio, "title": "Spring site"}),
        ),
        "post",
    );
    let ledger = id(
        &ok(
            &aiko,
            json!({"action": "post", "space": office, "title": "Ledger"}),
        ),
        "post",
    );

    // Day 0 of the range is midnight UTC five days ago, so everything below
    // sits in the past or near today.
    let now = blastfurnace_proto::now_ms();
    let d0 = (now / DAY - 5) * DAY;
    let task = |title: &str, extra: Value| -> String {
        let mut req = json!({"action": "task", "post": plan, "title": title, "owner": "ken"});
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        id(&ok(&aiko, req), "task")
    };
    // 600 minutes over days 0-10, 1000 over days 10-20, 90 due on day 3,
    // 50 with no dates, and a finished one.
    let build = task(
        "Build",
        json!({"start": d0, "due": d0 + 10 * DAY, "estimate_minutes": 600}),
    );
    let polish = task(
        "Polish",
        json!({"start": d0 + 10 * DAY, "due": d0 + 20 * DAY, "estimate_minutes": 1000}),
    );
    let copy = task("Copy", json!({"due": d0 + 3 * DAY, "estimate_minutes": 90}));
    let someday = task("Someday", json!({"estimate_minutes": 50}));
    let shipped = task(
        "Shipped",
        json!({"due": d0 + DAY, "estimate_minutes": 30, "status": "done"}),
    );
    // A bad estimate is refused.
    let e = err(
        &aiko,
        json!({"action": "task", "post": plan, "title": "x", "estimate_minutes": 0}),
    );
    assert_eq!(e["code"], "invalid", "{e}");

    // The estimate and assignees reach Ken's replica, and survive a status
    // change from an app that doesn't know them.
    sync(&[&ken, &mai]);
    ok(
        &ken,
        json!({"action": "task_status", "task": build, "status": "doing"}),
    );
    sync(&[&aiko, &ken, &mai]);
    let tasks = ok(&mai, json!({"action": "tasks", "space": studio}));
    let row = |id: &str| {
        tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&build)["estimate_minutes"], 600, "{tasks}");
    assert_eq!(row(&build)["status"], "doing");
    assert_eq!(row(&build)["assignees"][0]["handle"], "ken");
    // null clears an estimate; a number sets it again.
    ok(
        &aiko,
        json!({"action": "task", "task": someday, "post": plan, "title": "Someday", "owner": "ken", "estimate_minutes": null}),
    );
    sync(&[&mai]);
    let tasks = ok(&mai, json!({"action": "tasks", "space": studio}));
    let t = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == someday)
        .unwrap();
    assert!(t["estimate_minutes"].is_null(), "{t}");

    // Timers: one running per person; starting another stops the first.
    let first = ok(&ken, json!({"action": "time_start", "task": build}));
    assert!(first["stopped"].is_null());
    let running = ok(&ken, json!({"action": "time_entries", "person": "ken"}));
    assert_eq!(running.as_array().unwrap().len(), 1);
    assert_eq!(running[0]["running"], true);
    assert_eq!(running[0]["task"], build.as_str());
    assert_eq!(running[0]["post"], plan.as_str());
    let second = ok(
        &ken,
        json!({"action": "time_start", "post": ledger, "note": "Invoices"}),
    );
    assert_eq!(second["stopped"]["entry"], first["entry"], "{second}");
    assert_eq!(second["stopped"]["minutes"], 1);
    let stopped = ok(&ken, json!({"action": "time_stop"}));
    assert_eq!(stopped["entry"], second["entry"]);
    assert_eq!(stopped["minutes"], 1);
    let e = err(&ken, json!({"action": "time_stop"}));
    assert_eq!(e["code"], "not_found", "{e}");
    let all = ok(&ken, json!({"action": "time_entries"}));
    assert!(
        all.as_array()
            .unwrap()
            .iter()
            .all(|x| x["running"] == false),
        "{all}"
    );

    // Logging by hand, and its limits.
    ok(
        &ken,
        json!({"action": "time_log", "task": build, "minutes": 90, "at": d0 + DAY + 10 * 60 * MIN, "note": "Layout"}),
    );
    ok(
        &ken,
        json!({"action": "time_log", "task": shipped, "minutes": 20, "at": d0 + 2 * DAY + 9 * 60 * MIN}),
    );
    ok(
        &mai,
        json!({"action": "time_log", "post": plan, "minutes": 45, "at": d0 + 2 * DAY + 13 * 60 * MIN}),
    );
    for bad in [
        json!({"action": "time_log", "task": build, "minutes": 0}),
        json!({"action": "time_log", "task": build, "minutes": 1441}),
        json!({"action": "time_log", "minutes": 30}),
    ] {
        let e = err(&ken, bad.clone());
        assert_eq!(e["code"], "invalid", "{bad} -> {e}");
    }
    let e = err(
        &ken,
        json!({"action": "time_log", "task": build, "minutes": 30, "at": now + DAY}),
    );
    assert!(e["error"].as_str().unwrap().contains("future"), "{e}");
    let e = err(
        &ken,
        json!({"action": "time_log", "task": build, "minutes": 30, "at": now - 400 * DAY}),
    );
    assert!(e["error"].as_str().unwrap().contains("last year"), "{e}");
    // Mai isn't in the back office: she can't log time on its post.
    let e = err(
        &mai,
        json!({"action": "time_log", "post": ledger, "minutes": 30}),
    );
    assert_eq!(e["code"], "not_found", "{e}");
    sync(&[&aiko, &ken, &mai]);

    // Visibility: Mai sees the studio's entries but not the back office's.
    let seen = ok(&mai, json!({"action": "time_entries"}));
    assert_eq!(seen.as_array().unwrap().len(), 4, "{seen}");
    assert!(seen
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["space"] == studio.as_str()));
    let seen = ok(&aiko, json!({"action": "time_entries"}));
    assert_eq!(seen.as_array().unwrap().len(), 5, "{seen}");
    // Filters: space, person, since/until.
    let f = ok(&aiko, json!({"action": "time_entries", "space": office}));
    assert_eq!(f.as_array().unwrap().len(), 1);
    assert_eq!(f[0]["note"], "Invoices");
    let f = ok(&aiko, json!({"action": "time_entries", "person": mai_id}));
    assert_eq!(f.as_array().unwrap().len(), 1);
    assert_eq!(f[0]["minutes"], 45);
    let f = ok(
        &aiko,
        json!({"action": "time_entries", "since": d0 + DAY, "until": d0 + 2 * DAY}),
    );
    assert_eq!(f.as_array().unwrap().len(), 1, "{f}");
    assert_eq!(f[0]["note"], "Layout");
    let e = err(&mai, json!({"action": "time_entries", "space": office}));
    assert_eq!(e["code"], "not_found", "{e}");

    // Reports, by each key.
    let range = json!({"since": d0, "until": d0 + 14 * DAY});
    let report = |c: &Client, by: &str, extra: Value| -> Value {
        let mut req = json!({"action": "time_report", "by": by, "since": range["since"], "until": range["until"]});
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        ok(c, req)
    };
    let by_person = report(&aiko, "person", json!({}));
    assert_eq!(
        minutes_of(&by_person, &ken_id),
        90 + 20 + 1 + 1,
        "{by_person}"
    );
    assert_eq!(minutes_of(&by_person, &mai_id), 45);
    assert_eq!(by_person[0]["label"], "ken");
    let by_task = report(&aiko, "task", json!({}));
    assert_eq!(minutes_of(&by_task, &build), 91, "{by_task}");
    assert_eq!(minutes_of(&by_task, &shipped), 20);
    // Time on a post without a task is keyed by the post.
    assert_eq!(minutes_of(&by_task, &plan), 45);
    assert_eq!(minutes_of(&by_task, &ledger), 1);
    let by_space = report(&aiko, "space", json!({}));
    assert_eq!(
        minutes_of(&by_space, &studio),
        90 + 20 + 1 + 45,
        "{by_space}"
    );
    assert_eq!(minutes_of(&by_space, &office), 1);
    assert_eq!(
        by_space
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == office.as_str())
            .unwrap()["label"],
        "Back office"
    );
    let by_day = report(&mai, "day", json!({"space": studio}));
    let day = |n: i64| blastfurnace_engine::day_key(d0 + n * DAY, 0);
    assert_eq!(minutes_of(&by_day, &day(1)), 90, "{by_day}");
    assert_eq!(minutes_of(&by_day, &day(2)), 65);
    let keys: Vec<&str> = by_day
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "days come in order");
    // A UTC offset moves Mai's 13:00 UTC entry to the next day at +12h.
    let shifted = report(&mai, "day", json!({"space": studio, "utc_offset": 12 * 60}));
    assert_eq!(minutes_of(&shifted, &day(3)), 45, "{shifted}");
    let e = err(
        &aiko,
        json!({"action": "time_report", "by": "week", "since": d0, "until": d0 + DAY}),
    );
    assert_eq!(e["code"], "invalid");
    let e = err(
        &aiko,
        json!({"action": "time_report", "by": "day", "since": d0}),
    );
    assert_eq!(e["code"], "invalid");

    // Capacity: your own, or anyone's as a server admin.
    ok(
        &ken,
        json!({"action": "workload_capacity_set", "minutes_per_week": 2400}),
    );
    let e = err(
        &mai,
        json!({"action": "workload_capacity_set", "person": "ken", "minutes_per_week": 60}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    ok(
        &aiko,
        json!({"action": "workload_capacity_set", "person": "mai", "minutes_per_week": 1200}),
    );
    let e = err(
        &ken,
        json!({"action": "workload_capacity_set", "minutes_per_week": 10081}),
    );
    assert_eq!(e["code"], "invalid");

    // Workload over two weeks: Build 600 (all of days 0-10), Polish 400 (4
    // of its 10 days), Copy 90 (due on day 3); Someday has no dates and
    // Shipped is done, so they plan nothing.
    let w = ok(
        &aiko,
        json!({"action": "workload", "since": d0, "until": d0 + 14 * DAY}),
    );
    let person = |w: &Value, who: &str| -> Value {
        w.as_array()
            .unwrap()
            .iter()
            .find(|p| p["person"]["id"] == who)
            .cloned()
            .unwrap_or(Value::Null)
    };
    let k = person(&w, &ken_id);
    assert_eq!(k["planned_minutes"], 600 + 400 + 90, "{k}");
    assert_eq!(k["logged_minutes"], 90 + 20 + 1 + 1);
    assert_eq!(k["capacity_minutes"], 4800);
    let kt = |k: &Value, t: &str| -> Value {
        k["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["task"] == t)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(kt(&k, &build)["planned_minutes"], 600);
    assert_eq!(kt(&k, &build)["logged_minutes"], 91);
    assert_eq!(kt(&k, &build)["estimate_minutes"], 600);
    assert_eq!(kt(&k, &polish)["planned_minutes"], 400);
    assert_eq!(kt(&k, &copy)["planned_minutes"], 90);
    assert!(kt(&k, &someday).is_null(), "unscheduled tasks are left out");
    // Done, but logged on in the range: listed, planning nothing.
    assert_eq!(kt(&k, &shipped)["planned_minutes"], 0);
    assert_eq!(kt(&k, &shipped)["logged_minutes"], 20);
    let m = person(&w, &mai_id);
    assert_eq!(m["planned_minutes"], 0);
    assert_eq!(m["logged_minutes"], 45);
    assert_eq!(m["capacity_minutes"], 2400);
    assert!(person(&w, "nobody").is_null());

    // A shorter range: days 2-4 take 2/10 of Build and all of Copy.
    let w = ok(
        &aiko,
        json!({"action": "workload", "space": studio, "since": d0 + 2 * DAY, "until": d0 + 4 * DAY}),
    );
    let k = person(&w, &ken_id);
    assert_eq!(k["planned_minutes"], 120 + 90, "{k}");
    assert_eq!(k["logged_minutes"], 20);
    assert_eq!(
        k["capacity_minutes"],
        2400 * 2 / 7 + 1,
        "rounded to the nearest"
    );
    // Mai can't see the back office, so Ken's time there isn't hers to see.
    let w = ok(
        &mai,
        json!({"action": "workload", "since": d0, "until": d0 + 14 * DAY}),
    );
    assert_eq!(person(&w, &ken_id)["logged_minutes"], 90 + 20 + 1);
    let e = err(
        &mai,
        json!({"action": "workload", "since": d0 + DAY, "until": d0}),
    );
    assert_eq!(e["code"], "invalid");

    // Deleting: Mai can't delete Ken's entry; Ken can; Aiko (the owner,
    // with manage.posts) can delete Mai's.
    let ken_entries = ok(
        &ken,
        json!({"action": "time_entries", "person": "ken", "space": studio}),
    );
    let layout = ken_entries
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["note"] == "Layout")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = err(&mai, json!({"action": "time_delete", "id": layout}));
    assert_eq!(e["code"], "forbidden", "{e}");
    ok(&ken, json!({"action": "time_delete", "id": layout}));
    let mai_entry = ok(&mai, json!({"action": "time_entries", "person": "mai"}))[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "time_delete", "id": mai_entry}));
    sync(&[&aiko, &ken, &mai]);
    assert!(ok(&mai, json!({"action": "time_entries", "person": "mai"}))
        .as_array()
        .unwrap()
        .is_empty());
    let left = ok(&ken, json!({"action": "time_entries", "space": studio}));
    assert_eq!(left.as_array().unwrap().len(), 2, "{left}");
    let e = err(&ken, json!({"action": "time_delete", "id": layout}));
    assert_eq!(e["code"], "not_found");
}
