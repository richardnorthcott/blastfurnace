// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: findings of the security review of 2026-12-18
//! (docs/security/REVIEW-2026-12-18.md) and of 2026-12-21 stay fixed.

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

fn owner(dir: &tempfile::TempDir, url: &str) -> (crate::Client, String) {
    let aiko = client(dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    (aiko, space)
}

/// Whoever holds a webhook's secret can sign deliveries, but not say where
/// the connection's tokens go: its address changes on its own host only.
#[test]
fn a_delivery_cant_move_a_connection_to_another_host() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = owner(&dir, &url);
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea",
               "repo_url": "https://git.example/enfour/butter"}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap(),
        hook["secret"].as_str().unwrap(),
    );
    let sess = aiko.session().unwrap().unwrap();
    let kept = || {
        let v: Value = crate::tests::http()
            .get(format!("{url}/v1/hooks"))
            .bearer_auth(&sess.token)
            .send()
            .unwrap()
            .json()
            .unwrap();
        v.to_string()
    };
    for to in [
        "https://evil.example/enfour/butter",
        "https:evil.example/?://git.example/enfour/butter",
        "https://git.example@evil.example/enfour/butter",
        "http://git.example/enfour/butter",
    ] {
        let body = json!({"action": "opened", "number": 1,
            "repository": {"full_name": "enfour/butter", "html_url": to}, "sender": {"login": "ken"},
            "pull_request": {"number": 1, "title": "Hello", "body": "", "html_url": format!("{to}/pulls/1"),
                "merged": false, "user": {"login": "ken"}, "head": {"ref": "a", "sha": "aaaa"}, "base": {"ref": "main"}}});
        crate::tests::deliver(&url, hook_url, Some(secret), "pull_request", &body);
        let k = kept();
        assert!(
            k.contains("https://git.example/enfour/butter") && !k.contains("evil"),
            "{to}: {k}"
        );
    }
    // Nor does one start with such an address.
    for bad in [
        "https://git.example@evil.example/a/b",
        "https:evil.example/?://git.example/a/b",
    ] {
        err(
            &aiko,
            json!({"action": "connect_forge", "space": space, "forge": "gitea", "repo_url": bad}),
        );
    }
}

