// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A stand-in for Microsoft, for tests and for trying the bridge without a
//! Microsoft account (debug builds only). One address on this machine
//! plays Entra's token endpoint, the Bot Connector with its signing keys,
//! and Microsoft Graph for one organisation with one team. Give it as
//! `base` to `teams_connect`, with [`TENANT`], [`CLIENT`] and [`SECRET`].
//!
//! What it is told, as JSON, under `/standin`:
//!
//! - `GET /standin`: `{sent, updated, deleted}`, what the bridge did.
//! - `POST /standin/deliver {activity?, claims?, key?}`: signs an activity
//!   and delivers it to the server's events endpoint, answering `{status,
//!   body, activity}`. `activity` is laid over a message from Mia in the
//!   `General` channel (a `null` takes a member away), `claims` over the
//!   token's; `key: "stranger"` signs with a key Microsoft doesn't list.
//!   `{"say": "Hello", "reply_to"?, "from"?}` is the short way.
//! - `POST /standin/fail {status, code?, retry_after?, times?}`: the next
//!   sends fail so.
//! - `POST /standin/history [chatMessage…]`: what Graph answers.

use super::auth::{TestKey, ISSUER};
use crate::bridge::digest;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use blastfurnace_proto::now_ms;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub const TENANT: &str = "aaaaaaaa-0000-4000-8000-000000000001";
pub const CLIENT: &str = "bbbbbbbb-0000-4000-8000-000000000002";
/// Made up, and good for nothing but this stand-in.
pub const SECRET: &str = "stand-in-secret";
pub const GROUP: &str = "cccccccc-0000-4000-8000-000000000003";
/// The team's id, which is its General channel's too.
pub const TEAM: &str = "19:general@thread.tacv2";

pub struct Standin {
    base: String,
    events_url: String,
    key: TestKey,
    stranger: TestKey,
    state: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    sent: Vec<Value>,
    updated: Vec<Value>,
    deleted: Vec<Value>,
    history: Vec<Value>,
    fail: Option<(Value, i64)>,
    ids: i64,
}

/// Plays Microsoft on `listener` for the server at `server`
/// (`http://127.0.0.1:8787`).
pub async fn serve(listener: tokio::net::TcpListener, server: &str) -> anyhow::Result<()> {
    let me = Standin {
        base: format!("http://{}", listener.local_addr()?),
        events_url: format!("{}/v1/teams/events", server.trim_end_matches('/')),
        key: TestKey::new("stand-in-key"),
        stranger: TestKey::new("stranger-key"),
        state: Mutex::default(),
    };
    let app = Router::new().fallback(answer).with_state(Arc::new(me));
    axum::serve(listener, app).await?;
    Ok(())
}

