// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: first-admin setup (setup token, `setup_required`), session
//! types and lifetimes as the server reports them, fresh authentication
//! for sensitive admin changes (`reauth_required`, `reauthenticate`), and
//! rotating automation credentials with an overlap.

use crate::tests::client;
use crate::Client;
use reqwest::blocking::Client as Http;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

/// A fresh server that nobody has set up: no setup token is noted for it,
/// so each test registers the way a person would.
fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("blastfurnace.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Fresh".into(),
            open_registration: true,
            public_url: "https://bf.example".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().to_path_buf()),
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
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

fn call(c: &Client, req: Value) -> Value {
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

fn token_of(srv: &blastfurnace_server::Shared) -> String {
    srv.with_store(|s| blastfurnace_server::setup::issue_at(s, blastfurnace_proto::now_ms()))
        .unwrap()
}

fn register(c: &Client, url: &str, handle: &str, extra: Value) -> Value {
    let mut req = json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW});
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    call(c, req)
}

fn token(c: &Client) -> String {
    c.session().unwrap().unwrap().token.to_string()
}

#[test]
fn a_fresh_server_registers_only_its_setup_token_and_only_once() {
    let (url, srv, dir) = start();
    let hello: Value = Http::new()
        .get(format!("{url}/.well-known/blastfurnace"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(hello["setup"]["needed"], true, "{hello}");

    // Open registration or not, nobody registers before setup, and nobody
    // becomes admin by being first.
    let early = client(&dir, "early");
    let out = register(&early, &url, "early", json!({}));
    assert_eq!(out["code"], "setup_required", "{out}");
    let wrong = register(
        &early,
        &url,
        "early",
        json!({"setup_token": "bfsetup_not-the-token"}),
    );
    assert_eq!(wrong["code"], "setup_required", "{wrong}");

    // The token makes the admin; it works once.
    let t = token_of(&srv);
    let aiko = client(&dir, "aiko");
    let r = register(&aiko, &url, "aiko", json!({"setup_token": t}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["admin"], true, "{r}");
    assert_eq!(r["result"]["session"]["kind"], "app", "{r}");
    assert_eq!(r["result"]["session"]["fresh"], true, "{r}");

    // After setup, the spent token grants nothing (it is ignored), and the
    // server registers as configured: Ken isn't an admin.
    let ken = client(&dir, "ken");
    let r = register(&ken, &url, "ken", json!({"setup_token": t}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["admin"], false, "{r}");
    let hello: Value = Http::new()
        .get(format!("{url}/.well-known/blastfurnace"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(hello["setup"]["needed"], false, "{hello}");
}

#[test]
fn older_clients_set_up_with_the_token_as_an_invite() {
    let (url, srv, dir) = start();
    let t = token_of(&srv);
    let aiko = client(&dir, "aiko");
    let r = register(&aiko, &url, "aiko", json!({"invite": t}));
    assert_eq!(r["result"]["admin"], true, "{r}");
}

#[test]
fn an_agent_account_cant_be_the_first_admin() {
    let (url, srv, dir) = start();
    let t = token_of(&srv);
    let bot = client(&dir, "bot");
    let r = register(&bot, &url, "bot", json!({"setup_token": t, "agent": true}));
    assert_eq!(r["ok"], false, "{r}");
    // The token is still good for a person.
    let aiko = client(&dir, "aiko");
    let r = register(&aiko, &url, "aiko", json!({"setup_token": t}));
    assert_eq!(r["result"]["admin"], true, "{r}");
}

#[test]
fn a_browser_sign_in_is_a_web_session_whatever_it_claims() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let key = blastfurnace_proto::DeviceKey::generate();
    let r: Value = Http::new()
        .post(format!("{url}/v1/login"))
        .header("origin", "https://evil.example")
        .header("sec-fetch-mode", "cors")
        .json(&json!({"handle": "aiko", "password": PW, "kind": "app",
                      "device": {"public": key.public().to_b64(), "name": "a browser"}}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(r["session"]["kind"], "web", "{r}");
    let week = 7 * 24 * 3_600_000i64;
    let made = r["session"]["created_at"].as_i64().unwrap();
    assert_eq!(
        r["session"]["absolute_expires_at"].as_i64().unwrap(),
        made + week,
        "{r}"
    );
}

/// Makes Aiko's session stale for sensitive work, as if her password was
/// typed an hour ago.
fn stale(srv: &blastfurnace_server::Shared, c: &Client) {
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(token(c).as_bytes()));
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_tokens SET reauth_at = reauth_at - 3600000 WHERE hash = ?1",
            [&hash],
        )?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn sensitive_admin_changes_need_a_fresh_password() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    // Just signed up: fresh.
    let k = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    assert!(k["key"].as_str().unwrap().starts_with("bfadm_"), "{k}");

    stale(&srv, &aiko);
    let info = ok(&aiko, json!({"action": "session_info"}));
    assert_eq!(info["fresh"], false, "{info}");
    let out = call(
        &aiko,
        json!({"action": "create_admin_key", "name": "another"}),
    );
    assert_eq!(out["code"], "reauth_required", "{out}");
    // Not sensitive: still fine.
    ok(&aiko, json!({"action": "admin_keys"}));

    let out = call(
        &aiko,
        json!({"action": "reauthenticate", "password": "not the password"}),
    );
    assert_eq!(out["ok"], false, "{out}");
    let r = ok(&aiko, json!({"action": "reauthenticate", "password": PW}));
    assert_eq!(r["session"]["fresh"], true, "{r}");
    ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "another"}),
    );

    // An admin key needs no password (it has none), and can't make keys.
    let key = k["key"].as_str().unwrap();
    let r = Http::new()
        .put(format!("{url}/v1/admin/settings"))
        .bearer_auth(key)
        .json(&json!({"values": {"name": "The forge"}}))
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200, "{:?}", r.text());
}

#[test]
fn admin_keys_rotate_with_an_overlap_and_stop_at_the_maximum() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let now = blastfurnace_proto::now_ms();
    let day = 24 * 3_600_000i64;
    let out = call(
        &aiko,
        json!({"action": "create_admin_key", "name": "too long", "expires": now + 400 * day}),
    );
    assert_eq!(out["code"], "invalid", "{out}");
    let k = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    let ends = k["expires_at"].as_i64().unwrap();
    assert!((ends - (now + 90 * day)).abs() < 60_000, "{k}");

    let old = k["key"].as_str().unwrap().to_string();
    let id = k["id"].as_str().unwrap();
    let get = |key: &str| {
        Http::new()
            .get(format!("{url}/v1/admin/keys"))
            .bearer_auth(key)
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    // The key rotates itself; both work during the overlap.
    let r: Value = Http::new()
        .post(format!("{url}/v1/admin/keys/{id}/rotate"))
        .bearer_auth(&old)
        .send()
        .unwrap()
        .json()
        .unwrap();
    let new = r["key"].as_str().unwrap().to_string();
    assert_ne!(new, old);
    assert_eq!(get(&old), 200);
    assert_eq!(get(&new), 200);
    // A replaced key can't mint itself a new life.
    let again = Http::new()
        .post(format!("{url}/v1/admin/keys/{id}/rotate"))
        .bearer_auth(&old)
        .send()
        .unwrap();
    assert_eq!(again.status().as_u16(), 403);
    // After the overlap only the new one works.
    let later = r["old_ends_at"].as_i64().unwrap() + 1;
    srv.with_store(|s| {
        assert!(blastfurnace_server::admin::key_at(s, &old, later)?.is_none());
        assert!(blastfurnace_server::admin::key_at(s, &new, later)?.is_some());
        // And it ends at its own end.
        let end = r["expires_at"].as_i64().unwrap();
        assert!(blastfurnace_server::admin::key_at(s, &new, end + 1)?.is_none());
        Ok(())
    })
    .unwrap();
}

#[test]
fn integration_tokens_rotate_and_warn_before_they_end() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let space = ok(&aiko, json!({"action": "create_space", "name": "Ops"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let t = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "ci", "spaces": [space], "scopes": ["post"]}),
    );
    let id = t["integration"]["id"].as_str().unwrap();
    let list = ok(&aiko, json!({"action": "integration_tokens"}));
    let row = list
        .as_array()
        .or(list["integrations"].as_array())
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(row["expires_soon"], false, "{row}");
    assert!(row["rotate_by"].as_i64().unwrap() < row["expires_at"].as_i64().unwrap());

    let r = ok(
        &aiko,
        json!({"action": "integration_token_rotate", "id": id}),
    );
    let new = r["token"].as_str().unwrap();
    assert!(new.starts_with("bfit_"), "{r}");
    assert_ne!(new, t["token"].as_str().unwrap());
    assert!(r["old_ends_at"].as_i64().is_some(), "{r}");
    let old = t["token"].as_str().unwrap();
    let whoami = |tok: &str| {
        Http::new()
            .get(format!("{url}/v1/integration"))
            .bearer_auth(tok)
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!((whoami(old), whoami(new)), (200, 200), "both, for now");
    let rotate = |tok: &str| {
        Http::new()
            .post(format!("{url}/v1/integration/rotate"))
            .bearer_auth(tok)
            .send()
            .unwrap()
    };
    assert_eq!(rotate(old).status().as_u16(), 401, "replaced");
    // The overlap ends (as if an hour passed): the old one is refused.
    srv.with_store(|s| {
        s.conn()
            .execute("UPDATE srv_integrations SET prev_until = 1", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!((whoami(old), whoami(new)), (401, 200));
    // The current one rotates itself.
    let r: Value = rotate(new).json().unwrap();
    assert_eq!(whoami(r["token"].as_str().unwrap()), 200, "{r}");
    // Ended: refused.
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_integrations SET expires_at = 1, prev_until = 1",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(whoami(r["token"].as_str().unwrap()), 401);
}

/// A worker's client renews its session as it syncs, before it ends.
#[test]
fn an_agents_client_rotates_when_due() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let bot = client(&dir, "bot");
    register(&bot, &url, "bot", json!({"agent": true}));
    let old = token(&bot);
    ok(&bot, json!({"action": "sync"}));
    assert_eq!(token(&bot), old, "not due yet");
    bot.with_store(|s| s.meta_set("session_rotate_after", "1"))
        .unwrap();
    ok(&bot, json!({"action": "sync"}));
    assert_ne!(token(&bot), old);
    ok(&bot, json!({"action": "session_info"}));
}

#[test]
fn an_agent_session_rotates_itself_once_with_an_overlap() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let bot = client(&dir, "bot");
    let r = register(&bot, &url, "bot", json!({"agent": true}));
    assert_eq!(r["result"]["session"]["kind"], "agent", "{r}");
    assert!(
        r["result"]["session"]["rotate_after"].as_i64().is_some(),
        "{r}"
    );
    let old = token(&bot);
    let r: Value = Http::new()
        .post(format!("{url}/v1/session/rotate"))
        .bearer_auth(&old)
        .send()
        .unwrap()
        .json()
        .unwrap();
    let new = r["token"].as_str().unwrap().to_string();
    // Both work now; the old one only until old_ends_at, and only once.
    for t in [&old, &new] {
        let s = Http::new()
            .get(format!("{url}/v1/me"))
            .bearer_auth(t)
            .send()
            .unwrap()
            .status();
        assert_eq!(s.as_u16(), 200);
    }
    let again = Http::new()
        .post(format!("{url}/v1/session/rotate"))
        .bearer_auth(&old)
        .send()
        .unwrap();
    assert!(!again.status().is_success());
    let end = r["old_ends_at"].as_i64().unwrap();
    srv.with_store(|s| {
        assert!(blastfurnace_server::sessions::live_at(s, &old, end + 1)?.is_none());
        assert!(blastfurnace_server::sessions::live_at(s, &new, end + 1)?.is_some());
        Ok(())
    })
    .unwrap();
}

#[test]
fn bot_app_tokens_rotate_with_an_overlap_and_end() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let app = ok(
        &aiko,
        json!({"action": "app_create", "manifest": {
            "name": "Kiln", "delivery": {"mode": "poll"}, "scopes": ["commands"],
            "commands": [{"name": "fire"}]}}),
    );
    let old = app["token"].as_str().unwrap().to_string();
    let r = ok(
        &aiko,
        json!({"action": "app_rotate", "id": app["app"]["id"], "app": app["app"]["id"]}),
    );
    let new = r["token"].as_str().unwrap().to_string();
    let me = |tok: &str| {
        Http::new()
            .get(format!("{url}/v1/app"))
            .bearer_auth(tok)
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    let set = |sql: &str| {
        srv.with_store(|s| {
            s.conn().execute(sql, [])?;
            Ok(())
        })
        .unwrap()
    };
    assert_eq!((me(&old), me(&new)), (200, 200));
    set("UPDATE srv_apps SET prev_until = 1");
    assert_eq!((me(&old), me(&new)), (401, 200));
    set("UPDATE srv_apps SET token_expires_at = 1");
    assert_eq!(me(&new), 401);
}

/// An admin turns an authenticator app on: signing in then takes a code,
/// fresh sign-in for sensitive work takes one too, recovery codes work once
/// each, and where the server requires it an admin without one can't make
/// sensitive changes until they turn it on.
#[test]
fn admins_sign_in_with_a_second_factor() {
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    let ken = client(&dir, "ken");
    register(&ken, &url, "ken", json!({}));
    let ken_id = ken.session().unwrap().unwrap().account.clone();
    srv.with_store(|s| {
        s.conn()
            .execute("UPDATE srv_accounts SET admin = 1 WHERE id = ?1", [&ken_id])?;
        Ok(())
    })
    .unwrap();

    // Required for admins: Aiko, without one, is sent to turn it on.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"admin_mfa": "required"}}),
    );
    let out = call(
        &aiko,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    assert_eq!(out["code"], "mfa_setup_required", "{out}");
    assert_eq!(ok(&aiko, json!({"action": "mfa_status"}))["required"], true);

    let st = ok(&aiko, json!({"action": "mfa_totp_start"}));
    let secret = st["secret"].as_str().unwrap().to_string();
    assert!(st["uri"]
        .as_str()
        .unwrap()
        .starts_with("otpauth://totp/Fresh:aiko?"));
    let bad = call(
        &aiko,
        json!({"action": "mfa_totp_confirm", "code": "12345"}),
    );
    assert_eq!(bad["ok"], false, "{bad}");
    let now = blastfurnace_proto::now_ms();
    let code = blastfurnace_server::mfa::code_for(&secret, now).unwrap();
    let on = ok(&aiko, json!({"action": "mfa_totp_confirm", "code": code}));
    let recovery: Vec<String> = on["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    assert_eq!(recovery.len(), 10);
    ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    // Ken, another admin, is still sent to set one up.
    let out = call(&ken, json!({"action": "create_admin_key", "name": "ken's"}));
    assert_eq!(out["code"], "mfa_setup_required", "{out}");

    // Signing in: the password alone isn't enough.
    let phone = client(&dir, "aiko-phone");
    let out = call(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
    );
    assert_eq!(out["code"], "mfa_required", "{out}");
    let out = call(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW, "code": code}),
    );
    assert_eq!(
        out["ok"], false,
        "the code that turned it on was used: {out}"
    );
    let next = blastfurnace_server::mfa::code_for(&secret, now + 30_000).unwrap();
    ok(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW, "code": next}),
    );

    // Step-up: fresh sign-in takes a code too; a recovery code works once.
    stale(&srv, &aiko);
    let out = call(&aiko, json!({"action": "reauthenticate", "password": PW}));
    assert_eq!(out["code"], "mfa_required", "{out}");
    let r = ok(
        &aiko,
        json!({"action": "reauthenticate", "password": PW, "code": recovery[0]}),
    );
    assert_eq!(r["session"]["fresh"], true, "{r}");
    stale(&srv, &aiko);
    let out = call(
        &aiko,
        json!({"action": "reauthenticate", "password": PW, "code": recovery[0]}),
    );
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(
        ok(&aiko, json!({"action": "mfa_status"}))["recovery_left"],
        9
    );

    // Required: it can't be turned off.
    ok(
        &aiko,
        json!({"action": "reauthenticate", "password": PW, "code": recovery[1]}),
    );
    let out = call(&aiko, json!({"action": "mfa_off", "code": recovery[2]}));
    assert_eq!(out["ok"], false, "{out}");
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(
        audit.contains("mfa_on") && audit.contains("mfa_recovery_used"),
        "{audit}"
    );
}

