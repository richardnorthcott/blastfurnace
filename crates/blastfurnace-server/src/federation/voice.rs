// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Voice rooms and huddles in shared spaces (spec §14.10).
//!
//! A shared space's rooms live on its host, the room's **home**: the
//! live state, the signalling log, the SFU tokens and the TURN
//! credentials are all the host's. A partner's people use their own
//! server's voice routes as usual; for a space that server keeps a copy
//! of, it relays each request over the link (`POST /v1/federation/voice
//! {link, account, op, room?, body}`) and answers with the host's answer.
//! The host checks the link, that the account is homed at the partner and
//! is in the space, and then runs the request exactly as its own person's:
//! [`crate::perms::can`] decides, with the room's own settings. Audio and
//! video never pass through either server (a mesh, or the host's SFU).
//!
//! The partner remembers which link each room it has seen belongs to
//! (`fed_voice_rooms`), so requests naming a room go to the right host.
//! Long polls wait at most [`POLL_WAIT`] seconds on the host, under the
//! federation request timeout; the SSE stream isn't relayed.

use super::*;
use crate::{auth, blocking, ApiError, ApiResult};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};

/// The longest a relayed long poll waits on the host, in seconds.
pub const POLL_WAIT: u64 = 10;
/// What the host's relayed answer may be, at most.
const BODY_MAX: usize = 256 * 1024;

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/federation/voice", post(s2s_voice))
}

// MARK: partner side

/// Which request of the voice API this is: `(op, room, space)`.
fn classify(method: &Method, path: &str) -> Option<(&'static str, Option<String>)> {
    let rest = path.strip_prefix("/v1/voice/")?;
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let m = method.as_str();
    Some(match (m, parts.as_slice()) {
        ("GET", ["rooms"]) => ("list", None),
        ("POST", ["rooms"]) => ("create", None),
        ("POST", ["huddles"]) => ("huddle", None),
        ("GET", ["rooms", id]) => ("room", Some(id.to_string())),
        ("POST", ["rooms", id]) => ("update", Some(id.to_string())),
        ("DELETE", ["rooms", id]) | ("POST", ["rooms", id, "end"]) => {
            ("close", Some(id.to_string()))
        }
        ("POST", ["rooms", id, op]) => (
            match *op {
                "join" => "join",
                "leave" => "leave",
                "state" => "state",
                "signal" => "signal",
                "token" => "token",
                "moderate" => "moderate",
                "stage" => "stage",
                _ => return None,
            },
            Some(id.to_string()),
        ),
        ("GET", ["rooms", id, "signal"]) => ("poll", Some(id.to_string())),
        ("GET", ["rooms", id, "events"]) => ("events", Some(id.to_string())),
        _ => return None,
    })
}

fn query_map(uri: &Uri) -> Value {
    let mut v = json!({});
    for kv in uri.query().unwrap_or("").split('&') {
        if let Some((k, val)) = kv.split_once('=') {
            let val = percent(val);
            v[k] = match k {
                "after" | "wait" => json!(val.parse::<u64>().unwrap_or(0)),
                _ => json!(val),
            };
        }
    }
    v
}

fn percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(x) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn err(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({"error": msg}))).into_response()
}

fn api_response(e: anyhow::Error) -> Response {
    let m = e.to_string();
    let code = if m.starts_with("offline") {
        StatusCode::BAD_GATEWAY
    } else if m.starts_with("gone") {
        StatusCode::GONE
    } else if m.starts_with("full") {
        StatusCode::CONFLICT
    } else if m.starts_with("consent") {
        StatusCode::PRECONDITION_REQUIRED
    } else if m.starts_with("too large") {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        ApiError::from(e).0
    };
    err(code, m)
}

/// The active link of the host whose room or space this request is
/// about, when another server hosts it.
fn home_link(s: &Store, room: Option<&str>, space: Option<&str>) -> Result<Option<Link>> {
    let space = match (room, space) {
        (Some(r), _) => {
            let known: Option<String> = s
                .conn()
                .query_row(
                    "SELECT space FROM fed_voice_rooms WHERE room = ?1",
                    [r],
                    |x| x.get(0),
                )
                .optional()?;
            match known {
                Some(sp) => sp,
                None => return Ok(None),
            }
        }
        (None, Some(sp)) => sp.to_string(),
        _ => return Ok(None),
    };
    Ok(replica_link(s, &space)?.filter(|l| l.state == "active"))
}

