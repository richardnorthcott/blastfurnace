// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The test vectors of the protocol spec (docs/spec/vectors.json), made by
//! the reference code from fixed keys and times. Both signature algorithms
//! are deterministic here (Ed25519 always; ML-DSA-65 with the deterministic
//! variant of FIPS 204), so the same inputs always give the same bytes.
//!
//! `blastfurnace-conformance --vectors` prints them, and a test checks that
//! the file in docs/spec matches, so the spec's vectors stay true.

use anyhow::{ensure, Context, Result};
use blastfurnace_proto::capabilities::Capabilities;
use blastfurnace_proto::dht::{self, CompanyRecord};
use blastfurnace_proto::{
    anchor, b64, canonical, derived_id, newer, unb64, Card, CardAction, CardField, CommentKind,
    DeviceKey, Event, Op, PostType, PublicDeviceKey, Signed, SpaceKind, EVENT_CTX,
    PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// A fixed time: 2026-12-17 00:00:00 UTC, in milliseconds.
pub const TS: i64 = 1_797_465_600_000;

/// Canonical JSON inputs: each is parsed and written canonically.
const CANONICAL: &[(&str, &str)] = &[
    (
        "sorted keys, no whitespace",
        r#"{ "b": 1, "a": { "z": [1, "x"], "c": true } }"#,
    ),
    (
        "keys sort by UTF-8 bytes",
        r#"{"é": 1, "aa": 2, "a": 3, "_": 4, "B": 5, "": 6}"#,
    ),
    (
        "UTF-8 byte order, not UTF-16 (differs from RFC 8785)",
        r#"{"🔥": "fire", "\ue000": "private use"}"#,
    ),
    (
        "strings: escapes and raw UTF-8",
        r#"{"s": "line\nbreak \"quoted\" back\\slash tab\t bell\u0007 del\u007f slash/ 日本語 🔥"}"#,
    ),
    (
        "integers, null and booleans",
        r#"[0, -1, 1797465600000, null, true, false, [], {}]"#,
    ),
];

fn key(n: u8) -> DeviceKey {
    let bytes: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(7).wrapping_add(n))
        .collect();
    DeviceKey::from_secret_bytes(&bytes).expect("64 bytes")
}

fn key_vector(name: &str, k: &DeviceKey) -> Value {
    let p = k.public();
    json!({
        "name": name,
        "secret_hex": hex::encode(&k.to_secret_bytes()[..]),
        "public_b64": p.to_b64(),
        "device_id": p.id(),
        "fingerprint": p.fingerprint(),
    })
}

fn event_vector(name: &str, signed: &Signed) -> Value {
    let canonical = String::from_utf8(signed.event.canonical_bytes()).expect("UTF-8");
    json!({
        "name": name,
        "canonical": canonical,
        "id": signed.id,
        "signed": signed,
    })
}

/// What a replica does with a log entry as sent (spec §4.7), given the
/// keys of the devices it knows.
fn verdict(
    entry: &Value,
    keys: &std::collections::HashMap<String, PublicDeviceKey>,
) -> &'static str {
    let signed = &entry["event"];
    let typed = serde_json::from_value::<Signed>(signed.clone());
    let key = keys
        .values()
        .find(|k| signed["event"]["device"] == k.id().as_str());
    let ok = |s: &Signed| key.is_some_and(|k| s.verify(k).is_ok());
    if let Ok(s) = &typed {
        if s.event.id() == s.id {
            return if ok(s) { "apply" } else { "refuse" };
        }
    }
    if key.is_some_and(|k| newer::verify_raw(signed, k).is_ok()) {
        return "keep";
    }
    let kind = signed["event"]["op"]["kind"].as_str().unwrap_or("");
    if typed.is_ok() || newer::known_kind(kind) {
        "refuse"
    } else {
        "keep_unchecked"
    }
}

