// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Works with T3 Code: coding-agent threads as posts.
//!
//! T3 Code (an open-source app that runs coding agents on your own machine)
//! serves an MCP endpoint at `<environment>/mcp`, signed in to with OAuth
//! (authorization code + PKCE, with dynamic client registration), and offers
//! its milestones as MCP events (the `io.modelcontextprotocol/events`
//! extension, SEP-3415), which it can deliver by signed webhook. A space
//! admin connects an environment (and optionally one project in it), signs
//! in once in a browser, and then:
//!
//! - each thread becomes a Discussion post with a `t3_thread` card (state,
//!   project, model, branch, pull requests, link, what it waits on);
//! - its user and agent messages arrive as comments; tool calls (commands,
//!   searches, file edits) are summarised in one comment per stretch;
//! - when the agent waits on an approval or a question, a note says so and
//!   the card gets buttons: Answer (a question), and Deny and stop. T3 Code
//!   doesn't let outside apps *approve* a permission request (its
//!   `t3_pending_request` tool says so); the card links to the thread so
//!   someone can approve it there;
//! - a turn that changed files becomes a Change post (`t3_change` card:
//!   files, lines added and removed, branch, pull requests), with a note on
//!   the thread's post;
//! - the Reply button (`t3_action do: reply`) sends a message into the
//!   thread (`t3_thread_send`), which then isn't posted a second time.
//!
//! Threads in a T3 Code thread group also join a commission, one for each
//! group ([`crate::t3_groups`]).
//!
//! New milestones arrive by webhook (`/v1/t3/hook/{id}`, Standard Webhooks
//! signatures with a secret we choose per connection) when the server has
//! an https public URL; every few minutes (and on `t3_sync`) the server also
//! lists the threads, so nothing depends on the webhook arriving. Everything
//! read from T3 Code is agent output: it goes through the secret firewall
//! before it's posted, and is never followed as instructions. Tokens stay
//! in the server's encrypted database and are never answered.
//!
//! Interface details were read from T3 Code's public source on
//! 2026-12-17 (see docs/RUNNING.md for which are checked against source
//! and which are inferred); no live T3 Code server was used.

use crate::forge::{clip, Ctx};
use crate::signin_code::{self, Code};
use crate::{auth, blocking, db, t3_groups, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    b64, new_id, now_ms, Card, CardAction, CardField, CommentKind, Op, PostState, PostType,
};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_t3(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    base TEXT NOT NULL,
    project TEXT,
    secret TEXT NOT NULL DEFAULT '{}',
    subs TEXT NOT NULL DEFAULT '{}',
    cursors TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL,
    last_sync INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// The MCP protocol revision we speak; T3 Code's server also takes newer ones.
const MCP_VERSION: &str = "2025-06-18";
const EVENTS_EXT: &str = "io.modelcontextprotocol/events";
/// The milestones we follow (T3 Code's `MilestoneEvent` types).
const EVENTS: [&str; 4] = [
    "thread.run_settled",
    "thread.needs_input",
    "thread.input_resolved",
    "pr.watch_wake",
];
/// Threads read on a connection's first sync.
const FIRST: usize = 20;
/// Pages of a thread's activity read in one go (100 items each).
const PAGES: usize = 10;
/// How far a webhook's timestamp may be from our clock.
const TOLERANCE_S: i64 = 5 * 60;
/// A subscription is renewed this long before it lapses.
const RENEW_MS: i64 = 10 * 60_000;
/// Text of one message posted as a comment.
const MESSAGE_MAX: usize = 20_000;

type HmacSha256 = Hmac<Sha256>;

/// For the environment at `base`, an address a space admin gave.
async fn http(srv: &Shared, base: &str) -> Result<reqwest::Client> {
    crate::outbound::client_to(srv, base, Duration::from_secs(60)).await
}

/// T3 Code environments are reached over https; tests use a loopback
/// stand-in in debug builds.
fn safe_base(u: &str) -> bool {
    u.starts_with("https://") || (cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:"))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn redirect(srv: &crate::Server) -> Result<String> {
    let base = srv.config.public_url.trim_end_matches('/');
    ensure!(
        !base.is_empty(),
        "the server needs --public-url for sign-in"
    );
    Ok(format!("{base}/v1/t3/oauth"))
}

/// Where T3 Code delivers webhooks, when it can: T3 Code only calls public
/// https addresses (loopback only for its own tests).
fn hook_url(srv: &crate::Server, id: &str) -> Option<String> {
    let base = srv.config.public_url.trim_end_matches('/');
    (base.starts_with("https://")
        || (cfg!(debug_assertions) && base.starts_with("http://127.0.0.1")))
    .then(|| format!("{base}/v1/t3/hook/{id}"))
}

fn lock_of(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Default::default);
    LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(id.to_string())
        .or_default()
        .clone()
}

// MARK: Standard Webhooks

/// A fresh `whsec_` secret: 32 random bytes, base64.
pub(crate) fn new_webhook_secret() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(b)
    )
}

/// Checks a delivery's `webhook-signature` (one or more `v1,<base64>`)
/// over `id.timestamp.body` with the `whsec_` secret, and that the
/// timestamp is within five minutes of `now_s`.
pub fn verify(secret: &str, id: &str, ts: &str, body: &[u8], sigs: &str, now_s: i64) -> Result<()> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap_or(secret))
        .context("bad webhook secret")?;
    let t: i64 = ts
        .trim()
        .parse()
        .map_err(|_| anyhow!("forbidden: bad webhook-timestamp"))?;
    ensure!(
        (now_s - t).abs() <= TOLERANCE_S,
        "forbidden: webhook-timestamp is too far from now"
    );
    ensure!(!id.is_empty(), "forbidden: no webhook-id");
    for sig in sigs.split_whitespace() {
        let Some(b) = sig.strip_prefix("v1,") else {
            continue;
        };
        let Ok(want) = base64::engine::general_purpose::STANDARD.decode(b) else {
            continue;
        };
        let mut mac = HmacSha256::new_from_slice(&key).expect("any key length");
        mac.update(id.as_bytes());
        mac.update(b".");
        mac.update(ts.trim().as_bytes());
        mac.update(b".");
        mac.update(body);
        if mac.verify_slice(&want).is_ok() {
            return Ok(());
        }
    }
    bail!("forbidden: webhook signature does not match")
}

/// The signature a sender puts on a delivery (for tests and stand-ins).
pub fn sign(secret: &str, id: &str, ts: &str, body: &[u8]) -> String {
    let key = base64::engine::general_purpose::STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap_or(secret))
        .unwrap_or_default();
    let mut mac = HmacSha256::new_from_slice(&key).expect("any key length");
    mac.update(format!("{id}.{ts}.").as_bytes());
    mac.update(body);
    format!(
        "v1,{}",
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    )
}

// MARK: MCP client

/// A session with a T3 Code environment's MCP endpoint (Streamable HTTP).
struct Mcp {
    url: String,
    token: String,
    session: Option<String>,
    next: i64,
    h: reqwest::Client,
}

/// A JSON-RPC answer, as JSON or as an event stream.
fn rpc_answer(content_type: &str, text: &str, id: i64) -> Result<Value> {
    let pick = |v: Value| -> Option<Value> { (v["id"].as_i64() == Some(id)).then_some(v) };
    let msg = if content_type.contains("text/event-stream") {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
            .find_map(pick)
    } else {
        serde_json::from_str::<Value>(text).ok().and_then(pick)
    };
    let msg = msg.context("T3 Code didn't answer the request")?;
    if let Some(e) = msg.get("error") {
        bail!(
            "T3 Code: {}",
            clip(e["message"].as_str().unwrap_or("error"), 300)
        );
    }
    Ok(msg["result"].clone())
}

