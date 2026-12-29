// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: messages that go out later (`scheduled` 3), again and again
//! (`scheduled.repeat`), and reminders (`reminders` 2). Real server, real
//! clients; the author's client does nothing while the server sends.

use super::tests::{client, err, ok};
use super::*;
use blastfurnace_proto::{now_ms, time};
use serde_json::{json, Value};

type Srv = blastfurnace_server::Shared;

fn start() -> (String, Srv, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

struct Team {
    url: String,
    srv: Srv,
    aiko: Client,
    ken: Client,
    space: String,
    dir: tempfile::TempDir,
    _sd: tempfile::TempDir,
}

fn team() -> Team {
    let (url, srv, sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken) = (client(&dir, "aiko"), client(&dir, "ken"));
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "a long enough password"}),
        );
    }
    ok(&aiko, json!({"action": "sync"}));
    let space = id(
        &ok(&aiko, json!({"action": "create_space", "name": "launch"})),
        "space",
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    Team {
        url,
        srv,
        aiko,
        ken,
        space,
        dir,
        _sd: sd,
    }
}

fn id(v: &Value, k: &str) -> String {
    v[k].as_str()
        .unwrap_or_else(|| panic!("no {k} in {v}"))
        .to_string()
}

/// `HH:MM` in UTC, `min` minutes from now.
fn clock(min: i64) -> String {
    time::format_ms(now_ms() + min * 60_000, "%H:%M").unwrap()
}

/// A daily rule whose next time is three minutes away: near enough that
/// the server takes its message when a test moves its time to the past.
/// It ends after some days: a debug build takes long to sign two years.
fn daily() -> Value {
    json!({"every": "day", "time": clock(3), "time_zone": "UTC", "from": time::day(now_ms() - 86_400_000), "count": 15})
}

fn titles(c: &Client, space: &str) -> Vec<String> {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "feed", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .map(|p| id(p, "title"))
        .collect()
}

/// Moves the time of what waits soonest to `ago` ms in the past, and has
/// the server send what is due, as its own round does.
fn make_due(t: &Team, ago: i64) {
    t.srv
        .with_store(|s| {
            s.conn().execute(
                "UPDATE srv_scheduled SET at = ?1 WHERE id = (SELECT id FROM srv_scheduled WHERE state = 'pending' ORDER BY at LIMIT 1)",
                [now_ms() - ago],
            )?;
            Ok(())
        })
        .unwrap();
    // The server's round may have been first.
    blastfurnace_server::scheduled::send_due(&t.srv).unwrap();
}

/// The titles and bodies of what @furnace wrote to someone.
fn notes(c: &Client) -> Vec<String> {
    ok(c, json!({"action": "sync"}));
    let spaces = ok(c, json!({"action": "spaces"}));
    let mut out = vec![];
    for sp in spaces.as_array().unwrap() {
        if sp["kind"] != "dm" {
            continue;
        }
        for p in ok(c, json!({"action": "feed", "space": sp["id"]}))
            .as_array()
            .unwrap()
        {
            let t = ok(c, json!({"action": "tree", "post": p["id"]}));
            out.push(format!(
                "{}\n{}",
                p["title"].as_str().unwrap(),
                t["body"].as_str().unwrap_or("")
            ));
        }
    }
    out
}

