// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bot apps with their own slash commands (features `apps`,
//! `apps.commands`, `apps.queue`).
//!
//! A product launches inside a community the way bots launch in Slack or
//! Discord: no app of its own at first, just a bot people talk to.
//!
//! - **Apps.** A person (or a team: the admins of a space) registers an
//!   app from a manifest ([`blastfurnace_proto::apps::Manifest`]). The
//!   server makes it a bot account (`agent`) with a device it signs for,
//!   like an integration's, marked `via: {kind: "app", name}`. The app gets
//!   an app token (`bfapp_…`, shown once) and a signing secret.
//! - **Installs.** A space admin installs the app into a space with some
//!   scopes (`commands` always; `post`, `read`): their own client signs the
//!   bot's `member_set` (role `agent`), then the server records the
//!   install. Every install, uninstall and scope change is in the audit
//!   log.
//! - **Invocations.** Someone runs `/imagine a red kiln`: the server
//!   checks the options against the manifest, the cooldown, the person's
//!   quota and credits, records the invocation and has the app's device
//!   post a placeholder ("Queued: 3rd in line"). The app gets it by a
//!   signed webhook or by polling (no public address needed), with an
//!   interaction token good for 15 minutes, and answers over REST: edits
//!   that stream text into the placeholder, a final answer with files and
//!   buttons, follow-ups, and "ephemeral" answers, which go to a direct
//!   message with the person (a space's log is shared by all its members,
//!   so nothing in it can be private to one of them).
//! - **Buttons.** An app's buttons run the `app_action` card action: a
//!   press goes back to the app as a new interaction carrying the button's
//!   `custom_id`, only for cards the app's own bot signed.
//! - **The queue.** Each app works on `concurrency` invocations at once;
//!   the rest wait, fairly: round robin between people, first come first
//!   served for each. Quotas per hour and day (per space if the install
//!   says), cancel by the invoker, and a credits ledger behind a
//!   [`Billing`] interface for paid commands later.

