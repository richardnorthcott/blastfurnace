// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Cross-company federation end to end: two real servers on loopback ports
//! in this process, each with its own people, sharing spaces.

use blastfurnace_client::Client;
use blastfurnace_proto::{httpsig, DeviceKey};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A server that can be stopped and started again on the same port with
/// the same database.
struct Node {
    dir: PathBuf,
    port: u16,
    url: String,
    rt: Option<tokio::runtime::Runtime>,
    srv: Option<blastfurnace_server::Shared>,
}

impl Node {
    fn start(dir: &Path, port: u16) -> Self {
        let store = blastfurnace_engine::Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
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
        let deadline = Instant::now() + Duration::from_secs(10);
        let listener = loop {
            match rt.block_on(tokio::net::TcpListener::bind(("127.0.0.1", port))) {
                Ok(l) => break l,
                Err(e) if Instant::now() < deadline => {
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => panic!("bind: {e}"),
            }
        };
        let port = listener.local_addr().unwrap().port();
        note_setup(&srv, &format!("http://127.0.0.1:{port}"));
        let s2 = srv.clone();
        rt.spawn(async move {
            let _ = blastfurnace_server::serve(s2, listener, None).await;
        });
        Node {
            dir: dir.to_path_buf(),
            port,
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

    fn restart(&mut self) {
        self.stop();
        let n = Node::start(&self.dir, self.port);
        *self = n;
    }

    fn fed_key(&self) -> DeviceKey {
        self.srv
            .as_ref()
            .unwrap()
            .with_store(|s| blastfurnace_server::federation::key(s))
            .unwrap()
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

/// Sync until `cond` holds (replication is in the background).
fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("timed out waiting for {what}");
}

fn has(c: &Client, space: &str, title: &str) -> bool {
    let _ = call(c, json!({"action": "sync"}));
    titles(c, space).iter().any(|t| t == title)
}

/// Sends a signed server-to-server request, as `from` with `key`.
fn s2s(
    url: &str,
    path: &str,
    from: &str,
    key: &DeviceKey,
    body: &Value,
    at: i64,
    nonce: &str,
) -> (u16, Value, httpsig::Headers) {
    let bytes = serde_json::to_vec(body).unwrap();
    let target = format!("{url}{path}");
    let kid = blastfurnace_proto::federation::key_id(&key.public());
    let h = httpsig::sign(key, &kid, "POST", &target, from, &bytes, at, nonce);
    let (st, v) = send_raw(&target, &h, &bytes);
    (st, v, h)
}

fn send_raw(target: &str, h: &httpsig::Headers, bytes: &[u8]) -> (u16, Value) {
    let r = reqwest::blocking::Client::new()
        .post(target)
        .header("content-type", "application/json")
        .header("signature-input", &h.signature_input)
        .header("signature", &h.signature)
        .header("content-digest", &h.content_digest)
        .header("blastfurnace-from", &h.from)
        .body(bytes.to_vec())
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

fn now_s() -> i64 {
    blastfurnace_proto::now_ms() / 1000
}

#[test]
fn two_companies_share_spaces() {
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let dc = tempfile::tempdir().unwrap();
    let mut alpha = Node::start(da.path(), 0);
    let mut beta = Node::start(db.path(), 0);
    let (ua, ub) = (alpha.url.clone(), beta.url.clone());

    // One admin on each server, and a second person at Beta.
    let aiko = client(dc.path(), "aiko");
    let ken = client(dc.path(), "ken");
    let mika = client(dc.path(), "mika");
    ok(
        &aiko,
        json!({"action": "register", "server": ua, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": ub, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    ok(
        &mika,
        json!({"action": "register", "server": ub, "handle": "mika", "name": "Mika", "password": "yet another password"}),
    );

    // Closed by default: no federation record, invites refused.
    let wk: Value = reqwest::blocking::get(format!("{ua}/.well-known/blastfurnace"))
        .unwrap()
        .json()
        .unwrap();
    assert!(wk["features"]["federation"].is_number());
    assert!(wk.get("federation").is_none());

    // Each admin turns federation on. The other server's address is pinned
    // in hosts, as a tailnet or a test would; DNS isn't asked for .test.
    ok(
        &aiko,
        json!({"action": "federation_settings", "enabled": true, "domain": "alpha.test", "url": ua, "hosts": {"beta.test": ub}}),
    );
    // Only server admins.
    let e = err(
        &mika,
        json!({"action": "federation_settings", "enabled": false}),
    );
    assert!(e.contains("forbidden"), "{e}");
    ok(
        &ken,
        json!({"action": "federation_settings", "enabled": true, "domain": "beta.test", "url": ub, "hosts": {"alpha.test": ua}}),
    );
    let wk: Value = reqwest::blocking::get(format!("{ua}/.well-known/blastfurnace"))
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(wk["federation"]["domain"], "alpha.test");
    assert_eq!(wk["federation"]["endpoint"], format!("{ua}/v1/federation"));
    assert!(wk["federation"]["key_id"]
        .as_str()
        .unwrap()
        .starts_with("fk_"));

    // Aiko's space, with history from before the link.
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Joint launch", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Kickoff", "body": "Agenda inside"}),
    );

    // A domain that isn't there can't be invited.
    let e = err(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "nowhere.test"}),
    );
    assert!(e.contains("not found"), "{e}");

    // Invite Beta: the agent becomes a space admin, the invite is sent.
    let inv = ok(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test",
        "rules": {"min_retention_days": 90, "moderation": "Be kind"}}),
    );
    let link = inv["link"].as_str().unwrap().to_string();
    assert_eq!(inv["state"], "invited");
    let code = inv["code"].as_str().unwrap().to_string();
    // Inviting twice is refused.
    let e = err(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test"}),
    );
    assert!(e.contains("already invited"), "{e}");

