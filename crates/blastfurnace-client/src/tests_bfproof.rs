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
