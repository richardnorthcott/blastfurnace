// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: integration tokens and the REST writes (in their spaces
//! and scopes only, gone once revoked), uploads and attachments with a
//! connector's token, single-request uploads, space hooks (signatures,
//! the replay window, links), card link schemes, and tasks with no post
//! of their own.

use crate::local_paths_tests::connector_token;
use crate::tests::{client, err, ok};
use crate::Client;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) fn start() -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: Some(dir.path().join("data")),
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
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), dir)
}

const PW: &str = "correct horse battery";

pub(crate) fn person(dir: &tempfile::TempDir, url: &str, handle: &str) -> Client {
    let c = client(dir, handle);
    ok(
        &c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW}),
    );
    c
}

pub(crate) fn space(c: &Client, name: &str) -> String {
    let s = ok(c, json!({"action": "create_space", "name": name}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(c, json!({"action": "sync"}));
    s
}

fn http() -> reqwest::blocking::Client {
    crate::tests::http()
}

/// `(status, body)` of a JSON POST with a bearer token.
pub(crate) fn send(url: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
    let r = http()
        .post(format!("{url}{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

pub(crate) fn get(url: &str, path: &str, token: &str) -> (u16, Value) {
    let r = http()
        .get(format!("{url}{path}"))
        .bearer_auth(token)
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

fn upload(url: &str, token: &str, query: &str, bytes: &[u8]) -> (u16, Value) {
    let r = http()
        .post(format!("{url}/v1/files/uploads{query}"))
        .bearer_auth(token)
        .header("content-type", "application/octet-stream")
        .body(bytes.to_vec())
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

pub(crate) fn token_for(c: &Client, spaces: &[&str], scopes: &[&str]) -> (String, String) {
    let t = ok(
        c,
        json!({"action": "integration_token_create", "name": "Butter", "spaces": spaces, "scopes": scopes}),
    );
    (
        t["token"].as_str().unwrap().to_string(),
        t["integration"]["id"].as_str().unwrap().to_string(),
    )
}

#[test]
fn integration_tokens_write_only_where_and_what_they_may() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let office = space(&aiko, "Office");

    let (tok, id) = token_for(&aiko, &[&studio], &["post", "comment", "task", "upload"]);
    assert!(tok.starts_with("bfit_"));
    // Shown once: the list never has it.
    let list = ok(&aiko, json!({"action": "integration_tokens"}));
    assert_eq!(list["integrations"][0]["id"], id.as_str());
    assert!(!list.to_string().contains(&tok));
    assert_eq!(
        list["integrations"][0]["scopes"],
        json!(["comment", "post", "task", "upload"])
    );

    // What the token is for.
    let (st, me) = get(&url, "/v1/integration", &tok);
    assert_eq!(st, 200, "{me}");
    assert_eq!(me["handle"], "aiko");
    assert_eq!(me["spaces"][0]["name"], "Studio");

    // A post, a comment and a task in its space.
    let (st, p) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &tok,
        json!({"title": "Invoice from Kim", "body": "Mail from Kim\n\n[Open in Butter](butter://message/1)", "type": "request"}),
    );
    assert_eq!(st, 200, "{p}");
    let post = p["post"].as_str().unwrap().to_string();
    assert_eq!(p["link"], format!("blastfurnace://post/{post}"));
    let (st, c) = send(
        &url,
        &format!("/v1/posts/{post}/comments"),
        &tok,
        json!({"body": "Kim wrote again"}),
    );
    assert_eq!(st, 200, "{c}");
    assert!(c["comment"].as_str().unwrap().starts_with("c_"));
    let (st, t) = send(
        &url,
        &format!("/v1/posts/{post}/tasks"),
        &tok,
        json!({"title": "Pay Kim", "due": 1_900_000_000_000i64, "owner": "aiko"}),
    );
    assert_eq!(st, 200, "{t}");
    // A task with no post: it gets a request post of its own.
    let (st, t2) = send(
        &url,
        &format!("/v1/spaces/{studio}/tasks"),
        &tok,
        json!({"title": "Renew the domain", "body": "From Butter"}),
    );
    assert_eq!(st, 200, "{t2}");
    let task_post = t2["post"].as_str().unwrap().to_string();
    assert_ne!(task_post, post);

    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["title"], "Invoice from Kim");
    assert_eq!(tree["card"]["author"]["handle"], "aiko");
    let tasks = ok(&aiko, json!({"action": "tasks", "space": studio}));
    let titles: Vec<&str> = tasks
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Pay Kim") && titles.contains(&"Renew the domain"),
        "{tasks}"
    );

    // The events are signed by the integration's device, marked as such.
    let dir_ = get(
        &url,
        "/v1/directory",
        &aiko.session().unwrap().unwrap().token,
    )
    .1;
    let dev = dir_["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["via"]["kind"] == "integration")
        .expect("the integration's device")
        .clone();
    assert_eq!(dev["via"]["name"], "Butter");
    assert_eq!(dev["name"], "Butter (integration)");

    // Another space, a missing scope, other routes: refused.
    let (st, e) = send(
        &url,
        &format!("/v1/spaces/{office}/posts"),
        &tok,
        json!({"title": "x"}),
    );
    assert_eq!(st, 403, "{e}");
    let (st, _) = get(&url, &format!("/v1/posts/{post}"), &tok);
    assert_eq!(st, 403, "no read scope");
    let (only_post, _) = token_for(&aiko, &[&studio, &office], &["post"]);
    let (st, e) = send(
        &url,
        &format!("/v1/posts/{post}/comments"),
        &only_post,
        json!({"body": "x"}),
    );
    assert_eq!(st, 403, "{e}");
    assert!(e["error"].as_str().unwrap().contains("comment scope"));
    let (st, _) = upload(&url, &only_post, "?name=a.txt", b"hello");
    assert_eq!(st, 403, "no upload scope");
    let (st, _) = send(
        &url,
        &format!("/v1/spaces/{office}/posts"),
        &only_post,
        json!({"title": "Office note"}),
    );
    assert_eq!(st, 200);
    for (path, body) in [
        ("/v1/events", json!([])),
        (
            "/v1/integrations",
            json!({"name": "x", "spaces": [studio], "scopes": ["post"]}),
        ),
        ("/v1/space-hooks", json!({"space": studio, "name": "x"})),
        (
            "/mcp",
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        ),
    ] {
        let (st, e) = send(&url, path, &tok, body);
        assert_eq!(st, 403, "{path}: {e}");
    }
    // A person's own session can't use the REST writes: apps sign events.
    let (st, _) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &aiko.session().unwrap().unwrap().token,
        json!({"title": "x"}),
    );
    assert_eq!(st, 401);

    // Revoked: refused at once.
    ok(
        &aiko,
        json!({"action": "integration_token_revoke", "id": id}),
    );
    let (st, _) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &tok,
        json!({"title": "after"}),
    );
    assert_eq!(st, 401);
    let list = ok(&aiko, json!({"action": "integration_tokens"}));
    assert_eq!(list["integrations"][0]["revoked"], true);

    // Expired: refused.
    let soon = blastfurnace_proto::now_ms() + 1_500;
    let t = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "Brief", "spaces": [studio], "scopes": ["post"], "expires": soon}),
    );
    let brief = t["token"].as_str().unwrap().to_string();
    std::thread::sleep(std::time::Duration::from_millis(1_700));
    let (st, _) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &brief,
        json!({"title": "late"}),
    );
    assert_eq!(st, 401);

    // Bad requests.
    let e = err(
        &aiko,
        json!({"action": "integration_token_create", "name": "X", "spaces": [studio], "scopes": ["admin"]}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no scope admin"),
        "{e}"
    );

    // Space admins may keep tokens to themselves; then members can't make them.
    let ken = person(&dir, &url, "ken");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": studio, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "integration_token_create", "name": "Ken's", "spaces": [studio], "scopes": ["post"]}),
    );
    ok(
        &aiko,
        json!({"action": "integration_policy", "space": studio, "who": "admins"}),
    );
    let e = err(
        &ken,
        json!({"action": "integration_token_create", "name": "Ken's", "spaces": [studio], "scopes": ["post"]}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("only space admins"),
        "{e}"
    );
    err(
        &ken,
        json!({"action": "integration_policy", "space": studio, "who": "members"}),
    );
    // The space admin sees Ken's token and may revoke it; the server admin sees all.
    let theirs = ok(
        &aiko,
        json!({"action": "integration_policy", "space": studio}),
    );
    assert_eq!(theirs["who"], "admins");
    assert!(theirs["integrations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["handle"] == "ken"));
    let all = ok(&aiko, json!({"action": "integration_tokens", "all": true}));
    assert!(all["integrations"].as_array().unwrap().len() >= 4);
    err(&ken, json!({"action": "integration_tokens", "all": true}));

    // A connector (an agent) can't hand out tokens.
    let access = connector_token(&url, "aiko", PW);
    let r: Value = http()
        .post(format!("{url}/mcp"))
        .bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "integration_token_create", "arguments": {"name": "x", "spaces": [studio], "scopes": ["post"]}}}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(r["result"]["isError"], true, "{r}");
}

