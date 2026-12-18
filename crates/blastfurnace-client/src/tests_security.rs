// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: findings of the security review of 2026-12-18
//! (docs/security/REVIEW-2026-12-18.md) stay fixed.

use crate::tests::{client, ok, start_server};
use hmac::{Hmac, Mac};
use serde_json::json;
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
    let http = reqwest::blocking::Client::new();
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
    let http = reqwest::blocking::Client::new();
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
