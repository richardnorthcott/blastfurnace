// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: the server's dashboard (feature `dashboard`): who may read
//! it, what is and isn't in it, links and their read-only sessions, and the
//! page's headers.

use crate::tests::{client, err, ok};
use crate::Client;
use reqwest::blocking::{Client as Http, Response};
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("blastfurnace.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "Studio".into(),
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
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

/// Aiko runs the server; Ken is a member.
fn two(url: &str, dir: &tempfile::TempDir) -> (Client, Client) {
    let (aiko, ken) = (client(dir, "aiko"), client(dir, "ken"));
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": PW}),
        );
    }
    (aiko, ken)
}

fn token(c: &Client) -> String {
    c.session().unwrap().unwrap().token.to_string()
}

fn get(url: &str, path: &str, token: &str) -> Response {
    Http::new()
        .get(format!("{url}{path}"))
        .bearer_auth(token)
        .send()
        .unwrap()
}

fn open_link(url: &str, link: &Value) -> Response {
    let code = link["path"].as_str().unwrap().split("#link=").nth(1);
    Http::new()
        .post(format!("{url}/v1/dashboard/session"))
        .json(&json!({"code": code.unwrap()}))
        .send()
        .unwrap()
}

const DOC: &str = "/v1/admin/dashboard";

#[test]
fn only_admins_and_admin_keys_read_the_dashboard() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken) = two(&url, &dir);

    let d = ok(&aiko, json!({"action": "admin_dashboard"}));
    for part in [
        "at",
        "state",
        "alerts",
        "server",
        "storage",
        "network",
        "counts",
        "events",
        "runs",
        "queues",
        "connectors",
        "federation",
        "ai",
        "audit",
        "problems",
        "history",
        "viewer",
    ] {
        assert!(!d[part].is_null(), "{part} missing from {d}");
    }
    assert_eq!(d["counts"]["people"]["total"], 2);
    assert_eq!(d["counts"]["people"]["active_24h"], 2);
    assert_eq!(d["counts"]["agents"]["total"], 0);
    assert_eq!(d["audit"]["intact"], true);
    assert_eq!(d["viewer"]["read_only"], false);
    assert!(d["storage"]["database_bytes"].as_u64().unwrap() > 0);
    // Not measured, and said so.
    assert_eq!(d["queues"][0]["id"], "push");
    assert!(d["queues"][0]["waiting"].is_null());
    let short = ok(
        &aiko,
        json!({"action": "admin_dashboard", "history": false}),
    );
    assert!(short.get("history").is_none());

    let e = err(&ken, json!({"action": "admin_dashboard"}));
    assert!(e["error"].as_str().unwrap().contains("admins only"), "{e}");
    err(&ken, json!({"action": "dashboard_link"}));
    assert_eq!(
        Http::new()
            .get(format!("{url}{DOC}"))
            .send()
            .unwrap()
            .status(),
        401
    );

    // An agent isn't an admin; one made an admin still gets no link.
    let bot = client(&dir, "bot");
    ok(
        &bot,
        json!({"action": "register", "server": url, "handle": "bot", "name": "Bot", "password": PW, "agent": true}),
    );
    err(&bot, json!({"action": "admin_dashboard"}));
    srv.with_store(|s| {
        s.conn()
            .execute("UPDATE accounts SET agent = 1 WHERE handle = 'bot'", [])?;
        s.conn().execute(
            "UPDATE srv_accounts SET admin = 1 WHERE id = (SELECT id FROM accounts WHERE handle = 'bot')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let e = err(&bot, json!({"action": "dashboard_link"}));
    assert!(e["error"].as_str().unwrap().contains("not agents"), "{e}");
    // Over MCP, agents aren't offered links at all.
    assert!(crate::mcp::PERSON_ONLY.contains(&"dashboard_link"));

    // An admin key reads the document, and makes no links.
    let k = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "Supervisor"}),
    );
    let key = k["key"].as_str().unwrap();
    let r = get(&url, DOC, key);
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let r = Http::new()
        .post(format!("{url}{DOC}/link"))
        .bearer_auth(key)
        .json(&json!({}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
}

/// Secrets, addresses, message text and stored error texts are put wherever
/// the document looks, and none comes out.
#[test]
fn the_dashboard_has_no_secrets_or_content() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _ken) = two(&url, &dir);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Hush-space"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Hush-title", "body": "Hush-body"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "Supervisor"}),
    );
    srv.with_store(|s| {
        let now = blastfurnace_proto::now_ms();
        s.meta_set("ai", r#"{"provider":"custom","model":"m1","endpoint":"https://hush-endpoint.example/v1"}"#)?;
        s.meta_set("ai_key", "Hush-ai-key")?;
        s.conn().execute_batch(&format!(
            "INSERT INTO srv_hooks(id, space, forge, secret, created_by, created_at, repo, repo_url, last_delivery_at, api_token)
               VALUES ('h1', 's', 'gitea', 'Hush-hook', 'a', 1, 'studio/site', 'https://x:Hush-url@git.example', {now}, 'Hush-token');
             INSERT INTO srv_cal_feeds(id, name, kind, url, username, secret, created_by, last_fetch, error)
               VALUES ('f1', 'Holidays', 'ics', 'https://cal.example/Hush-ics', 'Hush-user', 'Hush-pass', 'a', 5, 'error sending request for url (https://cal.example/Hush-ics)');
             INSERT INTO srv_basecamp(id, space, name, config, secret, status, error, created_by, created_at)
               VALUES ('b1', 's', 'Team camp', '{{}}', 'Hush-bc', 'connected', '500: Hush-reply', 'a', 1);
             INSERT INTO srv_tongs(id, space, tool, name, project, project_name, secret, status, created_by, created_at)
               VALUES ('t1', 's', 'trello', 'Board', 'p', 'P', 'Hush-tongs', 'connected', 'a', 1);
             INSERT INTO srv_slack(id, team, team_name, api, bot_user, secret, status, error, created_by, created_at)
               VALUES ('k1', 'T', 'Studio Slack', 'x', 'U', 'Hush-slack', 'connected', 'invalid_auth Hush-x', 'a', 1);
             INSERT INTO srv_teams(id, tenant, tenant_name, client_id, secret, base, status, error, created_by, created_at)
               VALUES ('tm1', 'Hush-tenant', 'Studio Teams', 'Hush-app', 'Hush-teams', '', 'sign_in', 'Hush-y', 'a', 1);
             INSERT INTO srv_teams_out(link, kind, post, queued_at) VALUES ('Hush-link', 'new', 'Hush-post', {now});
             UPDATE srv_teams_out SET state = 'failed';
             INSERT INTO srv_mcp(id, space, name, url, status, secret, created_by, created_at)
               VALUES ('m1', 's', 'Docs', 'https://mcp.example/Hush-mcp', 'needs sign-in', 'Hush-mcp2', 'a', 1);
             INSERT INTO srv_t3(id, space, name, base, secret, status, created_by, created_at)
               VALUES ('3', 's', 'T3', 'Hush-base', 'Hush-t3', 'connected', 'a', 1);
             INSERT INTO srv_file_sources(id, space, provider, name, config, secret, created_by, created_at, status)
               VALUES ('d1', 's', 'box', 'Drive', 'Hush-config', 'Hush-files', 'a', 1, 'error: Hush-file');
             INSERT INTO srv_meetings(id, space, provider, name, secret, created_by, created_at)
               VALUES ('g1', 's', 'granola', 'Minutes', 'Hush-meet', 'a', 1);
             INSERT INTO srv_radicle(hook, httpd, rid, web, since, error) VALUES ('r1', 'Hush-httpd', 'rad:z1', 'w', 0, 'Hush-rad');
             INSERT INTO srv_tuyere_adapters(kind, config, secret, hook_key, updated_by, updated_at)
               VALUES ('telegram', 'Hush-cfg', 'Hush-bot', 'Hush-key', 'a', 1);
             INSERT INTO srv_mail_outbox(id, space, to_addr, from_name, subject, text, message_id, reply_to, purpose, status, attempts, not_before, created_at, updated_at)
               VALUES ('e1', 's', 'hush-customer@example.net', 'n', 'Hush-subject', 'Hush-text', 'm', 'r', 'x', 'queued', 3, {now} + 3600000, {now} - 3600000, {now}),
                      ('e2', 's', 'hush-customer@example.net', 'n', 'Hush-subject', 'Hush-text', 'm', 'r', 'x', 'failed', 3, {now}, {now}, {now});
             INSERT INTO fed_links(id, space, role, peer, state, pulled_at, error, created_at, updated_at)
               VALUES ('l1', 's', 'partner', 'partner.example', 'active', 7, 'offline: Hush-peer', 1, 1);
             INSERT INTO fed_outbox(id, link, json, queued_at) VALUES ('o1', 'l1', 'Hush-event', {now});
             INSERT INTO srv_spend(id, at, vendor, item, kind, amount_micros, tokens_in, tokens_out, source, note, added_by)
               VALUES ('p1', {now}, 'v', 'i', 'ai', 2500000, 10, 20, 's', 'Hush-note', 'a'),
                      ('p2', {now}, 'v', 'i', 'ai', 0, 10, 20, 's', '', 'a'),
                      ('p3', {now}, 'v', 'i', 'saas', 9000000, 0, 0, 's', '', 'a');",
        ))?;
        blastfurnace_server::db::audit(s, "hush-person@example.net", "login_failed", "Hush-typed from 10.0.0.9")?;
        blastfurnace_server::admin::log("warning", "mail: couldn't send to hush-customer@example.net".into());
        Ok(())
    })
    .unwrap();

    let d = ok(&aiko, json!({"action": "admin_dashboard"}));
    let text = d.to_string();
    assert!(!text.to_lowercase().contains("hush"), "{text}");
    for prefix in ["bfadm_", "bfdash_", "bfit_", "10.0.0.9", &token(&aiko)] {
        assert!(!text.contains(prefix), "{prefix} in {text}");
    }
    // What it does say.
    let conn = |name: &str| {
        d["connectors"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} in {text}"))
    };
    assert_eq!(conn("studio/site")["state"], "ok");
    assert!(conn("studio/site")["last_success_at"].is_i64());
    assert_eq!(conn("Holidays")["error"]["code"], "unreachable");
    assert_eq!(conn("Holidays")["last_success_at"], 5);
    assert_eq!(conn("Team camp")["error"]["code"], "their_error");
    assert_eq!(conn("Studio Slack")["error"]["code"], "sign_in");
    assert_eq!(conn("Docs")["state"], "sign_in");
    assert_eq!(conn("Studio Teams")["state"], "sign_in");
    assert_eq!(conn("Drive")["state"], "error");
    assert_eq!(conn("telegram")["last_success_at"], Value::Null);
    assert_eq!(d["connectors"]["total"], 12);
    let q = |id: &str| {
        d["queues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(q("email")["waiting"], 1);
    assert_eq!(q("email")["failed_24h"], 1);
    assert_eq!(q("teams")["waiting"], 0);
    assert_eq!(q("teams")["failed_24h"], 1);
    assert_eq!(q("federation")["waiting"], 1);
    assert!(q("federation")["failed_24h"].is_null());
    let p = &d["federation"]["peers"][0];
    assert_eq!(p["domain"], "partner.example");
    assert_eq!(p["error"]["code"], "unreachable");
    assert_eq!(p["waiting"], 1);
    assert_eq!(
        d["ai"]["spend"],
        json!([{"currency": "USD", "amount": 2.5}])
    );
    assert_eq!(d["ai"]["unpriced_calls"], 1);
    assert_eq!(d["ai"]["model"], "m1");
    // Other tests in this process may log errors, which are critical.
    assert_ne!(d["state"], "ok");
    let alerts = d["alerts"].to_string();
    for code in [
        "queue_stuck",
        "queue_failed",
        "connector_failing",
        "connector_signed_out",
        "federation_failing",
        "log_problems",
    ] {
        assert!(alerts.contains(code), "{code}: {alerts}");
    }
    assert_eq!(d["audit"]["recent"][0]["action"], "login_failed");
    assert!(d["audit"]["recent"][0]["actor"].is_null());
}

#[test]
fn a_dashboard_link_opens_once_read_only_until_the_admin_is_gone() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _ken) = two(&url, &dir);
    let link = ok(&aiko, json!({"action": "dashboard_link", "embed": true}));
    // At the address the app uses, with the code in the fragment.
    let u = link["url"].as_str().unwrap();
    assert!(
        u.starts_with(&format!("{url}/dashboard?embed=1#link=")),
        "{u}"
    );
    assert_eq!(link["expires_in"], 60);
    let r = open_link(&url, &link);
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let v: Value = r.json().unwrap();
    let t = v["token"].as_str().unwrap().to_string();
    assert!(t.starts_with("bfdash_"));
    let left = v["expires_at"].as_i64().unwrap() - blastfurnace_proto::now_ms();
    // Eight hours at most, and fifteen idle minutes.
    assert!(left > 0 && left <= 8 * 3_600_000);
    // Once.
    assert_eq!(open_link(&url, &link).status(), 401);

    let d: Value = get(&url, DOC, &t).json().unwrap();
    assert_eq!(d["viewer"]["read_only"], true);
    assert_eq!(d["server"]["name"], "Studio");
    // The document and nothing else, however the header is spaced.
    for path in [
        "/v1/me",
        "/v1/events",
        "/v1/directory",
        "/v1/view/spaces",
        "/v1/admin/health",
        "/v1/admin/settings",
        "/v1/admin/logs",
        "/v1/admin/audit",
        "/v1/admin/keys",
        "/v1/admin/dashboard/",
    ] {
        assert_eq!(get(&url, path, &t).status(), 403, "{path}");
        assert_eq!(get(&url, path, &format!(" {t}")).status(), 403, "{path}");
    }
    let http = Http::new();
    for (m, path, body) in [
        (
            "PUT",
            "/v1/admin/settings",
            json!({"values": {"digest_hour": 3}}),
        ),
        ("POST", "/v1/admin/invites", json!({})),
        ("POST", "/v1/admin/keys", json!({"name": "x"})),
        ("POST", "/v1/admin/dashboard/link", json!({})),
        ("POST", "/v1/admin/dashboard", json!({})),
        ("POST", "/mcp", json!({})),
    ] {
        let r = http
            .request(m.parse().unwrap(), format!("{url}{path}"))
            .bearer_auth(&t)
            .json(&body)
            .send()
            .unwrap();
        assert_eq!(r.status(), 403, "{m} {path}");
    }

    // Losing the role ends it, and a link made before then is worth nothing.
    let unused = ok(&aiko, json!({"action": "dashboard_link"}));
    let admin = |on: bool| {
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_accounts SET admin = ?1 WHERE id = (SELECT id FROM accounts WHERE handle = 'aiko')",
                [on],
            )?;
            Ok(())
        })
        .unwrap();
    };
    admin(false);
    assert_eq!(get(&url, DOC, &t).status(), 401);
    assert_eq!(open_link(&url, &unused).status(), 401);
    admin(true);
    assert_eq!(get(&url, DOC, &t).status(), 200);
    // A refused link stays used up.
    assert_eq!(open_link(&url, &unused).status(), 401);

    // Both steps are in the audit log, without the code.
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    assert!(audit.contains("dashboard_link") && audit.contains("dashboard_opened"));
    assert!(!audit.contains(u.split("#link=").nth(1).unwrap()));

    // Signing out where the link was made ends it too.
    ok(&aiko, json!({"action": "sign_out"}));
    assert_eq!(get(&url, DOC, &t).status(), 401);
}

