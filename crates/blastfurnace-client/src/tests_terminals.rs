// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: a terminal on one of your own machines (`terminals`), from
//! another device, through the server's relay, with a real shell.

use crate::tests::{client, err, ok, start_server};
use base64::Engine;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";

/// Reads a terminal until `want` shows (or it ends, with `want` empty).
fn read_until(c: &crate::Client, id: &str, want: &str) -> (String, Value) {
    let mut after = 0u64;
    let mut seen = String::new();
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let r = ok(
            c,
            json!({"action": "terminal_read", "terminal": id, "after": after, "wait": 2}),
        );
        let d = base64::engine::general_purpose::STANDARD
            .decode(r["data"].as_str().unwrap())
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(&d));
        after = r["next"].as_u64().unwrap();
        if (!want.is_empty() && seen.contains(want)) || (want.is_empty() && r["running"] == false) {
            return (seen, r);
        }
        assert!(Instant::now() < until, "waited for {want:?}; saw {seen:?}");
    }
}

#[test]
fn terminals_open_on_your_own_machine_after_it_allows_you() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let app = client(&dir, "aiko");
    ok(
        &app,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    ok(
        &app,
        json!({"action": "create_space", "name": "Home", "kind": "closed"}),
    );
    // The machine: the same account on another device, serving terminals.
    let (tx, rx) = std::sync::mpsc::channel();
    let u = url.clone();
    std::thread::spawn(move || {
        let wdir = tempfile::tempdir().unwrap();
        let w = client(&wdir, "aiko-mac");
        ok(
            &w,
            json!({"action": "sign_in", "server": u, "handle": "aiko", "password": PW}),
        );
        ok(&w, json!({"action": "sync"}));
        let me = ok(
            &w,
            json!({"action": "offer_node", "name": "Aiko's Mac", "runners": [], "accepting": false,
                   "terminals": crate::terminal::offer(true)}),
        );
        tx.send((
            me["node"].as_str().unwrap().to_string(),
            wdir.path().join("aiko-mac"),
        ))
        .unwrap();
        let _keep = &wdir;
        crate::terminal::serve(&w).unwrap();
    });
    let (node, wpath) = rx.recv().unwrap();
    // The machine's library, for allowing at the machine (as its owner would
    // in another window there).
    let at_machine = || crate::Client::open(&wpath, &[3u8; 32]).unwrap();
    ok(&app, json!({"action": "sync"}));
    let nodes = ok(&app, json!({"action": "nodes"}));
    let n = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["device"] == node.as_str())
        .unwrap()
        .clone();
    assert_eq!(n["terminals"], json!({"on": true}));
    std::thread::sleep(Duration::from_millis(300));

    // First time from this device: a code to check at the machine.
    let first = ok(
        &app,
        json!({"action": "terminal_open", "node": node, "cols": 100, "rows": 30}),
    );
    assert_eq!(first["state"], "needs_approval", "{first}");
    let code = first["code"].as_str().unwrap().to_string();
    let m = at_machine();
    err(&m, json!({"action": "terminal_allow", "code": "00000000"}));
    ok(&m, json!({"action": "terminal_allow", "code": code}));
    assert_eq!(
        ok(&m, json!({"action": "terminal_devices"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(m);

    let t = ok(
        &app,
        json!({"action": "terminal_open", "node": node, "cols": 100, "rows": 30}),
    );
    assert_eq!(t["state"], "open", "{t}");
    assert_eq!(t["isolated"], false);
    let id = t["id"].as_str().unwrap().to_string();
    ok(
        &app,
        json!({"action": "terminal_write", "terminal": id, "text": "echo hello-$((40+2))\n"}),
    );
    read_until(&app, &id, "hello-42");
    ok(
        &app,
        json!({"action": "terminal_resize", "terminal": id, "cols": 120, "rows": 40}),
    );
    std::thread::sleep(Duration::from_millis(500));
    ok(
        &app,
        json!({"action": "terminal_write", "terminal": id, "text": "stty size\n"}),
    );
    read_until(&app, &id, "40 120");
    let list = ok(&app, json!({"action": "terminals", "node": node}));
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["running"], true);

    // Someone else can't open one there, or read this one.
    let kdir = tempfile::tempdir().unwrap();
    let ken = client(&kdir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": PW}),
    );
    let e = err(&ken, json!({"action": "terminal_open", "node": node}));
    assert!(e.to_string().contains("your own machines"), "{e}");
    err(&ken, json!({"action": "terminal_read", "terminal": id}));
    err(
        &ken,
        json!({"action": "terminal_write", "terminal": id, "text": "x"}),
    );

    // Closing ends the shell; the end is reported.
    ok(&app, json!({"action": "terminal_close", "terminal": id}));
    let (_, end) = read_until(&app, &id, "");
    assert_eq!(end["running"], false);
    err(
        &app,
        json!({"action": "terminal_write", "terminal": id, "text": "x"}),
    );

    // Taken back at the machine: a code again.
    let m = at_machine();
    let dev = app.require_session().unwrap().device;
    ok(&m, json!({"action": "terminal_revoke", "device": dev}));
    drop(m);
    let again = ok(&app, json!({"action": "terminal_open", "node": node}));
    assert_eq!(again["state"], "needs_approval");
}
