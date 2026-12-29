// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integrations: how another app (a mail client, a monitor, a script)
//! writes into Blastfurnace without a device key of its own.
//!
//! - **Integration tokens** (`bfit_…`, feature `integrations`): a person
//!   makes one for an app, for one or more spaces and some scopes (`post`,
//!   `comment`, `task`, `upload`, `read`, `events`). The server makes the token a
//!   device of that person's account, named after the integration, and
//!   signs its events, like a connector's. The token is shown once and kept
//!   as a SHA-256 hash.
//! - **REST writes** (feature `rest.writes`): `POST /v1/spaces/{id}/posts`,
//!   `/v1/posts/{id}/comments`, `/v1/posts/{id}/tasks` and
//!   `/v1/spaces/{id}/tasks`, for an integration token or a connector's
//!   access token. Each is a client action run by the token's device, so
//!   it becomes a signed event checked like any other (membership, roles,
//!   the prompt firewall, attached files).
//! - **Space hooks** (feature `space_hooks`; Dash0's alerts are in
//!   `hook_dash0`): a space admin makes a URL
//!   with a secret; an outside system posts JSON to it, signed with
//!   HMAC-SHA256 over a timestamp and the body. The hook posts as the admin
//!   who made it, through a device named after the hook, with a
//!   `space_hook` card that marks the text as from outside.
//!
//! The signed-event API stays the canonical way to write; this is a
//! convenience layer on top of it.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_client::capability::Cap;
use blastfurnace_client::{Client, Session};
use blastfurnace_engine::Store;
use blastfurnace_proto::{links, new_id, now_ms, DeviceKey};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_integrations(
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    hash TEXT UNIQUE,
    secret TEXT,
    account TEXT NOT NULL,
    name TEXT NOT NULL,
    spaces TEXT NOT NULL,
    scopes TEXT NOT NULL,
    device TEXT NOT NULL,
    library_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    last_used INTEGER,
    revoked_at INTEGER,
    revoked_by TEXT
);
CREATE INDEX IF NOT EXISTS srv_integrations_account ON srv_integrations(account);
CREATE TABLE IF NOT EXISTS srv_hook_seen(
    hook TEXT NOT NULL,
    sig TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(hook, sig)
);
CREATE TABLE IF NOT EXISTS srv_idempotent(
    writer TEXT NOT NULL,
    key TEXT NOT NULL,
    body TEXT NOT NULL,
    answer TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY(writer, key)
);
CREATE TABLE IF NOT EXISTS srv_integration_policy(
    space TEXT PRIMARY KEY,
    who TEXT NOT NULL
);
"#;

/// The token prefix, so a leaked one is easy to recognise and scan for.
pub const TOKEN_PREFIX: &str = "bfit_";

/// What an integration token may be given.
pub const SCOPES: &[&str] = &[
    "comment", "events", "mail", "post", "read", "sms", "task", "upload",
];

/// What a space hook makes.
pub const HOOK_KINDS: &[&str] = &["card", "comment", "dash0", "frontierstack", "post"];

/// How far a hook delivery's timestamp may be from the server's clock.
const HOOK_WINDOW_SECS: i64 = 300;

/// The largest hook delivery.
const HOOK_MAX_BODY: usize = 256 * 1024;

const MAX_SPACES: usize = 50;
const MAX_FILES: usize = 20;

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

// MARK: link schemes

/// The app schemes card links may use on this server (the admin's
/// `link_schemes` setting), besides http and https.
pub fn link_schemes(s: &Store) -> Vec<String> {
    match crate::admin::saved(s)
        .get("link_schemes")
        .and_then(Value::as_str)
    {
        Some(t) => parse_schemes(t).unwrap_or_default(),
        None => links::DEFAULT_LINK_SCHEMES
            .iter()
            .map(|s| s.to_string())
            .collect(),
    }
}

/// A comma-separated list of app schemes, each checked.
pub fn parse_schemes(t: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for part in t.split([',', ' ']) {
        let p = part.trim().trim_end_matches(':').to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        links::check_app_scheme(&p).map_err(|e| anyhow!("invalid: {e}"))?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    ensure!(out.len() <= 50, "invalid: at most 50 link schemes");
    Ok(out)
}

// MARK: devices and their clients

fn cache() -> &'static Mutex<HashMap<String, Arc<Client>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Client>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

pub(crate) fn library_dir(srv: &crate::Server, id: &str) -> std::path::PathBuf {
    match &srv.config.data_dir {
        Some(d) => d.join("integrations").join(id),
        None => std::env::temp_dir()
            .join(format!(
                "blastfurnace-integrations-{}",
                srv.bot.key.public().id()
            ))
            .join(id),
    }
}

/// Makes a device of `account` for integration `id`, with its own library
/// and client; answers the device and the library key.
pub(crate) fn new_device(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    device_name: &str,
    id: &str,
) -> Result<(String, String)> {
    let key = DeviceKey::generate();
    let device = db::register_device(s, account, &key.public().to_b64(), device_name)?;
    let mut lib = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut lib);
    let a = s.account(account)?.context("no such account")?;
    let sess = Session {
        server: crate::connect::self_url(srv),
        token: crate::sessions::issue_internal(s, account, &device)?,
        account: account.into(),
        handle: a.handle,
        name: a.name,
        device: device.clone(),
        admin: false,
    };
    let c = Client::open(&library_dir(srv, id), &lib)?;
    c.set_server_side();
    c.adopt(&sess, &key)?;
    cache()
        .lock()
        .map_err(|_| anyhow!("lock"))?
        .insert(id.to_string(), Arc::new(c));
    Ok((device, hex::encode(lib)))
}

/// The integration's client, opened (and its session renewed) when needed.
fn client_of(srv: &crate::Server, s: &Store, row: &Row) -> Result<Arc<Client>> {
    server_client(srv, s, &row.id, &row.account, &row.device, &row.library_key)
}

/// The client of a device the server signs for (an integration's, a
/// hook's or an app's), opened and its session renewed when needed.
pub(crate) fn server_client(
    srv: &crate::Server,
    s: &Store,
    id: &str,
    account: &str,
    device: &str,
    library_key: &str,
) -> Result<Arc<Client>> {
    if let Some(c) = cache().lock().map_err(|_| anyhow!("lock"))?.get(id) {
        return Ok(c.clone());
    }
    let lib: [u8; 32] = hex::decode(library_key)?
        .try_into()
        .map_err(|_| anyhow!("bad library key"))?;
    let c = Client::open(&library_dir(srv, id), &lib)?;
    c.set_server_side();
    let mut sess = c
        .session()?
        .context("the integration lost its session; make a new one")?;
    sess.token = crate::sessions::issue_internal(s, account, device)?;
    sess.server = crate::connect::self_url(srv);
    c.adopt_session(&sess)?;
    let c = Arc::new(c);
    cache()
        .lock()
        .map_err(|_| anyhow!("lock"))?
        .insert(id.to_string(), c.clone());
    Ok(c)
}

pub(crate) fn forget_client(id: &str) {
    if let Ok(mut c) = cache().lock() {
        if let Some(c) = c.remove(id) {
            // Its blocking HTTP client can't be dropped on the async runtime.
            std::thread::spawn(move || drop(c));
        }
    }
}