#[test]
fn connector_tokens_upload_attach_and_post_by_rest() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let access = connector_token(&url, "aiko", PW);

    // In pieces, with the connector's token.
    let bytes = b"Invoice 2026-41\nTotal: 120\n".repeat(10);
    let (st, up) = upload(&url, &access, "", &bytes[..100]);
    assert_eq!(st, 200, "{up}");
    let id = up["upload"].as_str().unwrap().to_string();
    let (st, _) = upload(&url, &access, &format!("/{id}?offset=100"), &bytes[100..]);
    assert_eq!(st, 200);
    let (st, f) = send(
        &url,
        &format!("/v1/files/uploads/{id}/finish"),
        &access,
        json!({"sha256": hex::encode(Sha256::digest(&bytes)), "name": "invoice.txt", "mime": "text/plain"}),
    );
    assert_eq!(st, 200, "{f}");
    let file = f["file"]["id"].as_str().unwrap().to_string();

    // Attached through /mcp's post tool by id.
    let call = |name: &str, args: Value| -> Value {
        http()
            .post(format!("{url}/mcp"))
            .bearer_auth(&access)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}))
            .send()
            .unwrap()
            .json()
            .unwrap()
    };
    let r = call(
        "post",
        json!({"space": studio, "title": "Invoice", "body": "attached", "files": [file]}),
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    let post = r["result"]["structuredContent"]["post"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        r["result"]["structuredContent"]["files"][0]["file"]["id"],
        file.as_str(),
        "{r}"
    );
    // A path would name the server's own disk: refused.
    let r = call(
        "comment",
        json!({"post": post, "body": "x", "files": ["/etc/hosts"]}),
    );
    assert_eq!(r["result"]["isError"], true, "{r}");

    // In one request, then on a comment by REST.
    let (st, one) = upload(&url, &access, "?name=notes.md&space=x", b"# Notes\n");
    assert_eq!(st, 200, "{one}");
    assert_eq!(one["file"]["mime"], "text/markdown");
    assert_eq!(
        one["file"]["sha256"],
        hex::encode(Sha256::digest(b"# Notes\n"))
    );
    assert!(one["url"]
        .as_str()
        .unwrap()
        .ends_with(one["file"]["id"].as_str().unwrap()));
    let (st, bad) = upload(
        &url,
        &access,
        &format!("?name=a.txt&sha256={}", "0".repeat(64)),
        b"hi",
    );
    assert_eq!(st, 400, "{bad}");
    let notes = one["file"]["id"].as_str().unwrap().to_string();
    let (st, c) = send(
        &url,
        &format!("/v1/posts/{post}/comments"),
        &access,
        json!({"body": "notes", "files": [notes]}),
    );
    assert_eq!(st, 200, "{c}");
    // A file already on a post can't be put somewhere else by id.
    let (st, e) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &access,
        json!({"title": "again", "files": [file]}),
    );
    assert_eq!(st, 400, "{e}");

    ok(&aiko, json!({"action": "sync"}));
    let atts = ok(&aiko, json!({"action": "attachments", "post": post}));
    assert_eq!(
        atts["files"].as_array().map(|a| a.len()).unwrap_or(0),
        2,
        "{atts}"
    );

    // An integration token with the upload scope, single request.
    let (tok, _) = token_for(&aiko, &[&studio], &["post", "upload"]);
    let (st, one) = upload(&url, &tok, "?name=photo.txt", b"pixels");
    assert_eq!(st, 200, "{one}");
    let (st, p) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &tok,
        json!({"title": "With a file", "files": [one["file"]["id"]]}),
    );
    assert_eq!(st, 200, "{p}");
    assert_eq!(p["files"][0]["file"]["name"], "photo.txt");

    // Advertised.
    let wk: Value = http()
        .get(format!("{url}/.well-known/blastfurnace"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(wk["features"]["files.attachments"], 2);
    for f in ["integrations", "rest.writes", "space_hooks", "cards.links"] {
        assert_eq!(wk["features"][f], 1, "{f}");
    }
    assert_eq!(
        wk["link_schemes"],
        json!(["blastfurnace", "butter", "mailto"])
    );
}

fn deliver(url: &str, hook_url: &str, secret: &str, ts: i64, body: &Value) -> (u16, Value) {
    let path = hook_url.split("/v1/").nth(1).unwrap();
    let raw = body.to_string();
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(format!("{ts}.{raw}").as_bytes());
    let sig = hex::encode(m.finalize().into_bytes());
    deliver_signed(
        url,
        &format!("/v1/{path}"),
        ts,
        &format!("sha256={sig}"),
        &raw,
    )
}

fn deliver_signed(url: &str, path: &str, ts: i64, sig: &str, raw: &str) -> (u16, Value) {
    let r = http()
        .post(format!("{url}{path}"))
        .header("x-blastfurnace-timestamp", ts.to_string())
        .header("x-blastfurnace-signature", sig)
        .header("content-type", "application/json")
        .body(raw.to_string())
        .send()
        .unwrap();
    let st = r.status().as_u16();
    (st, r.json().unwrap_or(Value::Null))
}

#[test]
fn space_hooks_check_signatures_and_replays() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let ken = person(&dir, &url, "ken");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": studio, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    // Space admins only.
    err(
        &ken,
        json!({"action": "space_hook_create", "space": studio, "name": "Mail", "kind": "post"}),
    );

    let h = ok(
        &aiko,
        json!({"action": "space_hook_create", "space": studio, "name": "Butter rules", "kind": "post"}),
    );
    let (hook, secret) = (
        h["hook"]["url"].as_str().unwrap().to_string(),
        h["secret"].as_str().unwrap().to_string(),
    );
    assert!(hook.contains("/v1/space-hooks/sh_"));
    let listed = ok(&aiko, json!({"action": "space_hooks", "space": studio}));
    assert_eq!(listed["hooks"][0]["hook_kind"], "post");
    assert!(!listed.to_string().contains(&secret));

    let now = blastfurnace_proto::now_ms() / 1000;
    let body = json!({
        "title": "Contract from Kim", "body": "Please sign by Friday.",
        "fields": [{"label": "From", "value": "Kim <kim@example.com>"}],
        "links": [{"label": "Open in Butter", "url": "butter://message/7?mid=abc"},
                  {"label": "Reply", "url": "mailto:kim@example.com"}],
        "due": 1_900_000_000_000i64
    });
    let (st, out) = deliver(&url, &hook, &secret, now, &body);
    assert_eq!(st, 200, "{out}");
    let post = out["post"].as_str().unwrap().to_string();
    assert!(out["task"].as_str().unwrap().starts_with("t_"));
    // The same delivery again: a replay.
    let (st, _) = deliver(&url, &hook, &secret, now, &body);
    assert_eq!(st, 409);
    // Wrong secret, no signature, an old timestamp.
    let (st, _) = deliver(&url, &hook, "not the secret", now, &body);
    assert_eq!(st, 401);
    let path = format!("/v1/{}", hook.split("/v1/").nth(1).unwrap());
    let (st, _) = deliver_signed(&url, &path, now, "", &body.to_string());
    assert_eq!(st, 401);
    let (st, _) = deliver(&url, &hook, &secret, now - 3_600, &json!({"title": "old"}));
    assert_eq!(st, 401);
    // No buttons, no unsafe or unknown link schemes.
    let (st, e) = deliver(
        &url,
        &hook,
        &secret,
        now,
        &json!({"title": "x", "actions": [{"id": "a"}]}),
    );
    assert_eq!(st, 400, "{e}");
    let (st, e) = deliver(
        &url,
        &hook,
        &secret,
        now,
        &json!({"title": "x", "links": [{"label": "Run", "url": "javascript:alert(1)"}]}),
    );
    assert_eq!(st, 400, "{e}");
    let (st, e) = deliver(
        &url,
        &hook,
        &secret,
        now,
        &json!({"title": "x", "links": [{"url": "zoommtg://join?c=1"}]}),
    );
    assert_eq!(st, 400, "{e}");

    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["title"], "Contract from Kim");
    let card = &tree["card"]["card"];
    assert_eq!(card["kind"], "space_hook", "{tree}");
    assert_eq!(
        card["fields"][0],
        json!({"label": "Source", "value": "Butter rules"})
    );
    assert!(card.get("actions").is_none() || card["actions"] == json!([]));
    assert_eq!(card["fields"][2]["value"], "butter://message/7?mid=abc");

    // A comment hook, into a thread of its space.
    let c = ok(
        &aiko,
        json!({"action": "space_hook_create", "space": studio, "name": "Alerts", "kind": "comment"}),
    );
    let (chook, csecret) = (
        c["hook"]["url"].as_str().unwrap().to_string(),
        c["secret"].as_str().unwrap().to_string(),
    );
    let (st, e) = deliver(&url, &chook, &csecret, now, &json!({"body": "no thread"}));
    assert_eq!(st, 400, "{e}");
    let (st, out) = deliver(
        &url,
        &chook,
        &csecret,
        now,
        &json!({"body": "Kim replied", "thread": post}),
    );
    assert_eq!(st, 200, "{out}");
    assert!(out["comment"].as_str().unwrap().starts_with("c_"));

    // Deleted: gone.
    let id = h["hook"]["id"].as_str().unwrap();
    ok(&aiko, json!({"action": "space_hook_delete", "id": id}));
    let (st, _) = deliver(&url, &hook, &secret, now, &json!({"title": "after"}));
    assert_eq!(st, 404);
}

