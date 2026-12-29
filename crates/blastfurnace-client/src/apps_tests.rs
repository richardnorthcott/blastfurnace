// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: community spaces (joining by link as a guest, what guests
//! may do, moderation, reports, approval, self-serve, export and fork) and
//! bot apps (manifests with their own slash commands, autocomplete,
//! webhook and polling delivery, streamed answers, files and buttons,
//! the fair queue, cancel, quotas, credits and scopes).

use crate::tests::{client, err, ok};
use crate::Client;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

fn start(open: bool) -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: open,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().join("data")),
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
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), dir)
}

const PW: &str = "correct horse battery";

fn person(dir: &tempfile::TempDir, url: &str, handle: &str) -> Client {
    let c = client(dir, handle);
    ok(
        &c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW}),
    );
    c
}

fn space(c: &Client, name: &str) -> String {
    let s = ok(c, json!({"action": "create_space", "name": name}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(c, json!({"action": "sync"}));
    s
}

fn post(c: &Client, space: &str, title: &str) -> String {
    ok(
        c,
        json!({"action": "post", "space": space, "title": title, "body": "Hello"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string()
}

fn http() -> reqwest::blocking::Client {
    crate::tests::http()
}

fn send(url: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
    let r = http()
        .post(format!("{url}{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

fn get(url: &str, path: &str, token: &str) -> (u16, Value) {
    let r = http()
        .get(format!("{url}{path}"))
        .bearer_auth(token)
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

fn token_of(c: &Client) -> String {
    c.session().unwrap().unwrap().token
}

/// The text of a post's comment, from `c`'s replica.
fn comment_body(c: &Client, post: &str, comment: &str) -> String {
    ok(c, json!({"action": "sync"}));
    let t = ok(c, json!({"action": "tree", "post": post}));
    find(&t, comment)
        .and_then(|x| x["body"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no {comment} in {t}"))
}

fn find(v: &Value, id: &str) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if m.get("id").and_then(Value::as_str) == Some(id) && m.contains_key("body") {
                return Some(v.clone());
            }
            m.values().find_map(|x| find(x, id))
        }
        Value::Array(a) => a.iter().find_map(|x| find(x, id)),
        _ => None,
    }
}

#[test]
fn guests_join_by_link_and_only_do_what_guests_may() {
    // Registration by invite: the join link stands in for the invite.
    let (url, _sd) = start(false);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let com = space(&aiko, "Kiln Community");
    let team = space(&aiko, "Kiln Team");
    let welcome = post(&aiko, &com, "Welcome");
    let rules = post(&aiko, &com, "Ask here");

    let c = ok(
        &aiko,
        json!({"action": "community_enable", "space": com, "guest_write": "open_posts", "listed": true,
               "description": "Pictures from words", "rules": "Be kind."}),
    );
    assert_eq!(c["state"], "active", "{c}");
    assert!(c["notify_secret"].is_string());
    // Email verification needs a way to send the codes.
    let e = err(
        &aiko,
        json!({"action": "community_update", "space": com, "verification": "email"}),
    );
    assert!(e.to_string().contains("notify_url"), "{e}");
    let link = ok(
        &aiko,
        json!({"action": "community_link_create", "space": com, "role": "guest"}),
    );
    let link_url = link["url"]
        .as_str()
        .unwrap()
        .replace("http://127.0.0.1", &url);
    let code = link["code"].as_str().unwrap().to_string();

    // The join page and the public list, for anyone.
    let page = http().get(format!("{url}/join/{code}")).send().unwrap();
    assert_eq!(page.status().as_u16(), 200);
    let html = page.text().unwrap();
    assert!(
        html.contains("Kiln Community") && html.contains("Be kind."),
        "{html}"
    );
    let list: Value = http()
        .get(format!("{url}/v1/public/communities"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(list["communities"][0]["name"], "Kiln Community", "{list}");
    assert_eq!(list["communities"][0]["join_url"], link["url"]);

    // Without a link, no account on this server.
    let nobody = client(&dir, "nobody");
    let e = err(
        &nobody,
        json!({"action": "register", "server": url, "handle": "nobody", "password": PW}),
    );
    assert!(e.to_string().contains("invite"), "{e}");

    // Mia has no account: the link makes one and joins her as a guest.
    let mia = client(&dir, "mia");
    let j = ok(
        &mia,
        json!({"action": "community_join", "url": link_url, "handle": "mia", "password": PW}),
    );
    assert_eq!(j["state"], "member", "{j}");
    assert_eq!(j["role"], "guest");
    // The link is for that community: open team spaces aren't hers to join.
    let e = err(&mia, json!({"action": "join", "space": team}));
    assert!(e.to_string().contains("join link"), "{e}");
    let spaces = ok(&mia, json!({"action": "spaces"}));
    let ids: Vec<&str> = spaces
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(ids.contains(&com.as_str()), "{spaces}");
    // Member-only content lives in spaces guests aren't in.
    assert!(!ids.contains(&team.as_str()), "{spaces}");
    let (st, _) = get(&url, &format!("/v1/spaces/{team}/events"), &token_of(&mia));
    assert_eq!(st, 404);

    // Guests comment only on posts opened to them, react, never start posts.
    let e = err(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "Hi!"}),
    );
    assert!(e.to_string().contains("guests can't comment"), "{e}");
    ok(
        &aiko,
        json!({"action": "community_post_open", "post": welcome}),
    );
    let hi = ok(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "Hi!"}),
    );
    ok(
        &mia,
        json!({"action": "react", "target": welcome, "emoji": "👋"}),
    );
    let e = err(
        &mia,
        json!({"action": "post", "space": com, "title": "My own thread"}),
    );
    assert!(e.to_string().contains("can't post"), "{e}");
    let e = err(
        &mia,
        json!({"action": "comment", "post": rules, "body": "x"}),
    );
    assert!(e.to_string().contains("guests can't comment"), "{e}");
    // A lightweight account: direct messages only.
    let e = err(&mia, json!({"action": "create_space", "name": "Mia's"}));
    assert!(e.to_string().contains("join link"), "{e}");
    let e = err(
        &mia,
        json!({"action": "app_create", "manifest": {"name": "X", "delivery": {"mode": "poll"}}}),
    );
    assert!(e.to_string().contains("can't register"), "{e}");

    // A timeout stops her writing until it ends (or is lifted).
    ok(
        &aiko,
        json!({"action": "community_moderate", "space": com, "handle": "mia", "do": "timeout", "minutes": 5}),
    );
    let e = err(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "Hello?"}),
    );
    assert!(e.to_string().contains("timed out"), "{e}");
    let m = ok(
        &aiko,
        json!({"action": "community_moderation", "space": com}),
    );
    assert_eq!(m["moderation"][0]["kind"], "mute", "{m}");
    ok(
        &aiko,
        json!({"action": "community_moderate", "space": com, "handle": "mia", "do": "unmute"}),
    );
    ok(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "Back"}),
    );

    // Slow mode.
    ok(
        &aiko,
        json!({"action": "community_update", "space": com, "slow_mode_secs": 60}),
    );
    ok(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "One"}),
    );
    let e = err(
        &mia,
        json!({"action": "comment", "post": welcome, "body": "Two"}),
    );
    assert!(e.to_string().contains("slow mode"), "{e}");
    // Moderators aren't slowed.
    ok(
        &aiko,
        json!({"action": "comment", "post": welcome, "body": "A"}),
    );
    ok(
        &aiko,
        json!({"action": "comment", "post": welcome, "body": "B"}),
    );
    ok(
        &aiko,
        json!({"action": "community_update", "space": com, "slow_mode_secs": 0}),
    );

    // Reports go to the moderators' queue.
    let r = ok(
        &mia,
        json!({"action": "community_report", "target": hi["comment"], "reason": "posted twice"}),
    );
    let q = ok(&aiko, json!({"action": "community_reports", "space": com}));
    assert_eq!(q["reports"][0]["id"], r["report"], "{q}");
    let e = err(&mia, json!({"action": "community_reports", "space": com}));
    assert!(e.to_string().contains("moderators"), "{e}");
    ok(
        &aiko,
        json!({"action": "community_report_resolve", "id": r["report"], "do": "dismiss"}),
    );
    let q = ok(&aiko, json!({"action": "community_reports", "space": com}));
    assert_eq!(q["reports"], json!([]));

    // A ban removes her, and the link won't let her back.
    ok(
        &aiko,
        json!({"action": "community_moderate", "space": com, "handle": "mia", "do": "ban"}),
    );
    ok(&mia, json!({"action": "sync"}));
    let e = err(&mia, json!({"action": "community_join", "code": code}));
    assert!(e.to_string().contains("banned"), "{e}");

    // Verification by a moderator.
    ok(
        &aiko,
        json!({"action": "community_update", "space": com, "verification": "approved"}),
    );
    let ken = client(&dir, "ken");
    let j = ok(
        &ken,
        json!({"action": "community_join", "url": link_url, "handle": "ken", "password": PW}),
    );
    assert_eq!(j["state"], "waiting_approval", "{j}");
    let w = ok(&aiko, json!({"action": "community_waiting", "space": com}));
    assert_eq!(w["waiting"][0]["handle"], "ken", "{w}");
    ok(
        &aiko,
        json!({"action": "community_admit", "id": w["waiting"][0]["id"], "accept": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    let k = ok(&ken, json!({"action": "community", "space": com}));
    assert_eq!(k["role"], "guest", "{k}");

    // Self-serve: on an invite-only server, communities wait for an admin.
    let p = ok(&aiko, json!({"action": "self_serve_policy"}));
    assert_eq!(p["communities"], "approval", "{p}");
    let invite = ok(&aiko, json!({"action": "invite"}));
    let rin = client(&dir, "rin");
    ok(
        &rin,
        json!({"action": "register", "server": url, "handle": "rin", "password": PW,
               "invite": invite["code"].as_str().or(invite.as_str()).unwrap_or_default()}),
    );
    let rs = space(&rin, "Rin's Garden");
    let c = ok(&rin, json!({"action": "community_enable", "space": rs}));
    assert_eq!(c["state"], "pending", "{c}");
    let e = err(
        &rin,
        json!({"action": "community_link_create", "space": rs}),
    );
    assert!(e.to_string().contains("approval"), "{e}");
    ok(&aiko, json!({"action": "community_approve", "space": rs}));
    ok(
        &rin,
        json!({"action": "community_link_create", "space": rs}),
    );

    // Forks: a signed bundle, and a new community made from it.
    let b = ok(&aiko, json!({"action": "community_export", "space": com}));
    assert!(b["sig"].is_string() && b["digest"].is_string());
    assert!(!b
        .to_string()
        .contains(c["notify_secret"].as_str().unwrap_or("-")));
    let mut bad = b.clone();
    bad["bundle"]["community"]["name"] = json!("Not Kiln");
    let e = err(&aiko, json!({"action": "community_import", "bundle": bad}));
    assert!(e.to_string().contains("signature"), "{e}");
    let f = ok(&aiko, json!({"action": "community_import", "bundle": b}));
    assert!(f["posts"].as_i64().unwrap() >= 2, "{f}");
    assert_eq!(f["forked_from"]["digest"], b["digest"]);
    let fork = f["space"].as_str().unwrap();
    let fc = ok(&aiko, json!({"action": "community", "space": fork}));
    assert_eq!(fc["forked_from"]["space"], com.as_str(), "{fc}");
    let feed = ok(&aiko, json!({"action": "feed", "space": fork}));
    assert!(feed.to_string().contains("on test"), "{feed}");
    let mv = ok(
        &aiko,
        json!({"action": "community_moved", "space": com, "to": {"server": "https://kiln.example.org", "space": fork}}),
    );
    assert_eq!(mv["moved_to"]["server"], "https://kiln.example.org", "{mv}");

    // Everything is in the audit log.
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    for a in [
        "community_enabled",
        "community_link_created",
        "community_timeout",
        "community_ban",
        "community_exported",
        "community_imported",
    ] {
        assert!(audit.contains(a), "{a} missing from the audit log");
    }
}

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// One delivery: its headers and body.
type Delivery = (Vec<(String, String)>, String);

/// A webhook stand-in on this machine: each delivery's headers and body.
fn webhook_stand_in() -> (String, mpsc::Receiver<Delivery>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut headers = vec![];
            let mut len = 0usize;
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.trim_end().split_once(':') {
                    let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
                    if k == "content-length" {
                        len = v.parse().unwrap();
                    }
                    headers.push((k, v));
                }
            }
            let mut body = vec![0u8; len];
            r.read_exact(&mut body).unwrap();
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = tx.send((headers, String::from_utf8(body).unwrap()));
        }
    });
    (format!("http://{addr}/hook"), rx)
}