/// A device the server signs for (a connector's, an integration's or a
/// hook's), as opposed to one a person holds the key of.
pub fn is_server_device(s: &Store, device: &str) -> Result<bool> {
    let n: i64 = s.conn().query_row(
        "SELECT (SELECT count(*) FROM srv_integrations WHERE device = ?1)
              + (SELECT count(*) FROM srv_connectors WHERE device = ?1)
              + (SELECT count(*) FROM srv_apps WHERE device = ?1)",
        [device],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Adds `via: {kind, name}` to the directory's devices the server signs
/// for, so apps can show "via Butter" on what they wrote.
pub fn mark_via(s: &Store, devices: &mut Value) -> Result<()> {
    let Some(list) = devices.as_array_mut() else {
        return Ok(());
    };
    let via = via_devices(s)?;
    for d in list.iter_mut() {
        if let Some(v) = d["id"].as_str().and_then(|id| via.get(id)) {
            d["via"] = v.clone();
        }
    }
    Ok(())
}

/// Keeps the store's `via` marks (what the engine's reads use to mark
/// posts and comments) in step with the server's own records; writes only
/// when they changed.
pub fn sync_via(s: &Store) -> Result<()> {
    let list: Vec<Value> = via_devices(s)?
        .into_iter()
        .map(|(id, via)| json!({"id": id, "via": via}))
        .collect();
    s.set_device_via(&list)
}

/// Whether the server signs for this device (a connector, an integration,
/// a space hook or an app), so no person sits at it.
pub(crate) fn is_via(s: &Store, device: &str) -> Result<bool> {
    Ok(via_devices(s)?.contains_key(device))
}

/// `{kind, name}` of the app the server signs for on this device, if any.
pub(crate) fn via_of(s: &Store, device: &str) -> Result<Option<Value>> {
    Ok(via_devices(s)?.remove(device))
}

/// Device id to `{kind, name}` for every device the server signs for.
fn via_devices(s: &Store) -> Result<HashMap<String, Value>> {
    let mut via: HashMap<String, Value> = HashMap::new();
    let mut q = s
        .conn()
        .prepare("SELECT device, kind, name FROM srv_integrations")?;
    for r in q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (d, k, n) = r?;
        let kind = if k == "hook" {
            "space_hook"
        } else {
            "integration"
        };
        via.insert(d, json!({"kind": kind, "name": n}));
    }
    let mut q = s.conn().prepare(
        "SELECT c.device, o.name FROM srv_connectors c JOIN srv_oauth_clients o ON o.id = c.client",
    )?;
    for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (d, n) = r?;
        via.insert(d, json!({"kind": "connector", "name": n}));
    }
    crate::apps::add_via(s, &mut via)?;
    Ok(via)
}

// MARK: records

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) id: String,
    kind: String,
    secret: Option<String>,
    pub(crate) account: String,
    pub(crate) name: String,
    pub(crate) spaces: Vec<String>,
    scopes: Vec<String>,
    pub(crate) device: String,
    library_key: String,
    created_at: i64,
    expires_at: Option<i64>,
    last_used: Option<i64>,
    revoked_at: Option<i64>,
}

const COLS: &str = "id, kind, secret, account, name, spaces, scopes, device, library_key, created_at, expires_at, last_used, revoked_at";

fn row_of(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let list = |i: usize| -> rusqlite::Result<Vec<String>> {
        Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_default())
    };
    Ok(Row {
        id: r.get(0)?,
        kind: r.get(1)?,
        secret: r.get(2)?,
        account: r.get(3)?,
        name: r.get(4)?,
        spaces: list(5)?,
        scopes: list(6)?,
        device: r.get(7)?,
        library_key: r.get(8)?,
        created_at: r.get(9)?,
        expires_at: r.get(10)?,
        last_used: r.get(11)?,
        revoked_at: r.get(12)?,
    })
}

pub(crate) fn get_row(s: &Store, id: &str) -> Result<Option<Row>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_integrations WHERE id = ?1"),
            [id],
            row_of,
        )
        .optional()?)
}

fn rows(s: &Store, filter: &str, arg: &str) -> Result<Vec<Row>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_integrations {filter} ORDER BY created_at"
    ))?;
    let r = if arg.is_empty() {
        q.query_map([], row_of)?.collect::<Result<Vec<_>, _>>()?
    } else {
        q.query_map([arg], row_of)?.collect::<Result<Vec<_>, _>>()?
    };
    Ok(r)
}

fn hook_url(srv: &crate::Server, id: &str) -> String {
    format!(
        "{}/v1/space-hooks/{id}",
        srv.config.public_url.trim_end_matches('/')
    )
}

fn row_json(srv: &crate::Server, s: &Store, r: &Row) -> Result<Value> {
    let handle = s.account(&r.account)?.map(|a| a.handle);
    let mut v = json!({
        "id": r.id, "name": r.name, "account": r.account, "handle": handle,
        "device": r.device, "created_at": r.created_at, "last_used": r.last_used,
        "revoked": r.revoked_at.is_some(), "revoked_at": r.revoked_at,
    });
    if r.kind == "hook" {
        v["kind"] = json!("space_hook");
        v["space"] = json!(r.spaces.first());
        v["hook_kind"] = json!(r.scopes.first());
        v["url"] = json!(hook_url(srv, &r.id));
    } else {
        v["kind"] = json!("token");
        v["spaces"] = json!(r.spaces);
        v["scopes"] = json!(r.scopes);
        v["subscriptions"] = json!(crate::integration_events::of_token(s, &r.id)?);
        v["expires_at"] = json!(r.expires_at);
        v["expired"] = json!(r.expires_at.is_some_and(|e| e <= now_ms()));
        if let Some(e) = r.expires_at {
            let soon = crate::sessions::expiry_json(now_ms(), r.created_at, e);
            v["expires_soon"] = soon["expires_soon"].clone();
            v["rotate_by"] = soon["rotate_by"].clone();
        }
    }
    Ok(v)
}

fn clean_name(name: &str) -> Result<String> {
    let n: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect::<String>()
        .trim()
        .chars()
        .take(60)
        .collect();
    ensure!(!n.is_empty(), "invalid: give it a name, such as Butter");
    Ok(n)
}

fn is_space_admin(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(matches!(
        s.role(space, account)?.as_deref(),
        Some("admin" | "owner")
    ))
}

/// Who may make integration tokens for a space: `members` (the default)
/// or `admins`.
pub fn policy(s: &Store, space: &str) -> Result<String> {
    Ok(s.conn()
        .query_row(
            "SELECT who FROM srv_integration_policy WHERE space = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "members".into()))
}

pub fn set_policy(s: &Store, actor: &str, space: &str, who: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins set who may make integration tokens"
    );
    ensure!(
        matches!(who, "members" | "admins"),
        "invalid: who is members or admins"
    );
    s.conn().execute(
        "INSERT INTO srv_integration_policy(space, who) VALUES (?1, ?2) ON CONFLICT(space) DO UPDATE SET who = excluded.who",
        params![space, who],
    )?;
    db::audit(s, actor, "integration_policy", &format!("{space} {who}"))?;
    Ok(json!({"space": space, "who": who}))
}

fn list_of(v: &Value, what: &str) -> Result<Vec<String>> {
    let items: Vec<String> = match v {
        Value::Null => vec![],
        Value::String(t) => t
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|t| t.trim().to_string())
                    .with_context(|| format!("invalid: {what} are strings"))
            })
            .collect::<Result<_>>()?,
        _ => bail!("invalid: {what} is a list"),
    };
    let mut out: Vec<String> = vec![];
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    Ok(out)
}