/// A remote MCP server's address, given by any space admin, can't lead into
/// the server's own network, directly or by a redirect.
#[test]
fn remote_mcp_servers_stay_off_the_private_network() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space) = owner(&dir, &url);
    for private in ["https://10.1.2.3/mcp", "https://169.254.169.254/mcp"] {
        let e = err(
            &aiko,
            json!({"action": "mcp_add", "space": space, "name": "Inside", "url": private}),
        );
        assert!(
            e.to_string().contains("address on the internet"),
            "{private}: {e}"
        );
    }
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let h2 = hits.clone();
    let inside = crate::tests::tiny_server(std::sync::Arc::new(move |_, _, _, _| {
        h2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (200, vec![], "{}".to_string())
    }));
    let door = crate::tests::tiny_server(std::sync::Arc::new(move |_, _, _, _| {
        (
            307,
            vec![("location".to_string(), format!("{inside}/secret"))],
            String::new(),
        )
    }));
    let _ = aiko.call(
        &json!({"action": "mcp_add", "space": space, "name": "Door", "url": format!("{door}/mcp")}),
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// The sign-in page for connectors says where access goes, since anyone can
/// register an app called anything.
#[test]
fn the_sign_in_page_says_where_access_goes() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    owner(&dir, &url);
    let http = crate::tests::http();
    let to = "https://not-claude.example/callback";
    let reg: Value = http
        .post(format!("{url}/oauth/register"))
        .json(&json!({"client_name": "Claude", "redirect_uris": [to]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let page = http
        .get(format!("{url}/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", reg["client_id"].as_str().unwrap()),
            ("redirect_uri", to),
            ("code_challenge", &"c".repeat(43)),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(
        page.contains("Access goes to <b>not-claude.example</b>"),
        "{page}"
    );
}

/// A workflow webhook is signed over its time and body, and each delivery
/// starts it once: a captured call can't be sent again.
#[test]
fn a_workflow_webhook_runs_once() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Ops"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let id = ok(
        &aiko,
        json!({"action": "workflow_save", "space": space, "name": "Deploys",
               "workflow": {"trigger": {"on": "webhook"}, "steps": [{"do": "create_post", "title": "Deployed {{text}}"}]}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let listed = ok(&aiko, json!({"action": "workflows", "space": space}));
    let secret = listed
        .as_array()
        .or_else(|| listed["workflows"].as_array())
        .unwrap()
        .iter()
        .find(|w| w["id"] == id)
        .unwrap()["hook_secret"]
        .as_str()
        .unwrap()
        .to_string();
    let http = crate::tests::http();
    let send = |ts: i64, body: &str, signed: &str| {
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(signed.as_bytes());
        http.post(format!("{url}/v1/workflow-hook/{id}"))
            .header("x-blastfurnace-timestamp", ts.to_string())
            .header(
                "x-blastfurnace-signature",
                format!("sha256={}", hex::encode(m.finalize().into_bytes())),
            )
            .body(body.to_string())
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    let now = blastfurnace_proto::now_ms() / 1000;
    let body = "v1.2";
    // The body alone, as before, isn't enough; nor is an old time.
    assert_eq!(send(now, body, body), 401);
    assert_eq!(
        send(now - 3600, body, &format!("{}.{body}", now - 3600)),
        401
    );
    assert_eq!(send(now, body, &format!("{now}.{body}")), 200);
    assert_eq!(send(now, body, &format!("{now}.{body}")), 409);
    assert_eq!(send(now + 1, body, &format!("{}.{body}", now + 1)), 200);
}

/// A post can be just a file, and a file that would run code when opened
/// is saved only when asked for, never executable.
#[test]
fn a_post_can_be_a_file_and_scripts_dont_run() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Papers"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    let files = tempfile::tempdir().unwrap();
    let pdf = files.path().join("Q4 report.pdf");
    std::fs::write(
        &pdf,
        b"%PDF-1.4\n1 0 obj << >> endobj\ntrailer << >>\n%%EOF\n",
    )
    .unwrap();
    let posted = ok(
        &aiko,
        json!({"action": "post", "space": space, "files": [pdf]}),
    );
    let post = posted["post"].as_str().unwrap().to_string();
    assert_eq!(
        posted["files"][0]["file"]["mime"], "application/pdf",
        "{posted}"
    );
    ok(&aiko, json!({"action": "sync"}));
    let shown = ok(&aiko, json!({"action": "tree", "post": post}));
    assert!(
        shown.to_string().contains("\"title\":\"Q4 report.pdf\""),
        "{shown}"
    );
    // A title or a file is still needed.
    let _ = err(&aiko, json!({"action": "post", "space": space}));

    let script = files.path().join("setup.command");
    std::fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
    let up = ok(
        &aiko,
        json!({"action": "file_upload", "local_file": script}),
    );
    let id = up["file"]["id"].clone();
    let out = tempfile::tempdir().unwrap();
    let refused = err(
        &aiko,
        json!({"action": "file_download", "file": id, "to": out.path()}),
    );
    assert!(
        refused["error"].as_str().unwrap().contains("can run code"),
        "{refused}"
    );
    assert!(std::fs::read_dir(out.path()).unwrap().next().is_none());
    let saved = ok(
        &aiko,
        json!({"action": "file_download", "file": id, "to": out.path(), "allow_code": true}),
    );
    assert_eq!(saved["runs_code"], "a script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(saved["path"].as_str().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0, "saved executable: {mode:o}");
    }
    // A PDF is just saved.
    let pdf_id = posted["files"][0]["file"]["id"].clone();
    let got = ok(
        &aiko,
        json!({"action": "file_download", "file": pdf_id, "to": out.path()}),
    );
    assert!(got["runs_code"].is_null());
}

#[test]
fn strangers_cannot_send_large_bodies() {
    let (url, _sd) = crate::tests::start_server();
    let big = vec![b'x'; 200 * 1024];
    let send = |path: &str, auth: Option<&str>, sig: bool| -> u16 {
        let mut r = crate::tests::http()
            .post(format!("{url}{path}"))
            .header("content-type", "application/octet-stream")
            .header("x-github-event", "push");
        if let Some(a) = auth {
            r = r.bearer_auth(a);
        }
        if sig {
            r = r.header("x-blastfurnace-signature", "sha256=00");
        }
        r.body(big.clone())
            .send()
            .map(|x| x.status().as_u16())
            .unwrap_or(413)
    };
    // No such hook, no mail set up, no session: more than 64 KB is refused
    // before the body is read.
    assert_eq!(send("/hooks/h_nosuchhook", None, false), 413);
    assert_eq!(send("/v1/mail/inbound", None, true), 413);
    assert_eq!(send("/v1/mail/status", None, true), 413);
    // Uploads check who is sending before reading at all.
    assert_eq!(send("/v1/files/uploads", None, false), 401);
    assert_eq!(
        send("/v1/smelter/uploads", Some("bf_notatoken"), false),
        413
    );
    // Signed in, the same upload goes through.
    let dir = tempfile::tempdir().unwrap();
    let aiko = crate::tests::client(&dir, "aiko");
    crate::tests::ok(
        &aiko,
        serde_json::json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let tok = aiko.require_session().unwrap().token;
    assert_eq!(send("/v1/files/uploads", Some(&tok), false), 200);
}
