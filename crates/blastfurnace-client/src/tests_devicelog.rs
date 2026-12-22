// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: an account's device log (`devices.log`): started at
//! registration, extended by pairing, a recovery code and revocation; a
//! password sign-in stays unapproved; a recovery without a code waits.

use crate::tests::{client, err, ok, start_server};
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn state_of(v: &Value, device: &str) -> String {
    v["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device"] == device)
        .map(|d| d["state"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

#[test]
fn device_logs_approve_only_what_a_trusted_device_signed() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let mac = client(&dir, "mac");
    ok(
        &mac,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let t = ok(&mac, json!({"action": "device_trust"}));
    assert_eq!(t["state"], "ok", "{t}");
    assert_eq!(t["log"]["n"], 1);
    let mac_id = mac.require_session().unwrap().device;

    // A password sign-in works, but isn't approved.
    let laptop = client(&dir, "laptop");
    ok(
        &laptop,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
    );
    let lap_id = laptop.require_session().unwrap().device;
    let t = ok(&laptop, json!({"action": "device_trust"}));
    assert_eq!(t["state"], "unapproved");
    assert_eq!(state_of(&t, &lap_id), "unapproved");
    assert_eq!(state_of(&t, &mac_id), "approved");
    // It can't start a log of its own or make a recovery code.
    err(&laptop, json!({"action": "device_log_start"}));
    err(&laptop, json!({"action": "device_recovery_code"}));

    // Pairing from the trusted Mac approves the new device.
    let phone = client(&dir, "phone");
    let p = ok(&mac, json!({"action": "pair_start"}));
    ok(
        &phone,
        json!({"action": "pair_claim", "server": url, "code": p["code"]}),
    );
    let o = ok(&mac, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(o["state"], "ready", "{o}");
    let a = ok(
        &mac,
        json!({"action": "pair_approve", "number": o["number"]}),
    );
    assert_eq!(a["approved"], true, "{a}");
    let d = ok(&phone, json!({"action": "pair_status", "wait": 5}));
    assert_eq!(d["state"], "done", "{d}");
    assert_eq!(ok(&phone, json!({"action": "device_trust"}))["state"], "ok");

    // A recovery code approves the laptop.
    let code = ok(&mac, json!({"action": "device_recovery_code"}))["code"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ok(&mac, json!({"action": "device_trust"}))["recovery_code"] == true);
    let e = err(
        &laptop,
        json!({"action": "device_recover", "code": "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA"}),
    );
    assert!(e.to_string().contains("recovery code"), "{e}");
    let t = ok(&laptop, json!({"action": "device_recover", "code": code}));
    assert_eq!(t["state"], "ok", "{t}");
    // A new code replaces it.
    let code2 = ok(&mac, json!({"action": "device_recovery_code"}))["code"].clone();
    assert_ne!(code2, json!(code));

    // Revoking the laptop from the Mac revokes it in the log too.
    let r = ok(&mac, json!({"action": "revoke_device", "device": lap_id}));
    assert_eq!(r["in_log"], true, "{r}");
    let t = ok(&mac, json!({"action": "device_trust"}));
    assert_eq!(state_of(&t, &lap_id), "revoked");

    // The log checks out from the start.
    let h = ok(&mac, json!({"action": "device_history"}));
    assert_eq!(h["valid"], true, "{h}");
    let kinds: Vec<&str> = h["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["root", "add", "add", "add", "revoke", "add", "revoke"],
        "{h}"
    );

    // Someone with only the password starts again without a code: it waits
    // 72 hours, since the Mac is in use, and the Mac cancels it.
    let thief = client(&dir, "thief");
    ok(
        &thief,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
    );
    let w = ok(&thief, json!({"action": "device_recover"}));
    assert_eq!(w["state"], "recovering", "{w}");
    assert!(w["waiting_until"].as_i64().unwrap() > blastfurnace_proto::now_ms() + 71 * 3_600_000);
    err(&thief, json!({"action": "device_recover_cancel"}));
    ok(&mac, json!({"action": "device_recover_cancel"}));
    assert_eq!(ok(&mac, json!({"action": "device_trust"}))["state"], "ok");
    assert_eq!(
        ok(&thief, json!({"action": "device_trust"}))["state"],
        "unapproved"
    );

    // The server keeps only entries that check out: a root again, or an
    // entry from a device the log doesn't trust, is refused.
    let e = err(&thief, json!({"action": "device_log_start"}));
    assert!(e.to_string().contains("already started"), "{e}");
    // The directory carries each log's length and head.
    let sess = mac.require_session().unwrap();
    let dirv = mac
        .get(&sess, "/v1/directory", std::time::Duration::from_secs(20))
        .unwrap();
    let acct = sess.account.clone();
    assert_eq!(dirv["logs"][&acct]["n"], 7, "{}", dirv["logs"]);
}

/// Verifying a person (`devices.verify`): the same safety number on both
/// sides, QR links checked against the pinned log, statements reaching
/// the account's other devices, and none the server forges.
#[test]
fn verifying_people_by_number_and_by_code() {
    use blastfurnace_proto::devicelog::Verification;
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": PW}),
        );
    }
    let ipad = client(&dir, "aiko-ipad");
    ok(
        &ipad,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
    );
    let code = ok(&aiko, json!({"action": "device_recovery_code"}))["code"].clone();
    ok(&ipad, json!({"action": "device_recover", "code": code}));

    // Both see the same number; a different one isn't confirmed.
    let a = ok(&aiko, json!({"action": "verify_show", "account": "ken"}));
    let k = ok(&ken, json!({"action": "verify_show", "account": "aiko"}));
    assert_eq!(a["number"], k["number"], "{a} {k}");
    assert_eq!(a["person"]["verified"], false);
    let e = err(
        &aiko,
        json!({"action": "verify_confirm", "account": "ken", "number": "00000 00000"}),
    );
    assert!(e.to_string().contains("isn't the safety number"), "{e}");
    let v = ok(
        &aiko,
        json!({"action": "verify_confirm", "account": "ken", "number": a["number"]}),
    );
    assert_eq!(v["verified"], true, "{v}");
    // Aiko's iPad takes the statement her Mac signed.
    let p = ok(&ipad, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["verified"], true, "{p}");

    // Ken's code, scanned: it matches.
    let s = ok(&aiko, json!({"action": "verify_scan", "url": k["url"]}));
    assert_eq!(s["scan"], "verified", "{s}");
    assert!(
        err(&aiko, json!({"action": "verify_scan", "url": a["url"]}))
            .to_string()
            .contains("your own code")
    );

    // A statement the server makes up isn't taken.
    let host = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let me = aiko.require_session().unwrap();
    let kens = ken.require_session().unwrap();
    let fake = blastfurnace_proto::DeviceKey::generate();
    let forged = Verification {
        v: 1,
        owner: me.account.clone(),
        by: fake.public().id(),
        account: kens.account.clone(),
        gen: 0,
        n: 1,
        head: "x".into(),
        state: "cleared".into(),
        ts: blastfurnace_proto::now_ms() + 60_000,
    }
    .sign(&fake)
    .unwrap();
    host.conn()
        .execute(
            "UPDATE srv_verifications SET json = ?1, ts = ?2 WHERE owner = ?3",
            rusqlite::params![
                serde_json::to_string(&forged).unwrap(),
                forged.statement.ts,
                me.account
            ],
        )
        .unwrap();
    let p = ok(&ipad, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["verified"], true, "{p}");

    // Ken's device shows an entry the server keeps from Aiko: withheld.
    ok(&ken, json!({"action": "device_recovery_code"}));
    let k2 = ok(&ken, json!({"action": "verify_show", "account": "aiko"}));
    host.conn()
        .execute(
            "DELETE FROM srv_device_logs WHERE account = ?1 AND n = (SELECT max(n) FROM srv_device_logs WHERE account = ?1)",
            [&kens.account],
        )
        .unwrap();
    let s = ok(&ipad, json!({"action": "verify_scan", "url": k2["url"]}));
    assert_eq!(s["scan"], "withheld", "{s}");

    // Cleared.
    let v = ok(&aiko, json!({"action": "verify_clear", "account": "ken"}));
    assert_eq!(v["verified"], false, "{v}");
}
