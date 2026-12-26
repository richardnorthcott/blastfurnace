// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: an integration token hearing what happens in its spaces
//! (`integrations.events`), by subscribed address and by asking, as n8n
//! and Zapier do; what it must never hear; and moving a task on by REST.

use crate::integrations_tests::{get, person, send, space, start, token_for};
use crate::tests::{http, ok};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

/// One delivery: its headers (lower case) and body as sent.
type Got = (String, String);

/// An address that answers whatever `status` says and hands on what came.
fn listen(status: Arc<AtomicU16>) -> (String, Receiver<Got>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/webhook/abc", l.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let mut raw = vec![];
            let mut buf = [0u8; 4096];
            let (head, body) = loop {
                let n = c.read(&mut buf).unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let t = String::from_utf8_lossy(&raw).to_string();
                if let Some((h, b)) = t.split_once("\r\n\r\n") {
                    let h = h.to_ascii_lowercase();
                    let len: usize = h
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if b.len() >= len || n == 0 {
                        break (h, b.to_string());
                    }
                }
                if n == 0 {
                    break (String::new(), String::new());
                }
            };
            let st = status.load(Ordering::SeqCst);
            let _ = write!(
                c,
                "HTTP/1.1 {st} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            let _ = tx.send((head, body));
        }
    });
    (url, rx)
}

fn next(rx: &Receiver<Got>) -> Value {
    let (_, b) = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("a delivery");
    serde_json::from_str(&b).unwrap()
}

fn quiet(rx: &Receiver<Got>) {
    if let Ok((_, b)) = rx.recv_timeout(Duration::from_secs(3)) {
        panic!("nothing should have come: {b}");
    }
}

fn delete(url: &str, path: &str, token: &str) -> u16 {
    http()
        .delete(format!("{url}{path}"))
        .bearer_auth(token)
        .send()
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn a_subscribed_address_hears_signed_events_of_its_spaces_only() {
    let (url, dir) = start();
    let aiko = person(&dir, &url, "aiko");
    let (studio, other) = (space(&aiko, "Studio"), space(&aiko, "Private"));
    let (tok, id) = token_for(&aiko, &[&studio], &["events", "post", "task", "comment"]);
    let st = Arc::new(AtomicU16::new(200));
    let (hook, rx) = listen(st.clone());
    let subs = "/v1/integration/subscriptions";

    // Only with the scope, for spaces of the token, for events that exist.
    let (plain, _) = token_for(&aiko, &[&studio], &["post", "read"]);
    let want =
        json!({"url": hook, "events": ["post", "task", "task_done", "comment", "post_resolved"]});
    assert_eq!(send(&url, subs, &plain, want.clone()).0, 403);
    assert_eq!(get(&url, "/v1/integration/events", &plain).0, 403);
    let mut bad = want.clone();
    bad["space"] = json!(other);
    assert_eq!(send(&url, subs, &tok, bad).0, 403);
    assert_eq!(
        send(
            &url,
            subs,
            &tok,
            json!({"url": hook, "events": ["everything"]})
        )
        .0,
        400
    );
    // Never into the server's own network.
    let lan = json!({"url": "http://10.0.0.5/webhook", "events": ["post"]});
    assert_eq!(send(&url, subs, &tok, lan).0, 400);

    let (code, sub) = send(&url, subs, &tok, want);
    assert_eq!(code, 200, "{sub}");
    let (sid, secret) = (
        sub["id"].as_str().unwrap().to_string(),
        sub["secret"].as_str().unwrap().to_string(),
    );

    // A post elsewhere isn't told; one in the space is, signed.
    ok(
        &aiko,
        json!({"action": "post", "space": other, "title": "Salaries"}),
    );
    let p = ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "Kiln is hot", "body": "1200 °C"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let (head, body) = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    let ev: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(ev["type"], "post", "{ev}");
    assert_eq!(ev["post"]["id"], json!(p));
    assert_eq!(ev["post"]["title"], "Kiln is hot");
    assert_eq!(ev["post"]["author"]["handle"], "aiko");
    assert_eq!(ev["space"]["name"], "Studio");
    assert_eq!(ev["subscription"], json!(sid));
    let h = |k: &str| {
        head.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}: ")))
            .unwrap()
            .to_string()
    };
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(format!("{}.{body}", h("x-blastfurnace-timestamp")).as_bytes());
    assert_eq!(
        h("x-blastfurnace-signature"),
        format!("sha256={}", hex::encode(m.finalize().into_bytes()))
    );

    // What the token itself writes doesn't come back to it.
    let (code, _) = send(
        &url,
        &format!("/v1/spaces/{studio}/posts"),
        &tok,
        json!({"title": "From n8n"}),
    );
    assert_eq!(code, 200);
    // A task is new once and done once, however often it is saved.
    let t = ok(
        &aiko,
        json!({"action": "task", "post": p, "title": "Open the kiln", "owner": "aiko"}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    let ev = next(&rx);
    assert_eq!(
        (&ev["type"], &ev["task"]["id"]),
        (&json!("task"), &json!(t))
    );
    assert_eq!(ev["task"]["owner"]["handle"], "aiko");
    ok(
        &aiko,
        json!({"action": "task_status", "task": t, "status": "doing"}),
    );
    ok(
        &aiko,
        json!({"action": "task_status", "task": t, "status": "done"}),
    );
    ok(
        &aiko,
        json!({"action": "task", "post": p, "task": t, "title": "Open it", "status": "done"}),
    );
    let ev = next(&rx);
    assert_eq!(
        (&ev["type"], &ev["task"]["status"]),
        (&json!("task_done"), &json!("done"))
    );
    ok(&aiko, json!({"action": "resolve", "post": p}));
    assert_eq!(next(&rx)["type"], "post_resolved");

    // Lists show where it goes, never the whole address or the secret.
    let mine = ok(&aiko, json!({"action": "integration_tokens"}));
    let text = mine.to_string();
    assert!(
        text.contains("127.0.0.1") && !text.contains("/webhook/abc"),
        "{text}"
    );
    assert!(!text.contains(&secret), "{text}");
    assert_eq!(get(&url, &format!("{subs}/{sid}"), &tok).0, 200);
    // Another token can't see or end it.
    let (tok2, _) = token_for(&aiko, &[&studio], &["events"]);
    assert_eq!(get(&url, &format!("{subs}/{sid}"), &tok2).0, 404);
    assert_eq!(delete(&url, &format!("{subs}/{sid}"), &tok2), 404);

    // Something deleted while the address was down is never sent.
    st.store(500, Ordering::SeqCst);
    let c = ok(
        &aiko,
        json!({"action": "comment", "post": p, "body": "first"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(next(&rx)["comment"]["body"], "first");
    ok(&aiko, json!({"action": "delete", "target": c}));
    ok(
        &aiko,
        json!({"action": "comment", "post": p, "body": "second"}),
    );
    st.store(200, Ordering::SeqCst);
    let ev: Value = {
        let (_, b) = rx.recv_timeout(Duration::from_secs(70)).expect("the retry");
        serde_json::from_str(&b).unwrap()
    };
    assert_eq!(ev["comment"]["body"], "second", "{ev}");

    // Gone (410) ends it, and a revoked token's subscriptions go too.
    st.store(410, Ordering::SeqCst);
    ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "Last"}),
    );
    next(&rx);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(get(&url, &format!("{subs}/{sid}"), &tok).0, 404);
    st.store(200, Ordering::SeqCst);
    assert_eq!(
        send(&url, subs, &tok, json!({"url": hook, "events": "post"})).0,
        200
    );
    ok(
        &aiko,
        json!({"action": "integration_token_revoke", "id": id}),
    );
    ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "After"}),
    );
    quiet(&rx);
}