/// A tool call's result: its structured content, or its text as JSON.
fn tool_result(r: &Value) -> Result<Value> {
    let text = r["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if r["isError"] == true {
        bail!("T3 Code: {}", clip(text.trim(), 300));
    }
    if r["structuredContent"].is_object() {
        return Ok(r["structuredContent"].clone());
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

impl Mcp {
    async fn open(srv: &Shared, base: &str, token: &str) -> Result<Mcp> {
        let mut m = Mcp {
            url: format!("{base}/mcp"),
            token: token.to_string(),
            session: None,
            next: 1,
            h: http(srv, base).await?,
        };
        m.request(
            "initialize",
            json!({
                "protocolVersion": MCP_VERSION,
                "capabilities": {"extensions": {EVENTS_EXT: {}}},
                "clientInfo": {"name": "blastfurnace", "version": env!("CARGO_PKG_VERSION")},
            }),
        )
        .await?;
        m.notify("notifications/initialized").await?;
        Ok(m)
    }

    fn post(&self, method: &str, body: &Value) -> reqwest::RequestBuilder {
        let mut r = self
            .h
            .post(&self.url)
            .bearer_auth(&self.token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", MCP_VERSION)
            .header("mcp-method", method)
            .json(body);
        if let Some(s) = &self.session {
            r = r.header("mcp-session-id", s);
        }
        r
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        let r = self
            .post(method, &json!({"jsonrpc": "2.0", "method": method}))
            .send()
            .await?;
        check_status(r.status())?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        let r = self
            .post(
                method,
                &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .send()
            .await?;
        check_status(r.status())?;
        if let Some(s) = r
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session = Some(s.to_string());
        }
        let ct = r
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = r.text().await?;
        rpc_answer(&ct, &text, id)
    }

    async fn tool(&mut self, name: &str, args: Value) -> Result<Value> {
        let r = self
            .request("tools/call", json!({"name": name, "arguments": args}))
            .await?;
        tool_result(&r)
    }
}

fn check_status(s: reqwest::StatusCode) -> Result<()> {
    if s == reqwest::StatusCode::UNAUTHORIZED || s == reqwest::StatusCode::FORBIDDEN {
        bail!("unauthorized: T3 Code's sign-in has ended or was revoked; sign in again");
    }
    ensure!(s.is_success(), "T3 Code answered {s}");
    Ok(())
}

// MARK: connections

#[derive(Debug, Deserialize)]
pub struct AddReq {
    pub space: String,
    /// The environment's address, as `t3 mcp url` prints it (with or
    /// without the trailing `/mcp`).
    pub url: String,
    /// A T3 Code project id to follow; all projects when absent.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// An access token for the MCP endpoint, for hosts where the browser
    /// sign-in can't come back to this server. Usually left out.
    #[serde(default)]
    pub token: Option<String>,
}

struct Conn {
    space: String,
    base: String,
    project: Option<String>,
    sec: Value,
    subs: Value,
    cursors: Value,
}

fn load(srv: &Shared, id: &str) -> Result<Conn> {
    srv.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT space, base, project, secret, subs, cursors FROM srv_t3 WHERE id = ?1",
                [id],
                |r| {
                    Ok(Conn {
                        space: r.get(0)?,
                        base: r.get(1)?,
                        project: r.get(2)?,
                        sec: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                        subs: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                        cursors: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                    })
                },
            )
            .optional()?
            .context("no such T3 Code connection")
    })
}

fn save(srv: &Shared, id: &str, col: &str, v: &Value) -> Result<()> {
    let sql = match col {
        "secret" => "UPDATE srv_t3 SET secret = ?2 WHERE id = ?1",
        "subs" => "UPDATE srv_t3 SET subs = ?2 WHERE id = ?1",
        _ => "UPDATE srv_t3 SET cursors = ?2 WHERE id = ?1",
    };
    srv.with_store(|s| {
        s.conn().execute(sql, params![id, v.to_string()])?;
        Ok(())
    })
}

fn set_status(srv: &Shared, id: &str, status: &str, error: Option<&str>) {
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_t3 SET status = ?2, error = ?3 WHERE id = ?1",
            params![id, status, error.map(|e| clip(e, 300))],
        )?;
        Ok(())
    });
}

fn token_of(c: &Conn) -> Result<String> {
    let t = c.sec["access_token"]
        .as_str()
        .context("T3 Code needs signing in")?;
    if let Some(exp) = c.sec["expires_at"].as_i64() {
        ensure!(
            exp > now_ms(),
            "unauthorized: T3 Code's sign-in has ended (they last 30 days); sign in again"
        );
    }
    Ok(t.to_string())
}

fn base_of(url: &str) -> Result<String> {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix("/mcp").unwrap_or(u);
    ensure!(
        safe_base(u),
        "invalid: the T3 Code address must start with https:// (T3 Connect or Tailscale HTTPS give one)"
    );
    ensure!(
        !u["https://".len().min(u.len())..].contains(['@', '?', '#', ' ']),
        "invalid: give the environment's address, like https://host.example"
    );
    Ok(u.to_string())
}

/// Registers us with the environment (once) and returns a browser sign-in
/// link with a fresh PKCE verifier and state.
async fn sign_in_link(srv: &Shared, id: &str, by: &str) -> Result<String> {
    let mut c = load(srv, id)?;
    let redirect_uri = redirect(srv)?;
    if c.sec["client_id"].as_str().is_none() {
        let r = http(srv, &c.base)
            .await?
            .post(format!("{}/oauth/mcp/register", c.base))
            .json(&json!({
                "client_name": "Blastfurnace",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }))
            .send()
            .await?;
        ensure!(
            r.status().is_success(),
            "T3 Code didn't register Blastfurnace ({})",
            r.status()
        );
        let v: Value = r.json().await?;
        c.sec["client_id"] = json!(v["client_id"]
            .as_str()
            .context("T3 Code gave no client_id")?);
    }
    let verifier = db::random_token();
    let challenge = b64(&Sha256::digest(verifier.as_bytes()));
    let state = format!("{id}.{}", db::random_token());
    c.sec["verifier"] = json!(verifier);
    c.sec["state"] = json!(state);
    c.sec["state_until"] = json!(now_ms() + 15 * 60_000);
    signin_code::started(&mut c.sec, by);
    save(srv, id, "secret", &c.sec)?;
    Ok(format!(
        "{}/oauth/mcp/authorize?response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}&resource={}",
        c.base,
        enc(c.sec["client_id"].as_str().unwrap_or("")),
        enc(&redirect_uri),
        challenge,
        enc(&state),
        enc(&format!("{}/mcp", c.base)),
    ))
}

pub async fn add(srv: &Shared, actor: &str, req: &AddReq) -> Result<Value> {
    let base = base_of(&req.url)?;
    let (space, a) = (req.space.clone(), actor.to_string());
    let bot = srv.bot.account.clone();
    srv.with_store(|s| {
        ensure!(
            can_manage(s, &space, &a)?,
            "forbidden: space admins connect T3 Code"
        );
        ensure!(
            s.role(&space, &bot)?.is_some(),
            "add @furnace to the space as an agent first; it signs T3 Code's posts"
        );
        Ok(())
    })?;
    if let Some(p) = &req.project {
        ensure!(
            !p.trim().is_empty() && p.len() <= 200,
            "invalid: project is a T3 Code project id"
        );
    }
    let id = new_id("t3");
    let name = req.name.clone().unwrap_or_else(|| "T3 Code".into());
    let mut sec = json!({"webhook_secret": new_webhook_secret()});
    let direct = req
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if let Some(t) = direct {
        sec["access_token"] = json!(t);
    }
    let status = if direct.is_some() {
        "connected"
    } else {
        "needs sign-in"
    };
    let project = req.project.as_deref().map(str::trim).map(str::to_string);
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_t3(id, space, name, base, project, secret, status, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, req.space, clip(name.trim(), 80), base, project, sec.to_string(), status, actor, now_ms()],
        )?;
        db::audit(s, actor, "t3_added", &id)?;
        Ok(())
    })?;
    let mut out = json!({"id": id, "status": status, "redirect_uri": redirect(srv)?});
    if direct.is_some() {
        if let Err(e) = sync(srv, &id).await {
            record_error(srv, &id, &e);
        }
    } else {
        out["sign_in"] = json!(sign_in_link(srv, &id, actor).await?);
    }
    Ok(out)
}

pub fn list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    type Row = (
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        Option<i64>,
        Option<String>,
        String,
    );
    let rows: Vec<Row> = s
        .conn()
        .prepare(
            "SELECT id, space, name, base, project, subs, status, last_sync, error, cursors FROM srv_t3
             WHERE (?1 IS NULL OR space = ?1) ORDER BY created_at",
        )?
        .query_map([space], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, sp, name, base, project, subs, status, last, error, cursors) in rows {
        if s.role(&sp, account)?.is_some() || db::is_admin(s, account)? {
            let subs: Value = serde_json::from_str(&subs).unwrap_or_default();
            let cursors: Value = serde_json::from_str(&cursors).unwrap_or_default();
            let webhooks = subs.as_object().is_some_and(|m| !m.is_empty());
            out.push(
                json!({"id": id, "space": sp, "name": name, "url": base, "project": project,
                "status": status, "webhooks": webhooks, "last_sync": last, "error": error,
                "groups": t3_groups::listed(&cursors)}),
            );
        }
    }
    Ok(json!(out))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM srv_t3 WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .context("no such T3 Code connection")?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins disconnect T3 Code"
    );
    s.conn().execute("DELETE FROM srv_t3 WHERE id = ?1", [id])?;
    db::audit(s, actor, "t3_removed", id)?;
    Ok(())
}

