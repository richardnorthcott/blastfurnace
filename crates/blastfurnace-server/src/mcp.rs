// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Remote MCP servers (Cloudflare's, and any other that speaks MCP's
//! Streamable HTTP transport), for agents.
//!
//! A space admin adds a server once. When it wants a sign-in, the server
//! finds out how by MCP's authorization rules (protected-resource
//! metadata, then the authorization server's metadata), registers itself
//! as a client when the authorization server allows dynamic registration,
//! and gives a sign-in link (OAuth 2.1 with PKCE). Tokens stay in the
//! server's encrypted database and are refreshed there; devices and agents
//! never see them.
//!
//! Agents reach a server through this one: `POST /v1/mcp/{id}/rpc` takes
//! the same JSON-RPC an MCP server would and passes it on with the token.
//! Only what was granted gets through: the server must be granted to the
//! Apprentice (agent account) of the run the call is made for, or to the
//! calling account itself; space admins can call it to try it. Every
//! `tools/call` is recorded with the run, tool, outcome and time, so a run's
//! log shows each tool it used (`GET /v1/mcp/calls`).
//!
//! What may be changed through a server, and who says yes to it, is in
//! `mcp_changes`.

use crate::mcp_changes::{self, Message, Rule, Step};
use crate::signin_code::{self, Code};
use crate::{auth, blocking, db, ApiError, ApiResult, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Digest;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mcp(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    status TEXT NOT NULL,
    oauth TEXT NOT NULL DEFAULT '{}',
    secret TEXT NOT NULL DEFAULT '{}',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    changes TEXT NOT NULL DEFAULT 'allow',
    signed_by TEXT,
    marks TEXT,
    marks_at INTEGER
);
CREATE TABLE IF NOT EXISTS srv_mcp_grants(
    mcp TEXT NOT NULL,
    account TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(mcp, account)
);
CREATE TABLE IF NOT EXISTS srv_mcp_calls(
    id TEXT PRIMARY KEY,
    mcp TEXT NOT NULL,
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    run TEXT,
    agent TEXT,
    tool TEXT NOT NULL,
    ok INTEGER NOT NULL,
    ms INTEGER NOT NULL,
    error TEXT,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_mcp_calls_run ON srv_mcp_calls(run, at);
CREATE INDEX IF NOT EXISTS srv_mcp_calls_mcp ON srv_mcp_calls(mcp, at);
"#;

/// The largest answer taken from a remote server: a tool call's, and the
/// documents it is discovered and signed in to with.
const MAX_ANSWER: usize = 16 * 1024 * 1024;
const MAX_DOCUMENT: usize = 256 * 1024;

/// A client for one address. Any space admin names these servers, and the
/// servers name more addresses, so each is checked ([`crate::outbound`]):
/// never into the server's own network, and no redirects.
async fn http(srv: &Shared, url: &str) -> Result<reqwest::Client> {
    crate::outbound::client_to(srv, url, Duration::from_secs(60)).await
}

async fn document(r: reqwest::Response) -> Result<Value> {
    Ok(serde_json::from_slice(
        &crate::outbound::read_capped(r, MAX_DOCUMENT).await?,
    )?)
}

pub(crate) fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn check_url(u: &str) -> Result<()> {
    ensure!(
        u.starts_with("https://") || (cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:")),
        "invalid: the MCP server's address must be https://"
    );
    ensure!(u.len() <= 500, "invalid: address too long");
    Ok(())
}

fn origin(u: &str) -> String {
    let rest = u.split_once("://").map(|x| x.1).unwrap_or(u);
    let host = rest.split('/').next().unwrap_or("");
    format!("{}://{host}", u.split("://").next().unwrap_or("https"))
}

fn redirect(srv: &Server) -> Result<String> {
    let base = srv.config.public_url.trim_end_matches('/');
    ensure!(
        !base.is_empty(),
        "the server needs --public-url for sign-in"
    );
    Ok(format!("{base}/v1/mcp/oauth"))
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

fn form_body(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn random() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    b64url(&b)
}

/// The well-known addresses for an issuer with or without a path.
fn well_known(issuer: &str, name: &str) -> Vec<String> {
    let issuer = issuer.trim_end_matches('/');
    let o = origin(issuer);
    let path = &issuer[o.len()..];
    let mut v = vec![format!("{o}/.well-known/{name}{path}")];
    if !path.is_empty() {
        v.push(format!("{issuer}/.well-known/{name}"));
    }
    v
}

async fn get_json(srv: &Shared, url: &str) -> Option<Value> {
    let r = http(srv, url)
        .await
        .ok()?
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    document(r).await.ok()
}

/// How a server wants to be signed in to: None when it needs no sign-in.
async fn discover(srv: &Shared, url: &str) -> Result<Option<Value>> {
    // Ask without a token: 401 means it wants one, and may say where to look.
    let probe = http(srv, url)
        .await?
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "blastfurnace", "version": env!("CARGO_PKG_VERSION")}}})
            .to_string(),
        )
        .send()
        .await
        .with_context(|| format!("can't reach {url}"))?;
    // Some answer this first question to anyone and want the sign-in once a
    // tool is used. Those say so in their metadata.
    let open = probe.status() != reqwest::StatusCode::UNAUTHORIZED;
    ensure!(
        !open || probe.status().is_success(),
        "the MCP server answered {}",
        probe.status()
    );
    let www = probe
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut prm_urls = vec![];
    if let Some(i) = www.find("resource_metadata=\"") {
        let rest = &www[i + 19..];
        if let Some(end) = rest.find('"') {
            prm_urls.push(rest[..end].to_string());
        }
    }
    prm_urls.extend(well_known(url, "oauth-protected-resource"));
    prm_urls.push(format!(
        "{}/.well-known/oauth-protected-resource",
        origin(url)
    ));
    let mut prm = None;
    for u in prm_urls {
        if let Some(v) = get_json(srv, &u).await {
            // Metadata found by guessing may be about something else there.
            if !open || wants_sign_in(&v, url) {
                prm = Some(v);
                break;
            }
        }
    }
    if open && prm.is_none() {
        return Ok(None);
    }
    // Older servers are their own authorization server.
    let issuer = prm
        .as_ref()
        .and_then(|p| p["authorization_servers"][0].as_str().map(str::to_string))
        .unwrap_or_else(|| origin(url));
    let mut asm = None;
    for name in ["oauth-authorization-server", "openid-configuration"] {
        for u in well_known(&issuer, name) {
            if let Some(v) = get_json(srv, &u).await {
                asm = Some(v);
                break;
            }
        }
        if asm.is_some() {
            break;
        }
    }
    if open && asm.is_none() {
        return Ok(None);
    }
    let asm = asm.context("the MCP server wants a sign-in but doesn't say how")?;
    let scopes = prm
        .as_ref()
        .and_then(|p| p["scopes_supported"].as_array().cloned())
        .unwrap_or_default();
    Ok(Some(json!({
        "authorize": asm["authorization_endpoint"],
        "token": asm["token_endpoint"],
        "register": asm["registration_endpoint"],
        "scope": scopes.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
        "resource": prm.as_ref().and_then(|p| p["resource"].as_str()).unwrap_or(url),
    })))
}