/// `integration_token_create {name, spaces, scopes, expires?}`: answers the
/// token once, with its record.
pub fn create_token(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    device: &str,
    req: &Value,
) -> Result<Value> {
    ensure!(
        !is_server_device(s, device)?,
        "forbidden: only a person, in an app, makes integration tokens"
    );
    let name = clean_name(req["name"].as_str().unwrap_or(""))?;
    let spaces = list_of(&req["spaces"], "spaces")?;
    ensure!(
        !spaces.is_empty() && spaces.len() <= MAX_SPACES,
        "invalid: give 1 to {MAX_SPACES} spaces"
    );
    for sp in &spaces {
        let role = s
            .role(sp, account)?
            .with_context(|| format!("forbidden: you aren't in {sp}"))?;
        ensure!(
            role != "guest",
            "forbidden: guests can't make integration tokens for {sp}"
        );
        if policy(s, sp)? == "admins" {
            ensure!(
                matches!(role.as_str(), "admin" | "owner"),
                "forbidden: in {sp} only space admins make integration tokens"
            );
        }
    }
    let mut scopes = list_of(&req["scopes"], "scopes")?;
    ensure!(
        !scopes.is_empty(),
        "invalid: give scopes, from {}",
        SCOPES.join(", ")
    );
    for sc in &scopes {
        ensure!(
            SCOPES.contains(&sc.as_str()),
            "invalid: no scope {sc}; scopes are {}",
            SCOPES.join(", ")
        );
    }
    scopes.sort();
    // Texts cost the server's provider account: only server admins.
    if scopes.iter().any(|s| s == "sms") {
        ensure!(
            db::is_admin(s, account)?,
            "forbidden: only a server admin makes a token with the sms scope"
        );
    }
    // Every token ends: when asked, or after the automation lifetime,
    // never past the server's maximum (`sessions`).
    let asked = match &req["expires"] {
        Value::Null => None,
        v => Some(v.as_i64().context("invalid: expires is ms since 1970")?),
    };
    let expires = Some(crate::sessions::automation_expiry(
        &crate::sessions::policy(),
        now_ms(),
        asked,
    )?);
    let id = new_id("it");
    let token = format!("{TOKEN_PREFIX}{}", db::random_token());
    let (dev, lib) = new_device(srv, s, account, &format!("{name} (integration)"), &id)?;
    s.conn().execute(
        "INSERT INTO srv_integrations(id, kind, hash, account, name, spaces, scopes, device, library_key, created_at, expires_at)
         VALUES (?1, 'token', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![id, sha(&token), account, name, json!(spaces).to_string(), json!(scopes).to_string(), dev, lib, now_ms(), expires],
    )?;
    db::audit(
        s,
        account,
        "integration_token_created",
        &format!(
            "{id} {name} spaces {} scopes {} device {dev}",
            spaces.join(","),
            scopes.join(",")
        ),
    )?;
    let row = get_row(s, &id)?.context("lost the token")?;
    Ok(json!({"token": token, "integration": row_json(srv, s, &row)?}))
}

/// A new token in place of integration token `id`, for the automation
/// lifetime; the old one keeps working for the overlap. `actor`: who asks
/// (its maker, a space admin of a space it names, a server admin), or
/// None when the token rotates itself.
pub fn rotate_token_at(
    srv: &crate::Server,
    s: &Store,
    actor: Option<(&str, bool)>,
    id: &str,
    now: i64,
) -> Result<Value> {
    let r = get_row(s, id)?
        .filter(|r| r.kind == "token")
        .context("not found: no such integration token")?;
    if let Some((actor, server_admin)) = actor {
        let allowed = server_admin
            || r.account == actor
            || r.spaces
                .iter()
                .any(|sp| is_space_admin(s, sp, actor).unwrap_or(false));
        ensure!(allowed, "not found: no such integration token");
    }
    ensure!(
        usable(s, &r)?,
        "invalid: that token was revoked or has ended; make a new one"
    );
    let p = crate::sessions::policy();
    let token = format!("{TOKEN_PREFIX}{}", db::random_token());
    let until = crate::sessions::automation_expiry(&p, now, None)?;
    let old_until = (now + p.overlap).min(r.expires_at.unwrap_or(i64::MAX));
    s.conn().execute(
        "UPDATE srv_integrations SET prev_hash = hash, prev_until = ?2, hash = ?3, expires_at = ?4, created_at = ?5
         WHERE id = ?1",
        params![id, old_until, sha(&token), until, now],
    )?;
    db::audit(
        s,
        actor.map_or(r.account.as_str(), |a| a.0),
        "integration_token_rotated",
        &format!("{id} {}", r.name),
    )?;
    let row = get_row(s, id)?.context("lost the token")?;
    Ok(json!({"token": token, "integration": row_json(srv, s, &row)?, "old_ends_at": old_until}))
}

/// `integration_tokens`: yours, and those naming spaces you're an admin of.
pub fn list_mine(srv: &crate::Server, s: &Store, account: &str) -> Result<Value> {
    let mut out = vec![];
    for r in rows(s, "WHERE kind = 'token'", "")? {
        let mine = r.account == account;
        let admin_of = r
            .spaces
            .iter()
            .any(|sp| is_space_admin(s, sp, account).unwrap_or(false));
        if mine || admin_of {
            let mut v = row_json(srv, s, &r)?;
            v["mine"] = json!(mine);
            out.push(v);
        }
    }
    Ok(json!({"integrations": out}))
}

/// Every token and hook on the server (server admins).
pub fn list_all(srv: &crate::Server, s: &Store) -> Result<Value> {
    let out = rows(s, "", "")?
        .iter()
        .map(|r| row_json(srv, s, r))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"integrations": out}))
}

/// Revokes a token (or deletes a hook): its maker, a space admin of a space
/// it names, or a server admin. Its device is signed out at once.
pub fn revoke(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    id: &str,
    server_admin: bool,
) -> Result<Value> {
    let r = get_row(s, id)?.context("not found: no such integration")?;
    let allowed = server_admin
        || r.account == actor
        || r.spaces
            .iter()
            .any(|sp| is_space_admin(s, sp, actor).unwrap_or(false));
    ensure!(allowed, "not found: no such integration");
    if s.device(&r.device)?.is_some_and(|d| !d.revoked) {
        db::revoke_device(s, &r.account, &r.device)?;
    }
    forget_client(&r.id);
    let _ = std::fs::remove_dir_all(library_dir(srv, &r.id));
    crate::integration_events::forget(s, &r.id)?;
    if r.kind == "hook" {
        s.conn()
            .execute("DELETE FROM srv_integrations WHERE id = ?1", [id])?;
        s.conn()
            .execute("DELETE FROM srv_hook_seen WHERE hook = ?1", [id])?;
        s.conn()
            .execute("DELETE FROM srv_hook_issues WHERE hook = ?1", [id])?;
        db::audit(s, actor, "space_hook_deleted", &format!("{id} {}", r.name))?;
    } else {
        s.conn().execute(
            "UPDATE srv_integrations SET revoked_at = COALESCE(revoked_at, ?2), revoked_by = COALESCE(revoked_by, ?3), hash = NULL WHERE id = ?1",
            params![id, now_ms(), actor],
        )?;
        db::audit(
            s,
            actor,
            "integration_token_revoked",
            &format!("{id} {}", r.name),
        )?;
    }
    Ok(json!({"ok": true, "id": id}))
}

// MARK: space hooks

