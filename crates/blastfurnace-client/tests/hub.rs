// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The optional hub end to end (spec §16): two real servers and the
//! reference hub fixture on loopback ports in this process. Beta sits
//! "behind NAT": the address it publishes doesn't answer, so Alpha reaches
//! it only through the hub's relay.

mod reference_hub;

use blastfurnace_client::Client;
use blastfurnace_proto::federation::key_id;
use blastfurnace_proto::hub::{self as wire, Relayed};
use blastfurnace_proto::{b64, httpsig, now_ms, DeviceKey};
use reference_hub::Hub;
use serde_json::{json, Value};
use std::path::Path;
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
    let deadline = Instant::now() + Duration::from_secs(40);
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

/// A signed server-to-server POST, as `from` with `key`.
fn s2s(url: &str, path: &str, from: &str, key: &DeviceKey, body: &Value) -> (u16, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let target = format!("{url}{path}");
    let kid = key_id(&key.public());
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = format!(
        "t{}-{}",
        now_ms(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    );
    let h = httpsig::sign(
        key,
        &kid,
        "POST",
        &target,
        from,
        &bytes,
        now_ms() / 1000,
        &nonce,
    );
    let r = reqwest::blocking::Client::new()
        .post(&target)
        .header("content-type", "application/json")
        .header("signature-input", &h.signature_input)
        .header("signature", &h.signature)
        .header("content-digest", &h.content_digest)
        .header("blastfurnace-from", &h.from)
        .body(bytes)
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

#[test]
fn servers_use_an_optional_hub() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let dc = tempfile::tempdir().unwrap();
    let hub = Hub::start();
    let mut alpha = Node::start(da.path(), "Alpha Inc.");
    let mut beta = Node::start(db.path(), "Beta Corp");
    let ua = alpha.url.clone();
    let hub_key = hub.key().to_b64();

    let aiko = client(dc.path(), "aiko");
    let ken = client(dc.path(), "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": ua, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": beta.url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );

    // Alpha is reachable. Beta publishes an address nothing answers at, as
    // a server behind NAT would; it reaches Alpha directly.
    ok(
        &aiko,
        json!({"action": "federation_settings", "enabled": true, "domain": "alpha.test", "url": ua}),
    );
    ok(
        &ken,
        json!({"action": "federation_settings", "enabled": true, "domain": "beta.test", "url": UNREACHABLE,
               "hosts": {"alpha.test": ua}}),
    );

    // Every service is off by default, and nothing talks to a hub.
    let wk: Value = reqwest::blocking::get(format!("{ua}/.well-known/blastfurnace"))
        .unwrap()
        .json()
        .unwrap();
    assert!(wk["features"]["hub"].is_number(), "{wk}");
    let st = ok(&aiko, json!({"action": "hub_status"}));
    assert_eq!(st["url"], "");
    for s in wire::SERVICES {
        assert_eq!(st["services"][s], false, "{st}");
    }
    let e = err(&aiko, json!({"action": "hub_lookup", "name": "Beta"}));
    assert!(e.contains("off"), "{e}");
    let space0 = ok(
        &aiko,
        json!({"action": "create_space", "name": "Plain", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    // Without the hub Alpha can't find Beta at all.
    let e = err(
        &aiko,
        json!({"action": "federation_invite", "space": space0, "domain": "beta.test"}),
    );
    assert!(e.contains("not found"), "{e}");
    assert!(hub.requests().is_empty(), "{:?}", hub.requests());

    // A key that isn't the hub's is refused; without one, the hub's own is
    // pinned and its fingerprint shown to compare.
    let e = err(
        &aiko,
        json!({"action": "hub_settings", "url": hub.url, "key": DeviceKey::generate().public().to_b64()}),
    );
    assert!(e.contains("another key"), "{e}");
    let st = ok(&aiko, json!({"action": "hub_settings", "url": hub.url}));
    assert_eq!(st["fingerprint"], hub.key().fingerprint());
    assert_eq!(st["registered"], false);
    let all = json!({"directory": true, "invites": true, "relay": true, "push": true,
                     "blocklist": true, "reports": true});
    let st = ok(&aiko, json!({"action": "hub_settings", "services": all}));
    assert_eq!(st["registered"], true, "{st}");
    assert_eq!(st["listed"], true);
    let st = ok(
        &ken,
        json!({"action": "hub_settings", "url": hub.url, "key": hub_key,
               "services": {"directory": true, "relay": true, "reports": true}}),
    );
    assert_eq!(st["registered"], true, "{st}");

    // Directory: the profile is signed by Beta's federation key and
    // countersigned by its company key.
    let p = hub.profile("beta.test").unwrap();
    p.verify(now_ms()).unwrap();
    assert_eq!(p.endpoint, format!("{UNREACHABLE}/v1/federation"));
    assert!(p.company().unwrap().starts_with("c_"));
    let found = ok(&aiko, json!({"action": "hub_lookup", "name": "beta"}));
    let r = &found["results"][0];
    assert_eq!(r["domain"], "beta.test", "{found}");
    assert_eq!(r["name"], "Beta Corp");
    assert_eq!(r["url"], UNREACHABLE);
    assert_eq!(r["relay"], true);
    assert_eq!(r["verified"], false);
    let found = ok(
        &ken,
        json!({"action": "hub_lookup", "domain": "alpha.test"}),
    );
    assert_eq!(found["results"][0]["url"], ua.as_str(), "{found}");
    assert!(
        ok(&aiko, json!({"action": "hub_lookup", "name": "Nobody Ltd"}))["results"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // Before signing in, an app can ask a hub it trusts too.
    let fresh = client(dc.path(), "fresh");
    let f = ok(
        &fresh,
        json!({"action": "find_server", "query": "Beta Corp", "hub": {"url": hub.url, "key": hub_key}}),
    );
    let hit = f
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["how"] == "hub")
        .unwrap_or_else(|| panic!("{f}"));
    assert_eq!(hit["url"], UNREACHABLE);

    // The verified badge, after a DNS TXT proof.
    let v = ok(&ken, json!({"action": "hub_verify_domain"}));
    assert_eq!(v["verified"], false);
    assert_eq!(v["record"]["name"], "_blastfurnace-hub.beta.test");
    let e = err(&ken, json!({"action": "hub_verify_domain", "check": true}));
    assert!(e.contains("TXT"), "{e}");
    hub.set_txt(
        v["record"]["name"].as_str().unwrap(),
        v["record"]["value"].as_str().unwrap(),
    );
    let v = ok(&ken, json!({"action": "hub_verify_domain", "check": true}));
    assert_eq!(v["verified"], true, "{v}");
    let found = ok(&aiko, json!({"action": "hub_lookup", "name": "Beta Corp"}));
    assert_eq!(found["results"][0]["verified"], true, "{found}");
    assert_eq!(ok(&ken, json!({"action": "hub_status"}))["verified"], true);

    // Hidden (`server.hidden`), Beta is no longer found by name; shown
    // again, it is.
    for hidden in [true, false] {
        ok(
            &ken,
            json!({"action": "set_admin_settings", "values": {"hidden": hidden}}),
        );
        wait("the hub to follow", || {
            let p = hub.profile("beta.test").unwrap();
            p.listed != hidden && p.record.is_none() == hidden
        });
        let found = ok(&aiko, json!({"action": "hub_lookup", "name": "Beta Corp"}));
        assert_eq!(
            found["results"].as_array().unwrap().is_empty(),
            hidden,
            "{found}"
        );
    }

    // Federation with Beta reachable only through the relay. Ken hosts the
    // space; Alpha finds Beta at the hub, and everything Alpha sends Beta
    // (the accept, pulls, its people's posts) goes through the relay.
    let space = ok(
        &ken,
        json!({"action": "create_space", "name": "Behind NAT", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Before the link"}),
    );
    let inv = ok(
        &ken,
        json!({"action": "federation_invite", "space": space, "domain": "alpha.test"}),
    );
    let link = inv["link"].as_str().unwrap().to_string();
    let reqs = ok(&aiko, json!({"action": "federation_requests"}));
    assert_eq!(reqs["requests"][0]["id"], link.as_str(), "{reqs}");
    assert_eq!(reqs["requests"][0]["code"], inv["code"]);
    let acc = ok(
        &aiko,
        json!({"action": "federation_accept", "request": link}),
    );
    assert_eq!(acc["state"], "active", "{acc}");
    wait("the backfill at Alpha, through the relay", || {
        has(&aiko, &space, "Before the link")
    });
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "From behind NAT"}),
    );
    wait("Beta's push at Alpha", || {
        has(&aiko, &space, "From behind NAT")
    });
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Through the relay"}),
    );
    wait("Aiko's post at Beta", || {
        has(&ken, &space, "Through the relay")
    });
    // Each side's space shows that its traffic goes through the hub.
    let links = ok(&aiko, json!({"action": "federation_links", "space": space}));
    assert_eq!(links["links"][0]["via_hub"], true, "{links}");
    let links = ok(&ken, json!({"action": "federation_links", "space": space}));
    assert_eq!(links["links"][0]["via_hub"], true, "{links}");
    let st = ok(&aiko, json!({"action": "hub_status"}));
    assert!(st["relay"]["sent"].as_i64().unwrap() > 0, "{st}");
    assert_eq!(st["relay"]["peers"][0], "beta.test");

    // The hub can't read what it relays: no words, no ids in the clear.
    let deposited = hub.deposited();
    assert!(!deposited.is_empty());
    for m in &deposited {
        let raw = serde_json::to_string(m).unwrap();
        assert!(!raw.contains("Through the relay"), "{raw}");
        assert!(!raw.contains(&space), "{raw}");
        assert!(!raw.contains("/v1/federation"), "{raw}");
        let ct = blastfurnace_proto::unb64(&m.ct).unwrap();
        assert!(!String::from_utf8_lossy(&ct).contains("relay"));
    }

    // Nor forge: a request sealed to Beta's relay key and claiming to be
    // from Alpha, but signed with the hub's own key, is refused; so are a
    // garbled message and one readdressed from another server's mail.
    let refused = |c: &Client| {
        ok(c, json!({"action": "hub_status"}))["relay"]["refused"]
            .as_i64()
            .unwrap()
    };
    let before = refused(&ken);
    let rk = hub.profile("beta.test").unwrap().relay_key;
    let fake = DeviceKey::generate();
    let body = serde_json::to_vec(&json!({"link": link, "events": []})).unwrap();
    let target = format!("{UNREACHABLE}/v1/federation/events");
    let h = httpsig::sign_tagged(
        &fake,
        &key_id(&fake.public()),
        "POST",
        &target,
        "alpha.test",
        &body,
        now_ms() / 1000,
        "forged-by-the-hub",
        httpsig::RELAY_TAG,
        3600,
    );
    let forged = Relayed::Request {
        method: "POST".into(),
        target,
        signature_input: h.signature_input,
        signature: h.signature,
        content_digest: h.content_digest,
        from: "alpha.test".into(),
        body: b64(&body),
        reply: false,
    };
    let mut m = wire::seal(
        &rk,
        "rm_forged000000000000000001",
        "alpha.test",
        "beta.test",
        &forged,
    )
    .unwrap();
    m.at = now_ms();
    hub.inject(m.clone());
    let mut garbled = m.clone();
    garbled.id = "rm_forged000000000000000002".into();
    garbled.ct = b64(b"not a sealed message at all");
    hub.inject(garbled);
    wait("Beta refusing the forged messages", || {
        refused(&ken) >= before + 2
    });
    let st = ok(&ken, json!({"action": "hub_status"}));
    assert!(
        st["relay"]["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("alpha.test"),
        "{st}"
    );
    assert!(has(&ken, &space, "Through the relay"));

    // Invite broker: a link that finds the invited company's server, or
    // says it has none.
    let mine = ok(
        &aiko,
        json!({"action": "create_space", "name": "Invite me", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let l = ok(
        &aiko,
        json!({"action": "hub_invite_link", "space": mine, "domain": "beta.test"}),
    );
    let url = l["url"].as_str().unwrap().to_string();
    assert!(url.starts_with(&hub.url), "{l}");
    let r = ok(&ken, json!({"action": "hub_invite_resolve", "url": url}));
    assert_eq!(r["has_server"], true, "{r}");
    assert_eq!(r["server"]["domain"], "beta.test");
    assert_eq!(r["server"]["url"], UNREACHABLE);
    assert_eq!(r["from"]["domain"], "alpha.test");
    assert_eq!(r["space_name"], "Invite me");
    let l = ok(
        &aiko,
        json!({"action": "hub_invite_link", "space": mine, "domain": "nobody.test"}),
    );
    let r = ok(
        &aiko,
        json!({"action": "hub_invite_resolve", "code": l["code"]}),
    );
    assert_eq!(r["has_server"], false, "{r}");
    assert!(r["server"].is_null());

    // Blocklist: a domain on the hub's signed list is refused by Alpha,
    // which subscribed; not once Alpha unsubscribes.
    hub.block_domain("gamma.test", "spam");
    let st = ok(&aiko, json!({"action": "hub_sync"}));
    assert_eq!(st["blocklist"]["entries"], 1, "{st}");
    let gamma = DeviceKey::generate();
    let (code, v) = s2s(
        &ua,
        "/v1/federation/invites",
        "gamma.test",
        &gamma,
        &json!({}),
    );
    assert_eq!(code, 403, "{v}");
    assert!(v["error"].as_str().unwrap().contains("blocked"), "{v}");
    let mut off = all.clone();
    off["blocklist"] = json!(false);
    ok(&aiko, json!({"action": "hub_settings", "services": off}));
    let (code, v) = s2s(
        &ua,
        "/v1/federation/invites",
        "gamma.test",
        &gamma,
        &json!({}),
    );
    assert_eq!(code, 403, "{v}");
    assert!(!v["error"].as_str().unwrap().contains("blocked"), "{v}");
    ok(&aiko, json!({"action": "hub_settings", "services": all}));

    // Abuse reports reach the reported server's admin.
    let r = ok(
        &aiko,
        json!({"action": "hub_report", "domain": "beta.test", "reason": "spam", "details": "Unwanted invites"}),
    );
    assert_eq!(r["delivered"], true, "{r}");
    let st = ok(&ken, json!({"action": "hub_sync"}));
    let rep = st["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["direction"] == "received")
        .unwrap_or_else(|| panic!("{st}"))
        .clone();
    assert_eq!(rep["peer"], "alpha.test");
    assert_eq!(rep["reason"], "spam");
    let e = err(
        &ken,
        json!({"action": "hub_report", "domain": "alpha.test", "reason": "rude"}),
    );
    assert!(e.contains("reason"), "{e}");

    // Push: the device's token goes to the hub once; wake-ups carry only
    // opaque handles.
    ok(
        &aiko,
        json!({"action": "hub_push_register", "platform": "apns", "token": "test-device-token"}),
    );
    assert_eq!(hub.pushes().len(), 1);
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Wake Aiko"}),
    );
    wait("a wake-up for Aiko's device", || !hub.wakes().is_empty());
    let w = hub.wakes()[0].clone();
    assert_eq!(w["from"], "alpha.test");
    let raw = w.to_string();
    assert!(
        raw.contains(hub.pushes()[0]["handle"].as_str().unwrap()),
        "{raw}"
    );
    assert!(
        !raw.contains("Wake Aiko") && !raw.contains("test-device-token"),
        "{raw}"
    );

    // A hub answer changed after signing is refused: the key is pinned.
    hub.set_tamper(true);
    let e = err(&aiko, json!({"action": "hub_lookup", "name": "Beta Corp"}));
    assert!(e.contains("pinned key"), "{e}");
    let e = err(&aiko, json!({"action": "hub_publish"}));
    assert!(e.contains("pinned key"), "{e}");
    hub.set_tamper(false);
    ok(&aiko, json!({"action": "hub_lookup", "name": "Beta Corp"}));

    // Leaving the hub turns everything off; the hub forgets the server.
    let st = ok(
        &ken,
        json!({"action": "hub_settings", "services": {"directory": false, "relay": false, "reports": false}}),
    );
    assert_eq!(st["registered"], false, "{st}");
    assert!(hub.profile("beta.test").is_none());

    alpha.stop();
    beta.stop();
}