    // Ken sees the request with the same verification code and the rules.
    let reqs = ok(&ken, json!({"action": "federation_requests"}));
    let r = &reqs["requests"][0];
    assert_eq!(r["id"], link.as_str());
    assert_eq!(r["code"], code.as_str());
    assert_eq!(r["peer"], "alpha.test");
    assert_eq!(r["space_name"], "Joint launch");
    assert_eq!(r["rules"]["min_retention_days"], 90);
    // Mika isn't an admin.
    assert!(err(&mika, json!({"action": "federation_requests"})).contains("forbidden"));
    // A policy that breaks the space's promises is refused.
    let e = err(
        &ken,
        json!({"action": "federation_accept", "request": link, "policy": {"retention_days": 30}}),
    );
    assert!(e.contains("at least 90"), "{e}");
    let acc = ok(
        &ken,
        json!({"action": "federation_accept", "request": link,
        "policy": {"retention_days": 365, "ai": "local_only"}}),
    );
    assert_eq!(acc["state"], "active");
    assert_eq!(acc["policy"]["ai"], "local_only");

    // Backfill: Ken's server copied the history; Ken sees it.
    wait("the backfill at Beta", || has(&ken, &space, "Kickoff"));
    let links = ok(&ken, json!({"action": "federation_links", "space": space}));
    assert_eq!(links["host"], "alpha.test");
    assert_eq!(links["role"], "partner");