fn listed(c: &Client, id: &str) -> Value {
    ok(c, json!({"action": "scheduled"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn a_repeating_message_goes_out_by_the_clock() {
    let t = team();
    // The next whole minute that is far enough ahead.
    let at = (now_ms() + 20_000) / 60_000 * 60_000 + 60_000;
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Standup", "body": "What's next?",
               "repeat": {"every": "day", "time": time::format_ms(at, "%H:%M"), "time_zone": "UTC", "from": time::day(at), "count": 15}}),
    );
    assert_eq!(r["state"], "repeating", "{r}");
    assert_eq!(r["at"], at);
    assert_eq!(r["next"][1]["at"], at + 86_400_000);
    // Aiko's client is closed from here on.
    let Team {
        aiko, ken, space, ..
    } = &t;
    let sent = std::iter::repeat_with(|| {
        std::thread::sleep(std::time::Duration::from_millis(1000));
        titles(ken, space).contains(&"Standup".to_string())
    })
    .take(100)
    .any(|x| x);
    assert!(sent, "the message didn't go out");
    assert!(now_ms() >= at, "it went out early");
    let feed = ok(ken, json!({"action": "feed", "space": space}));
    let p = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Standup")
        .unwrap();
    assert!(p.to_string().contains("aiko"), "Aiko's own post: {p}");
    let l = listed(aiko, &id(&r, "id"));
    assert_eq!(l["last_message"], p["id"], "{l}");
    assert_eq!(l["at"], at + 86_400_000);
}

/// A device may still be signing when the first time comes.
#[test]
fn a_time_that_passed_while_signing_goes_out_at_once() {
    use blastfurnace_proto::series::{Message, Series};
    let t = team();
    let sess = t.aiko.session().unwrap().unwrap();
    let key = t.aiko.device_key().unwrap();
    let at = now_ms() / 60_000 * 60_000;
    let set = |id: String| {
        let x = Series {
            v: 1,
            id,
            account: sess.account.clone(),
            device: sess.device.clone(),
            space: t.space.clone(),
            message: Message::Post {
                title: "Just now".into(),
                body: String::new(),
                post_type: Default::default(),
                card: None,
            },
            repeat: serde_json::from_value(
                json!({"every": "day", "time": time::format_ms(at, "%H:%M"), "time_zone": "UTC", "from": time::day(at), "count": 2}),
            )
            .unwrap(),
            fill: None,
            at: at - 5_000,
            sig: String::new(),
        }
        .sign(&key);
        let events: Vec<_> = [at, at + 86_400_000]
            .iter()
            .map(|ts| {
                let mut ev = blastfurnace_proto::Event::new(
                    &t.space,
                    &sess.account,
                    &sess.device,
                    x.op_at(*ts),
                );
                ev.ts = *ts;
                ev.sign(&key)
            })
            .collect();
        t.srv
            .with_store(|s| {
                blastfurnace_server::scheduled::series_set(
                    s,
                    &sess.account,
                    &sess.device,
                    &x,
                    &events,
                    None,
                )
            })
            .unwrap()
    };
    let r = set(blastfurnace_proto::new_id("sr"));
    assert_eq!(r["next"][0]["at"], at + 86_400_000, "{r}");
    blastfurnace_server::scheduled::send_due(&t.srv).unwrap();
    let n = || {
        titles(&t.ken, &t.space)
            .iter()
            .filter(|x| *x == "Just now")
            .count()
    };
    assert_eq!(n(), 1);
}

#[test]
fn a_repeating_message_is_changed_skipped_and_ended() {
    let t = team();
    let post = id(
        &ok(
            &t.aiko,
            json!({"action": "post", "space": t.space, "title": "Kiln", "body": ""}),
        ),
        "post",
    );
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "post": post, "body": "Check the kiln", "repeat": daily()}),
    );
    let sid = id(&r, "id");
    assert_eq!(r["kind"], "comment");
    let first = r["at"].as_i64().unwrap();
    // Nobody else's.
    assert!(ok(&t.ken, json!({"action": "scheduled"}))
        .as_array()
        .unwrap()
        .is_empty());
    err(&t.ken, json!({"action": "schedule_cancel", "id": sid}));
    // Skipped, and after all not.
    let s = ok(
        &t.aiko,
        json!({"action": "schedule_skip", "id": sid, "at": first}),
    );
    assert_eq!(s["next"][0]["skipped"], true, "{s}");
    assert_eq!(s["at"], first + 86_400_000);
    // Skipping isn't undone by a device that signs more.
    ok(&t.aiko, json!({"action": "sync"}));
    assert_eq!(
        listed(&t.aiko, &sid)["at"].as_i64().unwrap(),
        first + 86_400_000
    );
    ok(
        &t.aiko,
        json!({"action": "schedule_skip", "id": sid, "at": first, "skip": false}),
    );
    assert_eq!(listed(&t.aiko, &sid)["at"], first);
    // New words, the same times.
    let c = ok(
        &t.aiko,
        json!({"action": "schedule_change", "id": sid, "body": "Check the kiln and the door"}),
    );
    assert_eq!(c["at"], first);
    make_due(&t, 0);
    ok(&t.ken, json!({"action": "sync"}));
    let tree = ok(&t.ken, json!({"action": "tree", "post": post})).to_string();
    assert!(tree.contains("Check the kiln and the door"), "{tree}");
    // Weekdays from now on, in Tokyo.
    let c = ok(
        &t.aiko,
        json!({"action": "schedule_change", "id": sid, "repeat": {"every": "week", "days": ["mon", "fri"], "time": "09:00", "time_zone": "Asia/Tokyo"}}),
    );
    assert_eq!(c["at"].as_i64().unwrap() % 86_400_000, 0, "{c}");
    ok(&t.aiko, json!({"action": "schedule_cancel", "id": sid}));
    assert!(listed(&t.aiko, &sid).is_null());
    let left: i64 = t
        .srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT count(*) FROM srv_scheduled", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn after_time_off_only_the_newest_goes_out() {
    let t = team();
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Morning", "repeat": daily()}),
    );
    let sid = id(&r, "id");
    // More than half a day late: this one is skipped, the series goes on.
    make_due(&t, 13 * 3_600_000);
    assert!(!titles(&t.ken, &t.space).contains(&"Morning".to_string()));
    assert_eq!(listed(&t.aiko, &sid)["state"], "repeating");
    // Two missed within half a day: one goes out. (Other words, or it would
    // be the very message that was skipped.)
    ok(
        &t.aiko,
        json!({"action": "schedule_change", "id": sid, "body": "Tea is ready", "repeat": daily()}),
    );
    t.srv
        .with_store(|s| {
            // The newer one is an hour late.
            // The one dated in three minutes; tomorrow's would be too
            // far ahead to go out at all.
            for ago in [3_600_000, 7_200_000] {
                s.conn().execute(
                    "UPDATE srv_scheduled SET at = ?1 WHERE id = (SELECT id FROM srv_scheduled WHERE state = 'pending' AND at > ?2 ORDER BY at LIMIT 1)",
                    [now_ms() - ago, now_ms()],
                )?;
            }
            Ok(())
        })
        .unwrap();
    blastfurnace_server::scheduled::send_due(&t.srv).unwrap();
    let n = titles(&t.ken, &t.space)
        .iter()
        .filter(|x| *x == "Morning")
        .count();
    assert_eq!(n, 1);
    let told = notes(&t.aiko);
    assert!(
        told.iter()
            .any(|n| n.starts_with("Sent late: Morning") && n.contains("60 minutes late")),
        "{told:?}"
    );
}

