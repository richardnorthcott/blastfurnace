// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Acceptance test 03, end to end: a thread of real signed events is
//! anchored on two test networks, exported as a `.bfproof`, and checked
//! without its server. Altered events, a wrong network and an invalid
//! path are refused, each receipt on its own.

use crate::tests::{client, ok, start_server};
use blastfurnace_proto::anchor as pa;
use blastfurnace_server::anchor::{
    self as sa, AnchorProvider, Capabilities, Chain, Request, Status, Submitted,
};
use serde_json::{json, Value};
use std::sync::Mutex;

/// A test network: Bitcoin-style evidence for `bch`, an Algorand note for
/// `algorand`.
struct TestNet {
    chain: String,
    network: String,
    sent: Mutex<Vec<(String, Vec<u8>)>>,
}

impl AnchorProvider for TestNet {
    fn provider_id(&self) -> &str {
        "test"
    }
    fn network_id(&self) -> String {
        format!("{}:{}", self.chain, self.network)
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            verify: true,
        }
    }
    fn submit(&self, req: &Request) -> Submitted {
        let txid = if self.chain == "bch" {
            pa::bitcoin_example(&req.payload()).0
        } else {
            format!("ALGO{}", hex::encode(&req.root[..8]).to_uppercase())
        };
        self.sent
            .lock()
            .unwrap()
            .push((txid.clone(), req.payload()));
        Submitted::Sent(txid)
    }
    fn status(&self, _req: &Request, txid: Option<&str>) -> Status {
        use base64::Engine;
        let sent = self.sent.lock().unwrap();
        let Some((_, p)) = sent.iter().find(|(t, _)| Some(t.as_str()) == txid) else {
            return Status::NotFound;
        };
        if self.chain == "bch" {
            let (_, mut ev) = pa::bitcoin_example(p);
            ev["confirmations"] = json!(6);
            ev["network"] = json!(self.network);
            Status::Found(ev)
        } else {
            Status::Found(
                json!({"round": 4242, "genesis_hash": "SGO1GKSzyE7IEPItTxCByw9x8FmnrCDexi9/cOUJOiI=",
                "note": base64::engine::general_purpose::STANDARD.encode(p)}),
            )
        }
    }
}