use crate::{auth, blocking, community, db, integrations, ApiError, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use blastfurnace_client::capability::Cap;
use blastfurnace_client::Client;
use blastfurnace_engine::Store;
use blastfurnace_proto::apps::{self, Command, Manifest};
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_apps(
    id TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    owner TEXT NOT NULL,
    team TEXT,
    account TEXT NOT NULL,
    device TEXT NOT NULL,
    library_key TEXT NOT NULL,
    token_hash TEXT UNIQUE,
    secret TEXT NOT NULL,
    manifest TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    listed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS srv_app_installs(
    app TEXT NOT NULL,
    space TEXT NOT NULL,
    scopes TEXT NOT NULL,
    quota TEXT,
    installed_by TEXT NOT NULL,
    installed_at INTEGER NOT NULL,
    PRIMARY KEY(app, space)
);
CREATE TABLE IF NOT EXISTS srv_app_invocations(
    id TEXT PRIMARY KEY,
    app TEXT NOT NULL,
    kind TEXT NOT NULL,
    command TEXT NOT NULL,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    post TEXT,
    parent TEXT,
    options TEXT NOT NULL,
    custom_id TEXT,
    source TEXT,
    token_hash TEXT UNIQUE,
    state TEXT NOT NULL,
    status_text TEXT,
    ph_post TEXT,
    ph_comment TEXT,
    cost INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    dispatched_at INTEGER,
    finished_at INTEGER,
    expires_at INTEGER,
    cancel_sent INTEGER NOT NULL DEFAULT 0,
    last_edit_at INTEGER NOT NULL DEFAULT 0,
    edits INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE INDEX IF NOT EXISTS srv_app_inv_queue ON srv_app_invocations(app, state, created_at);
CREATE INDEX IF NOT EXISTS srv_app_inv_who ON srv_app_invocations(account, app, created_at);
CREATE TABLE IF NOT EXISTS srv_app_rr(
    app TEXT NOT NULL,
    account TEXT NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY(app, account)
);
CREATE TABLE IF NOT EXISTS srv_app_credits(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account TEXT NOT NULL,
    app TEXT NOT NULL,
    delta INTEGER NOT NULL,
    reason TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_app_credits_who ON srv_app_credits(account, app);
CREATE TABLE IF NOT EXISTS srv_app_dms(
    app TEXT NOT NULL,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    PRIMARY KEY(app, account)
);
"#;

/// App tokens start with this, so a leaked one is easy to spot.
pub const APP_TOKEN_PREFIX: &str = "bfapp_";
/// Interaction tokens: one invocation, 15 minutes.
pub const INTERACTION_PREFIX: &str = "bfin_";
/// How long an app has to answer an invocation.
const INTERACTION_MS: i64 = 15 * 60_000;
/// Streaming edits closer together than this are held and written with
/// the next edit (or the final one).
const EDIT_GAP_MS: i64 = 250;
/// The most edits of one placeholder.
const MAX_EDITS: i64 = 300;
/// Invocations a person may start a minute, across apps.
const INVOKES_PER_MINUTE: u32 = 20;
/// Most buttons on an app's card.
const MAX_BUTTONS: usize = 5;
/// Webhook timestamps more than this far off are stale (for the app's check).
pub const WEBHOOK_WINDOW_SECS: i64 = 300;

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

// MARK: outbound

/// An address the server may send to: https on the internet, or a host
/// the server's admin lists in `outbound_lan_allow` (debug builds also
/// reach this machine, for tests and local development). See
/// [`crate::outbound`].
pub fn check_outbound_url(s: &Store, u: &str) -> Result<()> {
    crate::outbound::check_url(u, cfg!(debug_assertions), &crate::outbound::Lan::of(s)).map(|_| ())
}

/// POSTs `body` signed like a space hook: `X-Blastfurnace-Timestamp` and
/// `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256(secret, ts + "." + body)>`.
/// The address is checked again when it is looked up ([`crate::outbound::post`]).
pub async fn send_signed(
    url: &str,
    secret: &str,
    body: &Value,
    lan: &crate::outbound::Lan,
) -> Result<u16> {
    send_signed_as(url, secret, None, body, lan).await
}

/// [`send_signed`], also signed in with the receiver's own key
/// (`Authorization: Bearer`), for a webhook that asks for one.
async fn send_signed_as(
    url: &str,
    secret: &str,
    bearer: Option<&str>,
    body: &Value,
    lan: &crate::outbound::Lan,
) -> Result<u16> {
    let text = body.to_string();
    let ts = (now_ms() / 1000).to_string();
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    m.update(format!("{ts}.{text}").as_bytes());
    let sig = format!("sha256={}", hex::encode(m.finalize().into_bytes()));
    let mut headers = vec![
        ("content-type", "application/json".to_string()),
        ("x-blastfurnace-timestamp", ts),
        ("x-blastfurnace-signature", sig),
    ];
    if let Some(k) = bearer {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    crate::outbound::post(
        url,
        &headers,
        text.into_bytes(),
        Duration::from_secs(10),
        lan,
    )
    .await
}

// MARK: apps

#[derive(Clone)]
pub(crate) struct App {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub owner: String,
    pub team: Option<String>,
    pub account: String,
    pub device: String,
    pub library_key: String,
    pub secret: String,
    pub manifest: Manifest,
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str = "id, handle, name, owner, team, account, device, library_key, secret, manifest, state, created_at, updated_at";

fn app_of(r: &rusqlite::Row) -> rusqlite::Result<App> {
    let m: String = r.get(9)?;
    Ok(App {
        id: r.get(0)?,
        handle: r.get(1)?,
        name: r.get(2)?,
        owner: r.get(3)?,
        team: r.get(4)?,
        account: r.get(5)?,
        device: r.get(6)?,
        library_key: r.get(7)?,
        secret: r.get(8)?,
        manifest: serde_json::from_str(&m).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
        })?,
        state: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn app_where(s: &Store, filter: &str, arg: &str) -> Result<Option<App>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_apps WHERE {filter}"),
            [arg],
            app_of,
        )
        .optional()?)
}

fn get_app(s: &Store, id: &str) -> Result<App> {
    // By id or by handle.
    app_where(s, "id = ?1", id)?
        .or(app_where(s, "handle = ?1", id.trim_start_matches('@'))?)
        .context("not found: no such app")
}

/// Whether an account is an app's bot.
pub fn is_app_account(s: &Store, account: &str) -> Result<bool> {
    Ok(app_where(s, "account = ?1", account)?.is_some())
}

/// Whether `actor` manages the app whose bot is `account` (its owner, a
/// server admin, or an admin of the app's team): who may set the bot's
/// picture (feature `avatars`).
pub fn manages_bot(s: &Store, actor: &str, account: &str) -> Result<bool> {
    match app_where(s, "account = ?1", account)? {
        Some(a) => is_manager(s, &a, actor),
        None => Ok(false),
    }
}

/// Adds `via: {kind: "app", name}` for every app's device.
pub fn add_via(s: &Store, via: &mut HashMap<String, Value>) -> Result<()> {
    let mut q = s.conn().prepare("SELECT device, name FROM srv_apps")?;
    for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (d, n) = r?;
        via.insert(d, json!({"kind": "app", "name": n}));
    }
    Ok(())
}

/// Apps installed in a space, for a community bundle: manifests and
/// scopes, never tokens or secrets.
pub fn bundle_apps(s: &Store, space: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare(
        &format!("SELECT {COLS} FROM srv_apps WHERE id IN (SELECT app FROM srv_app_installs WHERE space = ?1) ORDER BY created_at"),
    )?;
    let list = q
        .query_map([space], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for a in list {
        let i = install_of(s, &a.id, space)?;
        out.push(json!({"manifest": a.manifest, "digest": a.manifest.digest(),
                        "scopes": i.as_ref().map(|i| i.scopes.clone()), "quota": i.and_then(|i| i.quota)}));
    }
    Ok(out)
}

/// An app on this server registered from the same manifest.
pub fn find_by_digest(s: &Store, digest: &str) -> Result<Option<String>> {
    let mut q = s.conn().prepare(&format!("SELECT {COLS} FROM srv_apps"))?;
    let list = q
        .query_map([], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(list
        .into_iter()
        .find(|a| a.manifest.digest() == digest)
        .map(|a| a.id))
}

fn is_manager(s: &Store, app: &App, actor: &str) -> Result<bool> {
    if app.owner == actor || db::is_admin(s, actor)? {
        return Ok(true);
    }
    if let Some(t) = &app.team {
        return Ok(matches!(
            s.role(t, actor)?.as_deref(),
            Some("admin" | "owner")
        ));
    }
    Ok(false)
}

fn app_json(s: &Store, a: &App, full: bool) -> Result<Value> {
    let mut v = json!({
        "id": a.id, "handle": a.handle, "name": a.name, "account": a.account, "device": a.device,
        "state": a.state, "description": a.manifest.description, "commands": a.manifest.commands,
        "delivery": a.manifest.delivery.mode, "digest": a.manifest.digest(),
        "created_at": a.created_at, "updated_at": a.updated_at,
    });
    if full {
        v["manifest"] = serde_json::to_value(&a.manifest)?;
        v["owner"] = json!(a.owner);
        v["team"] = json!(a.team);
        let mut q = s.conn().prepare(
            "SELECT space, scopes FROM srv_app_installs WHERE app = ?1 ORDER BY installed_at",
        )?;
        let installs = q
            .query_map([&a.id], |r| {
                Ok(json!({"space": r.get::<_, String>(0)?,
                          "scopes": serde_json::from_str::<Value>(&r.get::<_, String>(1)?).unwrap_or_default()}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v["installs"] = json!(installs);
        // Its token's end (`sessions`): rotate before it.
        let exp: Option<i64> = s
            .conn()
            .query_row(
                "SELECT token_expires_at FROM srv_apps WHERE id = ?1",
                [&a.id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(e) = exp {
            let soon = crate::sessions::expiry_json(now_ms(), a.updated_at.min(e), e);
            v["token_expires_at"] = json!(e);
            v["token_expires_soon"] = soon["expires_soon"].clone();
        }
    }
    Ok(v)
}

fn max_concurrency(srv: &crate::Server, s: &Store) -> Result<u32> {
    Ok(community::policy(srv, s)?["max_concurrency"]
        .as_u64()
        .unwrap_or(8)
        .clamp(1, apps::MAX_CONCURRENCY as u64) as u32)
}

fn check_manifest(s: &Store, m: &Manifest) -> Result<()> {
    if let Some(u) = &m.delivery.url {
        check_outbound_url(s, u)?;
    }
    if let Some(c) = &m.category {
        ensure!(
            community::CATEGORIES.contains(&c.as_str()),
            "invalid: category is one of {}",
            community::CATEGORIES.join(", ")
        );
    }
    if let Some(h) = &m.homepage {
        ensure!(
            h.starts_with("https://") && h.len() <= 500,
            "invalid: homepage is an https:// address"
        );
    }
    Ok(())
}

// MARK: the app directory

/// `app_list {app, listed}`: show an app in this server's app directory
/// (its owner; the app must be live).
pub fn set_listed(s: &Store, actor: &str, id: &str, listed: bool) -> Result<Value> {
    let a = get_app(s, id)?;
    ensure!(
        is_manager(s, &a, actor)?,
        "forbidden: the app's owner lists it"
    );
    ensure!(
        !listed || a.state == "active",
        "forbidden: the app waits for a server admin's approval"
    );
    s.conn().execute(
        "UPDATE srv_apps SET listed = ?2 WHERE id = ?1",
        params![a.id, listed],
    )?;
    db::audit(s, actor, "app_listed", &format!("{} {listed}", a.id))?;
    Ok(json!({"app": a.id, "listed": listed}))
}

/// The public app directory: listed, live apps with what they ask for,
/// filtered like the community directory (`q`, `category`, `sort`:
/// `installs` (default), `new` or `name`).
pub fn public_apps(srv: &crate::Server, s: &Store, f: &HashMap<String, String>) -> Result<Value> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_apps WHERE state = 'active' AND listed = 1 ORDER BY created_at"
    ))?;
    let list = q
        .query_map([], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for a in list {
        let installs: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_app_installs WHERE app = ?1",
            [&a.id],
            |r| r.get(0),
        )?;
        let v = json!({
            "id": a.id, "handle": a.handle, "name": a.name, "description": a.manifest.description,
            "homepage": a.manifest.homepage, "category": a.manifest.category.clone().unwrap_or_default(),
            "commands": a.manifest.commands.iter().map(|c| json!({"name": c.name, "description": c.description, "scope": c.scope, "cost": c.cost})).collect::<Vec<_>>(),
            "scopes": a.manifest.scopes, "delivery": a.manifest.delivery.mode,
            "installs": installs, "members": installs, "created_at": a.created_at,
            "digest": a.manifest.digest(), "manifest": a.manifest,
            "server": srv.config.public_url,
        });
        if crate::directory::matches(&v, f) {
            out.push(v);
        }
    }
    let sort = match f.get("sort").map(String::as_str) {
        None | Some("installs") => Some("members"),
        o => o,
    };
    crate::directory::sort(&mut out, sort);
    Ok(json!({"apps": out, "categories": community::CATEGORIES}))
}

/// `app_create {manifest, team?}`: registers an app. Answers its token and
/// webhook secret once.
pub fn create(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    device: &str,
    b: &Value,
) -> Result<Value> {
    ensure!(
        !integrations::is_server_device(s, device)?,
        "forbidden: only a person, in an app, registers bot apps"
    );
    ensure!(
        !community::is_link_guest(s, actor)? && !is_app_account(s, actor)?,
        "forbidden: this account can't register apps"
    );
    let m = Manifest::from_json(&b["manifest"])?;
    check_manifest(s, &m)?;
    let team = b["team"].as_str().map(str::to_string);
    if let Some(t) = &team {
        ensure!(
            matches!(s.role(t, actor)?.as_deref(), Some("admin" | "owner")),
            "forbidden: only the team space's admins register apps for it"
        );
    }
    let p = community::policy(srv, s)?;
    let admin = db::is_admin(s, actor)?;
    let state = match p["apps"].as_str().unwrap_or("approval") {
        _ if admin => "active",
        "open" => "active",
        "approval" => "pending",
        _ => bail!("forbidden: on this server only server admins register apps"),
    };
    if !admin {
        let n: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_apps WHERE owner = ?1",
            [actor],
            |r| r.get(0),
        )?;
        ensure!(
            n < p["apps_per_account"].as_i64().unwrap_or(5),
            "slow down: you have as many apps as this server allows each person"
        );
    }
    let handle = m.bot_handle();
    ensure!(
        blastfurnace_engine::valid_handle(&handle) && handle != db::BOT_HANDLE,
        "invalid: {handle:?} can't be a handle; give the manifest a handle"
    );
    ensure!(
        s.account_by_handle(&handle)?.is_none(),
        "invalid: the handle @{handle} is taken; give the manifest another handle"
    );
    let id = new_id("ap");
    let acc = db::create_account(s, &handle, m.name.trim(), None, false, true)?;
    let (dev, lib) =
        integrations::new_device(srv, s, &acc.id, &format!("{} (app)", m.name.trim()), &id)?;
    let token = format!("{APP_TOKEN_PREFIX}{}", db::random_token());
    let secret = db::random_token();
    let now = now_ms();
    let until = crate::sessions::automation_expiry(&crate::sessions::policy(), now, None)?;
    s.conn().execute(
        &format!("INSERT INTO srv_apps({COLS}, token_hash, token_expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13, ?14)"),
        params![id, handle, m.name.trim(), actor, team, acc.id, dev, lib, secret, serde_json::to_string(&m)?, state, now, sha(&token), until],
    )?;
    db::audit(
        s,
        actor,
        "app_created",
        &format!("{id} @{handle} {state} digest {}", m.digest()),
    )?;
    integrations::sync_via(s)?;
    let a = get_app(s, &id)?;
    Ok(json!({"app": app_json(s, &a, true)?, "token": token, "secret": secret}))
}

/// `app_update {app, manifest}`: a new manifest (same handle).
pub fn update(
    srv: &crate::Server,
    s: &Store,
    actor: Option<&str>,
    id: &str,
    b: &Value,
) -> Result<Value> {
    let a = get_app(s, id)?;
    if let Some(actor) = actor {
        ensure!(
            is_manager(s, &a, actor)?,
            "forbidden: the app's owner changes it"
        );
    }
    let m = Manifest::from_json(&b["manifest"])?;
    check_manifest(s, &m)?;
    ensure!(
        m.bot_handle() == a.handle,
        "invalid: an app's handle can't change (it is @{})",
        a.handle
    );
    let _ = srv;
    s.conn().execute(
        "UPDATE srv_apps SET manifest = ?2, name = ?3, updated_at = ?4 WHERE id = ?1",
        params![a.id, serde_json::to_string(&m)?, m.name.trim(), now_ms()],
    )?;
    db::audit(
        s,
        actor.unwrap_or(&a.account),
        "app_updated",
        &format!("{} digest {}", a.id, m.digest()),
    )?;
    integrations::sync_via(s)?;
    app_json(s, &get_app(s, &a.id)?, true)
}

pub fn rotate(s: &Store, actor: &str, id: &str) -> Result<Value> {
    let a = get_app(s, id)?;
    ensure!(
        is_manager(s, &a, actor)?,
        "forbidden: the app's owner rotates its keys"
    );
    let token = format!("{APP_TOKEN_PREFIX}{}", db::random_token());
    let secret = db::random_token();
    let now = now_ms();
    let p = crate::sessions::policy();
    let until = crate::sessions::automation_expiry(&p, now, None)?;
    // The old token keeps working for the overlap (`sessions`); the new
    // webhook secret signs from now on.
    s.conn().execute(
        "UPDATE srv_apps SET prev_token_hash = token_hash, prev_until = MIN(?5, COALESCE(token_expires_at, ?5)),
           token_hash = ?2, secret = ?3, updated_at = ?4, token_expires_at = ?6 WHERE id = ?1",
        params![a.id, sha(&token), secret, now, now + p.overlap, until],
    )?;
    db::audit(s, actor, "app_keys_rotated", &a.id)?;
    Ok(
        json!({"app": a.id, "token": token, "secret": secret, "token_expires_at": until, "old_ends_at": now + p.overlap}),
    )
}

pub fn approve(s: &Store, actor: &str, id: &str) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins approve apps"
    );
    let a = get_app(s, id)?;
    s.conn().execute(
        "UPDATE srv_apps SET state = 'active' WHERE id = ?1",
        [&a.id],
    )?;
    db::audit(s, actor, "app_approved", &a.id)?;
    app_json(s, &get_app(s, &a.id)?, true)
}

pub fn list(s: &Store, actor: &str, all: bool) -> Result<Value> {
    let admin = db::is_admin(s, actor)?;
    let mut q = s
        .conn()
        .prepare(&format!("SELECT {COLS} FROM srv_apps ORDER BY created_at"))?;
    let list = q
        .query_map([], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for a in list {
        let mine = is_manager(s, &a, actor)? && (a.owner == actor || !admin || all);
        if mine || (all && admin) {
            let mut v = app_json(s, &a, true)?;
            v["mine"] = json!(a.owner == actor);
            out.push(v);
        } else if a.state == "active" {
            out.push(app_json(s, &a, false)?);
        }
    }
    Ok(json!({"apps": out}))
}

pub fn show(s: &Store, actor: &str, id: &str) -> Result<Value> {
    let a = get_app(s, id)?;
    let full = is_manager(s, &a, actor)?;
    ensure!(full || a.state == "active", "not found: no such app");
    app_json(s, &a, full)
}

/// Deletes an app: its token stops, its device is signed out, its
/// installs go. Its bot leaves each space (done by the caller, outside the
/// store lock).
pub fn delete(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    id: &str,
) -> Result<(Vec<String>, Arc<Client>)> {
    let a = get_app(s, id)?;
    ensure!(
        is_manager(s, &a, actor)?,
        "forbidden: the app's owner deletes it"
    );
    let client = app_client(srv, s, &a)?;
    let mut q = s
        .conn()
        .prepare("SELECT space FROM srv_app_installs WHERE app = ?1")?;
    let spaces = q
        .query_map([&a.id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    s.conn()
        .execute("DELETE FROM srv_app_installs WHERE app = ?1", [&a.id])?;
    s.conn().execute(
        "UPDATE srv_apps SET state = 'deleted' WHERE id = ?1",
        [&a.id],
    )?;
    s.conn().execute(
        "UPDATE srv_app_invocations SET state = 'cancelled', finished_at = ?2 WHERE app = ?1 AND state IN ('new', 'queued', 'running')",
        params![a.id, now_ms()],
    )?;
    db::audit(s, actor, "app_deleted", &a.id)?;
    Ok((spaces, client))
}

fn app_client(srv: &crate::Server, s: &Store, a: &App) -> Result<Arc<Client>> {
    integrations::server_client(srv, s, &a.id, &a.account, &a.device, &a.library_key)
}

// MARK: installs

#[derive(Clone)]
struct Install {
    scopes: Vec<String>,
    quota: Option<apps::Quota>,
}

fn install_of(s: &Store, app: &str, space: &str) -> Result<Option<Install>> {
    Ok(s.conn()
        .query_row(
            "SELECT scopes, quota FROM srv_app_installs WHERE app = ?1 AND space = ?2",
            params![app, space],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .map(|(sc, q)| Install {
            scopes: serde_json::from_str(&sc).unwrap_or_default(),
            quota: q.and_then(|q| serde_json::from_str(&q).ok()),
        }))
}

/// The DM space between an app's bot and someone, if they have one.
fn dm_space_with(s: &Store, a: &App, space: &str) -> Result<bool> {
    let kind: Option<String> = s
        .conn()
        .query_row("SELECT kind FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(kind.as_deref() == Some("dm") && s.role(space, &a.account)?.is_some())
}

/// What the app may do in a space: an install's scopes, or `commands` in
/// a direct message with its bot.
fn scopes_in(s: &Store, a: &App, space: &str) -> Result<Option<Install>> {
    if let Some(i) = install_of(s, &a.id, space)? {
        return Ok(Some(i));
    }
    if dm_space_with(s, a, space)? {
        return Ok(Some(Install {
            scopes: vec!["commands".into()],
            quota: None,
        }));
    }
    Ok(None)
}

/// `app_install {app, space, scopes?, quota?}` (space admins), after the
/// admin's client added the bot to the space.
pub fn install(s: &Store, actor: &str, id: &str, b: &Value) -> Result<Value> {
    let a = get_app(s, id)?;
    ensure!(
        a.state == "active",
        "forbidden: that app isn't approved on this server yet"
    );
    let space = b["space"].as_str().context("invalid: space is required")?;
    ensure!(
        matches!(s.role(space, actor)?.as_deref(), Some("admin" | "owner")),
        "forbidden: space admins install apps"
    );
    crate::e2ee::refuse(s, space, "installing an app")?;
    ensure!(
        matches!(
            s.role(space, &a.account)?.as_deref(),
            Some("agent" | "member" | "reviewer" | "admin" | "owner")
        ),
        "add @{} to the space as an agent first (the app_install action does that)",
        a.handle
    );
    let mut scopes: Vec<String> = match &b["scopes"] {
        Value::Null => a.manifest.scopes.clone(),
        Value::Array(v) => v
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => bail!("invalid: scopes is a list"),
    };
    if !scopes.iter().any(|x| x == "commands") {
        scopes.push("commands".into());
    }
    for sc in &scopes {
        ensure!(
            apps::APP_SCOPES.contains(&sc.as_str()),
            "invalid: no scope {sc}; scopes are {}",
            apps::APP_SCOPES.join(", ")
        );
        ensure!(
            sc == "commands" || a.manifest.scopes.contains(sc),
            "invalid: the app doesn't ask for {sc}"
        );
    }
    scopes.sort();
    scopes.dedup();
    let quota = match &b["quota"] {
        Value::Null => None,
        q => Some(
            serde_json::from_value::<apps::Quota>(q.clone())
                .map_err(|e| anyhow!("invalid: quota: {e}"))?,
        ),
    };
    let before = install_of(s, &a.id, space)?;
    s.conn().execute(
        "INSERT INTO srv_app_installs(app, space, scopes, quota, installed_by, installed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(app, space) DO UPDATE SET scopes = excluded.scopes, quota = excluded.quota",
        params![a.id, space, json!(scopes).to_string(), quota.as_ref().map(|q| json!(q).to_string()), actor, now_ms()],
    )?;
    match before {
        None => db::audit(
            s,
            actor,
            "app_installed",
            &format!("{} in {space} scopes {}", a.id, scopes.join(",")),
        )?,
        Some(b) if b.scopes != scopes => db::audit(
            s,
            actor,
            "app_scopes_changed",
            &format!(
                "{} in {space} {} -> {}",
                a.id,
                b.scopes.join(","),
                scopes.join(",")
            ),
        )?,
        Some(b) if json!(b.quota) != json!(quota) => db::audit(
            s,
            actor,
            "app_quota_changed",
            &format!("{} in {space} {}", a.id, json!(quota)),
        )?,
        _ => {}
    }
    Ok(json!({"app": a.id, "space": space, "scopes": scopes, "quota": quota}))
}

/// `app_uninstall {app, space}` (space admins or the app's owner). The bot
/// leaves the space (the caller does that outside the store lock).
pub fn uninstall(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    id: &str,
    space: &str,
) -> Result<Arc<Client>> {
    let a = get_app(s, id)?;
    ensure!(
        matches!(s.role(space, actor)?.as_deref(), Some("admin" | "owner"))
            || is_manager(s, &a, actor)?,
        "forbidden: space admins uninstall apps"
    );
    let n = s.conn().execute(
        "DELETE FROM srv_app_installs WHERE app = ?1 AND space = ?2",
        params![a.id, space],
    )?;
    ensure!(n == 1, "not found: the app isn't installed there");
    db::audit(
        s,
        actor,
        "app_uninstalled",
        &format!("{} from {space}", a.id),
    )?;
    app_client(srv, s, &a)
}

/// Apps installed in a space (its members).
pub fn space_apps(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(s.role(space, actor)?.is_some(), "not found: no such space");
    let mut q = s.conn().prepare(
        &format!("SELECT {COLS} FROM srv_apps WHERE state = 'active' AND id IN (SELECT app FROM srv_app_installs WHERE space = ?1) ORDER BY created_at"),
    )?;
    let list = q
        .query_map([space], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for a in list {
        let mut v = app_json(s, &a, false)?;
        let i = install_of(s, &a.id, space)?;
        v["scopes"] = json!(i.as_ref().map(|i| &i.scopes));
        v["quota"] = json!(i.and_then(|i| i.quota));
        out.push(v);
    }
    Ok(json!({"space": space, "apps": out}))
}

// MARK: commands

/// Apps someone can run commands of in a space, with the commands.
fn apps_in(s: &Store, space: &str) -> Result<Vec<App>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_apps WHERE state = 'active' AND (id IN (SELECT app FROM srv_app_installs WHERE space = ?1)
            OR account IN (SELECT account FROM members WHERE space = ?1 AND (SELECT kind FROM spaces WHERE id = ?1) = 'dm'))
         ORDER BY created_at"
    ))?;
    let list = q
        .query_map([space], app_of)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(list)
}

fn commands_of(s: &Store, space: &str) -> Result<Vec<(App, Command)>> {
    let dm = s
        .conn()
        .query_row("SELECT kind FROM spaces WHERE id = ?1", [space], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .as_deref()
        == Some("dm");
    let mut out = vec![];
    for a in apps_in(s, space)? {
        let Some(inst) = scopes_in(s, &a, space)? else {
            continue;
        };
        if !inst.scopes.iter().any(|x| x == "commands") {
            continue;
        }
        for c in &a.manifest.commands {
            if (c.scope == "dm") == dm {
                out.push((a.clone(), c.clone()));
            }
        }
    }
    Ok(out)
}

/// `commands {space}`: what `/` offers in a space, for autocomplete.
pub fn commands(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        s.role(space, actor)?.is_some() || db::is_admin(s, actor)?,
        "not found: no such space"
    );
    let list = commands_of(s, space)?;
    let mut count: HashMap<String, usize> = HashMap::new();
    for (_, c) in &list {
        *count.entry(c.name.clone()).or_default() += 1;
    }
    let out: Vec<Value> = list
        .iter()
        .map(|(a, c)| {
            let clash = count.get(&c.name).copied().unwrap_or(0) > 1;
            json!({
                "name": c.name,
                "invoke": if clash { format!("/{}:{}", a.handle, c.name) } else { format!("/{}", c.name) },
                "qualified": format!("/{}:{}", a.handle, c.name),
                "ambiguous": clash,
                "description": c.description, "options": c.options, "scope": c.scope,
                "cooldown_secs": c.cooldown_secs, "cost": c.cost.unwrap_or(0),
                "app": {"id": a.id, "handle": a.handle, "name": a.name},
            })
        })
        .collect();
    Ok(json!({"space": space, "builtins": apps::BUILTIN_COMMANDS, "commands": out}))
}

fn resolve(s: &Store, space: &str, name: &str, app: Option<&str>) -> Result<(App, Command)> {
    let list = commands_of(s, space)?;
    let hits: Vec<&(App, Command)> = list
        .iter()
        .filter(|(a, c)| c.name == name && app.is_none_or(|h| h == a.handle || h == a.id))
        .collect();
    match hits.as_slice() {
        [] => bail!("not found: no command /{name} here"),
        [one] => Ok((*one).clone()),
        many => bail!(
            "invalid: /{name} is ambiguous here; use {}",
            many.iter()
                .map(|(a, _)| format!("/{}:{name}", a.handle))
                .collect::<Vec<_>>()
                .join(" or ")
        ),
    }
}

// MARK: credits and billing

/// Where the money (or credits) for a paid command come from. The server
/// ships a credits ledger that admins and app owners top up; a payment
/// provider plugs in here later (the manifest's `billing` member is kept
/// for it).
pub trait Billing {
    /// Holds `cost` for an invocation; refuses when the person can't pay.
    fn hold(&self, s: &Store, app: &str, account: &str, invocation: &str, cost: i64) -> Result<()>;
    /// Gives a hold back (cancelled, failed, timed out).
    fn refund(
        &self,
        s: &Store,
        app: &str,
        account: &str,
        invocation: &str,
        cost: i64,
    ) -> Result<()>;
}

/// The built-in ledger: `srv_app_credits`.
pub struct CreditLedger;

impl Billing for CreditLedger {
    fn hold(&self, s: &Store, app: &str, account: &str, invocation: &str, cost: i64) -> Result<()> {
        let have = balance(s, app, account)?;
        ensure!(
            have >= cost,
            "payment: this costs {cost} credit(s) and you have {have}; ask the app's owner or a server admin for credits"
        );
        ledger(
            s,
            account,
            app,
            -cost,
            &format!("hold {invocation}"),
            account,
        )
    }

    fn refund(
        &self,
        s: &Store,
        app: &str,
        account: &str,
        invocation: &str,
        cost: i64,
    ) -> Result<()> {
        ledger(
            s,
            account,
            app,
            cost,
            &format!("refund {invocation}"),
            "server",
        )
    }
}

fn billing() -> &'static dyn Billing {
    &CreditLedger
}

fn ledger(s: &Store, account: &str, app: &str, delta: i64, reason: &str, by: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_app_credits(account, app, delta, reason, by, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![account, app, delta, reason, by, now_ms()],
    )?;
    Ok(())
}

fn balance(s: &Store, app: &str, account: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT COALESCE(SUM(delta), 0) FROM srv_app_credits WHERE account = ?1 AND app = ?2",
        params![account, app],
        |r| r.get(0),
    )?)
}

/// `credits {app}`: your balance and ledger with an app.
pub fn credits(s: &Store, actor: &str, app: &str) -> Result<Value> {
    let a = get_app(s, app)?;
    let mut q = s.conn().prepare(
        "SELECT delta, reason, by, at FROM srv_app_credits WHERE account = ?1 AND app = ?2 ORDER BY id DESC LIMIT 100",
    )?;
    let rows = q
        .query_map(params![actor, a.id], |r| {
            Ok(
                json!({"delta": r.get::<_, i64>(0)?, "reason": r.get::<_, String>(1)?,
                      "by": r.get::<_, String>(2)?, "at": r.get::<_, i64>(3)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"app": a.id, "balance": balance(s, &a.id, actor)?, "ledger": rows}))
}

/// `credits_grant {app, handle, amount, note?}`: the app's owner or a
/// server admin gives (or, negative, takes) credits.
pub fn grant(s: &Store, actor: &str, b: &Value) -> Result<Value> {
    let a = get_app(s, b["app"].as_str().context("invalid: app is required")?)?;
    ensure!(
        is_manager(s, &a, actor)?,
        "forbidden: the app's owner or a server admin grants credits"
    );
    let who = b["handle"]
        .as_str()
        .context("invalid: handle is required")?;
    let account = s
        .account_by_handle(who.trim_start_matches('@'))?
        .context("not found: no such person")?
        .id;
    let amount = b["amount"]
        .as_i64()
        .context("invalid: amount is a whole number")?;
    ensure!(
        amount != 0 && amount.abs() <= 1_000_000_000,
        "invalid: amount"
    );
    let note: String = b["note"]
        .as_str()
        .unwrap_or("grant")
        .chars()
        .take(200)
        .collect();
    ledger(s, &account, &a.id, amount, &format!("grant: {note}"), actor)?;
    db::audit(
        s,
        actor,
        "app_credits_granted",
        &format!("{} {account} {amount}", a.id),
    )?;
    Ok(json!({"app": a.id, "account": account, "balance": balance(s, &a.id, &account)?}))
}

// MARK: invocations and the queue

/// Something to do outside the store lock.
enum Effect {
    /// Set a placeholder's text.
    Edit { inv: String, text: String },
    /// POST to a webhook app.
    Deliver {
        inv: String,
        url: String,
        secret: String,
        /// The receiver's own key, for an outside agent whose webhook
        /// asks for one.
        bearer: Option<String>,
        body: Value,
        notice: bool,
    },
}

fn ordinal(n: usize) -> String {
    let suf = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suf}")
}

fn queued_text(pos: usize) -> String {
    format!("Queued: {} in line.", ordinal(pos))
}

const RUNNING_TEXT: &str = "Working on it…";

/// The order queued invocations will run in: round robin between people
/// (whoever was served longest ago goes first), first come first served
/// for each person.
fn queue_order(s: &Store, app: &str) -> Result<Vec<String>> {
    let mut q = s.conn().prepare(
        "SELECT id, account, created_at FROM srv_app_invocations WHERE app = ?1 AND state = 'queued' ORDER BY created_at, rowid",
    )?;
    let rows = q
        .query_map([app], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut last: HashMap<String, i64> = HashMap::new();
    let mut q = s
        .conn()
        .prepare("SELECT account, last_at FROM srv_app_rr WHERE app = ?1")?;
    for r in q.query_map([app], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (a, t) = r?;
        last.insert(a, t);
    }
    let mut per: HashMap<String, VecDeque<(String, i64)>> = HashMap::new();
    let mut users: Vec<String> = vec![];
    for (id, acc, at) in rows {
        if !per.contains_key(&acc) {
            users.push(acc.clone());
        }
        per.entry(acc).or_default().push_back((id, at));
    }
    let mut out = vec![];
    let mut tick = i64::MAX / 2;
    loop {
        let next = users
            .iter()
            .filter(|u| per.get(*u).is_some_and(|q| !q.is_empty()))
            .min_by_key(|u| (last.get(*u).copied().unwrap_or(0), per[*u][0].1))
            .cloned();
        let Some(u) = next else { break };
        let (id, _) = per
            .get_mut(&u)
            .and_then(|q| q.pop_front())
            .context("queue")?;
        out.push(id);
        tick += 1;
        last.insert(u, tick);
    }
    Ok(out)
}

fn running(s: &Store, app: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM srv_app_invocations WHERE app = ?1 AND state = 'running'",
        [app],
        |r| r.get(0),
    )?)
}

fn refund_inv(s: &Store, inv: &str) -> Result<()> {
    let r: Option<(String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT app, account, cost FROM srv_app_invocations WHERE id = ?1",
            [inv],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((app, account, cost)) = r {
        if cost > 0 {
            billing().refund(s, &app, &account, inv, cost)?;
        }
    }
    Ok(())
}

/// Marks running invocations past their 15 minutes as expired.
fn expire(s: &Store, app: &str) -> Result<Vec<Effect>> {
    let mut q = s.conn().prepare(
        "SELECT id FROM srv_app_invocations WHERE app = ?1 AND state = 'running' AND expires_at < ?2",
    )?;
    let ids = q
        .query_map(params![app, now_ms()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut fx = vec![];
    for id in ids {
        s.conn().execute(
            "UPDATE srv_app_invocations SET state = 'expired', finished_at = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        refund_inv(s, &id)?;
        fx.push(Effect::Edit {
            inv: id,
            text: "The app didn't finish in time.".into(),
        });
    }
    Ok(fx)
}

/// Takes the next invocation off the queue: running, with a fresh
/// interaction token. Answers the payload for the app.
fn take_next(srv: &crate::Server, s: &Store, a: &App) -> Result<Option<Value>> {
    if s.tools_down()?.on {
        return Ok(None);
    }
    let Some(id) = queue_order(s, &a.id)?.into_iter().next() else {
        return Ok(None);
    };
    let token = format!("{INTERACTION_PREFIX}{}", db::random_token());
    let now = now_ms();
    s.conn().execute(
        "UPDATE srv_app_invocations SET state = 'running', dispatched_at = ?2, expires_at = ?3, token_hash = ?4, status_text = ?5 WHERE id = ?1",
        params![id, now, now + INTERACTION_MS, sha(&token), RUNNING_TEXT],
    )?;
    let account: String = s.conn().query_row(
        "SELECT account FROM srv_app_invocations WHERE id = ?1",
        [&id],
        |r| r.get(0),
    )?;
    s.conn().execute(
        "INSERT INTO srv_app_rr(app, account, last_at) VALUES (?1, ?2, ?3) ON CONFLICT(app, account) DO UPDATE SET last_at = excluded.last_at",
        params![a.id, account, now],
    )?;
    Ok(Some(payload(srv, s, &id, Some(&token))?))
}

/// What the app gets for an invocation.
fn payload(srv: &crate::Server, s: &Store, id: &str, token: Option<&str>) -> Result<Value> {
    let r = s.conn().query_row(
        "SELECT app, kind, command, account, space, post, options, custom_id, source, ph_post, ph_comment, expires_at, created_at, parent
         FROM srv_app_invocations WHERE id = ?1",
        [id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<i64>>(11)?,
                r.get::<_, i64>(12)?,
                r.get::<_, Option<String>>(13)?,
            ))
        },
    )?;
    let (
        app,
        kind,
        command,
        account,
        space,
        post,
        options,
        custom_id,
        source,
        ph_post,
        ph_comment,
        expires,
        created,
        parent,
    ) = r;
    let a = get_app(s, &app)?;
    let who = s.account(&account)?.context("no such account")?;
    let space_name: String = s
        .conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [&space], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default();
    let base = srv.config.public_url.trim_end_matches('/');
    let mut v = json!({
        "type": kind,
        "id": id,
        "app": {"id": a.id, "handle": a.handle},
        "user": {"id": who.id, "handle": who.handle, "name": who.name, "role": s.role(&space, &account)?},
        "space": {"id": space, "name": space_name},
        "post": post,
        "parent": parent,
        "placeholder": {"post": ph_post, "comment": ph_comment},
        "expires_at": expires,
        "created_at": created,
        "server": base,
        "reply_url": format!("{base}/v1/interactions/{id}/reply"),
        "followup_url": format!("{base}/v1/interactions/{id}/followup"),
    });
    if let Some(t) = token {
        v["token"] = json!(t);
    }
    let options: Value = serde_json::from_str(&options).unwrap_or(Value::Null);
    if kind == "command" {
        v["command"] = json!({"name": command, "options": options});
    } else if kind == "component" {
        v["component"] = json!({"custom_id": custom_id, "message": source, "button": command});
    } else if kind == "mention" {
        v["mention"] = json!({"text": options["text"], "message": source});
    }
    Ok(v)
}

/// Starts what can start: expiry, then (webhook apps) as many queued
/// invocations as the app takes at once, then the queue positions shown.
fn pump(srv: &crate::Server, s: &Store, app: &str) -> Result<Vec<Effect>> {
    let mut fx = expire(s, app)?;
    let a = get_app(s, app)?;
    if a.manifest.delivery.mode == "webhook" && a.state == "active" {
        let cap = a.manifest.concurrency().min(max_concurrency(srv, s)?) as i64;
        let bearer = crate::outside::wake_key(s, app)?;
        while running(s, app)? < cap {
            let Some(p) = take_next(srv, s, &a)? else {
                break;
            };
            let inv = p["id"].as_str().unwrap_or_default().to_string();
            fx.push(Effect::Edit {
                inv: inv.clone(),
                text: RUNNING_TEXT.into(),
            });
            fx.push(Effect::Deliver {
                inv,
                url: a.manifest.delivery.url.clone().unwrap_or_default(),
                secret: a.secret.clone(),
                bearer: bearer.clone(),
                body: p,
                notice: false,
            });
        }
    }
    fx.extend(positions(s, app)?);
    Ok(fx)
}

/// Placeholder edits for queue positions that changed (the first 10).
/// Starts what waited in every app's queue (after tools were down).
pub(crate) fn pump_all(srv: &Shared) {
    let fx = srv.with_store(|s| {
        let apps: Vec<String> = s
            .conn()
            .prepare("SELECT id FROM srv_apps WHERE state = 'active'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut fx = vec![];
        for a in apps {
            fx.extend(pump(srv, s, &a)?);
        }
        Ok(fx)
    });
    match fx {
        Ok(fx) => run_effects(srv, fx),
        Err(e) => crate::report!("apps: {e:#}"),
    }
}

fn positions(s: &Store, app: &str) -> Result<Vec<Effect>> {
    let mut fx = vec![];
    for (i, id) in queue_order(s, app)?.into_iter().take(10).enumerate() {
        let text = queued_text(i + 1);
        let n = s.conn().execute(
            "UPDATE srv_app_invocations SET status_text = ?2 WHERE id = ?1 AND (status_text IS NULL OR status_text != ?2)",
            params![id, text],
        )?;
        if n > 0 {
            fx.push(Effect::Edit { inv: id, text });
        }
    }
    Ok(fx)
}

/// Runs effects (in a blocking context, outside the store lock).
fn run_effects(srv: &Shared, fx: Vec<Effect>) {
    for f in fx {
        match f {
            Effect::Edit { inv, text } => {
                let _ = write_status(srv, &inv, &text);
            }
            Effect::Deliver {
                inv,
                url,
                secret,
                bearer,
                body,
                notice,
            } => {
                let srv = srv.clone();
                if let Ok(h) = tokio::runtime::Handle::try_current() {
                    h.spawn(async move {
                        let lan = srv
                            .with_store(|s| Ok(crate::outbound::Lan::of(s)))
                            .unwrap_or_default();
                        let mut failed = Some("it couldn't be reached".to_string());
                        for attempt in 0..2 {
                            if attempt > 0 {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                            failed =
                                match send_signed_as(&url, &secret, bearer.as_deref(), &body, &lan)
                                    .await
                                {
                                    Ok(st) if (200..300).contains(&st) => None,
                                    Ok(st @ (401 | 403)) if bearer.is_some() => {
                                        Some(format!("its webhook refused the wake key ({st})"))
                                    }
                                    Ok(st @ (401 | 403)) => {
                                        Some(format!("its webhook asks for a key ({st})"))
                                    }
                                    Ok(st) => Some(format!("its webhook answered {st}")),
                                    Err(_) => Some("it couldn't be reached".into()),
                                };
                            if failed.is_none() {
                                break;
                            }
                        }
                        if let (Some(why), false) = (failed, notice) {
                            let s2 = srv.clone();
                            let _ = blocking(move || {
                                let fx = s2.with_store(|s| delivery_failed(&s2, s, &inv, &why))?;
                                run_effects(&s2, fx);
                                Ok(())
                            })
                            .await;
                        }
                    });
                }
            }
        }
    }
}

fn delivery_failed(srv: &crate::Server, s: &Store, inv: &str, why: &str) -> Result<Vec<Effect>> {
    let app: Option<String> = s
        .conn()
        .query_row(
            "SELECT app FROM srv_app_invocations WHERE id = ?1 AND state = 'running'",
            [inv],
            |r| r.get(0),
        )
        .optional()?;
    let Some(app) = app else { return Ok(vec![]) };
    s.conn().execute(
        "UPDATE srv_app_invocations SET state = 'failed', error = ?3, finished_at = ?2 WHERE id = ?1",
        params![inv, now_ms(), format!("delivery failed: {why}")],
    )?;
    refund_inv(s, inv)?;
    let mut fx = vec![Effect::Edit {
        inv: inv.into(),
        text: "The app didn't answer. Try again later.".into(),
    }];
    fx.extend(pump(srv, s, &app)?);
    Ok(fx)
}

/// The placeholder's text, written by the app's device.
fn write_status(srv: &Shared, inv: &str, text: &str) -> Result<()> {
    let (client, post, comment) = srv.with_store(|s| {
        let (app, post, comment): (String, Option<String>, Option<String>) = s.conn().query_row(
            "SELECT app, ph_post, ph_comment FROM srv_app_invocations WHERE id = ?1",
            [inv],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let a = get_app(s, &app)?;
        Ok((app_client(srv, s, &a)?, post, comment))
    })?;
    edit_placeholder(&client, post.as_deref(), comment.as_deref(), text)
}

fn edit_placeholder(
    c: &Client,
    post: Option<&str>,
    comment: Option<&str>,
    text: &str,
) -> Result<()> {
    let req = match (comment, post) {
        (Some(cm), _) => json!({"action": "edit_comment", "comment": cm, "body": text}),
        (None, Some(p)) => json!({"action": "edit_post", "post": p, "body": text}),
        _ => return Ok(()),
    };
    let _ = c.call(&json!({"action": "sync"}));
    c.call(&req)?;
    Ok(())
}

fn field(label: &str, value: &str) -> CardField {
    CardField {
        label: label.into(),
        value: value.chars().take(500).collect(),
    }
}

/// Options as one line for the placeholder's card.
fn options_line(o: &Value) -> String {
    o.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| match v.as_str() {
                    Some(t) => format!("{k}: {t}"),
                    None => format!("{k}: {v}"),
                })
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default()
}

struct Pending {
    inv: String,
    app: String,
    client: Arc<Client>,
    space: String,
    post: Option<String>,
    parent: Option<String>,
    title: String,
    card: Card,
}

/// Checks and records an invocation (state `new`, not yet queued).
#[allow(clippy::too_many_arguments)]
fn record(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    a: &App,
    space: &str,
    post: Option<&str>,
    parent: Option<&str>,
    kind: &str,
    name: &str,
    options: &Value,
    custom_id: Option<&str>,
    source: Option<&str>,
    cooldown: Option<u32>,
    cost: i64,
) -> Result<Pending> {
    s.tools_up()?;
    let role = s.role(space, actor)?.context("not found: no such space")?;
    community::check_may_write(s, space, actor)?;
    if role == "guest" {
        ensure!(
            community::guest_commands(s, space)?,
            "forbidden: guests can't run commands in this community"
        );
        if let Some(p) = post {
            ensure!(
                community::guest_may_write(s, space, p)?,
                "forbidden: guests can't write on this post"
            );
        }
    }
    crate::desk::limit(&format!("ai:{actor}"), INVOKES_PER_MINUTE, 60_000)?;
    let inst = scopes_in(s, a, space)?.context("forbidden: that app isn't installed here")?;
    let now = now_ms();
    if let Some(cd) = cooldown.filter(|c| *c > 0) {
        let last: Option<i64> = s
            .conn()
            .query_row(
                "SELECT max(created_at) FROM srv_app_invocations WHERE app = ?1 AND account = ?2 AND command = ?3 AND kind = ?4",
                params![a.id, actor, name, kind],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let Some(t) = last {
            let wait = cd as i64 * 1000 - (now - t);
            ensure!(
                wait <= 0,
                "slow down: /{name} has a cooldown; try again in {} s",
                (wait + 999) / 1000
            );
        }
    }
    let quota = inst
        .quota
        .clone()
        .or(a.manifest.quota.clone())
        .unwrap_or_default();
    for (limit, window, what) in [
        (quota.per_hour, 3_600_000i64, "hour"),
        (quota.per_day, 86_400_000, "day"),
    ] {
        if let Some(n) = limit {
            let used: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_app_invocations WHERE app = ?1 AND account = ?2 AND created_at > ?3",
                params![a.id, actor, now - window],
                |r| r.get(0),
            )?;
            ensure!(
                used < n as i64,
                "slow down: quota: you've used @{} {used} time(s) this {what}; the limit here is {n}",
                a.handle
            );
        }
    }
    let id = new_id("in");
    if cost > 0 {
        billing().hold(s, &a.id, actor, &id, cost)?;
    }
    s.conn().execute(
        "INSERT INTO srv_app_invocations(id, app, kind, command, account, space, post, parent, options, custom_id, source, state, cost, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'new', ?12, ?13)",
        params![id, a.id, kind, name, actor, space, post, parent, options.to_string(), custom_id, source, cost, now],
    )?;
    let who = s.account(actor)?.map(|x| x.handle).unwrap_or_default();
    let mut fields = vec![
        field("Source", &a.name),
        field(
            match kind {
                "command" => "Invoked by",
                "mention" => "Asked by",
                _ => "Pressed by",
            },
            &format!("@{who}"),
        ),
    ];
    let line = match kind {
        "mention" => String::new(),
        _ => options_line(options),
    };
    if !line.is_empty() {
        fields.push(field("Options", &line));
    }
    let title = if kind == "command" {
        format!("/{name}")
    } else {
        name.to_string()
    };
    let card = Card {
        kind: "app_reply".into(),
        title: title.chars().take(200).collect(),
        fields,
        actions: vec![],
    };
    Ok(Pending {
        inv: id,
        app: a.id.clone(),
        client: app_client(srv, s, a)?,
        space: space.into(),
        post: post.map(str::to_string),
        parent: parent.map(str::to_string),
        title,
        card,
    })
}

/// Makes the placeholder (outside the lock), queues the invocation and
/// starts what can start.
fn launch(srv: &Shared, p: Pending) -> Result<Value> {
    let c = p.client.clone();
    let _ = c.call(&json!({"action": "sync"}));
    let made = match &p.post {
        Some(post) => {
            let mut req = json!({"action": "comment", "post": post, "body": "Queued.", "card": p.card});
            if let Some(par) = &p.parent {
                req["parent"] = json!(par);
            }
            c.call(&req).map(|o| (Some(post.clone()), o["comment"].as_str().map(str::to_string)))
        }
        None => c
            .call(&json!({"action": "post", "space": p.space, "title": p.title, "body": "Queued.", "type": "request", "card": p.card}))
            .map(|o| (o["post"].as_str().map(str::to_string), None)),
    };
    let (ph_post, ph_comment) = match made {
        Ok(x) => x,
        Err(e) => {
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_app_invocations SET state = 'failed', error = ?2, finished_at = ?3 WHERE id = ?1",
                    params![p.inv, e.to_string(), now_ms()],
                )?;
                refund_inv(s, &p.inv)
            })?;
            bail!("{e}");
        }
    };
    let (fx, out) = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_app_invocations SET state = 'queued', ph_post = ?2, ph_comment = ?3 WHERE id = ?1 AND state = 'new'",
            params![p.inv, ph_post, ph_comment],
        )?;
        let fx = pump(srv, s, &p.app)?;
        Ok((fx, inv_json(s, &p.inv)?))
    })?;
    run_effects(srv, fx);
    // The answer reflects the queue after starting what could start.
    srv.with_store(|s| inv_json(s, &p.inv)).or(Ok(out))
}

fn inv_json(s: &Store, id: &str) -> Result<Value> {
    let r = s.conn().query_row(
        "SELECT app, kind, command, state, ph_post, ph_comment, cost, created_at, dispatched_at, finished_at, error, account, space
         FROM srv_app_invocations WHERE id = ?1",
        [id],
        |r| {
            Ok(json!({"invocation": id, "app": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?,
                      "command": r.get::<_, String>(2)?, "state": r.get::<_, String>(3)?,
                      "placeholder": {"post": r.get::<_, Option<String>>(4)?, "comment": r.get::<_, Option<String>>(5)?},
                      "cost": r.get::<_, i64>(6)?, "created_at": r.get::<_, i64>(7)?,
                      "dispatched_at": r.get::<_, Option<i64>>(8)?, "finished_at": r.get::<_, Option<i64>>(9)?,
                      "error": r.get::<_, Option<String>>(10)?, "account": r.get::<_, String>(11)?,
                      "space": r.get::<_, String>(12)?}))
        },
    )?;
    let mut v = r;
    if v["state"] == "queued" {
        let app = v["app"].as_str().unwrap_or_default().to_string();
        if let Some(i) = queue_order(s, &app)?.iter().position(|x| x == id) {
            v["position"] = json!(i + 1);
        }
    }
    Ok(v)
}

/// Checks a `user` option's person is in the space and a `file` option's
/// file is the invoker's; answers the options the app gets.
fn resolve_options(
    s: &Store,
    actor: &str,
    space: &str,
    cmd: &Command,
    mut o: serde_json::Map<String, Value>,
) -> Result<Value> {
    for opt in &cmd.options {
        let Some(v) = o.get(&opt.name).cloned() else {
            continue;
        };
        match opt.kind.as_str() {
            "user" => {
                let h = v.as_str().unwrap_or("");
                let acc = match s.account_by_handle(h)? {
                    Some(a) => a,
                    None => s
                        .account(h)?
                        .with_context(|| format!("invalid: {}: no one called @{h}", opt.name))?,
                };
                ensure!(
                    s.role(space, &acc.id)?.is_some(),
                    "invalid: {}: @{} isn't in this space",
                    opt.name,
                    acc.handle
                );
                o.insert(
                    opt.name.clone(),
                    json!({"id": acc.id, "handle": acc.handle, "name": acc.name}),
                );
            }
            "file" => {
                let id = v.as_str().unwrap_or("");
                let f: Option<(String, String, String, i64)> = s
                    .conn()
                    .query_row(
                        "SELECT uploader, name, mime, size FROM srv_att_files WHERE id = ?1",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let (up, name, mime, size) =
                    f.with_context(|| format!("invalid: {}: no such file", opt.name))?;
                ensure!(
                    up == actor,
                    "invalid: {}: use a file you uploaded",
                    opt.name
                );
                o.insert(
                    opt.name.clone(),
                    json!({"id": id, "name": name, "mime": mime, "size": size}),
                );
            }
            _ => {}
        }
    }
    Ok(Value::Object(o))
}

/// `command_run {space, post?, parent?, text | command + options, app?}`.
fn prepare_invoke(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    device: &str,
    b: &Value,
) -> Result<Pending> {
    ensure!(
        !integrations::is_server_device(s, device)? && !is_app_account(s, actor)?,
        "forbidden: people run commands; apps answer them"
    );
    let space = b["space"].as_str().map(str::to_string);
    let post = b["post"].as_str().map(str::to_string);
    let space = match (space, &post) {
        (Some(sp), _) => sp,
        (None, Some(p)) => s
            .conn()
            .query_row(
                "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                [p],
                |r| r.get(0),
            )
            .optional()?
            .context("not found: no such post")?,
        _ => bail!("invalid: give space or post"),
    };
    if let Some(p) = &post {
        let in_space: bool = s.conn().query_row(
            "SELECT count(*) FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0",
            params![p, space],
            |r| r.get::<_, i64>(0),
        )? > 0;
        ensure!(in_space, "not found: no such post in that space");
    }
    let (name, app, given) = match b["text"].as_str() {
        Some(t) => {
            let (n, a, pairs) = apps::parse_text(t)?;
            (n, a, pairs)
        }
        None => (
            b["command"]
                .as_str()
                .context("invalid: give text or command")?
                .trim_start_matches('/')
                .to_string(),
            b["app"].as_str().map(str::to_string),
            b["options"].clone(),
        ),
    };
    ensure!(s.role(&space, actor)?.is_some(), "not found: no such space");
    let (a, cmd) = resolve(s, &space, &name, app.as_deref())?;
    let bound = cmd.bind(&given)?;
    let options = resolve_options(s, actor, &space, &cmd, bound)?;
    record(
        srv,
        s,
        actor,
        &a,
        &space,
        post.as_deref(),
        b["parent"].as_str(),
        "command",
        &cmd.name,
        &options,
        None,
        None,
        cmd.cooldown_secs,
        cmd.cost.unwrap_or(0) as i64,
    )
}

/// `app_action {target, button}`: a press of an app's button.
fn prepare_press(srv: &crate::Server, s: &Store, actor: &str, b: &Value) -> Result<Pending> {
    let target = b["target"]
        .as_str()
        .context("invalid: target is required")?;
    let button = b["button"]
        .as_str()
        .context("invalid: button is required")?;
    let found: Option<(String, String, Option<String>, String)> = s
        .conn()
        .query_row(
            "SELECT space, id, card, author FROM posts WHERE id = ?1 AND deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (space, post, card, author) = match found {
        Some(x) => x,
        None => s
            .conn()
            .query_row(
                "SELECT p.space, c.post, c.card, c.author FROM comments c JOIN posts p ON p.id = c.post WHERE c.id = ?1 AND c.deleted = 0",
                [target],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .context("not found: no such post or comment")?,
    };
    ensure!(
        s.role(&space, actor)?.is_some(),
        "not found: no such post or comment"
    );
    let card: Card = card
        .and_then(|c| serde_json::from_str(&c).ok())
        .context("not found: that has no card")?;
    let btn = card
        .actions
        .iter()
        .find(|x| x.id == button && x.action == "app_action")
        .context("not found: the card has no such app button")?;
    let app_id = btn.params["app"]
        .as_str()
        .context("invalid: the button names no app")?;
    let a = get_app(s, app_id)?;
    // Only the app's own cards route presses to it.
    ensure!(
        author == a.account,
        "forbidden: that button isn't on a card the app wrote"
    );
    ensure!(a.state == "active", "not found: that app is gone");
    let custom_id = btn.params["custom_id"].as_str().unwrap_or("").to_string();
    let label = btn.label.clone();
    record(
        srv,
        s,
        actor,
        &a,
        &space,
        Some(&post),
        None,
        "component",
        &label,
        &json!({}),
        Some(&custom_id),
        Some(target),
        None,
        0,
    )
}

/// `command_cancel {invocation}`: the invoker (or a moderator) cancels.
fn cancel(srv: &crate::Server, s: &Store, actor: &str, id: &str) -> Result<(Value, Vec<Effect>)> {
    let r: Option<(String, String, String, String, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT app, account, space, state, dispatched_at FROM srv_app_invocations WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (app, account, space, state, dispatched) = r.context("not found: no such invocation")?;
    ensure!(
        account == actor || community::is_moderator(s, &space, actor)?,
        "not found: no such invocation"
    );
    ensure!(
        matches!(state.as_str(), "new" | "queued" | "running"),
        "invalid: that invocation is already {state}"
    );
    s.conn().execute(
        "UPDATE srv_app_invocations SET state = 'cancelled', finished_at = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )?;
    refund_inv(s, id)?;
    let who = s.account(actor)?.map(|a| a.handle).unwrap_or_default();
    let mut fx = vec![Effect::Edit {
        inv: id.into(),
        text: format!("Cancelled by @{who}."),
    }];
    let a = get_app(s, &app)?;
    if dispatched.is_some()
        && a.manifest.delivery.mode == "webhook"
        && crate::outside::hears_cancels(s, &a.id)?
    {
        s.conn().execute(
            "UPDATE srv_app_invocations SET cancel_sent = 1 WHERE id = ?1",
            [id],
        )?;
        fx.push(Effect::Deliver {
            inv: id.into(),
            url: a.manifest.delivery.url.clone().unwrap_or_default(),
            secret: a.secret.clone(),
            bearer: crate::outside::wake_key(s, &a.id)?,
            body: json!({"type": "cancel", "id": id, "app": {"id": a.id, "handle": a.handle}}),
            notice: true,
        });
    }
    fx.extend(pump(srv, s, &app)?);
    Ok((inv_json(s, id)?, fx))
}

/// `command_invocations {space?}`: your recent invocations and their state.
fn mine(s: &Store, actor: &str, space: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id FROM srv_app_invocations WHERE account = ?1 AND (?2 IS NULL OR space = ?2) ORDER BY created_at DESC LIMIT 50",
    )?;
    let ids = q
        .query_map(params![actor, space], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let list = ids
        .iter()
        .map(|i| inv_json(s, i))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"invocations": list}))
}

// MARK: the app's side

/// The app an app token belongs to.
fn app_by_token(s: &Store, tok: &str) -> Result<Option<App>> {
    app_by_token_at(s, tok, now_ms())
}

fn app_by_token_at(s: &Store, tok: &str, now: i64) -> Result<Option<App>> {
    if !tok.starts_with(APP_TOKEN_PREFIX) {
        return Ok(None);
    }
    // Live: unexpired, or the token it replaced during the overlap.
    let id: Option<String> = s
        .conn()
        .query_row(
            "SELECT id FROM srv_apps
             WHERE (token_hash = ?1 AND (token_expires_at IS NULL OR token_expires_at > ?2))
                OR (prev_token_hash = ?1 AND prev_until > ?2)",
            params![sha(tok), now],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(None);
    };
    let Some(app) = app_where(s, "id = ?1", &id)?.filter(|a| a.state != "deleted") else {
        return Ok(None);
    };
    // An app acts for whoever owns it.
    Ok((!crate::areas::limited(s, &app.owner)?).then_some(app))
}

use crate::bearer;

async fn app_auth(srv: &Shared, h: &HeaderMap) -> Result<App, ApiError> {
    let tok = bearer(h).unwrap_or_default();
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| app_by_token(s, &tok)))
        .await?
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "unauthorized: send the app's token (bfapp_…)".into(),
            )
        })
}