/// Dash0 sends its alerts with the secret in a header, the same one again
/// every few minutes while it lasts.
#[test]
fn a_dash0_hook_keeps_one_post_per_issue() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let make = |kind: &str| -> (String, String, String) {
        let h = ok(
            &aiko,
            json!({"action": "space_hook_create", "space": studio, "name": "Dash0", "kind": kind}),
        );
        let u = h["hook"]["url"].as_str().unwrap();
        (
            format!("/v1/{}", u.split("/v1/").nth(1).unwrap()),
            h["secret"].as_str().unwrap().to_string(),
            h["hook"]["id"].as_str().unwrap().to_string(),
        )
    };
    let send = |path: &str, secret: &str, body: &Value| -> (u16, Value) {
        let r = http()
            .post(format!("{url}{path}"))
            .bearer_auth(secret)
            .json(body)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap_or(Value::Null))
    };
    let alert = |kind: &str, issue: &str, status: &str| {
        json!({"type": kind, "data": {"issue": {
            "id": issue, "issueIdentifier": "742", "dataset": "production",
            "start": "2026-12-20T11:23:05.123456789Z", "status": status,
            "summary": "High CPU usage", "description": "CPU is over 90 %.",
            "labels": [{"key": "team", "value": {"stringValue": "SRE"}}], "annotations": [],
            "checkrules": [{"id": "r", "version": 5, "name": "CPU", "url": "https://app.example/rule"}],
            "url": "https://app.example/issue"}}})
    };
    let (path, secret, id) = make("dash0");
    let ongoing = alert("alert.ongoing", "one", "degraded");

    // Only with its own secret, and only a hook of this kind.
    assert_eq!(send(&path, "not the secret", &ongoing).0, 401);
    assert_eq!(send(&path, "", &ongoing).0, 401);
    let (plain, plain_secret, _) = make("post");
    assert_eq!(
        send(&plain, &plain_secret, &json!({"title": "x"})).0,
        401,
        "a signed hook takes no bare secret"
    );
    assert_eq!(send(&path, &secret, &json!({"title": "x"})).0, 400);

    // One post, whatever is sent again.
    let (st, out) = send(&path, &secret, &ongoing);
    assert_eq!(st, 200, "{out}");
    assert_eq!(out["did"], "posted", "{out}");
    let post = out["post"].as_str().unwrap().to_string();
    let (_, out) = send(&path, &secret, &ongoing);
    assert_eq!(
        (&out["did"], &out["post"]),
        (&json!("nothing"), &json!(post))
    );
    let tree = |c: &Client| {
        ok(c, json!({"action": "sync"}));
        ok(c, json!({"action": "tree", "post": post}))
    };
    let t = tree(&aiko);
    let card = &t["card"]["card"];
    assert_eq!(
        card["kind"], "space_hook",
        "agents read it as from outside: {t}"
    );
    assert_eq!(
        card["fields"][0],
        json!({"label": "Source", "value": "Dash0"})
    );
    let field = |t: &Value, label: &str| -> String {
        t["card"]["card"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == label)
            .map(|f| f["value"].as_str().unwrap().to_string())
            .unwrap_or_default()
    };
    assert_eq!(field(&t, "Status"), "degraded");
    assert_eq!(field(&t, "Open in Dash0"), "https://app.example/issue");

    // Worse: the card changes. Over: the post is done. Back: open again.
    let (_, out) = send(&path, &secret, &alert("alert.ongoing", "one", "critical"));
    assert_eq!(
        (&out["did"], &out["post"]),
        (&json!("updated"), &json!(post))
    );
    assert_eq!(field(&tree(&aiko), "Status"), "critical");
    send(&path, &secret, &alert("alert.resolved", "one", "ok"));
    let t = tree(&aiko);
    assert_eq!(t["card"]["state"], "resolved", "{t}");
    assert_eq!(field(&t, "State"), "Resolved");
    send(&path, &secret, &ongoing);
    assert_eq!(tree(&aiko)["card"]["state"], "open");

    // Another issue is another post; one over before it was seen is none.
    let (_, out) = send(&path, &secret, &alert("alert.ongoing", "two", "critical"));
    assert_eq!(out["did"], "posted");
    assert_ne!(out["post"], json!(post));
    let (st, out) = send(&path, &secret, &alert("alert.closed", "three", "ok"));
    assert_eq!((st, &out["did"]), (200, &json!("nothing")), "{out}");

    // Deleted, it doesn't come back with the next reminder.
    ok(&aiko, json!({"action": "delete", "target": post}));
    ok(&aiko, json!({"action": "sync"}));
    let (st, out) = send(&path, &secret, &alert("alert.ongoing", "one", "critical"));
    assert_eq!((st, &out["did"]), (200, &json!("nothing")), "{out}");

    ok(&aiko, json!({"action": "space_hook_delete", "id": id}));
    assert_eq!(send(&path, &secret, &ongoing).0, 404);
}

