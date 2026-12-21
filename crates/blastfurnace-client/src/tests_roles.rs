// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Roles, moderation, auto-mod, custom emoji, polls and community events
//! end to end: a real server and several people, each with their own replica.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

fn register(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password"}),
    );
}

/// A server, Aiko (who owns a closed space), and the others added with the
/// given built-in roles.
fn setup(
    people: &[(&str, &str)],
) -> (
    String,
    tempfile::TempDir,
    tempfile::TempDir,
    Client,
    Vec<Client>,
    String,
) {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko");
    let mut others = vec![];
    for (h, _) in people {
        let c = client(&dir, h);
        register(&c, &url, h);
        others.push(c);
    }
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Guild hall", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in people {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    for c in &others {
        ok(c, json!({"action": "sync"}));
    }
    (url, sd, dir, aiko, others, space)
}

/// The error as `code: message`, the way the engine and server word it.
fn error_of(v: &Value) -> String {
    let msg = v["error"].as_str().unwrap_or_default();
    match v["code"].as_str() {
        Some(code) if !msg.starts_with(&format!("{code}:")) => format!("{code}: {msg}"),
        _ => msg.to_string(),
    }
}

fn post(c: &Client, space: &str, title: &str) -> Result<String, String> {
    let out: Value = serde_json::from_str(
        &c.call_json(&json!({"action": "post", "space": space, "title": title}).to_string()),
    )
    .unwrap();
    if out["ok"] == true {
        Ok(out["result"]["post"].as_str().unwrap().to_string())
    } else {
        Err(error_of(&out))
    }
}

fn comment(c: &Client, p: &str, body: &str) -> Result<String, String> {
    let out: Value = serde_json::from_str(
        &c.call_json(&json!({"action": "comment", "post": p, "body": body}).to_string()),
    )
    .unwrap();
    if out["ok"] == true {
        Ok(out["result"]["comment"].as_str().unwrap().to_string())
    } else {
        Err(error_of(&out))
    }
}

fn can(c: &Client, space: &str, perm: &str, handle: &str) -> bool {
    ok(c, json!({"action": "sync"}));
    ok(
        c,
        json!({"action": "can", "space": space, "permission": perm, "handle": handle}),
    )["can"]
        .as_bool()
        .unwrap()
}

fn warnings(c: &Client) -> i64 {
    ok(c, json!({"action": "status"}))["security_warnings"]
        .as_i64()
        .unwrap()
}