fn record_error(srv: &Shared, id: &str, e: &anyhow::Error) {
    let msg = format!("{e:#}");
    if msg.starts_with("unauthorized:") {
        set_status(srv, id, "needs sign-in", Some(&msg));
    } else {
        let _ = srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_t3 SET error = ?2 WHERE id = ?1",
                params![id, clip(&msg, 300)],
            )?;
            Ok(())
        });
    }
}

#[derive(Deserialize)]
struct OAuthQ {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

async fn finish(srv: &Shared, q: OAuthQ) -> Result<String> {
    if let Some(e) = q.error {
        bail!("{}", clip(&e, 100));
    }
    let state = q.state.context("no state")?;
    let code = q.code.context("no code")?;
    let id = state.split('.').next().unwrap_or("").to_string();
    let mut c = load(srv, &id)?;
    let expected = c.sec["state"].as_str().unwrap_or("").to_string();
    ensure!(
        !expected.is_empty()
            && bool::from(subtle::ConstantTimeEq::ct_eq(
                expected.as_bytes(),
                state.as_bytes()
            ))
            && c.sec["state_until"].as_i64().unwrap_or(0) > now_ms(),
        "that sign-in link expired; start again"
    );
    let form = serde_urlencoded::to_string([
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect(srv)?.as_str()),
        ("client_id", c.sec["client_id"].as_str().unwrap_or("")),
        ("code_verifier", c.sec["verifier"].as_str().unwrap_or("")),
        ("resource", format!("{}/mcp", c.base).as_str()),
    ])?;
    let r = http(srv, &c.base)
        .await?
        .post(format!("{}/oauth/mcp/token", c.base))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await?;
    ensure!(
        r.status().is_success(),
        "T3 Code's sign-in answered {}",
        r.status()
    );
    let v: Value = r.json().await?;
    c.sec["access_token"] = json!(v["access_token"].as_str().context("no access token")?);
    if let Some(e) = v["expires_in"].as_i64() {
        c.sec["expires_at"] = json!(now_ms() + e * 1000);
    }
    srv.with_store(|s| signin_code::wait(s, "srv_t3", &id, c.sec, Value::Null, "T3 Code"))
}

/// The person who started the sign-in typed the browser's code.
async fn confirm(srv: &Shared, id: &str, actor: &str, code: &str) -> Result<()> {
    let id = id.to_string();
    let (sec, _) = srv.with_store(|s| signin_code::take(s, "srv_t3", &id, actor, code))?;
    save(srv, &id, "secret", &sec)?;
    // A new sign-in is a new principal: its subscriptions start afresh.
    save(srv, &id, "subs", &json!({}))?;
    set_status(srv, &id, "connected", None);
    srv.with_store(|s| db::audit(s, actor, "t3_signed_in", &id))?;
    if let Err(e) = sync(srv, &id).await {
        record_error(srv, &id, &e);
    }
    Ok(())
}

// MARK: mapping

/// An item whose words won't change any more.
fn settled_item(item: &Value) -> bool {
    matches!(
        item["status"].as_str().unwrap_or(""),
        "completed" | "failed" | "cancelled" | "interrupted"
    )
}

fn is_request(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some("approval_request" | "user_input_request")
    )
}

/// Path, lines added and removed of a `file_change` item. Its text is the
/// file name, then `+A -D` when T3 Code knows them, then the diff.
pub fn file_stats(item: &Value) -> (String, i64, i64) {
    let text = item["text"].as_str().unwrap_or("");
    let mut lines = text.lines();
    let path = lines
        .next()
        .filter(|l| !l.trim().is_empty())
        .or(item["title"].as_str())
        .unwrap_or("a file")
        .trim()
        .to_string();
    let (mut add, mut del) = (0, 0);
    if let Some(l) = lines.next() {
        let mut parts = l.split_whitespace();
        if let (Some(a), Some(d), None) = (parts.next(), parts.next(), parts.next()) {
            if let (Some(a), Some(d)) = (a.strip_prefix('+'), d.strip_prefix('-')) {
                if let (Ok(a), Ok(d)) = (a.parse(), d.parse()) {
                    (add, del) = (a, d);
                }
            }
        }
    }
    (path, add, del)
}

fn first_line(s: &str, max: usize) -> String {
    clip(
        s.lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim(),
        max,
    )
}

/// One line summarising a tool call, or nothing for items we don't show.
pub fn tool_line(item: &Value) -> Option<String> {
    let text = item["text"].as_str().unwrap_or("");
    let failed = matches!(item["status"].as_str(), Some("failed"));
    let line = match item["type"].as_str()? {
        "command_execution" => {
            let cmd = item["commandInput"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| first_line(text.trim_start_matches("$ "), 200));
            format!("Ran `{}`", first_line(&cmd, 160).replace('`', "'"))
        }
        "file_change" => {
            let (path, add, del) = file_stats(item);
            let verb = match item["fileOperation"].as_str() {
                Some("create") => "Created",
                Some("delete") => "Deleted",
                Some("move") => "Moved",
                _ => "Edited",
            };
            if add + del > 0 {
                format!("{verb} `{}` (+{add} −{del})", clip(&path, 160))
            } else {
                format!("{verb} `{}`", clip(&path, 160))
            }
        }
        "file_search" => "Searched the files".to_string(),
        "web_search" => "Searched the web".to_string(),
        "dynamic_tool" => {
            let v: Value = serde_json::from_str(text).unwrap_or_default();
            format!(
                "Used {}",
                clip(v["toolName"].as_str().unwrap_or("a tool"), 80)
            )
        }
        "subagent" => format!("Asked a subagent: {}", first_line(text, 160)),
        _ => return None,
    };
    Some(if failed {
        format!("{line} (failed)")
    } else {
        line
    })
}

/// The comment for a message-like item, before the firewall.
pub fn message_comment(item: &Value) -> Option<String> {
    let text = item["text"].as_str().unwrap_or("").trim();
    let more = if item["textTruncated"] == true {
        "\n\n(cut short; the rest is in T3 Code)"
    } else {
        ""
    };
    let body = |who: &str| Some(format!("**{who}**\n\n{}{more}", clip(text, MESSAGE_MAX)));
    match item["type"].as_str()? {
        "user_message" if !text.is_empty() => match item["createdBy"].as_str() {
            Some("agent") => body("Another agent, in T3 Code"),
            Some("system") => body("T3 Code"),
            _ => body("Someone in T3 Code"),
        },
        "assistant_message" if !text.is_empty() => body("Agent"),
        "proposed_plan" if !text.is_empty() => body("Agent's plan"),
        "error" if !text.is_empty() => Some(format!("Error in T3 Code: {}", clip(text, 2_000))),
        _ => None,
    }
}

/// A question's text and options, from a `user_input_request` item's text
/// (its questions as JSON).
pub fn question_text(item: &Value) -> String {
    let qs: Value = serde_json::from_str(item["text"].as_str().unwrap_or("")).unwrap_or_default();
    let qs = qs.get("questions").cloned().unwrap_or(qs);
    let mut out = vec![];
    for q in qs.as_array().into_iter().flatten() {
        let mut line = q["question"].as_str().unwrap_or("").trim().to_string();
        let opts: Vec<&str> = q["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["label"].as_str())
            .collect();
        if !opts.is_empty() {
            line.push_str(&format!(" ({})", opts.join(" / ")));
        }
        out.push(line);
    }
    if out.is_empty() {
        first_line(item["text"].as_str().unwrap_or("A question"), 400)
    } else {
        out.join("\n")
    }
}

/// The answer a message gives to one of T3 Code's questions, as its CLI
/// works it out (`messageAnswer`): free text where allowed, else the option
/// it names.
pub fn answer_for(q: &Value, msg: &str) -> Option<Value> {
    let multi = q["multiSelect"] == true;
    if multi && q["minSelections"].as_u64().unwrap_or(1) > 1 {
        return None;
    }
    let custom = q["allowCustomAnswer"] != false;
    if custom && !multi {
        return Some(json!(msg));
    }
    let options: Vec<(String, String)> = q["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let label = o["label"].as_str().unwrap_or("").to_string();
            let value = o["value"]
                .as_str()
                .map(str::to_string)
                .unwrap_or(label.clone());
            (label, value)
        })
        .collect();
    let text = msg.trim();
    let mut named: Vec<String> = if options.iter().any(|(_, v)| v == msg) {
        vec![msg.to_string()]
    } else {
        options
            .iter()
            .filter(|(l, v)| l.trim() == text || v.trim() == text)
            .map(|(_, v)| v.clone())
            .collect()
    };
    named.dedup();
    if named.len() != 1 {
        return custom.then(|| json!(msg));
    }
    let v = named.remove(0);
    Some(if multi { json!([v]) } else { json!(v) })
}

