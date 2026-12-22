// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Rooms and vehicles (`calendar.resources`), bookings that never overlap
//! (`calendar.bookings`) and finding a time (`calendar.free`).

use crate::tests::{client, err, ok, start_server, tiny_server};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// (y, m, d) of the day `days` from now (UTC).
fn ymd(days: i64) -> (i64, i64, i64) {
    let z = blastfurnace_proto::now_ms() / 86_400_000 + days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The next Wednesday at least two days away, as 2026-12-23.
fn wednesday() -> (String, String) {
    let today = blastfurnace_proto::now_ms() / 86_400_000;
    // 1970-01-01 was a Thursday (weekday 4, Monday 1).
    let mut n = 2;
    while (today + n + 3).rem_euclid(7) + 1 != 3 {
        n += 1;
    }
    let (y, m, d) = ymd(n);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}{m:02}{d:02}"),
    )
}

fn account(c: &crate::Client) -> String {
    c.require_session().unwrap().account
}

fn slots(v: &Value) -> Vec<String> {
    v["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["start"].as_str().unwrap()[11..16].to_string())
        .collect()
}

#[test]
fn rooms_are_booked_once_and_free_times_respect_private_calendars() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mia = client(&dir, "mia");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken"), (&mia, "mia")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let (ken_id, mia_id) = (account(&ken), account(&mia));
    let (day, compact) = wednesday();
    // The room's own calendar elsewhere: taken 09:00 to 10:00 Tokyo time.
    let room_ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:standup-1\r\nDTSTART;TZID=Asia/Tokyo:{compact}T090000\r\nDTEND;TZID=Asia/Tokyo:{compact}T100000\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    // Mia's own calendar: busy 13:00 to 15:00 Tokyo time.
    let mia_ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dentist-1\r\nDTSTART;TZID=Asia/Tokyo:{compact}T130000\r\nDTEND;TZID=Asia/Tokyo:{compact}T150000\r\nSUMMARY:Dentist\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let feed = tiny_server(Arc::new(
        move |_: &str, path: &str, _: &HashMap<String, String>, _: &[u8]| {
            let body = if path.starts_with("/mia") {
                mia_ics.clone()
            } else {
                room_ics.clone()
            };
            (
                200,
                vec![("Content-Type".into(), "text/calendar".into())],
                body,
            )
        },
    ));

    // Only an admin sets up a room; Aiko is the server's admin.
    let e = err(
        &ken,
        json!({"action": "resource_set", "kind": "room", "name": "Fuji"}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    let room = ok(
        &aiko,
        json!({"action": "resource_set", "kind": "room", "name": "Fuji", "location": "3F",
               "capacity": 8, "url": format!("{feed}/fuji.ics")}),
    );
    let rid = room["id"].as_str().unwrap().to_string();
    assert!(room["feed"].is_string(), "{room}");
    let list = ok(&ken, json!({"action": "resources"}));
    assert_eq!(list[0]["name"], "Fuji", "{list}");

    // A booking over the room's own event is refused, and says why.
    let e = err(
        &ken,
        json!({"action": "book", "resource": rid, "start": format!("{day}T09:30"), "end": format!("{day}T10:30"),
               "tz": "Asia/Tokyo", "title": "Planning"}),
    );
    assert!(
        e.to_string().contains("conflict") && e.to_string().contains("Standup"),
        "{e}"
    );
    let b = ok(
        &ken,
        json!({"action": "book", "resource": rid, "start": format!("{day}T10:00"), "end": format!("{day}T11:00"),
               "tz": "Asia/Tokyo", "title": "Planning", "people": [mia_id]}),
    );
    let bid = b["booking"]["id"].as_str().unwrap().to_string();
    // Another overlapping booking is refused, in another zone too
    // (10:30 Tokyo is 01:30 UTC).
    let e = err(
        &aiko,
        json!({"action": "book", "resource": rid, "start": format!("{day}T01:30"), "end": format!("{day}T02:00"),
               "tz": "UTC", "title": "Call"}),
    );
    assert!(e.to_string().contains("conflict"), "{e}");
    // It shows in the calendar, and in the room's own iCal link.
    let cal = ok(&aiko, json!({"action": "calendar", "days": 14}));
    let ev = cal
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["booking"] == bid.as_str())
        .unwrap_or_else(|| panic!("{cal}"));
    assert_eq!(ev["resource"]["name"], "Fuji");
    // The test server's public address isn't its port: use the path.
    let link = room["ics_url"].as_str().unwrap();
    let path = &link[link.find("/v1/").unwrap()..];
    let ics = reqwest::blocking::get(format!("{url}{path}"))
        .unwrap()
        .text()
        .unwrap();
    assert!(ics.contains("Planning"), "{ics}");
    let bad =
        reqwest::blocking::get(format!("{url}/v1/calendar/resources/{rid}/ics?key=wrong")).unwrap();
    assert_eq!(bad.status(), 404);

    // Mia's calendar, private to Aiko who added it (a local address needs
    // the server's admin).
    ok(
        &aiko,
        json!({"action": "calendar_connect", "name": "Mia", "kind": "ics", "url": format!("{feed}/mia.ics"),
               "private": true, "subject": {"kind": "person", "name": "Mia", "account": mia_id}}),
    )
    .to_string();
    let ask = json!({"action": "free_times", "people": [mia_id], "resources": [rid], "from": day, "to": day,
                     "minutes": 60, "hours": {"start": "09:00", "end": "17:00", "tz": "Asia/Tokyo", "weekdays": [3]}});
    let k = ok(&aiko, ask.clone());
    assert_eq!(k["unknown"], json!([]), "{k}");
    // 09:00 is the standup, 10:00 the booking (Mia's too), 13:00 and 14:00
    // her dentist, 12:30 overlaps it; slots are every quarter hour.
    let s = slots(&k);
    assert!(
        s.contains(&"11:00".to_string()) && s.contains(&"15:00".to_string()),
        "{k}"
    );
    for taken in [
        "09:00", "09:30", "10:00", "10:15", "12:30", "13:00", "14:00",
    ] {
        assert!(!s.contains(&taken.to_string()), "{taken} {k}");
    }
    assert_eq!(k["slots"][0]["resources_free"], json!([rid]));
    // Ken can't see Aiko's private calendar of Mia: Mia is unknown to him,
    // not free, though her booking still counts.
    let a = ok(&ken, ask);
    assert_eq!(a["unknown"][0]["id"], mia_id.as_str(), "{a}");
    assert!(!a.to_string().contains("Dentist"));
    // Ken, with no calendar of his own, is unknown.
    let v = ok(
        &mia,
        json!({"action": "free_times", "people": [ken_id], "from": day, "to": day, "minutes": 30}),
    );
    assert_eq!(v["unknown"][0]["handle"], "ken", "{v}");

    // Only whoever booked it (or an admin) cancels it.
    let e = err(&mia, json!({"action": "booking_cancel", "booking": bid}));
    assert!(e.to_string().contains("forbidden"), "{e}");
    ok(&ken, json!({"action": "booking_cancel", "booking": bid}));
    assert_eq!(
        ok(
            &ken,
            json!({"action": "bookings", "resource": rid, "from": day})
        ),
        json!([])
    );
    ok(&aiko, json!({"action": "resource_remove", "id": rid}));
    assert_eq!(ok(&ken, json!({"action": "resources"})), json!([]));
}
