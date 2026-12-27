// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Federation over carriers end to end (spec §18): two real servers that
//! can't reach each other's address. A switch in this process stands in for
//! Reticulum's network, and sees what a network would. With
//! `RETICULUM_PYTHON=path`, a Python that has Reticulum, the real carrier
//! takes the messages instead, over TCP on this machine.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use blastfurnace_client::Client;
use blastfurnace_proto::hub::relay_keypair;
use blastfurnace_proto::mesh::{self as wire, Card};
use blastfurnace_proto::{now_ms, DeviceKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Somewhere nothing listens: a server "behind NAT".
const UNREACHABLE: &str = "http://127.0.0.1:1";

struct Node {
    url: String,
    rt: Option<tokio::runtime::Runtime>,
    srv: Option<blastfurnace_server::Shared>,
}

impl Node {
    fn start(dir: &Path, name: &str) -> Self {
        let store = blastfurnace_engine::Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
        let srv = blastfurnace_server::Server::new(
            store,
            blastfurnace_server::Config {
                name: name.into(),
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
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        note_setup(&srv, &format!("http://127.0.0.1:{port}"));
        let s2 = srv.clone();
        rt.spawn(async move {
            let _ = blastfurnace_server::serve(s2, listener, None).await;
        });
        Node {
            url: format!("http://127.0.0.1:{port}"),
            rt: Some(rt),
            srv: Some(srv),
        }
    }

    fn stop(&mut self) {
        self.srv = None;
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

fn client(dir: &Path, name: &str) -> Client {
    Client::open(&dir.join(name), &[3u8; 32]).unwrap()
}

/// The setup tokens of the servers this test starts, by URL: the first
/// registration on each uses it and becomes the server admin
/// (`blastfurnace_server::setup`).
fn setup_tokens() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

fn note_setup(srv: &blastfurnace_server::Shared, url: &str) {
    let t = srv
        .with_store(|s| blastfurnace_server::setup::issue_at(s, blastfurnace_proto::now_ms()))
        .unwrap();
    setup_tokens().lock().unwrap().insert(url.to_string(), t);
}

fn call(c: &Client, mut req: Value) -> Value {
    if req["action"] == "register" && req.get("setup_token").is_none() {
        let url = req["server"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        if let Some(t) = setup_tokens().lock().unwrap().get(&url) {
            req["setup_token"] = Value::from(t.as_str());
        }
    }
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

fn err(c: &Client, req: Value) -> String {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], false, "{req} -> {out}");
    format!(
        "{}: {}",
        out["code"].as_str().unwrap_or(""),
        out["error"].as_str().unwrap_or("")
    )
}

fn titles(c: &Client, space: &str) -> Vec<String> {
    let f = call(c, json!({"action": "feed", "space": space, "limit": 100}));
    f["result"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| p["title"].as_str().unwrap_or("").to_string())
        .collect()
}

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    // Reticulum takes a while over the proof of work for a new address.
    let real = std::env::var_os("RETICULUM_PYTHON").is_some();
    let deadline = Instant::now() + Duration::from_secs(if real { 240 } else { 40 });
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

fn has(c: &Client, space: &str, title: &str) -> bool {
    let _ = call(c, json!({"action": "sync"}));
    titles(c, space).iter().any(|t| t == title)
}

/// Who sent a message, and the message.
type Seen = (String, Vec<u8>);

/// The network: passes sealed messages between the servers connected to it,
/// and keeps them.
#[derive(Clone, Default)]
struct Switch {
    ends: Arc<Mutex<HashMap<String, TcpStream>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Switch {
    fn start() -> (Switch, String) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let sw = Switch::default();
        let s2 = sw.clone();
        std::thread::spawn(move || {
            for c in l.incoming().map_while(Result::ok) {
                let sw = s2.clone();
                std::thread::spawn(move || sw.serve(c));
            }
        });
        (sw, at)
    }

    fn serve(&self, mut c: TcpStream) {
        let mut me = String::new();
        for l in BufReader::new(c.try_clone().unwrap())
            .lines()
            .map_while(Result::ok)
        {
            let v: Value = serde_json::from_str(&l).unwrap();
            if v["do"] == "start" {
                // The first start asks for a new identity.
                let old = v["keep"].as_str().unwrap();
                let new = hex::encode(blastfurnace_proto::now_ms().to_be_bytes()).repeat(8);
                let secret = if old.is_empty() { &new } else { old };
                assert_eq!(secret.len(), 128);
                me = hex::encode(&Sha256::digest(secret)[..16]);
                self.ends
                    .lock()
                    .unwrap()
                    .insert(me.clone(), c.try_clone().unwrap());
                let ready =
                    json!({"is": "ready", "v": 1, "address": me, "lib": "switch", "keep": secret});
                writeln!(c, "{ready}").unwrap();
                continue;
            }
            let to = v["to"].as_str().unwrap();
            let data = B64.decode(v["data"].as_str().unwrap()).unwrap();
            let ok = self.deliver(to, &data);
            self.seen.lock().unwrap().push((me.clone(), data));
            let is = if ok { "sent" } else { "failed" };
            let _ = writeln!(c, "{}", json!({"is": is, "id": v["id"], "why": "no path"}));
        }
        self.ends.lock().unwrap().remove(&me);
    }

    fn deliver(&self, to: &str, data: &[u8]) -> bool {
        let mut ends = self.ends.lock().unwrap();
        let line = json!({"is": "got", "data": B64.encode(data)});
        ends.get_mut(to)
            .is_some_and(|c| writeln!(c, "{line}").is_ok())
    }

    /// Break a server's connection; its carrier "ends" and is started again.
    fn cut(&self, address: &str) {
        if let Some(c) = self.ends.lock().unwrap().remove(address) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

/// The carriers in this repository.
fn ours() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations/carriers")
}

/// Install a carrier in a folder of the test's.
fn install(folder: &Path, name: &str, manifest: Value) {
    let d = folder.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("carrier.json"), manifest.to_string()).unwrap();
    let program = ours().join("example/example.py");
    std::fs::copy(program, d.join("example.py")).unwrap();
}

/// How a carrier stands.
fn carrier(c: &Client, name: &str) -> Value {
    let st = ok(c, json!({"action": "carriers"}));
    let all = st["carriers"].as_array().unwrap();
    let one = all.iter().find(|x| x["carrier"] == name);
    one.cloned().unwrap_or_default()
}

fn running(c: &Client, name: &str) -> bool {
    carrier(c, name)["running"] == true
}

/// Where carriers are looked for is one for the whole process.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// What the server says when Reticulum isn't there or its version doesn't
/// fit, and that it starts once that is put right. The Pythons are real ones
/// that are told of a Reticulum of some version.
#[cfg(unix)]
fn what_is_installed(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let python = [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/opt/homebrew/bin/python3",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file());
    let Some(python) = python else {
        println!("python3 isn't installed: not tested without Reticulum");
        return;
    };
    let fake = dir.join("python3");
    let set = |version: Option<&str>| {
        let site = dir.join("site");
        let _ = std::fs::remove_dir_all(&site);
        if let Some(v) = version {
            let d = site.join(format!("rns-{v}.dist-info"));
            std::fs::create_dir_all(&d).unwrap();
            let about = format!("Metadata-Version: 2.1\nName: rns\nVersion: {v}\n");
            std::fs::write(d.join("METADATA"), about).unwrap();
        }
        let site = site.display();
        let run = format!("#!/bin/sh\nPYTHONPATH='{site}' exec {python} -S \"$@\"\n");
        std::fs::write(&fake, run).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    std::env::set_var("BLASTFURNACE_PYTHON", &fake);
    let nowhere = dir.join("nowhere");
    for (folder, version, state, says) in [
        (nowhere, None, "not_installed", "BLASTFURNACE_CARRIERS"),
        (ours(), None, "missing", "pip install rns"),
        (ours(), Some("0.9.4"), "old", "--upgrade rns"),
        (ours(), Some("1.6.0"), "old", "1.6.1 or later"),
        (
            ours(),
            Some("2.0.0"),
            "new",
            "newer than this carrier knows",
        ),
        // Said to be there, but it can't be loaded.
        (ours(), Some("1.6.2"), "ready", "No module named"),
    ] {
        set(version);
        std::env::set_var("BLASTFURNACE_CARRIERS", &folder);
        let d = tempfile::tempdir().unwrap();
        let mut node = Node::start(d.path(), "Gamma");
        let c = client(d.path(), "gamma");
        ok(
            &c,
            json!({"action": "register", "server": node.url, "handle": "gamma", "name": "G", "password": "correct horse battery"}),
        );
        ok(
            &c,
            json!({"action": "federation_settings", "enabled": true, "domain": "gamma.test", "url": UNREACHABLE}),
        );
        // It says so before it is turned on, too.
        let st = carrier(&c, "reticulum");
        if state == "not_installed" {
            assert_eq!(st, Value::Null);
        } else {
            assert_eq!(st["state"], state, "{st}");
            assert_eq!(st["enabled"], false, "{st}");
            assert_eq!(st["version"], json!(version), "{st}");
        }
        ok(
            &c,
            json!({"action": "carrier_settings", "carrier": "reticulum", "enabled": true, "options": {"listen": ["127.0.0.1:1"]}}),
        );
        let mut st = Value::Null;
        wait("the reason", || {
            st = carrier(&c, "reticulum");
            st["last_error"].is_string()
        });
        assert_eq!(st["running"], false);
        assert_eq!(st["state"], state, "{st}");
        let e = st["last_error"].as_str().unwrap();
        assert!(e.contains(says), "{st}");
        node.stop();
    }
    std::env::set_var("BLASTFURNACE_PYTHON", "/nowhere/python3");
    std::env::set_var("BLASTFURNACE_CARRIERS", ours());
    let d = tempfile::tempdir().unwrap();
    let mut node = Node::start(d.path(), "Gamma");
    let c = client(d.path(), "gamma");
    ok(
        &c,
        json!({"action": "register", "server": node.url, "handle": "gamma", "name": "G", "password": "correct horse battery"}),
    );
    let st = carrier(&c, "reticulum");
    assert_eq!(st["state"], "no_python", "{st}");
    node.stop();
    std::env::remove_var("BLASTFURNACE_PYTHON");
}

#[test]
fn servers_meet_over_reticulum() {
    let _alone = alone();
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let real = std::env::var_os("RETICULUM_PYTHON");
    let (switch, at) = Switch::start();
    #[cfg(unix)]
    what_is_installed(dc.path());
    match &real {
        Some(p) => {
            std::env::set_var("BLASTFURNACE_CARRIERS", ours());
            std::env::set_var("BLASTFURNACE_PYTHON", p);
        }
        None => {
            let run = format!("tcp:{at}");
            install(
                &dc.path().join("carriers"),
                "reticulum",
                json!({"carrier": "reticulum", "title": "Reticulum", "interface": 1, "run": run}),
            );
            std::env::set_var("BLASTFURNACE_CARRIERS", dc.path().join("carriers"));
        }
    }
    let mut alpha = Node::start(da.path(), "Alpha Inc.");
    let mut beta = Node::start(db.path(), "Beta Corp");
    let (aiko, ken, mia) = (
        client(dc.path(), "aiko"),
        client(dc.path(), "ken"),
        client(dc.path(), "mia"),
    );
    for (c, url, handle) in [
        (&aiko, &alpha.url, "aiko"),
        (&ken, &beta.url, "ken"),
        (&mia, &alpha.url, "mia"),
    ] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": "correct horse battery"}),
        );
        // The setup token was for the first of each server.
        setup_tokens().lock().unwrap().remove(url);
    }

    // Off by default, and only for server admins.
    let st = carrier(&aiko, "reticulum");
    assert_eq!(st["enabled"], false, "{st}");
    assert_eq!(st["running"], false);
    assert_eq!(st["address"], Value::Null);
    for req in [
        json!({"action": "carriers"}),
        json!({"action": "carrier_settings", "carrier": "reticulum", "enabled": true}),
        json!({"action": "carrier_card"}),
        json!({"action": "carrier_peer", "card": {}}),
    ] {
        let e = err(&mia, req);
        assert!(e.contains("server admins only"), "{e}");
    }
    let e = err(&aiko, json!({"action": "carrier_card"}));
    assert!(e.contains("no carrier that receives is running"), "{e}");

    // It needs federation, somewhere to connect, and sane addresses.
    let port = free_port();
    let here = format!("127.0.0.1:{port}");
    let on = json!({"action": "carrier_settings", "carrier": "reticulum", "enabled": true, "options": {"listen": [here]}});
    let e = err(&aiko, on.clone());
    assert!(e.contains("federation on first"), "{e}");
    for (c, domain) in [(&aiko, "alpha.test"), (&ken, "beta.test")] {
        ok(
            c,
            json!({"action": "federation_settings", "enabled": true, "domain": domain, "url": UNREACHABLE}),
        );
    }
    for (name, options) in [
        ("../reticulum", json!({})),
        ("Reticulum", json!({})),
        ("reticulum", json!(["listen"])),
        ("reticulum", json!({"note": "x".repeat(9000)})),
    ] {
        err(
            &aiko,
            json!({"action": "carrier_settings", "carrier": name, "options": options}),
        );
    }
    let wk = |n: &Node| -> Value {
        reqwest::blocking::get(format!("{}/.well-known/blastfurnace", n.url))
            .unwrap()
            .json()
            .unwrap()
    };
    assert!(wk(&alpha)["federation"]["key"].is_string());
    assert_eq!(wk(&alpha)["federation"]["carriers"], Value::Null);

    ok(&aiko, on);
    ok(
        &ken,
        json!({"action": "carrier_settings", "carrier": "reticulum", "enabled": true, "options": {"connect": [here]}}),
    );
    wait("both carriers", || {
        running(&aiko, "reticulum") && running(&ken, "reticulum")
    });
    // Published for servers that can still reach this one.
    let card: Card = serde_json::from_value(wk(&alpha)["federation"]["carriers"].clone()).unwrap();
    card.verify().unwrap();

    // The servers never met. Without Beta's card Alpha can't find it.
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Off the grid", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let invite = json!({"action": "federation_invite", "space": space, "domain": "beta.test"});
    let e = err(&aiko, invite.clone());
    assert!(e.contains("not found"), "{e}");

    // The admins swap cards. One that was changed on the way is refused.
    let a = ok(&aiko, json!({"action": "carrier_card"}));
    let b = ok(&ken, json!({"action": "carrier_card"}));
    let mut bad = b["card"].clone();
    bad["addresses"] = a["card"]["addresses"].clone();
    let e = err(&aiko, json!({"action": "carrier_peer", "card": bad}));
    assert!(e.contains("isn't signed"), "{e}");
    let e = err(&aiko, json!({"action": "carrier_peer", "card": a["card"]}));
    assert!(e.contains("own card"), "{e}");
    let p = ok(&aiko, json!({"action": "carrier_peer", "card": b["card"]}));
    assert_eq!(p["fingerprint"], b["fingerprint"]);
    assert_eq!(p["domain"], "beta.test");
    // Pasted as text, too.
    let text = a["card"].to_string();
    ok(&ken, json!({"action": "carrier_peer", "card": text}));
    // Someone else's key for a domain already pinned is refused.
    let mut other: Card = serde_json::from_value(b["card"].clone()).unwrap();
    other = other.sign(&DeviceKey::generate());
    let e = err(&aiko, json!({"action": "carrier_peer", "card": other}));
    assert!(e.contains("pinned key"), "{e}");

    // Invite, accept, backfill and posts, all over Reticulum.
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Before the link"}),
    );
    // The first may be too early for the real network.
    let mut inv = call(&aiko, invite.clone());
    wait("the way to Beta", || {
        if inv["ok"] != true {
            inv = call(&aiko, invite.clone());
        }
        inv["ok"] == true || real.is_none()
    });
    assert_eq!(inv["ok"], true, "{inv}");
    let inv = &inv["result"];
    let reqs = ok(&ken, json!({"action": "federation_requests"}));
    assert_eq!(reqs["requests"][0]["id"], inv["link"], "{reqs}");
    assert_eq!(reqs["requests"][0]["code"], inv["code"]);
    let acc = ok(
        &ken,
        json!({"action": "federation_accept", "request": inv["link"]}),
    );
    assert_eq!(acc["state"], "active", "{acc}");
    wait("the backfill at Beta", || {
        has(&ken, &space, "Before the link")
    });
    let sent = |c: &Client| {
        ok(c, json!({"action": "carriers"}))["counts"]["bytes_sent"]
            .as_u64()
            .unwrap()
    };
    let before = sent(&aiko);
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Hello from Alpha"}),
    );
    wait("Aiko's post at Beta", || {
        has(&ken, &space, "Hello from Alpha")
    });
    println!(
        "bytes from Alpha for a post to Beta: {}",
        sent(&aiko) - before
    );
    let before = sent(&ken);
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Hello from Beta"}),
    );
    wait("Ken's post at Alpha", || {
        has(&aiko, &space, "Hello from Beta")
    });
    println!(
        "bytes from Beta for a post to Alpha: {}",
        sent(&ken) - before
    );
    for c in [&aiko, &ken] {
        let l = ok(c, json!({"action": "federation_links", "space": space}));
        assert_eq!(l["links"][0]["via_carrier"], "reticulum", "{l}");
        assert_eq!(l["links"][0]["via_hub"], false, "{l}");
    }

    // A file waits for a direct connection; the text after it doesn't wait.
    let file = dc.path().join("plan.txt");
    std::fs::write(&file, "the plan").unwrap();
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "With a file", "files": [file]}),
    );
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "After the file"}),
    );
    wait("the post after the file", || {
        has(&aiko, &space, "After the file")
    });
    assert!(has(&aiko, &space, "With a file"));
    let l = ok(&ken, json!({"action": "federation_links", "space": space}));
    assert!(l["links"][0]["queued"].as_i64().unwrap() > 0, "{l}");

    if real.is_none() {
        // The network sees no words, names or addresses.
        let seen = switch.seen.lock().unwrap().clone();
        assert!(seen.len() > 6);
        for (_, m) in &seen {
            let t = String::from_utf8_lossy(m);
            for word in ["Hello", "alpha.test", "beta.test", "federation", &space] {
                assert!(!t.contains(word), "{word}");
            }
        }

        // What it recorded and plays again changes nothing, nor does what it
        // makes up: a hello from a server it isn't, and rubbish.
        let to_beta = b["card"]["addresses"]["reticulum"].as_str().unwrap();
        ok(&ken, json!({"action": "sync"}));
        let mut posts = titles(&ken, &space);
        for (_, m) in &seen {
            switch.deliver(to_beta, m);
        }
        let fake = DeviceKey::generate();
        let rk = b["card"]["relay_key"].as_str().unwrap();
        for from in ["alpha.test", "stranger.test"] {
            let (_, h) = wire::hello(&fake, from, "beta.test", rk, now_ms()).unwrap();
            switch.deliver(to_beta, &h);
        }
        let (_, stray) = relay_keypair();
        for junk in [&b""[..], b"\x01", b"\x02abc", &[3; 60], stray.as_bytes()] {
            switch.deliver(to_beta, junk);
        }
        std::thread::sleep(Duration::from_secs(1));
        let n = switch.seen.lock().unwrap().len();
        ok(
            &aiko,
            json!({"action": "post", "space": space, "title": "Still fine"}),
        );
        wait("a post after the rubbish", || {
            has(&ken, &space, "Still fine")
        });
        posts.push("Still fine".into());
        posts.sort();
        let mut now = titles(&ken, &space);
        now.sort();
        assert_eq!(now, posts);
        // No forged hello was welcomed.
        let seen = switch.seen.lock().unwrap();
        assert!(seen[n..].iter().all(|(_, m)| m[0] == wire::DATA));
        drop(seen);

        // Beta drops off the network and comes back, and so does what was
        // posted meanwhile.
        switch.cut(to_beta);
        ok(
            &ken,
            json!({"action": "post", "space": space, "title": "Written while away"}),
        );
        wait("the post written while away", || {
            has(&aiko, &space, "Written while away")
        });
    }

    // A blocked server gets nothing in.
    ok(
        &aiko,
        json!({"action": "federation_block", "domain": "beta.test"}),
    );
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "From a blocked server"}),
    );
    std::thread::sleep(Duration::from_secs(3));
    assert!(!has(&aiko, &space, "From a blocked server"));

    // Off again: the helper stops, and the card is gone.
    ok(
        &aiko,
        json!({"action": "carrier_settings", "carrier": "reticulum", "enabled": false}),
    );
    wait("the carrier to stop", || !running(&aiko, "reticulum"));
    assert_eq!(wk(&alpha)["federation"]["carriers"], Value::Null);
    alpha.stop();
    beta.stop();
}