/// `space_hook_create {space, name, kind}` (space admins): the URL and its
/// secret, shown once.
pub fn create_hook(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    device: &str,
    req: &Value,
) -> Result<Value> {
    ensure!(
        !is_server_device(s, device)?,
        "forbidden: only a person, in an app, makes space hooks"
    );
    let space = req["space"]
        .as_str()
        .context("invalid: space is required")?;
    ensure!(
        is_space_admin(s, space, account)?,
        "forbidden: space admins make space hooks"
    );
    let name = clean_name(req["name"].as_str().unwrap_or(""))?;
    let kind = req["kind"].as_str().unwrap_or("post");
    ensure!(
        HOOK_KINDS.contains(&kind),
        "invalid: kind is post, comment, card, dash0 or frontierstack"
    );
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_integrations WHERE kind = 'hook' AND spaces = ?1",
        [json!([space]).to_string()],
        |r| r.get(0),
    )?;
    ensure!(n < 50, "slow down: a space has at most 50 hooks");
    let id = new_id("sh");
    let secret = db::random_token();
    let (dev, lib) = new_device(srv, s, account, &format!("{name} (space hook)"), &id)?;
    s.conn().execute(
        "INSERT INTO srv_integrations(id, kind, secret, account, name, spaces, scopes, device, library_key, created_at)
         VALUES (?1, 'hook', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, secret, account, name, json!([space]).to_string(), json!([kind]).to_string(), dev, lib, now_ms()],
    )?;
    db::audit(
        s,
        account,
        "space_hook_created",
        &format!("{id} {name} {kind} in {space} device {dev}"),
    )?;
    let row = get_row(s, &id)?.context("lost the hook")?;
    Ok(json!({"hook": row_json(srv, s, &row)?, "secret": secret}))
}

/// `space_hooks {space}` (space admins), without their secrets.
pub fn list_hooks(srv: &crate::Server, s: &Store, account: &str, space: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, account)?,
        "forbidden: space admins see a space's hooks"
    );
    let out = rows(
        s,
        "WHERE kind = 'hook' AND spaces = ?1",
        &json!([space]).to_string(),
    )?
    .iter()
    .map(|r| row_json(srv, s, r))
    .collect::<Result<Vec<_>>>()?;
    Ok(json!({"hooks": out}))
}

/// Tokens and hooks that name a space (its admins).
pub fn list_space(srv: &crate::Server, s: &Store, account: &str, space: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, account)?,
        "forbidden: space admins see a space's integrations"
    );
    let out = rows(s, "", "")?
        .iter()
        .filter(|r| r.spaces.iter().any(|x| x == space))
        .map(|r| row_json(srv, s, r))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"space": space, "who": policy(s, space)?, "integrations": out}))
}

// MARK: who is writing

/// A token the server signs for: an integration token, a connector's
/// access token, or a space hook.
pub(crate) struct Writer {
    pub id: String,
    pub kind: &'static str,
    pub account: String,
    pub name: String,
    /// `None`: any space the account is in (a connector for all spaces).
    pub spaces: Option<Vec<String>>,
    pub scopes: Vec<String>,
    pub client: Held,
}

/// A client held by a request. The last one out of the cache (after a
/// revoke) is dropped on its own thread: its blocking HTTP client can't be
/// dropped on the async runtime.
pub(crate) struct Held(Option<Arc<Client>>);

impl Held {
    fn new(c: Arc<Client>) -> Self {
        Held(Some(c))
    }

    pub(crate) fn get(&self) -> Arc<Client> {
        self.0.clone().expect("held client")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            if Arc::strong_count(&c) == 1 {
                std::thread::spawn(move || drop(c));
            }
        }
    }
}

impl Writer {
    pub(crate) fn need(&self, scope: &str) -> Result<()> {
        ensure!(
            self.scopes.iter().any(|s| s == scope),
            "forbidden: this {} token hasn't the {scope} scope",
            self.kind
        );
        Ok(())
    }

    pub(crate) fn space_ok(&self, space: &str) -> Result<()> {
        if let Some(list) = &self.spaces {
            ensure!(
                list.iter().any(|s| s == space),
                "forbidden: this {} token isn't for that space",
                self.kind
            );
        }
        Ok(())
    }
}

/// Live rows only: not revoked, not expired, device not signed out.
pub(crate) fn usable(s: &Store, r: &Row) -> Result<bool> {
    if r.revoked_at.is_some() || r.expires_at.is_some_and(|e| e <= now_ms()) {
        return Ok(false);
    }
    Ok(s.device(&r.device)?.is_some_and(|d| !d.revoked))
}

/// The integration a token names at `now`: its own, or the one it
/// replaced during the overlap. The caller checks it's [`usable`].
fn token_id_at(s: &Store, tok: &str, now: i64) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT id FROM srv_integrations WHERE kind = 'token'
               AND (hash = ?1 OR (prev_hash = ?1 AND prev_until > ?2))",
            params![sha(tok), now],
            |r| r.get(0),
        )
        .optional()?)
}

fn find_writer(srv: &crate::Server, s: &Store, tok: &str) -> Result<Option<Writer>> {
    if tok.starts_with(TOKEN_PREFIX) {
        let id = token_id_at(s, tok, now_ms())?;
        let Some(r) = id.map(|id| get_row(s, &id)).transpose()?.flatten() else {
            return Ok(None);
        };
        if !usable(s, &r)? || crate::areas::limited(s, &r.account)? {
            return Ok(None);
        }
        s.conn().execute(
            "UPDATE srv_integrations SET last_used = ?2 WHERE id = ?1",
            params![r.id, now_ms()],
        )?;
        let client = client_of(srv, s, &r)?;
        return Ok(Some(Writer {
            id: r.id,
            kind: "integration",
            account: r.account,
            name: r.name,
            spaces: Some(r.spaces),
            scopes: r.scopes,
            client: Held::new(client),
        }));
    }
    Ok(crate::connect::by_access_token(srv, s, tok)?.map(
        |(id, account, _device, client, access)| Writer {
            id,
            kind: "connector",
            account,
            name: "connector".into(),
            scopes: SCOPES
                .iter()
                .filter(|sc| !matches!(**sc, "sms" | crate::integration_events::SCOPE))
                .filter(|sc| **sc != "task" || access.grants.allow(Cap::ModifyTasks))
                .filter(|sc| {
                    **sc != crate::mail_asks::SCOPE || access.grants.allow(Cap::ActOutside)
                })
                .map(|s| s.to_string())
                .collect(),
            spaces: access.space.map(|sp| vec![sp]),
            client: Held::new(client),
        },
    ))
}

use crate::bearer;

pub(crate) async fn writer(srv: &Shared, h: &HeaderMap) -> Result<Writer, ApiError> {
    let tok = bearer(h).ok_or_else(|| {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "unauthorized: send an integration token (bfit_…) or a connector's access token".into(),
        )
    })?;
    let s2 = srv.clone();
    let found = blocking(move || s2.with_store(|s| find_writer(&s2, s, &tok))).await?;
    found.ok_or_else(|| {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "unauthorized: that token was revoked, has expired or isn't an integration or connector token; apps sign events instead (POST /v1/events)".into(),
        )
    })
}

/// The account an upload is for: a person's session, an integration token
/// with the `upload` scope, or a connector's access token.
pub(crate) async fn upload_account(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let tok = bearer(h).unwrap_or_default();
    if tok.starts_with(crate::apps::APP_TOKEN_PREFIX) {
        return crate::apps::upload_account(srv, &tok).await;
    }
    if tok.starts_with(TOKEN_PREFIX) {
        let w = writer(srv, h).await?;
        w.need("upload")?;
        return Ok(w.account);
    }
    match auth(srv, h).await {
        Ok(a) => Ok(a.account),
        Err(e) if e.0 == StatusCode::UNAUTHORIZED && !tok.is_empty() => {
            let s2 = srv.clone();
            let found =
                blocking(move || s2.with_store(|s| crate::connect::by_access_token(&s2, s, &tok)))
                    .await?;
            found
                .map(|(_, account, _, client, _)| {
                    drop(Held::new(client));
                    account
                })
                .ok_or(e)
        }
        Err(e) => Err(e),
    }
}