#[test]
fn card_links_and_standalone_tasks() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let card = |v: &str| {
        json!({"action": "post", "space": studio, "title": "Linked",
               "card": {"kind": "mail", "title": "Mail", "fields": [{"label": "Open", "value": v}]}})
    };
    for bad in [
        "javascript:alert(1)",
        "data:text/html,x",
        "file:///etc/passwd",
        "VBScript:x",
    ] {
        let e = err(&aiko, card(bad));
        assert!(
            e["error"]
                .as_str()
                .unwrap()
                .contains("links aren't allowed"),
            "{e}"
        );
    }
    for good in [
        "https://example.com",
        "butter://message/1",
        "mailto:a@example.com",
        "zoommtg://x",
        "10:30",
    ] {
        ok(&aiko, card(good));
    }

    // The admin's allowlist.
    ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"link_schemes": "butter, zoommtg"}}),
    );
    let wk: Value = http()
        .get(format!("{url}/.well-known/blastfurnace"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(wk["link_schemes"], json!(["butter", "zoommtg"]));
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"link_schemes": "javascript"}}),
    );

    // A task with only a space gets a request post of its own.
    let t = ok(
        &aiko,
        json!({"action": "task", "space": studio, "title": "Call Kim back", "body": "about the contract", "due": 1_900_000_000_000i64}),
    );
    let post = t["post"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["title"], "Call Kim back");
    assert_eq!(tree["card"]["post_type"], "request", "{tree}");
    let tasks = ok(&aiko, json!({"action": "tasks", "space": studio}));
    assert!(tasks.to_string().contains("Call Kim back"));
}