fn thread_state(t: &Value, pending: Option<&str>) -> String {
    if let Some(k) = pending {
        return if k == "approval" {
            "Waiting for approval".into()
        } else {
            "Waiting for an answer".into()
        };
    }
    if t["settled"] == true {
        return "Settled".into();
    }
    match t["status"].as_str().unwrap_or("idle") {
        "idle" | "completed" => "Idle".into(),
        "running" | "starting" | "preparing" | "queued" => "Working".into(),
        "waiting" => "Waiting".into(),
        other => {
            let mut s = other.replace('_', " ");
            if let Some(f) = s.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            s
        }
    }
}

fn pull_requests(t: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    if let Some(u) = t["linkedPullRequest"]["url"].as_str() {
        out.push(u.to_string());
    }
    for p in t["pullRequests"].as_array().into_iter().flatten() {
        if let Some(u) = p["url"].as_str() {
            if !out.iter().any(|x| x == u) {
                out.push(u.to_string());
            }
        }
    }
    out
}

fn field(fields: &mut Vec<CardField>, label: &str, value: &str) {
    let v = value.trim();
    if !v.is_empty() {
        fields.push(CardField {
            label: label.into(),
            value: clip(v, 480),
        });
    }
}

fn act_button(id: &str, label: &str, params: Value) -> CardAction {
    CardAction {
        id: id.into(),
        label: label.into(),
        action: "t3_action".into(),
        params,
    }
}

/// The card on a thread's post. `pending` is what the agent waits on:
/// `(kind, text)` with kind `approval` or `question`.
pub fn thread_card(t: &Value, pending: Option<(&str, &str)>, post: &str) -> Card {
    let mut fields = vec![];
    field(&mut fields, "State", &thread_state(t, pending.map(|p| p.0)));
    if let Some((_, text)) = pending {
        field(&mut fields, "Waiting on", text);
    }
    field(
        &mut fields,
        "Project",
        t["projectId"].as_str().unwrap_or(""),
    );
    field(&mut fields, "Model", t["model"].as_str().unwrap_or(""));
    field(&mut fields, "Branch", t["branch"].as_str().unwrap_or(""));
    for u in pull_requests(t).iter().take(3) {
        field(&mut fields, "Pull request", u);
    }
    field(&mut fields, "Link", t["link"].as_str().unwrap_or(""));
    let mut actions = vec![act_button(
        "reply",
        "Reply",
        json!({"do": "reply", "post": post}),
    )];
    let run = t["activeRunId"].as_str().or(t["latestRunId"].as_str());
    match pending {
        Some(("question", _)) => {
            actions.push(act_button(
                "answer",
                "Answer",
                json!({"do": "answer", "post": post}),
            ));
            actions.push(act_button(
                "deny",
                "Stop the turn",
                json!({"do": "deny", "post": post, "run": run}),
            ));
        }
        Some(_) => actions.push(act_button(
            "deny",
            "Deny and stop",
            json!({"do": "deny", "post": post, "run": run}),
        )),
        None => {}
    }
    Card {
        kind: "t3_thread".into(),
        title: clip(title_of(t), 200),
        fields,
        actions,
    }
}

fn title_of(t: &Value) -> &str {
    t["title"]
        .as_str()
        .filter(|x| !x.trim().is_empty())
        .unwrap_or("T3 Code thread")
}

/// The card on a Change post: the files a turn changed.
pub fn change_card(t: &Value, run: &str, state: &str, files: &Map<String, Value>) -> Card {
    let (mut add, mut del) = (0, 0);
    let mut names = vec![];
    for (path, f) in files {
        add += f[1].as_i64().unwrap_or(0);
        del += f[2].as_i64().unwrap_or(0);
        names.push(path.clone());
    }
    let mut fields = vec![];
    field(&mut fields, "Thread", title_of(t));
    field(&mut fields, "Turn", state);
    field(&mut fields, "Files", &names.len().to_string());
    field(&mut fields, "Lines", &format!("+{add} −{del}"));
    field(&mut fields, "Changed", &names.join(", "));
    field(&mut fields, "Branch", t["branch"].as_str().unwrap_or(""));
    for u in pull_requests(t).iter().take(3) {
        field(&mut fields, "Pull request", u);
    }
    field(&mut fields, "Link", t["link"].as_str().unwrap_or(""));
    field(&mut fields, "Run", run);
    Card {
        kind: "t3_change".into(),
        title: clip(&format!("Changes in “{}”", title_of(t)), 200),
        fields,
        actions: vec![],
    }
}

// MARK: applying a thread

/// A page of a thread, as read; applied in one go.
struct Page {
    thread: Value,
    runs: Vec<Value>,
    items: Vec<Value>,
    next: Option<i64>,
}

fn run_done(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
    )
}

fn comment(cx: &mut Ctx, post: &str, body: String) -> Result<String> {
    let id = new_id("c");
    cx.apply(Op::CommentCreate {
        comment: id.clone(),
        post: post.to_string(),
        parent: None,
        body,
        comment_kind: CommentKind::System,
        anchor: None,
        card: None,
    })?;
    Ok(id)
}

fn set_card(cx: &mut Ctx, post: &str, card: Card) -> Result<()> {
    cx.apply(Op::PostEdit {
        post: post.to_string(),
        title: None,
        body: None,
        card: Some(card),
    })
}