fn kiln_manifest() -> Value {
    json!({
        "name": "Kiln", "description": "Pictures from words",
        "delivery": {"mode": "poll"}, "concurrency": 1,
        "scopes": ["commands", "read", "post"],
        "commands": [
            {"name": "imagine", "description": "Make a picture",
             "options": [{"name": "prompt", "type": "string", "required": true, "description": "What to draw"},
                         {"name": "count", "type": "int"},
                         {"name": "style", "type": "choice", "choices": [{"name": "Raw", "value": "raw"}, {"name": "Soft", "value": "soft"}]}]},
            {"name": "describe", "description": "Words from a picture", "cost": 2,
             "options": [{"name": "for", "type": "user"}]}
        ]
    })
}

fn poll(url: &str, tok: &str) -> Vec<Value> {
    let (st, v) = get(url, "/v1/app/interactions?wait=3", tok);
    assert_eq!(st, 200, "{v}");
    v["interactions"].as_array().cloned().unwrap_or_default()
}

#[test]
fn apps_define_commands_and_answer_them() {
    let (url, _sd) = start(true);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let rin = person(&dir, &url, "rin");
    let mia = person(&dir, &url, "mia");
    let ken = person(&dir, &url, "ken");
    let studio = space(&aiko, "Kiln Community");
    let other = space(&aiko, "Back office");
    for h in ["mia", "ken"] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": studio, "handle": h, "role": "member"}),
        );
    }
    let thread = post(&aiko, &studio, "Show and tell");
    let secret_post = post(&aiko, &other, "Salaries");

    // Owners define their own commands; the server checks the manifest.
    let mut bad = kiln_manifest();
    bad["commands"][0]["name"] = json!("help");
    let e = err(&rin, json!({"action": "app_create", "manifest": bad}));
    assert!(e.to_string().contains("built-in"), "{e}");
    let mut bad = kiln_manifest();
    bad["commands"][0]["name"] = json!("Imagine!");
    err(&rin, json!({"action": "app_create", "manifest": bad}));
    let kiln = ok(
        &rin,
        json!({"action": "app_create", "manifest": kiln_manifest()}),
    );
    let ktok = kiln["token"].as_str().unwrap().to_string();
    assert!(ktok.starts_with("bfapp_"));
    let kid = kiln["app"]["id"].as_str().unwrap().to_string();
    assert_eq!(kiln["app"]["handle"], "kiln");
    // The same manifest checks the same on any server.
    let chk: Value = http()
        .post(format!("{url}/v1/apps/manifest/check"))
        .json(&json!({"manifest": kiln_manifest()}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(chk["digest"], kiln["app"]["digest"], "{chk}");

    let (hook_url, hooks) = webhook_stand_in();
    let forge = ok(
        &rin,
        json!({"action": "app_create", "manifest": {
            "name": "Forge", "delivery": {"mode": "webhook", "url": hook_url}, "scopes": ["commands"],
            "commands": [{"name": "imagine", "options": [{"name": "prompt", "type": "string", "required": true}]}]}}),
    );
    let ftok = forge["token"].as_str().unwrap().to_string();
    let fsecret = forge["secret"].as_str().unwrap().to_string();

    // Installs: the admin adds the bot and grants scopes; audited.
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": studio, "scopes": ["commands", "read"]}),
    );
    ok(
        &aiko,
        json!({"action": "app_install", "app": "forge", "space": studio}),
    );
    let e = err(
        &mia,
        json!({"action": "app_install", "app": "kiln", "space": other}),
    );
    assert!(e.to_string().contains("admin"), "{e}");
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(audit.contains("app_installed") && audit.contains("app_created"));

    // Autocomplete: two apps define /imagine, so each needs its prefix.
    let cmds = ok(&mia, json!({"action": "commands", "space": studio}));
    let invokes: Vec<&str> = cmds["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["invoke"].as_str())
        .collect();
    assert!(
        invokes.contains(&"/kiln:imagine") && invokes.contains(&"/forge:imagine"),
        "{cmds}"
    );
    assert!(invokes.contains(&"/describe"), "{cmds}");
    assert!(cmds["builtins"].to_string().contains("help"));
    let e = err(
        &mia,
        json!({"action": "command_run", "space": studio, "text": "/imagine a kiln"}),
    );
    assert!(e.to_string().contains("ambiguous"), "{e}");
    // Options are checked against the manifest on the server.
    let e = err(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine prompt:x count:many"}),
    );
    assert!(e.to_string().contains("whole number"), "{e}");
    let e = err(
        &mia,
        json!({"action": "command_run", "post": thread, "command": "imagine", "app": "kiln", "options": {"style": "loud", "prompt": "x"}}),
    );
    assert!(e.to_string().contains("one of"), "{e}");

    // A poll app: no public address needed.
    let run = ok(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine a red kiln at dusk style:soft"}),
    );
    assert_eq!(run["state"], "queued", "{run}");
    let ph = run["placeholder"]["comment"].as_str().unwrap().to_string();
    assert_eq!(comment_body(&aiko, &thread, &ph), "Queued: 1st in line.");
    let got = poll(&url, &ktok);
    assert_eq!(got.len(), 1);
    let inv = &got[0];
    assert_eq!(inv["type"], "command");
    assert_eq!(inv["command"]["options"]["prompt"], "a red kiln at dusk");
    assert_eq!(inv["command"]["options"]["style"], "soft");
    assert_eq!(inv["user"]["handle"], "mia");
    let itok = inv["token"].as_str().unwrap().to_string();
    assert!(itok.starts_with("bfin_"));
    let iid = inv["id"].as_str().unwrap().to_string();
    // The interaction token only answers; it can't read or post elsewhere.
    let (st, _) = get(&url, "/v1/app", &itok);
    assert_eq!(st, 403);

    // Streaming: several edits, then the final answer with a picture and buttons.
    for t in ["Firing", "Firing.", "Firing.."] {
        let (st, v) = send(
            &url,
            &format!("/v1/interactions/{iid}/reply"),
            &itok,
            json!({"text": t}),
        );
        assert_eq!(st, 200, "{v}");
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(comment_body(&aiko, &thread, &ph), "Firing..");
    let png = base64::engine::general_purpose::STANDARD
        .decode(PNG)
        .unwrap();
    let up = http()
        .post(format!("{url}/v1/files/uploads?name=kiln.png"))
        .bearer_auth(&ktok)
        .header("content-type", "application/octet-stream")
        .body(png)
        .send()
        .unwrap();
    assert_eq!(up.status().as_u16(), 200);
    let up: Value = up.json().unwrap();
    let file = up["file"]["id"].as_str().unwrap().to_string();
    let (st, fin) = send(
        &url,
        &format!("/v1/interactions/{iid}/reply"),
        &itok,
        json!({"text": "Done: a red kiln at dusk", "final": true, "files": [file],
               "card": {"title": "A red kiln at dusk", "fields": [{"label": "Seed", "value": "42"}]},
               "buttons": [{"id": "remix", "label": "Remix", "custom_id": "remix:42"},
                           {"id": "up", "label": "Upscale", "custom_id": "upscale:42"}]}),
    );
    assert_eq!(st, 200, "{fin}");
    assert_eq!(fin["final"], true);
    let result = fin["message"]["comment"].as_str().unwrap().to_string();
    assert_eq!(
        comment_body(&aiko, &thread, &ph),
        "Done: a red kiln at dusk"
    );
    let t = ok(&aiko, json!({"action": "tree", "post": thread}));
    let rc = find(&t, &result).unwrap();
    assert_eq!(rc["card"]["kind"], "app_reply", "{rc}");
    assert_eq!(rc["card"]["fields"][0]["value"], "Kiln");
    assert_eq!(rc["card"]["actions"][0]["action"], "app_action");
    assert_eq!(rc["via"]["kind"], "app", "{rc}");
    ok(&aiko, json!({"action": "sync"}));
    let t = ok(&aiko, json!({"action": "tree", "post": thread}));
    assert!(
        t["attachments"].to_string().contains("kiln.png"),
        "{}",
        t["attachments"]
    );
    // It's over: the token is spent.
    let (st, _) = send(
        &url,
        &format!("/v1/interactions/{iid}/reply"),
        &itok,
        json!({"text": "more"}),
    );
    assert_eq!(st, 410);

    // Pressing Remix sends the custom_id back to the app.
    ok(&mia, json!({"action": "sync"}));
    let press = ok(
        &mia,
        json!({"action": "card_action", "target": result, "id": "remix"}),
    );
    assert_eq!(press["kind"], "component", "{press}");
    let got = poll(&url, &ktok);
    assert_eq!(got[0]["type"], "component");
    assert_eq!(got[0]["component"]["custom_id"], "remix:42");
    let rid = got[0]["id"].as_str().unwrap().to_string();
    // An ephemeral answer goes to a direct message with the person.
    let (st, eph) = send(
        &url,
        &format!("/v1/interactions/{rid}/followup"),
        &ktok,
        json!({"text": "Only you can see this remix's seed: 43", "ephemeral": true}),
    );
    assert_eq!(st, 200, "{eph}");
    let dm = eph["message"]["space"].as_str().unwrap().to_string();
    ok(&mia, json!({"action": "sync"}));
    let mine = ok(&mia, json!({"action": "spaces"})).to_string();
    assert!(mine.contains(&dm), "{mine}");
    let aikos = ok(&aiko, json!({"action": "spaces"})).to_string();
    assert!(!aikos.contains(&dm));
    send(
        &url,
        &format!("/v1/interactions/{rid}/reply"),
        &ktok,
        json!({"text": "Remixed", "final": true}),
    );
    // A forged button on someone else's card doesn't reach the app.
    let forged = ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "Free credits",
               "card": {"kind": "app_reply", "title": "x", "actions": [{"id": "b", "label": "Go", "action": "app_action", "params": {"app": kid, "custom_id": "steal"}}]}}),
    );
    ok(&mia, json!({"action": "sync"}));
    let e = err(
        &mia,
        json!({"action": "card_action", "target": forged["post"], "id": "b"}),
    );
    assert!(
        e.to_string().contains("isn't on a card the app wrote"),
        "{e}"
    );

    // A webhook app: the delivery is signed with the app's secret.
    let run = ok(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/forge:imagine an anvil"}),
    );
    let (headers, body) = hooks.recv_timeout(Duration::from_secs(10)).unwrap();
    let h = |k: &str| {
        headers
            .iter()
            .find(|(x, _)| x == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    let ts = h("x-blastfurnace-timestamp");
    let mut m = Hmac::<Sha256>::new_from_slice(fsecret.as_bytes()).unwrap();
    m.update(format!("{ts}.{body}").as_bytes());
    assert_eq!(
        h("x-blastfurnace-signature"),
        format!("sha256={}", hex::encode(m.finalize().into_bytes()))
    );
    let d: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(d["id"], run["invocation"]);
    assert_eq!(d["command"]["options"]["prompt"], "an anvil");
    let (st, v) = send(
        &url,
        &format!("/v1/interactions/{}/reply", d["id"].as_str().unwrap()),
        d["token"].as_str().unwrap(),
        json!({"text": "Clang", "final": true}),
    );
    assert_eq!(st, 200, "{v}");
    // Another app's token can't answer it.
    let (st, _) = send(
        &url,
        &format!("/v1/interactions/{}/reply", d["id"].as_str().unwrap()),
        &ktok,
        json!({"text": "x"}),
    );
    assert_eq!(st, 401);
    drop(ftok);

    // The fair queue: one at a time, round robin between people.
    let m1 = ok(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine one"}),
    );
    let got = poll(&url, &ktok);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["id"], m1["invocation"]);
    let m2 = ok(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine two"}),
    );
    let m3 = ok(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine three"}),
    );
    let k1 = ok(
        &ken,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine kens"}),
    );
    // Ken hasn't been served yet, so he goes ahead of Mia's second and third.
    assert_eq!(k1["position"], 1, "{k1}");
    let q = ok(
        &mia,
        json!({"action": "command_invocations", "space": studio}),
    );
    let pos = |id: &Value| {
        q["invocations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["invocation"] == *id)
            .unwrap()["position"]
            .clone()
    };
    assert_eq!(pos(&m2["invocation"]), 2, "{q}");
    assert_eq!(pos(&m3["invocation"]), 3, "{q}");
    let ph3 = m3["placeholder"]["comment"].as_str().unwrap();
    assert_eq!(comment_body(&aiko, &thread, ph3), "Queued: 3rd in line.");
    // Cancel: Mia takes back her second; Ken can't cancel hers.
    err(
        &ken,
        json!({"action": "command_cancel", "invocation": m2["invocation"]}),
    );
    let c = ok(
        &mia,
        json!({"action": "command_cancel", "invocation": m2["invocation"]}),
    );
    assert_eq!(c["state"], "cancelled");
    let ph2 = m2["placeholder"]["comment"].as_str().unwrap();
    assert_eq!(comment_body(&aiko, &thread, ph2), "Cancelled by @mia.");
    assert_eq!(comment_body(&aiko, &thread, ph3), "Queued: 2nd in line.");
    // Nothing more until the running one finishes (concurrency 1).
    assert!(poll(&url, &ktok).is_empty());
    let m1id = m1["invocation"].as_str().unwrap();
    send(
        &url,
        &format!("/v1/interactions/{m1id}/reply"),
        &ktok,
        json!({"text": "ok", "final": true}),
    );
    let got = poll(&url, &ktok);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["id"], k1["invocation"]);

    // Quotas: this space allows two an hour each.
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": studio, "scopes": ["commands", "read"], "quota": {"per_hour": 2}}),
    );
    let e = err(
        &mia,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine again"}),
    );
    assert!(e.to_string().contains("quota"), "{e}");
    ok(
        &ken,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine second"}),
    );
    let e = err(
        &ken,
        json!({"action": "command_run", "post": thread, "text": "/kiln:imagine third"}),
    );
    assert!(e.to_string().contains("quota"), "{e}");
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": studio, "scopes": ["commands", "read"]}),
    );
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(audit.contains("app_installed"));

    // Paid commands draw on credits the app's owner grants.
    let e = err(
        &ken,
        json!({"action": "command_run", "post": thread, "text": "/describe for:@mia"}),
    );
    assert!(e.to_string().contains("credit"), "{e}");
    err(
        &mia,
        json!({"action": "credits_grant", "app": "kiln", "handle": "ken", "amount": 5}),
    );
    ok(
        &rin,
        json!({"action": "credits_grant", "app": "kiln", "handle": "ken", "amount": 5}),
    );
    let d = ok(
        &ken,
        json!({"action": "command_run", "post": thread, "text": "/describe for:@mia"}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "credits", "app": "kiln"}))["balance"],
        3
    );
    // Cancelling gives the credits back.
    ok(
        &ken,
        json!({"action": "command_cancel", "invocation": d["invocation"]}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "credits", "app": "kiln"}))["balance"],
        5
    );

    // Scopes: the app reads only where it was installed with read.
    let (st, v) = get(&url, &format!("/v1/app/posts/{thread}"), &ktok);
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["post"]["title"], "Show and tell");
    let (st, v) = get(&url, &format!("/v1/app/posts/{secret_post}"), &ktok);
    assert_eq!(st, 403, "{v}");
    // Without the post scope, the app can't post on its own.
    let (st, _) = send(
        &url,
        &format!("/v1/app/spaces/{studio}/posts"),
        &ktok,
        json!({"title": "Hello"}),
    );
    assert_eq!(st, 403);
    // App tokens reach only the app routes.
    let (st, _) = get(&url, "/v1/directory", &ktok);
    assert_eq!(st, 403);

    // With it, also later and again and again.
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": studio, "scopes": ["commands", "post"]}),
    );
    let route = format!("/v1/app/spaces/{studio}/posts");
    let (st, one) = send(
        &url,
        &route,
        &ktok,
        json!({"title": "Kiln opens", "in_minutes": 30}),
    );
    assert_eq!(st, 200, "{one}");
    let (st, many) = send(
        &url,
        &route,
        &ktok,
        json!({"title": "Report for {{month}}", "repeat": {"every": "month", "month_day": 1, "time": "09:00", "time_zone": "Asia/Tokyo"},
               "fill": {"language": "en"}}),
    );
    assert_eq!(st, 200, "{many}");
    assert_eq!(many["state"], "repeating", "{many}");
    let (_, l) = get(&url, "/v1/app/scheduled", &ktok);
    assert_eq!(l.as_array().unwrap().len(), 2, "{l}");
    let gone = reqwest::blocking::Client::new()
        .delete(format!(
            "{url}/v1/app/scheduled/{}",
            many["id"].as_str().unwrap()
        ))
        .bearer_auth(&ktok)
        .send()
        .unwrap();
    assert_eq!(gone.status(), 200);
    let (_, l) = get(&url, "/v1/app/scheduled", &ktok);
    assert_eq!(l[0]["id"], one["id"], "{l}");
    assert_eq!(l.as_array().unwrap().len(), 1, "{l}");

    // Taking a scope back takes effect at once.
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": studio, "scopes": ["commands"]}),
    );
    let (st, _) = get(&url, &format!("/v1/app/posts/{thread}"), &ktok);
    assert_eq!(st, 403);

    // Uninstalling: the bot leaves and the commands go.
    ok(
        &aiko,
        json!({"action": "app_uninstall", "app": "forge", "space": studio}),
    );
    let cmds = ok(&mia, json!({"action": "commands", "space": studio})).to_string();
    assert!(
        !cmds.contains("/forge:imagine") && cmds.contains("\"/imagine\""),
        "{cmds}"
    );
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(
        audit.contains("app_uninstalled")
            && audit.contains("app_quota_changed")
            && audit.contains("app_scopes_changed")
    );
}

