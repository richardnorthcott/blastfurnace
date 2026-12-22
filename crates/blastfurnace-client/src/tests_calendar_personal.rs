// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A person's own calendar links (`calendar.personal`): someone's iCal
//! link added once on the server, seen only by whoever added it.

use crate::tests::{client, err, ok, start_server, tiny_server};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

/// YYYYMMDD of the day `days` from now (UTC).
fn day(days: i64) -> String {
    let z = blastfurnace_proto::now_ms() / 86_400_000 + days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}")
}

#[test]
fn a_private_calendar_link_is_seen_only_by_who_added_it() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            &c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let (start, end) = (day(2), day(3));
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dentist-1\r\nDTSTART;VALUE=DATE:{start}\r\nDTEND;VALUE=DATE:{end}\r\nSUMMARY:Dentist\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let feed = tiny_server(Arc::new(
        move |_: &str, _: &str, _: &HashMap<String, String>, _: &[u8]| {
            (
                200,
                vec![("Content-Type".into(), "text/calendar".into())],
                ics.clone(),
            )
        },
    ));
    // Aiko (the server's admin, so a local address is allowed) adds Mia's
    // published calendar, Mia being outside the team.
    let link = format!("{feed}/mia.ics");
    let v = ok(
        &aiko,
        json!({"action": "calendar_connect", "name": "Mia", "kind": "ics", "url": link,
               "private": true, "subject": {"kind": "person", "name": "Mia Sato"}}),
    );
    assert_eq!(v["events"], 1, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let mine = ok(&aiko, json!({"action": "calendars"}));
    assert_eq!(mine[0]["private"], true, "{mine}");
    assert_eq!(mine[0]["subject"]["name"], "Mia Sato");
    let cal = ok(&aiko, json!({"action": "calendar", "days": 14}));
    let e = cal
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["title"] == "Dentist")
        .unwrap_or_else(|| panic!("{cal}"));
    assert_eq!(e["private"], true);
    assert_eq!(e["subject"]["kind"], "person");

    // Ken doesn't see it, can't remove it, and can't find it by search.
    assert_eq!(ok(&ken, json!({"action": "calendars"})), json!([]));
    let kc = ok(&ken, json!({"action": "calendar", "days": 14}));
    assert!(!kc.to_string().contains("Dentist"), "{kc}");
    let e = err(&ken, json!({"action": "calendar_disconnect", "id": id}));
    assert!(e.to_string().contains("not found"), "{e}");
    // A private calendar has no space.
    let e = err(
        &aiko,
        json!({"action": "calendar_connect", "name": "X", "kind": "ics", "url": link,
               "private": true, "space": "s_whatever"}),
    );
    assert!(e.to_string().contains("no space"), "{e}");
    ok(&aiko, json!({"action": "calendar_disconnect", "id": id}));
    assert_eq!(ok(&aiko, json!({"action": "calendars"})), json!([]));
}
