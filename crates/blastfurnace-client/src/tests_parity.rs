// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: the everyday chat features (pins, saved items, status and do
//! not disturb, user groups, keywords, scheduled messages, link previews,
//! group direct messages, forwarding, templates) and the Discord import.

use crate::tests::{card_field, client, err, ok, start_server, tiny_server, Handler};
use crate::Client;
use serde_json::{json, Value};

fn register(c: &Client, url: &str, handle: &str, name: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": name, "password": "correct horse battery"}),
    );
}

/// Aiko and Ken (and Mia) on one server, in one space; answers the space.
fn team(url: &str, dir: &tempfile::TempDir) -> (Client, Client, Client, String) {
    let aiko = client(dir, "aiko");
    let ken = client(dir, "ken");
    let mia = client(dir, "mia");
    register(&aiko, url, "aiko", "Aiko");
    register(&ken, url, "ken", "Ken");
    register(&mia, url, "mia", "Mia");
    ok(&aiko, json!({"action": "sync"}));
    let sp = ok(&aiko, json!({"action": "create_space", "name": "launch"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": sp, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    (aiko, ken, mia, sp)
}

fn reasons(c: &Client, post: &str) -> Vec<String> {
    ok(c, json!({"action": "sync"}));
    let l = ok(c, json!({"action": "lanes"}));
    l["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["card"]["id"] == post)
        .map(|i| {
            i["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn pins_saved_items_status_and_do_not_disturb() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    let post = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Launch plan", "body": "Dates and owners"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let comment = ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Venue booked"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "sync"}));

    // Pins: members pin posts and comments; everyone in the space sees them.
    ok(&ken, json!({"action": "pin", "target": post}));
    ok(&aiko, json!({"action": "pin", "target": comment}));
    let pins = ok(&aiko, json!({"action": "pins", "space": sp}));
    assert_eq!(pins.as_array().unwrap().len(), 2, "{pins}");
    let p = pins
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["target"] == post)
        .unwrap();
    assert_eq!(p["title"], "Launch plan");
    assert_eq!(p["kind"], "post");
    // Mia isn't in the space: no pins, no pinning.
    err(&mia, json!({"action": "pins", "space": sp}));
    err(&mia, json!({"action": "pin", "target": post}));
    ok(
        &ken,
        json!({"action": "pin", "target": comment, "on": false}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "pins", "space": sp}))
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Saved items are your own.
    ok(
        &ken,
        json!({"action": "save", "target": comment, "note": "call the venue"}),
    );
    let saved = ok(&ken, json!({"action": "saved"}));
    assert_eq!(saved[0]["target"], comment.as_str(), "{saved}");
    assert_eq!(saved[0]["note"], "call the venue");
    assert_eq!(saved[0]["space"], sp.as_str());
    assert_eq!(
        ok(&aiko, json!({"action": "saved"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    err(&mia, json!({"action": "save", "target": post}));
    ok(
        &ken,
        json!({"action": "save", "target": comment, "done": true}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "saved"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        ok(&ken, json!({"action": "saved", "done": true}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Deleted things drop out of pins and saved items.
    ok(&aiko, json!({"action": "delete", "target": comment}));
    assert_eq!(
        ok(&ken, json!({"action": "saved", "done": true}))
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Status, presence and do not disturb.
    let st = ok(
        &ken,
        json!({"action": "set_status", "emoji": "🌴", "text": "On holiday", "in_minutes": 60}),
    );
    assert_eq!(st["text"], "On holiday");
    assert_eq!(st["presence"], "active");
    assert!(st["until"].as_i64().unwrap() > blastfurnace_proto::now_ms());
    let all = ok(&aiko, json!({"action": "presence"}));
    let k = all
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["handle"] == "ken")
        .unwrap();
    assert_eq!(k["emoji"], "🌴");
    assert!(all
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["handle"] != "furnace"));
    let one = ok(&aiko, json!({"action": "presence", "handles": ["@ken"]}));
    assert_eq!(one.as_array().unwrap().len(), 1);
    ok(&ken, json!({"action": "set_status", "dnd_minutes": 30}));
    let k = ok(&aiko, json!({"action": "presence", "handles": "ken"}));
    assert_eq!(k[0]["presence"], "dnd");
    assert_eq!(k[0]["text"], "On holiday");
    // Do not disturb isn't saved over the person's quiet hours.
    let prefs = ok(&ken, json!({"action": "delivery_prefs"}));
    assert_eq!(prefs["quiet_start"], "22:00", "{prefs}");
    err(
        &ken,
        json!({"action": "set_status", "text": "x".repeat(101)}),
    );
    ok(
        &ken,
        json!({"action": "set_status", "clear": true, "dnd_minutes": 0}),
    );
    let k = ok(&aiko, json!({"action": "presence", "handles": "ken"}));
    assert_eq!(k[0]["presence"], "active");
    assert_eq!(k[0]["text"], "");
}

#[test]
fn user_groups_everyone_and_keywords_reach_needs_you() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    let g = ok(
        &aiko,
        json!({"action": "usergroup", "handle": "@design", "name": "Design team", "members": ["ken", "mia"]}),
    );
    assert_eq!(g["members"], json!(["ken", "mia"]));
    // A group's handle isn't anyone's, and no one can take it (or @everyone) later.
    err(&aiko, json!({"action": "usergroup", "handle": "ken"}));
    err(&aiko, json!({"action": "usergroup", "handle": "everyone"}));
    let later = client(&dir, "later");
    err(
        &later,
        json!({"action": "register", "server": url, "handle": "design", "name": "D", "password": "correct horse battery"}),
    );
    err(
        &later,
        json!({"action": "register", "server": url, "handle": "here", "name": "H", "password": "correct horse battery"}),
    );
    // Only its maker (or a server admin) changes it.
    err(
        &mia,
        json!({"action": "usergroup", "handle": "design", "remove": ["ken"]}),
    );
    let gs = ok(&ken, json!({"action": "usergroups"}));
    assert_eq!(gs[0]["mine"], true, "{gs}");

    let p1 = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Logo", "body": "@design please look"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(reasons(&ken, &p1), vec!["Aiko mentioned @design"]);
    let p2 = ok(&aiko, json!({"action": "post", "space": sp, "title": "Heads up", "body": "@everyone we ship Friday"}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(reasons(&ken, &p2), vec!["Aiko mentioned @everyone"]);

    // Keywords.
    let kw = ok(
        &ken,
        json!({"action": "set_keywords", "keywords": ["Invoice", "invoice", "  release notes "]}),
    );
    assert_eq!(kw["keywords"], json!(["invoice", "release notes"]));
    assert_eq!(
        ok(&ken, json!({"action": "keywords"}))["keywords"],
        kw["keywords"]
    );
    let p3 = ok(&aiko, json!({"action": "post", "space": sp, "title": "Budget", "body": "The INVOICE is attached"}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(reasons(&ken, &p3), vec!["mentions \"invoice\""]);
    let p4 = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Lunch", "body": "Pizza?"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "comment", "post": p4, "body": "draft the release notes too"}),
    );
    assert_eq!(reasons(&ken, &p4), vec!["mentions \"release notes\""]);
    // Reading the post clears it.
    ok(&ken, json!({"action": "mark_read", "post": p3}));
    assert!(reasons(&ken, &p3).is_empty());
    // Taking Ken out of the group stops its mentions reaching him.
    ok(
        &aiko,
        json!({"action": "usergroup", "handle": "design", "remove": ["ken"]}),
    );
    ok(&ken, json!({"action": "usergroups"}));
    let p5 = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Icons", "body": "@design icons next"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(reasons(&ken, &p5).is_empty());
    ok(
        &aiko,
        json!({"action": "usergroup_delete", "handle": "design"}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "usergroups"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn scheduled_messages_go_out_on_time_and_can_be_cancelled() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    let post = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Standup", "body": ""}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    // Far enough ahead that a busy machine still schedules both before
    // the server's ten-second minimum runs out.
    let at = blastfurnace_proto::now_ms() + 20_000;
    let s1 = ok(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Good morning", "body": "Agenda below", "at": at}),
    );
    assert_eq!(s1["state"], "pending");
    let s2 = ok(
        &aiko,
        json!({"action": "schedule", "post": post, "body": "Reminder: standup now", "at": at}),
    );
    let s3 = ok(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Never mind", "in_minutes": 30}),
    );
    // Too soon, too late, or someone else's: refused.
    err(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Now", "at": blastfurnace_proto::now_ms()}),
    );
    err(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Later", "in_minutes": 60 * 24 * 400}),
    );
    err(&ken, json!({"action": "schedule_cancel", "id": s3["id"]}));
    ok(&aiko, json!({"action": "schedule_cancel", "id": s3["id"]}));
    let list = ok(&aiko, json!({"action": "scheduled"}));
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    // Nothing shows before its time.
    ok(&ken, json!({"action": "sync"}));
    let feed = ok(&ken, json!({"action": "feed", "space": sp}));
    assert!(feed
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["title"] != "Good morning"));
    let mut seen = false;
    for _ in 0..120 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        ok(&ken, json!({"action": "sync"}));
        let feed = ok(&ken, json!({"action": "feed", "space": sp}));
        if feed
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["title"] == "Good morning")
        {
            seen = true;
            break;
        }
    }
    assert!(seen, "the scheduled post didn't go out");
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert!(tree.to_string().contains("Reminder: standup now"), "{tree}");
    let list = ok(&aiko, json!({"action": "scheduled"}));
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|x| x["state"] == "sent"),
        "{list}"
    );
    assert!(list.as_array().unwrap().iter().any(|x| x["id"] == s2["id"]));
}

#[test]
fn link_previews_are_fetched_safely_and_cached() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _ken, mia, sp) = team(&url, &dir);
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h2 = hits.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |_m, path, _h, _b| {
        h2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match path {
            "/story" => (
                200,
                vec![("content-type".into(), "text/html; charset=utf-8".into())],
                r#"<html><head><title>x</title><meta property="og:title" content="Spring launch">
                   <meta property="og:description" content="All the details"><meta property="og:site_name" content="Example"></head></html>"#.into(),
            ),
            "/moved" => (302, vec![("location".into(), "/story".into())], String::new()),
            "/inside" => (302, vec![("location".into(), "http://169.254.169.254/latest/".into())], String::new()),
            _ => (404, vec![], String::new()),
        }
    });
    let site = tiny_server(handler);
    let port: u16 = site.rsplit(':').next().unwrap().parse().unwrap();
    blastfurnace_server::unfurl::allow_loopback_port_for_tests(port);
    let v = ok(
        &aiko,
        json!({"action": "unfurl", "url": format!("{site}/story"), "space": sp}),
    );
    assert_eq!(v["title"], "Spring launch", "{v}");
    assert_eq!(v["site_name"], "Example");
    assert_eq!(v["cached"], false);
    assert_eq!(v["card"]["kind"], "link");
    assert_eq!(
        card_field(&json!({"card": v["card"]}), "Description"),
        "All the details"
    );
    let again = ok(
        &aiko,
        json!({"action": "unfurl", "url": format!("{site}/story#top")}),
    );
    assert_eq!(again["cached"], true);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Redirects are followed, and checked again each time.
    assert_eq!(
        ok(
            &aiko,
            json!({"action": "unfurl", "url": format!("{site}/moved")})
        )["title"],
        "Spring launch"
    );
    let e = err(
        &aiko,
        json!({"action": "unfurl", "url": format!("{site}/inside")}),
    );
    assert!(e.to_string().contains("private network"), "{e}");
    // Loopback, private and odd addresses, and spaces you aren't in.
    err(&aiko, json!({"action": "unfurl", "url": url}));
    err(
        &aiko,
        json!({"action": "unfurl", "url": "http://10.0.0.1/"}),
    );
    err(
        &aiko,
        json!({"action": "unfurl", "url": "file:///etc/passwd"}),
    );
    err(
        &mia,
        json!({"action": "unfurl", "url": format!("{site}/story"), "space": sp}),
    );
}

#[test]
fn group_direct_messages_forwarding_and_templates() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    ok(&aiko, json!({"action": "sync"}));
    let d1 = ok(&aiko, json!({"action": "dm", "handles": ["ken"]}));
    assert_eq!(d1["created"], true);
    let d1 = d1["space"].as_str().unwrap().to_string();
    assert_eq!(
        ok(&aiko, json!({"action": "dm", "handles": "@ken"}))["space"],
        d1.as_str()
    );
    let g = ok(&aiko, json!({"action": "dm", "handles": ["ken", "mia"]}));
    assert_eq!(g["created"], true);
    assert_eq!(g["name"], "Ken, Mia");
    let g = g["space"].as_str().unwrap().to_string();
    assert_ne!(g, d1);
    ok(&mia, json!({"action": "sync"}));
    assert_eq!(
        ok(&mia, json!({"action": "dm", "handles": ["aiko", "ken"]}))["space"],
        g.as_str()
    );
    let members = ok(&aiko, json!({"action": "members", "space": g}));
    assert_eq!(members.as_array().unwrap().len(), 3);
    err(&aiko, json!({"action": "dm", "handles": ["nobody"]}));

    // Forward a post from #launch into the group message.
    let post = ok(&aiko, json!({"action": "post", "space": sp, "title": "Venue", "body": "Booked for Friday\nat noon"}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    let f = ok(
        &aiko,
        json!({"action": "forward", "target": post, "space": g, "note": "FYI"}),
    );
    ok(&mia, json!({"action": "sync"}));
    let feed = ok(&mia, json!({"action": "feed", "space": g}));
    let fwd = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == f["post"])
        .unwrap()
        .clone();
    assert_eq!(fwd["title"], "Fwd: Venue");
    assert_eq!(fwd["card"]["kind"], "forwarded");
    assert_eq!(card_field(&fwd, "Space"), "launch");
    assert_eq!(card_field(&fwd, "From"), "Aiko (@aiko)");
    // Mia can't forward what she can't see.
    err(
        &mia,
        json!({"action": "forward", "target": post, "space": g}),
    );
    // As a comment in a thread.
    let c = ok(
        &aiko,
        json!({"action": "forward", "target": post, "post": f["post"]}),
    );
    assert!(c["comment"].is_string());

    // Templates.
    let ts = ok(&ken, json!({"action": "templates"}));
    assert!(ts
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == "community"));
    let made = ok(
        &ken,
        json!({"action": "create_from_template", "template": "community", "name": "Makers"}),
    );
    let space = made["space"].as_str().unwrap().to_string();
    let pins = ok(&ken, json!({"action": "pins", "space": space}));
    assert_eq!(pins[0]["title"], "Rules", "{pins}");
    let proj = ok(
        &ken,
        json!({"action": "create_from_template", "template": "project", "name": "Website"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let t = ok(
        &ken,
        json!({"action": "space_template", "space": proj["space"]}),
    );
    assert_eq!(t["project"], true);
    assert_eq!(t["lists"][0]["name"], "Decisions");
    assert_eq!(t["posts"][0]["title"], "Kickoff");
    let copy = ok(
        &ken,
        json!({"action": "create_from_template", "template": t, "name": "Website 2"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let lists = ok(&ken, json!({"action": "lists", "space": copy["space"]}));
    assert_eq!(lists.as_array().unwrap().len(), 1, "{lists}");
    err(
        &ken,
        json!({"action": "create_from_template", "template": "nope", "name": "X"}),
    );
}

fn finish(c: &Client, job: &Value) -> Value {
    let id = job["job"].as_str().unwrap();
    for _ in 0..300 {
        let j = ok(c, json!({"action": "smelter_job", "id": id}));
        if !matches!(j["state"].as_str(), Some("queued" | "running")) {
            assert_eq!(j["state"], "done", "{j}");
            ok(c, json!({"action": "sync"}));
            return j;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the import didn't finish");
}

#[test]
fn a_discord_export_becomes_spaces_posts_and_pins_once() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", "Aiko");
    register(&ken, &url, "ken", "Ken Ito");
    let path = dir.path().join("discord.zip");
    std::fs::write(
        &path,
        blastfurnace_server::smelter::discord::sample_export(),
    )
    .unwrap();
    let up = ok(
        &aiko,
        json!({"action": "smelter_upload", "local_file": path.to_string_lossy()}),
    );
    let req = json!({"source": "discord", "file": up["upload"]});
    let mut pv = req.clone();
    pv["action"] = json!("smelter_preview");
    let p = ok(&aiko, pv);
    assert_eq!(p["counts"]["containers"], 2, "{p}");
    assert_eq!(p["counts"]["items"], 3);
    assert_eq!(p["counts"]["comments"], 3);
    assert_eq!(p["counts"]["pinned"], 1);
    assert_eq!(p["counts"]["roles"], 1);
    assert_eq!(p["roles"][0]["name"], "Moderator");
    assert_eq!(p["roles"][0]["members"][0]["handle"], "aiko");
    assert_eq!(p["spaces"][0]["target"]["new"], true);
    assert_eq!(p["ready"], true);
    let people = p["people"].as_array().unwrap();
    let ken_p = people.iter().find(|x| x["name"] == "Ken Ito").unwrap();
    assert_eq!(ken_p["handle"], "ken");

    let mut im = req.clone();
    im["action"] = json!("smelter_import");
    let j = finish(&aiko, &ok(&aiko, im.clone()));
    assert_eq!(j["counts"]["posts"], 3, "{j}");
    assert_eq!(j["counts"]["comments"], 3);
    assert_eq!(j["counts"]["reactions"], 1);
    assert_eq!(j["counts"]["spaces_created"], 2);
    let spaces = ok(&aiko, json!({"action": "spaces"}));
    let id_of = |n: &str| {
        spaces
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == n)
            .unwrap_or_else(|| panic!("{spaces}"))["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let general = id_of("general");
    let help = id_of("help");
    let feed = ok(&aiko, json!({"action": "feed", "space": general}));
    let launch = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"].as_str().unwrap().starts_with("Launch plan"))
        .unwrap_or_else(|| panic!("{feed}"))
        .clone();
    assert_eq!(launch["card"]["kind"], "imported");
    assert_eq!(card_field(&launch, "Source"), "Discord #general");
    assert_eq!(card_field(&launch, "Original author"), "Aiko (@aiko)");
    assert!(card_field(&launch, "Embed").starts_with("Spring launch"));
    // "@everyone" in the old message mentions no one here.
    let why = reasons(&ken, launch["id"].as_str().unwrap());
    assert!(why.iter().all(|r| !r.contains("@everyone")), "{why:?}");
    let pins = ok(&aiko, json!({"action": "pins", "space": general}));
    assert_eq!(pins[0]["post"], launch["id"], "{pins}");
    let hf = ok(&aiko, json!({"action": "feed", "space": help}));
    assert_eq!(hf[0]["title"], "How do I export?");
    // Discord's roles became custom roles, held by the people they match.
    let roles = ok(&aiko, json!({"action": "roles", "space": general}));
    let m = roles["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Moderator")
        .unwrap_or_else(|| panic!("{roles}"))
        .clone();
    assert_eq!(m["id"], "moderator-000001", "{m}");
    assert_eq!(m["color"], "#ff0000");
    let who = ok(&aiko, json!({"action": "permissions", "space": general}));
    assert_eq!(who["roles"], json!(["moderator-000001"]), "{who}");

    // Again: nothing doubles.
    let j = finish(&aiko, &ok(&aiko, im));
    assert_eq!(j["counts"]["posts"], 0, "{j}");
    assert_eq!(j["counts"]["skipped"], 3);
    assert_eq!(j["counts"]["comments"], 0);
    assert_eq!(j["counts"]["spaces_created"], 0);
    let mut pv = req.clone();
    pv["action"] = json!("smelter_preview");
    assert_eq!(ok(&aiko, pv)["counts"]["already_imported"], 3);
}

#[test]
fn personal_pins_are_yours_on_every_device_and_vanish_with_access() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    let post = ok(
        &aiko,
        json!({"action": "post", "space": sp, "title": "Roadmap", "body": "What ships when"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let other = ok(&aiko, json!({"action": "create_space", "name": "design"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": other, "handle": "ken"}),
    );
    let sketch = ok(
        &aiko,
        json!({"action": "post", "space": other, "title": "Sketches", "body": "First drafts"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "sync"}));

    // Ken pins both for himself; the space's own pins don't change.
    let r = ok(&ken, json!({"action": "pin", "target": post, "mine": true}));
    assert_eq!(r["mine"], true, "{r}");
    assert_eq!(r["space"], sp.as_str());
    ok(
        &ken,
        json!({"action": "pin", "target": sketch, "mine": true}),
    );
    assert_eq!(ok(&ken, json!({"action": "pins", "space": sp})), json!([]));
    assert_eq!(
        ok(&aiko, json!({"action": "pins", "mine": true})),
        json!([]),
        "Aiko doesn't see Ken's pins"
    );

    // Every space, newest first; or one space.
    let all = ok(&ken, json!({"action": "pins", "mine": true}));
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0]["target"], sketch.as_str());
    assert_eq!(all[0]["space"], other.as_str());
    assert_eq!(all[1]["title"], "Roadmap");
    assert_eq!(all[1]["kind"], "post");
    assert!(all[1]["pinned_at"].is_i64());
    let one = ok(&ken, json!({"action": "pins", "mine": true, "space": sp}));
    assert_eq!(one.as_array().unwrap().len(), 1, "{one}");

    // They follow him to another device.
    let laptop = client(&dir, "ken-laptop");
    ok(
        &laptop,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "correct horse battery"}),
    );
    assert_eq!(
        ok(&laptop, json!({"action": "pins", "mine": true}))
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Not on what you can't read.
    err(&mia, json!({"action": "pin", "target": post, "mine": true}));

    // Removed from the space: the pin stops showing its title and snippet.
    ok(
        &aiko,
        json!({"action": "remove_member", "space": other, "handle": "ken"}),
    );
    let left = ok(&ken, json!({"action": "pins", "mine": true}));
    assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
    assert!(!left.to_string().contains("Sketches"), "{left}");
    assert_eq!(
        ok(
            &ken,
            json!({"action": "pins", "mine": true, "space": other})
        ),
        json!([])
    );
    // Back in, it shows again.
    ok(
        &aiko,
        json!({"action": "add_member", "space": other, "handle": "ken"}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "pins", "mine": true}))
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Unpinned.
    ok(
        &laptop,
        json!({"action": "pin", "target": post, "on": false, "mine": true}),
    );
    let rest = ok(&ken, json!({"action": "pins", "mine": true}));
    assert_eq!(rest.as_array().unwrap().len(), 1, "{rest}");
    assert_eq!(rest[0]["target"], sketch.as_str());
}