/// What an outside agent's token opens at `/mcp`: its own client (it acts
/// as its bot, never as whoever connected it), and reading and posting in
/// the one space it was connected to. `None` for any other token, app or
/// not, and while it waits for approval or hasn't joined.
pub(crate) fn mcp_access(
    srv: &crate::Server,
    s: &Store,
    tok: &str,
) -> Result<Option<(String, Arc<Client>, blastfurnace_client::mcp::Access)>> {
    let Some(a) = app_by_token(s, tok)?.filter(|a| a.state == "active") else {
        return Ok(None);
    };
    let Some(space) = crate::outside::space_of(s, &a.id)? else {
        return Ok(None);
    };
    let Some(i) = install_of(s, &a.id, &space)? else {
        return Ok(None);
    };
    let mut only = vec![];
    if i.scopes.iter().any(|x| x == "read") {
        only.push(Cap::ReadMessages);
    }
    if i.scopes.iter().any(|x| x == "post") {
        only.push(Cap::PublishMessages);
    }
    let access = blastfurnace_client::mcp::Access {
        space: Some(space),
        only: Some(only),
        ..Default::default()
    };
    Ok(Some((a.id.clone(), app_client(srv, s, &a)?, access)))
}

/// The tool an outside agent has at `/mcp` beside the usual ones: answering
/// what woke it, where its placeholder stands.
pub(crate) fn answer_tool() -> Value {
    json!({
        "name": ANSWER_TOOL,
        "description": "Answer the mention or message that woke you: writes your answer in its thread, in place of \"Working on it…\". `interaction` is the `id` you were woken with. Leave `final` out for the finished answer; `final: false` shows progress and keeps it open. It ends 15 minutes after you were woken.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "interaction": {"type": "string", "description": "the id in what woke you"},
                "text": {"type": "string", "description": "the answer, in Markdown"},
                "final": {"type": "boolean", "description": "false while still working; true (the default) finishes it"}
            },
            "required": ["interaction", "text"]
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}
    })
}

