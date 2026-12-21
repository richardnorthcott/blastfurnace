// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Federation as a platform, end to end with three real servers on
//! loopback ports in this process: files in shared spaces, voice rooms
//! across servers, fork links between a community and its forks, and the
//! hub's directory of communities and apps.

mod reference_hub;

use blastfurnace_client::Client;
use blastfurnace_proto::hub::Listing;
use blastfurnace_proto::{now_ms, DeviceKey};
use reference_hub::Hub;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

struct Node {
    url: String,
    _rt: tokio::runtime::Runtime,
}

impl Node {
    fn start(dir: &Path, name: &str) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
            .unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let store = blastfurnace_engine::Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
        let srv = blastfurnace_server::Server::new(
            store,
            blastfurnace_server::Config {
                name: name.into(),
                open_registration: true,
                public_url: url.clone(),
                memory_vault: None,
                library_vault: None,
                dht_peers: vec![],
                data_dir: Some(dir.join("data")),
                signpost: false,
                signpost_keys: vec![],
            },
        )
        .unwrap();
        note_setup(&srv, &url);
        rt.spawn(async move {
            let _ = blastfurnace_server::serve(srv, listener, None).await;
        });
        Node { url, _rt: rt }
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

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

fn feed(c: &Client, space: &str) -> Vec<Value> {
    let _ = call(c, json!({"action": "sync"}));
    let f = call(c, json!({"action": "feed", "space": space, "limit": 100}));
    f["result"].as_array().cloned().unwrap_or_default()
}

fn has(c: &Client, space: &str, title: &str) -> bool {
    feed(c, space).iter().any(|p| p["title"] == title)
}

fn body_of(c: &Client, space: &str, title: &str) -> String {
    feed(c, space)
        .iter()
        .find(|p| p["title"] == title)
        .map(|p| p["preview"].as_str().unwrap_or("").to_string())
        .unwrap_or_default()
}

/// Three companies, each with an admin, federation on, and each other's
/// addresses pinned (no DNS for .test).
struct Three {
    alpha: Node,
    beta: Node,
    gamma: Node,
    aiko: Client,
    ken: Client,
    rin: Client,
}

const DOMAINS: [&str; 3] = ["alpha.test", "beta.test", "gamma.test"];

/// `n` companies (up to three), each with an admin and federation on.
fn fleet(servers: &Path, people: &Path, n: usize) -> (Vec<Node>, Vec<Client>) {
    let names = ["Alpha Inc.", "Beta Corp", "Gamma LLC"];
    let nodes: Vec<Node> = (0..n)
        .map(|i| Node::start(&servers.join(format!("s{i}")), names[i]))
        .collect();
    let mut cs = vec![];
    for (i, (h, pw)) in [
        ("aiko", "correct horse battery"),
        ("ken", "another long password"),
        ("rin", "yet another password"),
    ]
    .iter()
    .take(n)
    .enumerate()
    {
        let c = client(people, h);
        ok(
            &c,
            json!({"action": "register", "server": nodes[i].url, "handle": h, "name": h, "password": pw}),
        );
        let mut hosts = json!({});
        for (j, node) in nodes.iter().enumerate() {
            if j != i {
                hosts[DOMAINS[j]] = json!(node.url);
            }
        }
        ok(
            &c,
            json!({"action": "federation_settings", "enabled": true, "domain": DOMAINS[i],
                   "url": nodes[i].url, "hosts": hosts}),
        );
        cs.push(c);
    }
    (nodes, cs)
}

fn three(servers: &Path, people: &Path) -> Three {
    let (mut nodes, mut cs) = fleet(servers, people, 3);
    let (rin, ken, aiko) = (cs.pop().unwrap(), cs.pop().unwrap(), cs.pop().unwrap());
    let (gamma, beta, alpha) = (
        nodes.pop().unwrap(),
        nodes.pop().unwrap(),
        nodes.pop().unwrap(),
    );
    Three {
        alpha,
        beta,
        gamma,
        aiko,
        ken,
        rin,
    }
}

/// Aiko's space at Alpha, shared with Beta and Gamma.
fn shared_space(t: &Three, name: &str) -> String {
    let space = ok(
        &t.aiko,
        json!({"action": "create_space", "name": name, "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (who, domain) in [(&t.ken, "beta.test"), (&t.rin, "gamma.test")] {
        let inv = ok(
            &t.aiko,
            json!({"action": "federation_invite", "space": space, "domain": domain}),
        );
        let acc = ok(
            who,
            json!({"action": "federation_accept", "request": inv["link"], "policy": {}}),
        );
        assert_eq!(acc["state"], "active", "{acc}");
    }
    ok(
        &t.aiko,
        json!({"action": "post", "space": space, "title": "Welcome"}),
    );
    wait("the space at Beta", || has(&t.ken, &space, "Welcome"));
    wait("the space at Gamma", || has(&t.rin, &space, "Welcome"));
    space
}

#[test]
fn files_travel_with_shared_spaces() {
    let ds = tempfile::tempdir().unwrap();
    let dp = tempfile::tempdir().unwrap();
    let t = three(ds.path(), dp.path());
    let space = shared_space(&t, "Joint files");

    // Ken, at Beta, attaches a file to his post in Alpha's space.
    let local = dp.path().join("plan.txt");
    let text = "The joint plan, version 3.\n".repeat(200);
    std::fs::write(&local, &text).unwrap();
    let p = ok(
        &t.ken,
        json!({"action": "post", "space": space, "title": "The plan"}),
    );
    let post = p["post"].as_str().unwrap().to_string();
    let up = ok(
        &t.ken,
        json!({"action": "file_upload", "local_file": local, "post": post}),
    );
    let file = up["file"]["id"].as_str().unwrap().to_string();
    let sha = up["file"]["sha256"].as_str().unwrap().to_string();

    // Beta pushed the bytes to Alpha before forwarding the attach event:
    // Aiko reads the file from her own server.
    let out = dp.path().join("aiko-plan.txt");
    wait("the file at Alpha", || {
        call(
            &t.aiko,
            json!({"action": "file_download", "file": file, "to": out}),
        )["ok"]
            == true
    });
    assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
    let info = ok(&t.aiko, json!({"action": "file_info", "file": file}));
    assert_eq!(info["file"]["sha256"], sha.as_str(), "{info}");

    // Rin, at Gamma, gets it the first time she reads it: Gamma fetches it
    // from Alpha, the space's host, and checks it against the signed event.
    let out = dp.path().join("rin-plan.txt");
    wait("the file at Gamma", || {
        call(
            &t.rin,
            json!({"action": "file_download", "file": file, "to": out}),
        )["ok"]
            == true
    });
    assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
    let txt = ok(
        &t.rin,
        json!({"action": "file_download", "file": file, "text": true}),
    );
    assert!(
        txt["text"].as_str().unwrap().starts_with("The joint plan"),
        "{txt}"
    );

    // Unsigned requests for files are refused, and so are other servers'
    // signed ones for spaces they aren't in.
    let r = reqwest::blocking::Client::new()
        .get(format!("{}/v1/federation/files/{file}?link=x", t.alpha.url))
        .send()
        .unwrap();
    assert!([400, 401].contains(&r.status().as_u16()), "{}", r.status());
    let stranger = DeviceKey::generate();
    let body = b"";
    let target = format!(
        "{}/v1/federation/files/{file}?link=x&account=y",
        t.alpha.url
    );
    let kid = blastfurnace_proto::federation::key_id(&stranger.public());
    let h = blastfurnace_proto::httpsig::sign(
        &stranger,
        &kid,
        "GET",
        &target,
        "evil.test",
        body,
        now_ms() / 1000,
        "n-files-1",
    );
    let r = reqwest::blocking::Client::new()
        .get(&target)
        .header("signature-input", &h.signature_input)
        .header("signature", &h.signature)
        .header("content-digest", &h.content_digest)
        .header("blastfurnace-from", &h.from)
        .send()
        .unwrap();
    assert!(
        [401, 403, 404].contains(&r.status().as_u16()),
        "{}",
        r.status()
    );

    // A file in a space that isn't shared stays home.
    let private = ok(
        &t.ken,
        json!({"action": "create_space", "name": "Beta only", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let p = ok(
        &t.ken,
        json!({"action": "post", "space": private, "title": "Secret"}),
    );
    let up = ok(
        &t.ken,
        json!({"action": "file_upload", "local_file": local, "post": p["post"]}),
    );
    let e = err(
        &t.aiko,
        json!({"action": "file_info", "file": up["file"]["id"]}),
    );
    assert!(e.contains("not found") || e.contains("forbidden"), "{e}");
    let _ = (&t.beta, &t.gamma);
}

#[test]
fn voice_rooms_span_servers() {
    let ds = tempfile::tempdir().unwrap();
    let dp = tempfile::tempdir().unwrap();
    let t = three(ds.path(), dp.path());
    let space = shared_space(&t, "Joint calls");

    // Ken adds Mika, one of Beta's people. Only the room's home decides
    // what she may do: she isn't an admin of Alpha's space.
    let mika = client(dp.path(), "mika");
    ok(
        &mika,
        json!({"action": "register", "server": t.beta.url, "handle": "mika", "name": "Mika", "password": "mika's long password"}),
    );
    wait("Ken to know Mika", || {
        let _ = call(&t.ken, json!({"action": "sync"}));
        call(
            &t.ken,
            json!({"action": "add_member", "space": space, "handle": "mika"}),
        )["ok"]
            == true
    });
    wait("Mika's copy", || has(&mika, &space, "Welcome"));
    let e = err(
        &mika,
        json!({"action": "voice_room_create", "space": space, "name": "Mika's room"}),
    );
    assert!(e.contains("forbidden"), "{e}");
    let room = ok(
        &t.aiko,
        json!({"action": "voice_room_create", "space": space, "name": "Stand-up"}),
    );
    let rid = room["id"].as_str().unwrap().to_string();

    // Ken and Rin see it through their own servers.
    let list = ok(&t.ken, json!({"action": "voice_rooms", "space": space}));
    assert!(list.to_string().contains(&rid), "{list}");
    let all = ok(&t.rin, json!({"action": "voice_rooms"}));
    assert!(all.to_string().contains(&rid), "{all}");

    // Both join; the host's answer carries the peers and ICE servers.
    let kj = ok(&mika, json!({"action": "voice_join", "room": rid}));
    let ks = kj["session"].as_str().unwrap().to_string();
    assert!(ks.starts_with("vs_"), "{kj}");
    let mika_account = kj["participant"]["account"].as_str().unwrap().to_string();
    let rj = ok(&t.rin, json!({"action": "voice_join", "room": rid}));
    let rin_account = rj["participant"]["account"].as_str().unwrap().to_string();
    assert_eq!(rj["peers"], json!([mika_account]), "Rin sees Mika: {rj}");
    assert_eq!(rj["participant"]["handle"], "rin@gamma.test");
    let aj = ok(&t.aiko, json!({"action": "voice_join", "room": rid}));
    assert!(
        aj["peers"].to_string().contains(&rin_account),
        "Aiko sees Rin: {aj}"
    );

    // Signalling crosses servers through the room's home.
    ok(
        &mika,
        json!({"action": "voice_signal", "room": rid, "to": rin_account, "type": "offer", "data": {"sdp": "v=0 offer"}}),
    );
    let mut got = Value::Null;
    wait("Mika's offer at Rin", || {
        got = ok(
            &t.rin,
            json!({"action": "voice_poll", "room": rid, "wait": 2}),
        );
        got.to_string().contains("v=0 offer")
    });
    ok(
        &t.rin,
        json!({"action": "voice_state", "room": rid, "hand": true}),
    );
    let r = ok(&t.aiko, json!({"action": "voice_room", "room": rid}));
    assert!(r["live"].to_string().contains("\"hand\":true"), "{r}");

    // The home's moderators moderate everyone in the room.
    ok(
        &t.aiko,
        json!({"action": "voice_moderate", "room": rid, "do": "mute", "account": rin_account}),
    );
    let r = ok(&t.rin, json!({"action": "voice_room", "room": rid}));
    assert!(
        r["live"].to_string().contains("\"server_muted\":true"),
        "{r}"
    );

    // The event stream isn't relayed; the long poll is.
    let r = reqwest::blocking::Client::new()
        .get(format!("{}/v1/voice/rooms/{rid}/events", t.beta.url))
        .send()
        .unwrap();
    assert!(r.status().is_client_error());

    ok(&mika, json!({"action": "voice_leave", "room": rid}));
    let r = ok(&t.aiko, json!({"action": "voice_room", "room": rid}));
    assert!(
        !r["live"].to_string().contains(&mika_account),
        "Mika left: {r}"
    );

    // Huddles too: Rin starts one in the shared space; it lives at Alpha.
    let h = ok(&t.rin, json!({"action": "huddle_start", "space": space}));
    let hid = h["id"]
        .as_str()
        .or(h["room"]["id"].as_str())
        .unwrap()
        .to_string();
    let list = ok(&t.aiko, json!({"action": "voice_rooms", "space": space}));
    assert!(list.to_string().contains(&hid), "{list}");
    let _ = &t.gamma;
}

/// A community at Alpha with a post and an open join link.
fn community(t: &Three, name: &str) -> String {
    let space = ok(
        &t.aiko,
        json!({"action": "create_space", "name": name, "kind": "open"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &t.aiko,
        json!({"action": "community_enable", "space": space, "listed": true, "category": "art",
               "tags": ["pottery"], "language": "en", "description": "Glazes and kilns"}),
    );
    ok(
        &t.aiko,
        json!({"action": "community_link_create", "space": space}),
    );
    ok(
        &t.aiko,
        json!({"action": "post", "space": space, "title": "Cone 6 glazes"}),
    );
    space
}

#[test]
fn forks_link_with_their_original() {
    let ds = tempfile::tempdir().unwrap();
    let dp = tempfile::tempdir().unwrap();
    let t = three(ds.path(), dp.path());
    let com = community(&t, "Kiln Club");
    let bundle = ok(&t.aiko, json!({"action": "community_export", "space": com}));

    // Beta and Gamma each fork it.
    let fb = ok(
        &t.ken,
        json!({"action": "community_import", "bundle": bundle}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let fg = ok(
        &t.rin,
        json!({"action": "community_import", "bundle": bundle}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(has(&t.ken, &fb, "Cone 6 glazes"));

    // Not a fork: refused.
    let plain = ok(
        &t.ken,
        json!({"action": "create_space", "name": "Plain", "kind": "open"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &t.ken,
        json!({"action": "community_enable", "space": plain}),
    );
    let e = err(
        &t.ken,
        json!({"action": "community_fork_link", "space": plain}),
    );
    assert!(e.contains("isn't a fork"), "{e}");

    // Beta asks (finding Alpha from forked_from); Gamma names the domain
    // and only wants the original's posts.
    let lb = ok(
        &t.ken,
        json!({"action": "community_fork_link", "space": fb}),
    );
    assert_eq!(lb["state"], "requested", "{lb}");
    assert_eq!(lb["peer"], "alpha.test");
    let lg = ok(
        &t.rin,
        json!({"action": "community_fork_link", "space": fg, "domain": "alpha.test", "mirror": "to_fork"}),
    );
    let e = err(
        &t.ken,
        json!({"action": "community_fork_link", "space": fb}),
    );
    assert!(e.contains("already"), "{e}");

    // Nothing flows before the original's owner says yes.
    ok(
        &t.aiko,
        json!({"action": "post", "space": com, "title": "Before consent"}),
    );
    let fl = ok(&t.aiko, json!({"action": "community_forks", "space": com}));
    let links = fl["links"].as_array().unwrap();
    assert_eq!(links.len(), 2, "{fl}");
    assert!(links.iter().all(|l| l["state"] == "pending"), "{fl}");
    let e = err(
        &t.ken,
        json!({"action": "community_fork_accept", "link": lb["id"]}),
    );
    assert!(e.contains("invalid") || e.contains("can't"), "{e}");

    // Aiko accepts both: Beta both ways, and the original points at it.
    ok(
        &t.aiko,
        json!({"action": "community_fork_accept", "link": lb["id"], "moved": true}),
    );
    ok(
        &t.aiko,
        json!({"action": "community_fork_accept", "link": lg["id"]}),
    );
    let c = ok(&t.aiko, json!({"action": "community", "space": com}));
    assert_eq!(c["moved_to"]["space"], fb.as_str(), "{c}");
    assert_eq!(c["fork_links"].as_array().unwrap().len(), 2, "{c}");
    let pubc: Value =
        reqwest::blocking::get(format!("{}/v1/public/communities/{com}", t.alpha.url))
            .unwrap()
            .json()
            .unwrap();
    assert_eq!(pubc["fork_links"][0]["kind"], "fork", "{pubc}");
    let mine = ok(&t.ken, json!({"action": "community_forks", "space": fb}));
    assert_eq!(mine["links"][0]["state"], "active", "{mine}");
    assert_eq!(mine["forked_from"]["space"], com.as_str());

    // New posts in the original reach both forks, attributed.
    ok(
        &t.aiko,
        json!({"action": "post", "space": com, "title": "Kiln repair day", "body": "Saturday"}),
    );
    wait("the original's post at Beta", || {
        has(&t.ken, &fb, "Kiln repair day")
    });
    wait("the original's post at Gamma", || {
        has(&t.rin, &fg, "Kiln repair day")
    });
    let b = body_of(&t.ken, &fb, "Kiln repair day");
    assert!(b.contains("Saturday") && b.contains("@aiko"), "{b}");
    assert!(!has(&t.ken, &fb, "Before consent"));

    // Beta's posts go back (both); Gamma's don't (to_fork).
    ok(
        &t.ken,
        json!({"action": "post", "space": fb, "title": "From the fork"}),
    );
    ok(
        &t.rin,
        json!({"action": "post", "space": fg, "title": "Gamma only"}),
    );
    wait("the fork's post at Alpha", || {
        has(&t.aiko, &com, "From the fork")
    });
    std::thread::sleep(Duration::from_secs(2));
    assert!(!has(&t.aiko, &com, "Gamma only"));
    // A mirrored post isn't sent back again.
    std::thread::sleep(Duration::from_secs(1));
    let n = feed(&t.ken, &fb)
        .iter()
        .filter(|p| p["title"] == "Kiln repair day")
        .count();
    assert_eq!(n, 1);

    // Either side stops it; nothing more flows that way.
    ok(
        &t.ken,
        json!({"action": "community_fork_stop", "link": lb["id"]}),
    );
    let fl = ok(&t.aiko, json!({"action": "community_forks", "space": com}));
    assert!(fl.to_string().contains("stopped"), "{fl}");
    ok(
        &t.aiko,
        json!({"action": "post", "space": com, "title": "After the stop"}),
    );
    wait("the post at Gamma", || has(&t.rin, &fg, "After the stop"));
    assert!(!has(&t.ken, &fb, "After the stop"));
    let audit = ok(&t.aiko, json!({"action": "admin_audit"})).to_string();
    assert!(audit.contains("federation_fork_link"), "{audit}");
    let _ = (&t.beta, &t.gamma);
}

#[test]
fn the_hub_lists_communities_and_apps() {
    let ds = tempfile::tempdir().unwrap();
    let dp = tempfile::tempdir().unwrap();
    let hub = Hub::start();
    let t = three(ds.path(), dp.path());
    for c in [&t.aiko, &t.ken, &t.rin] {
        let st = ok(
            c,
            json!({"action": "hub_settings", "url": hub.url, "services": {"directory": true}}),
        );
        assert_eq!(st["registered"], true, "{st}");
    }
    let com = community(&t, "Kiln Club");

    // Listed on Alpha only, until its owners also ask for the hub.
    // (Each server keeps the hub's answers for five minutes, so this asks
    // for something else than the searches below.)
    let found = ok(
        &t.ken,
        json!({"action": "community_directory", "q": "kilns"}),
    );
    assert_eq!(found["communities"], json!([]), "{found}");
    ok(
        &t.aiko,
        json!({"action": "community_update", "space": com, "hub_listed": true}),
    );
    wait("the listing at the hub", || {
        hub.listings().iter().any(|l| l.id == com)
    });
    let l = hub.listings().into_iter().find(|l| l.id == com).unwrap();
    assert_eq!(l.domain, "alpha.test");
    assert_eq!(l.members, 0, "rounded: one member shows as 0");
    assert!(
        l.url.starts_with(&format!("{}/join/", t.alpha.url)),
        "{}",
        l.url
    );

    // Beta finds it through the hub, checked against Alpha's profile.
    let found = ok(
        &t.ken,
        json!({"action": "community_directory", "q": "glazes"}),
    );
    let e = &found["communities"][0];
    assert_eq!(e["how"], "hub", "{found}");
    assert_eq!(e["name"], "Kiln Club");
    assert_eq!(e["domain"], "alpha.test");
    assert_eq!(e["join_url"], l.url.as_str());
    // Alpha's own directory marks it as its own.
    let mine = ok(
        &t.aiko,
        json!({"action": "community_directory", "q": "glazes"}),
    );
    assert_eq!(mine["communities"].as_array().unwrap().len(), 1, "{mine}");
    assert_eq!(mine["communities"][0]["how"], "here");
    // hub: false asks only the server and its peers.
    let none = ok(
        &t.rin,
        json!({"action": "community_directory", "q": "glazes", "hub": false}),
    );
    assert_eq!(none["communities"], json!([]), "{none}");

    // A listing the hub forged for Beta is dropped: Beta never signed it.
    let mut forged = l.clone();
    forged.domain = "beta.test".into();
    forged.id = "s_forged".into();
    forged.name = "Forged glazes".into();
    let forged = forged.sign(&DeviceKey::generate());
    hub.inject_listing(forged);
    let found = ok(
        &t.rin,
        json!({"action": "community_directory", "q": "forged"}),
    );
    assert_eq!(found["communities"], json!([]), "{found}");

    // Apps: Aiko's app, listed and published with its manifest.
    let m = json!({"name": "Kiln", "description": "Pictures from words", "category": "art",
                   "delivery": {"mode": "poll"}, "scopes": ["commands"],
                   "commands": [{"name": "imagine", "description": "Make a picture"}]});
    let app = ok(&t.aiko, json!({"action": "app_create", "manifest": m}));
    let app_id = app["app"]["id"]
        .as_str()
        .or(app["id"].as_str())
        .unwrap()
        .to_string();
    let r = ok(
        &t.aiko,
        json!({"action": "app_list", "app": app_id, "hub": true}),
    );
    assert_eq!(r["hub"], true, "{r}");
    wait("the app at the hub", || {
        hub.listings().iter().any(|l| l.kind == "app")
    });
    let al = hub
        .listings()
        .into_iter()
        .find(|l| l.kind == "app")
        .unwrap();
    assert_eq!(al.id.len(), 64, "the manifest's digest");
    let apps = ok(&t.rin, json!({"action": "app_directory", "q": "pictures"}));
    let a = &apps["apps"][0];
    assert_eq!(a["how"], "hub", "{apps}");
    assert_eq!(a["digest"], al.id.as_str());
    assert_eq!(a["server"], t.alpha.url.as_str());
    assert_eq!(a["manifest"]["name"], "Kiln");

    // Unlisting takes both off the hub.
    ok(
        &t.aiko,
        json!({"action": "community_update", "space": com, "hub_listed": false}),
    );
    ok(
        &t.aiko,
        json!({"action": "app_list", "app": app_id, "listed": false}),
    );
    wait("the listings gone", || {
        !hub.listings().iter().any(|l| l.domain == "alpha.test")
    });
    let st = ok(&t.aiko, json!({"action": "hub_status"}));
    assert!(st["listings"].is_array(), "{st}");
    let _ = (&t.beta, &t.gamma, now_ms(), Listing::clone);
}

/// The same four things between just two companies: Alpha hosts, Beta
/// takes part.
#[test]
fn two_companies_use_all_four() {
    let ds = tempfile::tempdir().unwrap();
    let dp = tempfile::tempdir().unwrap();
    let hub = Hub::start();
    let (nodes, cs) = fleet(ds.path(), dp.path(), 2);
    let (aiko, ken) = (&cs[0], &cs[1]);
    for c in [aiko, ken] {
        ok(
            c,
            json!({"action": "hub_settings", "url": hub.url, "services": {"directory": true}}),
        );
    }

    // A shared space with a file in it.
    let space = ok(
        aiko,
        json!({"action": "create_space", "name": "Pair", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let inv = ok(
        aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test"}),
    );
    ok(
        ken,
        json!({"action": "federation_accept", "request": inv["link"], "policy": {}}),
    );
    let p = ok(
        aiko,
        json!({"action": "post", "space": space, "title": "Specs"}),
    );
    let local = dp.path().join("specs.txt");
    std::fs::write(&local, "Specs from Alpha\n").unwrap();
    let up = ok(
        aiko,
        json!({"action": "file_upload", "local_file": local, "post": p["post"]}),
    );
    wait("the post at Beta", || has(ken, &space, "Specs"));
    let out = dp.path().join("ken-specs.txt");
    wait("the file at Beta", || {
        call(
            ken,
            json!({"action": "file_download", "file": up["file"]["id"], "to": out}),
        )["ok"]
            == true
    });
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "Specs from Alpha\n");

    // A voice room at Alpha, joined from Beta.
    let room = ok(
        aiko,
        json!({"action": "voice_room_create", "space": space, "name": "Sync"}),
    );
    let rid = room["id"].as_str().unwrap();
    let kj = ok(ken, json!({"action": "voice_join", "room": rid}));
    assert_eq!(kj["participant"]["handle"], "ken@beta.test", "{kj}");
    let aj = ok(aiko, json!({"action": "voice_join", "room": rid}));
    assert_eq!(aj["peers"], json!([kj["participant"]["account"]]), "{aj}");
    ok(ken, json!({"action": "voice_leave", "room": rid}));

    // A community at Alpha on the hub, found from Beta.
    let com = ok(
        aiko,
        json!({"action": "create_space", "name": "Duo Club", "kind": "open"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        aiko,
        json!({"action": "community_enable", "space": com, "listed": true, "hub_listed": true,
               "description": "Two of a kind"}),
    );
    // (community_enable takes the settings too; an update publishes them.)
    ok(
        aiko,
        json!({"action": "community_update", "space": com, "hub_listed": true}),
    );
    wait("the listing", || hub.listings().iter().any(|l| l.id == com));
    let found = ok(
        ken,
        json!({"action": "community_directory", "q": "two of a kind"}),
    );
    // Beta federates with Alpha, so it asked Alpha directly too: one
    // entry, from the peer, and the hub's copy of it counted.
    let list = found["communities"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{found}");
    assert_eq!(list[0]["space"], com.as_str());
    assert!(found["servers"].to_string().contains("\"hub\""), "{found}");

    // Beta forks it and links back, sending its posts to the original only.
    let bundle = ok(aiko, json!({"action": "community_export", "space": com}));
    let fork = ok(ken, json!({"action": "community_import", "bundle": bundle}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let l = ok(
        ken,
        json!({"action": "community_fork_link", "space": fork, "mirror": "to_original"}),
    );
    let e = err(
        aiko,
        json!({"action": "community_fork_accept", "link": "fl_nonesuch"}),
    );
    assert!(e.contains("not found"), "{e}");
    let a = ok(
        aiko,
        json!({"action": "community_fork_accept", "link": l["id"]}),
    );
    assert_eq!(a["mirror"], "to_original", "{a}");
    ok(
        ken,
        json!({"action": "post", "space": fork, "title": "Fork news"}),
    );
    ok(
        aiko,
        json!({"action": "post", "space": com, "title": "Original news"}),
    );
    wait("the fork's post at Alpha", || has(aiko, &com, "Fork news"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!has(ken, &fork, "Original news"));
    let _ = nodes;
}
