// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Works with T3 Code, end to end, against a stand-in T3 Code environment:
//! OAuth sign-in, threads as posts, messages as comments, an approval
//! denied through a card, a turn's file changes as a Change post, a reply
//! sent back and not echoed, and webhook signatures.

use super::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "t3-test-access";

fn thread(status: &str, pending: i64, run_status: &str) -> Value {
    json!({
        "thread": {"threadId": "th_1", "projectId": "pr_1", "title": "Speed up the tests",
            "status": status, "activeRunId": "run_1", "latestRunId": "run_1", "branch": "t3/speed",
            "model": "test-model", "link": "https://t3.example/t/th_1", "linkedPullRequest": null,
            "pendingRequestCount": pending, "settled": false, "updatedAt": "2026-12-17T01:00:00Z"},
        "recentRuns": [{"runId": "run_1", "status": run_status}],
    })
}

fn item(pos: i64, kind: &str, status: &str, extra: Value) -> Value {
    let mut v = json!({"position": pos, "itemId": format!("it_{pos}"), "type": kind,
        "status": status, "runId": "run_1", "messageId": null, "title": null, "textTruncated": false});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn rpc(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn tool(id: &Value, out: Value) -> String {
    rpc(
        id,
        json!({"content": [{"type": "text", "text": out.to_string()}]}),
    )
}

/// T3 Code's OAuth endpoints and MCP endpoint, stood in for.
fn stand_in(state: Arc<Mutex<Value>>) -> String {
    let handler: Arc<Handler> = Arc::new(move |method, path, h, body| {
        let path = path.split('?').next().unwrap_or("");
        let text = String::from_utf8_lossy(body).to_string();
        match (method, path) {
            ("POST", "/oauth/mcp/register") => {
                let v: Value = serde_json::from_slice(body).unwrap();
                state.lock().unwrap()["redirect"] = v["redirect_uris"][0].clone();
                (201, vec![], json!({"client_id": "cid-test"}).to_string())
            }
            ("POST", "/oauth/mcp/token")
                if text.contains("code=code-1")
                    && text.contains("client_id=cid-test")
                    && text.contains("code_verifier=") =>
            {
                (
                    200,
                    vec![],
                    json!({"access_token": TOKEN, "token_type": "Bearer", "expires_in": 2_592_000})
                        .to_string(),
                )
            }
            ("POST", "/mcp") => {
                if h.get("authorization").map(String::as_str) != Some(&format!("Bearer {TOKEN}")) {
                    return (401, vec![], "{}".into());
                }
                let v: Value = serde_json::from_slice(body).unwrap();
                let id = v["id"].clone();
                let mut st = state.lock().unwrap();
                match v["method"].as_str().unwrap_or("") {
                    "initialize" => (
                        200,
                        vec![("mcp-session-id".into(), "sess-1".into())],
                        rpc(
                            &id,
                            json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                                "serverInfo": {"name": "stand-in", "version": "0"}}),
                        ),
                    ),
                    "notifications/initialized" => (202, vec![], String::new()),
                    "events/subscribe" => {
                        st["subs"].as_array_mut().unwrap().push(v["params"].clone());
                        (
                            200,
                            vec![],
                            rpc(
                                &id,
                                json!({"resultType": "complete", "id": "sub_1",
                                    "refreshBefore": "2099-01-01T00:00:00Z", "cursor": "c0", "truncated": false}),
                            ),
                        )
                    }
                    "tools/call" => {
                        let name = v["params"]["name"].as_str().unwrap_or("").to_string();
                        let args = v["params"]["arguments"].clone();
                        st["calls"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({"name": name, "args": args}));
                        match name.as_str() {
                            "t3_thread_list" => {
                                let threads = match &st["threads"] {
                                    Value::Array(a) => a.clone(),
                                    _ => vec![st["read"]["thread"].clone()],
                                };
                                (
                                    200,
                                    vec![],
                                    tool(
                                        &id,
                                        json!({"threads": threads, "nextCursor": null, "total": threads.len()}),
                                    ),
                                )
                            }
                            "t3_thread_read" => {
                                let after = args["afterPosition"].as_i64().unwrap_or(-1);
                                let items: Vec<Value> = st["items"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .filter(|i| i["position"].as_i64().unwrap() > after)
                                    .cloned()
                                    .collect();
                                let next =
                                    items.last().map(|i| i["position"].as_i64().unwrap() + 1);
                                let mut out = st["read"].clone();
                                let listed = st["threads"].as_array().and_then(|a| {
                                    a.iter().find(|t| t["threadId"] == args["threadId"])
                                });
                                if let Some(t) = listed {
                                    out["thread"] = t.clone();
                                }
                                out["items"] = json!(items);
                                out["nextPosition"] = json!(next);
                                out["hasMore"] = json!(false);
                                // Answered as an event stream, as T3 Code may.
                                let sse = format!("event: message\ndata: {}\n\n", tool(&id, out));
                                (
                                    200,
                                    vec![("content-type".into(), "text/event-stream".into())],
                                    sse,
                                )
                            }
                            "t3_thread_interrupt" => (
                                200,
                                vec![],
                                tool(
                                    &id,
                                    json!({"threadId": "th_1", "runId": args["runId"], "status": "interrupt_requested"}),
                                ),
                            ),
                            "t3_thread_send" => (
                                200,
                                vec![],
                                tool(
                                    &id,
                                    json!({"threadId": "th_1", "messageId": "m_9", "runId": "run_2",
                                    "status": "queued", "delivery": "started"}),
                                ),
                            ),
                            _ => (
                                200,
                                vec![],
                                rpc(
                                    &id,
                                    json!({"isError": true, "content": [{"type": "text", "text": "unknown tool"}]}),
                                ),
                            ),
                        }
                    }
                    _ => (200, vec![], rpc(&id, json!({}))),
                }
            }
            _ => (404, vec![], "{}".into()),
        }
    });
    tiny_server(handler)
}

fn deliver(url: &str, conn: &str, secret: &str, body: &Value, tamper: bool) -> u16 {
    let raw = body.to_string();
    let ts = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs())
    .to_string();
    let mut sig = blastfurnace_server::t3code::sign(secret, "msg_1", &ts, raw.as_bytes());
    if tamper {
        sig = blastfurnace_server::t3code::sign(secret, "msg_1", &ts, b"{}");
    }
    crate::tests::http()
        .post(format!("{url}/v1/t3/hook/{conn}"))
        .header("content-type", "application/json")
        .header("webhook-id", "msg_1")
        .header("webhook-timestamp", ts)
        .header("webhook-signature", sig)
        .body(raw)
        .send()
        .unwrap()
        .status()
        .as_u16()
}