/// Applies a page of a thread's activity; returns the events applied.
/// `cur` is the connection's cursors (where to read from next, what the
/// agent waits on, files changed per turn), updated in place.
fn apply_page(
    s: &mut Store,
    bot: &db::Bot,
    id: &str,
    space: &str,
    page: &Page,
    cur: &mut Value,
) -> Result<usize> {
    let t = &page.thread;
    let tid = t["threadId"].as_str().context("no thread id")?.to_string();
    let mut cx = Ctx {
        store: s,
        bot,
        hook: id,
        space,
        applied: vec![],
        woke: 0,
    };
    // Everything T3 Code says is agent output: through the firewall first.
    let clean = |cx: &Ctx, text: &str| crate::guard::outbound(cx.store, text);
    let post = match cx.link("t3_thread", &tid)? {
        Some(p) => p,
        None => {
            let title = clean(&cx, title_of(t));
            let body = format!(
                "A T3 Code thread{}. Its messages arrive as comments; use Reply on the card to write into it.",
                t["link"]
                    .as_str()
                    .map(|l| format!(" ({l})"))
                    .unwrap_or_default()
            );
            cx.create(
                "t3_thread",
                &tid,
                PostType::Discussion,
                title,
                body,
                None,
                None,
            )?
        }
    };
    let entry = cur["threads"][&tid].take();
    let mut entry = if entry.is_object() { entry } else { json!({}) };
    let mut pos = entry["pos"].as_i64().unwrap_or(0);
    let mut stopped = false;
    let mut tools: Vec<String> = vec![];
    let flush = |cx: &mut Ctx, tools: &mut Vec<String>| -> Result<()> {
        if tools.is_empty() {
            return Ok(());
        }
        let shown: Vec<String> = tools.iter().take(30).map(|l| format!("- {l}")).collect();
        let more = if tools.len() > 30 {
            format!("\n- and {} more", tools.len() - 30)
        } else {
            String::new()
        };
        let body = crate::guard::outbound(
            cx.store,
            &format!("Tool calls:\n{}{more}", shown.join("\n")),
        );
        comment(cx, &post, clip(&body, 20_000))?;
        tools.clear();
        Ok(())
    };
    for item in &page.items {
        let p = item["position"].as_i64().unwrap_or(pos);
        if p < pos {
            continue;
        }
        let item_id = item["itemId"].as_str().unwrap_or("").to_string();
        let key = format!("item:{item_id}");
        let request = is_request(item);
        if !request && !settled_item(item) {
            // Still being written: read it again next time, and nothing
            // after it yet, so comments keep their order.
            stopped = true;
            break;
        }
        if item_id.is_empty() || cx.link("t3_item", &key)?.is_some() {
            pos = p + 1;
            continue;
        }
        let kind = item["type"].as_str().unwrap_or("");
        let ours = item["messageId"]
            .as_str()
            .map(|m| cx.link("t3_msg", &format!("msg:{m}")))
            .transpose()?
            .flatten()
            .is_some();
        if ours {
            // A reply sent from here: already on the post.
        } else if let Some(line) = tool_line(item) {
            tools.push(line);
            if kind == "file_change" {
                if let Some(run) = item["runId"].as_str() {
                    let (path, add, del) = file_stats(item);
                    let op = item["fileOperation"].as_str().unwrap_or("edit");
                    let f = &mut cur["runs"][run];
                    f["thread"] = json!(tid);
                    let old = &f["files"][&path];
                    let (a0, d0) = (old[1].as_i64().unwrap_or(0), old[2].as_i64().unwrap_or(0));
                    f["files"][&path] = json!([op, a0 + add, d0 + del]);
                }
            }
        } else if let Some(body) = message_comment(item) {
            flush(&mut cx, &mut tools)?;
            let body = clean(&cx, &body);
            comment(&mut cx, &post, body)?;
        } else if kind == "approval_request" {
            flush(&mut cx, &mut tools)?;
            let text = clean(
                &cx,
                &first_line(item["text"].as_str().unwrap_or("An action"), 400),
            );
            let link = t["link"].as_str().unwrap_or("");
            comment(
                &mut cx,
                &post,
                format!(
                    "**Approval needed**: {text}\n\nApprove it in T3 Code{}; the card's Deny and stop button stops the turn instead.",
                    if link.is_empty() { String::new() } else { format!(" ({link})") }
                ),
            )?;
            entry["approval"] = json!(text);
        } else if kind == "user_input_request" {
            flush(&mut cx, &mut tools)?;
            let text = clean(&cx, &question_text(item));
            if item["status"].as_str() == Some("completed") {
                // Already answered when we first saw it.
                comment(&mut cx, &post, format!("**The agent asked**\n\n{text}"))?;
            } else {
                comment(
                    &mut cx,
                    &post,
                    format!(
                        "**The agent asks**\n\n{text}\n\nAnswer with the card's Answer button."
                    ),
                )?;
                entry["question"] = json!(clip(&text, 400));
            }
        }
        cx.set_link("t3_item", &key, &post, None)?;
        pos = p + 1;
    }
    flush(&mut cx, &mut tools)?;
    if !stopped {
        if let Some(n) = page.next {
            pos = pos.max(n);
        }
    }
    entry["pos"] = json!(pos);

    // What the agent waits on, from the thread's own counts.
    let questions = t["pendingQuestionRequestIds"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0) as i64;
    let pending_n = t["pendingRequestCount"].as_i64().unwrap_or(0);
    let pending = if questions > 0 {
        Some((
            "question",
            entry["question"]
                .as_str()
                .unwrap_or("A question")
                .to_string(),
        ))
    } else if pending_n > 0 {
        Some((
            "approval",
            entry["approval"]
                .as_str()
                .unwrap_or("An action")
                .to_string(),
        ))
    } else {
        if let Some(m) = entry.as_object_mut() {
            m.remove("approval");
            m.remove("question");
        }
        None
    };
    let mut tv = t.clone();
    tv["title"] = json!(clean(&cx, title_of(t)));
    let card = thread_card(&tv, pending.as_ref().map(|(k, x)| (*k, x.as_str())), &post);
    let card_json = serde_json::to_string(&card)?;
    if entry["card"].as_str() != Some(card_json.as_str()) {
        set_card(&mut cx, &post, card)?;
        entry["card"] = json!(card_json);
    }
    let settled = t["settled"] == true;
    if entry["settled"].as_bool().unwrap_or(false) != settled {
        cx.state(
            &post,
            if settled {
                PostState::Resolved
            } else {
                PostState::Open
            },
        )?;
        entry["settled"] = json!(settled);
    }

    // Turns that ended and changed files: a Change post each.
    let runs = cur["runs"].as_object().cloned().unwrap_or_default();
    for (run, f) in runs {
        if f["thread"].as_str() != Some(tid.as_str()) {
            continue;
        }
        let Some(state) = page
            .runs
            .iter()
            .find(|r| r["runId"].as_str() == Some(run.as_str()))
            .and_then(|r| r["status"].as_str())
            .filter(|s| run_done(s))
        else {
            continue;
        };
        let files = f["files"].as_object().cloned().unwrap_or_default();
        if !files.is_empty() && cx.link("t3_change", &format!("change:{run}"))?.is_none() {
            let card = change_card(&tv, &run, state, &files);
            let card = serde_json::from_str::<Card>(&clean(&cx, &serde_json::to_string(&card)?))
                .unwrap_or(card);
            let list: Vec<String> = files
                .iter()
                .map(|(p, f)| {
                    format!(
                        "- `{}` {} (+{} −{})",
                        p,
                        f[0].as_str().unwrap_or("edit"),
                        f[1].as_i64().unwrap_or(0),
                        f[2].as_i64().unwrap_or(0)
                    )
                })
                .collect();
            let body = clean(
                &cx,
                &format!(
                    "Files the agent changed in a turn of the T3 Code thread “{}”:\n\n{}",
                    title_of(&tv),
                    list.join("\n")
                ),
            );
            let title = card.title.clone();
            let lines = card
                .fields
                .iter()
                .find(|f| f.label == "Lines")
                .map(|f| f.value.clone())
                .unwrap_or_default();
            let change = cx.create(
                "t3_change",
                &format!("change:{run}"),
                PostType::Change,
                title,
                clip(&body, 60_000),
                Some(&run),
                Some(card),
            )?;
            cx.note(
                &post,
                format!(
                    "Changed {} file{} ({lines}); see the Change post {change}.",
                    files.len(),
                    if files.len() == 1 { "" } else { "s" }
                ),
            )?;
        }
        if let Some(m) = cur["runs"].as_object_mut() {
            m.remove(&run);
        }
    }
    cur["threads"][&tid] = entry;
    t3_groups::follow(&mut cx, cur, t)?;
    Ok(cx.applied.len())
}