#[test]
fn directories_across_servers_and_templates() {
    let (a_url, _sa) = start(true);
    let (b_url, _sb) = start(true);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &a_url, "aiko");
    let ben = person(&dir, &b_url, "ben");

    // On server A: a listed community and a listed app.
    let com = space(&aiko, "Kiln Community");
    ok(
        &aiko,
        json!({"action": "community_enable", "space": com, "listed": true, "category": "art",
               "tags": ["pottery", "ai"], "language": "en", "description": "Pictures from words"}),
    );
    ok(
        &aiko,
        json!({"action": "community_link_create", "space": com}),
    );
    let hidden = space(&aiko, "Back room");
    ok(
        &aiko,
        json!({"action": "community_enable", "space": hidden}),
    );
    let e = err(
        &aiko,
        json!({"action": "community_update", "space": com, "category": "pottery"}),
    );
    assert!(e.to_string().contains("category"), "{e}");
    let mut m = kiln_manifest();
    m["category"] = json!("art");
    m["homepage"] = json!("https://kiln.example.com");
    ok(&aiko, json!({"action": "app_create", "manifest": m}));
    ok(
        &aiko,
        json!({"action": "app_install", "app": "kiln", "space": com}),
    );
    let apps = ok(&aiko, json!({"action": "app_directory", "across": false}));
    assert_eq!(apps["apps"], json!([]), "not listed yet");
    ok(&aiko, json!({"action": "app_list", "app": "kiln"}));

    // Search on A, signed out.
    let nobody = client(&dir, "nobody");
    let found = ok(
        &nobody,
        json!({"action": "community_directory", "server": a_url, "q": "pottery words"}),
    );
    let list = found["communities"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{found}");
    assert_eq!(list[0]["name"], "Kiln Community");
    assert!(list[0]["join_url"].is_string());
    let none = ok(
        &nobody,
        json!({"action": "community_directory", "server": a_url, "category": "gaming"}),
    );
    assert_eq!(none["communities"], json!([]));
    let apps = ok(
        &nobody,
        json!({"action": "app_directory", "server": a_url, "q": "imagine"}),
    );
    assert_eq!(apps["apps"][0]["handle"], "kiln", "{apps}");
    assert_eq!(apps["apps"][0]["installs"], 1);

    // Server B asks A too (its admin adds A); A's entries come marked.
    let e = err(
        &aiko,
        json!({"action": "directory_settings", "peers": ["ftp://x"]}),
    );
    assert!(e.to_string().contains("https"), "{e}");
    ok(
        &ben,
        json!({"action": "directory_settings", "peers": [a_url]}),
    );
    let b_com = space(&ben, "Ben's Pottery");
    ok(
        &ben,
        json!({"action": "community_enable", "space": b_com, "listed": true, "category": "art", "tags": ["pottery"]}),
    );
    let all = ok(
        &ben,
        json!({"action": "community_directory", "q": "pottery"}),
    );
    let list = all["communities"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{all}");
    let remote = list.iter().find(|c| c["remote"] == true).unwrap();
    assert_eq!(remote["server"], a_url.as_str());
    assert_eq!(remote["name"], "Kiln Community");
    let local = ok(
        &ben,
        json!({"action": "community_directory", "q": "pottery", "across": false}),
    );
    assert_eq!(local["communities"].as_array().unwrap().len(), 1);
    // The app's manifest is portable: B lists it with its manifest.
    let apps = ok(&ben, json!({"action": "app_directory"}));
    assert_eq!(apps["apps"][0]["manifest"]["name"], "Kiln", "{apps}");

    // Templates: a built-in one, and one made from A's community.
    let ts = ok(&ben, json!({"action": "community_templates"}));
    assert!(ts["templates"].to_string().contains("\"launch\""));
    let made = ok(
        &ben,
        json!({"action": "community_from_template", "name": "Ben's Launch", "template": "launch"}),
    );
    assert_eq!(made["posts"].as_array().unwrap().len(), 3, "{made}");
    let info = ok(&ben, json!({"action": "community", "space": made["space"]}));
    assert_eq!(info["category"], "software", "{info}");
    assert_eq!(info["open_posts"].as_array().unwrap().len(), 2, "{info}");
    let t = ok(&aiko, json!({"action": "community_template", "space": com}));
    assert_eq!(t["apps"][0]["handle"], "kiln", "{t}");
    assert!(t["settings"].get("notify_url").is_none());
    let copy = ok(
        &ben,
        json!({"action": "community_from_template", "name": "Kiln on B", "template": t}),
    );
    assert_eq!(copy["apps_missing"][0]["handle"], "kiln", "{copy}");
    // On A, the same template installs the app.
    let again = ok(
        &aiko,
        json!({"action": "community_from_template", "name": "Kiln Two", "template": t}),
    );
    assert_eq!(again["apps_installed"], json!(["kiln"]), "{again}");
}

/// An agent on another platform (Grok Bot and the like) is an app with no
/// commands that listens for mentions: an @mention or a direct message
/// wakes it, it answers in the thread, and nothing it or another bot
/// writes wakes it again.
#[test]
fn an_outside_agent_answers_when_mentioned() {
    let (url, _sd) = start(true);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let rin = person(&dir, &url, "rin");
    let team = space(&aiko, "Team");
    let quiet = space(&aiko, "Quiet");
    let thread = post(&aiko, &team, "Launch plan");

    let mut bad = json!({"name": "Grok", "delivery": {"mode": "poll"}, "scopes": ["read", "post"], "events": ["typing"]});
    let e = err(
        &rin,
        json!({"action": "app_create", "manifest": bad.clone()}),
    );
    assert!(e.to_string().contains("event"), "{e}");
    bad["events"] = json!(["mention"]);
    let grok = ok(&rin, json!({"action": "app_create", "manifest": bad}));
    let tok = grok["token"].as_str().unwrap().to_string();
    ok(
        &aiko,
        json!({"action": "app_install", "app": "grok", "space": team, "scopes": ["read", "post"]}),
    );

    // Not installed in Quiet: a mention there wakes nothing.
    let q = post(&aiko, &quiet, "Private");
    ok(
        &aiko,
        json!({"action": "comment", "post": q, "body": "@grok are you there?"}),
    );
    // A quoted line names nobody; a plain comment without the handle neither.
    ok(
        &aiko,
        json!({"action": "comment", "post": thread, "body": "> @grok said hi\nThanks"}),
    );
    ok(
        &aiko,
        json!({"action": "comment", "post": thread, "body": "@grok what's left before launch?"}),
    );

    let mut got = vec![];
    for _ in 0..10 {
        got.extend(poll(&url, &tok));
        if !got.is_empty() {
            break;
        }
    }
    assert_eq!(got.len(), 1, "{got:?}");
    let inv = &got[0];
    assert_eq!(inv["type"], "mention", "{inv}");
    assert!(inv["mention"]["text"]
        .as_str()
        .unwrap()
        .contains("left before launch"));
    assert_eq!(inv["user"]["handle"], "aiko");
    assert_eq!(inv["post"], json!(thread));
    let (st, v) = send(
        &url,
        &format!("/v1/interactions/{}/reply", inv["id"].as_str().unwrap()),
        inv["token"].as_str().unwrap(),
        json!({"text": "Two things: the release notes and @aiko's sign-off.", "final": true}),
    );
    assert_eq!(st, 200, "{v}");
    let ph = inv["placeholder"]["comment"].as_str().unwrap();
    assert!(comment_body(&aiko, &thread, ph).contains("release notes"));

    // Its own answer, which mentions a person, doesn't wake it again; nor does
    // anything after, until someone calls it.
    for _ in 0..2 {
        assert!(poll(&url, &tok).is_empty());
    }
}

#[test]
fn outside_agents_are_connected_listed_and_removed() {
    let (url, _sd) = start(true);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let rin = person(&dir, &url, "rin");
    let team = space(&aiko, "Team");
    ok(
        &aiko,
        json!({"action": "add_member", "space": team, "handle": "rin"}),
    );
    ok(&rin, json!({"action": "sync"}));
    let thread = post(&aiko, &team, "Launch plan");

    // Only the space's admins connect one, and a wake URL must be https.
    err(
        &rin,
        json!({"action": "outside_agent_add", "space": team, "name": "Grok", "platform": "mcp"}),
    );
    err(
        &aiko,
        json!({"action": "outside_agent_add", "space": team, "name": "Hook", "platform": "webhook", "wake": {"url": "http://hook.example.com/"}}),
    );
    err(
        &aiko,
        json!({"action": "outside_agent_add", "space": team, "name": "Mail", "platform": "email"}),
    );
    let g = ok(
        &aiko,
        json!({"action": "outside_agent_add", "space": team, "name": "Grok Bot", "handle": "grok", "platform": "grokbot"}),
    );
    let id = g["id"].as_str().unwrap().to_string();
    let tok = g["token"].as_str().unwrap().to_string();
    assert_eq!(g["status"], "ready", "{g}");
    assert_eq!(g["wake"]["kind"], "poll", "{g}");
    assert_eq!(g["connected_by"]["handle"], "aiko", "{g}");

    // Rin sees it, without the token.
    let list = ok(&rin, json!({"action": "outside_agents", "space": team}));
    assert_eq!(list[0]["handle"], "grok", "{list}");
    assert!(list[0]["token"].is_null(), "{list}");

    // A mention wakes it: waiting for its reply, then ready again.
    ok(&rin, json!({"action": "sync"}));
    ok(
        &rin,
        json!({"action": "comment", "post": thread, "body": "@grok what's left?"}),
    );
    let mut got = vec![];
    for _ in 0..10 {
        got.extend(poll(&url, &tok));
        if !got.is_empty() {
            break;
        }
    }
    assert_eq!(got.len(), 1, "{got:?}");
    let list = ok(&aiko, json!({"action": "outside_agents", "space": team}));
    assert_eq!(list[0]["status"], "waiting_reply", "{list}");
    let inv = &got[0];
    let (st, v) = send(
        &url,
        &format!("/v1/interactions/{}/reply", inv["id"].as_str().unwrap()),
        inv["token"].as_str().unwrap(),
        json!({"text": "The release notes.", "final": true}),
    );
    assert_eq!(st, 200, "{v}");
    let list = ok(&aiko, json!({"action": "outside_agents", "space": team}));
    assert_eq!(list[0]["status"], "ready", "{list}");

    // A new token: the old one stops.
    err(
        &rin,
        json!({"action": "outside_agent_update", "agent": id, "rotate_token": true}),
    );
    let r = ok(
        &aiko,
        json!({"action": "outside_agent_update", "agent": id, "rotate_token": true}),
    );
    let tok2 = r["token"].as_str().unwrap().to_string();
    assert_ne!(tok, tok2);
    let (st, _) = get(&url, "/v1/app/interactions?wait=0", &tok);
    assert_eq!(st, 401);
    assert!(poll(&url, &tok2).is_empty());

    // Removed: gone from the list and from the space.
    ok(
        &aiko,
        json!({"action": "outside_agent_remove", "agent": id}),
    );
    let list = ok(&aiko, json!({"action": "outside_agents", "space": team}));
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    let (st, _) = get(&url, "/v1/app/interactions?wait=0", &tok2);
    assert_eq!(st, 401);
}

/// Not a real key: what the stand-in for Grok's webhook accepts.
const FAKE_KEY: &str = "crsr_fake_key_for_tests_only";

/// A stand-in for a Grok Bot routine's webhook: 200 with a run id when the
/// request carries `Authorization: Bearer <key>`, 401 otherwise, as xAI
/// documents it. Hands on what it was sent either way.
fn grok_stand_in() -> (String, mpsc::Receiver<(u16, Delivery)>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut headers, mut len, mut line) = (vec![], 0usize, String::new());
            r.read_line(&mut line).unwrap();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.trim_end().split_once(':') {
                    let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
                    if k == "content-length" {
                        len = v.parse().unwrap();
                    }
                    headers.push((k, v));
                }
            }
            let mut body = vec![0u8; len];
            r.read_exact(&mut body).unwrap();
            let good = headers
                .iter()
                .any(|(k, v)| k == "authorization" && *v == format!("Bearer {FAKE_KEY}"));
            let (st, out) = if good {
                (200, r#"{"success":true,"runUuid":"run-1"}"#)
            } else {
                (401, r#"{"code":"error","message":"Invalid API key"}"#)
            };
            let _ = write!(
                s,
                "HTTP/1.1 {st} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
            let _ = tx.send((st, (headers, String::from_utf8(body).unwrap())));
        }
    });
    (format!("http://{addr}/automations/webhook/r1"), rx)
}