#[test]
fn custom_roles_are_enforced_and_every_replica_agrees() {
    let (_url, _sd, _dir, aiko, others, space) =
        setup(&[("ken", "member"), ("gina", "guest"), ("mo", "member")]);
    let (ken, gina, mo) = (&others[0], &others[1], &others[2]);

    // Built-in roles as before.
    assert!(post(gina, &space, "Hello?")
        .unwrap_err()
        .starts_with("forbidden:"));
    let welcome = post(ken, &space, "Welcome").unwrap();
    ok(gina, json!({"action": "sync"}));
    comment(gina, &welcome, "Thanks!").unwrap();

    // A custom role lets the guest post...
    ok(
        &aiko,
        json!({"action": "role_set", "space": space, "role": "speakers", "name": "Speakers",
               "color": "#3498db", "position": 5, "mentionable": true, "allow": ["post.create"]}),
    );
    ok(
        &aiko,
        json!({"action": "role_assign", "space": space, "role": "speakers", "handle": "gina"}),
    );
    // ...which Ken's own replica works out from the signed events too.
    assert!(can(ken, &space, "post.create", "gina"));
    post(gina, &space, "Now I can").unwrap();
    let perms = ok(
        ken,
        json!({"action": "permissions", "space": space, "handle": "gina"}),
    );
    assert_eq!(perms["roles"], json!(["speakers"]), "{perms}");

    // ...and one keeps Ken quiet, on every copy.
    ok(
        &aiko,
        json!({"action": "role_set", "space": space, "role": "muted", "position": 6, "deny": ["post.create", "react"]}),
    );
    ok(
        &aiko,
        json!({"action": "role_assign", "space": space, "role": "muted", "handle": "ken"}),
    );
    assert!(!can(ken, &space, "post.create", "ken"));
    assert!(!can(gina, &space, "post.create", "ken"));
    assert!(post(ken, &space, "Am I muted?")
        .unwrap_err()
        .starts_with("forbidden:"));
    let e = err(
        ken,
        json!({"action": "react", "target": welcome, "emoji": "👍"}),
    );
    assert!(error_of(&e).starts_with("forbidden:"), "{e}");

    // Hierarchy: Mo manages roles, but only below his own highest.
    ok(
        &aiko,
        json!({"action": "role_set", "space": space, "role": "mods", "position": 10,
               "allow": ["manage.roles", "moderate.timeout"]}),
    );
    ok(
        &aiko,
        json!({"action": "role_set", "space": space, "role": "seniors", "position": 20}),
    );
    ok(
        &aiko,
        json!({"action": "role_assign", "space": space, "role": "mods", "handle": "mo"}),
    );
    ok(mo, json!({"action": "sync"}));
    for req in [
        json!({"action": "role_assign", "space": space, "role": "seniors", "handle": "ken"}),
        json!({"action": "role_assign", "space": space, "role": "mods", "handle": "ken"}),
        json!({"action": "role_set", "space": space, "role": "bosses", "position": 15}),
        json!({"action": "role_set", "space": space, "role": "speakers", "position": 5, "allow": ["moderate.ban"]}),
        json!({"action": "timeout", "space": space, "handle": "aiko", "minutes": 5}),
    ] {
        let e = err(mo, req.clone());
        assert!(error_of(&e).starts_with("forbidden:"), "{req} -> {e}");
    }
    ok(
        mo,
        json!({"action": "role_assign", "space": space, "role": "muted", "handle": "ken", "on": false}),
    );
    post(ken, &space, "Back").unwrap();

    // Built-in roles in a space without custom roles are untouched.
    let plain = ok(
        &aiko,
        json!({"action": "create_space", "name": "Plain", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": plain, "handle": "gina", "role": "guest"}),
    );
    ok(gina, json!({"action": "sync"}));
    assert!(post(gina, &plain, "Here?").is_err());
    assert!(can(gina, &plain, "comment.create", "gina"));
    assert!(can(&aiko, &plain, "voice.screen", "aiko"));

    // The roles list, and nobody's replica found a broken event.
    let roles = ok(&aiko, json!({"action": "roles", "space": space}));
    assert_eq!(roles["roles"].as_array().unwrap().len(), 4, "{roles}");
    assert!(roles["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "voice.speak"));
    for c in [&aiko, ken, gina, mo] {
        ok(c, json!({"action": "sync"}));
        assert_eq!(warnings(c), 0);
    }
}

#[test]
fn timeouts_bans_and_the_moderation_log() {
    let (_url, _sd, _dir, aiko, others, space) = setup(&[("ken", "member")]);
    let ken = &others[0];
    let p = post(ken, &space, "First").unwrap();
    ok(&aiko, json!({"action": "sync"}));

    // A timeout blocks Ken (long enough that a busy machine can't outlast it).
    ok(
        &aiko,
        json!({"action": "timeout", "space": space, "handle": "ken", "minutes": 30, "reason": "cool off"}),
    );
    ok(ken, json!({"action": "sync"}));
    let e = comment(ken, &p, "hello?").unwrap_err();
    assert!(e.contains("timed out"), "{e}");
    assert!(!can(ken, &space, "comment.create", "ken"));
    assert!(can(ken, &space, "voice.connect", "ken"));
    // One of a couple of seconds takes its place, and ends by itself.
    ok(
        &aiko,
        json!({"action": "timeout", "space": space, "handle": "ken", "minutes": 0.04, "reason": "cool off"}),
    );
    ok(ken, json!({"action": "sync"}));
    std::thread::sleep(std::time::Duration::from_millis(2600));
    comment(ken, &p, "back again").unwrap();

    ok(
        &aiko,
        json!({"action": "warn", "space": space, "handle": "ken", "reason": "language"}),
    );
    // Ban, taking the last hour of Ken's words with it.
    let banned = ok(
        &aiko,
        json!({"action": "ban", "space": space, "handle": "ken", "reason": "spam", "delete_hours": 1}),
    );
    assert_eq!(banned["removed"], true);
    assert_eq!(banned["deleted"], 2, "{banned}");
    let e = err(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    assert!(error_of(&e).contains("banned"), "{e}");
    let log = ok(&aiko, json!({"action": "mod_log", "space": space}));
    let actions: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["ban", "warn", "timeout", "timeout"], "{log}");
    assert_eq!(log["entries"][0]["reason"], "spam");
    assert_eq!(log["state"]["bans"].as_array().unwrap().len(), 1);
    ok(
        &aiko,
        json!({"action": "unban", "space": space, "handle": "ken"}),
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    // Members can't read the moderation log.
    ok(ken, json!({"action": "sync"}));
    err(ken, json!({"action": "mod_log", "space": space}));
}

#[test]
fn automod_blocks_holds_and_exempts() {
    let (_url, _sd, _dir, aiko, others, space) = setup(&[("ken", "member")]);
    let ken = &others[0];
    let p = post(&aiko, &space, "Rules").unwrap();
    ok(ken, json!({"action": "sync"}));
    let rules = json!({
        "enabled": true,
        "rules": [
            {"id": "words", "kind": "keyword", "action": "block", "words": ["badword"], "regex": ["fr[e3]{2} n[i1]tro"]},
            {"id": "links", "kind": "links", "action": "block", "domains": ["evil.example"]},
            {"id": "flood", "kind": "mentions", "action": "hold", "max": 3},
            {"id": "invites", "kind": "invites", "action": "warn"},
        ],
    });
    // Only moderators set rules; unsafe patterns are refused.
    err(
        ken,
        json!({"action": "set_automod", "space": space, "config": rules}),
    );
    let mut bad = rules.clone();
    bad["rules"][0]["regex"] = json!(["(?:a{1000}){1000}"]);
    let e = err(
        &aiko,
        json!({"action": "set_automod", "space": space, "config": bad}),
    );
    assert!(error_of(&e).contains("too big"), "{e}");
    bad["rules"][0]["regex"] = json!(["x".repeat(201)]);
    err(
        &aiko,
        json!({"action": "set_automod", "space": space, "config": bad}),
    );
    ok(
        &aiko,
        json!({"action": "set_automod", "space": space, "config": rules}),
    );

    let e = comment(ken, &p, "what a BADWORD").unwrap_err();
    assert!(e.contains("automod:"), "{e}");
    assert!(comment(ken, &p, "get free n1tro here").is_err());
    assert!(comment(ken, &p, "see https://cdn.evil.example/x").is_err());
    comment(ken, &p, "see https://fine.example/x").unwrap();
    // A warning lets it through.
    comment(ken, &p, "join us at discord.gg/abcdef").unwrap();

    // A mention flood is held, and goes in when a moderator approves it.
    let e = comment(ken, &p, "@aiko @ken @mo @gina look").unwrap_err();
    assert!(e.contains("held:"), "{e}");
    let held = ok(&aiko, json!({"action": "automod_held", "space": space}));
    let hold = held[0]["id"].as_str().unwrap().to_string();
    assert_eq!(held[0]["rule"], "flood");
    // The moderator heard about it from @furnace, with buttons.
    ok(&aiko, json!({"action": "sync"}));
    let spaces = ok(&aiko, json!({"action": "spaces"}));
    assert!(
        spaces.to_string().contains("Furnace"),
        "no alert direct message: {spaces}"
    );
    ok(
        &aiko,
        json!({"action": "automod_review", "hold": hold, "decision": "approve"}),
    );
    ok(ken, json!({"action": "sync"}));
    let tree = ok(ken, json!({"action": "tree", "post": p}));
    assert!(tree.to_string().contains("@gina look"), "{tree}");

    // Exempt by role.
    let mut exempt = rules.clone();
    exempt["exempt_roles"] = json!(["trusted"]);
    ok(
        &aiko,
        json!({"action": "set_automod", "space": space, "config": exempt}),
    );
    ok(
        &aiko,
        json!({"action": "role_set", "space": space, "role": "trusted", "position": 3}),
    );
    ok(
        &aiko,
        json!({"action": "role_assign", "space": space, "role": "trusted", "handle": "ken"}),
    );
    comment(ken, &p, "badword, but trusted").unwrap();

    // Moderators see auto-mod's acts on the log.
    let log = ok(&aiko, json!({"action": "mod_log", "space": space}));
    let by_automod = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["by"] == "automod")
        .count();
    assert!(by_automod >= 5, "{log}");
}

/// A PNG's first bytes, with its size in the header, padded to `len`.
fn png(w: u32, h: u32, len: usize) -> Vec<u8> {
    let mut b = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    b.extend_from_slice(b"IHDR");
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b.resize(len.max(b.len()), 0);
    b
}

#[test]
fn custom_emoji_in_reactions() {
    let (_url, _sd, dir, aiko, others, space) = setup(&[("ken", "member"), ("gina", "guest")]);
    let (ken, gina) = (&others[0], &others[1]);
    let write = |name: &str, bytes: &[u8]| {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().to_string()
    };
    let small = write("party.png", &png(64, 64, 2_000));
    let added = ok(
        &aiko,
        json!({"action": "emoji_add", "space": space, "name": "party", "file": small}),
    );
    assert_eq!(added["code"], ":party:");
    let list = ok(ken, json!({"action": "emoji", "space": space}));
    let party = &list[0];
    assert_eq!(party["name"], "party");
    assert!(party["url"].as_str().unwrap().starts_with("/v1/files/f_"));
    // Members can fetch the image.
    let to = dir.path().join("got.png");
    ok(
        ken,
        json!({"action": "file_download", "file": party["file"]["id"], "to": to.to_string_lossy()}),
    );

    let p = post(&aiko, &space, "Party time").unwrap();
    ok(ken, json!({"action": "sync"}));
    ok(
        ken,
        json!({"action": "react", "target": p, "emoji": ":party:"}),
    );
    let e = err(
        ken,
        json!({"action": "react", "target": p, "emoji": ":nope:"}),
    );
    assert!(error_of(&e).contains("no custom emoji"), "{e}");

    // Too big, too wide, or not an image: refused.
    let big = write("big.png", &png(64, 64, 300 * 1024));
    let e = err(
        &aiko,
        json!({"action": "emoji_add", "space": space, "name": "big", "file": big}),
    );
    assert!(error_of(&e).contains("too big"), "{e}");
    let wide = write("wide.png", &png(400, 64, 2_000));
    let e = err(
        &aiko,
        json!({"action": "emoji_add", "space": space, "name": "wide", "file": wide}),
    );
    assert!(error_of(&e).contains("too big"), "{e}");
    // ...but a 300 px image is a fine sticker.
    let sticker = write("sticker.png", &png(300, 300, 2_000));
    ok(
        &aiko,
        json!({"action": "emoji_add", "space": space, "name": "wave", "file": sticker, "sticker": true}),
    );
    let text = write("notes.txt", b"just words");
    let e = err(
        &aiko,
        json!({"action": "emoji_add", "space": space, "name": "words", "file": text}),
    );
    assert!(error_of(&e).contains("PNG, GIF or WebP"), "{e}");
    // Guests can't add emoji.
    ok(gina, json!({"action": "sync"}));
    let e = err(
        gina,
        json!({"action": "emoji_add", "space": space, "name": "mine", "file": small}),
    );
    assert!(error_of(&e).starts_with("forbidden:"), "{e}");

    // Server-wide emoji, by a server admin, usable in every space.
    let globe = write("globe.gif", b"GIF89a\x10\x00\x10\x00\x00\x00\x00");
    ok(
        &aiko,
        json!({"action": "server_emoji_add", "name": "globe", "file": globe}),
    );
    ok(
        ken,
        json!({"action": "react", "target": p, "emoji": ":globe:"}),
    );
    let all = ok(ken, json!({"action": "emoji", "space": space}));
    assert_eq!(all.as_array().unwrap().len(), 3, "{all}");
}

#[test]
fn polls_signed_and_anonymous() {
    let (_url, _sd, _dir, aiko, others, space) = setup(&[("ken", "member"), ("gina", "guest")]);
    let (ken, gina) = (&others[0], &others[1]);
    let made = ok(
        &aiko,
        json!({"action": "poll_create", "space": space, "question": "Lunch?", "options": ["Ramen", "Soba", "Curry"]}),
    );
    let poll = made["poll"].as_str().unwrap().to_string();
    let post_id = made["post"].as_str().unwrap().to_string();
    ok(ken, json!({"action": "sync"}));
    ok(
        ken,
        json!({"action": "poll_vote", "poll": poll, "choice": 0}),
    );
    // Changing a vote replaces it; one choice only.
    ok(
        ken,
        json!({"action": "poll_vote", "poll": poll, "choice": 1}),
    );
    err(
        ken,
        json!({"action": "poll_vote", "poll": poll, "choices": [0, 1]}),
    );
    // A vote from the card's button.
    ok(gina, json!({"action": "sync"}));
    ok(
        gina,
        json!({"action": "card_action", "target": post_id, "id": "vote-2"}),
    );
    let r = ok(&aiko, json!({"action": "poll", "poll": poll}));
    assert_eq!(r["tally"], json!([0, 1, 1]), "{r}");
    assert_eq!(r["voters"], 2);
    let closed = ok(&aiko, json!({"action": "poll_close", "poll": poll}));
    assert_eq!(closed["closed"], true);
    ok(ken, json!({"action": "sync"}));
    let e = err(
        ken,
        json!({"action": "poll_vote", "poll": poll, "choice": 0}),
    );
    assert!(error_of(&e).contains("closed:"), "{e}");
    let tree = ok(ken, json!({"action": "tree", "post": post_id}));
    assert!(tree.to_string().contains("poll_results"), "{tree}");

    // Anonymous: votes go to the server, results only once it closes.
    let made = ok(
        &aiko,
        json!({"action": "poll_create", "space": space, "question": "Rate the offsite", "options": ["Good", "Bad"],
               "anonymous": true, "results": "after_close"}),
    );
    let anon = made["poll"].as_str().unwrap().to_string();
    ok(ken, json!({"action": "sync"}));
    let v = ok(
        ken,
        json!({"action": "poll_vote", "poll": anon, "choice": 1}),
    );
    assert_eq!(v["hidden"], true, "{v}");
    assert_eq!(v["mine"], json!([1]));
    ok(
        ken,
        json!({"action": "poll_vote", "poll": anon, "choice": 0}),
    );
    ok(gina, json!({"action": "sync"}));
    ok(
        gina,
        json!({"action": "poll_vote", "poll": anon, "choice": 0}),
    );
    // Nothing in the log says who voted.
    let log_votes: i64 = ken
        .with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT count(*) FROM events WHERE kind = 'poll_vote' AND json LIKE ?1",
                [format!("%{anon}%")],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(log_votes, 0);
    let a = ok(&aiko, json!({"action": "poll", "poll": anon}));
    assert_eq!(a["tally"], json!([2, 0]), "the author sees the tally: {a}");
    for c in [ken, gina] {
        let id = ok(c, json!({"action": "status"}))["account"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!a.to_string().contains(&id), "no voter ids: {a}");
    }
    ok(&aiko, json!({"action": "poll_close", "poll": anon}));
    let k = ok(ken, json!({"action": "poll", "poll": anon}));
    assert_eq!(k["tally"], json!([2, 0]), "{k}");
    let e = err(
        gina,
        json!({"action": "poll_vote", "poll": anon, "choice": 1}),
    );
    assert!(error_of(&e).contains("closed:"), "{e}");
}

#[test]
fn community_events_rsvp_and_reminders() {
    let (_url, _sd, _dir, aiko, others, space) = setup(&[("ken", "member"), ("gina", "guest")]);
    let (ken, gina) = (&others[0], &others[1]);
    let start = blastfurnace_proto::now_ms() + 2 * 3_600_000;
    let ev = ok(
        &aiko,
        json!({"action": "event_create", "space": space, "title": "Game night", "start": start,
               "location_kind": "voice", "location": "Lobby", "recur": "weekly", "recur_count": 3,
               "remind_minutes": 30, "announce": true}),
    );
    let id = ev["id"].as_str().unwrap().to_string();
    let post_id = ev["post"].as_str().unwrap().to_string();
    assert_eq!(ev["occurrences"].as_array().unwrap().len(), 3);
    assert_eq!(ev["card"]["kind"], "event");

    ok(ken, json!({"action": "sync"}));
    let r = ok(
        ken,
        json!({"action": "event_rsvp", "event": id, "status": "going"}),
    );
    assert_eq!(r["me"]["status"], "going");
    assert_eq!(r["me"]["reminders"].as_array().unwrap().len(), 3, "{r}");
    assert_eq!(r["going"].as_array().unwrap().len(), 1);
    // From the card on the announcement.
    let r = ok(
        ken,
        json!({"action": "card_action", "target": post_id, "id": "interested"}),
    );
    assert_eq!(r["me"]["status"], "interested", "{r}");
    assert_eq!(r["interested"].as_array().unwrap().len(), 1);
    let upcoming = ok(ken, json!({"action": "events", "space": space}));
    assert_eq!(upcoming.as_array().unwrap().len(), 1);
    let r = ok(
        ken,
        json!({"action": "event_rsvp", "event": id, "status": "none"}),
    );
    assert_eq!(r["me"]["status"], "none");
    assert!(r["interested"].as_array().unwrap().is_empty());
    // It is on the team calendar too.
    let cal = ok(ken, json!({"action": "calendar", "days": 30}));
    assert!(cal.to_string().contains("Game night"), "{cal}");
    // Guests can't schedule events; they can answer.
    ok(gina, json!({"action": "sync"}));
    let e = err(
        gina,
        json!({"action": "event_create", "space": space, "title": "Mine", "start": start, "location_kind": "place", "location": "Cafe"}),
    );
    assert!(error_of(&e).starts_with("forbidden:"), "{e}");
    ok(
        gina,
        json!({"action": "event_rsvp", "event": id, "status": "going"}),
    );
}