#[test]
fn whoever_lost_access_is_told_and_nothing_goes_out() {
    let t = team();
    let one = ok(
        &t.ken,
        json!({"action": "schedule", "space": t.space, "title": "From Ken", "in_minutes": 3}),
    );
    make_due(&t, 0);
    assert!(titles(&t.aiko, &t.space).contains(&"From Ken".to_string()));
    assert_eq!(listed(&t.ken, &id(&one, "id"))["state"], "sent");
    let again = ok(
        &t.ken,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Ken daily", "repeat": daily()}),
    );
    let once = ok(
        &t.ken,
        json!({"action": "schedule", "space": t.space, "title": "Ken once", "in_minutes": 2}),
    );
    ok(
        &t.aiko,
        json!({"action": "remove_member", "space": t.space, "handle": "ken"}),
    );
    make_due(&t, 0);
    make_due(&t, 0);
    let all = titles(&t.aiko, &t.space);
    assert!(!all.iter().any(|x| x.starts_with("Ken ")), "{all:?}");
    assert_eq!(listed(&t.ken, &id(&once, "id"))["state"], "failed");
    let l = listed(&t.ken, &id(&again, "id"));
    assert_eq!(l["state"], "repeating", "{l}");
    assert!(l["error"].is_string(), "{l}");
    let told = notes(&t.ken);
    assert!(
        told.iter().any(|n| n.starts_with("Not sent: Ken once")),
        "{told:?}"
    );
    assert!(
        told.iter().any(|n| n.starts_with("Not sent: Ken daily")),
        "{told:?}"
    );
    // Back in the space, both can be started again.
    ok(
        &t.aiko,
        json!({"action": "add_member", "space": t.space, "handle": "ken"}),
    );
    ok(&t.ken, json!({"action": "sync"}));
    let l = ok(
        &t.ken,
        json!({"action": "schedule_change", "id": again["id"]}),
    );
    assert_eq!(l["state"], "repeating");
    ok(
        &t.ken,
        json!({"action": "schedule_change", "id": once["id"], "in_minutes": 2}),
    );
    make_due(&t, 0);
    assert!(titles(&t.aiko, &t.space).contains(&"Ken once".to_string()));
}