#[test]
fn a_thread_is_exported_and_checked_without_its_server() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Decisions"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(&aiko, json!({"action": "post", "space": space, "title": "Choose the supplier", "body": "Two quotes"}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Go with Kato Steel"}),
    );
    let gone = ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "a typo"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "delete", "target": gone}));
    ok(&aiko, json!({"action": "sync"}));
    let marked = ok(&aiko, json!({"action": "anchor", "post": post}));
    let upto = marked["upto_seq"].as_i64().unwrap();
    assert!(marked["events"].as_i64().unwrap() >= 4, "{marked}");

    // The host's side: two destinations, run by the test networks.
    let store = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let cfg = sa::Config {
        command: "unused".into(),
        multi_chain: true,
        second: Some(Chain {
            command: "unused".into(),
            network: "testnet".into(),
            ..sa::algorand()
        }),
        ..sa::Config::default()
    };
    sa::set_config(&store, &cfg).unwrap();
    let nets: Vec<TestNet> = [("bch", "mainnet"), ("algorand", "testnet")]
        .into_iter()
        .map(|(c, n)| TestNet {
            chain: c.into(),
            network: n.into(),
            sent: Mutex::new(vec![]),
        })
        .collect();
    let nets = std::sync::Arc::new(nets);
    let n2 = nets.clone();
    let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
        // Each round gets a view sharing what that network has seen.
        Some(Box::new(Shared(n2.clone(), usize::from(c.chain != "bch"))))
    };
    sa::tick_with(&store, &providers, true).unwrap();
    store
        .conn()
        .execute("UPDATE srv_anchor_publications SET checked_at = NULL", [])
        .unwrap();
    sa::tick_with(&store, &providers, false).unwrap();
    drop(store);

    // Through the API: the old fields and the receipts.
    let a = ok(&aiko, json!({"action": "anchors", "post": post}));
    let snap = &a["anchors"][0];
    assert_eq!(snap["state"], "anchored", "{a}");
    assert_eq!(snap["proof_version"], 1);
    let states: Vec<&str> = snap["receipts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, vec!["finalized", "finalized"]);
    let v = ok(&aiko, json!({"action": "anchor_verify", "post": post}));
    assert_eq!(v["anchors"][0]["verified"]["verified_receipts"], 2, "{v}");

    // The package, with signed events, checked on its own.
    let http = crate::tests::http();
    let sess = aiko.session().unwrap().unwrap();
    let pkg: Value = http
        .get(format!(
            "{url}/v1/anchor/export?post={post}&upto_seq={upto}&events=true"
        ))
        .bearer_auth(&sess.token)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(pkg["bfproof"], 1, "{pkg}");
    let r = pa::check_bfproof(&pkg);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["verified_receipts"], 2);
    assert_eq!(r["origin"]["checked"], true);
    assert_eq!(r["events"]["redacted"], 1, "{r}");
    assert!(r["events"]["signed_ok"].as_i64().unwrap() >= 3);
    assert_eq!(
        r["events"]["authors_by_signature"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(r["cannot_check"].to_string().contains("look it up"));
    // The server's identity is public and the same.
    let ident: Value = http
        .get(format!("{url}/v1/server/identity"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(ident["server_id"], pkg["origin"]["server_id"]);

    // The same check in the app, offline, from a file and from JSON.
    let path = dir.path().join("decision.bfproof");
    std::fs::write(&path, serde_json::to_vec(&pkg).unwrap()).unwrap();
    let offline = client(&dir, "offline");
    let c = ok(
        &offline,
        json!({"action": "bfproof_check", "file": path.to_str().unwrap()}),
    );
    assert_eq!(c["ok"], true, "{c}");
    let c = ok(
        &offline,
        json!({"action": "bfproof_check", "json": pkg.to_string()}),
    );
    assert_eq!(c["verified_receipts"], 2);
    crate::tests::err(&offline, json!({"action": "bfproof_check", "json": "{}"}));

    // Altered events.
    let mut bad = pkg.clone();
    let i = bad["events"]
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e["event"]["op"]["body"] == "Go with Kato Steel")
        .unwrap();
    bad["events"][i]["event"]["op"]["body"] = json!("Go with Mori Metals");
    let r = pa::check_bfproof(&bad);
    assert_eq!(r["ok"], false);
    assert!(r["problems"].to_string().contains("don't check"), "{r}");
    // A wrong network: that receipt fails, the other still stands.
    let mut bad = pkg.clone();
    let ai = bad["receipts"]
        .as_array()
        .unwrap()
        .iter()
        .position(|x| x["chain"] == "algorand")
        .unwrap();
    bad["receipts"][ai]["network_id"] = json!("algorand:mainnet");
    let r = pa::check_bfproof(&bad);
    assert_eq!(r["receipts"][ai]["verified"], false);
    assert_eq!(r["verified_receipts"], 1);
    // An invalid path.
    let mut bad = pkg.clone();
    bad["proof"] = json!([{"left": true, "hash": "00".repeat(32)}]);
    assert_eq!(pa::check_bfproof(&bad)["proof_reaches_root"], false);
    // Outsiders get nothing.
    let other = client(&dir, "ken");
    ok(
        &other,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    let ks = other.session().unwrap().unwrap();
    let st = http
        .get(format!(
            "{url}/v1/anchor/export?post={post}&upto_seq={upto}"
        ))
        .bearer_auth(&ks.token)
        .send()
        .unwrap()
        .status();
    assert_eq!(st.as_u16(), 404);
}

/// Shares one test network between rounds.
struct Shared(std::sync::Arc<Vec<TestNet>>, usize);
impl AnchorProvider for Shared {
    fn provider_id(&self) -> &str {
        "test"
    }
    fn network_id(&self) -> String {
        self.0[self.1].network_id()
    }
    fn capabilities(&self) -> Capabilities {
        self.0[self.1].capabilities()
    }
    fn submit(&self, req: &Request) -> Submitted {
        self.0[self.1].submit(req)
    }
    fn status(&self, req: &Request, txid: Option<&str>) -> Status {
        self.0[self.1].status(req, txid)
    }
}

/// The admin sees the Algorand account to fund, never its key file's
/// place, and saving the settings back keeps the machine's own settings.
#[test]
fn the_admin_sees_the_wallet_to_fund() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let kf = dir.path().join("algo.key");
    let addr = blastfurnace_server::algorand::new_key(&kf).unwrap();
    let store = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let cfg = sa::Config {
        multi_chain: true,
        second: Some(Chain {
            network: "testnet".into(),
            algod: "http://127.0.0.1:9".into(),
            key_file: kf.to_str().unwrap().into(),
            ..sa::algorand()
        }),
        ..sa::Config::default()
    };
    sa::set_config(&store, &cfg).unwrap();
    let a = ok(&aiko, json!({"action": "admin_anchor"}));
    assert_eq!(a["wallets"][0]["address"], addr.as_str(), "{a}");
    assert_eq!(a["wallets"][0]["network_id"], "algorand:testnet");
    assert!(a["wallets"][0]["error"].is_string());
    assert!(!a.to_string().contains("algo.key"), "{a}");
    ok(
        &aiko,
        json!({"action": "set_admin_anchor", "every_minutes": 30}),
    );
    let now = sa::config(&store).unwrap();
    assert_eq!(now.every_minutes, 30);
    let second = now.second.unwrap();
    assert_eq!(second.key_file, kf.to_str().unwrap());
    assert_eq!(second.algod, "http://127.0.0.1:9");
}

/// The whole round trip on Algorand TestNet, by hand only
/// (BLASTFURNACE_ALGOD, BLASTFURNACE_ALGORAND_KEY_FILE, a funded account):
/// a thread is published by the built-in provider, found in a block, its
/// evidence checked, exported and checked offline.
#[test]
#[ignore]
fn live_testnet_round_trip() {
    let (Ok(algod), Ok(kf)) = (
        std::env::var("BLASTFURNACE_ALGOD"),
        std::env::var("BLASTFURNACE_ALGORAND_KEY_FILE"),
    ) else {
        return;
    };
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Decisions"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(&aiko, json!({"action": "post", "space": space, "title": "TestNet round trip", "body": "Proved on Algorand TestNet"}))["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Agreed"}),
    );
    let upto = ok(&aiko, json!({"action": "anchor", "post": post}))["upto_seq"]
        .as_i64()
        .unwrap();
    let store = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let cfg = sa::Config {
        chain: "algorand".into(),
        network: "testnet".into(),
        every_minutes: 5,
        algod,
        key_file: kf,
        ..sa::Config::default()
    };
    sa::set_config(&store, &cfg).unwrap();
    println!("wallets: {}", json!(sa::wallets(&cfg)));
    sa::tick_with(&store, &sa::command_providers, true).unwrap();
    let mut state = String::new();
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_secs(3));
        store
            .conn()
            .execute("UPDATE srv_anchor_publications SET checked_at = NULL", [])
            .unwrap();
        sa::tick_with(&store, &sa::command_providers, false).unwrap();
        state = store
            .conn()
            .query_row("SELECT state || ' ' || COALESCE(txid, '') || ' ' || COALESCE(error, '') FROM srv_anchor_publications", [], |r| r.get(0))
            .unwrap();
        if state.starts_with("finalized") {
            break;
        }
    }
    println!("publication: {state}");
    assert!(state.starts_with("finalized"), "{state}");
    drop(store);
    let a = ok(&aiko, json!({"action": "anchor_verify", "post": post}));
    println!("verify: {}", a["anchors"][0]["verified"]["summary"]);
    let pkg = ok(
        &aiko,
        json!({"action": "anchor_export", "post": post, "upto_seq": upto, "events": true}),
    );
    let path = std::env::temp_dir().join("blastfurnace-testnet-round-trip.bfproof");
    std::fs::write(&path, serde_json::to_vec_pretty(&pkg).unwrap()).unwrap();
    let offline = client(&dir, "offline");
    let c = ok(
        &offline,
        json!({"action": "bfproof_check", "file": path.to_str().unwrap()}),
    );
    println!(
        "offline: ok {} receipts {} cannot_check {}",
        c["ok"], c["verified_receipts"], c["cannot_check"]
    );
    println!("receipt: {}", c["receipts"][0]);
    assert_eq!(c["ok"], true, "{c}");
}

