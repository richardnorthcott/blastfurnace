// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Who gets into a server and who learns of it: open sign-up, switched
//! while it runs, and hidden servers (feature `server.hidden`).

use crate::tests::{client, err, http, http_get, note_setup, ok};
use crate::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";

/// A server that knows its own address, by invite as a new one is.
fn start(name: &str, peers: Vec<String>) -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let srv = blastfurnace_server::Server::new(
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap(),
        blastfurnace_server::Config {
            name: name.into(),
            open_registration: false,
            public_url: url.clone(),
            memory_vault: None,
            library_vault: None,
            dht_peers: peers,
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    note_setup(&srv, &url);
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (url, dir)
}

fn register(url: &str, handle: &str) -> Value {
    json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW})
}

fn set(c: &Client, key: &str, v: Value) {
    let r = ok(
        c,
        json!({"action": "set_admin_settings", "values": {key: v}}),
    );
    assert_eq!(r["restart_needed"], false, "{key} applies at once");
}

fn setting(c: &Client, key: &str) -> Value {
    ok(c, json!({"action": "admin_settings"}))["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == key)
        .cloned()
        .unwrap()
}

fn hello(url: &str) -> Value {
    http_get(format!("{url}/.well-known/blastfurnace"))
        .unwrap()
        .json()
        .unwrap()
}

fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !cond() {
        assert!(Instant::now() < end, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn anyone_may_join_only_while_an_admin_says_so() {
    let (url, _sd) = start("Kiln", vec![]);
    let dir = tempfile::tempdir().unwrap();
    let boss = client(&dir, "boss");
    ok(&boss, register(&url, "boss"));

    // By default nobody joins without an invite.
    assert_eq!(setting(&boss, "registration")["value"], "invite");
    assert_eq!(setting(&boss, "registration")["default"], "invite");
    let e = err(&client(&dir, "early"), register(&url, "early"));
    assert_eq!(e["code"], "forbidden", "{e}");

    // The admin is told what it opens, by name.
    let why = || setting(&boss, "registration")["confirm"]["open"].to_string();
    assert!(why().contains("only for invited people"), "{}", why());
    for (name, kind) in [("Lobby", "open"), ("Payroll", "closed")] {
        ok(
            &boss,
            json!({"action": "create_space", "name": name, "kind": kind}),
        );
    }
    assert!(why().contains("Lobby") && !why().contains("Payroll"));

    // On: at once, without a restart, and as an ordinary member.
    set(&boss, "registration", json!("open"));
    let h = hello(&url);
    assert_eq!(h["registration"], "open");
    assert_eq!(h["features"]["open_registration"], 1);
    let ann = client(&dir, "ann");
    assert_eq!(ok(&ann, register(&url, "ann"))["admin"], false);
    let open = ok(&ann, json!({"action": "joinable"}));
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");
    ok(&ann, json!({"action": "join", "space": open[0]["id"]}));
    // Only admins change it.
    err(
        &ann,
        json!({"action": "set_admin_settings", "values": {"registration": "invite"}}),
    );

    // Off again, by restoring the default: who joined stays.
    ok(
        &boss,
        json!({"action": "settings_restore", "keys": ["registration"]}),
    );
    let h = hello(&url);
    assert_eq!(h["registration"], "invite");
    assert!(h["features"]["open_registration"].is_null(), "{h}");
    err(&client(&dir, "late"), register(&url, "late"));
    ok(&ann, json!({"action": "sync"}));
}

/// The record another node gives out for a company, by its id.
fn record(node: &str, id: &str) -> Value {
    let r: Value = http()
        .post(format!("{node}/v1/dht"))
        .json(&json!({"op": "find_value", "target": id}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    r["record"].clone()
}

#[test]
fn a_hidden_server_is_named_nowhere_until_it_shows_itself() {
    let (other, _od) = start("Other", vec![]);
    let (url, _sd) = start("Secret Forge", vec![other.clone()]);
    let dir = tempfile::tempdir().unwrap();
    let boss = client(&dir, "boss");
    ok(&boss, register(&url, "boss"));
    let id = hello_id(&url);
    let at = |v: &Value| v["endpoints"][0].as_str().unwrap_or("").to_string();

    // A community anyone may find on the server.
    let space = ok(
        &boss,
        json!({"action": "create_space", "name": "Potters", "kind": "open"}),
    )["space"]
        .clone();
    ok(
        &boss,
        json!({"action": "community_enable", "space": space, "listed": true}),
    );
    let public = || -> Value {
        http_get(format!("{url}/v1/public/communities"))
            .unwrap()
            .json()
            .unwrap()
    };
    let listed = |v: &Value| v["communities"].as_array().unwrap().len();
    assert_eq!(listed(&public()), 1);

    // By default it is found through the discovery table.
    assert_eq!(setting(&boss, "hidden")["value"], false);
    until("the record at the other server", || {
        at(&record(&other, &id)) == url
    });

    set(&boss, "hidden", json!(true));
    // The other server holds its address no more, neither as a record nor
    // as a node it names to others.
    until("the record to be taken back", || {
        at(&record(&other, &id)) != url
    });
    until("the node to be forgotten", || {
        let r = http()
            .post(format!("{other}/v1/dht"))
            .json(&json!({"op": "find_node", "target": id}))
            .send()
            .unwrap()
            .text()
            .unwrap();
        !r.contains(&url)
    });
    // It doesn't answer as a node.
    let r = http()
        .post(format!("{url}/v1/dht"))
        .json(&json!({"op": "ping"}))
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 404);
    // Its lists are for its own people.
    assert_eq!(listed(&public()), 0);
    for kind in ["communities", "apps"] {
        let v: Value = http_get(format!("{url}/v1/public/directory?kind={kind}"))
            .unwrap()
            .json()
            .unwrap();
        assert_eq!((&v[kind], &v["servers"]), (&json!([]), &json!([])));
    }
    let own = ok(&boss, json!({"action": "communities"}));
    assert_eq!(listed(&own), 1, "{own}");
    let r = http_get(format!("{url}/")).unwrap();
    assert!(r.headers()["x-robots-tag"]
        .to_str()
        .unwrap()
        .contains("noindex"));

    // Whoever has the address and an invite gets in as before.
    let code = ok(&boss, json!({"action": "invite"}))["code"].clone();
    let ken = client(&dir, "ken");
    let mut req = register(&url, "ken");
    req["invite"] = code;
    ok(&ken, req);

    // Shown again: found again.
    set(&boss, "hidden", json!(false));
    until("the record to be back", || at(&record(&other, &id)) == url);
    assert_eq!(listed(&public()), 1);
    assert!(http_get(format!("{url}/"))
        .unwrap()
        .headers()
        .get("x-robots-tag")
        .is_none());
}

fn hello_id(url: &str) -> String {
    let v: Value = http_get(format!("{url}/v1/company"))
        .unwrap()
        .json()
        .unwrap();
    v["id"].as_str().unwrap().to_string()
}