#[test]
fn a_changed_message_goes_out_once() {
    let t = team();
    let a = ok(
        &t.aiko,
        json!({"action": "schedule", "space": t.space, "title": "Drfat", "body": "Agenda", "type": "announcement", "in_minutes": 60}),
    );
    let b = ok(
        &t.aiko,
        json!({"action": "schedule_change", "id": a["id"], "title": "Draft", "in_minutes": 3}),
    );
    assert_eq!(
        (&b["title"], &b["body"], &b["type"]),
        (&json!("Draft"), &json!("Agenda"), &json!("announcement"))
    );
    err(
        &t.ken,
        json!({"action": "schedule_change", "id": b["id"], "title": "Mine"}),
    );
    make_due(&t, 0);
    let all = titles(&t.ken, &t.space);
    assert!(
        all.contains(&"Draft".to_string()) && !all.contains(&"Drfat".to_string()),
        "{all:?}"
    );
    assert!(listed(&t.aiko, &id(&a, "id")).is_null());
}

/// A device that is signed out takes what it signed with it, and its owner
/// hears at once; another of their devices starts it again.
#[test]
fn signing_a_device_out_stops_what_it_signed() {
    let t = team();
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Weekly", "repeat": daily()}),
    );
    let phone = client(&t.dir, "phone");
    ok(
        &phone,
        json!({"action": "sign_in", "server": t.url, "handle": "aiko", "password": "a long enough password"}),
    );
    ok(&phone, json!({"action": "sync"}));
    let mac = t.aiko.require_session().unwrap().device;
    t.srv
        .with_store(|s| {
            let d = s.device(&mac)?.unwrap();
            s.upsert_device(&blastfurnace_proto::DeviceInfo { revoked: true, ..d })
        })
        .unwrap();
    blastfurnace_server::scheduled::tidy(&t.srv).unwrap();
    let l = listed(&phone, &id(&r, "id"));
    assert_eq!(l["state"], "stopped", "{l}");
    let told = notes(&phone);
    assert!(told.iter().any(|n| n.contains("signed out")), "{told:?}");
    let l = ok(&phone, json!({"action": "schedule_change", "id": r["id"]}));
    assert_eq!(l["state"], "repeating");
    make_due(&t, 0);
    assert!(titles(&t.ken, &t.space).contains(&"Weekly".to_string()));
}

/// Another device of the author signs more, but only for a series one of
/// their own devices signed.
#[test]
fn devices_sign_ahead_only_what_their_owner_wrote() {
    let t = team();
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Daily",
               "repeat": {"every": "day", "time": clock(60), "time_zone": "UTC", "from": time::day(now_ms())}}),
    );
    let sid = id(&r, "id");
    let forget = |n: i64| {
        t.srv
            .with_store(|s| {
                s.conn().execute(
                    "DELETE FROM srv_scheduled WHERE id IN (SELECT id FROM srv_scheduled ORDER BY at DESC LIMIT ?1)",
                    [n],
                )?;
                Ok(())
            })
            .unwrap();
    };
    let count = || -> i64 {
        t.srv
            .with_store(|s| {
                Ok(s.conn()
                    .query_row("SELECT count(*) FROM srv_scheduled", [], |r| r.get(0))?)
            })
            .unwrap()
    };
    let full = count();
    assert!(full > 180, "{full}");
    forget(100);
    let phone = client(&t.dir, "phone");
    ok(
        &phone,
        json!({"action": "sign_in", "server": t.url, "handle": "aiko", "password": "a long enough password"}),
    );
    ok(&phone, json!({"action": "sync"}));
    // The first sync learns what the server can do; the next one signs.
    ok(&phone, json!({"action": "sync"}));
    assert_eq!(count(), full);
    // A server that changes the words gets nothing signed.
    forget(100);
    t.srv
        .with_store(|s| {
            s.conn().execute(
                "UPDATE srv_scheduled_series SET json = replace(json, 'Daily', 'Hacked') WHERE id = ?1",
                [&sid],
            )?;
            Ok(())
        })
        .unwrap();
    phone
        .with_store(|s| s.meta_delete("series_looked"))
        .unwrap();
    ok(&phone, json!({"action": "sync"}));
    assert_eq!(count(), full - 100);
    err(&phone, json!({"action": "schedule_change", "id": sid}));
}