/// Two test networks (or none), with a round to run on them.
fn chain_of(store: &blastfurnace_engine::Store) -> std::sync::Arc<Vec<TestNet>> {
    sa::set_config(
        store,
        &sa::Config {
            command: "unused".into(),
            ..sa::Config::default()
        },
    )
    .unwrap();
    std::sync::Arc::new(vec![TestNet {
        chain: "bch".into(),
        network: "mainnet".into(),
        sent: Mutex::new(vec![]),
    }])
}

fn round(store: &blastfurnace_engine::Store, nets: &std::sync::Arc<Vec<TestNet>>) {
    let n = nets.clone();
    let providers = move |_: &Chain| -> Option<Box<dyn AnchorProvider>> {
        Some(Box::new(Shared(n.clone(), 0)))
    };
    sa::tick_with(store, &providers, true).unwrap();
    store
        .conn()
        .execute("UPDATE srv_anchor_publications SET checked_at = NULL", [])
        .unwrap();
    // Not due: only checks what's settling.
    sa::tick_with(store, &providers, false).unwrap();
}

/// `anchoring.switches`: off, marked and every thread, per space and per
/// section of a desk, with proofs made before a switch still checking.
#[test]
fn proofs_are_switched_per_space_and_section() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let text = |v: &Value, k: &str| v[k].as_str().unwrap().to_string();
    let space_of = |name: &str| {
        text(
            &ok(&aiko, json!({"action": "create_space", "name": name})),
            "space",
        )
    };
    let post_in = |space: &str, title: &str| {
        text(
            &ok(
                &aiko,
                json!({"action": "post", "space": space, "title": title, "body": "words"}),
            ),
            "post",
        )
    };
    let (work, desk) = (space_of("Work"), space_of("Support"));
    ok(
        &aiko,
        json!({"action": "add_member", "space": work, "handle": "ken"}),
    );
    let old = post_in(&work, "Before any switch");
    let store = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let nets = chain_of(&store);

    // As before the switches: only what someone marks.
    let st = ok(&aiko, json!({"action": "anchor_settings", "space": work}));
    assert_eq!(
        (&st["settings"]["mode"], &st["settings"]["set_on"]),
        (&json!("marked"), &json!("server")),
        "{st}"
    );
    round(&store, &nets);
    assert!(nets[0].sent.lock().unwrap().is_empty());
    let upto = ok(&aiko, json!({"action": "anchor", "post": old}))["upto_seq"]
        .as_i64()
        .unwrap();
    round(&store, &nets);
    assert_eq!(nets[0].sent.lock().unwrap().len(), 1);

    // A snapshot marked, then proofs off before its batch: it waits.
    let late = post_in(&work, "Marked, then off");
    ok(&aiko, json!({"action": "anchor", "post": late}));
    // Only admins switch.
    ok(&ken, json!({"action": "sync"}));
    let e = crate::tests::err(
        &ken,
        json!({"action": "anchor_set", "space": work, "mode": "off"}),
    );
    assert!(e.to_string().contains("admin"), "{e}");
    crate::tests::err(
        &aiko,
        json!({"action": "anchor_set", "space": work, "mode": "sometimes"}),
    );
    ok(
        &aiko,
        json!({"action": "anchor_set", "space": work, "mode": "off", "note": "client asked"}),
    );
    let e = crate::tests::err(&aiko, json!({"action": "anchor", "post": old}));
    assert!(
        e.to_string()
            .contains("off for this space, set by @aiko on 20"),
        "{e}"
    );
    round(&store, &nets);
    assert_eq!(nets[0].sent.lock().unwrap().len(), 1, "nothing new written");
    let a = ok(&aiko, json!({"action": "anchors", "post": late}));
    assert_eq!(a["anchors"][0]["held"], true, "{a}");
    assert_eq!(a["proofs"]["mode"], "off");
    assert_eq!(a["proofs"]["note"], "client asked");
    assert_eq!(a["switches"][0]["mode"], "off");

    // The proof made before still checks, and says when they went off.
    let pkg = |post: &str, upto: i64| {
        ok(
            &aiko,
            json!({"action": "anchor_export", "post": post, "upto_seq": upto, "events": true}),
        )
    };
    let p = pkg(&old, upto);
    let r = pa::check_bfproof(&p);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["switches"][0]["mode"], "off");
    assert_eq!(r["switches"][0]["signed"], true);
    // A changed switch in the package is found.
    let mut bad = p.clone();
    bad["switches"]["signed"][0]["event"]["ts"] = json!(5);
    let r = pa::check_bfproof(&bad);
    assert_eq!(r["ok"], false);
    assert!(r["problems"].to_string().contains("proofs switch"), "{r}");
    // Nothing to export says why.
    let e = crate::tests::err(
        &aiko,
        json!({"action": "anchor_export", "post": late, "upto_seq": 1}),
    );
    assert!(e.to_string().contains("proofs are off"), "{e}");

    // On for every thread: what waited goes on, and each thread follows,
    // with the same hash the slow reading of the whole log gives.
    let c1 = text(
        &ok(
            &aiko,
            json!({"action": "comment", "post": late, "body": "one"}),
        ),
        "comment",
    );
    ok(
        &aiko,
        json!({"action": "comment", "post": late, "parent": c1, "body": "two"}),
    );
    ok(
        &aiko,
        json!({"action": "react", "target": c1, "emoji": "👍"}),
    );
    let branch = text(
        &ok(
            &aiko,
            json!({"action": "branch", "post": late, "comment": c1, "title": "Split off", "move": true}),
        ),
        "post",
    );
    ok(&aiko, json!({"action": "delete", "target": c1}));
    ok(
        &aiko,
        json!({"action": "anchor_set", "space": work, "mode": "all"}),
    );
    round(&store, &nets);
    for post in [&old, &late, &branch] {
        let v = ok(&aiko, json!({"action": "anchor_verify", "post": post}));
        for a in v["anchors"].as_array().unwrap() {
            assert_eq!(a["verified"]["thread_matches"], true, "{v}");
            assert_eq!(a["verified"]["verified_receipts"], 1, "{v}");
        }
        let last = v["anchors"].as_array().unwrap().last().unwrap()["upto_seq"]
            .as_i64()
            .unwrap();
        assert_eq!(pa::check_bfproof(&pkg(post, last))["ok"], true);
    }
    // `old` has a snapshot already and nothing new on it.
    let count = |post: &str| {
        ok(&aiko, json!({"action": "anchors", "post": post}))["anchors"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!((count(&old), count(&late), count(&branch)), (1, 2, 1));
    // Nothing changed: nothing written. A comment: only that thread.
    let n = nets[0].sent.lock().unwrap().len();
    round(&store, &nets);
    assert_eq!(nets[0].sent.lock().unwrap().len(), n);
    ok(
        &aiko,
        json!({"action": "comment", "post": old, "body": "more"}),
    );
    round(&store, &nets);
    assert_eq!(nets[0].sent.lock().unwrap().len(), n + 1);
    assert_eq!((count(&old), count(&late)), (2, 2));
    let st = ok(&aiko, json!({"action": "anchor_settings", "space": work}));
    assert_eq!(
        st["threads"],
        json!({"all": 3, "with_proof": 3, "waiting": 0})
    );
    assert_eq!(st["history"].as_array().unwrap().len(), 2);
    assert_eq!(st["can_set"], true);

    // A desk: The Counter off, The Forecourt every thread, the rest of
    // the space as the server's default.
    ok(
        &aiko,
        json!({"action": "add_member", "space": desk, "handle": "furnace", "role": "agent"}),
    );
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": desk, "slug": "help", "name": "Help", "open": true, "forecourt": true}),
    );
    let (private, public, plain) = (
        post_in(&desk, "A ticket"),
        post_in(&desk, "A topic"),
        post_in(&desk, "Staff notes"),
    );
    for (i, (p, on)) in [(&private, 0), (&public, 1)].into_iter().enumerate() {
        store
            .conn()
            .execute(
                "INSERT INTO srv_tickets(id, space, number, post, token_hash, name, email, kind, subject, status, priority, public, created_at, updated_at, sla_due)
                 VALUES ('tk' || ?1, ?2, ?1, ?3, 'h' || ?1, 'n', 'e@example.org', 'question', 's', 'new', 'normal', ?4, 1, 1, 1)",
                rusqlite::params![i as i64, desk, p, on],
            )
            .unwrap();
    }
    for (section, mode) in [("counter", "off"), ("forecourt", "all")] {
        ok(
            &aiko,
            json!({"action": "anchor_set", "space": desk, "section": section, "mode": mode}),
        );
    }
    let e = crate::tests::err(&aiko, json!({"action": "anchor", "post": private}));
    assert!(e.to_string().contains("The Counter"), "{e}");
    ok(&aiko, json!({"action": "anchor", "post": plain}));
    round(&store, &nets);
    assert_eq!((count(&private), count(&public), count(&plain)), (0, 1, 1));
    let st = ok(&aiko, json!({"action": "anchor_settings", "space": desk}));
    assert_eq!(st["sections"]["counter"]["mode"], "off");
    assert_eq!(st["sections"]["forecourt"]["set_on"], "forecourt");
    assert_eq!(st["settings"]["own"], Value::Null);
    let p = ok(&aiko, json!({"action": "anchors", "post": private}));
    assert_eq!(p["proofs"]["section"], "counter");
    assert_eq!(p["switches"].as_array().unwrap().len(), 1, "{p}");

    // The server's default, and a portfolio in one go.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"anchor_default": "off"}}),
    );
    let e = crate::tests::err(&aiko, json!({"action": "anchor", "post": plain}));
    assert!(e.to_string().contains("on this server"), "{e}");
    let pf = text(
        &ok(
            &aiko,
            json!({"action": "set_portfolio", "name": "All", "spaces": [work, desk]}),
        ),
        "portfolio",
    );
    let r = ok(
        &aiko,
        json!({"action": "anchor_set", "portfolio": pf, "mode": "default"}),
    );
    assert_eq!(r["set"].as_array().unwrap().len(), 2, "{r}");
    let st = ok(&aiko, json!({"action": "anchor_settings", "space": work}));
    assert_eq!(
        (&st["settings"]["mode"], &st["settings"]["set_on"]),
        (&json!("off"), &json!("server"))
    );
    // Outsiders see nothing.
    let e = crate::tests::err(&ken, json!({"action": "anchor_settings", "space": desk}));
    assert!(e.to_string().contains("not found"), "{e}");
}
