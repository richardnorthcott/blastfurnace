// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Events on the team calendar that repeat, name people and have a post.

use crate::tests::{err, ok};
use crate::tests_onboarding::server;
use serde_json::{json, Value};

#[test]
fn events_repeat_and_change() {
    let sv = server();
    let aiko = sv.admin();
    let ken = sv.invite(&aiko, "ken");
    let _mia = sv.invite(&aiko, "mia");
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Studio", "kind": "closed"}),
    )["space"]
        .clone();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let days = |c: &crate::Client, from: &str, days: i64| -> Vec<Value> {
        ok(c, json!({"action": "calendar", "from": from, "days": days}))
            .as_array()
            .unwrap()
            .clone()
    };
    let starts = |v: &[Value]| -> Vec<String> {
        v.iter()
            .map(|e| e["start"].as_str().unwrap()[..10].to_string())
            .collect()
    };

    // The first Monday of each month, with people and a post that tells them.
    let mut ev = json!({"action": "calendar_add", "space": space, "title": "Review", "start": "2027-01-04T23:30", "end": "2027-01-05T00:30",
        "tz": "Asia/Tokyo", "repeat": {"every": "month", "week": 1, "days": ["mon"]}, "people": ["@ken"], "notes": "Bring work", "discuss": true});
    let made = ok(&aiko, ev.clone());
    let id = made["id"].as_str().unwrap().to_string();
    ok(&ken, json!({"action": "sync"}));
    let post = ok(&ken, json!({"action": "tree", "post": made["post"]}));
    let body = post["body"].as_str().unwrap();
    assert!(
        body.contains("@ken")
            && body.starts_with("Mon 4 Jan 2027, 23:30 (Asia/Tokyo)\nRepeats every month\n"),
        "{post}"
    );
    let v = days(&ken, "2027-01-01", 100);
    assert_eq!(
        starts(&v),
        ["2027-01-04", "2027-02-01", "2027-03-01", "2027-04-05"]
    );
    assert_eq!(
        (
            &v[1]["end"],
            &v[1]["mine"],
            &v[1]["people"][0]["handle"],
            &v[1]["post"],
            &v[1]["event"]
        ),
        (
            &json!("2027-02-02T00:30:00"),
            &json!(true),
            &json!("ken"),
            &made["post"],
            &json!(id)
        )
    );
    // Years on, and on the day after it began.
    assert_eq!(starts(&days(&ken, "2030-07-02", 1)), ["2030-07-01"]);
    let e = err(
        &aiko,
        json!({"action": "calendar_add", "space": space, "title": "x", "start": "2027-01-05T10:00", "repeat": {"every": "month", "week": 1, "days": ["mon"]}}),
    );
    assert!(e.to_string().contains("leaves out"), "{e}");
    let e = err(
        &aiko,
        json!({"action": "calendar_add", "space": space, "title": "x", "start": "2027-01-05T10:00", "people": ["mia"]}),
    );
    assert!(e.to_string().contains("@mia"), "{e}");

    // One time is left out, another moves, and the rest stay.
    let feb = v[1]["id"].as_str().unwrap();
    assert!(err(
        &ken,
        json!({"action": "calendar_delete", "id": feb, "only": true})
    )
    .to_string()
    .contains("forbidden"));
    ok(
        &aiko,
        json!({"action": "calendar_delete", "id": feb, "only": true}),
    );
    ok(
        &aiko,
        json!({"action": "calendar_change", "id": v[2]["id"], "only": true, "space": space, "title": "Review, late", "start": "2027-03-03T10:00", "tz": "Asia/Tokyo"}),
    );
    assert_eq!(
        starts(&days(&ken, "2027-01-01", 100)),
        ["2027-01-04", "2027-03-03", "2027-04-05"]
    );
    // A new title keeps them; the post stays.
    ev["action"] = json!("calendar_change");
    ev["id"] = json!(id);
    ev["title"] = json!("Design review");
    ok(&aiko, ev);
    let v = days(&ken, "2027-01-01", 100);
    assert_eq!(
        (v.len(), &v[0]["title"], &v[0]["post"]),
        (3, &json!("Design review"), &made["post"])
    );
    // Subscribers get each time.
    let link = ok(&aiko, json!({"action": "calendar_link"}));
    let url = link["url"].as_str().or(link["link"].as_str()).unwrap();
    let ics = crate::tests::http()
        .get(url)
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(ics.matches("SUMMARY:Design review").count() >= 9, "{ics}");
    ok(
        &aiko,
        json!({"action": "calendar_delete", "id": v[0]["id"]}),
    );
    assert_eq!(starts(&days(&ken, "2027-01-01", 100)), ["2027-03-03"]);

    // Whole days, on weekdays, three times.
    ok(
        &aiko,
        json!({"action": "calendar_add", "title": "Fair", "start": "2027-05-06", "all_day": true,
        "repeat": {"every": "week", "days": ["mon", "thu", "fri"], "count": 3}}),
    );
    let v = days(&ken, "2027-05-01", 60);
    assert_eq!(starts(&v), ["2027-05-06", "2027-05-07", "2027-05-10"]);
    assert_eq!(
        (&v[0]["start"], &v[0]["end"]),
        (&json!("2027-05-06"), &json!("2027-05-07"))
    );

    // Brought from elsewhere, once.
    let bring = || {
        let e: blastfurnace_server::calendar::NewEvent = serde_json::from_value(json!({"space": space, "title": "Old", "start": "2027-08-02T09:00", "repeat": {"every": "week"}})).unwrap();
        sv.srv
            .with_store(|s| {
                let by = s.account_by_handle("aiko")?.unwrap().id;
                blastfurnace_server::calendar::bring(
                    s,
                    &by,
                    "ev_bc_1",
                    &e,
                    &["2027-08-09".into()],
                    &json!({"name": "Hana", "url": "https://3.basecamp.com/1"}),
                )
            })
            .unwrap()
    };
    assert_eq!((bring(), bring()), (true, false));
    let v = days(&ken, "2027-08-01", 20);
    assert_eq!(
        (starts(&v), &v[0]["brought"]["name"]),
        (
            vec!["2027-08-02".into(), "2027-08-16".into()],
            &json!("Hana")
        )
    );
}