/// Whether protected-resource metadata (RFC 9728) is about the MCP server
/// at `url` and names who signs people in to it.
fn wants_sign_in(prm: &Value, url: &str) -> bool {
    let url = url.trim_end_matches('/');
    let about = prm["resource"].as_str().unwrap_or("").trim_end_matches('/');
    let ours = !about.is_empty()
        && url
            .strip_prefix(about)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    ours && prm["authorization_servers"][0].is_string()
}

/// This server as a client of the one that signs people in: the ID (and
/// secret) someone gave, or new ones it registers for.
async fn as_client(
    srv: &Shared,
    oauth: &Value,
    given: Option<(String, Option<String>)>,
) -> Result<(String, Option<String>)> {
    let back = redirect(srv)?;
    match (given, oauth["register"].as_str()) {
        (Some(c), _) => Ok(c),
        (None, Some(at)) => register(srv, at, &back).await,
        (None, None) => bail!(
            "this MCP server's sign-in needs a client_id (and client_secret) registered with it"
        ),
    }
}

/// Finds out how to sign in to a server that was taken for one that needs
/// no sign-in, and keeps it. One that is known already stays as it is.
async fn learn_sign_in(srv: &Shared, id: &str, account: &str) -> Result<(), ApiError> {
    let (s2, id2, who) = (srv.clone(), id.to_string(), account.to_string());
    let (url, oauth): (String, String) = blocking(move || {
        s2.with_store(|s| {
            ensure!(
                can_manage(s, &space_of(s, &id2)?, &who)?,
                "forbidden: space admins sign in to MCP servers"
            );
            Ok(s.conn().query_row(
                "SELECT url, oauth FROM srv_mcp WHERE id = ?1",
                [&id2],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
    })
    .await?;
    let known: Value = serde_json::from_str(&oauth).map_err(anyhow::Error::from)?;
    if known["authorize"].is_string() {
        return Ok(());
    }
    let found = discover(srv, &url)
        .await?
        .context("invalid: this MCP server has no sign-in; it takes a token, or nothing")?;
    let (client, client_secret) = as_client(srv, &found, None).await?;
    let (s2, id) = (srv.clone(), id.to_string());
    blocking(move || {
        s2.with_store(|s| {
            let secret: String =
                s.conn()
                    .query_row("SELECT secret FROM srv_mcp WHERE id = ?1", [&id], |r| {
                        r.get(0)
                    })?;
            let mut sec: Value = serde_json::from_str(&secret)?;
            sec["client_id"] = json!(client);
            if let Some(c) = client_secret {
                sec["client_secret"] = json!(c);
            }
            s.conn().execute(
                "UPDATE srv_mcp SET oauth = ?2, secret = ?3 WHERE id = ?1",
                params![id, found.to_string(), sec.to_string()],
            )?;
            Ok(())
        })
    })
    .await
}

/// Registers Blastfurnace as a client (RFC 7591).
async fn register(
    srv: &Shared,
    endpoint: &str,
    redirect: &str,
) -> Result<(String, Option<String>)> {
    let r = http(srv, endpoint)
        .await?
        .post(endpoint)
        .json(&json!({
            "client_name": "Blastfurnace",
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await?;
    ensure!(
        r.status().is_success(),
        "the MCP server refused to register Blastfurnace ({})",
        r.status()
    );
    let v: Value = document(r).await?;
    Ok((
        v["client_id"].as_str().context("no client_id")?.to_string(),
        v["client_secret"].as_str().map(str::to_string),
    ))
}

#[derive(Debug, Deserialize)]
pub struct AddReq {
    pub space: String,
    pub name: String,
    pub url: String,
    /// A token the server takes as is (for servers with API tokens).
    #[serde(default)]
    pub token: Option<String>,
    /// For authorization servers that don't allow registration.
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    /// What agents may do with it: `read`, `ask` or `allow` (the default).
    #[serde(default)]
    pub changes: Option<String>,
}

fn sign_in_link(srv: &Server, s: &Store, id: &str, by: &str) -> Result<String> {
    let (oauth, secret): (String, String) = s.conn().query_row(
        "SELECT oauth, secret FROM srv_mcp WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let o: Value = serde_json::from_str(&oauth)?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    let verifier = random();
    let state = format!("{id}.{}", random());
    sec["verifier"] = json!(verifier);
    sec["state"] = json!(state);
    sec["state_until"] = json!(now_ms() + 15 * 60_000);
    signin_code::started(&mut sec, by);
    s.conn().execute(
        "UPDATE srv_mcp SET secret = ?2 WHERE id = ?1",
        params![id, sec.to_string()],
    )?;
    let challenge = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
    let mut u = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256&resource={}",
        o["authorize"].as_str().context("no authorization endpoint")?,
        enc(sec["client_id"].as_str().unwrap_or("")),
        enc(&redirect(srv)?),
        enc(&state),
        challenge,
        enc(o["resource"].as_str().unwrap_or("")),
    );
    if let Some(sc) = o["scope"].as_str().filter(|x| !x.is_empty()) {
        u.push_str(&format!("&scope={}", enc(sc)));
    }
    Ok(u)
}

pub async fn add(srv: &Shared, actor: &str, req: AddReq) -> Result<Value> {
    check_url(&req.url)?;
    ensure!(
        !req.name.trim().is_empty() && req.name.len() <= 80,
        "invalid: give it a name"
    );
    let rule = Rule::parse(req.changes.as_deref().unwrap_or("allow"))?;
    {
        let (space, actor) = (req.space.clone(), actor.to_string());
        let s2 = srv.clone();
        let ok = blocking(move || {
            s2.with_store(|s| {
                let ok = can_manage(s, &space, &actor)?;
                if ok && rule == Rule::Ask {
                    mcp_changes::can_ask(&s2, s, &space)?;
                }
                Ok(ok)
            })
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
        ensure!(ok, "forbidden: space admins add MCP servers");
    }
    let mut secret = json!({});
    let (status, oauth) = if let Some(t) = req.token.as_deref().filter(|t| !t.is_empty()) {
        secret["access_token"] = json!(t);
        ("connected", json!({}))
    } else {
        match discover(srv, &req.url).await? {
            None => ("connected", json!({})),
            Some(o) => {
                let given = req
                    .client_id
                    .clone()
                    .map(|c| (c, req.client_secret.clone()));
                let (cid, csec) = as_client(srv, &o, given).await?;
                secret["client_id"] = json!(cid);
                if let Some(cs) = csec {
                    secret["client_secret"] = json!(cs);
                }
                ("needs sign-in", o)
            }
        }
    };
    let id = new_id("mcp");
    let srv2 = srv.clone();
    let actor = actor.to_string();
    blocking(move || {
        srv2.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_mcp(id, space, name, url, status, oauth, secret, created_by, created_at, changes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![id, req.space, req.name.trim(), req.url, status, oauth.to_string(), secret.to_string(), actor, now_ms(), rule.name()],
            )?;
            db::audit(s, &actor, "mcp_added", &format!("{id} {}", req.url))?;
            let mut out = json!({"id": id, "status": status, "changes": rule.name()});
            if status == "needs sign-in" {
                out["sign_in"] = json!(sign_in_link(&srv2, s, &id, &actor)?);
            }
            Ok(out)
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))
}

/// The servers of the spaces `account` belongs to (no secrets).
pub fn list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    type McpRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        String,
    );
    let rows: Vec<McpRow> = s
        .conn()
        .prepare(
            "SELECT id, space, name, url, status, created_by, created_at, changes, COALESCE(signed_by, created_by) FROM srv_mcp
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
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, sp, name, url, status, by, at, changes, signed_by) in rows {
        if s.role(&sp, account)?.is_none() && !db::is_admin(s, account)? {
            continue;
        }
        let grants: Vec<String> = s
            .conn()
            .prepare("SELECT account FROM srv_mcp_grants WHERE mcp = ?1 ORDER BY at")?
            .query_map([&id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        out.push(
            json!({"id": id, "space": sp, "name": name, "url": url, "status": status,
            "granted_to": grants, "added_by": by, "added_at": at,
            "changes": changes, "signed_in_by": signed_by}),
        );
    }
    Ok(json!(out))
}

pub(crate) fn space_of(s: &Store, id: &str) -> Result<String> {
    s.conn()
        .query_row("SELECT space FROM srv_mcp WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("no such MCP server")
}

/// Grants (or takes back) a server for an agent or person, by account id
/// or handle.
pub fn grant(s: &Store, actor: &str, id: &str, who: &str, on: bool) -> Result<Value> {
    let space = space_of(s, id)?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins grant MCP servers"
    );
    let account = match s.account_by_handle(who.trim_start_matches('@'))? {
        Some(a) => a.id,
        None => who.to_string(),
    };
    ensure!(
        s.role(&space, &account)?.is_some(),
        "invalid: {who} isn't in this space"
    );
    if on {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_mcp_grants(mcp, account, by, at) VALUES (?1, ?2, ?3, ?4)",
            params![id, account, actor, now_ms()],
        )?;
    } else {
        s.conn().execute(
            "DELETE FROM srv_mcp_grants WHERE mcp = ?1 AND account = ?2",
            params![id, account],
        )?;
    }
    db::audit(
        s,
        actor,
        if on { "mcp_granted" } else { "mcp_revoked" },
        &format!("{id} {account}"),
    )?;
    Ok(json!({"ok": true, "account": account, "granted": on}))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let space = space_of(s, id)?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins remove MCP servers"
    );
    s.conn()
        .execute("DELETE FROM srv_mcp WHERE id = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_mcp_grants WHERE mcp = ?1", [id])?;
    mcp_changes::drop_asks(s, id)?;
    db::audit(s, actor, "mcp_removed", id)?;
    Ok(())
}

/// Who a call is for: `(agent, run)`, or an error when nothing was granted.
pub(crate) fn allowed(
    s: &Store,
    account: &str,
    id: &str,
    run: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    let space = space_of(s, id)?;
    // Like every token that acts for someone whose account is limited.
    ensure!(
        !crate::areas::limited(s, &mcp_changes::of(s, id)?.1)?,
        "forbidden: the account whose sign-in this MCP server uses is limited to certain areas; another space admin has to sign in to it"
    );
    let granted = |a: &str| -> Result<bool> {
        Ok(s.conn()
            .query_row(
                "SELECT 1 FROM srv_mcp_grants WHERE mcp = ?1 AND account = ?2",
                params![id, a],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    };
    if let Some(run) = run {
        type RunRow = (String, String, String, Option<String>);
        let r: Option<RunRow> = s
            .conn()
            .query_row(
                "SELECT r.space, r.agent, r.state, n.account FROM runs r
                 LEFT JOIN nodes n ON n.space = r.space AND n.device = r.node
                 WHERE r.id = ?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (rspace, agent, state, worker) = r.context("forbidden: no such run")?;
        ensure!(
            rspace == space && s.role(&space, account)?.is_some(),
            "forbidden: that run isn't in this MCP server's space"
        );
        ensure!(
            matches!(state.as_str(), "queued" | "running" | "needs_approval"),
            "forbidden: that run has ended"
        );
        ensure!(
            granted(&agent)?,
            "forbidden: this MCP server isn't granted to that Apprentice"
        );
        // The tools are for the run's agent: whoever only sees the run
        // can't use them in its name.
        ensure!(
            account == agent
                || worker.as_deref() == Some(account)
                || can_manage(s, &space, account)?,
            "forbidden: only the run's agent, or the machine it works on, uses its tools"
        );
        return Ok((Some(agent), Some(run.to_string())));
    }
    if granted(account)? {
        return Ok((Some(account.to_string()), None));
    }
    ensure!(
        can_manage(s, &space, account)?,
        "forbidden: this MCP server isn't granted to you; calls from runs give ?run="
    );
    Ok((None, None))
}

async fn refresh(srv: &Shared, id: &str) -> Result<Option<String>> {
    let (oauth, secret): (String, String) = {
        let (srv, id) = (srv.clone(), id.to_string());
        blocking(move || {
            srv.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT oauth, secret FROM srv_mcp WHERE id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
        })
        .await
        .map_err(|e| anyhow!(e.1))?
    };
    let o: Value = serde_json::from_str(&oauth)?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    let (Some(tok), Some(rt)) = (o["token"].as_str(), sec["refresh_token"].as_str()) else {
        return Ok(None);
    };
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", rt.to_string()),
        (
            "client_id",
            sec["client_id"].as_str().unwrap_or("").to_string(),
        ),
        ("resource", o["resource"].as_str().unwrap_or("").to_string()),
    ];
    if let Some(cs) = sec["client_secret"].as_str() {
        form.push(("client_secret", cs.to_string()));
    }
    let r = http(srv, tok)
        .await?
        .post(tok)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&form))
        .send()
        .await?;
    if !r.status().is_success() {
        return Ok(None);
    }
    let v: Value = document(r).await?;
    let Some(at) = v["access_token"].as_str() else {
        return Ok(None);
    };
    sec["access_token"] = json!(at);
    if let Some(n) = v["refresh_token"].as_str() {
        sec["refresh_token"] = json!(n);
    }
    sec["expires_at"] = json!(now_ms() + v["expires_in"].as_i64().unwrap_or(3600) * 1000);
    let (srv2, id2, sec2) = (srv.clone(), id.to_string(), sec.to_string());
    blocking(move || {
        srv2.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_mcp SET secret = ?2, status = 'connected' WHERE id = ?1",
                params![id2, sec2],
            )?;
            Ok(())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    Ok(Some(at.to_string()))
}

/// The tool a JSON-RPC body calls (`tools/call`), if any.
fn tool_of(body: &Value) -> Option<String> {
    let one = |m: &Value| {
        (m["method"] == "tools/call")
            .then(|| m["params"]["name"].as_str().unwrap_or("?").to_string())
    };
    match body {
        Value::Array(a) => a.iter().find_map(one),
        m => one(m),
    }
}

/// The messages of an answer (JSON or an SSE stream).
fn messages(content_type: &str, body: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(body);
    if content_type.starts_with("text/event-stream") {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str(d.trim()).ok())
            .collect()
    } else {
        serde_json::from_str::<Value>(&text)
            .ok()
            .into_iter()
            .collect()
    }
}

/// Whether an answer reports an error.
fn answer_error(content_type: &str, body: &[u8]) -> Option<String> {
    for m in messages(content_type, body) {
        if let Some(e) = m["error"]["message"].as_str() {
            return Some(e.chars().take(300).collect());
        }
        if m["result"]["isError"] == true {
            let t = m["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("tool error");
            return Some(t.chars().take(300).collect());
        }
    }
    None
}

/// Reads which of a server's tools only read, from the server itself, and
/// keeps that for a while.
async fn marks(srv: &Shared, id: &str, url: &str, token: Option<&str>) -> Result<Vec<String>> {
    let (s2, id2) = (srv.clone(), id.to_string());
    let kept: Option<String> = blocking(move || {
        s2.with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT marks FROM srv_mcp WHERE id = ?1 AND marks_at > ?2",
                    params![id2, now_ms() - mcp_changes::MARKS_LAST],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    if let Some(k) = kept.and_then(|k| serde_json::from_str(&k).ok()) {
        return Ok(k);
    }
    const VERSION: &str = "2025-06-18";
    let client = http(srv, url).await?;
    let mut session: Option<String> = None;
    let mut tools: Vec<Value> = vec![];
    let mut cursor = Value::Null;
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": VERSION, "capabilities": {},
        "clientInfo": {"name": "blastfurnace", "version": env!("CARGO_PKG_VERSION")}}});
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    for n in 0..22 {
        let body = match n {
            0 => hello.clone(),
            1 => ready.clone(),
            _ => {
                let mut p = json!({});
                if !cursor.is_null() {
                    p["cursor"] = cursor.clone();
                }
                json!({"jsonrpc": "2.0", "id": n, "method": "tools/list", "params": p})
            }
        };
        let mut r = client
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", VERSION)
            .body(body.to_string());
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        if let Some(s) = &session {
            r = r.header("mcp-session-id", s);
        }
        let resp = r.send().await?;
        ensure!(
            resp.status().is_success(),
            "the MCP server answered {} when asked for its tools",
            resp.status()
        );
        let head = |k: &str| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        if n == 0 {
            session = head("mcp-session-id");
        }
        let ctype = head("content-type").unwrap_or_default();
        let bytes = crate::outbound::read_capped(resp, MAX_ANSWER).await?;
        if n < 2 {
            continue;
        }
        let page = messages(&ctype, &bytes)
            .into_iter()
            .find(|m| m["result"]["tools"].is_array())
            .context("the MCP server didn't list its tools")?;
        tools.extend(
            page["result"]["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        cursor = page["result"]["nextCursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    ensure!(cursor.is_null(), "the MCP server lists too many tools");
    let names = mcp_changes::marked(&tools);
    let (s2, id2, j) = (srv.clone(), id.to_string(), json!(names).to_string());
    blocking(move || {
        s2.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_mcp SET marks = ?2, marks_at = ?3 WHERE id = ?1",
                params![id2, j, now_ms()],
            )?;
            Ok(())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    Ok(names)
}

/// One `tools/call`, for the run's log.
struct Called {
    mcp: String,
    space: String,
    account: String,
    run: Option<String>,
    agent: Option<String>,
    tool: String,
}

impl Called {
    async fn note(self, srv: &Shared, ms: i64, err: Option<String>) -> Result<(), ApiError> {
        let srv = srv.clone();
        blocking(move || {
            srv.with_store(|s| {
                s.conn().execute(
                    "INSERT INTO srv_mcp_calls(id, mcp, space, account, run, agent, tool, ok, ms, error, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![new_id("mc"), self.mcp, self.space, self.account, self.run, self.agent, self.tool.chars().take(200).collect::<String>(), err.is_none(), ms, err, now_ms()],
                )?;
                Ok(())
            })
        })
        .await
    }
}

#[derive(Deserialize)]
struct RpcQ {
    #[serde(default)]
    run: Option<String>,
}

async fn rpc(
    State(srv): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<RpcQ>,
    h: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let run = q.run.clone().or_else(|| {
        h.get("x-blastfurnace-run")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    });
    let (srv2, id2, acct) = (srv.clone(), id.clone(), a.account.clone());
    let (space, name, url, status, secret, agent, run, rule) = blocking(move || {
        srv2.with_store(|s| {
            let (agent, run) = allowed(s, &acct, &id2, run.as_deref())?;
            let (space, name, url, status, secret): (String, String, String, String, String) =
                s.conn().query_row(
                    "SELECT space, name, url, status, secret FROM srv_mcp WHERE id = ?1",
                    [&id2],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?;
            let (rule, _) = mcp_changes::of(s, &id2)?;
            Ok((space, name, url, status, secret, agent, run, rule))
        })
    })
    .await?;
    if status == "needs sign-in" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "this MCP server needs a space admin to sign in to it".into(),
        ));
    }
    let sec: Value = serde_json::from_str(&secret).unwrap_or_default();
    let mut token = sec["access_token"].as_str().map(str::to_string);
    if sec["expires_at"]
        .as_i64()
        .is_some_and(|e| e < now_ms() + 30_000)
    {
        if let Some(t) = refresh(&srv, &id).await? {
            token = Some(t);
        }
    }
    let mut parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let tool = tool_of(&parsed);
    let called = tool.map(|tool| Called {
        mcp: id.clone(),
        space,
        account: a.account.clone(),
        run: run.clone(),
        agent,
        tool,
    });
    let mut body = body;
    let mut yes: Option<String> = None;
    if rule != Rule::Allow {
        let what = mcp_changes::look(&mut parsed)?;
        // What was looked at is what goes on, not the bytes it came in.
        body = parsed.to_string().into();
        if let Message::Tool(tool) = what {
            let reads = marks(&srv, &id, &url, token.as_deref())
                .await
                .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("the MCP server: {e}")))?;
            if !reads.contains(&tool) {
                let step = match (rule, &run) {
                    (Rule::Ask, Some(run)) => {
                        let args = &parsed["params"]["arguments"];
                        mcp_changes::permission(&srv, &id, &name, (&a.account, run), &tool, args)
                            .await?
                    }
                    _ => Step::No(mcp_changes::read_only(&name, &tool)),
                };
                match step {
                    Step::Go(ask) => {
                        let (srv2, ask2) = (srv.clone(), ask.clone());
                        let now = blocking(move || {
                            srv2.with_store(|s| mcp_changes::secret_for(s, &ask2))
                        })
                        .await?;
                        let now: Value = serde_json::from_str(&now).unwrap_or_default();
                        token = now["access_token"].as_str().map(str::to_string);
                        yes = Some(ask);
                    }
                    Step::No(why) => {
                        if let Some(c) = called {
                            c.note(&srv, 0, Some(why.chars().take(300).collect()))
                                .await?;
                        }
                        return Ok(Json(mcp_changes::told(&parsed["id"], &why)).into_response());
                    }
                    Step::Wait => {
                        return Err(ApiError(
                            StatusCode::CONFLICT,
                            "still waiting for a person".into(),
                        ))
                    }
                }
            }
        }
    }
    let started = std::time::Instant::now();
    let client = http(&srv, &url)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("the MCP server: {e}")))?;
    let send = |token: Option<String>| {
        let mut r = client
            .post(&url)
            .header(
                "content-type",
                h.get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json"),
            )
            .header(
                "accept",
                h.get("accept")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json, text/event-stream"),
            )
            .body(body.clone());
        for k in ["mcp-session-id", "mcp-protocol-version", "last-event-id"] {
            if let Some(v) = h.get(k).and_then(|v| v.to_str().ok()) {
                r = r.header(k, v);
            }
        }
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        r.send()
    };
    let mut resp = match send(token.clone()).await {
        Ok(r) => r,
        Err(e) if yes.is_some() && !e.is_connect() => {
            return lost(&srv, called, started, &parsed["id"], &e.to_string()).await
        }
        Err(e) => {
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                format!("the MCP server: {e}"),
            ))
        }
    };
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(t) = refresh(&srv, &id).await? {
            resp = send(Some(t))
                .await
                .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("the MCP server: {e}")))?;
        }
    }
    let code = resp.status();
    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let session = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut ctype = ctype;
    let mut bytes = match crate::outbound::read_capped(resp, MAX_ANSWER).await {
        Ok(b) => b,
        Err(e) if yes.is_some() => {
            return lost(&srv, called, started, &parsed["id"], &e.to_string()).await
        }
        Err(e) => {
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                format!("the MCP server: {e}"),
            ))
        }
    };
    if let Some(ask) = yes {
        // Its own approval comes first: nothing has run, so the yes given
        // here still counts for the same call after that.
        let answers = messages(&ctype, &bytes);
        let first = answers.iter().find_map(mcp_changes::owner_first);
        if first.is_some() || answers.iter().any(mcp_changes::says_nothing_ran) {
            let srv2 = srv.clone();
            blocking(move || srv2.with_store(|s| mcp_changes::give_back(s, &ask))).await?;
        }
        if let Some(t) = first {
            ctype = "application/json".into();
            bytes = mcp_changes::told(&parsed["id"], &t).to_string().into();
        }
    }
    if code == reqwest::StatusCode::UNAUTHORIZED {
        let (srv2, id2) = (srv.clone(), id.clone());
        let _ = blocking(move || {
            srv2.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_mcp SET status = 'needs sign-in' WHERE id = ?1",
                    [&id2],
                )?;
                Ok(())
            })
        })
        .await;
    }
    if let Some(c) = called {
        let err = if code.is_success() {
            answer_error(&ctype, &bytes)
        } else {
            Some(format!("HTTP {}", code.as_u16()))
        };
        c.note(&srv, started.elapsed().as_millis() as i64, err)
            .await?;
    }
    let mut out = (
        StatusCode::from_u16(code.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
        bytes,
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        out.headers_mut().insert("content-type", v);
    }
    if let Some(sid) = session.and_then(|v| HeaderValue::from_str(&v).ok()) {
        out.headers_mut().insert("mcp-session-id", sid);
    }
    Ok(out)
}