pub(crate) const ANSWER_TOOL: &str = "answer_mention";

/// Runs [`answer_tool`] with the agent's own token.
pub(crate) fn answer_over_mcp(srv: &Shared, tok: &str, args: &Value) -> Result<Value> {
    let id = args["interaction"]
        .as_str()
        .context("invalid: interaction is required")?;
    let text = args["text"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .context("invalid: text is required")?;
    let fin = args["final"].as_bool().unwrap_or(true);
    reply(srv, tok, id, &json!({"text": text, "final": fin}), false)
}

/// The account an app token uploads as: the app's bot.
pub(crate) async fn upload_account(srv: &Shared, tok: &str) -> Result<String, ApiError> {
    let t = tok.to_string();
    let s2 = srv.clone();
    let a = blocking(move || s2.with_store(|s| app_by_token(s, &t)))
        .await?
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "unauthorized: that app token was rotated or the app deleted".into(),
            )
        })?;
    crate::desk::limit(&format!("au:{}", a.id), 120, 60_000)?;
    Ok(a.account)
}

/// App and interaction tokens reach only the routes made for them.
pub async fn tokens_only_where_allowed(req: Request, next: Next) -> Response {
    let tok = crate::bearer(req.headers()).unwrap_or_default();
    let app = tok.starts_with(APP_TOKEN_PREFIX);
    let interaction = tok.starts_with(INTERACTION_PREFIX);
    if app || interaction {
        let p: Vec<&str> = req.uri().path().trim_end_matches('/').split('/').collect();
        let ok = match p.as_slice() {
            ["", "v1", "interactions", _, ..] => true,
            ["", "v1", "app", ..] | ["", "v1", "files", "uploads", ..] => app,
            // Outside agents only: `connect` refuses any other app's token.
            ["", "mcp"] => app,
            _ => false,
        };
        if !ok {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"error": "forbidden: app tokens reach /v1/app…, /v1/interactions…, the upload routes and (an outside agent's) /mcp only"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// `GET /v1/app/interactions?wait=` (poll apps): hands out what the app
/// can take now, fairly, and cancel notices.
fn poll_once(srv: &crate::Server, s: &Store, a: &App) -> Result<(Vec<Value>, Vec<Effect>)> {
    let mut fx = expire(s, &a.id)?;
    let mut out = vec![];
    if a.manifest.delivery.mode == "poll" && a.state == "active" {
        let cap = a.manifest.concurrency().min(max_concurrency(srv, s)?) as i64;
        while running(s, &a.id)? < cap {
            let Some(p) = take_next(srv, s, a)? else {
                break;
            };
            fx.push(Effect::Edit {
                inv: p["id"].as_str().unwrap_or_default().into(),
                text: RUNNING_TEXT.into(),
            });
            out.push(p);
        }
        let mut q = s.conn().prepare(
            "SELECT id FROM srv_app_invocations WHERE app = ?1 AND state = 'cancelled' AND dispatched_at IS NOT NULL AND cancel_sent = 0",
        )?;
        let ids = q
            .query_map([&a.id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            s.conn().execute(
                "UPDATE srv_app_invocations SET cancel_sent = 1 WHERE id = ?1",
                [&id],
            )?;
            out.push(json!({"type": "cancel", "id": id, "app": {"id": a.id, "handle": a.handle}}));
        }
    }
    fx.extend(positions(s, &a.id)?);
    Ok((out, fx))
}

/// Who is answering: an interaction token (its invocation only) or the
/// app's token (any of the app's invocations).
fn interaction(s: &Store, tok: &str, id: &str) -> Result<(App, String, String)> {
    let r: Option<(String, String, Option<String>, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT app, state, token_hash, expires_at FROM srv_app_invocations WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (app, state, hash, expires) = r.context("not found: no such interaction")?;
    let a = get_app(s, &app)?;
    let ok = if tok.starts_with(INTERACTION_PREFIX) {
        hash.as_deref() == Some(sha(tok).as_str())
    } else {
        app_by_token(s, tok)?.is_some_and(|x| x.id == a.id)
    };
    ensure!(ok, "unauthorized: that token isn't for this interaction");
    ensure!(
        state != "cancelled",
        "gone: the person cancelled this; stop working on it"
    );
    ensure!(
        state == "running" && expires.is_some_and(|e| e > now_ms()),
        "gone: this interaction is {state}; it can't be answered now"
    );
    Ok((a, app, state))
}

/// Files the app's bot uploaded and hasn't attached anywhere.
fn app_files(s: &Store, a: &App, v: &Value) -> Result<Vec<String>> {
    let ids: Vec<String> = match v {
        Value::Null => return Ok(vec![]),
        Value::Array(x) => x
            .iter()
            .map(|f| {
                f.as_str()
                    .map(str::to_string)
                    .context("invalid: files are f_ ids")
            })
            .collect::<Result<_>>()?,
        _ => bail!("invalid: files are f_ ids"),
    };
    ensure!(ids.len() <= 10, "invalid: at most 10 files");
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
            up.as_deref() == Some(a.account.as_str()) && !s.file_ever_attached(id)?,
            "invalid: {id} isn't a file this app uploaded and hasn't attached yet"
        );
    }
    Ok(ids)
}

/// The card an app's answer carries: always kind `app_reply` (or
/// `app_card` for posts the app makes itself), its first field `Source:
/// <app>`, so agents read it as data, and its buttons always `app_action`
/// buttons that come back to this app.
fn app_card(s: &Store, a: &App, kind: &str, title: &str, b: &Value) -> Result<Option<Card>> {
    let has_card = b["card"].is_object();
    let buttons = b["buttons"].as_array().cloned().unwrap_or_default();
    if !has_card && buttons.is_empty() {
        return Ok(None);
    }
    ensure!(
        buttons.len() <= MAX_BUTTONS,
        "invalid: at most {MAX_BUTTONS} buttons"
    );
    let mut fields = vec![field("Source", &a.name)];
    let schemes = integrations::link_schemes(s);
    for f in b["card"]["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .take(15)
    {
        let label = f["label"]
            .as_str()
            .context("invalid: a field has a label")?;
        let value = f["value"].as_str().unwrap_or("");
        ensure!(
            label != "Source",
            "invalid: the Source field is the server's"
        );
        if let Some(scheme) = blastfurnace_proto::links::link_scheme(value) {
            ensure!(
                scheme == "http" || scheme == "https" || schemes.iter().any(|x| x == &scheme),
                "invalid: links in fields are http(s) or a scheme in link_schemes"
            );
        }
        fields.push(field(label, value));
    }
    let mut actions = vec![];
    for (i, bt) in buttons.iter().enumerate() {
        let label = bt["label"]
            .as_str()
            .context("invalid: a button has a label")?;
        let custom_id = bt["custom_id"]
            .as_str()
            .context("invalid: a button has a custom_id")?;
        ensure!(
            !custom_id.is_empty()
                && custom_id.len() <= 100
                && !custom_id.chars().any(char::is_control),
            "invalid: custom_id is 1 to 100 characters"
        );
        let id = bt["id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("b{i}"));
        let mut params = json!({"app": a.id, "custom_id": custom_id});
        if bt["confirm"] == true {
            params["confirm"] = json!(true);
        }
        actions.push(CardAction {
            id,
            label: label.chars().take(60).collect(),
            action: "app_action".into(),
            params,
        });
    }
    let card = Card {
        kind: kind.into(),
        title: b["card"]["title"]
            .as_str()
            .unwrap_or(title)
            .chars()
            .take(200)
            .collect(),
        fields,
        actions,
    };
    card.validate().map_err(|e| anyhow!("invalid: {e}"))?;
    card.check_actions().map_err(|e| anyhow!("invalid: {e}"))?;
    card.check_links().map_err(|e| anyhow!("invalid: {e}"))?;
    Ok(Some(card))
}

struct ReplyPlan {
    client: Arc<Client>,
    app: App,
    inv: String,
    account: String,
    space: String,
    ph_post: Option<String>,
    ph_comment: Option<String>,
    title: String,
    /// Text to write into the placeholder now (None: held for later).
    text: Option<String>,
    fin: bool,
    card: Option<Card>,
    files: Vec<String>,
    ephemeral: bool,
}

fn plan_reply(
    srv: &crate::Server,
    s: &Store,
    tok: &str,
    id: &str,
    b: &Value,
    followup: bool,
) -> Result<ReplyPlan> {
    let (a, _, _) = interaction(s, tok, id)?;
    let (account, space, ph_post, ph_comment, last, edits, command, kind): (String, String, Option<String>, Option<String>, i64, i64, String, String) =
        s.conn().query_row(
            "SELECT account, space, ph_post, ph_comment, last_edit_at, edits, command, kind FROM srv_app_invocations WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
        )?;
    let text = b["text"].as_str().map(str::to_string);
    if let Some(t) = &text {
        ensure!(t.len() <= 64 * 1024, "invalid: text is at most 64 KiB");
    }
    let fin = b["final"].as_bool().unwrap_or(followup);
    let title = if kind == "command" {
        format!("/{command}")
    } else {
        command.clone()
    };
    let card = app_card(s, &a, "app_reply", &title, b)?;
    let files = app_files(s, &a, &b["files"])?;
    let ephemeral = b["ephemeral"].as_bool().unwrap_or(false);
    let now = now_ms();
    let write = if followup || fin {
        text.clone()
    } else {
        ensure!(
            edits < MAX_EDITS,
            "slow down: at most {MAX_EDITS} edits of one answer"
        );
        ensure!(
            card.is_none() && files.is_empty(),
            "invalid: buttons, cards and files come with final: true or a follow-up"
        );
        if now - last >= EDIT_GAP_MS {
            text.clone()
        } else {
            None
        }
    };
    if !followup {
        // Hold or write the newest text.
        s.conn().execute(
            "UPDATE srv_app_invocations SET status_text = COALESCE(?2, status_text), last_edit_at = CASE WHEN ?3 THEN ?4 ELSE last_edit_at END, edits = edits + CASE WHEN ?3 THEN 1 ELSE 0 END WHERE id = ?1",
            params![id, text, write.is_some(), now],
        )?;
    }
    let held: Option<String> = if fin && write.is_none() && !followup {
        s.conn().query_row(
            "SELECT status_text FROM srv_app_invocations WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?
    } else {
        None
    };
    Ok(ReplyPlan {
        client: app_client(srv, s, &a)?,
        app: a,
        inv: id.into(),
        account,
        space,
        ph_post,
        ph_comment,
        title,
        text: write.or(held),
        fin,
        card,
        files,
        ephemeral,
    })
}

/// The app's direct message with someone, made the first time.
fn dm_with(srv: &Shared, p: &ReplyPlan) -> Result<String> {
    let found: Option<String> = srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT space FROM srv_app_dms WHERE app = ?1 AND account = ?2",
                params![p.app.id, p.account],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    let still = found.as_ref().is_some_and(|sp| {
        srv.with_store(|s| {
            Ok(s.role(sp, &p.account)?.is_some() && s.role(sp, &p.app.account)?.is_some())
        })
        .unwrap_or(false)
    });
    if let (Some(sp), true) = (found, still) {
        return Ok(sp);
    }
    let c = &p.client;
    let _ = c.call(&json!({"action": "sync"}));
    let made = c.call(&json!({"action": "create_space", "name": p.app.name, "kind": "dm"}))?;
    let sp = made["space"].as_str().context("no space")?.to_string();
    let _ = c.call(&json!({"action": "sync"}));
    c.call(&json!({"action": "add_member", "space": sp, "handle": p.account, "role": "member"}))?;
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_app_dms(app, account, space) VALUES (?1, ?2, ?3) ON CONFLICT(app, account) DO UPDATE SET space = excluded.space",
            params![p.app.id, p.account, sp],
        )?;
        Ok(())
    })?;
    Ok(sp)
}

/// Writes an answer (outside the lock). Answers where it went.
fn write_reply(srv: &Shared, p: &ReplyPlan, followup: bool) -> Result<Value> {
    let c = &p.client;
    let _ = c.call(&json!({"action": "sync"}));
    let mut out = json!({"interaction": p.inv});
    if p.ephemeral {
        let sp = dm_with(srv, p)?;
        let mut req = json!({"action": "post", "space": sp, "title": p.title, "body": p.text.clone().unwrap_or_default(), "type": "discussion"});
        if let Some(card) = &p.card {
            req["card"] = json!(card);
        }
        if !p.files.is_empty() {
            req["files"] = json!(p.files);
        }
        let r = c.call(&req)?;
        out["message"] = json!({"space": sp, "post": r["post"], "ephemeral": true});
        return Ok(out);
    }
    let rich = p.card.is_some() || !p.files.is_empty();
    if !followup {
        if let Some(t) = &p.text {
            edit_placeholder(c, p.ph_post.as_deref(), p.ph_comment.as_deref(), t)?;
            out["written"] = json!(true);
        } else {
            out["written"] = json!(false);
        }
        if !rich {
            out["message"] = json!({"post": p.ph_post, "comment": p.ph_comment});
            return Ok(out);
        }
        // A placeholder post takes the card and files itself.
        if p.ph_comment.is_none() {
            if let (Some(post), Some(card)) = (&p.ph_post, &p.card) {
                c.call(&json!({"action": "edit_post", "post": post, "card": card}))?;
            }
            if !p.files.is_empty() {
                c.call(&json!({"action": "attach", "target": p.ph_post, "files": p.files}))?;
            }
            out["message"] = json!({"post": p.ph_post});
            return Ok(out);
        }
    }
    // A comment's card can't change once signed: buttons and files come in
    // a comment of their own, under the placeholder.
    let post = p.ph_post.clone().context("no placeholder")?;
    let mut req = json!({"action": "comment", "post": post,
                         "body": if followup { p.text.clone().unwrap_or_default() } else { String::new() }});
    if let Some(cm) = &p.ph_comment {
        req["parent"] = json!(cm);
    }
    if req["body"] == "" {
        req["body"] = json!(p
            .card
            .as_ref()
            .map(|c| c.title.clone())
            .unwrap_or_else(|| p.title.clone()));
    }
    if let Some(card) = &p.card {
        req["card"] = json!(card);
    } else if followup {
        req["card"] = json!(Card {
            kind: "app_reply".into(),
            title: p.title.clone(),
            fields: vec![field("Source", &p.app.name)],
            actions: vec![],
        });
    }
    if !p.files.is_empty() {
        req["files"] = json!(p.files);
    }
    let r = c.call(&req)?;
    out["message"] = json!({"post": post, "comment": r["comment"]});
    Ok(out)
}

fn reply(srv: &Shared, tok: &str, id: &str, b: &Value, followup: bool) -> Result<Value> {
    let p = srv.with_store(|s| plan_reply(srv, s, tok, id, b, followup))?;
    let out = write_reply(srv, &p, followup)?;
    if p.fin && !followup {
        let fx = srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_app_invocations SET state = 'done', finished_at = ?2 WHERE id = ?1 AND state = 'running'",
                params![p.inv, now_ms()],
            )?;
            pump(srv, s, &p.app.id)
        })?;
        run_effects(srv, fx);
    }
    let _ = &p.space;
    let mut out = out;
    out["final"] = json!(p.fin && !followup);
    Ok(out)
}

