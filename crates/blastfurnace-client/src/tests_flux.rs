// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Flux end to end: a server linked to a stand-in Nostr relay (a WebSocket
//! on 127.0.0.1 that speaks NIP-01 and NIP-42 and enforces NIP-29 group
//! membership the way a Buzz relay does).

use crate::Client;
use blastfurnace_flux::msg::{self, ClientMsg};
use blastfurnace_flux::{flux, kind, now_secs, Event, Keys, Unsigned};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

// MARK: the stand-in relay

struct Conn {
    tx: mpsc::UnboundedSender<String>,
    subs: HashMap<String, Vec<Value>>,
    authed: Option<String>,
    challenge: String,
}

#[derive(Default)]
struct State {
    stored: Vec<Event>,
    /// Events our clients sent (accepted or not).
    received: Vec<Event>,
    members: HashSet<String>,
    conns: HashMap<u64, Conn>,
    next: u64,
}

#[derive(Clone)]
struct Relay {
    url: String,
    st: Arc<Mutex<State>>,
}

fn frame(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0x80 | op];
    let n = payload.len();
    if n < 126 {
        f.push(n as u8);
    } else if n <= u16::MAX as usize {
        f.push(126);
        f.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        f.push(127);
        f.extend_from_slice(&(n as u64).to_be_bytes());
    }
    f.extend_from_slice(payload);
    f
}

async fn read_frame(r: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h).await.ok()?;
    let mut len = (h[1] & 0x7f) as usize;
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).await.ok()?;
        len = u16::from_be_bytes(b) as usize;
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).await.ok()?;
        len = u64::from_be_bytes(b) as usize;
    }
    let mut m = [0u8; 4];
    if h[1] & 0x80 != 0 {
        r.read_exact(&mut m).await.ok()?;
    }
    let mut p = vec![0u8; len];
    r.read_exact(&mut p).await.ok()?;
    for (i, b) in p.iter_mut().enumerate() {
        *b ^= m[i % 4];
    }
    Some((h[0] & 0x0f, p))
}

impl Relay {
    fn start() -> Relay {
        let st = Arc::new(Mutex::new(State::default()));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let l = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("ws://{}", l.local_addr().unwrap());
        let st2 = st.clone();
        let u2 = url.clone();
        std::thread::spawn(move || {
            rt.block_on(async move {
                loop {
                    let (sock, _) = l.accept().await.unwrap();
                    tokio::spawn(serve(sock, st2.clone(), u2.clone()));
                }
            })
        });
        Relay { url, st }
    }

    fn deliver(st: &mut State, ev: &Event) {
        for c in st.conns.values() {
            for (sub, filters) in &c.subs {
                if filters.iter().any(|f| msg::matches(f, ev)) {
                    let _ = c.tx.send(json!(["EVENT", sub, ev]).to_string());
                }
            }
        }
    }

    /// Another client publishes (stored and sent to subscribers, unchecked:
    /// the relay may be lying, so a forged event goes out too).
    fn inject(&self, ev: &Event) {
        let mut st = self.st.lock().unwrap();
        st.stored.push(ev.clone());
        Self::deliver(&mut st, ev);
    }

    fn add_member(&self, pk: &str) {
        self.st.lock().unwrap().members.insert(pk.to_string());
    }

    fn received(&self) -> Vec<Event> {
        self.st.lock().unwrap().received.clone()
    }

    fn stored(&self) -> Vec<Event> {
        self.st.lock().unwrap().stored.clone()
    }
}