/// Integration tokens reach only the routes made for them.
pub async fn tokens_only_where_allowed(req: Request, next: Next) -> Response {
    let is_token = crate::bearer(req.headers()).is_some_and(|t| t.starts_with(TOKEN_PREFIX));
    if is_token && !token_path(req.uri().path()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "forbidden: integration tokens reach the upload, REST write, read, event and SMS send routes only"})),
        )
            .into_response();
    }
    next.run(req).await
}

fn token_path(path: &str) -> bool {
    let p: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    matches!(
        p.as_slice(),
        ["", "v1", "integration"]
            | ["", "v1", "integration", "rotate" | "mail"]
            | ["", "v1", "integration", "mail", _]
            | ["", "v1", "integration", "events" | "subscriptions"]
            | ["", "v1", "integration", "subscriptions", _]
            | ["", "v1", "files", "uploads", ..]
            | ["", "v1", "spaces", _, "posts" | "tasks"]
            | ["", "v1", "posts", _]
            | ["", "v1", "posts", _, "comments" | "tasks"]
            | ["", "v1", "tasks", _, "status"]
            | ["", "v1", "channels", "sms", "messages"]
    )
}

/// One write by an integration token, within its budget
/// (`integration_writes_per_minute`, [`crate::quotas`]).
pub(crate) fn rate_ok(srv: &Shared, id: &str) -> Result<()> {
    let cap = srv.with_store(|s| crate::quotas::limit(s, "integration_writes_per_minute", id))?;
    static R: OnceLock<Mutex<HashMap<String, (Instant, u32)>>> = OnceLock::new();
    let mut m = R
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| anyhow!("lock"))?;
    let now = Instant::now();
    m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(60));
    let e = m.entry(id.to_string()).or_insert((now, 0));
    e.1 += 1;
    ensure!(
        cap <= 0 || e.1 as i64 <= cap,
        "slow down: quota: at most {cap} writes a minute for one token"
    );
    Ok(())
}

// MARK: writing

/// Only files this account uploaded and hasn't attached anywhere yet, by
/// id: a token can't copy a file from another space into its own.
fn new_files(s: &Store, account: &str, v: &Value) -> Result<Vec<String>> {
    let ids: Vec<String> = match v {
        Value::Null => return Ok(vec![]),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .or_else(|| x["id"].as_str())
                    .or_else(|| x["file"]["id"].as_str())
                    .map(str::to_string)
                    .context("invalid: files are f_ ids from an upload")
            })
            .collect::<Result<_>>()?,
        Value::String(t) => vec![t.clone()],
        _ => bail!("invalid: files are f_ ids from an upload"),
    };
    ensure!(ids.len() <= MAX_FILES, "invalid: at most {MAX_FILES} files");
    for id in &ids {
        let up: Option<String> = s
            .conn()
            .query_row(
                "SELECT uploader FROM srv_att_files WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            up.as_deref() == Some(account) && !s.file_ever_attached(id)?,
            "invalid: {id} isn't a file this token uploaded (POST /v1/files/uploads) and hasn't attached yet"
        );
    }
    Ok(ids)
}

fn space_of_post(s: &Store, post: &str) -> Result<String> {
    s.conn()
        .query_row(
            "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| r.get(0),
        )
        .optional()?
        .context("not found: no such post")
}

/// Runs a client action as the writer's device: catches up, acts, sends.
pub(crate) async fn run(client: Arc<Client>, req: Value) -> Result<Value, ApiError> {
    blocking(move || {
        let _ = client.call(&json!({"action": "sync"}));
        let out = client.call(&req);
        let _ = client.call(&json!({"action": "sync"}));
        out
    })
    .await
}

pub(crate) fn link(post: &str) -> String {
    format!("blastfurnace://post/{post}")
}

/// Fields copied from a REST body into a client action, when present.
fn copy(from: &Value, to: &mut Value, keys: &[&str]) {
    for k in keys {
        if let Some(v) = from.get(*k).filter(|v| !v.is_null()) {
            to[*k] = v.clone();
        }
    }
}

/// How long an `Idempotency-Key` is remembered.
const IDEMPOTENT_SECS: i64 = 24 * 3600;

/// The `Idempotency-Key` a write carries, if any.
fn idempotency_key(h: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(v) = h.get("idempotency-key") else {
        return Ok(None);
    };
    let k = v.to_str().unwrap_or("").trim();
    if k.is_empty() || k.len() > 255 || !k.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: Idempotency-Key is 1 to 255 visible ASCII characters".into(),
        ));
    }
    Ok(Some(k.to_string()))
}

/// Runs a write once for each `Idempotency-Key`: the same key again within
/// a day answers what the first one did, with `replayed: true`. A key sent
/// with a different body is refused (422), and one whose first request is
/// still running answers 409. Without a key the write just runs.
/// A key whose first request left no answer this long ago (the server
/// stopped half way) may be used again.
const IDEMPOTENT_PENDING_SECS: i64 = 120;

async fn once<F, Fut>(srv: &Shared, writer: &str, h: &HeaderMap, b: &Value, f: F) -> ApiResult
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ApiResult> + Send + 'static,
{
    let Some(key) = idempotency_key(h)? else {
        return f().await;
    };
    let body = sha(&b.to_string());
    let (s2, w2, k2, b2) = (srv.clone(), writer.to_string(), key.clone(), body.clone());
    let before: Option<(String, Option<String>)> = blocking(move || {
        s2.with_store(|s| {
            let now = now_ms() / 1000;
            s.conn().execute(
                "DELETE FROM srv_idempotent WHERE at < ?1 OR (answer IS NULL AND at < ?2)",
                [now - IDEMPOTENT_SECS, now - IDEMPOTENT_PENDING_SECS],
            )?;
            let had = s
                .conn()
                .query_row(
                    "SELECT body, answer FROM srv_idempotent WHERE writer = ?1 AND key = ?2",
                    params![w2, k2],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if had.is_none() {
                s.conn().execute(
                    "INSERT INTO srv_idempotent(writer, key, body, at) VALUES (?1, ?2, ?3, ?4)",
                    params![w2, k2, b2, now],
                )?;
            }
            Ok(had)
        })
    })
    .await?;
    if let Some((was, answer)) = before {
        if was != body {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid: that Idempotency-Key was used with a different request".into(),
            ));
        }
        let Some(a) = answer else {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "busy: the first request with this Idempotency-Key is still running; try again in a moment".into(),
            ));
        };
        let mut v: Value = serde_json::from_str(&a).unwrap_or_default();
        v["replayed"] = json!(true);
        return Ok(Json(v));
    }
    // The write and its record run on their own: a caller that hangs up
    // half way still leaves the answer for its retry.
    let (s2, w2) = (srv.clone(), writer.to_string());
    let work = f();
    let task = tokio::spawn(async move {
        let out = work.await;
        let answer = out.as_ref().ok().map(|Json(v)| v.to_string());
        let _ = blocking(move || {
            s2.with_store(|s| {
                match answer {
                    Some(a) => s.conn().execute(
                        "UPDATE srv_idempotent SET answer = ?3 WHERE writer = ?1 AND key = ?2",
                        params![w2, key, a],
                    )?,
                    // A refusal isn't remembered: the same key may try again.
                    None => s.conn().execute(
                        "DELETE FROM srv_idempotent WHERE writer = ?1 AND key = ?2",
                        params![w2, key],
                    )?,
                };
                Ok(())
            })
        })
        .await;
        out
    });
    task.await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the request stopped half way; send it again with the same Idempotency-Key".into(),
        )
    })?
}

