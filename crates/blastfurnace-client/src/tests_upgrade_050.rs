// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A server database written by the 0.5.0 release
//! (`crates/blastfurnace-server/tests/fixtures/server-0.5.0.sqlcipher`, see
//! its README) opened by today's server: accounts, a thread of events
//! signed by 0.5.0 clients, a task, a list, a calendar entry and feed, an
//! invite and an anchored batch all still work, and the anchor gets its
//! receipt.

use crate::tests::{client, ok, start_server_on};
use serde_json::json;

const POST: &str = "p_f15b2ad088990ab2d3373318";
const SPACE: &str = "s_7b4dc3b87552eb687e32a4a6";

#[test]
fn a_0_5_0_server_upgrades_in_place() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../blastfurnace-server/tests/fixtures/server-0.5.0.sqlcipher");
    let sd = tempfile::tempdir().unwrap();
    std::fs::copy(&fixture, sd.path().join("server.db")).unwrap();
    let (url, sd) = start_server_on(sd);
    // The upgrade copied the database first.
    assert!(sd.path().join("server.db.pre-receipts").exists());

    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "correct horse battery"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let t = ok(&aiko, json!({"action": "tree", "post": POST}));
    let s = t.to_string();
    assert!(
        s.contains("Kato Steel is cheaper") && s.contains("Decided: Kato Steel"),
        "{t}"
    );
    assert!(
        !s.contains("typo here"),
        "the deleted comment stays deleted"
    );
    assert!(ok(&aiko, json!({"action": "tasks", "space": SPACE}))
        .to_string()
        .contains("Send the order"));
    assert!(ok(&aiko, json!({"action": "lists", "space": SPACE}))
        .to_string()
        .contains("Suppliers"));
    assert!(ok(
        &aiko,
        json!({"action": "calendar", "space": SPACE, "from": "2026-12-28", "days": 7})
    )
    .to_string()
    .contains("Supplier call"));

    // Both snapshots: the anchored batch keeps its 0.5.0 answer and gets a
    // receipt flagged for review; this device's copy of the thread, signed
    // by 0.5.0 clients, still matches both.
    let a = ok(&aiko, json!({"action": "anchor_verify", "post": POST}));
    let snaps = a["anchors"].as_array().unwrap();
    assert_eq!(snaps.len(), 2, "{a}");
    let done = snaps.iter().find(|x| x["batch"].is_string()).unwrap();
    assert_eq!(done["state"], "anchored", "{done}");
    assert!(done["txid"].as_str().unwrap().starts_with("fixture-tx-"));
    assert_eq!(done["proof_version"], 1);
    assert_eq!(done["receipts"][0]["state"], "submitted");
    assert_eq!(done["receipts"][0]["network"], "unknown");
    assert!(done["receipts"][0]["review"].is_string());
    for x in snaps {
        assert_eq!(x["verified"]["thread_matches"], true, "{x}");
        assert_eq!(x["verified"]["leaf_matches"], true, "{x}");
    }
    // 0.5.0 put both snapshots in one batch.
    assert!(snaps.iter().all(|x| x["batch"] == done["batch"]));

    // Ken, a member since 0.5.0, still signs in and posts.
    let ken = client(&dir, "ken");
    ok(
        &ken,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "correct horse battery"}),
    );
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "comment", "post": POST, "body": "Ordered after the upgrade"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert!(ok(&aiko, json!({"action": "tree", "post": POST}))
        .to_string()
        .contains("Ordered after the upgrade"));

    // Opening it again changes nothing more.
    let before = std::fs::metadata(sd.path().join("server.db.pre-receipts"))
        .unwrap()
        .len();
    let store = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    blastfurnace_server::anchor::upgrade(&store).unwrap();
    let n: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM srv_anchor_receipts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        std::fs::metadata(sd.path().join("server.db.pre-receipts"))
            .unwrap()
            .len(),
        before
    );
}