/// `GET /v1/app/posts/{post}` (scope `read`): a post and its comments.
fn read_post(s: &Store, a: &App, post: &str) -> Result<Value> {
    let r: Option<(String, String, String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT space, title, body, author, created_at FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (space, title, body, author, at) = r.context("not found: no such post")?;
    let i = install_of(s, &a.id, &space)?;
    ensure!(
        i.is_some_and(|i| i.scopes.iter().any(|x| x == "read")),
        "forbidden: the app may read only spaces that installed it with the read scope"
    );
    let handle = |id: &str| s.account(id).ok().flatten().map(|x| x.handle);
    let mut q = s.conn().prepare(
        "SELECT id, parent, author, body, created_at FROM comments WHERE post = ?1 AND deleted = 0 ORDER BY path",
    )?;
    let comments = q
        .query_map([post], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, parent, au, body, at)| json!({"id": id, "parent": parent, "author": {"id": au, "handle": handle(&au)}, "body": body, "created_at": at}))
        .collect::<Vec<_>>();
    Ok(
        json!({"post": {"id": post, "space": space, "title": title, "body": body,
              "author": {"id": author, "handle": handle(&author)}, "created_at": at}, "comments": comments}),
    )
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/apps", get(r_list).post(r_create))
        .route("/v1/apps/manifest/check", post(r_check))
        .route("/v1/apps/invoke", post(r_invoke))
        .route("/v1/apps/press", post(r_press))
        .route("/v1/apps/invocations", get(r_mine))
        .route("/v1/apps/invocations/{id}/cancel", post(r_cancel))
        .route("/v1/apps/{id}", get(r_show).put(r_update).delete(r_delete))
        .route("/v1/apps/{id}/rotate", post(r_rotate))
        .route("/v1/apps/{id}/listed", put(r_listed))
        .route("/v1/public/apps", get(r_public_apps))
        .route("/v1/apps/{id}/approve", post(r_approve))
        .route("/v1/apps/{id}/installs", post(r_install))
        .route(
            "/v1/apps/{id}/installs/{space}",
            axum::routing::delete(r_uninstall),
        )
        .route("/v1/spaces/{space}/apps", get(r_space_apps))
        .route("/v1/spaces/{space}/commands", get(r_commands))
        .route("/v1/credits", get(r_credits))
        .route("/v1/credits/grant", post(r_grant))
        .route("/v1/app", get(r_me))
        .route("/v1/app/manifest", put(r_app_manifest))
        .route("/v1/app/interactions", get(r_poll))
        .route("/v1/app/posts/{post}", get(r_read_post))
        .route("/v1/app/spaces/{space}/posts", post(r_app_post))
        .route("/v1/app/scheduled", get(r_app_scheduled))
        .route(
            "/v1/app/scheduled/{id}",
            axum::routing::delete(r_app_unschedule),
        )
        .route("/v1/interactions/{id}", get(r_interaction))
        .route("/v1/interactions/{id}/reply", post(r_reply))
        .route("/v1/interactions/{id}/followup", post(r_followup))
}