/// Remembers which host the rooms in an answer are on: every object with
/// an `id` and this space.
fn remember(s: &Store, l: &Link, v: &Value) -> Result<()> {
    match v {
        Value::Array(a) => {
            for x in a {
                remember(s, l, x)?;
            }
        }
        Value::Object(o) => {
            if let (Some(id), Some(sp)) = (
                o.get("id").and_then(Value::as_str),
                o.get("space").and_then(Value::as_str),
            ) {
                if sp == l.space && (id.starts_with("vr_") || id.starts_with("vh_")) {
                    s.conn().execute(
                        "INSERT OR REPLACE INTO fed_voice_rooms(room, link, space, at) VALUES (?1, ?2, ?3, ?4)",
                        params![id, l.id, sp, now_ms()],
                    )?;
                }
            }
            for x in o.values() {
                remember(s, l, x)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Sends one voice request to the room's home for `account`.
pub async fn call_home(
    srv: &Shared,
    l: &Link,
    account: &str,
    op: &str,
    room: Option<&str>,
    body: Value,
) -> Result<Value> {
    let url = srv
        .with_store(|s| Ok(pinned(s, &l.peer)?.map(|p| p.url)))?
        .context("no peer")?;
    let req = json!({"link": l.id, "account": account, "op": op, "room": room, "body": body});
    let out = send(srv, &url, "POST", "/v1/federation/voice", Some(&req)).await?;
    let l2 = l.clone();
    let o2 = out.clone();
    srv.with_store(move |s| remember(s, &l2, &o2))?;
    Ok(out)
}

/// The voice routes' layer: requests about a room or space another server
/// hosts go to that server; everything else is this server's. A list of
/// every room also gathers the rooms of shared spaces the person is in.
pub async fn to_home(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    let on = srv.with_store(|s| Ok(settings(s).enabled)).unwrap_or(false);
    let Some((op, room)) = on
        .then(|| classify(req.method(), req.uri().path()))
        .flatten()
    else {
        return next.run(req).await;
    };
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, BODY_MAX).await {
        Ok(b) => b,
        Err(_) => {
            return err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too large: that voice request".into(),
            )
        }
    };
    let mut b: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or(json!({}))
    };
    if parts.method == Method::GET {
        b = query_map(&parts.uri);
    }
    // The space: given, or a huddle's post's.
    let space: Option<String> = match (op, b["space"].as_str(), b["post"].as_str()) {
        (_, Some(sp), _) => Some(sp.to_string()),
        ("huddle", None, Some(p)) => {
            let p = p.to_string();
            srv.with_store(move |s| {
                Ok(s.conn()
                    .query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))
                    .optional()?)
            })
            .unwrap_or(None)
        }
        _ => None,
    };
    let (r2, sp2) = (room.clone(), space.clone());
    let link = srv
        .with_store(move |s| home_link(s, r2.as_deref(), sp2.as_deref()))
        .unwrap_or(None);
    // A room this server has never seen (from a card or a link): ask the
    // hosts of the shared spaces the person is in.
    let link = match (link, &room) {
        (None, Some(r)) => find_home(&srv, &parts.headers, r).await,
        (l, _) => l,
    };
    let Some(l) = link else {
        let rebuilt = Request::from_parts(parts, Body::from(bytes));
        if op == "list" && space.is_none() {
            return list_all(&srv, rebuilt, next).await;
        }
        return next.run(rebuilt).await;
    };
    let a = match auth(&srv, &parts.headers).await {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if op == "events" {
        return err(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid: rooms of a space {} hosts are followed with the long poll (voice_poll), not the event stream",
                l.peer
            ),
        );
    }
    if op == "poll" {
        let w = b["wait"].as_u64().unwrap_or(POLL_WAIT).min(POLL_WAIT);
        b["wait"] = json!(w);
    }
    match call_home(&srv, &l, &a.account, op, room.as_deref(), b).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_response(e),
    }
}

/// The link to the host of a room that isn't this server's and that it
/// hasn't seen yet, by asking each host of a shared space the person is in.
async fn find_home(srv: &Shared, h: &HeaderMap, room: &str) -> Option<Link> {
    let r = room.to_string();
    let local = srv
        .with_store(move |s| crate::voice::room_space(s, &r))
        .ok()?;
    if local.is_some() || !(room.starts_with("vr_") || room.starts_with("vh_")) {
        return None;
    }
    let a = auth(srv, h).await.ok()?;
    for l in partner_links(srv, &a.account) {
        if call_home(srv, &l, &a.account, "room", Some(room), json!({}))
            .await
            .is_ok()
        {
            return Some(l);
        }
    }
    None
}