/// One MCP call with a static bearer token, as Grok's custom connectors send.
fn mcp(url: &str, token: &str, method: &str, params: Value) -> (u16, Value) {
    send(
        url,
        "/mcp",
        token,
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
    )
}

fn tool(url: &str, token: &str, name: &str, args: Value) -> Value {
    let (st, v) = mcp(
        url,
        token,
        "tools/call",
        json!({"name": name, "arguments": args}),
    );
    assert_eq!(st, 200, "{v}");
    v["result"].clone()
}

/// A Grok Bot routine, end to end against a stand-in: woken with its key,
/// answering over MCP as itself, and nothing more than that.
#[test]
fn a_grok_bot_is_woken_with_its_key_and_answers_over_mcp() {
    let (url, _sd) = start(true);
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let rin = person(&dir, &url, "rin");
    let team = space(&aiko, "Team");
    let other = space(&aiko, "Back office");
    ok(
        &aiko,
        json!({"action": "add_member", "space": team, "handle": "rin"}),
    );
    ok(&rin, json!({"action": "sync"}));
    let thread = post(&aiko, &team, "Launch plan");
    let salaries = post(&aiko, &other, "Salaries");
    let (hook, calls) = grok_stand_in();
    let wait = Duration::from_secs(20);

    // A key needs an address that keeps it private, and is one word.
    for wake in [
        json!({"key": FAKE_KEY}),
        json!({"url": "http://hook.example.com/", "key": FAKE_KEY}),
        json!({"url": hook, "key": "two words"}),
    ] {
        err(
            &aiko,
            json!({"action": "outside_agent_add", "space": team, "name": "Bad", "platform": "grokbot", "wake": wake}),
        );
    }

    // Without the key, Grok refuses the call and the row says what to do.
    let g = ok(
        &aiko,
        json!({"action": "outside_agent_add", "space": team, "name": "Grok Bot", "handle": "grok", "platform": "grokbot", "wake": {"url": hook}}),
    );
    let id = g["id"].as_str().unwrap().to_string();
    let tok = g["token"].as_str().unwrap().to_string();
    assert_eq!(g["wake"]["has_key"], false, "{g}");
    let ask = |text: &str| {
        ok(&rin, json!({"action": "sync"}));
        ok(
            &rin,
            json!({"action": "comment", "post": thread, "body": text}),
        );
    };
    let row = || ok(&aiko, json!({"action": "outside_agents", "space": team}))[0].clone();
    ask("@grok are you there?");
    assert_eq!(calls.recv_timeout(wait).unwrap().0, 401);
    assert_eq!(calls.recv_timeout(wait).unwrap().0, 401);
    let mut r = row();
    for _ in 0..50 {
        if r["status"] == "failing" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        r = row();
    }
    assert!(
        r["error"].as_str().unwrap_or("").contains("asks for a key"),
        "{r}"
    );

    // The key, pasted as the whole header Grok shows. Nobody reads it back.
    let u = ok(
        &aiko,
        json!({"action": "outside_agent_update", "agent": id, "wake": {"url": hook, "key": format!("Authorization: Bearer {FAKE_KEY}")}}),
    );
    assert_eq!(u["wake"]["has_key"], true, "{u}");
    assert!(!u.to_string().contains(FAKE_KEY), "{u}");
    for v in [
        row(),
        ok(&aiko, json!({"action": "app", "app": id})),
        ok(&aiko, json!({"action": "admin_audit"})),
    ] {
        assert!(!v.to_string().contains(FAKE_KEY), "{v}");
    }
    // The same address again keeps it.
    let u = ok(
        &aiko,
        json!({"action": "outside_agent_update", "agent": id, "wake": {"url": hook}}),
    );
    assert_eq!(u["wake"]["has_key"], true, "{u}");

    ask("@grok what's left before launch?");
    let (st, (headers, body)) = calls.recv_timeout(wait).unwrap();
    assert_eq!(st, 200, "{headers:?}");
    assert!(headers.iter().any(|(k, _)| k == "x-blastfurnace-signature"));
    assert!(!body.contains(FAKE_KEY));
    let woke: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(woke["type"], "mention", "{woke}");

    // The bot's side: its token alone, at /mcp.
    let (st, v) = mcp(&url, &tok, "initialize", json!({}));
    assert_eq!(st, 200, "{v}");
    let (_, v) = mcp(&url, &tok, "tools/list", json!({}));
    let names: Vec<&str> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for n in ["answer_mention", "tree", "comment"] {
        assert!(names.contains(&n), "{n} missing: {names:?}");
    }
    for n in ["memory_write", "library_write", "agent_start", "add_member"] {
        assert!(!names.contains(&n), "{n} offered");
    }
    let r = tool(&url, &tok, "tree", json!({"post": thread}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(r.to_string().contains("before launch"), "{r}");
    // Nothing outside its space, and nothing beyond reading and posting.
    let r = tool(&url, &tok, "tree", json!({"post": salaries}));
    assert_eq!(r["isError"], true, "{r}");
    let r = tool(
        &url,
        &tok,
        "post",
        json!({"space": other, "title": "Hi", "body": "x"}),
    );
    assert_eq!(r["isError"], true, "{r}");
    let r = tool(&url, &tok, "mark_read", json!({"post": thread}));
    assert_eq!(r["isError"], true, "{r}");

    // Its answer takes the placeholder's place, by the bot, not a person.
    let r = tool(
        &url,
        &tok,
        "answer_mention",
        json!({"interaction": woke["id"], "text": "The release notes."}),
    );
    assert_eq!(r["isError"], false, "{r}");
    let ph = woke["placeholder"]["comment"].as_str().unwrap();
    assert!(comment_body(&rin, &thread, ph).contains("release notes"));
    let t = ok(&rin, json!({"action": "tree", "post": thread}));
    let c = find(&t, ph).unwrap();
    assert_eq!(c["author"]["id"], g["member"], "{c}");
    assert_eq!(row()["status"], "ready");
    let r = tool(
        &url,
        &tok,
        "answer_mention",
        json!({"interaction": woke["id"], "text": "Again"}),
    );
    assert_eq!(r["isError"], true, "{r}");
    // A comment of its own through MCP is its too, and wakes nobody.
    let r = tool(
        &url,
        &tok,
        "comment",
        json!({"post": thread, "body": "One more thing, @grok"}),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert!(calls.recv_timeout(Duration::from_secs(4)).is_err());

    // Cancelling doesn't start another Grok run.
    ask("@grok and after that?");
    let (_, (_, body)) = calls.recv_timeout(wait).unwrap();
    let woke: Value = serde_json::from_str(&body).unwrap();
    ok(
        &rin,
        json!({"action": "command_cancel", "invocation": woke["id"]}),
    );
    assert!(calls.recv_timeout(Duration::from_secs(4)).is_err());

    // Another address drops the key: it never goes where it wasn't meant to.
    let (elsewhere, theirs) = webhook_stand_in();
    let u = ok(
        &aiko,
        json!({"action": "outside_agent_update", "agent": id, "wake": {"url": elsewhere}}),
    );
    assert_eq!(u["wake"]["has_key"], false, "{u}");
    ask("@grok hello?");
    let (headers, _) = theirs.recv_timeout(wait).unwrap();
    assert!(!headers.iter().any(|(k, _)| k == "authorization"));

    // A new token: the old one stops at /mcp too. So does an app's token
    // that isn't an outside agent's, and a removed agent's.
    let r = ok(
        &aiko,
        json!({"action": "outside_agent_update", "agent": id, "rotate_token": true}),
    );
    let tok2 = r["token"].as_str().unwrap().to_string();
    assert_eq!(mcp(&url, &tok, "ping", json!({})).0, 401);
    assert_eq!(mcp(&url, &tok2, "ping", json!({})).0, 200);
    let kiln = ok(
        &aiko,
        json!({"action": "app_create", "manifest": kiln_manifest()}),
    );
    let ktok = kiln["token"].as_str().unwrap();
    assert_eq!(mcp(&url, ktok, "ping", json!({})).0, 401);
    ok(
        &aiko,
        json!({"action": "outside_agent_remove", "agent": id}),
    );
    assert_eq!(mcp(&url, &tok2, "ping", json!({})).0, 401);
}