/// Several carriers at once: two that go one way only, and one that costs
/// money. The networks are folders, by the example carrier.
#[test]
#[cfg(unix)]
fn several_carriers_and_one_way_networks() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        println!("python3 isn't installed: not tested");
        return;
    }
    let _alone = alone();
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let folder = dc.path().join("carriers");
    for name in ["up", "down", "sat", "tiny", "future"] {
        let interface = if name == "future" { 2 } else { 1 };
        install(
            &folder,
            name,
            json!({"carrier": name, "title": name, "interface": interface, "run": "example.py",
                   "python": {}, "secret_options": ["password"]}),
        );
    }
    std::env::remove_var("BLASTFURNACE_PYTHON");
    std::env::set_var("BLASTFURNACE_CARRIERS", &folder);
    let mut alpha = Node::start(da.path(), "Alpha Inc.");
    let mut beta = Node::start(db.path(), "Beta Corp");
    let (aiko, ken) = (client(dc.path(), "aiko"), client(dc.path(), "ken"));
    for (c, url, handle, domain) in [
        (&aiko, &alpha.url, "aiko", "alpha.test"),
        (&ken, &beta.url, "ken", "beta.test"),
    ] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": "correct horse battery"}),
        );
        ok(
            c,
            json!({"action": "federation_settings", "enabled": true, "domain": domain, "url": UNREACHABLE}),
        );
    }
    let set = |c: &Client, name: &str, limits: Value| {
        let net = dc.path().join("net").join(name);
        ok(
            c,
            json!({"action": "carrier_settings", "carrier": name, "enabled": true,
                   "options": {"folder": net, "limits": limits, "password": "hunter2"}}),
        );
    };
    let swap = || {
        for (c, other) in [(&aiko, &ken), (&ken, &aiko)] {
            let card = ok(other, json!({"action": "carrier_card"}))["card"].clone();
            ok(c, json!({"action": "carrier_peer", "card": card}));
        }
    };

    // Alpha can only send over `up`, and only receive over `down`.
    set(&aiko, "up", json!({"direction": "send"}));
    set(&ken, "up", json!({"direction": "receive"}));
    set(&aiko, "down", json!({"direction": "receive"}));
    set(&ken, "down", json!({"direction": "send"}));
    wait("the one-way carriers", || {
        [&aiko, &ken]
            .iter()
            .all(|c| running(c, "up") && running(c, "down"))
    });
    let card = ok(&aiko, json!({"action": "carrier_card"}))["card"].clone();
    let names: Vec<_> = card["addresses"].as_object().unwrap().keys().collect();
    assert_eq!(names, ["down"]);
    let st = carrier(&aiko, "up");
    assert_eq!(st["limits"]["direction"], "send", "{st}");
    assert_eq!(st["address"], Value::Null, "{st}");
    // What is secret isn't shown again, and stays when others change.
    assert_eq!(st["options"]["password"], json!({"set": true}), "{st}");
    ok(
        &aiko,
        json!({"action": "carrier_settings", "carrier": "up", "options": {"note": "x"}}),
    );
    wait("up to start again", || running(&aiko, "up"));
    let st = carrier(&aiko, "up")["options"].clone();
    assert_eq!(st["password"], json!({"set": true}));
    assert_eq!(st["note"], "x");
    assert!(!st.to_string().contains("hunter2"));
    swap();

    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Off the grid", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let inv = ok(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test"}),
    );
    ok(
        &ken,
        json!({"action": "federation_accept", "request": inv["link"]}),
    );
    let swap_posts = |when: &str| {
        for (c, other, who) in [(&aiko, &ken, "Aiko"), (&ken, &aiko, "Ken")] {
            let title = format!("{when} from {who}");
            ok(c, json!({"action": "post", "space": space, "title": title}));
            wait(&title, || has(other, &space, &title));
        }
    };
    let via = |c: &Client| {
        ok(c, json!({"action": "federation_links", "space": space}))["links"][0]["via_carrier"]
            .clone()
    };
    swap_posts("One way");
    assert_eq!(via(&aiko), "up");
    assert_eq!(via(&ken), "down");

    // One that costs money isn't used while a free one works.
    for c in [&aiko, &ken] {
        set(c, "sat", json!({"cost": "paid", "delay_seconds": 20}));
        wait("sat", || running(c, "sat"));
    }
    swap();
    swap_posts("Free first");
    assert_eq!(via(&aiko), "up");
    let box_of = |c: &Client| {
        let me = carrier(c, "sat")["address"].as_str().unwrap().to_string();
        dc.path().join("net/sat").join(me)
    };
    assert!(box_of(&aiko).is_dir());

    // Nobody is there at the other end of `up`: the next one is tried.
    let elsewhere = dc.path().join("elsewhere");
    ok(
        &aiko,
        json!({"action": "carrier_settings", "carrier": "up", "options": {"folder": elsewhere}}),
    );
    wait("up to start again", || running(&aiko, "up"));
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "By satellite"}),
    );
    wait("the post by satellite", || {
        has(&ken, &space, "By satellite")
    });
    wait("the way to show", || via(&aiko) == "sat");

    // What doesn't fit says why, and the others go on.
    set(&aiko, "tiny", json!({"max": 340}));
    ok(
        &aiko,
        json!({"action": "carrier_settings", "carrier": "future", "enabled": true}),
    );
    for (name, says) in [("tiny", "at most 340 bytes"), ("future", "version 2")] {
        wait(name, || {
            let e = carrier(&aiko, name)["last_error"].clone();
            e.as_str().is_some_and(|e| e.contains(says))
        });
        assert!(!running(&aiko, name));
    }
    assert!(running(&aiko, "sat"));

    // With nobody to be found, soon after a start, it says to wait.
    ok(
        &aiko,
        json!({"action": "carrier_settings", "carrier": "sat", "enabled": false}),
    );
    wait("sat to stop", || !running(&aiko, "sat"));
    let other = ok(
        &aiko,
        json!({"action": "create_space", "name": "Too soon", "kind": "closed"}),
    )["space"]
        .clone();
    // Trying again doesn't pile up failed links.
    for _ in 0..3 {
        let e = err(
            &aiko,
            json!({"action": "federation_invite", "space": other, "domain": "beta.test"}),
        );
        assert!(e.contains("some minutes"), "{e}");
        let l = ok(&aiko, json!({"action": "federation_links", "space": other}));
        assert_eq!(l["links"].as_array().unwrap().len(), 1, "{l}");
        assert_eq!(l["links"][0]["state"], "failed", "{l}");
    }

    alpha.stop();
    beta.stop();
}