fn bodies(tree: &Value) -> Vec<String> {
    tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap_or("").to_string())
        .collect()
}

fn field<'a>(card: &'a Value, label: &str) -> &'a str {
    card["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .and_then(|f| f["value"].as_str())
        .unwrap_or("")
}

#[test]
fn t3_code_threads_become_posts() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    let state = Arc::new(Mutex::new(
        json!({"subs": [], "calls": [], "read": thread("waiting", 1, "waiting"),
        "items": [
            item(0, "user_message", "completed", json!({"messageId": "m_1", "createdBy": "user", "text": "Find why the tests are slow"})),
            item(1, "command_execution", "completed", json!({"commandInput": "cargo test", "text": "$ cargo test\nok"})),
            item(2, "file_change", "completed", json!({"fileOperation": "edit", "text": "src/lib.rs\n+3 -1\n@@ -1 +1 @@"})),
            item(3, "assistant_message", "completed", json!({"messageId": "m_2", "createdBy": "agent", "text": "The fixture was rebuilt each time; I cached it."})),
            item(4, "approval_request", "waiting", json!({"text": "Run `rm -rf target`"})),
        ]}),
    ));
    let t3 = stand_in(state.clone());

    // Only https addresses (a loopback stand-in in debug builds).
    err(
        &aiko,
        json!({"action": "connect_t3", "space": space, "url": "http://t3.example"}),
    );
    err(
        &ken,
        json!({"action": "connect_t3", "space": space, "url": t3}),
    );
    let added = ok(
        &aiko,
        json!({"action": "connect_t3", "space": space, "url": format!("{t3}/mcp")}),
    );
    assert_eq!(added["status"], "needs sign-in");
    let conn = added["id"].as_str().unwrap().to_string();
    let link = added["sign_in"].as_str().unwrap();
    assert!(
        link.starts_with(&format!(
            "{t3}/oauth/mcp/authorize?response_type=code&client_id=cid-test"
        )) && link.contains("code_challenge_method=S256"),
        "{link}"
    );
    assert_eq!(
        state.lock().unwrap()["redirect"],
        "http://127.0.0.1/v1/t3/oauth"
    );
    let st8 = link
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .replace("%2E", ".");
    let page = crate::tests::http_get(format!("{url}/v1/t3/oauth?code=code-1&state={st8}"))
        .unwrap()
        .text()
        .unwrap();
    assert!(page.contains("at T3 Code"), "{page}");
    let t3 = ok(&aiko, json!({"action": "t3_connections", "space": space}))[0]["id"].clone();
    ok(
        &aiko,
        json!({"action": "t3_sign_in", "t3": t3, "code": crate::tests::shown_code(&page)}),
    );
    let list = ok(&aiko, json!({"action": "t3_connections", "space": space}));
    assert_eq!(list[0]["status"], "connected", "{list}");
    assert_eq!(list[0]["webhooks"], true, "{list}");
    assert!(!list.to_string().contains(TOKEN));
    assert!(!list.to_string().contains("whsec_"));

    // Webhooks were asked for, for each milestone, with our secret.
    let subs = state.lock().unwrap()["subs"].clone();
    assert_eq!(subs.as_array().unwrap().len(), 4, "{subs}");
    assert_eq!(subs[0]["name"], "thread.run_settled");
    assert_eq!(
        subs[0]["delivery"]["url"],
        format!("http://127.0.0.1/v1/t3/hook/{conn}")
    );
    let secret = subs[0]["delivery"]["secret"].as_str().unwrap().to_string();
    assert!(secret.starts_with("whsec_"));

    // The thread is a post; its messages comments; the approval on the card.
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let tpost = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Speed up the tests")
        .cloned()
        .unwrap_or_else(|| panic!("no thread post in {feed}"));
    let post = tpost["id"].as_str().unwrap().to_string();
    let card = &tpost["card"];
    assert_eq!(card["kind"], "t3_thread");
    assert_eq!(field(card, "State"), "Waiting for approval");
    assert_eq!(field(card, "Waiting on"), "Run `rm -rf target`");
    assert_eq!(field(card, "Branch"), "t3/speed");
    assert_eq!(
        card["actions"][1]["params"],
        json!({"do": "deny", "post": post, "run": "run_1"})
    );
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let b = bodies(&tree);
    assert!(b[0].contains("Find why the tests are slow"), "{b:?}");
    assert!(
        b[1].contains("Ran `cargo test`") && b[1].contains("Edited `src/lib.rs` (+3 −1)"),
        "{b:?}"
    );
    assert!(
        b[2].starts_with("**Agent**") && b[2].contains("cached it"),
        "{b:?}"
    );
    assert!(b[3].contains("Approval needed"), "{b:?}");
    assert!(
        !feed.to_string().contains("t3_change"),
        "the turn hasn't ended"
    );

    // Denying: reviewers and up, after confirming, through the card.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "deny"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "card_action", "target": post, "id": "deny", "confirmed": true}),
    );
    assert!(e.to_string().contains("forbidden"), "{e}");
    // Approving can't be done from outside T3 Code.
    let e = err(
        &aiko,
        json!({"action": "t3_action", "post": post, "do": "approve"}),
    );
    assert!(e.to_string().contains("unsupported"), "{e}");
    // After the deny, the stand-in's turn is interrupted and settles.
    ok(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "deny", "confirmed": true}),
    );
    {
        let st = state.lock().unwrap();
        let calls = st["calls"].as_array().unwrap();
        let i = calls
            .iter()
            .find(|c| c["name"] == "t3_thread_interrupt")
            .expect("interrupted");
        assert_eq!(i["args"]["runId"], "run_1");
        assert_eq!(i["args"]["threadId"], "th_1");
    }
    {
        let mut st = state.lock().unwrap();
        st["read"] = thread("idle", 0, "interrupted");
        st["read"]["thread"]["updatedAt"] = json!("2026-12-17T02:00:00Z");
        st["items"].as_array_mut().unwrap().push(item(
            5,
            "assistant_message",
            "completed",
            json!({"messageId": "m_3", "createdBy": "agent", "text": "Stopped as asked."}),
        ));
    }

    // A webhook with a bad signature is refused; one for no connection is gone.
    let settled = json!({"eventId": "evt_1", "name": "thread.run_settled", "timestamp": "2026-12-17T02:00:00Z",
        "data": {"type": "thread.run_settled", "id": "ms_1", "threadId": "th_1", "projectId": "pr_1",
            "parentThreadId": null, "actor": {"type": "user"}, "isSubagentChild": false,
            "occurredAt": "2026-12-17T02:00:00Z", "runId": "run_1", "outcome": "interrupted"},
        "cursor": "c1"});
    assert_eq!(deliver(&url, &conn, &secret, &settled, true), 403);
    assert_eq!(deliver(&url, "t3_nope", &secret, &settled, false), 410);
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert!(!bodies(&tree).iter().any(|b| b.contains("Stopped as asked")));

    // A signed one: the thread is read again.
    assert_eq!(deliver(&url, &conn, &secret, &settled, false), 200);
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let b = bodies(&tree);
    assert!(b.iter().any(|x| x.contains("denied the request")), "{b:?}");
    assert!(b.iter().any(|x| x.contains("Stopped as asked")), "{b:?}");
    assert!(
        b.iter().any(|x| x.contains("Changed 1 file (+3 −1)")),
        "{b:?}"
    );
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let change = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["card"]["kind"] == "t3_change")
        .cloned()
        .unwrap_or_else(|| panic!("no change post in {feed}"));
    assert_eq!(field(&change["card"], "Lines"), "+3 −1");
    assert_eq!(field(&change["card"], "Changed"), "src/lib.rs");
    assert_eq!(field(&change["card"], "Turn"), "interrupted");
    let tpost = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == post.as_str())
        .unwrap();
    assert_eq!(field(&tpost["card"], "State"), "Idle");
    assert_eq!(tpost["card"]["actions"].as_array().unwrap().len(), 1);

    // A reply goes into the thread, and doesn't come back twice.
    ok(
        &ken,
        json!({"action": "t3_action", "post": post, "do": "reply", "body": "Please add a regression test"}),
    );
    {
        let mut st = state.lock().unwrap();
        let sent = st["calls"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "t3_thread_send")
            .cloned()
            .expect("sent");
        assert!(sent["args"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Please add a regression test\n\n— Ken, from Blastfurnace"));
        st["read"]["thread"]["updatedAt"] = json!("2026-12-17T03:00:00Z");
        st["items"].as_array_mut().unwrap().push(item(
            6,
            "user_message",
            "completed",
            json!({"messageId": "m_9", "createdBy": "user", "creationSource": "mcp",
                "text": "Please add a regression test\n\n— Ken, from Blastfurnace"}),
        ));
    }
    ok(&aiko, json!({"action": "t3_sync", "t3": conn}));
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let b = bodies(&tree);
    assert_eq!(
        b.iter()
            .filter(|x| x.contains("Please add a regression test"))
            .count(),
        1,
        "{b:?}"
    );
    assert!(
        b.iter().any(|x| x.starts_with("**Ken** wrote in T3 Code")),
        "{b:?}"
    );

    // Ken can't disconnect; Aiko can.
    err(&ken, json!({"action": "disconnect_t3", "t3": conn}));
    ok(&aiko, json!({"action": "disconnect_t3", "t3": conn}));
    assert_eq!(
        ok(&aiko, json!({"action": "t3_connections", "space": space})),
        json!([])
    );
}

/// T3 Code's thread groups (a labs feature there) as commissions.
#[test]
fn t3_code_thread_groups_become_commissions() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let th = |id: &str, status: &str, group: Value| {
        let mut t = thread(status, 0, "completed")["thread"].clone();
        t["threadId"] = json!(id);
        t["title"] = json!(format!("Thread {id}"));
        if !group.is_null() {
            t["group"] = group;
        }
        t
    };
    let g = |name: &str| json!({"id": "release-2", "name": name, "icon": "rocket"});
    let state = Arc::new(Mutex::new(
        json!({"subs": [], "calls": [], "items": [], "read": thread("idle", 0, "completed"), "threads": [
            th("th_1", "running", g("Release 2")),
            th("th_2", "idle", g("Release 2")),
            th("th_3", "idle", Value::Null),
        ]}),
    ));
    let t3 = stand_in(state.clone());
    let conn = ok(
        &aiko,
        json!({"action": "connect_t3", "space": space, "url": t3, "token": TOKEN}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let look = || {
        ok(&aiko, json!({"action": "sync"}));
        ok(&aiko, json!({"action": "commissions", "space": space}))
    };
    let resync = |threads: Value| {
        state.lock().unwrap()["threads"] = threads;
        ok(&aiko, json!({"action": "t3_sync", "t3": conn}));
    };
    let v = look();
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    let cm = v[0]["id"].as_str().unwrap().to_string();
    assert_eq!(v[0]["title"], "Release 2");
    assert_eq!(v[0]["owner"]["handle"], "aiko");
    assert_eq!(v[0]["created_by"]["handle"], "furnace");
    assert_eq!(v[0]["status"], "running", "{v}");
    assert_eq!(v[0]["runs"].as_array().unwrap().len(), 2);
    let list = ok(&aiko, json!({"action": "t3_connections"}));
    assert_eq!(
        list[0]["groups"],
        json!([{"id": "release-2", "name": "Release 2", "commission": cm, "runs": 2}]),
        "{list}"
    );
    assert!(list[0]["error"].is_null(), "{list}");
    // A run that follows a thread isn't ours to stop; it says where to.
    let out = ok(
        &aiko,
        json!({"action": "commission_control", "commission": cm, "do": "pause"}),
    );
    assert_eq!(out["changed"], json!([]));
    assert!(
        out["refused"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("T3 Code"),
        "{out}"
    );
    // Renamed there; one thread asks for something, the other has left.
    let mut asks = th("th_1", "waiting", g("Release 2.1"));
    asks["waitingForInput"] = json!(true);
    resync(json!([asks, th("th_2", "idle", Value::Null)]));
    let v = look();
    assert_eq!(v[0]["title"], "Release 2.1");
    assert_eq!(v[0]["status"], "waiting", "{v}");
    assert_eq!(v[0]["runs"].as_array().unwrap().len(), 1);
    // No group in the whole list: switched off there, perhaps, so nothing
    // is taken out. Nothing changed means nothing sent.
    resync(json!([th("th_1", "idle", Value::Null)]));
    let v = look();
    assert_eq!(v[0]["status"], "done", "{v}");
    assert_eq!(v[0]["runs"].as_array().unwrap().len(), 1);
    let before = v[0]["updated_at"].clone();
    resync(json!([th("th_1", "idle", Value::Null)]));
    assert_eq!(look()[0]["updated_at"], before);
    // Aiko's own title stays when it's renamed there again.
    ok(
        &aiko,
        json!({"action": "commission", "commission": cm, "title": "The big one"}),
    );
    resync(json!([th("th_1", "running", g("Release 3"))]));
    let v = look();
    assert_eq!(
        (&v[0]["title"], &v[0]["status"]),
        (&json!("The big one"), &json!("running"))
    );
    // Disconnected: its run ends rather than running for ever.
    ok(&aiko, json!({"action": "disconnect_t3", "t3": conn}));
    assert_eq!(look()[0]["counts"]["running"], 0);
}