async fn rest_post(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("post")?;
    w.space_ok(&space)?;
    let id = w.id.clone();
    once(&srv.clone(), &id, &h.clone(), &b.clone(), || {
        rest_post_now(srv, w, space, b)
    })
    .await
}

async fn rest_post_now(srv: Shared, w: Writer, space: String, b: Value) -> ApiResult {
    rate_ok(&srv, &w.id)?;
    let (acct, files) = (w.account.clone(), b["files"].clone());
    let s2 = srv.clone();
    let files = blocking(move || s2.with_store(|s| new_files(s, &acct, &files))).await?;
    // A post may be just files: it is then named after the first.
    if files.is_empty() {
        ensure_str(&b, "title")?;
    }
    let mut req = json!({"action": "post", "space": space});
    copy(&b, &mut req, &["title", "body", "type", "card", "no_bump"]);
    if !files.is_empty() {
        req["files"] = json!(files);
    }
    let mut out = run(w.client.get(), req).await?;
    if let Some(p) = out["post"].as_str() {
        out["link"] = json!(link(p));
    }
    out["via"] = json!(w.name);
    Ok(Json(out))
}

fn ensure_str(b: &Value, k: &str) -> Result<(), ApiError> {
    if b[k].as_str().is_some_and(|t| !t.trim().is_empty()) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("invalid: {k} is required"),
        ))
    }
}

async fn rest_comment(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("comment")?;
    let id = w.id.clone();
    once(&srv.clone(), &id, &h.clone(), &b.clone(), || {
        rest_comment_now(srv, w, post, b)
    })
    .await
}

async fn rest_comment_now(srv: Shared, w: Writer, post: String, b: Value) -> ApiResult {
    let (acct, files, p2) = (w.account.clone(), b["files"].clone(), post.clone());
    let s2 = srv.clone();
    let (space, files) = blocking(move || {
        s2.with_store(|s| Ok((space_of_post(s, &p2)?, new_files(s, &acct, &files)?)))
    })
    .await?;
    w.space_ok(&space)?;
    rate_ok(&srv, &w.id)?;
    ensure_str(&b, "body")?;
    let mut req = json!({"action": "comment", "post": post});
    copy(&b, &mut req, &["body", "parent", "card"]);
    if !files.is_empty() {
        req["files"] = json!(files);
    }
    let mut out = run(w.client.get(), req).await?;
    out["post"] = json!(post);
    out["link"] = json!(link(&post));
    out["via"] = json!(w.name);
    Ok(Json(out))
}

const TASK_KEYS: &[&str] = &[
    "title",
    "comment",
    "owner",
    "due",
    "status",
    "priority",
    "labels",
    "start",
    "milestone",
    "depends_on",
];

async fn rest_task(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("task")?;
    let (s2, p2) = (srv.clone(), post.clone());
    let space = blocking(move || s2.with_store(|s| space_of_post(s, &p2))).await?;
    w.space_ok(&space)?;
    rate_ok(&srv, &w.id)?;
    ensure_str(&b, "title")?;
    let mut req = json!({"action": "task", "post": post});
    copy(&b, &mut req, TASK_KEYS);
    let mut out = run(w.client.get(), req).await?;
    out["post"] = json!(post);
    out["link"] = json!(link(&post));
    out["via"] = json!(w.name);
    Ok(Json(out))
}

/// A task with no post of its own yet: the task gets a request post.
async fn rest_space_task(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("task")?;
    w.space_ok(&space)?;
    rate_ok(&srv, &w.id)?;
    ensure_str(&b, "title")?;
    let mut req = json!({"action": "task", "space": space});
    copy(&b, &mut req, TASK_KEYS);
    copy(&b, &mut req, &["body"]);
    if let Some(o) = req.as_object_mut() {
        o.remove("comment");
    }
    let mut out = run(w.client.get(), req).await?;
    if let Some(p) = out["post"].as_str() {
        out["link"] = json!(link(p));
    }
    out["via"] = json!(w.name);
    Ok(Json(out))
}

/// `POST /v1/tasks/{id}/status {status}`: moves a task on, or closes it.
async fn rest_task_status(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(task): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("task")?;
    ensure_str(&b, "status")?;
    let (s2, t2) = (srv.clone(), task.clone());
    let (space, post): (String, String) = blocking(move || {
        s2.with_store(|s| {
            s.conn()
                .query_row("SELECT space, post FROM tasks WHERE id = ?1", [&t2], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?
                .context("not found: no such task")
        })
    })
    .await?;
    w.space_ok(&space)?;
    rate_ok(&srv, &w.id)?;
    let req = json!({"action": "task_status", "task": task, "status": b["status"]});
    let mut out = run(w.client.get(), req).await?;
    out["task"] = json!(task);
    out["post"] = json!(post);
    out["link"] = json!(link(&post));
    out["via"] = json!(w.name);
    Ok(Json(out))
}

async fn rest_read_post(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need("read")?;
    let (s2, p2) = (srv.clone(), post.clone());
    let space = blocking(move || s2.with_store(|s| space_of_post(s, &p2))).await?;
    w.space_ok(&space)?;
    Ok(Json(
        run(w.client.get(), json!({"action": "tree", "post": post})).await?,
    ))
}

/// `GET /v1/integration`: what this token is and where it may write.
async fn whoami(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let w = writer(&srv, &h).await?;
    let s2 = srv.clone();
    let (acct, spaces, id) = (w.account.clone(), w.spaces.clone(), w.id.clone());
    let out = blocking(move || {
        s2.with_store(|s| {
            let a = s.account(&acct)?.context("no such account")?;
            let ids: Vec<String> = match spaces {
                Some(l) => l,
                None => s
                    .conn()
                    .prepare("SELECT space FROM members WHERE account = ?1")?
                    .query_map([&acct], |r| r.get(0))?
                    .collect::<Result<_, _>>()?,
            };
            let mut list = vec![];
            for sp in ids {
                let name: Option<String> = s
                    .conn()
                    .query_row("SELECT name FROM spaces WHERE id = ?1", [&sp], |r| r.get(0))
                    .optional()?;
                let role = s.role(&sp, &acct)?;
                list.push(json!({"id": sp, "name": name, "role": role, "member": role.is_some()}));
            }
            let expires = get_row(s, &id)?.and_then(|r| r.expires_at);
            Ok(json!({"account": acct, "handle": a.handle, "name": a.name, "spaces": list, "expires_at": expires}))
        })
    })
    .await?;
    let mut out = out;
    out["id"] = json!(w.id);
    out["kind"] = json!(w.kind);
    out["integration"] = json!(w.name);
    out["scopes"] = json!(w.scopes);
    Ok(Json(out))
}

// MARK: hook deliveries

#[derive(Deserialize)]
struct HookField {
    label: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct HookLink {
    #[serde(default)]
    label: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookBody {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default, rename = "type")]
    post_type: Option<String>,
    #[serde(default)]
    fields: Vec<HookField>,
    #[serde(default)]
    links: Vec<HookLink>,
    #[serde(default)]
    due: Option<i64>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    thread: Option<String>,
}

/// The card a hook's delivery carries: a `Source` field naming the hook
/// (so agents read the text as from outside), the fields given, and the
/// links as fields. Never any buttons; links only of allowed schemes.
fn hook_card(hook: &str, title: &str, b: &HookBody, schemes: &[String]) -> Result<Value> {
    let mut fields = vec![json!({"label": "Source", "value": hook})];
    for f in &b.fields {
        if links::link_scheme(&f.value).is_some() {
            links::check_strict(f.value.trim(), schemes).map_err(|e| anyhow!("invalid: {e}"))?;
        }
        fields.push(json!({"label": f.label, "value": f.value}));
    }
    for l in &b.links {
        links::check_strict(l.url.trim(), schemes).map_err(|e| anyhow!("invalid: {e}"))?;
        let label = if l.label.trim().is_empty() {
            "Link"
        } else {
            l.label.as_str()
        };
        fields.push(json!({"label": label, "value": l.url.trim()}));
    }
    ensure!(
        fields.len() <= 20,
        "invalid: at most 19 fields and links together"
    );
    let title: String = title.chars().take(200).collect();
    let card = json!({"kind": "space_hook", "title": title, "fields": fields});
    check_card(&card)?;
    Ok(card)
}

pub(crate) fn check_card(card: &Value) -> Result<()> {
    let c: blastfurnace_proto::Card =
        serde_json::from_value(card.clone()).map_err(|e| anyhow!("invalid: card: {e}"))?;
    c.validate().map_err(|e| anyhow!("invalid: {e}"))
}

/// The client a hook writes with.
pub(crate) async fn held(srv: &Shared, row: Row) -> Result<Held, ApiError> {
    let s2 = srv.clone();
    Ok(Held::new(
        blocking(move || s2.with_store(|s| client_of(&s2, s, &row))).await?,
    ))
}

/// Checks a delivery's signature and time, and that it wasn't taken before.
/// `id` names the hook, for the deliveries it took.
pub(crate) fn signed_once(
    s: &Store,
    id: &str,
    secret: &str,
    ts: &str,
    sig: &str,
    body: &[u8],
) -> Result<std::result::Result<(), ApiError>> {
    use hmac::{Hmac, Mac};
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    m.update(ts.as_bytes());
    m.update(b".");
    m.update(body);
    let given = hex::decode(sig.trim().trim_start_matches("sha256=")).unwrap_or_default();
    if m.verify_slice(&given).is_err() {
        return Ok(Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "unauthorized: bad signature (HMAC-SHA256 of timestamp + \".\" + body, hex, in X-Blastfurnace-Signature)".into(),
        )));
    }
    let t: i64 = ts.trim().parse().unwrap_or(0);
    let now = now_ms() / 1000;
    if (now - t).abs() > HOOK_WINDOW_SECS {
        return Ok(Err(ApiError(
            StatusCode::UNAUTHORIZED,
            format!("unauthorized: X-Blastfurnace-Timestamp is more than {HOOK_WINDOW_SECS} seconds from the server's clock"),
        )));
    }
    s.conn().execute(
        "DELETE FROM srv_hook_seen WHERE at < ?1",
        [now - 2 * HOOK_WINDOW_SECS],
    )?;
    // Keyed on the signature's bytes, not its text: the same signature in
    // capitals, or without `sha256=`, is the same delivery.
    let fresh = s.conn().execute(
        "INSERT OR IGNORE INTO srv_hook_seen(hook, sig, at) VALUES (?1, ?2, ?3)",
        params![id, sha(&hex::encode(&given)), now],
    )?;
    if fresh == 0 {
        return Ok(Err(ApiError(
            StatusCode::CONFLICT,
            "replayed: that delivery was taken already".into(),
        )));
    }
    Ok(Ok(()))
}