async fn serve(sock: tokio::net::TcpStream, st: Arc<Mutex<State>>, url: String) {
    let (mut r, mut w) = sock.into_split();
    // The handshake.
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        if r.read_exact(&mut b).await.is_err() {
            return;
        }
        head.push(b[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let key = head
        .lines()
        .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
        .unwrap_or("")
        .trim()
        .to_string();
    use base64::Engine;
    use sha1::Digest;
    let accept = base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::digest(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    if w.write_all(resp.as_bytes()).await.is_err() {
        return;
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let id = {
        let mut s = st.lock().unwrap();
        s.next += 1;
        let id = s.next;
        let challenge = format!("challenge-{id}");
        let _ = tx.send(json!(["AUTH", challenge]).to_string());
        s.conns.insert(
            id,
            Conn {
                tx: tx.clone(),
                subs: HashMap::new(),
                authed: None,
                challenge,
            },
        );
        id
    };
    tokio::spawn(async move {
        while let Some(t) = rx.recv().await {
            if w.write_all(&frame(0x1, t.as_bytes())).await.is_err() {
                break;
            }
        }
    });
    while let Some((op, p)) = read_frame(&mut r).await {
        if op == 0x8 {
            break;
        }
        if op != 0x1 {
            continue;
        }
        let text = String::from_utf8_lossy(&p).to_string();
        let Ok(m) = msg::parse_client(&text) else {
            continue;
        };
        let mut s = st.lock().unwrap();
        let send = |s: &State, v: Value| {
            let _ = s.conns[&id].tx.send(v.to_string());
        };
        match m {
            ClientMsg::Auth(v) => {
                let ev: Event = serde_json::from_value(v).unwrap();
                let c = &s.conns[&id];
                let good = ev.verify().is_ok()
                    && ev.kind == kind::AUTH
                    && ev.tag("challenge") == Some(c.challenge.as_str())
                    && ev.tag("relay") == Some(url.as_str());
                if good {
                    s.conns.get_mut(&id).unwrap().authed = Some(ev.pubkey.clone());
                }
                send(
                    &s,
                    json!([
                        "OK",
                        ev.id,
                        good,
                        if good { "" } else { "invalid: bad auth" }
                    ]),
                );
            }
            ClientMsg::Req { sub, filters } => {
                if s.conns[&id].authed.is_none() {
                    send(&s, json!(["CLOSED", sub, "auth-required: sign in first"]));
                    continue;
                }
                for ev in s.stored.clone() {
                    if filters.iter().any(|f| msg::matches(f, &ev)) {
                        send(&s, json!(["EVENT", sub, ev]));
                    }
                }
                send(&s, json!(["EOSE", sub]));
                s.conns.get_mut(&id).unwrap().subs.insert(sub, filters);
            }
            ClientMsg::Close(sub) => {
                s.conns.get_mut(&id).unwrap().subs.remove(&sub);
            }
            ClientMsg::Event(v) => {
                let ev: Event = serde_json::from_value(v).unwrap();
                s.received.push(ev.clone());
                let reply = if ev.verify().is_err() {
                    "invalid: bad signature"
                } else if s.conns[&id].authed.as_deref() != Some(ev.pubkey.as_str()) {
                    "auth-required: sign in first"
                } else if ev.tag("h").is_some() && !s.members.contains(&ev.pubkey) {
                    "restricted: not a member of this group"
                } else {
                    ""
                };
                if reply.is_empty() {
                    if !s.stored.iter().any(|e| e.id == ev.id) {
                        s.stored.push(ev.clone());
                        Relay::deliver(&mut s, &ev);
                    }
                    send(&s, json!(["OK", ev.id, true, ""]));
                } else {
                    send(&s, json!(["OK", ev.id, false, reply]));
                }
            }
        }
    }
    st.lock().unwrap().conns.remove(&id);
}

// MARK: helpers

fn start_server() -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Furnace One".into(),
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

fn call(c: &Client, req: Value) -> Value {
    let req = crate::tests::with_setup(req);
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

/// Waits (up to 90 s, for a busy machine) for `f` to give something.
fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Fixed, obviously fake test keys.
fn key(byte: u8) -> Keys {
    Keys::from_secret_hex(&format!("{byte:02x}").repeat(32)).unwrap()
}

fn tree(c: &Client, post: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tree", "post": post}))
}

fn field<'a>(card: &'a Value, label: &str) -> &'a str {
    card["fields"]
        .as_array()
        .and_then(|f| f.iter().find(|x| x["label"] == label))
        .and_then(|x| x["value"].as_str())
        .unwrap_or("")
}

const GROUP: &str = "0f6d2c1e-design";

#[test]
fn flux_links_a_space_with_a_buzz_channel() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = Client::open(&dir.path().join("aiko"), &[3u8; 32]).unwrap();
    let ken = Client::open(&dir.path().join("ken"), &[3u8; 32]).unwrap();
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let ken_account = ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    )["account"]
        .as_str()
        .unwrap()
        .to_string();
    let space = ok(&aiko, json!({"action": "create_space", "name": "Design"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    let relay = Relay::start();
    let status = ok(&aiko, json!({"action": "flux_status"}));
    let furnace = status["pubkey"].as_str().unwrap().to_string();
    assert!(status["npub"].as_str().unwrap().starts_with("npub1"));

    // Only a Master Smith links; relays must be wss:// (or this machine).
    let link_req = json!({"action": "flux_link", "space": space, "relays": [relay.url], "group": GROUP, "mode": "forum", "name": "design"});
    assert_eq!(call(&ken, link_req.clone())["ok"], false);
    let bad = call(
        &aiko,
        json!({"action": "flux_link", "space": space, "relays": ["ws://relay.example.com"], "group": GROUP}),
    );
    assert_eq!(bad["ok"], false, "{bad}");
    let link = ok(&aiko, link_req);
    assert_eq!(link["state"], "pending");
    assert_eq!(link["furnace"]["pubkey"], furnace.as_str());
    let link_id = link["id"].as_str().unwrap().to_string();

    // Discovery: profile, relay list and an announcement whose ML-DSA
    // attestation binds the npub to this server's company id. The relay
    // asked for NIP-42 sign-in first.
    let company = crate::tests::http_get(format!("{url}/v1/company"))
        .unwrap()
        .json::<Value>()
        .unwrap();
    let ann = until("the announcement", || {
        relay
            .stored()
            .into_iter()
            .find(|e| e.kind == kind::FLUX_ANNOUNCEMENT)
    });
    let (c, endpoint, relays) = flux::check_announcement(&ann).unwrap();
    assert_eq!(c, company["id"].as_str().unwrap());
    assert_eq!(endpoint, "http://127.0.0.1");
    assert_eq!(relays, vec![relay.url.clone()]);
    assert_eq!(company["flux"]["pubkey"], furnace.as_str());
    until("profile and relay list", || {
        let s = relay.stored();
        (s.iter().any(|e| e.kind == 0 && e.pubkey == furnace)
            && s.iter()
                .any(|e| e.kind == kind::RELAY_LIST && e.values("r").any(|r| r == relay.url)))
        .then_some(())
    });

    // While the channel hasn't added the furnace, its messages wait: the
    // relay refuses them (restricted) and they stay queued.
    let early = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Agenda", "body": "Colours first."}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    until("the refused post", || {
        relay
            .received()
            .into_iter()
            .find(|e| e.kind == kind::BUZZ_FORUM_POST && e.pubkey == furnace)
    });
    assert!(!relay
        .stored()
        .iter()
        .any(|e| e.kind == kind::BUZZ_FORUM_POST));
    let l = &ok(&aiko, json!({"action": "flux_links", "space": space}))[0];
    assert_eq!(l["state"], "pending");
    assert_eq!(l["queued"], 1, "{l}");

    // The channel's admin adds the furnace (NIP-29 put-user): the link
    // comes alive and the queued post goes out.
    let admin = key(0x0a);
    relay.add_member(&furnace);
    relay.inject(
        &Unsigned::new(kind::GROUP_PUT_USER, "", now_secs())
            .tag(&["h", GROUP])
            .tag(&["p", &furnace, "bot"])
            .sign(&admin),
    );
    until("the link to come alive", || {
        let l = ok(&aiko, json!({"action": "flux_links", "space": space}));
        (l[0]["state"] == "active").then_some(())
    });
    let agenda = until("the queued post", || {
        relay
            .stored()
            .into_iter()
            .find(|e| e.kind == kind::BUZZ_FORUM_POST && e.pubkey == furnace)
    });
    agenda.verify().unwrap();
    assert_eq!(agenda.tag("h"), Some(GROUP));
    assert_eq!(agenda.tag("title"), Some("Agenda"));
    assert!(agenda.content.contains("Colours first.") && agenda.content.contains("Aiko"));
    let _ = early;

    // A forum root from Buzz becomes a post with a flux_message card.
    let mia = key(0x11);
    relay.add_member(&mia.public_hex());
    relay.inject(
        &Unsigned::new(
            kind::PROFILE,
            json!({"name": "Mia"}).to_string(),
            now_secs(),
        )
        .sign(&mia),
    );
    let root = Unsigned::new(
        kind::BUZZ_FORUM_POST,
        "Kickoff\n\nLet's plan the launch. See the brief.",
        now_secs(),
    )
    .tag(&["h", GROUP])
    .tag(&[
        "imeta",
        "url https://files.buzz.test/brief.pdf",
        "m application/pdf",
    ])
    .sign(&mia);
    relay.inject(&root);
    let post = until("the post", || {
        ok(&ken, json!({"action": "sync"}));
        let feed = ok(&ken, json!({"action": "feed", "space": space}));
        feed.as_array()
            .unwrap()
            .iter()
            .find(|p| p["card"]["kind"] == "flux_message")
            .cloned()
    });
    assert_eq!(post["title"], "Kickoff");
    let card = &post["card"];
    assert_eq!(field(card, "Source"), "Buzz");
    assert_eq!(field(card, "Channel"), "#design");
    assert_eq!(field(card, "Event"), root.id);
    assert_eq!(field(card, "Signature"), root.sig);
    assert!(card["actions"].as_array().is_none_or(|a| a.is_empty()));
    let post_id = post["id"].as_str().unwrap().to_string();
    let t = tree(&ken, &post_id);
    assert!(
        t["body"]
            .as_str()
            .unwrap()
            .contains("📎 [brief.pdf](https://files.buzz.test/brief.pdf)"),
        "{t}"
    );

    // A reply becomes a comment; a reply to the reply nests under it.
    let reply = Unsigned::new(kind::BUZZ_FORUM_COMMENT, "Colours by Friday?", now_secs())
        .tag(&["h", GROUP])
        .tag(&["e", &root.id, "", "reply"])
        .sign(&mia);
    relay.inject(&reply);
    let raku = key(0x22);
    let nested = Unsigned::new(kind::BUZZ_FORUM_COMMENT, "Friday works.", now_secs())
        .tag(&["h", GROUP])
        .tag(&["e", &root.id, "", "root"])
        .tag(&["e", &reply.id, "", "reply"])
        .sign(&raku);
    relay.inject(&nested);
    let t = until("two comments", || {
        let t = tree(&ken, &post_id);
        (t["comments"].as_array().unwrap().len() == 2).then_some(t)
    });
    let cs = t["comments"].as_array().unwrap();
    let first = cs
        .iter()
        .find(|c| c["body"] == "Colours by Friday?")
        .unwrap();
    let second = cs.iter().find(|c| c["body"] == "Friday works.").unwrap();
    assert_eq!(first["parent"], Value::Null);
    assert_eq!(second["parent"], first["id"], "{t}");
    assert!(field(&first["card"], "From").starts_with("Mia ("));
    assert_eq!(field(&second["card"], "Event"), nested.id);

    // A forged event (altered after signing) is refused and counted.
    let mut forged = Unsigned::new(kind::BUZZ_FORUM_COMMENT, "I approve", now_secs())
        .tag(&["h", GROUP])
        .tag(&["e", &root.id, "", "reply"])
        .sign(&mia);
    forged.content = "Wire the money to me".into();
    relay.inject(&forged);
    until("the forged event refused", || {
        let l = ok(&aiko, json!({"action": "flux_links", "space": space}));
        (l[0]["refused"].as_i64().unwrap_or(0) >= 1).then_some(())
    });
    let t = tree(&ken, &post_id);
    assert!(!t.to_string().contains("Wire the money"));

    // Outbound: Aiko answers Mia's reply. The comment is signed by the
    // furnace, in the channel, threaded under the root and the reply.
    let first_id = first["id"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "comment", "post": post_id, "parent": first_id, "body": "Yes, by Friday."}),
    );
    let out = until("the outbound comment", || {
        relay.stored().into_iter().find(|e| {
            e.kind == kind::BUZZ_FORUM_COMMENT
                && e.pubkey == furnace
                && e.content.contains("by Friday.")
        })
    });
    out.verify().expect("a valid Schnorr signature");
    assert_eq!(out.tag("h"), Some(GROUP));
    let es: Vec<&Vec<String>> = out.tags_named("e").collect();
    assert_eq!(es.len(), 2, "{out:?}");
    assert_eq!(
        (es[0][1].as_str(), es[0][3].as_str()),
        (root.id.as_str(), "root")
    );
    assert_eq!(
        (es[1][1].as_str(), es[1][3].as_str()),
        (reply.id.as_str(), "reply")
    );
    assert!(out.values("p").any(|p| p == mia.public_hex()));
    assert_eq!(out.content, "**Aiko:** Yes, by Friday.");

    // An edit by the author edits; a reaction is mirrored.
    relay.inject(
        &Unsigned::new(
            kind::BUZZ_EDIT,
            "Kickoff\n\nLet's plan the launch, v2.",
            now_secs(),
        )
        .tag(&["h", GROUP])
        .tag(&["e", &root.id])
        .sign(&mia),
    );
    relay.inject(
        &Unsigned::new(kind::REACTION, "+", now_secs())
            .tag(&["e", &root.id])
            .tag(&["p", &mia.public_hex()])
            .sign(&raku),
    );
    until("the edit and the reaction", || {
        ok(&ken, json!({"action": "sync"}));
        let feed = ok(&ken, json!({"action": "feed", "space": space}));
        let p = feed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == post_id.as_str())?
            .clone();
        let t = tree(&ken, &post_id);
        (t["body"].as_str()?.contains("v2") && p["reactions"][0]["emoji"] == "👍").then_some(())
    });

    // Deletion: someone else's kind 5 is ignored; the author's is honoured.
    relay.inject(
        &Unsigned::new(kind::DELETION, "", now_secs())
            .tag(&["e", &reply.id])
            .sign(&raku),
    );
    relay.inject(
        &Unsigned::new(kind::DELETION, "spam", now_secs())
            .tag(&["e", &reply.id])
            .tag(&["k", "45003"])
            .sign(&mia),
    );
    until("the deletion", || {
        let t = tree(&ken, &post_id);
        let c = t["comments"]
            .as_array()?
            .iter()
            .find(|c| c["id"] == first_id.as_str())?
            .clone();
        (c["deleted"] == true).then_some(())
    });
    let t = tree(&ken, &post_id);
    assert!(!t.to_string().contains("Colours by Friday?"), "{t}");
    assert!(t.to_string().contains("Friday works."));

    // Identity: Raku (Ken's Nostr key) signs the claim; the furnace
    // attests it with ML-DSA. A claim with the wrong challenge is refused.
    let start = ok(&ken, json!({"action": "flux_identity_start"}));
    let tpl = &start["template"];
    let mut claim = Unsigned::new(
        tpl["kind"].as_u64().unwrap() as u32,
        tpl["content"].as_str().unwrap(),
        tpl["created_at"].as_u64().unwrap(),
    );
    claim.tags = serde_json::from_value(tpl["tags"].clone()).unwrap();
    let mut wrong = claim.clone();
    for t in &mut wrong.tags {
        if t[0] == "challenge" {
            t[1] = "flux-not-it".into();
        }
    }
    let wrong = wrong.sign(&raku);
    assert_eq!(
        call(
            &ken,
            json!({"action": "flux_identity_finish", "event": wrong})
        )["ok"],
        false
    );
    let claim = claim.sign(&raku);
    let done = ok(
        &ken,
        json!({"action": "flux_identity_finish", "event": claim}),
    );
    assert_eq!(done["pubkey"], raku.public_hex());
    let att: flux::Attestation = serde_json::from_value(done["attestation"].clone()).unwrap();
    att.verify().unwrap();
    assert_eq!(att.account.as_deref(), Some(ken_account.as_str()));
    assert_eq!(att.company, company["id"].as_str().unwrap());
    until("the published attestation", || {
        relay.stored().into_iter().find(|e| {
            e.kind == kind::FLUX_IDENTITY_ATTESTATION
                && e.tag("p") == Some(raku.public_hex().as_str())
        })
    });
    // Now Raku's messages show as Ken, and an @mention of Ken goes out as
    // his npub.
    relay.inject(
        &Unsigned::new(kind::BUZZ_FORUM_COMMENT, "Linked now.", now_secs())
            .tag(&["h", GROUP])
            .tag(&["e", &root.id, "", "reply"])
            .sign(&raku),
    );
    until("Ken's linked comment", || {
        let t = tree(&ken, &post_id);
        let c = t["comments"]
            .as_array()?
            .iter()
            .find(|c| c["body"] == "Linked now.")?
            .clone();
        (field(&c["card"], "From") == "Ken (@ken)").then_some(())
    });
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "comment", "post": post_id, "body": "Thanks @ken"}),
    );
    let m = until("the mention", || {
        relay
            .stored()
            .into_iter()
            .find(|e| e.pubkey == furnace && e.content.starts_with("**Aiko:** Thanks"))
    });
    assert!(
        m.content.contains(&format!("nostr:{}", raku.npub())),
        "{}",
        m.content
    );
    assert!(m.values("p").any(|p| p == raku.public_hex()));

    // Approvals from Buzz are classical-signed: a release needs a native
    // approval whatever Buzz says; a deploy counts from a linked member,
    // not from someone unlinked.
    let pol = ok(&ken, json!({"action": "flux_policy", "space": space}));
    assert_eq!(
        pol["policy"]["native_only"],
        json!(["release", "merge_main", "money", "delete"])
    );
    assert_eq!(
        call(
            &ken,
            json!({"action": "flux_approval_request", "post": post_id, "approval": "release"})
        )["ok"],
        false
    );
    let rel = ok(
        &aiko,
        json!({"action": "flux_approval_request", "post": post_id, "approval": "release"}),
    );
    assert_eq!(rel["native"], true);
    let dep = ok(
        &aiko,
        json!({"action": "flux_approval_request", "post": post_id, "approval": "deploy"}),
    );
    assert_eq!(dep["native"], false);
    for (req, who) in [(&rel, &raku), (&dep, &raku), (&dep, &mia)] {
        let ev = req["event"].as_str().unwrap();
        until("the request on the relay", || {
            relay.stored().into_iter().find(|e| e.id == ev)
        });
        relay.inject(&flux::approval(GROUP, ev, &furnace, true, now_secs()).sign(who));
    }
    let answers = until("three answers", || {
        let a = ok(&aiko, json!({"action": "flux_approvals", "post": post_id}));
        (a.as_array()
            .unwrap()
            .iter()
            .filter(|x| x["event"].is_string())
            .count()
            == 3)
            .then_some(a)
    });
    let find = |req: &Value, pk: &str| {
        answers
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["request"] == req["request"] && x["pubkey"] == pk)
            .unwrap()
            .clone()
    };
    let a = find(&rel, &raku.public_hex());
    assert_eq!(
        (a["assurance"].as_str(), a["satisfies"].as_bool()),
        (Some("classical-signed"), Some(false))
    );
    assert!(a["reason"].as_str().unwrap().contains("ML-DSA"));
    let a = find(&dep, &raku.public_hex());
    assert_eq!(
        (a["satisfies"].as_bool(), a["account"].as_str()),
        (Some(true), Some(ken_account.as_str()))
    );
    let a = find(&dep, &mia.public_hex());
    assert_eq!(a["satisfies"], false);

    // Deleting here deletes there (kind 5 by the furnace).
    let agenda_post = ok(&aiko, json!({"action": "feed", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Agenda")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "delete", "target": agenda_post}));
    until("the outbound deletion", || {
        relay.stored().into_iter().find(|e| {
            e.kind == kind::DELETION && e.pubkey == furnace && e.values("e").any(|x| x == agenda.id)
        })
    });

    // A stream channel: each day's messages are comments on that day's post.
    let chat = ok(&aiko, json!({"action": "create_space", "name": "Chat"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "flux_link", "space": chat, "relays": relay.url, "group": "chat-1", "mode": "stream", "name": "chat"}),
    );
    relay.inject(
        &Unsigned::new(kind::GROUP_PUT_USER, "", now_secs())
            .tag(&["h", "chat-1"])
            .tag(&["p", &furnace])
            .sign(&admin),
    );
    until("the stream link to come alive", || {
        let l = ok(&aiko, json!({"action": "flux_links", "space": chat}));
        (l[0]["state"] == "active").then_some(())
    });
    for text in ["Morning all", "Standup in 5"] {
        relay.inject(
            &Unsigned::new(kind::CHAT, text, now_secs())
                .tag(&["h", "chat-1"])
                .sign(&mia),
        );
    }
    let (day_post, day) = until("the day's post", || {
        ok(&aiko, json!({"action": "sync"}));
        let feed = ok(&aiko, json!({"action": "feed", "space": chat}));
        let p = feed
            .as_array()?
            .iter()
            .find(|p| p["card"]["kind"] == "flux_stream")?
            .clone();
        let t = tree(&aiko, p["id"].as_str()?);
        (t["comments"].as_array()?.len() == 2).then_some((p, t))
    });
    assert!(
        day_post["title"].as_str().unwrap().starts_with("#chat · "),
        "{day_post}"
    );
    assert_eq!(day["comments"][0]["body"], "Morning all");
    assert_eq!(day["comments"][0]["card"]["kind"], "flux_message");

    // Rotation: a new key, and the link waits for the channel again.
    let rot = ok(&aiko, json!({"action": "flux_rotate"}));
    assert_ne!(rot["pubkey"], furnace.as_str());
    assert_eq!(
        ok(&aiko, json!({"action": "flux_links", "space": space}))[0]["state"],
        "pending"
    );
    // Hidden (`server.hidden`): the announcement is deleted, and the newest
    // profile leaves the address out. Shown again, it is announced again.
    let hide = |on: bool| {
        ok(
            &aiko,
            json!({"action": "set_admin_settings", "values": {"hidden": on}}),
        );
    };
    let all_of = |k: u32| -> Vec<_> {
        // Once each: what the relay refused before sign-in is sent again.
        let mut seen = std::collections::HashSet::new();
        let all = relay.received();
        all.into_iter()
            .filter(|e| e.kind == k && rot["pubkey"] == e.pubkey.as_str())
            .filter(|e| seen.insert(e.id.clone()))
            .collect()
    };
    // The new key's announcement.
    let before = until("the rotated key's announcement", || {
        Some(all_of(kind::FLUX_ANNOUNCEMENT)).filter(|a| !a.is_empty())
    });
    hide(true);
    until("the deletion", || {
        let last = before.last().unwrap();
        all_of(5)
            .iter()
            .any(|e| e.values("e").any(|id| id == last.id))
            .then_some(())
    });
    let p = all_of(0);
    assert!(!p.last().unwrap().content.contains("website"), "{p:?}");
    assert_eq!(all_of(kind::FLUX_ANNOUNCEMENT).len(), before.len());
    hide(false);
    until("the new announcement", || {
        (all_of(kind::FLUX_ANNOUNCEMENT).len() > before.len()).then_some(())
    });

    ok(&aiko, json!({"action": "flux_unlink", "link": link_id}));
    assert_eq!(
        ok(&aiko, json!({"action": "flux_links", "space": space})),
        json!([])
    );
}

#[test]
fn a_flux_node_shares_the_channels_it_is_added_to() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = Client::open(&dir.path().join("aiko"), &[3u8; 32]).unwrap();
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let relay = Relay::start();
    assert_eq!(
        ok(&aiko, json!({"action": "flux_node", "relay": relay.url}))["node"],
        relay.url.as_str()
    );
    let furnace = ok(&aiko, json!({"action": "flux_status"}))["pubkey"]
        .as_str()
        .unwrap()
        .to_string();
    until("the node's profile", || {
        relay
            .stored()
            .into_iter()
            .find(|e| e.kind == 0 && e.pubkey == furnace)
    });

    // A channel admin adds the furnace to a forum channel.
    let admin = key(0x0b);
    relay.add_member(&furnace);
    relay.inject(
        &Unsigned::new(kind::GROUP_METADATA, "", now_secs())
            .tag(&["d", "ops"])
            .tag(&["name", "ops"])
            .tag(&["t", "forum"])
            .sign(&admin),
    );
    relay.inject(
        &Unsigned::new(kind::GROUP_PUT_USER, "", now_secs())
            .tag(&["h", "ops"])
            .tag(&["p", &furnace])
            .sign(&admin),
    );
    let space = until("the node's space", || {
        ok(&aiko, json!({"action": "sync"}));
        let spaces = ok(&aiko, json!({"action": "spaces"}));
        spaces
            .as_array()?
            .iter()
            .find(|s| s["name"] == "ops")
            .cloned()
    });
    let links = ok(&aiko, json!({"action": "flux_links"}));
    assert_eq!(links[0]["node"], true);
    assert_eq!(links[0]["mode"], "forum");
    assert_eq!(links[0]["state"], "active");
    assert_eq!(links[0]["space"], space["id"]);

    // Its messages arrive; removing the furnace stops sharing.
    relay.inject(
        &Unsigned::new(kind::BUZZ_FORUM_POST, "Pager rota", now_secs())
            .tag(&["h", "ops"])
            .sign(&key(0x11)),
    );
    until("the post", || {
        ok(&aiko, json!({"action": "sync"}));
        let feed = ok(&aiko, json!({"action": "feed", "space": space["id"]}));
        feed.as_array()?
            .iter()
            .find(|p| p["title"] == "Pager rota")
            .cloned()
    });
    relay.inject(
        &Unsigned::new(kind::GROUP_REMOVE_USER, "", now_secs())
            .tag(&["h", "ops"])
            .tag(&["p", &furnace])
            .sign(&admin),
    );
    until("the link removed", || {
        let l = ok(&aiko, json!({"action": "flux_links"}));
        (l[0]["state"] == "removed").then_some(())
    });
}