/// Every vector, as written to docs/spec/vectors.json.
pub fn generate() -> Value {
    let canonical_json: Vec<Value> = CANONICAL
        .iter()
        .map(|(name, input)| {
            let v: Value = serde_json::from_str(input).expect("vector input parses");
            json!({
                "name": name,
                "input": input,
                "canonical": String::from_utf8(canonical::to_vec(&v)).expect("UTF-8"),
            })
        })
        .collect();

    let alice = key(1);
    let bob = key(2);
    let a_dev = alice.public().id();
    let b_dev = bob.public().id();
    let space = "s_0123456789abcdef01234567";
    let post = "p_00000000000000000000000a";

    let ev = |author: &str, device: &str, ts: i64, op: Op| Event {
        v: PROTOCOL_VERSION,
        space: space.into(),
        author: author.into(),
        device: device.into(),
        ts,
        op,
        e2ee: None,
    };
    let create = ev(
        "a_alice0000000000000000001",
        &a_dev,
        TS,
        Op::SpaceCreate {
            name: "Kiln".into(),
            topic: "".into(),
            space_kind: SpaceKind::Closed,
            project: false,
            e2ee: false,
        },
    )
    .sign(&alice);
    let post_ev = ev(
        "a_alice0000000000000000001",
        &a_dev,
        TS + 1_000,
        Op::PostCreate {
            post: post.into(),
            title: "Build fails on main".into(),
            body: "日本語も 🔥\n```\ncargo test\n```".into(),
            post_type: PostType::Question,
            no_bump: false,
            card: Some(Card {
                kind: "build".into(),
                title: "CI #42".into(),
                fields: vec![CardField {
                    label: "State".into(),
                    value: "Failed".into(),
                }],
                actions: vec![CardAction {
                    id: "retry".into(),
                    label: "Retry".into(),
                    action: "forge_action".into(),
                    params: json!({"post": post, "do": "retry"}),
                }],
            }),
        },
    )
    .sign(&alice);
    let comment_ev = ev(
        "a_bob000000000000000000002",
        &b_dev,
        TS + 2_000,
        Op::CommentCreate {
            comment: "c_00000000000000000000000b".into(),
            post: post.into(),
            parent: None,
            body: "Works for me after a clean build.".into(),
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: None,
        },
    )
    .sign(&bob);
    let task_ev = ev(
        "a_bob000000000000000000002",
        &b_dev,
        TS + 3_000,
        Op::TaskSet {
            task: "t_00000000000000000000000c".into(),
            post: post.into(),
            comment: None,
            title: "Fix the build".into(),
            owner: Some("a_bob000000000000000000002".into()),
            due: Some(TS + 86_400_000),
            status: blastfurnace_proto::TaskStatus::Doing,
            priority: 2,
            labels: vec!["ci".into()],
            start: Some(TS),
            milestone: None,
            depends_on: Some(vec![blastfurnace_proto::TaskDep {
                task: "t_00000000000000000000000d".into(),
                lag_days: 1,
            }]),
            clear: vec![],
            work: Default::default(),
            estimate_minutes: None,
        },
    )
    .sign(&bob);

    // Entries a replica can't read (spec §4.7).
    let as_sent = |e: &Signed| serde_json::to_value(e).expect("event");
    let raw_event = json!({"v": PROTOCOL_VERSION, "space": space, "author": "a_alice0000000000000000001",
        "device": a_dev, "ts": TS + 4_000});
    let with_op = |op: Value| {
        let mut e = raw_event.clone();
        e["op"] = op;
        newer::sign_raw(e, &alice)
    };
    let mut altered = as_sent(&post_ev);
    altered["event"]["op"]["title"] = json!("Build passes on main");
    let mut renamed = as_sent(&comment_ev);
    renamed["event"]["op"]["kind"] = json!("hologram_set");
    let mut padded = as_sent(&comment_ev);
    padded["event"]["op"]["mood"] = json!("cheerful");
    let entry = |name: &str, seq: i64, e: Value, verdict: &str| json!({"name": name, "entry": {"seq": seq, "event": e}, "verdict": verdict});
    let newer_entries = vec![
        entry("an ordinary entry", 10, as_sent(&comment_ev), "apply"),
        entry(
            "an op kind from a newer version",
            11,
            with_op(json!({"kind": "hologram_set", "hologram": "h_1", "title": "Kiln"})),
            "keep",
        ),
        entry(
            "a known kind with a member from a newer version",
            12,
            with_op(json!({"kind": "delete", "target": post, "reason": "duplicate"})),
            "keep",
        ),
        entry("a known kind altered by the host", 13, altered, "refuse"),
        entry(
            "a known kind renamed by the host to an unknown one",
            14,
            renamed,
            "keep_unchecked",
        ),
        entry(
            "a member the host added, which nobody signed",
            15,
            padded,
            "apply",
        ),
    ];

    // Anchoring: three threads in one batch.
    let threads: Vec<(String, i64, Vec<String>)> = vec![
        (
            post.into(),
            7,
            vec![post_ev.id.clone(), comment_ev.id.clone()],
        ),
        (
            "p_00000000000000000000000e".into(),
            7,
            vec![create.id.clone()],
        ),
        (
            "p_00000000000000000000000f".into(),
            9,
            vec![task_ev.id.clone()],
        ),
    ];
    let leaves: Vec<[u8; 32]> = threads
        .iter()
        .map(|(p, upto, ids)| anchor::leaf(p, *upto, &anchor::thread_hash(ids)))
        .collect();
    let (root, proofs) = anchor::tree(&leaves);
    let anchor_threads: Vec<Value> = threads
        .iter()
        .zip(&leaves)
        .zip(&proofs)
        .map(|(((p, upto, ids), leaf), proof)| {
            json!({
                "post": p,
                "upto_seq": upto,
                "event_ids": ids,
                "thread": hex::encode(anchor::thread_hash(ids)),
                "leaf": hex::encode(leaf),
                "proof": proof,
            })
        })
        .collect();

    // Discovery: a company record from a fixed key at a fixed time.
    let company = key(3);
    let record = CompanyRecord::new(
        &company,
        "Blue Kiln, Inc.",
        vec!["https://blastfurnace.bluekiln.example".into()],
        1,
        TS,
    );
    let names: Vec<Value> = [
        "Blue Kiln, Inc.",
        "BLUE KILN",
        "株式会社エンフォー",
        "Enfour Labs",
    ]
    .iter()
    .map(|n| json!({"name": n, "normalized": dht::normalize_name(n), "key": dht::name_key(n)}))
    .collect();

    let record_bytes = {
        let mut unsigned = serde_json::to_value(&record).expect("record");
        unsigned["sig"] = json!("");
        String::from_utf8(canonical::to_vec(&unsigned)).expect("UTF-8")
    };
    let dns_txt = format!(
        "v=blastfurnace1 id={} url=https://blastfurnace.bluekiln.example",
        dht::company_id(&company.public())
    );
    let caps = Capabilities::new(
        "example-server/1.0.0",
        [("posts", 1), ("comments", 1), ("tasks", 1), ("cards", 1)],
    );

    json!({
        "description": "Blastfurnace Protocol 1.0 draft test vectors. Made by the reference code; regenerate with `blastfurnace-conformance --vectors`. Bytes are hex unless named _b64 (base64url, no padding).",
        "protocol_version": PROTOCOL_VERSION,
        "canonical_json": canonical_json,
        "derived_ids": [
            {"prefix": "c", "parts": ["p_new", "c_old"], "id": derived_id("c", &["p_new", "c_old"])},
        ],
        "keys": [key_vector("alice", &alice), key_vector("bob", &bob), key_vector("company", &company)],
        "signature": {
            "context": String::from_utf8_lossy(EVENT_CTX),
            "key": "alice",
            "message_utf8": "hello",
            "signature_b64": b64(&alice.sign(EVENT_CTX, b"hello")),
        },
        "events": [
            event_vector("space_create", &create),
            event_vector("post_create with a card", &post_ev),
            event_vector("comment_create by another device", &comment_ev),
            event_vector("task_set with plan fields", &task_ev),
        ],
        "newer_entries": newer_entries,
        "anchor": {
            "threads": anchor_threads,
            "root": hex::encode(root),
            "payload": hex::encode(anchor::payload(&root)),
        },
        "company_record": {
            "key": "company",
            "company_id": dht::company_id(&company.public()),
            "record": record,
            "signed_bytes": record_bytes,
            "verify_at": TS + 1,
        },
        "name_keys": names,
        "dns_txt": {
            "record": dns_txt,
        },
        "capabilities": {
            "document": caps,
        },
    })
}