/// A change someone said yes to was sent, and the answer never came.
async fn lost(
    srv: &Shared,
    called: Option<Called>,
    started: std::time::Instant,
    id: &Value,
    why: &str,
) -> Result<Response, ApiError> {
    let tool = called.as_ref().map(|c| c.tool.clone()).unwrap_or_default();
    if let Some(c) = called {
        let err = format!("no answer: {why}").chars().take(300).collect();
        c.note(srv, started.elapsed().as_millis() as i64, Some(err))
            .await?;
    }
    Ok(Json(mcp_changes::told(id, &mcp_changes::unknown(&tool))).into_response())
}

/// The tool calls of a run, or of a server (space admins).
pub fn calls(
    s: &Store,
    account: &str,
    run: Option<&str>,
    mcp: Option<&str>,
    limit: i64,
) -> Result<Value> {
    let space = match (run, mcp) {
        (Some(r), _) => s
            .conn()
            .query_row("SELECT space FROM runs WHERE id = ?1", [r], |x| x.get(0))
            .optional()?
            .context("no such run")?,
        (None, Some(m)) => space_of(s, m)?,
        _ => bail!("invalid: give run or mcp"),
    };
    ensure!(
        s.role(&space, account)?.is_some() || db::is_admin(s, account)?,
        "forbidden: not in that space"
    );
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT c.id, c.mcp, m.name, c.account, c.run, c.agent, c.tool, c.ok, c.ms, c.error, c.at
             FROM srv_mcp_calls c LEFT JOIN srv_mcp m ON m.id = c.mcp
             WHERE (?1 IS NULL OR c.run = ?1) AND (?2 IS NULL OR c.mcp = ?2)
             ORDER BY c.at DESC LIMIT ?3",
        )?
        .query_map(params![run, mcp, limit.clamp(1, 500)], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "mcp": r.get::<_, String>(1)?,
                "server": r.get::<_, Option<String>>(2)?, "account": r.get::<_, String>(3)?,
                "run": r.get::<_, Option<String>>(4)?, "agent": r.get::<_, Option<String>>(5)?,
                "tool": r.get::<_, String>(6)?, "ok": r.get::<_, bool>(7)?,
                "ms": r.get::<_, i64>(8)?, "error": r.get::<_, Option<String>>(9)?,
                "at": r.get::<_, i64>(10)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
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

async fn finish(srv: &Shared, q: OAuthQ) -> Result<String> {
    if let Some(e) = q.error {
        bail!("{e}");
    }
    let state = q.state.context("no state")?;
    let code = q.code.context("no code")?;
    let id = state.split('.').next().unwrap_or("").to_string();
    let (srv2, id2) = (srv.clone(), id.clone());
    let (name, oauth, secret): (String, String, String) = blocking(move || {
        srv2.with_store(|s| {
            s.conn()
                .query_row(
                    "SELECT name, oauth, secret FROM srv_mcp WHERE id = ?1",
                    [&id2],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .context("that MCP server was removed")
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    let o: Value = serde_json::from_str(&oauth)?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    let expected = sec["state"].as_str().unwrap_or("");
    ensure!(
        !expected.is_empty()
            && bool::from(subtle::ConstantTimeEq::ct_eq(
                expected.as_bytes(),
                state.as_bytes()
            ))
            && sec["state_until"].as_i64().unwrap_or(0) > now_ms(),
        "that sign-in link expired; start again"
    );
    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("redirect_uri", redirect(srv)?),
        (
            "client_id",
            sec["client_id"].as_str().unwrap_or("").to_string(),
        ),
        (
            "code_verifier",
            sec["verifier"].as_str().unwrap_or("").to_string(),
        ),
        ("resource", o["resource"].as_str().unwrap_or("").to_string()),
    ];
    if let Some(cs) = sec["client_secret"].as_str() {
        form.push(("client_secret", cs.to_string()));
    }
    let token_url = o["token"].as_str().context("no token endpoint")?;
    let r = http(srv, token_url)
        .await?
        .post(token_url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&form))
        .send()
        .await?;
    ensure!(
        r.status().is_success(),
        "the server answered {}",
        r.status()
    );
    let v: Value = document(r).await?;
    sec["access_token"] = json!(v["access_token"].as_str().context("no access token")?);
    if let Some(rt) = v["refresh_token"].as_str() {
        sec["refresh_token"] = json!(rt);
    }
    if let Some(e) = v["expires_in"].as_i64() {
        sec["expires_at"] = json!(now_ms() + e * 1000);
    }
    let srv2 = srv.clone();
    blocking(move || {
        srv2.with_store(|s| signin_code::wait(s, "srv_mcp", &id, sec, Value::Null, &name))
    })
    .await
    .map_err(|e| anyhow!(e.1))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
}

#[derive(Deserialize)]
struct GrantB {
    account: String,
    #[serde(default = "yes")]
    on: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct CallsQ {
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    mcp: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(add(&srv, &a.account, b).await?))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn sign_in_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<Code>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let code = body.and_then(|b| b.0.code);
    if code.is_none() {
        learn_sign_in(&srv, &id, &a.account).await?;
    }
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let space = space_of(s, &id)?;
                ensure!(
                    can_manage(s, &space, &a.account)?,
                    "forbidden: space admins sign in to MCP servers"
                );
                let Some(code) = &code else {
                    return Ok(json!({"sign_in": sign_in_link(&s2, s, &id, &a.account)?}));
                };
                let (sec, _) = signin_code::take(s, "srv_mcp", &id, &a.account, code)?;
                s.conn().execute(
                    "UPDATE srv_mcp SET secret = ?2, status = 'connected', signed_by = ?3, marks_at = NULL WHERE id = ?1",
                    params![id, sec.to_string(), a.account],
                )?;
                // It now acts as whoever signed in: what someone else said
                // yes to isn't theirs.
                mcp_changes::drop_asks(s, &id)?;
                db::audit(s, &a.account, "mcp_signed_in", &id)?;
                Ok(json!({"status": "connected"}))
            })
        })
        .await?,
    ))
}

async fn grant_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<GrantB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| grant(s, &a.account, &id, &b.account, b.on))).await?,
    ))
}

async fn remove_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| remove(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn calls_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<CallsQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                calls(
                    s,
                    &a.account,
                    q.run.as_deref(),
                    q.mcp.as_deref(),
                    q.limit.unwrap_or(100),
                )
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/mcp", get(list_route).post(add_route))
        .route("/v1/mcp/oauth", get(oauth_back))
        .route("/v1/mcp/calls", get(calls_route))
        .route(
            "/v1/mcp/{id}",
            axum::routing::delete(remove_route).put(mcp_changes::set_route),
        )
        .route("/v1/mcp-asks/{id}", post(mcp_changes::answer_route))
        .route("/v1/mcp/{id}/sign_in", post(sign_in_route))
        .route("/v1/mcp/{id}/grants", put(grant_route))
        .route("/v1/mcp/{id}/rpc", post(rpc))
}