async fn r_list(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let all = q.get("all").is_some_and(|v| v == "1" || v == "true");
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, all))).await?,
    ))
}

async fn r_create(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| create(&s2, s, &a.account, &a.device, &b))).await?,
    ))
}

/// Anyone may check a manifest: what a conforming server would make of it.
async fn r_check(Json(b): Json<Value>) -> ApiResult {
    let m = Manifest::from_json(&b["manifest"])?;
    Ok(Json(
        json!({"ok": true, "digest": m.digest(), "handle": m.bot_handle(),
                   "commands": m.commands.iter().map(|c| format!("/{}", c.name)).collect::<Vec<_>>(),
                   "manifest": m}),
    ))
}

async fn r_show(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| show(s, &a.account, &id))).await?,
    ))
}

async fn r_update(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| update(&s2, s, Some(&a.account), &id, &b))).await?,
    ))
}

async fn r_delete(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || {
        let (spaces, client) = s2.with_store(|s| delete(&s2, s, &a.account, &id))?;
        let _ = client.call(&json!({"action": "sync"}));
        for sp in spaces {
            let _ = client.call(&json!({"action": "leave", "space": sp}));
        }
        Ok(())
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

async fn r_listed(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let listed = b["listed"].as_bool().unwrap_or(true);
    let hub = b["hub"].as_bool();
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let mut v = set_listed(s, &a.account, &id, listed)?;
            // The hub's directory too (spec §16.9): only a listed app, and
            // only when its owner asks.
            let want = listed && hub.unwrap_or(crate::hub::listings::app_wanted(s, &id)?);
            crate::hub::listings::want_app(s, &id, want)?;
            v["hub"] = json!(want);
            Ok(v)
        })
    })
    .await?;
    crate::hub::listings::sync_soon(&srv);
    Ok(Json(out))
}

