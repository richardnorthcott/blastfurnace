// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: mutes, folders and categories, search filters, read
//! receipts, translation, space exports, saved-item reminders, scheduled
//! messages in encrypted spaces, Discord data packages and media, and the
//! link preview limit (docs/PARITY.md).

use crate::tests::{client, err, ok, start_server, tiny_server};
use crate::Client;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn register(c: &Client, url: &str, handle: &str, name: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": name, "password": "correct horse battery"}),
    );
}

fn sign_in(c: &Client, url: &str, handle: &str) {
    ok(
        c,
        json!({"action": "sign_in", "server": url, "handle": handle, "password": "correct horse battery"}),
    );
}

/// Aiko (the server's admin) and Ken in one space; Mia on the server.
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

fn post(c: &Client, space: &str, title: &str, body: &str) -> String {
    ok(
        c,
        json!({"action": "post", "space": space, "title": title, "body": body}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string()
}

fn needs_you(c: &Client, post: &str) -> Vec<String> {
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

fn in_lanes(c: &Client, post: &str) -> bool {
    let l = ok(c, json!({"action": "lanes"}));
    l.to_string().contains(post)
}

#[test]
fn mutes_quiet_spaces_and_posts_on_every_device() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    let ken2 = client(&dir, "ken-phone");
    sign_in(&ken2, &url, "ken");
    ok(&ken2, json!({"action": "sync"}));

    // Ken mutes the space on his laptop; his phone learns at its next sync.
    let m = ok(&ken, json!({"action": "mute", "target": sp}));
    assert_eq!(m["muted"], true, "{m}");
    assert_eq!(m["kind"], "space");
    assert_eq!(m["mentions"], true);
    ok(&ken2, json!({"action": "sync"}));
    let spaces = ok(&ken2, json!({"action": "spaces"}));
    let launch = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == sp)
        .unwrap()
        .clone();
    assert_eq!(launch["muted"], true, "{spaces}");

    // A plain post raises nothing; a direct mention still does.
    let quiet = post(&aiko, &sp, "Weekly notes", "Nothing urgent");
    assert!(needs_you(&ken2, &quiet).is_empty());
    assert!(!in_lanes(&ken2, &quiet));
    let loud = post(&aiko, &sp, "Need a hand", "@ken can you check the venue?");
    let why = needs_you(&ken2, &loud);
    assert!(why.iter().any(|r| r.ends_with("mentioned you")), "{why:?}");

    // With mentions: false, even that stays quiet.
    ok(
        &ken,
        json!({"action": "mute", "target": sp, "mentions": false}),
    );
    ok(&ken2, json!({"action": "sync"}));
    let loud2 = post(&aiko, &sp, "Again", "@ken one more thing");
    assert!(needs_you(&ken2, &loud2).is_empty());

    // Unmuted: a mention counts again. A single post can be muted too.
    ok(&ken2, json!({"action": "unmute", "target": sp}));
    ok(&ken, json!({"action": "sync"}));
    assert!(ok(&ken, json!({"action": "mutes"}))
        .as_array()
        .unwrap()
        .is_empty());
    let thread = post(&aiko, &sp, "Thread", "@ken first");
    assert!(!needs_you(&ken, &thread).is_empty());
    ok(
        &ken,
        json!({"action": "mute", "target": thread, "mentions": false}),
    );
    ok(
        &aiko,
        json!({"action": "comment", "post": thread, "body": "@ken second"}),
    );
    assert!(needs_you(&ken, &thread).is_empty());
    let mutes = ok(&ken, json!({"action": "mutes"}));
    assert_eq!(mutes[0]["kind"], "post", "{mutes}");

    // A mute that has ended doesn't count; muting a space you aren't in fails.
    ok(&ken, json!({"action": "unmute", "target": thread}));
    let m = ok(
        &ken,
        json!({"action": "mute", "target": sp, "until": blastfurnace_proto::now_ms() + 1_500}),
    );
    assert!(m["until"].as_i64().is_some());
    std::thread::sleep(std::time::Duration::from_millis(1_700));
    let after = post(&aiko, &sp, "Later", "@ken back again");
    assert!(!needs_you(&ken, &after).is_empty());
    let other = ok(&aiko, json!({"action": "create_space", "name": "board"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    err(&ken, json!({"action": "mute", "target": other}));
}

#[test]
fn folders_are_personal_and_categories_are_the_servers() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    let open = ok(&ken, json!({"action": "create_space", "name": "ken-notes"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // Ken's folder, on every device; Aiko doesn't see it.
    let f = ok(
        &ken,
        json!({"action": "folder", "name": "Work", "spaces": [sp, open]}),
    );
    let fid = f["id"].as_str().unwrap().to_string();
    let spaces = ok(&ken, json!({"action": "spaces"}));
    assert!(
        spaces
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["folder"] == fid.as_str()),
        "{spaces}"
    );
    assert!(ok(&aiko, json!({"action": "folders"}))
        .as_array()
        .unwrap()
        .is_empty());
    // A space is in one folder at a time.
    ok(
        &ken,
        json!({"action": "folder", "name": "Mine", "spaces": [open]}),
    );
    let fs = ok(&ken, json!({"action": "folders"}));
    assert_eq!(fs[0]["spaces"], json!([sp]), "{fs}");
    assert_eq!(fs[1]["spaces"], json!([open]));
    ok(&ken, json!({"action": "folder_delete", "id": fid}));
    assert_eq!(
        ok(&ken, json!({"action": "folders"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let p = ok(&ken, json!({"action": "personal"}));
    assert_eq!(p["folders"].as_array().unwrap().len(), 1, "{p}");

    // Categories: server admins make them; space admins put spaces in.
    err(&ken, json!({"action": "category", "name": "Projects"}));
    let c = ok(&aiko, json!({"action": "category", "name": "Projects"}));
    let cid = c["id"].as_str().unwrap().to_string();
    ok(
        &aiko,
        json!({"action": "category", "name": "Social", "position": 0}),
    );
    // Ken isn't launch's admin; he is ken-notes'.
    let e = err(
        &ken,
        json!({"action": "space_category", "space": sp, "category": cid}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    ok(
        &ken,
        json!({"action": "space_category", "space": open, "category": cid}),
    );
    ok(
        &aiko,
        json!({"action": "space_category", "space": sp, "category": cid, "position": 0}),
    );
    let cats = ok(&ken, json!({"action": "categories"}));
    assert_eq!(cats[0]["name"], "Social", "{cats}");
    let names: Vec<&str> = cats[1]["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["launch", "ken-notes"], "{cats}");
    // Mia sees only what she could see: the open spaces.
    let theirs = ok(&mia, json!({"action": "categories"}));
    assert!(!theirs.to_string().contains("\"secret\""), "{theirs}");
    ok(
        &aiko,
        json!({"action": "category", "id": cid, "delete": true}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "categories"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_filters_narrow_what_the_index_finds() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    let other = ok(
        &aiko,
        json!({"action": "create_space", "name": "Design Team"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": other, "handle": "ken"}),
    );
    let link = post(
        &aiko,
        &sp,
        "Budget link",
        "budget at https://example.com/sheet",
    );
    let plain = post(&aiko, &sp, "Budget draft", "budget numbers, draft two");
    let mention = post(&aiko, &other, "Budget review", "budget for @ken to check");
    let mine = post(&ken, &sp, "Budget question", "budget: who owns it?");
    ok(
        &aiko,
        json!({"action": "comment", "post": plain, "body": "budget comment"}),
    );
    ok(&aiko, json!({"action": "pin", "target": plain}));
    ok(&ken, json!({"action": "sync"}));
    ok(&ken, json!({"action": "save", "target": link}));
    let find = |q: &str| -> Vec<String> {
        let v = ok(&ken, json!({"action": "find", "query": q, "team": false}));
        let mut ids: Vec<String> = v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["kind"] == "post")
            .map(|h| h["post"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    };
    let sorted = |mut v: Vec<&String>| {
        v.sort();
        v.into_iter().cloned().collect::<Vec<String>>()
    };
    assert_eq!(find("budget has:link"), vec![link.clone()]);
    assert_eq!(find("budget is:saved"), vec![link.clone()]);
    assert_eq!(find("budget is:pinned"), vec![plain.clone()]);
    assert_eq!(find("budget has:pin"), vec![plain.clone()]);
    assert_eq!(find("budget is:mine"), vec![mine.clone()]);
    assert_eq!(find("budget mentions:@ken"), vec![mention.clone()]);
    assert_eq!(find("budget mentions:me"), vec![mention.clone()]);
    assert_eq!(find("budget in:#design-team"), vec![mention.clone()]);
    assert_eq!(find("budget -draft in:#launch"), sorted(vec![&link, &mine]));
    assert_eq!(
        find("budget -\"draft two\" in:#launch"),
        sorted(vec![&link, &mine])
    );
    assert_eq!(find("\"numbers, draft\""), vec![plain.clone()]);
    assert!(find("budget during:1999").is_empty());
    let year = 1970 + blastfurnace_proto::now_ms() / 86_400_000 * 400 / 146_097;
    assert_eq!(
        find(&format!("budget during:{year} has:link")),
        vec![link.clone()]
    );
    // Unread: what Ken hasn't read (not his own).
    ok(&ken, json!({"action": "mark_read", "post": link}));
    assert!(!find("budget is:unread").contains(&link));
    assert!(find("budget is:unread").contains(&plain));
    assert!(!find("budget is:unread").contains(&mine));
    // A direct message, by who it's with.
    let dm = ok(&aiko, json!({"action": "dm", "handles": ["ken"]}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let dmp = post(&aiko, &dm, "Budget privately", "budget between us");
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(find("budget in:@aiko"), vec![dmp]);
    assert!(find("budget in:@nobody").is_empty());
}

#[test]
fn read_receipts_are_opt_in_and_mutual() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    ok(
        &aiko,
        json!({"action": "add_member", "space": sp, "handle": "mia"}),
    );
    let p = post(&aiko, &sp, "Agenda", "Monday's");
    let c1 = ok(
        &aiko,
        json!({"action": "comment", "post": p, "body": "first"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    // Off until a space admin turns them on.
    let r = ok(&aiko, json!({"action": "receipts", "post": p}));
    assert_eq!(r["shown"], false, "{r}");
    assert!(r["readers"].as_array().unwrap().is_empty());
    err(
        &ken,
        json!({"action": "receipts_set", "space": sp, "on": true}),
    );
    ok(
        &aiko,
        json!({"action": "receipts_set", "space": sp, "on": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    ok(&ken, json!({"action": "mark_read", "post": p}));
    ok(&ken, json!({"action": "sync"}));
    let r = ok(&aiko, json!({"action": "receipts", "post": p}));
    assert_eq!(r["shown"], true, "{r}");
    let ken_r = &r["readers"][0];
    assert_eq!(ken_r["handle"], "ken", "{r}");
    assert_eq!(ken_r["upto"], c1.as_str());
    assert_eq!(ken_r["all"], true);
    assert_eq!(r["unread"], json!(["mia"]));
    // Mia keeps hers private: she's left out, and sees no one's.
    ok(
        &mia,
        json!({"action": "personal_prefs", "read_receipts": false}),
    );
    let r = ok(&aiko, json!({"action": "receipts", "post": p}));
    assert!(!r.to_string().contains("mia"), "{r}");
    let theirs = ok(&mia, json!({"action": "receipts", "post": p}));
    assert_eq!(theirs["shown"], false);
    // A direct message: off by default, either person turns them on.
    let dm = ok(&ken, json!({"action": "dm", "handles": ["aiko"]}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let st = ok(&ken, json!({"action": "receipts", "space": dm}));
    assert_eq!(st["on"], false, "{st}");
    ok(
        &ken,
        json!({"action": "receipts_set", "space": dm, "on": true}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "receipts", "space": dm}))["shown"],
        true
    );
}

#[test]
fn read_receipts_in_encrypted_spaces_need_everyone() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", "Aiko");
    register(&ken, &url, "ken", "Ken");
    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": sp, "handle": "ken"}),
    );
    ok(
        &aiko,
        json!({"action": "receipts_set", "space": sp, "on": true}),
    );
    let st = ok(&aiko, json!({"action": "receipts", "space": sp}));
    assert_eq!(st["e2ee"], true);
    assert_eq!(st["shown"], false, "{st}");
    ok(
        &aiko,
        json!({"action": "personal_prefs", "read_receipts": true}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "receipts", "space": sp}))["shown"],
        false
    );
    ok(
        &ken,
        json!({"action": "personal_prefs", "read_receipts": true}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "receipts", "space": sp}))["shown"],
        true
    );
}

fn stub_ai(aiko: &Client) {
    let groq = tiny_server(std::sync::Arc::new(move |_m, _p, _h, body| {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        let said = v["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        (200, vec![], json!({"model": "llama-4", "choices": [{"message": {"content": format!("Groq: {said}")}}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}).to_string())
    }));
    ok(
        aiko,
        json!({"action": "set_server_ai", "provider": "groq", "model": "llama-4", "endpoint": format!("{groq}/openai/v1"), "key": "gsk_test"}),
    );
}

#[test]
fn translation_is_cached_and_space_admins_can_turn_it_off() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    stub_ai(&aiko);
    let p = post(&aiko, &sp, "Hola", "¿Dónde está la reunión?");
    ok(&ken, json!({"action": "sync"}));
    let t = ok(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert!(t["text"].as_str().unwrap().contains("Dónde"), "{t}");
    assert_eq!(t["cached"], false);
    assert_eq!(t["to"], "en");
    let again = ok(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert_eq!(again["cached"], true);
    assert_eq!(again["text"], t["text"]);
    // Your default language; no language at all is an error.
    let e = err(&ken, json!({"action": "translate", "target": p}));
    assert!(e.to_string().contains("language"), "{e}");
    ok(
        &ken,
        json!({"action": "personal_prefs", "translate_to": "ja", "auto_translate": true}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "translate", "target": p}))["to"],
        "ja"
    );
    err(
        &ken,
        json!({"action": "personal_prefs", "translate_to": "not a language"}),
    );
    // A space admin turns it off; Ken can't turn it back on.
    err(
        &ken,
        json!({"action": "translate_set", "space": sp, "on": true}),
    );
    ok(
        &aiko,
        json!({"action": "translate_set", "space": sp, "on": false}),
    );
    let e = err(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert!(e.to_string().contains("off"), "{e}");
    // Encrypted spaces: never asked of the server.
    let board = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let secret = post(&aiko, &board, "Plan", "Hush");
    let s = ok(
        &aiko,
        json!({"action": "translate", "target": secret, "to": "en"}),
    );
    assert_eq!(s["skipped"], "e2ee", "{s}");
}

/// An AI that answers "[model] " and what stood inside <message>, and keeps
/// every request it got.
fn translator(got: Arc<Mutex<Vec<Value>>>) -> String {
    tiny_server(Arc::new(move |_m, _u, _h, body| {
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        got.lock().unwrap().push(b.clone());
        let said = b["messages"][1]["content"].as_str().unwrap_or("");
        let text = said
            .split_once("<message>\n")
            .and_then(|(_, r)| r.rsplit_once("\n</message>"))
            .map_or(said, |(t, _)| t);
        let (text, end) = match text {
            t if t.contains("MANGLE") => (t.replace(['⟦', '⟧'], ""), "stop"),
            t if t.contains("LONG") => (t.into(), "length"),
            t => (t.into(), "stop"),
        };
        let model = b["model"].as_str().unwrap_or("");
        (200, vec![], json!({"model": model, "choices": [{"finish_reason": end, "message": {"content": format!("[{model}] {text}")}}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}).to_string())
    }))
}

#[test]
fn translation_has_an_ai_of_its_own() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    // No AI at all: off, and nobody is asked.
    let st = ok(&ken, json!({"action": "translate_status"}));
    assert_eq!(st["on"], false, "{st}");
    let p = post(
        &aiko,
        &sp,
        "Hola",
        "Ver `x = 1` con @ken en https://example.com/a.",
    );
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert!(e.to_string().contains("off on this server"), "{e}");
    // The provider's small model by default; one named for it wins.
    for (provider, small) in [("anthropic", "claude-haiku-5-5"), ("openai", "gpt-6-luna")] {
        ok(
            &aiko,
            json!({"action": "set_server_ai", "provider": provider, "model": "big", "key": "k"}),
        );
        let t = ok(&aiko, json!({"action": "translate_ai"}));
        assert_eq!(
            (&t["provider"], &t["uses"]["model"]),
            (&json!(""), &json!(small)),
            "{t}"
        );
    }
    let t = ok(
        &aiko,
        json!({"action": "set_translate_ai", "model": "mine"}),
    );
    assert_eq!(t["uses"]["model"], "mine", "{t}");
    // An AI on the server's machine by its port, said to relay: an app
    // reads relays back, so its next save keeps it.
    let t = ok(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "custom", "port": 11434, "relays": true}),
    );
    assert_eq!(t["endpoint"], "http://127.0.0.1:11434/v1", "{t}");
    assert_eq!(
        (&t["relays"], &t["uses"]["relays"], &t["uses"]["local"]),
        (&json!(true), &json!(true), &json!(false)),
        "{t}"
    );
    let t = ok(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "custom", "port": 11434}),
    );
    assert_eq!(
        (&t["relays"], &t["uses"]["local"]),
        (&json!(false), &json!(true)),
        "{t}"
    );
    ok(
        &aiko,
        json!({"action": "set_translate_ai", "model": "mine"}),
    );
    err(&ken, json!({"action": "translate_ai"}));
    err(
        &ken,
        json!({"action": "set_translate_ai", "provider": "off"}),
    );
    err(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "magic"}),
    );
    err(
        &aiko,
        json!({"action": "set_translate_ai", "key": "for nobody"}),
    );
    // Another provider with its own key; the server's own AI isn't asked.
    let got = Arc::new(Mutex::new(vec![]));
    let ai = translator(got.clone());
    let asked = || got.lock().unwrap().len();
    let t = ok(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "custom", "endpoint": ai, "model": "tiny", "key": "s"}),
    );
    assert_eq!(
        (&t["has_key"], &t["uses"]["local"]),
        (&json!(true), &json!(true)),
        "{t}"
    );
    assert!(!t.to_string().contains("\"s\""), "{t}");
    let st = ok(&ken, json!({"action": "translate_status"}));
    assert_eq!(
        (&st["on"], &st["model"], &st["off"]),
        (&json!(true), &json!("tiny"), &json!([])),
        "{st}"
    );
    // Code, links and mentions stay on the server and come back in place.
    let t = ok(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert_eq!(t["title"], "[tiny] Hola", "{t}");
    assert_eq!(
        t["body"], "Ver `x = 1` con @ken en https://example.com/a.",
        "{t}"
    );
    let sent = got.lock().unwrap()[0].to_string();
    for part in ["x = 1", "@ken", "example.com"] {
        assert!(!sent.contains(part), "{part}: {sent}");
    }
    // Two people at once pay for one.
    let before = asked();
    std::thread::scope(|s| {
        for c in [&aiko, &ken] {
            s.spawn(|| ok(c, json!({"action": "translate", "target": p, "to": "fr"})));
        }
    });
    assert_eq!(asked(), before + 1);
    // Marks that come back wrong: once more with everything in place.
    let before = asked();
    let c = ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "MANGLE `y`"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    let t = ok(
        &ken,
        json!({"action": "translate", "target": c, "to": "en"}),
    );
    assert_eq!(t["text"], "[tiny] MANGLE `y`", "{t}");
    assert_eq!(asked(), before + 2);
    // A reply is translated knowing its thread's title.
    assert!(got
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string()
        .contains("<thread>Hola</thread>"));
    // Nothing to translate: nobody is asked. Cut short: an error, not kept.
    let before = asked();
    let c = ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "👍 `ok`"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ok(
            &ken,
            json!({"action": "translate", "target": c, "to": "en"})
        )["same"],
        true
    );
    assert_eq!(asked(), before);
    let c = ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "LONG"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    err(
        &ken,
        json!({"action": "translate", "target": c, "to": "en"}),
    );
    err(
        &ken,
        json!({"action": "translate", "target": c, "to": "en"}),
    );
    assert_eq!(asked(), before + 2);
    // An edit takes the kept one with it.
    ok(
        &aiko,
        json!({"action": "edit_post", "post": p, "title": "Adiós", "body": "Fin"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let t = ok(
        &ken,
        json!({"action": "translate", "target": p, "to": "en"}),
    );
    assert_eq!(
        (&t["title"], &t["cached"]),
        (&json!("[tiny] Adiós"), &json!(false)),
        "{t}"
    );
    // Words not sent yet: only where you are a member, and nothing is kept.
    let d = ok(
        &ken,
        json!({"action": "translate_text", "space": sp, "text": "Bonjour @aiko", "to": "en"}),
    );
    assert_eq!(d["text"], "[tiny] Bonjour @aiko", "{d}");
    let own = ok(
        &aiko,
        json!({"action": "create_space", "name": "Own", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let e = err(
        &ken,
        json!({"action": "translate_text", "space": own, "text": "hi", "to": "ja"}),
    );
    assert!(e.to_string().contains("not"), "{e}");
    ok(
        &aiko,
        json!({"action": "translate_set", "space": sp, "on": false}),
    );
    err(
        &ken,
        json!({"action": "translate_text", "space": sp, "text": "hi", "to": "ja"}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "translate_status"}))["off"],
        json!([sp])
    );
    // Another address never gets the last one's key.
    let t = ok(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "custom", "endpoint": "http://127.0.0.1:9/v1"}),
    );
    assert_eq!(t["has_key"], false, "{t}");
    // Off for the server, whatever else is set.
    ok(
        &aiko,
        json!({"action": "set_translate_ai", "provider": "off"}),
    );
    assert_eq!(ok(&ken, json!({"action": "translate_status"}))["on"], false);
}

fn wait_export(c: &Client, id: &str) -> Value {
    for _ in 0..200 {
        let j = ok(c, json!({"action": "space_exports", "export": id}));
        if j["state"] != "queued" && j["state"] != "running" {
            return j;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the export didn't finish");
}

pub(crate) fn unzip(path: &std::path::Path) -> std::collections::HashMap<String, Vec<u8>> {
    let f = std::fs::File::open(path).unwrap();
    let mut a = blastfurnace_server::smelter::zip::Archive::open(f, Default::default()).unwrap();
    let mut out = std::collections::HashMap::new();
    for e in a.entries.clone() {
        out.insert(e.name.clone(), a.read(&e).unwrap());
    }
    out
}

#[test]
fn space_exports_whole_space_or_your_own() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, mia, sp) = team(&url, &dir);
    let p = post(&aiko, &sp, "Launch plan", "Dates and owners");
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "Ken's note"}),
    );
    let kp = post(&ken, &sp, "Ken's post", "Mine alone");
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "attached words").unwrap();
    ok(
        &aiko,
        json!({"action": "file_upload", "local_file": file.to_string_lossy(), "post": p}),
    );
    // Whole space: admins only. Mia isn't in it at all.
    err(&ken, json!({"action": "space_export", "space": sp}));
    err(
        &mia,
        json!({"action": "space_export", "space": sp, "scope": "mine"}),
    );
    let j = ok(&aiko, json!({"action": "space_export", "space": sp}));
    let id = j["export"].as_str().unwrap().to_string();
    let done = wait_export(&aiko, &id);
    assert_eq!(done["state"], "done", "{done}");
    assert!(done["expires_at"].as_i64().unwrap() > blastfurnace_proto::now_ms());
    assert_eq!(done["download"], format!("/v1/exports/{id}/download"));
    // Only its owner downloads it.
    err(
        &ken,
        json!({"action": "space_export_download", "export": id, "save_to": dir.path().to_string_lossy()}),
    );
    let d = ok(
        &aiko,
        json!({"action": "space_export_download", "export": id, "save_to": dir.path().to_string_lossy()}),
    );
    let files = unzip(std::path::Path::new(d["path"].as_str().unwrap()));
    for n in [
        "space.json",
        "space.md",
        "index.html",
        "bundle.json",
        "manifest.json",
    ] {
        assert!(files.contains_key(n), "{n} missing: {:?}", files.keys());
    }
    let md = String::from_utf8_lossy(&files["space.md"]).to_string();
    assert!(
        md.contains("Launch plan") && md.contains("Ken's note"),
        "{md}"
    );
    assert!(files
        .iter()
        .any(|(k, v)| k.starts_with("files/") && v == b"attached words"));
    // The manifest is signed, and names every file's hash.
    let m: Value = serde_json::from_slice(&files["manifest.json"]).unwrap();
    use sha2::Digest;
    for (name, h) in m["manifest"]["files"].as_object().unwrap() {
        assert_eq!(
            h.as_str().unwrap(),
            hex::encode(sha2::Sha256::digest(&files[name])),
            "{name}"
        );
    }
    let key = blastfurnace_proto::PublicDeviceKey::from_b64(m["manifest"]["key"].as_str().unwrap())
        .unwrap();
    let bytes = blastfurnace_proto::canonical::to_vec(&m["manifest"]);
    let sig = blastfurnace_proto::unb64(m["sig"].as_str().unwrap()).unwrap();
    assert!(key
        .verify(b"blastfurnace-space-export-v1", &bytes, &sig)
        .is_ok());

    // Ken's own: his posts and comments, not Aiko's words.
    let j = ok(
        &ken,
        json!({"action": "space_export", "space": sp, "scope": "mine"}),
    );
    let kid = j["export"].as_str().unwrap().to_string();
    assert_eq!(wait_export(&ken, &kid)["state"], "done");
    let d = ok(
        &ken,
        json!({"action": "space_export_download", "export": kid, "save_to": dir.path().join("ken.zip").to_string_lossy()}),
    );
    let files = unzip(std::path::Path::new(d["path"].as_str().unwrap()));
    let data = String::from_utf8_lossy(&files["space.json"]).to_string();
    assert!(data.contains("Ken's note") && data.contains(&kp), "{data}");
    assert!(!data.contains("Dates and owners"), "{data}");
    assert!(!files.keys().any(|k| k.starts_with("files/")));
    let list = ok(&ken, json!({"action": "space_exports"}));
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[test]
fn saved_items_remind_you_later() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, _mia, sp) = team(&url, &dir);
    let p = post(&aiko, &sp, "Contract", "Sign by Friday");
    ok(&ken, json!({"action": "sync"}));
    let at = blastfurnace_proto::now_ms() + 3_600_000;
    let s = ok(
        &ken,
        json!({"action": "save", "target": p, "note": "sign it", "remind_at": at}),
    );
    assert!(s.to_string().contains("remind"), "{s}");
    let list = ok(&ken, json!({"action": "saved"}));
    assert_eq!(list[0]["remind_at"], at, "{list}");
    assert!(list[0]["reminder"].as_str().is_some());
    // Null takes the reminder away; the item stays saved.
    ok(
        &ken,
        json!({"action": "save", "target": p, "remind_at": null}),
    );
    let list = ok(&ken, json!({"action": "saved"}));
    assert!(list[0]["remind_at"].is_null(), "{list}");
    assert_eq!(list[0]["note"], "sign it");
    ok(
        &ken,
        json!({"action": "save", "target": p, "remind_in_minutes": 30}),
    );
    assert!(ok(&ken, json!({"action": "saved"}))[0]["remind_at"]
        .as_i64()
        .is_some());
    ok(&ken, json!({"action": "save", "target": p, "on": false}));
    assert!(ok(&ken, json!({"action": "saved"}))
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn scheduled_messages_in_encrypted_spaces_wait_on_the_device() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", "Aiko");
    register(&ken, &url, "ken", "Ken");
    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": sp, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let at = blastfurnace_proto::now_ms() + 11_000;
    let h = ok(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Morning", "body": "zebra crossing", "at": at}),
    );
    assert_eq!(h["on_device"], true, "{h}");
    assert_eq!(h["state"], "held");
    let cancel = ok(
        &aiko,
        json!({"action": "schedule", "space": sp, "title": "Never", "body": "x", "in_minutes": 5}),
    );
    let list = ok(&aiko, json!({"action": "scheduled"}));
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    ok(
        &aiko,
        json!({"action": "schedule_cancel", "id": cancel["id"]}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "scheduled"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Nothing reached the server.
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    assert!(!ok(&ken, json!({"action": "feed", "space": sp}))
        .to_string()
        .contains("Morning"));
    std::thread::sleep(std::time::Duration::from_millis(
        (at - blastfurnace_proto::now_ms()).max(0) as u64 + 200,
    ));
    // The next sync after its time sends it, sealed.
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    let feed = ok(&ken, json!({"action": "feed", "space": sp}));
    assert!(feed.to_string().contains("Morning"), "{feed}");
    let list = ok(&aiko, json!({"action": "scheduled"}));
    assert_eq!(list[0]["state"], "sent", "{list}");
    let db = std::fs::read(sd.path().join("server.db")).unwrap_or_default();
    assert!(!String::from_utf8_lossy(&db).contains("zebra crossing"));
}

fn finish(c: &Client, job: &Value) -> Value {
    let id = job["job"]
        .as_str()
        .or(job["id"].as_str())
        .unwrap()
        .to_string();
    for _ in 0..300 {
        let j = ok(c, json!({"action": "smelter_job", "id": id}));
        if j["state"] != "queued" && j["state"] != "running" {
            ok(c, json!({"action": "sync"}));
            return j;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the import didn't finish");
}

#[test]
fn a_discord_data_package_brings_your_own_direct_messages() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let admin = client(&dir, "admin");
    let ken = client(&dir, "ken");
    let aiko = client(&dir, "aiko");
    register(&admin, &url, "admin", "Admin");
    register(&ken, &url, "ken", "Ken");
    register(&aiko, &url, "aiko", "Aiko");
    // Ken is no admin; his own package is his to bring in. Aiko is "ken"'s
    // Discord friend here (the package's other person).
    let path = dir.path().join("package.zip");
    std::fs::write(
        &path,
        blastfurnace_server::smelter::discord::sample_package("kenji", "aiko"),
    )
    .unwrap();
    let up = ok(
        &ken,
        json!({"action": "smelter_upload", "local_file": path.to_string_lossy()}),
    );
    let req = json!({"source": "discord", "file": up["upload"]});
    let mut pv = req.clone();
    pv["action"] = json!("smelter_preview");
    let p = ok(&ken, pv);
    assert_eq!(p["ready"], true, "{p}");
    assert_eq!(p["spaces"][0]["target"]["dm"], true, "{p}");
    assert!(p["warnings"].to_string().contains("server channels"));
    let mut im = req.clone();
    im["action"] = json!("smelter_import");
    let j = finish(&ken, &ok(&ken, im.clone()));
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(j["counts"]["posts"], 3, "{j}");
    assert_eq!(j["counts"]["files"], 1, "{j}");
    assert_eq!(j["counts"]["spaces_created"], 2);
    // The direct message with Aiko: she's in it, and sees the photo.
    ok(&aiko, json!({"action": "sync"}));
    let spaces = ok(&aiko, json!({"action": "spaces"}));
    let dm = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "dm" && s["name"].as_str().unwrap().contains("aiko"))
        .unwrap_or_else(|| panic!("{spaces}"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let feed = ok(&aiko, json!({"action": "feed", "space": dm}));
    assert_eq!(feed.as_array().unwrap().len(), 2, "{feed}");
    let photo = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"].as_str().unwrap().contains("whiteboard"))
        .unwrap()
        .clone();
    let atts = ok(&aiko, json!({"action": "attachments", "post": photo["id"]}));
    assert!(atts.to_string().contains("board.png"), "{atts}");
    // Again: nothing doubles.
    let j = finish(&ken, &ok(&ken, im));
    assert_eq!(j["counts"]["posts"], 0, "{j}");
    // A channel export still needs an admin.
    let path = dir.path().join("discord.zip");
    std::fs::write(
        &path,
        blastfurnace_server::smelter::discord::sample_export(),
    )
    .unwrap();
    let up = ok(
        &ken,
        json!({"action": "smelter_upload", "local_file": path.to_string_lossy()}),
    );
    let e = err(
        &ken,
        json!({"action": "smelter_preview", "source": "discord", "file": up["upload"]}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    // Other sources stay with admins.
    err(
        &ken,
        json!({"action": "smelter_preview", "source": "trello", "file": up["upload"]}),
    );
}

#[test]
fn link_previews_are_limited_per_person() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _ken, _mia, _sp) = team(&url, &dir);
    let site = tiny_server(std::sync::Arc::new(|_m, _p, _h, _b| {
        (
            200,
            vec![("content-type".into(), "text/html".into())],
            "<html><head><title>Page</title></head></html>".into(),
        )
    }));
    let port: u16 = site.rsplit(':').next().unwrap().parse().unwrap();
    blastfurnace_server::unfurl::allow_loopback_port_for_tests(port);
    let per_hour = blastfurnace_server::admin::unfurls_per_hour();
    for i in 0..per_hour {
        ok(
            &aiko,
            json!({"action": "unfurl", "url": format!("{site}/p{i}")}),
        );
    }
    let e = err(
        &aiko,
        json!({"action": "unfurl", "url": format!("{site}/one-more")}),
    );
    assert!(e.to_string().contains("slow down"), "{e}");
    // Cached pages still answer.
    ok(
        &aiko,
        json!({"action": "unfurl", "url": format!("{site}/p0")}),
    );
    let s = ok(&aiko, json!({"action": "admin_settings"}));
    assert!(s.to_string().contains("unfurls_per_hour"), "{s}");
}
