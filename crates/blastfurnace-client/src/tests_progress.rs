// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Task lists, hills, gauges, boosts and team timesheets end to end: a real
//! server, and two people with their own replicas.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

fn id(v: &Value, k: &str) -> String {
    v[k].as_str()
        .unwrap_or_else(|| panic!("no {k} in {v}"))
        .to_string()
}

fn sync(c: &Client) {
    ok(c, json!({"action": "sync"}));
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| id(x, "id")).collect()
}

#[test]
fn a_project_shows_how_it_is_going() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken) = (client(&dir, "aiko"), client(&dir, "ken"));
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "a long enough password"}),
        );
    }
    let space = id(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Studio", "kind": "closed"}),
        ),
        "space",
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = id(
        &ok(
            &aiko,
            json!({"action": "post", "space": space, "title": "Site"}),
        ),
        "post",
    );

    // Lists: added last, moved before another, more often than there is room for.
    let list = |name: &str| {
        id(
            &ok(
                &aiko,
                json!({"action": "task_list_save", "space": space, "name": name}),
            ),
            "list",
        )
    };
    let (a, b, d) = (list("Research"), list("Design"), list("Build"));
    let lists = |c: &Client| ids(&ok(c, json!({"action": "task_lists", "space": space})));
    assert_eq!(lists(&aiko), [a.clone(), b.clone(), d.clone()]);
    for i in 0..13 {
        let (x, y) = if i % 2 == 0 { (&d, &b) } else { (&b, &d) };
        ok(
            &aiko,
            json!({"action": "task_list_save", "list": x, "before": y}),
        );
        assert_eq!(lists(&aiko), [a.clone(), x.clone(), y.clone()], "move {i}");
    }
    let group = id(
        &ok(
            &aiko,
            json!({"action": "task_list_save", "space": space, "name": "Later", "parent": a}),
        ),
        "list",
    );
    assert_eq!(lists(&aiko)[1], group);
    ok(
        &aiko,
        json!({"action": "task_list_save", "list": a, "note": "What we need to know", "color": "#cc5500"}),
    );
    let e = err(
        &aiko,
        json!({"action": "task_list_save", "list": a, "color": "red"}),
    );
    assert_eq!(e["code"], "invalid", "{e}");

    // Tasks in one, in order.
    let task = |t: &str| {
        id(
            &ok(&aiko, json!({"action": "task", "post": post, "title": t})),
            "task",
        )
    };
    let (t1, t2, t3) = (task("One"), task("Two"), task("Three"));
    for t in [&t1, &t2] {
        ok(&aiko, json!({"action": "task_place", "task": t, "list": a}));
    }
    for i in 0..13 {
        let before = if i % 2 == 0 { &t2 } else { &t1 };
        let t = if i % 2 == 0 { &t1 } else { &t2 };
        ok(
            &aiko,
            json!({"action": "task_place", "task": t, "list": a, "before": before}),
        );
    }
    ok(
        &aiko,
        json!({"action": "task_place", "task": t3, "list": group}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": t1, "status": "done"}),
    );
    sync(&ken);
    let rows = ok(
        &ken,
        json!({"action": "tasks", "space": space, "include_closed": true}),
    );
    let row = |t: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == t)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&t1)["list"], json!(a));
    assert!(row(&t1)["list_position"].as_i64() < row(&t2)["list_position"].as_i64());
    let l = ok(&ken, json!({"action": "task_lists", "space": space}))[0].clone();
    assert_eq!(
        (&l["tasks"], &l["note"]),
        (
            &json!({"total": 3, "done": 1}),
            &json!("What we need to know")
        )
    );

    // The hill, moved with a colleague told of it.
    let item = id(
        &ok(
            &ken,
            json!({"action": "hill_track", "space": space, "list": a}),
        ),
        "item",
    );
    ok(
        &ken,
        json!({"action": "hill_track", "space": space, "list": b}),
    );
    let m = ok(
        &ken,
        json!({"action": "hill_move", "space": space, "positions": {item.clone(): 42.4}, "note": "Nearly there", "tell": ["aiko"]}),
    );
    sync(&aiko);
    let h = ok(&aiko, json!({"action": "hill", "space": space}));
    assert_eq!(h["items"][0]["position"], 42, "{h}");
    assert_eq!(
        (&h["latest"]["note"], &h["latest"]["post"]),
        (&json!("Nearly there"), &m["post"])
    );
    let p = ok(&aiko, json!({"action": "tree", "post": m["post"]}));
    assert!(p.to_string().contains("Hill chart: Research"), "{p}");
    // Off and on again, a piece is where it was.
    ok(
        &ken,
        json!({"action": "hill_track", "space": space, "list": a, "off": true}),
    );
    assert_eq!(
        id(
            &ok(
                &ken,
                json!({"action": "hill_track", "space": space, "list": a})
            ),
            "item"
        ),
        item
    );
    assert_eq!(
        ok(&ken, json!({"action": "hills"}))[0]["items"][0]["position"],
        42
    );
    let e = err(
        &ken,
        json!({"action": "hill_move", "space": space, "positions": {item.clone(): 101}}),
    );
    assert_eq!(e["code"], "invalid", "{e}");
    let quiet = ok(
        &aiko,
        json!({"action": "hill_move", "space": space, "positions": {item: 60}}),
    );
    assert!(quiet["post"].is_null());
    sync(&ken);
    // Someone else wants to talk about it.
    let talk = ok(
        &ken,
        json!({"action": "hill_note", "update": quiet["update"], "discuss": true}),
    );
    assert!(talk["post"].is_string(), "{talk}");

    // The gauge.
    let g = ok(
        &ken,
        json!({"action": "gauge_move", "space": space, "position": 60, "status": "at_risk", "note": "Waiting for photos"}),
    );
    sync(&aiko);
    let seen = ok(&aiko, json!({"action": "gauges"}));
    assert_eq!(
        (&seen[0]["latest"]["position"], &seen[0]["latest"]["status"]),
        (&json!(60), &json!("at_risk"))
    );
    ok(
        &ken,
        json!({"action": "gauge_note", "update": g["update"], "note": "Photos came"}),
    );
    let hist = ok(&ken, json!({"action": "gauge_history", "space": space}));
    assert_eq!(
        (&hist[0]["note"], &hist[0]["position"]),
        (&json!("Photos came"), &json!(60))
    );
    ok(
        &aiko,
        json!({"action": "gauge_remove", "update": g["update"]}),
    );
    // Its post goes along, unless someone has written on it.
    for talked in [false, true] {
        let g = ok(
            &aiko,
            json!({"action": "gauge_move", "space": space, "position": 5, "status": "on_track", "discuss": true}),
        );
        if talked {
            ok(
                &aiko,
                json!({"action": "comment", "post": g["post"], "body": "Hm"}),
            );
        }
        let out = ok(
            &aiko,
            json!({"action": "gauge_remove", "update": g["update"]}),
        );
        assert_eq!(out["post_removed"].is_null(), talked, "{out}");
    }
    assert!(ok(&aiko, json!({"action": "gauge", "space": space}))["latest"].is_null());

    // Boosts.
    let b1 = id(
        &ok(
            &ken,
            json!({"action": "boost", "target": post, "text": " Nice  work! "}),
        ),
        "boost",
    );
    assert_eq!(
        err(
            &ken,
            json!({"action": "boost", "target": post, "text": "far too many words here"})
        )["code"],
        "invalid"
    );
    sync(&aiko);
    let p = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(p["card"]["boosts"][0]["text"], "Nice work!", "{p}");
    assert_eq!(
        ok(&aiko, json!({"action": "boosts_received"}))[0]["by"]["handle"],
        "ken"
    );
    ok(&ken, json!({"action": "boost_remove", "boost": b1}));
    sync(&aiko);
    assert_eq!(ok(&aiko, json!({"action": "boosts_received"})), json!([]));

    // Hours on the project itself, for a colleague, then put right by them.
    let entry = id(
        &ok(
            &aiko,
            json!({"action": "time_log", "space": space, "minutes": 90, "day": "2026-12-01", "person": "ken", "note": "Call"}),
        ),
        "entry",
    );
    sync(&ken);
    let row = ok(&ken, json!({"action": "time_entries", "space": space}))[0].clone();
    assert_eq!(
        (
            &row["person"]["handle"],
            &row["logged_by"]["handle"],
            &row["post"]
        ),
        (&json!("ken"), &json!("aiko"), &json!(""))
    );
    ok(
        &ken,
        json!({"action": "time_edit", "id": entry, "minutes": 45, "task": t2}),
    );
    sync(&aiko);
    let row = ok(&aiko, json!({"action": "time_entries", "task": t2}))[0].clone();
    assert_eq!(
        (&row["minutes"], &row["day"], &row["note"]),
        (&json!(45), &json!("2026-12-01"), &json!("Call"))
    );
    let rep = ok(
        &aiko,
        json!({"action": "time_report", "by": "day", "person": "ken", "since": 0, "until": 4_102_444_800_000i64}),
    );
    assert_eq!(
        rep,
        json!([{"key": "2026-12-01", "label": "2026-12-01", "minutes": 45}])
    );
    ok(&aiko, json!({"action": "time_delete", "id": entry}));
}