async fn r_public_apps(
    State(srv): State<Shared>,
    Query(f): Query<HashMap<String, String>>,
) -> ApiResult {
    crate::desk::limit("public_apps", 600, 60_000)?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| public_apps(&s2, s, &f))).await?,
    ))
}

async fn r_rotate(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| rotate(s, &a.account, &id))).await?,
    ))
}

async fn r_approve(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| approve(s, &a.account, &id))).await?,
    ))
}

async fn r_install(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| install(s, &a.account, &id, &b))).await?,
    ))
}

async fn r_uninstall(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path((id, space)): Path<(String, String)>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || {
        let client = s2.with_store(|s| uninstall(&s2, s, &a.account, &id, &space))?;
        let _ = client.call(&json!({"action": "sync"}));
        let _ = client.call(&json!({"action": "leave", "space": space}));
        Ok(())
    })
    .await?;
    srv.notify_pub();
    Ok(Json(json!({"ok": true})))
}

async fn r_space_apps(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| space_apps(s, &a.account, &space))).await?,
    ))
}

async fn r_commands(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| commands(s, &a.account, &space))).await?,
    ))
}

async fn r_invoke(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        let p = s2.with_store(|s| prepare_invoke(&s2, s, &a.account, &a.device, &b))?;
        launch(&s2, p)
    })
    .await;
    srv.notify_pub();
    paid(out)
}