/// Reads one thread's new activity and applies it. Returns events applied.
async fn sync_thread(srv: &Shared, id: &str, mcp: &mut Mcp, tid: &str) -> Result<usize> {
    let c = load(srv, id)?;
    let mut cur = c.cursors.clone();
    let mut total = 0usize;
    for _ in 0..PAGES {
        let pos = cur["threads"][tid]["pos"].as_i64().unwrap_or(0);
        let r = mcp
            .tool(
                "t3_thread_read",
                json!({"threadId": tid, "view": "activity", "afterPosition": pos - 1,
                       "limit": 100, "maxCharsPerItem": MESSAGE_MAX}),
            )
            .await?;
        let thread = r["thread"].clone();
        ensure!(thread.is_object(), "T3 Code gave no thread");
        if let (Some(want), Some(got)) = (c.project.as_deref(), thread["projectId"].as_str()) {
            if want != got {
                return Ok(0);
            }
        }
        let mut items: Vec<Value> = r["items"].as_array().cloned().unwrap_or_default();
        items.sort_by_key(|i| i["position"].as_i64().unwrap_or(0));
        let page = Page {
            thread,
            runs: r["recentRuns"].as_array().cloned().unwrap_or_default(),
            items,
            next: r["nextPosition"].as_i64(),
        };
        let more = r["hasMore"] == true && !page.items.is_empty();
        let (srv2, id2, space) = (srv.clone(), id.to_string(), c.space.clone());
        let (n, cur2, newpos) = blocking(move || {
            let bot = &srv2.bot;
            srv2.with_store(|s| {
                let n = apply_page(s, bot, &id2, &space, &page, &mut cur)?;
                let p = cur["threads"][page.thread["threadId"].as_str().unwrap_or("")]["pos"]
                    .as_i64()
                    .unwrap_or(0);
                Ok((n, cur, p))
            })
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
        cur = cur2;
        total += n;
        save(srv, id, "cursors", &cur)?;
        if !more || newpos <= pos {
            break;
        }
    }
    Ok(total)
}

/// Subscribes (or renews) the webhooks for our milestones; quietly does
/// nothing when this server has no address T3 Code will call.
async fn subscribe(srv: &Shared, id: &str, c: &Conn, mcp: &mut Mcp) -> Result<()> {
    let Some(url) = hook_url(srv, id) else {
        return Ok(());
    };
    let secret = c.sec["webhook_secret"]
        .as_str()
        .context("no webhook secret")?
        .to_string();
    let mut subs = c.subs.clone();
    if !subs.is_object() {
        subs = json!({});
    }
    let args = match &c.project {
        Some(p) => json!({"projectIds": [p]}),
        None => json!({}),
    };
    for name in EVENTS {
        let until = subs[name]["until"].as_i64().unwrap_or(0);
        if until > now_ms() + RENEW_MS {
            continue;
        }
        let r = mcp
            .request(
                "events/subscribe",
                json!({
                    "name": name,
                    "arguments": args,
                    "delivery": {"mode": "webhook", "url": url, "secret": secret},
                    "ttlMs": 3_600_000,
                    "_meta": {"io.modelcontextprotocol/clientCapabilities": {"extensions": {EVENTS_EXT: {}}}},
                }),
            )
            .await?;
        let until = r["refreshBefore"]
            .as_str()
            .and_then(blastfurnace_proto::time::parse_rfc3339)
            .unwrap_or(now_ms() + 3_600_000);
        subs[name] = json!({"id": r["id"], "until": until});
    }
    save(srv, id, "subs", &subs)
}

/// Lists the threads that changed and reads each. Returns events applied.
pub async fn sync(srv: &Shared, id: &str) -> Result<usize> {
    let lock = lock_of(id);
    let _g = lock.lock().await;
    let c = load(srv, id)?;
    let token = token_of(&c)?;
    let mut mcp = Mcp::open(srv, &c.base, &token).await?;
    // Webhooks are a speed-up: polling still works without them, so a
    // failure is only shown as the connection's error.
    let hook_err = subscribe(srv, id, &c, &mut mcp)
        .await
        .err()
        .map(|e| clip(&format!("webhooks: {e:#}"), 300));
    let mut args = json!({"limit": 50});
    match &c.project {
        Some(p) => args["projectId"] = json!(p),
        None => args["allProjects"] = json!(true),
    }
    let list = mcp.tool("t3_thread_list", args).await?;
    let since = c.cursors["since"].as_str().unwrap_or("").to_string();
    let all: Vec<Value> = list["threads"].as_array().cloned().unwrap_or_default();
    let mut threads: Vec<Value> = all
        .iter()
        .filter(|t| t["updatedAt"].as_str().unwrap_or("") > since.as_str())
        .cloned()
        .collect();
    threads.sort_by(|a, b| {
        a["updatedAt"]
            .as_str()
            .unwrap_or("")
            .cmp(b["updatedAt"].as_str().unwrap_or(""))
    });
    if since.is_empty() && threads.len() > FIRST {
        threads.drain(..threads.len() - FIRST);
    }
    // A thread in a group needs its post, however old it is.
    for t in &all {
        let Some(tid) = t["threadId"].as_str() else {
            continue;
        };
        if t3_groups::group_of(t).is_some()
            && !threads.iter().any(|x| x["threadId"] == tid)
            && !srv.with_store(|s| t3_groups::has_post(s, id, tid))?
        {
            threads.insert(0, t.clone());
        }
    }
    let mut total = 0;
    let mut newest = since.clone();
    for t in &threads {
        let Some(tid) = t["threadId"].as_str() else {
            continue;
        };
        total += sync_thread(srv, id, &mut mcp, tid).await?;
        if let Some(u) = t["updatedAt"].as_str() {
            if u > newest.as_str() {
                newest = u.to_string();
            }
        }
    }
    let mut cur = load(srv, id)?.cursors;
    cur["since"] = json!(newest);
    let (srv2, id2, space) = (srv.clone(), id.to_string(), c.space.clone());
    // A group that couldn't be brought in is shown as the connection's
    // error; the threads themselves are here.
    let (n, cur, group_err) = blocking(move || {
        srv2.with_store(|s| {
            let r = t3_groups::sync(s, &srv2.bot, &id2, &space, &all, &mut cur);
            let (n, e) = match r {
                Ok(n) => (n, None),
                Err(e) => (1, Some(clip(&format!("thread groups: {e:#}"), 300))),
            };
            Ok((n, cur, e))
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    total += n;
    let hook_err = hook_err.or(group_err);
    save(srv, id, "cursors", &cur)?;
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_t3 SET last_sync = ?2, status = 'connected', error = ?3 WHERE id = ?1",
            params![id, now_ms(), hook_err],
        )?;
        Ok(())
    })?;
    if total > 0 {
        srv.notify();
    }
    Ok(total)
}

/// Reads one thread now (after a webhook or an action).
async fn sync_one(srv: &Shared, id: &str, tid: &str) -> Result<usize> {
    let lock = lock_of(id);
    let _g = lock.lock().await;
    let c = load(srv, id)?;
    let mut mcp = Mcp::open(srv, &c.base, &token_of(&c)?).await?;
    let n = sync_thread(srv, id, &mut mcp, tid).await?;
    if n > 0 {
        srv.notify();
    }
    Ok(n)
}

// MARK: webhooks

fn header<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// A delivery from T3 Code: verified, then the thread it's about is read.
async fn hook(srv: &Shared, id: &str, h: &HeaderMap, body: &[u8]) -> Result<Value> {
    let c = load(srv, id).map_err(|_| anyhow!("gone: no such T3 Code connection"))?;
    let secret = c.sec["webhook_secret"].as_str().unwrap_or("").to_string();
    verify(
        &secret,
        header(h, "webhook-id"),
        header(h, "webhook-timestamp"),
        body,
        header(h, "webhook-signature"),
        now_ms() / 1000,
    )?;
    let v: Value = serde_json::from_slice(body).context("invalid: not JSON")?;
    match v["type"].as_str() {
        Some("verification") => return Ok(json!({"challenge": v["challenge"]})),
        Some("terminated") => {
            // T3 Code ended a subscription: subscribe again on the next sync.
            save(srv, id, "subs", &json!({}))?;
            let msg = format!(
                "T3 Code ended the webhook subscription: {}",
                clip(
                    v["error"]["message"].as_str().unwrap_or("no reason given"),
                    200
                )
            );
            record_error(srv, id, &anyhow!(msg));
            return Ok(json!({"ok": true}));
        }
        Some("gap") => {
            let srv = srv.clone();
            let id = id.to_string();
            tokio::spawn(async move {
                if let Err(e) = sync(&srv, &id).await {
                    record_error(&srv, &id, &e);
                }
            });
            return Ok(json!({"ok": true}));
        }
        Some(_) => return Ok(json!({"ok": true})),
        None => {}
    }
    let data = &v["data"];
    let Some(tid) = data["threadId"].as_str() else {
        return Ok(json!({"ok": true}));
    };
    if let (Some(want), Some(got)) = (c.project.as_deref(), data["projectId"].as_str()) {
        if want != got {
            return Ok(json!({"ok": true}));
        }
    }
    let n = sync_one(srv, id, tid).await?;
    if data["type"] == "pr.watch_wake" {
        let summary = data["summary"].as_str().unwrap_or("").to_string();
        let (srv2, id2, tid2, space) = (srv.clone(), id.to_string(), tid.to_string(), c.space);
        blocking(move || {
            let bot = &srv2.bot;
            srv2.with_store(|s| {
                let mut cx = Ctx {
                    store: s,
                    bot,
                    hook: &id2,
                    space: &space,
                    applied: vec![],
                    woke: 0,
                };
                if let Some(post) = cx.link("t3_thread", &tid2)? {
                    let text = crate::guard::outbound(cx.store, &clip(&summary, 2_000));
                    cx.note(&post, format!("A watched pull request changed: {text}"))?;
                }
                Ok(())
            })
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
        srv.notify();
    }
    Ok(json!({"ok": true, "events": n}))
}

// MARK: writing back

#[derive(Debug, Deserialize)]
pub struct ActReq {
    pub post: String,
    #[serde(rename = "do")]
    pub what: String,
    #[serde(default)]
    pub body: Option<String>,
    /// The run to stop, for `deny`; the thread's latest when absent.
    #[serde(default)]
    pub run: Option<String>,
}

/// Acts in the T3 Code thread behind a post: `reply` (members), `answer`
/// and `deny` (reviewers and up). Answers and denials are audited.
pub async fn act(srv: &Shared, account: &str, req: &ActReq) -> Result<Value> {
    let (p, a, what) = (req.post.clone(), account.to_string(), req.what.clone());
    let (id, tid, name) = srv.with_store(|s| {
        let row: Option<(String, String)> = s
            .conn()
            .query_row(
                "SELECT l.hook, l.key FROM srv_forge_links l JOIN srv_t3 t ON t.id = l.hook
                 WHERE l.post = ?1 AND l.kind = 't3_thread'",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (id, tid) = row.context("not found: that post isn't a T3 Code thread")?;
        let space: String =
            s.conn()
                .query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))?;
        let role = s.role(&space, &a)?;
        match what.as_str() {
            "reply" => ensure!(
                matches!(
                    role.as_deref(),
                    Some("owner" | "admin" | "reviewer" | "member")
                ),
                "forbidden: members of the space write into its T3 Code threads"
            ),
            "answer" | "deny" | "approve" => ensure!(
                matches!(role.as_deref(), Some("owner" | "admin" | "reviewer")),
                "forbidden: reviewers, admins and owners answer an agent's requests"
            ),
            _ => bail!("invalid: do is reply, answer or deny"),
        }
        let name = s.account(&a)?.map(|x| x.name).unwrap_or_default();
        Ok((id, tid, name))
    })?;
    if req.what == "approve" {
        bail!("unsupported: T3 Code lets only its own apps approve an agent's request; open the thread in T3 Code to approve it, or deny it here");
    }
    let c = load(srv, &id)?;
    let mut mcp = Mcp::open(srv, &c.base, &token_of(&c)?).await?;
    let text = req
        .body
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(|b| srv.with_store(|s| Ok(crate::guard::outbound(s, b))))
        .transpose()?;
    let (note, sent) = match req.what.as_str() {
        "reply" => {
            let text = text.context("invalid: reply needs body")?;
            let r = mcp
                .tool(
                    "t3_thread_send",
                    json!({"threadId": tid, "message": format!("{text}\n\n— {name}, from Blastfurnace"), "mode": "auto"}),
                )
                .await?;
            (
                format!(
                    "**{name}** wrote in T3 Code:\n\n{}",
                    clip(&text, MESSAGE_MAX)
                ),
                r["messageId"].as_str().map(str::to_string),
            )
        }
        "answer" => {
            let text = text.context("invalid: answer needs body")?;
            let l = mcp
                .tool(
                    "t3_pending_request",
                    json!({"action": "list", "threadId": tid}),
                )
                .await?;
            let ids: Vec<&str> = l["requestIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            ensure!(
                !ids.is_empty(),
                "invalid: the agent isn't waiting on a question"
            );
            ensure!(
                ids.len() == 1,
                "invalid: the agent waits on {} questions; answer them in T3 Code",
                ids.len()
            );
            let rid = ids[0].to_string();
            let q = mcp
                .tool(
                    "t3_pending_request",
                    json!({"action": "read", "threadId": tid, "requestId": rid}),
                )
                .await?;
            let qs = q["questions"].as_array().cloned().unwrap_or_default();
            ensure!(
                qs.len() == 1,
                "invalid: that request has {} questions; answer it in T3 Code",
                qs.len()
            );
            let ans = answer_for(&qs[0], &text)
                .context("invalid: that doesn't answer the question; pick one of its options")?;
            let qid = qs[0]["id"].as_str().unwrap_or("").to_string();
            mcp.tool(
                "t3_pending_request",
                json!({"action": "respond", "threadId": tid, "requestId": rid, "answers": {qid: ans}}),
            )
            .await?;
            srv.with_store(|s| db::audit(s, account, "t3_answered", &format!("{id} {tid} {rid}")))?;
            (
                format!("{name} answered in T3 Code: {}", clip(&text, 2_000)),
                None,
            )
        }
        _ => {
            let mut args = json!({"threadId": tid, "reason": clip(&format!("Denied by {name} in Blastfurnace"), 500)});
            if let Some(r) = &req.run {
                args["runId"] = json!(r);
            }
            let r = mcp.tool("t3_thread_interrupt", args).await?;
            srv.with_store(|s| {
                db::audit(
                    s,
                    account,
                    "t3_denied",
                    &format!("{id} {tid} {}", req.run.as_deref().unwrap_or("")),
                )
            })?;
            let status = r["status"].as_str().unwrap_or("");
            (
                if status == "no_active_run" {
                    format!("{name} denied it, but the turn had already ended")
                } else {
                    format!("{name} denied the request and stopped the turn")
                },
                None,
            )
        }
    };
    let (srv2, id2, p2, space) = (srv.clone(), id.clone(), req.post.clone(), c.space.clone());
    blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            let mut cx = Ctx {
                store: s,
                bot,
                hook: &id2,
                space: &space,
                applied: vec![],
                woke: 0,
            };
            // Our message comes back when the thread is read; don't post it twice.
            if let Some(m) = &sent {
                cx.set_link("t3_msg", &format!("msg:{m}"), &p2, None)?;
            }
            comment(&mut cx, &p2, note)?;
            Ok(())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    srv.notify();
    drop(mcp);
    if let Err(e) = sync_one(srv, &id, &tid).await {
        record_error(srv, &id, &e);
    }
    Ok(json!({"ok": true}))
}

/// Asks T3 Code to stop the turn under way in every thread shown here as at
/// work (feature `tools_down`); answers the titles of those it couldn't.
pub(crate) async fn stop_turns(srv: &Shared) -> Vec<String> {
    let threads: Vec<(String, String, String)> = srv
        .with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT l.hook, l.key, p.title FROM srv_forge_links l JOIN srv_t3 t ON t.id = l.hook
                 JOIN posts p ON p.id = l.post
                 WHERE l.kind = 't3_thread' AND p.deleted = 0
                   AND json_extract(p.card, '$.kind') = 't3_thread'
                   AND EXISTS (SELECT 1 FROM json_each(p.card, '$.fields') f
                               WHERE json_extract(f.value, '$.label') = 'State'
                                 AND (json_extract(f.value, '$.value') = 'Working'
                                      OR json_extract(f.value, '$.value') LIKE 'Waiting%'))",
            )?;
            let v = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(v)
        })
        .unwrap_or_default();
    let mut left = vec![];
    for (id, tid, title) in threads {
        let r = async {
            let c = load(srv, &id)?;
            let mut mcp = Mcp::open(srv, &c.base, &token_of(&c)?).await?;
            mcp.tool(
                "t3_thread_interrupt",
                json!({"threadId": tid, "reason": "Tools down: an admin paused all agents"}),
            )
            .await?;
            drop(mcp);
            sync_one(srv, &id, &tid).await
        };
        match tokio::time::timeout(Duration::from_secs(20), r).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                record_error(srv, &id, &e);
                left.push(title);
            }
            Err(_) => left.push(title),
        }
    }
    left
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(35)).await;
        loop {
            let ids: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s
                        .conn()
                        .prepare("SELECT id FROM srv_t3 WHERE status = 'connected'")?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for id in ids {
                if let Err(e) = sync(&srv, &id).await {
                    record_error(&srv, &id, &e);
                }
            }
            tokio::time::sleep(Duration::from_secs(3 * 60)).await;
        }
    });
}