/// What an integration or a hook wrote carries `via: {kind, name}` in the
/// feed, the post, its comments, search and the server's views; what a
/// person wrote has none, even from the account that made the token.
#[test]
fn integration_and_hook_content_is_marked_via() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let ken = person(&dir, &url, "ken");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": studio, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));

    let (tok, _) = token_for(&aiko, &[&studio], &["post", "comment"]);
    let (st, p) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &tok,
        json!({"title": "Invoice from Kim", "body": "Mail from Kim"}),
    );
    assert_eq!(st, 200, "{p}");
    let post = p["post"].as_str().unwrap().to_string();
    let (st, c) = send(
        &url,
        &format!("/v1/posts/{post}/comments"),
        &tok,
        json!({"body": "Kim wrote again"}),
    );
    assert_eq!(st, 200, "{c}");
    let bot_comment = c["comment"].as_str().unwrap().to_string();

    let h = ok(
        &aiko,
        json!({"action": "space_hook_create", "space": studio, "name": "Alerts", "kind": "post"}),
    );
    let now = blastfurnace_proto::now_ms() / 1000;
    let (st, out) = deliver(
        &url,
        h["hook"]["url"].as_str().unwrap(),
        h["secret"].as_str().unwrap(),
        now,
        &json!({"title": "Disk nearly full", "body": "92% used"}),
    );
    assert_eq!(st, 200, "{out}");
    let hook_post = out["post"].as_str().unwrap().to_string();

    // People comment from their own apps, aiko on the same account as the token.
    ok(&aiko, json!({"action": "sync"}));
    let mine = ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Paid it"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "sync"}));
    let kens = ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "Thanks"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    let own = ok(
        &ken,
        json!({"action": "post", "space": studio, "title": "Lunch?"}),
    );
    let ken_post = own["post"].as_str().unwrap().to_string();
    ok(&ken, json!({"action": "sync"}));

    let integration = json!({"kind": "integration", "name": "Butter"});
    let hook = json!({"kind": "space_hook", "name": "Alerts"});
    let check_cards = |posts: &Value| {
        let by = |id: &str| {
            posts
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap_or_else(|| panic!("{id} in {posts}"))
                .clone()
        };
        assert_eq!(by(&post)["via"], integration, "{posts}");
        assert_eq!(by(&hook_post)["via"], hook, "{posts}");
        assert!(by(&ken_post).get("via").is_none(), "{posts}");
    };
    let check_comments = |comments: &Value| {
        let by = |id: &str| {
            comments
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap_or_else(|| panic!("{id} in {comments}"))
                .clone()
        };
        assert_eq!(by(&bot_comment)["via"], integration, "{comments}");
        assert!(by(&mine).get("via").is_none(), "{comments}");
        assert!(by(&kens).get("via").is_none(), "{comments}");
    };

    // Ken's replica: the feed, the post and its comments.
    let feed = ok(&ken, json!({"action": "feed", "space": studio}));
    check_cards(&feed);
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["via"], integration, "{tree}");
    check_comments(&tree["comments"]);
    // The card's latest comments are people's.
    for c in tree["card"]["latest"].as_array().unwrap() {
        assert!(c.get("via").is_none(), "{c}");
    }
    let lanes = ok(&ken, json!({"action": "lanes"}));
    assert!(
        lanes
            .to_string()
            .contains(r#""via":{"kind":"space_hook","name":"Alerts"}"#),
        "{lanes}"
    );
    let found = ok(&ken, json!({"action": "search", "query": "Invoice"}));
    let hit = found
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["target"] == post.as_str())
        .unwrap_or_else(|| panic!("{found}"));
    assert_eq!(hit["via"], integration, "{found}");

    // The server's views, for a browser with no replica.
    let token = ken.session().unwrap().unwrap().token;
    let (st, v) = get(&url, &format!("/v1/view/feed?space={studio}"), &token);
    assert_eq!(st, 200, "{v}");
    check_cards(&v["posts"]);
    let (st, v) = get(&url, &format!("/v1/view/post/{post}"), &token);
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["card"]["via"], integration, "{v}");
    check_comments(&v["comments"]);
    let (st, v) = get(&url, &format!("/v1/view/post/{hook_post}"), &token);
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["card"]["via"], hook, "{v}");
}