/// Checks a vectors document with the reference code, independently of how
/// it was made: canonical forms, ids, signatures, anchor proofs, the company
/// record and the capability digest.
pub fn verify(v: &Value) -> Result<usize> {
    let mut n = 0;
    for c in v["canonical_json"].as_array().context("canonical_json")? {
        let input: Value = serde_json::from_str(c["input"].as_str().context("input")?)?;
        ensure!(
            canonical::to_vec(&input) == c["canonical"].as_str().context("canonical")?.as_bytes(),
            "canonical form of {}",
            c["name"]
        );
        n += 1;
    }
    let keys: std::collections::HashMap<String, PublicDeviceKey> = v["keys"]
        .as_array()
        .context("keys")?
        .iter()
        .map(|k| {
            let secret = hex::decode(k["secret_hex"].as_str().unwrap_or_default())?;
            let dk = DeviceKey::from_secret_bytes(&secret)?;
            let p = PublicDeviceKey::from_b64(k["public_b64"].as_str().unwrap_or_default())?;
            ensure!(dk.public() == p, "public key of {}", k["name"]);
            ensure!(p.id() == k["device_id"], "device id of {}", k["name"]);
            ensure!(
                p.fingerprint() == k["fingerprint"],
                "fingerprint of {}",
                k["name"]
            );
            Ok((k["name"].as_str().unwrap_or_default().to_string(), p))
        })
        .collect::<Result<_>>()?;
    n += keys.len();
    let sig = &v["signature"];
    keys.get(sig["key"].as_str().unwrap_or_default())
        .context("signature key")?
        .verify(
            sig["context"].as_str().unwrap_or_default().as_bytes(),
            sig["message_utf8"].as_str().unwrap_or_default().as_bytes(),
            &unb64(sig["signature_b64"].as_str().unwrap_or_default())?,
        )?;
    n += 1;
    for e in v["events"].as_array().context("events")? {
        let s: Signed = serde_json::from_value(e["signed"].clone())?;
        let want = e["canonical"].as_str().context("canonical")?;
        ensure!(
            s.event.canonical_bytes() == want.as_bytes(),
            "canonical bytes of {}",
            e["name"]
        );
        ensure!(
            canonical::to_vec(&e["signed"]["event"]) == want.as_bytes(),
            "the event as written is already canonical: {}",
            e["name"]
        );
        let id = format!("e_{}", b64(&Sha256::digest(want.as_bytes())));
        ensure!(id == s.id && id == e["id"], "id of {}", e["name"]);
        let key = keys
            .values()
            .find(|k| k.id() == s.event.device)
            .context("the event's device is one of the keys")?;
        s.verify(key)?;
        n += 1;
    }
    for e in v["newer_entries"].as_array().context("newer_entries")? {
        ensure!(
            verdict(&e["entry"], &keys) == e["verdict"],
            "verdict on {}",
            e["name"]
        );
        n += 1;
    }
    let a = &v["anchor"];
    let root: [u8; 32] = hex::decode(a["root"].as_str().unwrap_or_default())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("root is 32 bytes"))?;
    for t in a["threads"].as_array().context("threads")? {
        let ids: Vec<String> = serde_json::from_value(t["event_ids"].clone())?;
        let th = anchor::thread_hash(&ids);
        ensure!(hex::encode(th) == t["thread"], "thread hash");
        let leaf = anchor::leaf(
            t["post"].as_str().unwrap_or_default(),
            t["upto_seq"].as_i64().unwrap_or_default(),
            &th,
        );
        ensure!(hex::encode(leaf) == t["leaf"], "leaf");
        let proof: Vec<anchor::Step> = serde_json::from_value(t["proof"].clone())?;
        ensure!(anchor::verify(&leaf, &proof, &root), "proof");
        n += 1;
    }
    ensure!(
        hex::encode(anchor::payload(&root)) == a["payload"],
        "payload"
    );
    let cr = &v["company_record"];
    let record: CompanyRecord = serde_json::from_value(cr["record"].clone())?;
    record.verify(cr["verify_at"].as_i64().unwrap_or_default())?;
    ensure!(record.id == cr["company_id"], "company id");
    let mut unsigned = cr["record"].clone();
    unsigned["sig"] = json!("");
    ensure!(
        canonical::to_vec(&unsigned) == cr["signed_bytes"].as_str().unwrap_or_default().as_bytes(),
        "company record signed bytes"
    );
    n += 1;
    for k in v["name_keys"].as_array().context("name_keys")? {
        let name = k["name"].as_str().unwrap_or_default();
        ensure!(
            dht::normalize_name(name) == k["normalized"],
            "normalized {name}"
        );
        ensure!(dht::name_key(name) == k["key"], "name key {name}");
        n += 1;
    }
    let (id, urls) = dht::parse_dns(v["dns_txt"]["record"].as_str().unwrap_or_default())
        .context("DNS TXT record")?;
    ensure!(id == cr["company_id"] && urls.len() == 1, "DNS TXT");
    let doc = &v["capabilities"]["document"];
    let mut no_digest = doc.clone();
    no_digest["digest"] = json!("");
    let caps = Capabilities::from_json(&no_digest)?;
    ensure!(caps.digest == doc["digest"], "capability digest");
    for d in v["derived_ids"].as_array().context("derived_ids")? {
        let parts: Vec<String> = serde_json::from_value(d["parts"].clone())?;
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        ensure!(
            derived_id(d["prefix"].as_str().unwrap_or_default(), &parts) == d["id"],
            "derived id"
        );
    }
    Ok(n + 2)
}