fn verify_hook(
    s: &Store,
    id: &str,
    ts: &str,
    sig: &str,
    bearer: &str,
    body: &[u8],
) -> Result<std::result::Result<Row, ApiError>> {
    let Some(r) = get_row(s, id)?.filter(|r| r.kind == "hook") else {
        return Ok(Err(ApiError(StatusCode::NOT_FOUND, "not found".into())));
    };
    let secret = r.secret.clone().unwrap_or_default();
    if r.scopes
        .iter()
        .any(|k| k == "dash0" || k == "frontierstack")
    {
        // These can't sign, only send a header it was given. Digests are
        // compared, so how long that takes says nothing about the secret.
        if bearer.is_empty() || sha(bearer) != sha(&secret) {
            return Ok(Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "unauthorized: this hook wants its secret as Authorization: Bearer <secret>".into(),
            )));
        }
    } else if let Err(e) = signed_once(s, id, &secret, ts, sig, body)? {
        return Ok(Err(e));
    }
    if !usable(s, &r)? {
        return Ok(Err(ApiError(StatusCode::NOT_FOUND, "not found".into())));
    }
    let space = r.spaces.first().cloned().unwrap_or_default();
    if !is_space_admin(s, &space, &r.account)? {
        return Ok(Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: the hook's maker is no longer an admin of its space; a space admin makes a new hook".into(),
        )));
    }
    s.conn().execute(
        "UPDATE srv_integrations SET last_used = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )?;
    Ok(Ok(r))
}

async fn deliver(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    if body.len() > HOOK_MAX_BODY {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too big: a delivery is at most 256 KiB".into(),
        ));
    }
    let hv = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let (ts, sig) = (
        hv("x-blastfurnace-timestamp"),
        hv("x-blastfurnace-signature"),
    );
    if !crate::tools_down::up(&srv) {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            blastfurnace_engine::TOOLS_DOWN_REFUSAL.into(),
        ));
    }
    let bearer = hv("authorization");
    let bearer = bearer
        .split_once(' ')
        .filter(|(k, _)| k.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim().to_string())
        .unwrap_or_default();
    let (s2, id2, b2) = (srv.clone(), id.clone(), body.clone());
    let checked = blocking(move || {
        s2.with_store(|s| {
            Ok((
                verify_hook(s, &id2, &ts, &sig, &bearer, &b2)?,
                link_schemes(s),
            ))
        })
    })
    .await?;
    let (row, schemes) = match checked {
        (Ok(r), sc) => (r, sc),
        (Err(e), _) => {
            if e.0 == StatusCode::UNAUTHORIZED && !srv.rate_ok("space-hook", &addr, &h) {
                return Err(ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    "slow down: too many bad deliveries".into(),
                ));
            }
            return Err(e);
        }
    };
    rate_ok(&srv, &row.id)?;
    let raw: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: JSON: {e}")))?;
    if row.scopes.iter().any(|k| k == "dash0") {
        return Ok(Json(crate::hook_dash0::take(&srv, row, raw).await?));
    }
    if row.scopes.iter().any(|k| k == "frontierstack") {
        return Ok(Json(crate::hook_frontierstack::take(&srv, row, raw).await?));
    }
    if raw.get("actions").is_some() || raw.get("card").is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: a hook sends title, body, fields, links, due, owner and thread; it can't add buttons or a card of its own".into(),
        ));
    }
    let b: HookBody = serde_json::from_value(raw)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?;
    let kind = row.scopes.first().cloned().unwrap_or_else(|| "post".into());
    let space = row.spaces.first().cloned().unwrap_or_default();
    let title = b.title.clone().unwrap_or_default().trim().to_string();
    let text = b.body.clone().unwrap_or_default();
    let card = hook_card(
        &row.name,
        if title.is_empty() { &row.name } else { &title },
        &b,
        &schemes,
    )?;
    let client = held(&srv, row).await?;
    let mut out = json!({});
    let post = match kind.as_str() {
        "comment" => {
            let thread = b.thread.clone().ok_or_else(|| {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid: a comment hook needs thread (a post id in its space)".into(),
                )
            })?;
            let (s2, t2) = (srv.clone(), thread.clone());
            let sp = blocking(move || s2.with_store(|s| space_of_post(s, &t2))).await?;
            if sp != space {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    "forbidden: that thread is in another space".into(),
                ));
            }
            let body = match (title.is_empty(), text.trim().is_empty()) {
                (_, false) if !title.is_empty() => format!("**{title}**\n\n{text}"),
                (_, false) => text.clone(),
                (false, true) => title.clone(),
                (true, true) => {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "invalid: send a title or body".into(),
                    ))
                }
            };
            let r = run(
                client.get(),
                json!({"action": "comment", "post": thread, "body": body, "card": card}),
            )
            .await?;
            out["comment"] = r["comment"].clone();
            out["event"] = r["event"].clone();
            thread
        }
        _ => {
            if title.is_empty() {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid: title is required".into(),
                ));
            }
            let mut req = json!({"action": "post", "space": space, "title": title, "body": text, "card": card});
            if let Some(t) = &b.post_type {
                req["type"] = json!(t);
            }
            let r = run(client.get(), req).await?;
            out["event"] = r["event"].clone();
            r["post"].as_str().unwrap_or_default().to_string()
        }
    };
    if b.due.is_some() || b.owner.is_some() {
        let task_title = if title.is_empty() {
            text.lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect()
        } else {
            title.clone()
        };
        let mut req = json!({"action": "task", "post": post, "title": task_title});
        if let Some(d) = b.due {
            req["due"] = json!(d);
        }
        if let Some(o) = &b.owner {
            req["owner"] = json!(o);
        }
        if let Some(c) = out["comment"].as_str() {
            req["comment"] = json!(c);
        }
        let r = run(client.get(), req).await?;
        out["task"] = r["task"].clone();
    }
    out["post"] = json!(post);
    out["link"] = json!(link(&post));
    Ok(Json(out))
}