async fn r_press(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        let p = s2.with_store(|s| prepare_press(&s2, s, &a.account, &b))?;
        launch(&s2, p)
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_cancel(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        let (out, fx) = s2.with_store(|s| cancel(&s2, s, &a.account, &id))?;
        run_effects(&s2, fx);
        Ok(out)
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_mine(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = q.get("space").cloned();
    Ok(Json(
        blocking(move || srv.with_store(|s| mine(s, &a.account, space.as_deref()))).await?,
    ))
}

async fn r_credits(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let app = q.get("app").cloned().unwrap_or_default();
    Ok(Json(
        blocking(move || srv.with_store(|s| credits(s, &a.account, &app))).await?,
    ))
}

async fn r_grant(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| grant(s, &a.account, &b))).await?,
    ))
}

async fn r_me(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| app_json(s, &a, true))).await?,
    ))
}

async fn r_app_manifest(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| update(&s2, s, None, &a.id, &b))).await?,
    ))
}

async fn r_poll(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    let wait = q
        .get("wait")
        .and_then(|w| w.parse::<u64>().ok())
        .unwrap_or(0)
        .min(55);
    let deadline = std::time::Instant::now() + Duration::from_secs(wait);
    loop {
        let s2 = srv.clone();
        let a2 = a.clone();
        let out = blocking(move || {
            let (out, fx) = s2.with_store(|s| poll_once(&s2, s, &a2))?;
            run_effects(&s2, fx);
            Ok(out)
        })
        .await?;
        if !out.is_empty() || std::time::Instant::now() >= deadline {
            srv.notify_pub();
            return Ok(Json(json!({"interactions": out})));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn r_read_post(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| read_post(s, &a, &post))).await?,
    ))
}

async fn r_app_post(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        let (client, card, files) = s2.with_store(|s| {
            let i = install_of(s, &a.id, &space)?;
            ensure!(
                i.is_some_and(|i| i.scopes.iter().any(|x| x == "post")),
                "forbidden: the app may post only in spaces that installed it with the post scope"
            );
            crate::desk::limit(&format!("ap:{}", a.id), 60, 60_000)?;
            let title = b["title"].as_str().unwrap_or("").to_string();
            let mut b2 = b.clone();
            if !b2["card"].is_object() {
                b2["card"] = json!({"title": title});
            }
            Ok((app_client(&s2, s, &a)?, app_card(s, &a, "app_card", &title, &b2)?, app_files(s, &a, &b["files"])?))
        })?;
        let _ = client.call(&json!({"action": "sync"}));
        let mut req = json!({"action": "post", "space": space, "title": b["title"], "body": b["body"].as_str().unwrap_or(""), "card": card});
        // Later, or again and again (feature `scheduled.repeat`).
        let repeat = b["repeat"].is_object();
        if repeat || !b["at"].is_null() || !b["in_minutes"].is_null() {
            ensure!(
                files.is_empty(),
                "invalid: a message with files can't wait; post it now"
            );
            req["action"] = json!(if repeat { "schedule_repeat" } else { "schedule" });
            for k in ["at", "in_minutes", "repeat", "fill", "even_if_unreachable"] {
                if !b[k].is_null() {
                    req[k] = b[k].clone();
                }
            }
            return client.call(&req);
        }
        if !files.is_empty() {
            req["files"] = json!(files);
        }
        client.call(&req)
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

/// What waits to go out for an app, as `scheduled` lists it.
async fn r_app_scheduled(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    app_call(srv, h, json!({"action": "scheduled"})).await
}

async fn r_app_unschedule(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    app_call(srv, h, json!({"action": "schedule_cancel", "id": id})).await
}

async fn app_call(srv: Shared, h: HeaderMap, req: Value) -> ApiResult {
    let a = app_auth(&srv, &h).await?;
    let out = blocking(move || {
        let client = srv.with_store(|s| app_client(&srv, s, &a))?;
        client.call(&req)
    })
    .await?;
    Ok(Json(out))
}

/// Has the devices of apps with repeating messages sign the next ones, as a
/// person's own devices do when they sync.
pub(crate) fn sign_ahead(srv: &Shared) -> Result<()> {
    let ids: Vec<String> = srv.with_store(|s| {
        Ok(s.conn()
            .prepare(
                "SELECT DISTINCT a.id FROM srv_apps a JOIN srv_scheduled_series x ON x.account = a.account WHERE x.state = 'active'",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    })?;
    for id in ids {
        let r = srv
            .with_store(|s| {
                let a = get_app(s, &id)?;
                app_client(srv, s, &a)
            })
            .and_then(|c| c.call(&json!({"action": "sync"})));
        if let Err(e) = r {
            crate::report!("apps: signing ahead for {id}: {e:#}");
        }
    }
    Ok(())
}

async fn r_interaction(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let tok = bearer(&h).unwrap_or_default();
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                interaction(s, &tok, &id)?;
                payload(&s2, s, &id, None)
            })
        })
        .await?,
    ))
}

async fn r_reply(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    answer(srv, h, id, b, false).await
}

async fn r_followup(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    answer(srv, h, id, b, true).await
}

async fn answer(srv: Shared, h: HeaderMap, id: String, b: Value, followup: bool) -> ApiResult {
    let tok = bearer(&h).unwrap_or_default();
    let s2 = srv.clone();
    let out = blocking(move || reply(&s2, &tok, &id, &b, followup)).await;
    srv.notify_pub();
    match out {
        Err(ApiError(_, m)) if m.starts_with("gone:") => Err(ApiError(StatusCode::GONE, m)),
        Err(ApiError(_, m)) if m.starts_with("payment:") => {
            Err(ApiError(StatusCode::PAYMENT_REQUIRED, m))
        }
        o => Ok(Json(o?)),
    }
}

/// `402` for a command the person can't pay for.
fn paid(r: Result<Value, ApiError>) -> ApiResult {
    match r {
        Err(ApiError(_, m)) if m.starts_with("payment:") => {
            Err(ApiError(StatusCode::PAYMENT_REQUIRED, m))
        }
        r => Ok(Json(r?)),
    }
}

// MARK: mentions (feature apps.mentions)

/// Apps that asked for `mention`, by their bot's account.
fn listening(s: &Store) -> Result<Vec<App>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_apps WHERE state = 'active'"
    ))?;
    let all = q
        .query_map([], app_of)?
        .collect::<rusqlite::Result<Vec<App>>>()?;
    Ok(all
        .into_iter()
        .filter(|a| a.manifest.events.iter().any(|e| e == "mention"))
        .collect())
}

/// What wakes a listening app since the last look: posts and comments
/// that @mention its bot in a space it's installed in, and anything
/// written in a direct message with it. Each becomes an interaction of
/// kind `mention`, made as if its writer had run a command, so their
/// limits and the app's queue hold.
fn mention_wakes(srv: &crate::Server, s: &Store) -> Result<Vec<Pending>> {
    let apps = listening(s)?;
    let down = s.tools_down()?.on;
    let cur: Option<i64> = s.meta_get("apps_mention_seq")?.and_then(|v| v.parse().ok());
    let top: i64 = s.conn().query_row(
        "SELECT max(coalesce((SELECT max(seq) FROM posts), 0), coalesce((SELECT max(seq) FROM comments), 0))",
        [],
        |r| r.get(0),
    )?;
    let Some(cur) = cur.filter(|_| !apps.is_empty() && !down) else {
        // Nothing listens, tools are down, or a first look: start from now.
        s.meta_set("apps_mention_seq", &top.to_string())?;
        return Ok(vec![]);
    };
    // (seq, source, post, parent comment, space, author, words)
    let mut q = s.conn().prepare(
        "SELECT seq, id, id, NULL, space, author, title || char(10) || body FROM posts WHERE seq > ?1 AND deleted = 0
         UNION ALL
         SELECT c.seq, c.id, c.post, c.id, p.space, c.author, c.body FROM comments c JOIN posts p ON p.id = c.post
          WHERE c.seq > ?1 AND c.deleted = 0
         ORDER BY 1 LIMIT 200",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, String, String, Option<String>, String, String, String)> = q
        .query_map([cur], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    let mut last = cur;
    for (seq, source, post, parent, space, author, words) in rows {
        last = seq;
        let named = blastfurnace_proto::text::mentions(&words);
        for a in &apps {
            // Never itself, nor another bot: no loops between agents.
            if author == a.account || s.account(&author)?.is_some_and(|x| x.agent) {
                continue;
            }
            let called = named.contains(&a.handle);
            let dm = dm_space_with(s, a, &space)?;
            if !(called || dm) || scopes_in(s, a, &space)?.is_none() {
                continue;
            }
            let text: String = words.trim().chars().take(4000).collect();
            match record(
                srv,
                s,
                &author,
                a,
                &space,
                Some(&post),
                parent.as_deref(),
                "mention",
                "mention",
                &json!({"text": text}),
                None,
                Some(&source),
                None,
                0,
            ) {
                Ok(p) => out.push(p),
                Err(e) => crate::report!("apps: mention for {}: {e:#}", a.handle),
            }
        }
    }
    s.meta_set("apps_mention_seq", &last.to_string())?;
    Ok(out)
}

/// Finds new mentions and wakes the apps they call, now: how many woke.
pub async fn scan_mentions(srv: &Shared) -> Result<usize> {
    let list = srv.with_store(|s| mention_wakes(srv, s))?;
    let n = list.len();
    for p in list {
        let srv2 = srv.clone();
        match tokio::task::spawn_blocking(move || launch(&srv2, p)).await {
            Ok(Err(e)) => crate::report!("apps: mention: {e:#}"),
            Err(e) => crate::report!("apps: mention: {e}"),
            Ok(Ok(_)) => {}
        }
    }
    Ok(n)
}

/// Looks for mentions every few seconds and wakes the apps they call.
pub fn spawn_mentions(srv: Shared) {
    // Start from what is there when the server starts, so a mention
    // written before the first look still counts.
    if let Err(e) = srv.with_store(|s| {
        if s.meta_get("apps_mention_seq")?.is_none() {
            mention_wakes(&srv, s)?;
        }
        Ok(())
    }) {
        crate::report!("apps: mentions: {e:#}");
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            if let Err(e) = scan_mentions(&srv).await {
                crate::report!("apps: mentions: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinals_and_urls() {
        assert_eq!(ordinal(1), "1st");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(3), "3rd");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(22), "22nd");
        let lan = crate::outbound::Lan::default();
        let ok = |u: &str| crate::outbound::check_url(u, cfg!(debug_assertions), &lan).is_ok();
        assert!(ok("https://kiln.example.com/hook"));
        assert!(!ok("ftp://kiln.example.com/"));
        assert!(!ok("http://kiln.example.com/"));
    }
}