fn unescape(p: &str) -> String {
    let b = p.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| p.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lays `over` over `v`, member by member; null takes one away.
fn lay(v: &mut Value, over: &Value) {
    let (Some(a), Some(b)) = (v.as_object_mut(), over.as_object()) else {
        *v = over.clone();
        return;
    };
    for (k, x) in b {
        if x.is_null() {
            a.remove(k);
        } else {
            lay(a.entry(k.clone()).or_insert(Value::Null), x);
        }
    }
}

/// A made-up person's Entra id.
pub fn person_id(name: &str) -> String {
    let h = digest(name);
    format!(
        "{}-{}-4{}-8{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..15],
        &h[15..18],
        &h[18..30]
    )
}

impl Standin {
    fn service(&self) -> String {
        format!("{}/svc/", self.base)
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn new_id(&self) -> String {
        let mut s = self.seen();
        s.ids += 1;
        (now_ms() + s.ids * 1_000).to_string()
    }

    fn message(&self, b: &Value) -> Value {
        let id = self.new_id();
        let name = b["from"].as_str().unwrap_or("Mia");
        let over = &b["activity"];
        let id = over["id"].as_str().unwrap_or(&id).to_string();
        let root = b["reply_to"].as_str().unwrap_or(&id);
        let channel = over["channelData"]["channel"]["id"]
            .as_str()
            .unwrap_or(TEAM);
        let mut a = json!({
            "type": "message", "id": id, "timestamp": now_ms().to_string(),
            "channelId": "msteams", "serviceUrl": self.service(),
            "from": {"id": format!("29:{name}"), "name": name, "aadObjectId": person_id(name)},
            "recipient": {"id": format!("28:{CLIENT}"), "name": "Blastfurnace"},
            "conversation": {"id": format!("{channel};messageid={root}"), "conversationType": "channel",
                "isGroup": true, "tenantId": TENANT},
            "channelData": {"tenant": {"id": TENANT}, "channel": {"id": channel},
                "team": {"id": TEAM, "name": "Studio", "aadGroupId": GROUP}},
            "textFormat": "plain", "text": b["say"].as_str().unwrap_or(""),
        });
        if !over.is_null() {
            lay(&mut a, over);
        }
        a
    }

    async fn deliver(&self, b: &Value) -> Value {
        let a = self.message(b);
        let now = now_ms() / 1000;
        let mut claims = json!({"iss": ISSUER, "aud": CLIENT, "nbf": now - 60, "exp": now + 3_600,
            "serviceurl": a["serviceUrl"]});
        if !b["claims"].is_null() {
            lay(&mut claims, &b["claims"]);
        }
        let key = if b["key"] == "stranger" {
            &self.stranger
        } else {
            &self.key
        };
        let sent = reqwest::Client::new()
            .post(&self.events_url)
            .bearer_auth(key.sign(&claims))
            .json(&a)
            .send()
            .await;
        match sent {
            Ok(r) => {
                let status = r.status().as_u16();
                let body: Value = r.json().await.unwrap_or_default();
                json!({"status": status, "body": body, "activity": a})
            }
            Err(e) => json!({"status": 0, "body": e.to_string(), "activity": a}),
        }
    }

    fn token(&self, body: &str) -> (u16, Value) {
        let f: std::collections::HashMap<String, String> = body
            .split('&')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.to_string(), unescape(v)))
            .collect();
        let is = |k: &str, v: &str| f.get(k).is_some_and(|x| x == v);
        if !is("client_id", CLIENT) || !is("client_secret", SECRET) {
            return (401, json!({"error": "invalid_client"}));
        }
        let what = if f.get("scope").is_some_and(|s| s.contains("graph")) {
            "graph"
        } else {
            "bot"
        };
        (
            200,
            json!({"token_type": "Bearer", "expires_in": 3599, "access_token": what}),
        )
    }

    fn graph(&self, path: &[&str]) -> (u16, Value) {
        let s = self.seen();
        let find = |list: &Value, id: &str| {
            list.as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == id)
                .cloned()
        };
        let all = Value::Array(s.history.clone());
        let got = match path {
            ["teams", GROUP, "channels", TEAM, "messages"] => Some(json!({"value": all})),
            ["teams", GROUP, "channels", TEAM, "messages", id] => find(&all, id),
            ["teams", GROUP, "channels", TEAM, "messages", id, "replies", r] => {
                find(&all, id).and_then(|m| find(&m["replies"], r))
            }
            _ => None,
        };
        got.map_or((404, json!({"error": {"code": "NotFound"}})), |v| (200, v))
    }

    fn connector(&self, m: &Method, path: &[&str], body: Value) -> (u16, Option<i64>, Value) {
        match path {
            ["teams", TEAM] => {
                return (
                    200,
                    None,
                    json!({"id": TEAM, "name": "Studio", "aadGroupId": GROUP}),
                )
            }
            ["teams", TEAM, "conversations"] => {
                return (
                    200,
                    None,
                    json!({"conversations": [
                        {"id": TEAM, "name": null, "type": "standard"},
                        {"id": "19:design@thread.tacv2", "name": "Design", "type": "standard"},
                        {"id": "19:board@thread.tacv2", "name": "Board", "type": "private"},
                        {"id": "19:partners@thread.tacv2", "name": "Partners", "type": "shared"}]}),
                )
            }
            _ => {}
        }
        let id = self.new_id();
        let mut s = self.seen();
        if let Some((f, n)) = s.fail.take() {
            if n > 1 {
                s.fail = Some((f.clone(), n - 1));
            }
            let status = f["status"].as_u64().unwrap_or(500) as u16;
            let v = json!({"error": {"code": f["code"], "message": "told to fail"}});
            return (status, f["retry_after"].as_i64(), v);
        }
        match path {
            ["conversations", conv, "activities"] if m == Method::POST => {
                s.sent
                    .push(json!({"conversation": conv, "id": id, "activity": body}));
                (201, None, json!({"id": id}))
            }
            ["conversations", conv, "activities", id] if m == Method::PUT => {
                s.updated
                    .push(json!({"conversation": conv, "id": id, "activity": body}));
                (200, None, json!({"id": id}))
            }
            ["conversations", conv, "activities", id] if m == Method::DELETE => {
                s.deleted.push(json!({"conversation": conv, "id": id}));
                (200, None, json!({}))
            }
            _ => (404, None, json!({"error": {"code": "NotFound"}})),
        }
    }
}

async fn answer(
    State(me): State<Arc<Standin>>,
    method: Method,
    uri: Uri,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let parts: Vec<String> = uri
        .path()
        .trim_matches('/')
        .split('/')
        .map(unescape)
        .collect();
    let path: Vec<&str> = parts.iter().map(String::as_str).collect();
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let bearer = |t: &str| {
        h.get("authorization")
            .is_some_and(|a| a.as_bytes() == format!("Bearer {t}").as_bytes())
    };
    let no = (401, None, json!({"error": {"code": "Unauthorized"}}));
    let (status, wait, out) = match path.as_slice() {
        [TENANT, "oauth2", "v2.0", "token"] => {
            let (s, v) = me.token(&String::from_utf8_lossy(&body));
            (s, None, v)
        }
        ["studio.example.com", "v2.0", ".well-known", "openid-configuration"] => {
            let issuer = format!("https://login.microsoftonline.com/{TENANT}/v2.0");
            (200, None, json!({ "issuer": issuer }))
        }
        ["v1", ".well-known", "openidconfiguration"] => {
            let keys = format!("{}/v1/.well-known/keys", me.base);
            (200, None, json!({"issuer": ISSUER, "jwks_uri": keys}))
        }
        ["v1", ".well-known", "keys"] => (200, None, me.key.jwks(&["msteams"])),
        ["svc", "v3", rest @ ..] if bearer("bot") => me.connector(&method, rest, v),
        ["v1.0", rest @ ..] if bearer("graph") => {
            let (s, v) = me.graph(rest);
            (s, None, v)
        }
        ["standin"] => {
            let s = me.seen();
            let v = json!({"sent": s.sent, "updated": s.updated, "deleted": s.deleted});
            (200, None, v)
        }
        ["standin", "deliver"] => (200, None, me.deliver(&v).await),
        ["standin", "fail"] => {
            let n = v["times"].as_i64().unwrap_or(1);
            me.seen().fail = Some((v, n));
            (200, None, json!({}))
        }
        ["standin", "history"] => {
            me.seen().history = v.as_array().cloned().unwrap_or_default();
            (200, None, json!({}))
        }
        _ => no,
    };
    let mut r = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(out),
    )
        .into_response();
    if let Some(w) = wait {
        r.headers_mut().insert("retry-after", w.into());
    }
    r
}