    // A post from each side appears on both.
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Hello from Beta"}),
    );
    wait("Ken's post at Beta", || {
        has(&ken, &space, "Hello from Beta")
    });
    wait("Ken's post at Alpha", || {
        has(&aiko, &space, "Hello from Beta")
    });
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let kp = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Hello from Beta")
        .unwrap()
        .clone();
    let people = ok(&aiko, json!({"action": "members", "space": space}));
    assert!(people.to_string().contains("ken@beta.test"), "{people}");
    ok(
        &aiko,
        json!({"action": "comment", "post": kp["id"], "body": "Welcome, Ken"}),
    );
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "From Alpha"}),
    );
    wait("Aiko's post at Beta", || has(&ken, &space, "From Alpha"));
    let tree = ok(&ken, json!({"action": "tree", "post": kp["id"]}));
    assert!(tree.to_string().contains("Welcome, Ken"), "{tree}");

    // Each company adds only its own people.
    ok(
        &ken,
        json!({"action": "add_member", "space": space, "handle": "mika"}),
    );
    wait("Mika's copy", || has(&mika, &space, "From Alpha"));
    let _ = call(&aiko, json!({"action": "sync"}));
    let e = err(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "mika@beta.test"}),
    );
    assert!(e.contains("own people"), "{e}");
    // A partner can't moderate the host's words or change the space.
    let ap = ok(&aiko, json!({"action": "feed", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "From Alpha")
        .unwrap()["id"]
        .clone();
    let e = err(&ken, json!({"action": "delete", "target": ap}));
    assert!(e.contains("host"), "{e}");
    let e = err(
        &ken,
        json!({"action": "update_space", "space": space, "name": "Ours now"}),
    );
    assert!(e.contains("host"), "{e}");

    // Unsigned, forged, unlinked, expired and replayed requests are refused.
    let body = json!({"link": link, "events": []});
    let r = reqwest::blocking::Client::new()
        .post(format!("{ua}/v1/federation/events"))
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let stranger = DeviceKey::generate();
    let (st, v, _) = s2s(
        &ua,
        "/v1/federation/events",
        "beta.test",
        &stranger,
        &body,
        now_s(),
        "forged1",
    );
    assert_eq!(st, 403, "{v}");
    let (st, v, _) = s2s(
        &ua,
        "/v1/federation/events",
        "gamma.test",
        &stranger,
        &body,
        now_s(),
        "unlinked1",
    );
    assert_eq!(st, 403, "{v}");
    let bk = beta.fed_key();
    let (st, v, _) = s2s(
        &ua,
        "/v1/federation/events",
        "beta.test",
        &bk,
        &body,
        now_s() - 1000,
        "old1",
    );
    assert_eq!(st, 401, "{v}");
    let (st, v, h) = s2s(
        &ua,
        "/v1/federation/events",
        "beta.test",
        &bk,
        &body,
        now_s(),
        "fresh1",
    );
    assert_eq!(st, 200, "{v}");
    let (st, v) = send_raw(
        &format!("{ua}/v1/federation/events"),
        &h,
        &serde_json::to_vec(&body).unwrap(),
    );
    assert_eq!(st, 401, "{v}");
    assert!(v["error"].as_str().unwrap().contains("replayed"), "{v}");
    // A signed request whose body was changed fails the digest.
    let (st, _) = send_raw(
        &format!("{ua}/v1/federation/events"),
        &h,
        b"{\"link\":\"x\",\"events\":[]}",
    );
    assert_eq!(st, 401);
    // A real partner can't speak for someone else's people.
    let aiko_id = ok(&aiko, json!({"action": "status"}))["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let forged = json!({"link": link, "events": [], "accounts": [{"id": aiko_id, "handle": "aiko", "name": "Not Aiko", "home": "beta.test"}]});
    let (st, v, _) = s2s(
        &ua,
        "/v1/federation/events",
        "beta.test",
        &bk,
        &forged,
        now_s(),
        "fresh2",
    );
    assert_eq!(st, 403, "{v}");

    // The host is away: Ken's post waits at Beta and goes when it's back.
    alpha.stop();
    let r = ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Written while Alpha was down"}),
    );
    assert_eq!(r["pending"], false, "{r}");
    let links = ok(&ken, json!({"action": "federation_links"}));
    assert_eq!(links["links"][0]["queued"], 1, "{links}");
    alpha.restart();
    ok(&ken, json!({"action": "federation_sync"}));
    wait("the queued post at Alpha", || {
        has(&aiko, &space, "Written while Alpha was down")
    });

    // The partner is away: it catches up by seq when it's back.
    beta.stop();
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "While Beta was out"}),
    );
    beta.restart();
    wait("Beta catching up", || {
        let _ = call(&ken, json!({"action": "federation_sync"}));
        has(&ken, &space, "While Beta was out")
    });

    // Muting: Beta's people read but can't post.
    ok(&aiko, json!({"action": "federation_mute", "link": link}));
    let e = err(
        &ken,
        json!({"action": "post", "space": space, "title": "Muted?"}),
    );
    assert!(e.contains("muted"), "{e}");
    ok(
        &aiko,
        json!({"action": "federation_mute", "link": link, "on": false}),
    );

    // A second space, shared from now: Beta gets its structure and new
    // posts, not the old ones.
    let second = ok(
        &aiko,
        json!({"action": "create_space", "name": "Second", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "post", "space": second, "title": "Old news"}),
    );
    let inv2 = ok(
        &aiko,
        json!({"action": "federation_invite", "space": second, "domain": "beta.test", "backfill": "from_now"}),
    );
    let link2 = inv2["link"].as_str().unwrap().to_string();
    ok(
        &ken,
        json!({"action": "federation_accept", "request": link2}),
    );
    ok(
        &aiko,
        json!({"action": "post", "space": second, "title": "New news"}),
    );
    wait("the from-now space at Beta", || {
        has(&ken, &second, "New news")
    });
    assert!(!titles(&ken, &second).iter().any(|t| t == "Old news"));
    // A single-use invite: accepting again is refused.
    let e = err(
        &ken,
        json!({"action": "federation_accept", "request": link2}),
    );
    assert!(e.contains("invalid") || e.contains("used"), "{e}");

    // Beta disconnects from the second space: it keeps its copy and gets
    // nothing new; Alpha removes Beta's people.
    ok(
        &ken,
        json!({"action": "federation_disconnect", "link": link2}),
    );
    wait("Ken leaving the second space at Alpha", || {
        let _ = call(&aiko, json!({"action": "sync"}));
        !ok(&aiko, json!({"action": "members", "space": second}))
            .to_string()
            .contains("ken@beta.test")
    });
    ok(
        &aiko,
        json!({"action": "post", "space": second, "title": "After Beta left"}),
    );
    std::thread::sleep(Duration::from_millis(500));
    let _ = call(&ken, json!({"action": "federation_sync"}));
    assert!(has(&ken, &second, "New news"));
    assert!(!has(&ken, &second, "After Beta left"));
    let e = err(
        &ken,
        json!({"action": "post", "space": second, "title": "Still here?"}),
    );
    assert!(e.contains("read-only"), "{e}");

    // The host removes Beta from the first space in one step.
    ok(
        &aiko,
        json!({"action": "federation_disconnect", "link": link}),
    );
    let _ = call(&aiko, json!({"action": "sync"}));
    let m = ok(&aiko, json!({"action": "members", "space": space}));
    assert!(!m.to_string().contains("@beta.test"), "{m}");
    let e = err(
        &ken,
        json!({"action": "post", "space": space, "title": "Removed?"}),
    );
    assert!(e.contains("read-only"), "{e}");
    assert!(has(&ken, &space, "Kickoff"));
    // A removed peer's signed requests are refused.
    let (st, v, _) = s2s(
        &ua,
        "/v1/federation/events",
        "beta.test",
        &beta.fed_key(),
        &body,
        now_s(),
        "after1",
    );
    assert_eq!(st, 403, "{v}");

    // Blocking a domain refuses even its invites.
    ok(
        &ken,
        json!({"action": "federation_block", "domain": "alpha.test"}),
    );
    let third = ok(
        &aiko,
        json!({"action": "create_space", "name": "Third", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let e = err(
        &aiko,
        json!({"action": "federation_invite", "space": third, "domain": "beta.test"}),
    );
    assert!(e.contains("blocked"), "{e}");
    ok(
        &ken,
        json!({"action": "federation_block", "domain": "alpha.test", "on": false}),
    );

    // A key rotation signed by the old key is followed; the new key works.
    ok(&ken, json!({"action": "federation_rotate_key"}));
    let inv3 = ok(
        &aiko,
        json!({"action": "federation_invite", "space": third, "domain": "beta.test"}),
    );
    assert_eq!(inv3["state"], "invited", "{inv3}");
    ok(
        &ken,
        json!({"action": "federation_accept", "request": inv3["link"]}),
    );
    ok(
        &ken,
        json!({"action": "post", "space": third, "title": "Signed with the new key"}),
    );
    wait("a post under the rotated key", || {
        has(&aiko, &third, "Signed with the new key")
    });

    alpha.stop();
    beta.stop();
}