#[test]
fn a_token_that_asks_hears_each_event_once_and_only_while_a_member() {
    let (url, dir) = start();
    let aiko = person(&dir, &url, "aiko");
    let ben = person(&dir, &url, "ben");
    let studio = space(&aiko, "Studio");
    ok(
        &aiko,
        json!({"action": "add_member", "space": studio, "handle": "ben"}),
    );
    ok(&ben, json!({"action": "sync"}));
    for n in 1..=4 {
        ok(
            &aiko,
            json!({"action": "post", "space": studio, "title": format!("Old {n}")}),
        );
    }
    let (tok, _) = token_for(&ben, &[&studio], &["events", "task"]);
    let titles = |v: &Value| -> Vec<String> {
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["post"]["title"].as_str().unwrap().to_string())
            .collect()
    };
    // First: the last few, and where to go on from.
    let (code, v) = get(&url, "/v1/integration/events?events=post&limit=2", &tok);
    assert_eq!(code, 200, "{v}");
    assert_eq!(titles(&v), ["Old 3", "Old 4"]);
    let next = v["next"].as_str().unwrap().to_string();
    let path = |after: &str, limit: i64| {
        format!("/v1/integration/events?events=post,task_done&after={after}&limit={limit}")
    };
    let (_, v) = get(&url, &path(&next, 50), &tok);
    assert_eq!(v["events"], json!([]));
    for n in 1..=3 {
        ok(
            &aiko,
            json!({"action": "post", "space": studio, "title": format!("New {n}")}),
        );
    }
    // In pages, each once.
    let (_, a) = get(&url, &path(&next, 2), &tok);
    assert_eq!(
        (titles(&a), &a["more"]),
        (vec!["New 1".into(), "New 2".into()], &json!(true))
    );
    let (_, b) = get(&url, &path(a["next"].as_str().unwrap(), 2), &tok);
    assert_eq!(
        (titles(&b), &b["more"]),
        (vec!["New 3".to_string()], &json!(false))
    );
    assert_eq!(get(&url, &path("x", 2), &tok).0, 400);

    // Moving a task on, with the task scope.
    let post = b["events"][0]["post"]["id"].as_str().unwrap().to_string();
    let t = ok(
        &aiko,
        json!({"action": "task", "post": post, "title": "Fire it"}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, r) = send(
        &url,
        &format!("/v1/tasks/{t}/status"),
        &tok,
        json!({"status": "done"}),
    );
    assert_eq!((code, &r["post"]), (200, &json!(post)), "{r}");
    ok(&aiko, json!({"action": "sync"}));
    let all = ok(
        &aiko,
        json!({"action": "tasks", "space": studio, "include_closed": true}),
    );
    assert_eq!(all[0]["status"], "done", "{all}");
    let (nt, _) = token_for(&ben, &[&studio], &["events"]);
    let (code, _) = send(
        &url,
        &format!("/v1/tasks/{t}/status"),
        &nt,
        json!({"status": "todo"}),
    );
    assert_eq!(code, 403);

    // Encrypted spaces are refused.
    let sealed = ok(
        &ben,
        json!({"action": "create_space", "name": "Sealed", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _) = token_for(&ben, &[&sealed], &["events"]);
    let (code, v) = get(&url, &format!("/v1/integration/events?space={sealed}"), &st);
    assert_eq!(code, 403, "{v}");

    // Out of the space, it hears nothing more.
    ok(
        &aiko,
        json!({"action": "remove_member", "space": studio, "handle": "ben"}),
    );
    ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "Without Ben"}),
    );
    let (code, v) = get(&url, &path("0.0", 50), &tok);
    assert_eq!((code, &v["events"]), (200, &json!([])), "{v}");
}
