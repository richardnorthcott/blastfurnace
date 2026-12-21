// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: findings of the security review of 2026-12-18
//! (docs/security/REVIEW-2026-12-18.md) stay fixed.

use crate::tests::{client, err, ok, start_server};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

const PW: &str = "correct horse battery";

/// An admin key reaches `/v1/admin/` only, however the header is spaced.
#[test]
fn admin_keys_stay_fenced_whatever_the_spacing() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let k = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "probe"}),
    );
    let key = k["key"].as_str().unwrap().to_string();
    let http = crate::tests::http();
    let get = |path: &str, header: String| {
        http.get(format!("{url}{path}"))
            .header("authorization", header)
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(get("/v1/admin/health", format!("Bearer {key}")), 200);
    assert_eq!(get("/v1/me", format!("Bearer {key}")), 403);
    for spaced in [
        format!("Bearer  {key}"),
        format!("Bearer \t{key}"),
        format!("Bearer {key} "),
    ] {
        let st = get("/v1/me", spaced.clone());
        assert!(st == 403 || st == 401, "{spaced:?} reached /v1/me: {st}");
        let st = get("/v1/spaces/joinable", spaced.clone());
        assert!(
            st == 403 || st == 401,
            "{spaced:?} reached /v1/spaces/joinable: {st}"
        );
    }
    // A key can't lengthen its own life; other settings are its job.
    let set = |values: Value| {
        http.put(format!("{url}/v1/admin/settings"))
            .bearer_auth(&key)
            .json(&json!({ "values": values }))
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(set(json!({"automation_max_days": 365})), 403);
    assert_eq!(set(json!({"reauth_minutes": 60})), 403);
    assert_eq!(set(json!({"name": "Renamed"})), 200);
}

/// A space hook's delivery counts once, however its signature is written.
#[test]
fn space_hook_replays_are_caught_in_any_spelling() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    let h = ok(
        &aiko,
        json!({"action": "space_hook_create", "space": space, "name": "Butter rules", "kind": "post"}),
    );
    let hook = h["hook"]["url"].as_str().unwrap().to_string();
    let secret = h["secret"].as_str().unwrap().to_string();
    let path = format!("/v1/{}", hook.split("/v1/").nth(1).unwrap());

    let ts = blastfurnace_proto::now_ms() / 1000;
    let raw = json!({"title": "Contract from Kim"}).to_string();
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(format!("{ts}.{raw}").as_bytes());
    let sig = hex::encode(m.finalize().into_bytes());
    let http = crate::tests::http();
    let deliver = |s: &str| {
        http.post(format!("{url}{path}"))
            .header("x-blastfurnace-timestamp", ts.to_string())
            .header("x-blastfurnace-signature", s)
            .header("content-type", "application/json")
            .body(raw.clone())
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(deliver(&format!("sha256={sig}")), 200);
    // The same delivery, its signature in capitals or without the prefix.
    assert_eq!(deliver(&format!("sha256={}", sig.to_uppercase())), 409);
    assert_eq!(deliver(&sig), 409);
    assert_eq!(deliver(&format!(" sha256={sig} ")), 409);
}

/// `outbound_lan_allow`: a private notify address is refused by default,
/// taken once a server admin lists it, and others stay refused; the
/// change is in the audit log and only admins make it.
#[test]
fn lan_targets_need_the_admins_list() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": PW}),
        );
    }
    let space = ok(&aiko, json!({"action": "create_space", "name": "Help"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let setup = |to: &str| json!({"action": "counter_setup", "space": space, "slug": "help", "name": "Help", "notify_url": to});
    let value = || {
        ok(&aiko, json!({"action": "admin_settings"}))["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == "outbound_lan_allow")
            .unwrap()["value"]
            .clone()
    };
    let set = |list: &str| json!({"action": "set_admin_settings", "values": {"outbound_lan_allow": list}});

    let refused = |to: &str| {
        let e = err(&aiko, setup(to));
        assert!(
            e["error"].as_str().unwrap().contains("notify address"),
            "{to}: {e}"
        );
    };

    assert_eq!(value(), "");
    refused("http://10.20.0.5:5678/hook");
    err(&ken, set("10.20.0.0/16"));
    err(&aiko, set("0.0.0.0/0"));
    assert_eq!(value(), "");

    let r = ok(&aiko, set("10.20.0.0/16, N8N.lan:5678"));
    assert_eq!(r["restart_needed"], false);
    assert_eq!(value(), "10.20.0.0/16, n8n.lan:5678");
    ok(&aiko, setup("http://10.20.0.5:5678/hook"));
    ok(&aiko, setup("http://n8n.lan:5678/hook"));
    refused("http://n8n.lan:80/hook");
    refused("https://10.21.0.5/hook");
    refused("https://169.254.169.254/latest/meta-data/");
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(audit.contains("outbound_lan_allow"), "{audit}");

    ok(&aiko, set(""));
    refused("http://10.20.0.5:5678/hook");
}