// MARK: management routes

async fn person(srv: &Shared, h: &HeaderMap) -> Result<crate::Authed, ApiError> {
    let a = auth(srv, h).await?;
    if a.device == "admin-key" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: admin keys reach /v1/admin/ only".into(),
        ));
    }
    Ok(a)
}

async fn mine_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| list_mine(&s2, s, &a.account))).await?,
    ))
}

async fn create_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| create_token(&s2, s, &a.account, &a.device, &b)))
            .await?,
    ))
}

/// `POST /v1/integrations/{id}/rotate`.
async fn rotate_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let admin = db::is_admin(s, &a.account)?;
                rotate_token_at(&s2, s, Some((&a.account, admin)), &id, now_ms())
            })
        })
        .await?,
    ))
}

/// `POST /v1/integration/rotate`: a token renews itself before it ends.
async fn self_rotate_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let tok = crate::bearer(&h)
        .filter(|t| t.starts_with(TOKEN_PREFIX))
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "unauthorized: give an integration token".into(),
            )
        })?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let now = now_ms();
                let id: String = s
                    .conn()
                    .query_row(
                        "SELECT id FROM srv_integrations WHERE kind = 'token' AND hash = ?1",
                        [sha(&tok)],
                        |r| r.get(0),
                    )
                    .optional()?
                    .context("unauthorized: that token was revoked, rotated or has ended")?;
                rotate_token_at(&s2, s, None, &id, now)
            })
        })
        .await?,
    ))
}

async fn revoke_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| revoke(&s2, s, &a.account, &id, false))).await?,
    ))
}

async fn admin_account(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = auth(srv, h).await?;
    let (s2, acct) = (srv.clone(), a.account.clone());
    if !blocking(move || s2.with_store(|s| db::is_admin(s, &acct))).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

async fn admin_list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin_account(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| list_all(&s2, s))).await?,
    ))
}

async fn admin_revoke_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let actor = admin_account(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| revoke(&s2, s, &actor, &id, true))).await?,
    ))
}

#[derive(Deserialize)]
struct SpaceQ {
    #[serde(default)]
    space: String,
}

async fn hooks_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| list_hooks(&s2, s, &a.account, &q.space))).await?,
    ))
}

async fn hook_create_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| create_hook(&s2, s, &a.account, &a.device, &b))).await?,
    ))
}

async fn hook_delete_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let r = get_row(s, &id)?.filter(|r| r.kind == "hook");
                ensure!(r.is_some(), "not found: no such hook");
                revoke(&s2, s, &a.account, &id, false)
            })
        })
        .await?,
    ))
}

async fn space_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| list_space(&s2, s, &a.account, &space))).await?,
    ))
}

async fn policy_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| set_policy(s, &a.account, &space, b["who"].as_str().unwrap_or("")))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/integration", get(whoami))
        .route("/v1/integrations", get(mine_route).post(create_route))
        .route("/v1/integrations/{id}", axum::routing::delete(revoke_route))
        .route("/v1/integrations/{id}/rotate", post(rotate_route))
        .route("/v1/integration/rotate", post(self_rotate_route))
        .route("/v1/admin/integrations", get(admin_list_route))
        .route(
            "/v1/admin/integrations/{id}",
            axum::routing::delete(admin_revoke_route),
        )
        .route("/v1/space-hooks", get(hooks_route).post(hook_create_route))
        .route(
            "/v1/space-hooks/{id}",
            post(deliver).delete(hook_delete_route),
        )
        .route(
            "/v1/spaces/{id}/integrations",
            get(space_route).put(policy_route),
        )
        .route("/v1/spaces/{id}/posts", post(rest_post))
        .route("/v1/spaces/{id}/tasks", post(rest_space_task))
        .route("/v1/posts/{id}", get(rest_read_post))
        .route("/v1/posts/{id}/comments", post(rest_comment))
        .route("/v1/posts/{id}/tasks", post(rest_task))
        .route("/v1/tasks/{id}/status", post(rest_task_status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_paths() {
        assert!(token_path("/v1/files/uploads"));
        assert!(token_path("/v1/files/uploads/fu_1/finish"));
        assert!(token_path("/v1/spaces/s_1/posts"));
        assert!(token_path("/v1/posts/p_1/comments"));
        assert!(token_path("/v1/integration"));
        assert!(token_path("/v1/integration/events"));
        assert!(token_path("/v1/integration/subscriptions/is_1"));
        assert!(token_path("/v1/tasks/t_1/status"));
        assert!(!token_path("/v1/tasks/t_1"));
        assert!(token_path("/v1/channels/sms/messages"));
        assert!(!token_path("/v1/channels/prefs"));
        assert!(!token_path("/v1/integrations"));
        assert!(!token_path("/v1/space-hooks"));
        assert!(!token_path("/v1/events"));
        assert!(!token_path("/v1/spaces/s_1/integrations"));
        assert!(!token_path("/mcp"));
        assert!(!token_path("/v1/daily-reports"));
        assert!(!token_path("/v1/daily-reports/draft"));
        assert!(token_path("/v1/integration/mail"));
        assert!(token_path("/v1/integration/mail/ma_1"));
        assert!(!token_path("/v1/mail/asks"));
        assert!(!token_path("/v1/mail/asks/ma_1/withdraw"));
        assert!(!token_path("/v1/secrets"));
        assert!(!token_path("/v1/secrets/sr_1/answer"));
        assert!(!token_path("/v1/secrets/sr_1/take"));
        assert!(!token_path("/v1/admin/integrations"));
    }

    #[test]
    fn schemes() {
        assert_eq!(
            parse_schemes("butter, Zoommtg:, mailto").unwrap(),
            vec!["butter", "zoommtg", "mailto"]
        );
        assert!(parse_schemes("javascript").is_err());
        assert!(parse_schemes("").unwrap().is_empty());
    }
}