#[test]
fn encrypted_spaces_hold_on_the_device_and_never_repeat() {
    let t = team();
    let sp = id(
        &ok(
            &t.aiko,
            json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
        ),
        "space",
    );
    ok(&t.aiko, json!({"action": "sync"}));
    let e = err(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": sp, "title": "No", "repeat": daily()}),
    );
    assert!(e.to_string().contains("encrypted"), "{e}");
    let h = ok(
        &t.aiko,
        json!({"action": "schedule", "space": sp, "title": "Secret", "in_minutes": 5}),
    );
    let h2 = ok(
        &t.aiko,
        json!({"action": "schedule_change", "id": h["id"], "title": "Secret two", "in_minutes": 9}),
    );
    assert_eq!(h2["title"], "Secret two");
    let all = ok(&t.aiko, json!({"action": "scheduled"}));
    assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all[0]["on_device"], true);
}

#[test]
fn reminders_come_at_their_time_as_a_message() {
    let t = team();
    // All day is quiet: a reminder set for oneself at a time comes anyway.
    ok(
        &t.aiko,
        json!({"action": "bellows_me", "quiet_start": "00:00", "quiet_end": "23:59", "tz_offset": 0}),
    );
    let r = ok(
        &t.aiko,
        json!({"action": "remind", "text": "Call the potter", "at": now_ms() + 1000}),
    );
    assert!(r["id"].is_string());
    let came = std::iter::repeat_with(|| {
        std::thread::sleep(std::time::Duration::from_millis(500));
        notes(&t.aiko)
            .iter()
            .any(|n| n.starts_with("⏰ Call the potter") && n.contains("@aiko"))
    })
    .take(40)
    .any(|x| x);
    assert!(came, "{:?}", notes(&t.aiko));
}

#[test]
fn reminders_repeat_by_the_calendar_and_change() {
    let t = team();
    let r = ok(
        &t.aiko,
        json!({"action": "remind", "text": "Timesheet", "repeat": {"every": "month", "days": ["fri"], "week": -1, "time": "17:00", "time_zone": "Asia/Tokyo"}}),
    );
    let mine = |c: &Client| ok(c, json!({"action": "bellows"}))["reminders"].clone();
    let l = mine(&t.aiko);
    assert_eq!(l[0]["kind"], "repeat", "{l}");
    assert_eq!(l[0]["repeat"]["week"], -1);
    assert_eq!(l[0]["mine"], true);
    let first = l[0]["at"].as_i64().unwrap();
    // It goes off and moves to next month's last Friday.
    t.srv
        .with_store(|s| {
            s.conn()
                .execute("UPDATE srv_reminders SET at = ?1", [now_ms() - 1000])?;
            Ok(())
        })
        .unwrap();
    t.srv.with_store(|s| t.srv.fire_due_reminders(s)).unwrap();
    assert!(notes(&t.aiko).iter().any(|n| n.contains("Timesheet")));
    let l = mine(&t.aiko);
    assert_eq!(l[0]["at"], first, "the next one after now: {l}");
    err(
        &t.ken,
        json!({"action": "remind_change", "id": r["id"], "text": "x"}),
    );
    let at = now_ms() + 3_600_000;
    ok(
        &t.aiko,
        json!({"action": "remind_change", "id": r["id"], "text": "Timesheet now", "at": at}),
    );
    let l = mine(&t.aiko);
    assert_eq!(
        (&l[0]["kind"], &l[0]["at"], &l[0]["text"]),
        (&json!("at"), &json!(at), &json!("Timesheet now"))
    );
    assert!(l[0]["repeat"].is_null());
}