#[test]
fn the_dashboard_page_is_locked_down_and_can_be_turned_off() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _ken) = two(&url, &dir);
    let http = Http::new();
    let page = |path: &str| http.get(format!("{url}{path}")).send().unwrap();
    for (path, kind) in [
        ("/dashboard", "text/html"),
        ("/dashboard?embed=1", "text/html"),
        ("/web/dashboard.js", "text/javascript"),
        ("/web/dashboard.css", "text/css"),
    ] {
        let r = page(path);
        assert_eq!(r.status(), 200, "{path}");
        let h = r.headers().clone();
        let of = |k: &str| h[k].to_str().unwrap().to_string();
        assert!(of("content-type").starts_with(kind));
        assert_eq!(of("x-content-type-options"), "nosniff");
        assert_eq!(of("x-frame-options"), "DENY");
        assert_eq!(of("referrer-policy"), "no-referrer");
        let csp = of("content-security-policy");
        for want in [
            "default-src 'none'",
            "connect-src 'self'",
            "frame-ancestors 'none'",
            "form-action 'none'",
            "require-trusted-types-for 'script'",
        ] {
            assert!(csp.contains(want), "{csp}");
        }
        assert!(!csp.contains("unsafe-inline") && !csp.contains("http"));
        let body = r.text().unwrap();
        // Nothing inline, nothing from elsewhere, nothing about this server.
        for bad in [
            "<style",
            " style=",
            "onclick=",
            "innerHTML",
            "insertAdjacentHTML",
            "document.cookie",
            "https://",
            "Studio",
        ] {
            assert!(!body.contains(bad), "{bad} in {path}");
        }
        assert!(kind != "text/html" || !body.contains("<script>"));
    }

    let link = ok(&aiko, json!({"action": "dashboard_link"}));
    let t = open_link(&url, &link).json::<Value>().unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let unused = ok(&aiko, json!({"action": "dashboard_link"}));
    let set = |on: bool| json!({"action": "set_admin_settings", "values": {"dashboard_page": on}});
    assert_eq!(ok(&aiko, set(false))["restart_needed"], false);
    for path in ["/dashboard", "/web/dashboard.js", "/web/dashboard.css"] {
        assert_eq!(page(path).status(), 404, "{path}");
    }
    assert_eq!(page("/web").status(), 200);
    assert_eq!(get(&url, DOC, &t).status(), 401);
    assert_eq!(open_link(&url, &unused).status(), 401);
    let e = err(&aiko, json!({"action": "dashboard_link"}));
    assert!(e["error"].as_str().unwrap().contains("turned off"), "{e}");
    // The API stays.
    ok(&aiko, json!({"action": "admin_dashboard"}));
    ok(&aiko, set(true));
    assert_eq!(page("/dashboard").status(), 200);
}
