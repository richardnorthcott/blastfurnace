// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: looking after the server from the admin page (feature
//! `admin.upkeep`): settings back to their defaults, restarting only where
//! something starts the server again, and the version notice.

use crate::tests::{client, err, ok};
use crate::Client;
use reqwest::blocking::Client as Http;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("blastfurnace.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Studio".into(),
            open_registration: true,
            public_url: "https://bf.example".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().to_path_buf()),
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

/// Aiko runs the server; Ken is a member.
fn two(url: &str, dir: &tempfile::TempDir) -> (Client, Client) {
    let (aiko, ken) = (client(dir, "aiko"), client(dir, "ken"));
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": PW}),
        );
    }
    (aiko, ken)
}

fn setting(c: &Client, key: &str) -> Value {
    let all = ok(c, json!({"action": "admin_settings"}));
    all["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == key)
        .cloned()
        .unwrap_or_else(|| panic!("no setting {key}"))
}

#[test]
fn settings_go_back_to_their_defaults() {
    let (url, _srv, dir) = start();
    let (aiko, ken) = two(&url, &dir);
    // Every setting says its default.
    let all = ok(&aiko, json!({"action": "admin_settings"}));
    for f in all["settings"].as_array().unwrap() {
        assert!(f.get("default").is_some(), "{f}");
    }
    let d = setting(&aiko, "digest_hour");
    assert_eq!(
        (d["value"].clone(), d["default"].clone()),
        (json!(9), json!(9))
    );
    assert_eq!(setting(&aiko, "update_check")["value"], false);

    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"digest_hour": 3, "file_limit_mb": 50, "anchor_every_minutes": 15}}),
    );
    assert_eq!(setting(&aiko, "digest_hour")["value"], 3);
    // Not for members.
    err(
        &ken,
        json!({"action": "settings_restore", "keys": ["digest_hour"]}),
    );
    let r = ok(
        &aiko,
        json!({"action": "settings_restore", "keys": ["digest_hour", "file_limit_mb", "anchor_every_minutes"]}),
    );
    assert_eq!(r["restart_needed"], false);
    assert_eq!(setting(&aiko, "digest_hour")["value"], 9);
    assert_eq!(setting(&aiko, "file_limit_mb")["value"], 25);
    assert_eq!(setting(&aiko, "anchor_every_minutes")["value"], 60);
    // A setting that waits for a restart says so.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"bonjour": false}}),
    );
    let r = ok(
        &aiko,
        json!({"action": "settings_restore", "keys": ["bonjour"]}),
    );
    assert_eq!(r["restart_needed"], true);
    let e = err(
        &aiko,
        json!({"action": "settings_restore", "keys": ["no_such_thing"]}),
    );
    assert!(e["error"].as_str().unwrap().contains("no setting"), "{e}");
    // The audit log has each one.
    let audit = ok(&aiko, json!({"action": "admin_audit"}));
    assert!(audit.to_string().contains("setting_restored"), "{audit}");
}

#[test]
fn a_default_that_cuts_you_off_asks_first() {
    let (url, _srv, dir) = start();
    let (aiko, _ken) = two(&url, &dir);
    // The address this admin reaches the server at.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"public_url": url}}),
    );
    let e = err(
        &aiko,
        json!({"action": "settings_restore", "keys": ["public_url"]}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("confirm_needed"),
        "{e}"
    );
    assert_eq!(setting(&aiko, "public_url")["value"], json!(url));
    let r = ok(
        &aiko,
        json!({"action": "settings_restore", "keys": ["public_url"], "confirm": true}),
    );
    assert!(
        r["warnings"][0]["why"]
            .as_str()
            .unwrap()
            .contains("You reached the server"),
        "{r}"
    );
    assert_eq!(r["restart_needed"], true);
}

#[test]
fn restart_only_where_something_starts_it_again() {
    let (url, _srv, dir) = start();
    let (aiko, ken) = two(&url, &dir);
    let u = ok(&aiko, json!({"action": "server_upkeep"}));
    assert_eq!(u["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(u["update"]["newer"], false);
    assert_eq!(u["update"]["automatic"], false);
    err(&ken, json!({"action": "server_upkeep"}));
    // Nothing supervises a test server, so it isn't stopped.
    assert_eq!(u["restart"]["possible"], false, "{u}");
    let e = err(&aiko, json!({"action": "server_restart", "confirm": true}));
    assert!(
        e["error"].as_str().unwrap().contains("wasn't stopped"),
        "{e}"
    );
    err(&ken, json!({"action": "server_restart", "confirm": true}));
    // An admin key can't restart: it's done in person.
    let key = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "robot"}),
    );
    let r = Http::new()
        .post(format!("{url}/v1/admin/restart"))
        .bearer_auth(key["key"].as_str().unwrap())
        .json(&json!({"confirm": true}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    // The server still answers.
    ok(&aiko, json!({"action": "server_upkeep"}));
}

#[test]
fn a_late_signed_out_answer_keeps_the_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir, "mei");
    let sess = |token: &str| {
        json!({"server": "https://bf.example", "token": token, "account": "a_1", "handle": "mei",
               "name": "Mei", "device": "d_1"})
        .to_string()
    };
    // Signed out and in again: the new session is stored.
    c.with_store(|s| s.meta_set("session", &sess("new")))
        .unwrap();
    // The answer to a request made with the old one comes late.
    let late = c.on_signed_out("old", Err(anyhow::anyhow!("signed_out: session ended")));
    assert!(late.is_err());
    assert_eq!(c.session().unwrap().unwrap().token, "new");
    // The new one, when it ends, is forgotten.
    let _ = c.on_signed_out("new", Err(anyhow::anyhow!("signed_out: session ended")));
    assert!(c.session().unwrap().is_none());
}