/// Makes everyone's last sign of life `days` ago.
fn quiet(t: &Team, days: i64) {
    t.srv
        .with_store(|s| {
            s.conn().execute(
                "UPDATE srv_still_here SET at = ?1",
                [now_ms() - days * 86_400_000],
            )?;
            Ok(())
        })
        .unwrap();
    blastfurnace_server::scheduled::tidy(&t.srv).unwrap();
}

#[test]
fn nobody_heard_from_the_author_so_it_pauses() {
    let t = team();
    // On for longer than what is left of the ninety days.
    let mut long = daily();
    long["count"] = json!(45);
    let sid = id(
        &ok(
            &t.ken,
            json!({"action": "schedule_repeat", "space": t.space, "title": "Weekly report", "repeat": long}),
        ),
        "id",
    );
    make_due(&t, 0);
    let asks = |c: &Client, title: &str| {
        notes(c)
            .iter()
            .filter(|n| n.starts_with(title))
            .cloned()
            .collect::<Vec<_>>()
    };
    let (q, about) = ("Still want these to go out?", "ken's repeating messages");
    quiet(&t, 50);
    assert_eq!(asks(&t.ken, q).len(), 0);
    // Syncing isn't a sign of life: the questions come, each once.
    for (days, n, admins) in [(61, 1, 0), (62, 1, 0), (77, 2, 0), (84, 3, 1), (89, 4, 1)] {
        quiet(&t, days);
        let k = asks(&t.ken, q);
        assert_eq!(k.len(), n, "after {days} days: {k:?}");
        assert!(k[0].contains("Weekly report"), "{k:?}");
        assert_eq!(asks(&t.aiko, about).len(), admins, "after {days} days");
    }
    // Opening the app ends it.
    let r = ok(&t.ken, json!({"action": "still_here"}));
    assert!(r["good_until"].as_i64().unwrap() > now_ms() + 89 * 86_400_000);
    // Nobody answers this time: nothing goes out, and it pauses.
    quiet(&t, 91);
    let before = titles(&t.aiko, &t.space).len();
    // Tomorrow's, which is the next.
    make_due(&t, 0);
    assert_eq!(titles(&t.aiko, &t.space).len(), before);
    let l = listed(&t.ken, &sid);
    assert_eq!(
        (&l["state"], &l["paused_by"]),
        (&json!("paused"), &json!("quiet")),
        "{l}"
    );
    assert_eq!(asks(&t.ken, "Your repeating messages are paused").len(), 1);
    // Being back isn't enough: someone says so for each.
    ok(&t.ken, json!({"action": "still_here"}));
    assert_eq!(listed(&t.ken, &sid)["state"], "paused");
    // An admin can't start it in Ken's name, but goes on in their own.
    err(
        &t.aiko,
        json!({"action": "schedule_pause", "id": sid, "paused": false}),
    );
    let all = ok(
        &t.aiko,
        json!({"action": "schedule_space", "space": t.space}),
    );
    assert_eq!(all[0]["title"], "Weekly report", "{all}");
    assert_eq!(all[0]["account"]["handle"], "ken");
    err(
        &t.ken,
        json!({"action": "schedule_space", "space": t.space}),
    );
    let l = ok(
        &t.ken,
        json!({"action": "schedule_pause", "id": sid, "paused": false}),
    );
    assert_eq!(l["state"], "repeating", "{l}");
    let mine = ok(
        &t.aiko,
        json!({"action": "schedule_take_over", "id": sid, "space": t.space}),
    );
    assert_eq!(
        (&mine["title"], &mine["state"]),
        (&json!("Weekly report"), &json!("repeating"))
    );
    assert_eq!(listed(&t.ken, &sid)["state"], "ended");
    assert_eq!(asks(&t.ken, "aiko took over: Weekly report").len(), 1);
}