/// The active partner links of the shared spaces `account` is in.
fn partner_links(srv: &Shared, account: &str) -> Vec<Link> {
    let acct = account.to_string();
    srv.with_store(move |s| {
        let mut v = vec![];
        for l in links_where(s, "role = 'partner' AND state = 'active'", &[])? {
            if s.role(&l.space, &acct)?.is_some() {
                v.push(l);
            }
        }
        Ok(v)
    })
    .unwrap_or_default()
}

/// `GET /v1/voice/rooms` without a space: this server's rooms, and those
/// of the shared spaces the person is in, from their hosts.
async fn list_all(srv: &Shared, req: Request, next: Next) -> Response {
    let headers = req.headers().clone();
    let local = next.run(req).await;
    if !local.status().is_success() {
        return local;
    }
    let Ok(a) = auth(srv, &headers).await else {
        return local;
    };
    let bytes = match axum::body::to_bytes(local.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()),
    };
    let mut all: Vec<Value> = serde_json::from_slice(&bytes).unwrap_or_default();
    for l in partner_links(srv, &a.account) {
        let space = l.space.clone();
        if let Ok(Value::Array(v)) =
            call_home(srv, &l, &a.account, "list", None, json!({"space": space})).await
        {
            all.extend(v);
        }
    }
    Json(Value::Array(all)).into_response()
}

// MARK: host side

fn api(e: anyhow::Error) -> ApiError {
    let m = e.to_string();
    if m.starts_with("unsigned") {
        return ApiError(StatusCode::UNAUTHORIZED, m);
    }
    ApiError::from(e)
}

/// What a partner may ask while its company is muted in the space: to
/// look and listen, not to start or change anything.
const MUTED_OK: &[&str] = &["list", "room", "poll", "leave", "join", "token"];

/// A partner relays one of its person's voice requests (§14.10).
async fn s2s_voice(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = verify(&srv, "POST", pq, &h, &body, false)
        .await
        .map_err(api)?;
    let b: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?;
    let lid = b["link"].as_str().unwrap_or("").to_string();
    let account = b["account"].as_str().unwrap_or("").to_string();
    let op = b["op"].as_str().unwrap_or("").to_string();
    let room = b["room"].as_str().map(str::to_string);
    let mut args = b["body"].clone();
    if !args.is_object() {
        args = json!({});
    }
    let (acct, op2, room2, args2) = (account.clone(), op.clone(), room.clone(), args.clone());
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            let l = link(s, &lid)?.context("not found")?;
            ensure!(
                l.role == "host" && l.peer == from.domain,
                "forbidden: no such link with {}",
                from.domain
            );
            ensure!(l.state == "active", "forbidden: the link is {}", l.state);
            ensure!(
                home_of(s, &acct)?.as_deref() == Some(from.domain.as_str()),
                "forbidden: {} can only speak for its own people",
                from.domain
            );
            ensure!(
                s.role(&l.space, &acct)?.is_some(),
                "forbidden: {acct} isn't in the space"
            );
            ensure!(
                !l.muted || MUTED_OK.contains(&op2.as_str()),
                "forbidden: {} is muted in this space",
                from.domain
            );
            // Every request stays within the link's space.
            let space = match &room2 {
                Some(r) => crate::voice::room_space(s, r)?.context("not found: no such room")?,
                None => match args2["post"].as_str() {
                    Some(p) => s
                        .conn()
                        .query_row("SELECT space FROM posts WHERE id = ?1", [p], |r| r.get(0))
                        .optional()?
                        .context("not found: no such post")?,
                    None => args2["space"]
                        .as_str()
                        .context("invalid: space is required")?
                        .to_string(),
                },
            };
            ensure!(space == l.space, "forbidden: the link is for another space");
            Ok(())
        })
    })
    .await?;
    if op == "poll" {
        let w = args["wait"].as_u64().unwrap_or(POLL_WAIT).min(POLL_WAIT);
        args["wait"] = json!(w);
    }
    let out = crate::voice::relayed(&srv, &account, &op, room.as_deref(), args).await?;
    Ok(Json(out))
}