/// A passkey (here a stand-in authenticator) is a second factor: it adds
/// with a fresh password, signs in beside the password, confirms
/// sensitive work, and an admin where it's required keeps one.
#[test]
fn passkeys_sign_in_and_confirm_admin_work() {
    use blastfurnace_server::passkey::stand_in::Authenticator;
    let (url, srv, dir) = start();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", json!({"setup_token": token_of(&srv)}));
    // The test server's public_url; the stand-in answers for its origin.
    let mut key = Authenticator::new("https://bf.example", 9);

    let o = ok(&aiko, json!({"action": "passkey_register_options"}));
    assert_eq!(o["rp"]["id"], "bf.example", "{o}");
    let added = ok(
        &aiko,
        json!({"action": "passkey_register", "credential": key.create(&o), "name": "MacBook"}),
    );
    assert_eq!(added["name"], "MacBook");
    let list = ok(&aiko, json!({"action": "passkeys"}));
    assert_eq!(list["passkeys"].as_array().unwrap().len(), 1, "{list}");
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"admin_mfa": "required"}}),
    );

    // Sign in on another device: password, then the passkey.
    let phone = client(&dir, "aiko-phone");
    let out = call(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW}),
    );
    assert_eq!(out["code"], "mfa_required", "{out}");
    let o = ok(
        &phone,
        json!({"action": "passkey_options", "server": url, "handle": "aiko"}),
    );
    // Asking about someone without passkeys (or nobody) looks the same.
    let none = ok(
        &phone,
        json!({"action": "passkey_options", "server": url, "handle": "nobody"}),
    );
    assert_eq!(none["allowCredentials"], json!([]));
    ok(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": PW, "passkey": key.get(&o)}),
    );

    // Step-up with the passkey.
    stale(&srv, &aiko);
    let o = ok(&aiko, json!({"action": "passkey_options"}));
    ok(
        &aiko,
        json!({"action": "reauthenticate", "password": PW, "passkey": key.get(&o)}),
    );
    ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "supervisor"}),
    );
    // The only second factor of an admin where it's required stays.
    let id = added["id"].as_str().unwrap();
    let out = call(&aiko, json!({"action": "passkey_remove", "id": id}));
    assert_eq!(out["ok"], false, "{out}");
}