#[test]
fn admins_pause_and_see_words_only_once_they_went_out() {
    let t = team();
    let sid = id(
        &ok(
            &t.ken,
            json!({"action": "schedule_repeat", "space": t.space, "title": "Surprise", "repeat": daily()}),
        ),
        "id",
    );
    let all = ok(
        &t.aiko,
        json!({"action": "schedule_space", "space": t.space}),
    );
    assert_eq!(all[0]["words_hidden"], true, "{all}");
    assert!(!all.to_string().contains("Surprise"), "{all}");
    err(
        &t.aiko,
        json!({"action": "schedule_take_over", "id": sid, "space": t.space}),
    );
    let p = ok(&t.aiko, json!({"action": "schedule_pause", "id": sid}));
    assert!(!p.to_string().contains("Surprise"), "{p}");
    make_due(&t, 0);
    assert!(!titles(&t.aiko, &t.space).contains(&"Surprise".to_string()));
    assert_eq!(listed(&t.ken, &sid)["paused_by"], "admin");
    ok(
        &t.aiko,
        json!({"action": "schedule_pause", "id": sid, "paused": false}),
    );
    assert_eq!(listed(&t.ken, &sid)["state"], "repeating");
    // Everything of one person: a server admin.
    err(
        &t.ken,
        json!({"action": "schedule_pause_person", "handle": "aiko"}),
    );
    let n = ok(
        &t.aiko,
        json!({"action": "schedule_pause_person", "handle": "ken"}),
    );
    assert_eq!(n["paused"], 1);
}

#[test]
fn far_ahead_the_author_says_what_happens_without_them() {
    let t = team();
    let far = |title: &str, answer: Value| json!({"action": "schedule", "space": t.space, "title": title, "in_minutes": 60 * 24 * 400, "even_if_unreachable": answer});
    let e = err(&t.ken, far("Unanswered", Value::Null));
    assert!(e.to_string().contains("even_if_unreachable"), "{e}");
    let yes = id(&ok(&t.ken, far("Letter", json!(true))), "id");
    let no = id(&ok(&t.ken, far("Party", json!(false))), "id");
    assert_eq!(listed(&t.ken, &yes)["even_if_unreachable"], true);
    quiet(&t, 100);
    // Dated too far ahead to be applied today, so only the check is seen.
    make_due(&t, 0);
    make_due(&t, 0);
    let error = |i: &str| listed(&t.ken, i)["error"].as_str().unwrap().to_string();
    assert!(error(&no).contains("no sign of you"), "{}", error(&no));
    assert!(!error(&yes).contains("no sign of you"), "{}", error(&yes));
}

#[test]
fn fill_in_words_follow_the_day_each_is_planned_for() {
    let t = team();
    let title = "Your rent for {{due.month}} is due on the {{due.day}}";
    let rule = json!({"every": "month", "month_day": 20, "time": "09:00", "time_zone": "Asia/Tokyo", "from": "2027-01-01"});
    let fill = json!({"language": "en", "due_day": 5});
    let p = ok(
        &t.aiko,
        json!({"action": "schedule_preview", "title": title, "repeat": rule, "fill": fill}),
    );
    let a = p["next"][0]["title"].as_str().unwrap().to_string();
    let b = p["next"][1]["title"].as_str().unwrap().to_string();
    assert!(
        a.starts_with("Your rent for ") && a.ends_with(" is due on the 5th") && a != b,
        "{p}"
    );
    assert_eq!(p["words"]["day"], "20th");
    let r = ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": title, "repeat": rule, "fill": fill}),
    );
    // Listed as written; what was signed says the month.
    assert_eq!(r["title"], title);
    let signed: Vec<String> = t
        .srv
        .with_store(|s| {
            Ok(s.conn()
                .prepare(
                    "SELECT json_extract(json, '$.event.op.title') FROM srv_scheduled ORDER BY at",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(signed[..2], [a, b]);
    assert!(signed.len() >= 23, "two years are signed: {}", signed.len());
    let e = err(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Dear {{recipient.name}}", "repeat": rule, "fill": fill}),
    );
    assert!(e.to_string().contains("fill-in word"), "{e}");
    // Without fill, braces are only braces.
    ok(
        &t.aiko,
        json!({"action": "schedule_repeat", "space": t.space, "title": "Use {{month}}", "repeat": rule}),
    );
}