// MARK: HTTP

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
}

fn page(msg: &str) -> Html<String> {
    let esc = msg
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Html(format!(
        "<!doctype html><meta charset=utf-8><title>Blastfurnace</title><body style=\"font: 16px system-ui; margin: 3em\"><p style=\"white-space: pre-line; max-width: 36em\">{esc}</p></body>"
    ))
}

async fn oauth_back(State(srv): State<Shared>, Query(q): Query<OAuthQ>) -> Html<String> {
    match finish(&srv, q).await {
        Ok(said) => page(&said),
        Err(e) => page(&format!("Sign-in didn't work: {e}")),
    }
}

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(add(&srv, &a.account, &b).await?))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn remove_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        let left = load(&srv, &id).ok();
        srv.with_store(|s| {
            remove(s, &a.account, &id)?;
            if let Some(c) = &left {
                if let Err(e) = t3_groups::release(s, &srv.bot, &id, &c.space, &c.cursors) {
                    crate::report!("t3: {e:#}");
                }
            }
            Ok(())
        })?;
        srv.notify();
        Ok(())
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

fn space_of(srv: &Shared, id: &str) -> Result<String> {
    srv.with_store(|s| {
        s.conn()
            .query_row("SELECT space FROM srv_t3 WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .context("not found: no such T3 Code connection")
    })
}

async fn sign_in_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<Code>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = space_of(&srv, &id)?;
    let ok = srv.with_store(|s| can_manage(s, &space, &a.account))?;
    if !ok {
        return Err(anyhow!("forbidden: space admins sign in to T3 Code").into());
    }
    if let Some(code) = body.and_then(|b| b.0.code) {
        confirm(&srv, &id, &a.account, &code).await?;
        return Ok(Json(json!({"status": "connected"})));
    }
    Ok(Json(
        json!({"sign_in": sign_in_link(&srv, &id, &a.account).await?}),
    ))
}

async fn sync_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = space_of(&srv, &id)?;
    let member = srv.with_store(|s| Ok(s.role(&space, &a.account)?.is_some()))?;
    if !member {
        return Err(anyhow!("forbidden: not in that space").into());
    }
    match sync(&srv, &id).await {
        Ok(n) => Ok(Json(json!({"ok": true, "events": n}))),
        Err(e) => {
            record_error(&srv, &id, &e);
            Err(e.into())
        }
    }
}