/// Mail passed on by a rule: a post that is only a PDF, retried safely
/// with an Idempotency-Key, refusals with a reason code, and a quoted
/// `@everyone` that calls nobody.
#[test]
fn mail_rules_post_files_once_and_quote_safely() {
    let (url, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = person(&dir, &url, "aiko");
    let studio = space(&aiko, "Studio");
    let (tok, _) = token_for(&aiko, &[&studio], &["post", "comment", "upload"]);

    let pdf = b"%PDF-1.4\n1 0 obj << >> endobj\ntrailer << >>\n%%EOF\n";
    let (st, up) = upload(&url, &tok, "?name=invoice.pdf&mime=application/pdf", pdf);
    assert_eq!(st, 200, "{up}");
    let file = up["file"]["id"].as_str().unwrap().to_string();
    let keyed = |path: &str, key: &str, body: Value| -> (u16, Value) {
        let r = http()
            .post(format!("{url}{path}"))
            .bearer_auth(&tok)
            .header("idempotency-key", key)
            .json(&body)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap_or(Value::Null))
    };
    let path = format!("/v1/spaces/{studio}/posts");
    let body = json!({"files": [file], "body": "> Hi @everyone, see attached"});
    let (st, first) = keyed(&path, "mail-<a1@example.com>", body.clone());
    assert_eq!(st, 200, "{first}");
    let (st, again) = keyed(&path, "mail-<a1@example.com>", body.clone());
    assert_eq!(st, 200, "{again}");
    assert_eq!(again["post"], first["post"]);
    assert_eq!(again["replayed"], true);
    let (st, other) = keyed(
        &path,
        "mail-<a1@example.com>",
        json!({"title": "Different"}),
    );
    assert_eq!(st, 422, "{other}");
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": first["post"]}));
    assert!(
        tree.to_string().contains("\"title\":\"invoice.pdf\""),
        "{tree}"
    );
    let posts = ok(&aiko, json!({"action": "feed"}));
    assert_eq!(
        posts.to_string().matches("invoice.pdf").count(),
        1,
        "{posts}"
    );
    // A comment with the same key is still one comment.
    let cpath = format!("/v1/posts/{}/comments", first["post"].as_str().unwrap());
    let (_, c1) = keyed(&cpath, "c-1", json!({"body": "From Kim"}));
    let (_, c2) = keyed(&cpath, "c-1", json!({"body": "From Kim"}));
    assert_eq!(c1["comment"], c2["comment"], "{c1} {c2}");

    // A refused file says why in a code that doesn't change.
    let (st, bad) = upload(
        &url,
        &tok,
        "?name=photo.png&mime=image/png",
        b"<svg onload=alert(1)>",
    );
    assert_eq!(st, 400, "{bad}");
    assert_eq!(bad["code"], "file_disguised", "{bad}");
    let (st, bad) = upload(
        &url,
        &tok,
        &format!("?name=a.pdf&mime=application/pdf&sha256={}", "0".repeat(64)),
        pdf,
    );
    assert_eq!(st, 400, "{bad}");
    assert_eq!(bad["code"], "file_hash_mismatch", "{bad}");
}