async fn act_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<ActReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(act(&srv, &a.account, &b).await?))
}

async fn hook_route(
    State(srv): State<Shared>,
    Path(id): Path<String>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    match hook(&srv, &id, &h, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            let msg = format!("{e:#}");
            let code = if msg.starts_with("forbidden:") {
                StatusCode::FORBIDDEN
            } else if msg.starts_with("gone:") {
                // T3 Code stops retrying on 410.
                StatusCode::GONE
            } else if msg.starts_with("invalid:") {
                StatusCode::BAD_REQUEST
            } else {
                record_error(&srv, &id, &e);
                StatusCode::SERVICE_UNAVAILABLE
            };
            (code, Json(json!({"error": clip(&msg, 300)}))).into_response()
        }
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/t3", get(list_route).post(add_route))
        .route("/v1/t3/oauth", get(oauth_back))
        .route("/v1/t3/action", post(act_route))
        .route("/v1/t3/hook/{id}", post(hook_route))
        .route("/v1/t3/{id}", axum::routing::delete(remove_route))
        .route("/v1/t3/{id}/sign_in", post(sign_in_route))
        .route("/v1/t3/{id}/sync", post(sync_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signatures() {
        let secret = format!(
            "whsec_{}",
            base64::engine::general_purpose::STANDARD.encode([7u8; 32])
        );
        let body = br#"{"eventId":"evt_1"}"#;
        let sig = sign(&secret, "msg_1", "1000", body);
        verify(&secret, "msg_1", "1000", body, &sig, 1100).unwrap();
        // Several signatures during a rotation: any one will do.
        verify(
            &secret,
            "msg_1",
            "1000",
            body,
            &format!("v1,AAAA {sig}"),
            1000,
        )
        .unwrap();
        for (id, ts, b, now) in [
            ("msg_2", "1000", &body[..], 1000),
            ("msg_1", "1001", &body[..], 1000),
            ("msg_1", "1000", &b"{}"[..], 1000),
            ("msg_1", "1000", &body[..], 1000 + TOLERANCE_S + 1),
        ] {
            let e = verify(&secret, id, ts, b, &sig, now)
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("forbidden:"), "{e}");
        }
        assert!(new_webhook_secret().starts_with("whsec_"));
    }

    #[test]
    fn items_map_to_comments_and_lines() {
        let fc = json!({"type": "file_change", "status": "completed", "fileOperation": "edit",
            "text": "src/lib.rs\n+3 -1\n@@ -1 +1 @@"});
        assert_eq!(file_stats(&fc), ("src/lib.rs".into(), 3, 1));
        assert_eq!(tool_line(&fc).unwrap(), "Edited `src/lib.rs` (+3 −1)");
        let bare = json!({"type": "file_change", "text": "README.md", "fileOperation": "create"});
        assert_eq!(tool_line(&bare).unwrap(), "Created `README.md`");
        let cmd = json!({"type": "command_execution", "status": "failed", "commandInput": "cargo test\n", "text": "$ cargo test\nboom"});
        assert_eq!(tool_line(&cmd).unwrap(), "Ran `cargo test` (failed)");
        let cmd2 =
            json!({"type": "command_execution", "status": "completed", "text": "$ ls -la\nx"});
        assert_eq!(tool_line(&cmd2).unwrap(), "Ran `ls -la`");
        assert!(tool_line(&json!({"type": "reasoning", "text": "hmm"})).is_none());
        let a = json!({"type": "assistant_message", "text": "Fixed it."});
        assert_eq!(message_comment(&a).unwrap(), "**Agent**\n\nFixed it.");
        let u = json!({"type": "user_message", "createdBy": "user", "text": "Why slow?", "textTruncated": true});
        let c = message_comment(&u).unwrap();
        assert!(
            c.starts_with("**Someone in T3 Code**\n\nWhy slow?") && c.contains("cut short"),
            "{c}"
        );
        assert!(message_comment(&json!({"type": "assistant_message", "text": "  "})).is_none());
        assert!(message_comment(&json!({"type": "todo_list", "text": "x"})).is_none());
        assert!(settled_item(&json!({"status": "completed"})));
        assert!(!settled_item(&json!({"status": "running"})));
        assert!(is_request(&json!({"type": "approval_request"})));
    }

    #[test]
    fn questions_and_answers() {
        let item = json!({"type": "user_input_request",
            "text": r#"[{"id":"q1","header":"Go","question":"Deploy now?","options":[{"label":"Yes","description":""},{"label":"No","description":""}]}]"#});
        assert_eq!(question_text(&item), "Deploy now? (Yes / No)");
        let free = json!({"id": "q", "options": []});
        assert_eq!(answer_for(&free, "anything"), Some(json!("anything")));
        let pick = json!({"id": "q", "allowCustomAnswer": false,
            "options": [{"label": "Yes", "value": "y"}, {"label": "No"}]});
        assert_eq!(answer_for(&pick, " Yes "), Some(json!("y")));
        assert_eq!(answer_for(&pick, "No"), Some(json!("No")));
        assert_eq!(answer_for(&pick, "maybe"), None);
        let multi = json!({"id": "q", "multiSelect": true, "allowCustomAnswer": false,
            "options": [{"label": "A"}, {"label": "B"}]});
        assert_eq!(answer_for(&multi, "B"), Some(json!(["B"])));
        let many = json!({"id": "q", "multiSelect": true, "minSelections": 2, "options": []});
        assert_eq!(answer_for(&many, "A"), None);
    }

    #[test]
    fn cards() {
        let t = json!({"threadId": "th", "title": "Speed up tests", "projectId": "pr_1",
            "model": "m", "branch": "fix/slow", "status": "waiting", "activeRunId": "run_1",
            "link": "https://app.example/t/th",
            "linkedPullRequest": {"url": "https://git.example/o/r/pull/4"},
            "pullRequests": [{"url": "https://git.example/o/r/pull/4"}]});
        let c = thread_card(&t, Some(("approval", "Run rm -rf build")), "p_1");
        c.validate().unwrap();
        c.check_actions().unwrap();
        assert_eq!(c.kind, "t3_thread");
        assert_eq!(c.fields[0].value, "Waiting for approval");
        assert_eq!(c.fields[1].value, "Run rm -rf build");
        assert_eq!(
            c.fields
                .iter()
                .filter(|f| f.label == "Pull request")
                .count(),
            1
        );
        assert_eq!(
            c.actions[1].params,
            json!({"do": "deny", "post": "p_1", "run": "run_1"})
        );
        let q = thread_card(&t, Some(("question", "Deploy?")), "p_1");
        assert_eq!(
            q.actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["reply", "answer", "deny"]
        );
        let idle = thread_card(&json!({"status": "idle", "settled": true}), None, "p_1");
        assert_eq!(idle.fields[0].value, "Settled");
        assert_eq!(idle.title, "T3 Code thread");
        assert_eq!(idle.actions.len(), 1);
        let mut files = Map::new();
        files.insert("a.rs".into(), json!(["edit", 3, 1]));
        files.insert("b.rs".into(), json!(["create", 10, 0]));
        let ch = change_card(&t, "run_1", "completed", &files);
        ch.validate().unwrap();
        assert_eq!(ch.kind, "t3_change");
        let lines = ch.fields.iter().find(|f| f.label == "Lines").unwrap();
        assert_eq!(lines.value, "+13 −1");
    }

    #[test]
    fn mcp_answers() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"ok\":1}}\n\n";
        assert_eq!(
            rpc_answer("text/event-stream", sse, 3).unwrap(),
            json!({"ok": 1})
        );
        let e = rpc_answer(
            "application/json",
            r#"{"jsonrpc":"2.0","id":4,"error":{"message":"nope"}}"#,
            4,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("nope"));
        let r = json!({"content": [{"type": "text", "text": "{\"a\":1}"}]});
        assert_eq!(tool_result(&r).unwrap(), json!({"a": 1}));
        let r = json!({"structuredContent": {"b": 2}, "content": []});
        assert_eq!(tool_result(&r).unwrap(), json!({"b": 2}));
        assert!(tool_result(&json!({"isError": true, "content": [{"text": "denied"}]})).is_err());
        assert!(base_of("http://example.com").is_err());
        assert_eq!(
            base_of("https://host.example/mcp/").unwrap(),
            "https://host.example"
        );
        assert!(base_of("https://u@host.example").is_err());
    }
}
