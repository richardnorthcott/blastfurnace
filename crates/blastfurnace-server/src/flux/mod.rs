// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Flux: links this server (a furnace) with Buzz communities over Nostr.
//!
//! The protocol half (events, BIP-340 keys, relay messages, Flux's event
//! kinds) is the `blastfurnace-flux` crate; this module connects it to the
//! server:
//!
//! - **Keys.** The furnace has its own Nostr key (secp256k1), kept in the
//!   encrypted database and rotatable (`flux_rotate`). Retired keys are kept
//!   so the furnace can still edit and delete what it signed with them.
//! - **Discovery.** It publishes its profile (kind 0), relay list (kind
//!   10002) and a Flux announcement (kind 31640) carrying its company id,
//!   endpoint and an ML-DSA attestation of its Nostr key by the company
//!   key; `GET /v1/company` carries the same, so either side can check the
//!   other without a registry.
//! - **Relays** (`relay`): a WebSocket to each relay in use, NIP-42
//!   authentication, subscriptions, and an outbox that holds events while
//!   a relay is offline.
//! - **FluxLinks**: a Master Smith links a space to a Buzz channel (a
//!   NIP-29 group) on one or more relays, as a forum or a stream; the
//!   channel's admin adds the furnace's key to the channel. Messages,
//!   replies, edits, deletes, reactions, mentions and file links then flow
//!   both ways (`map`).
//! - **Identity links**: a person signs a Nostr event naming their account
//!   (kind 31641); the furnace answers with its company key's ML-DSA
//!   attestation of their key (kind 31642).
//! - **Approvals** from Buzz are classical-signed (Schnorr): they are
//!   recorded as such and never satisfy an action the space's
//!   ApprovalPolicy keeps for a native (ML-DSA) approval.
//! - **Node mode** (`--flux-node`): the server runs beside a Buzz relay as
//!   a bot member and links every channel whose admins add it.

mod map;
mod relay;

use crate::forge::clip;
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_flux::{bech32, flux, now_secs, Event, Keys, Unsigned};
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_flux_links(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    relays TEXT NOT NULL,
    grp TEXT NOT NULL,
    grp_name TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL,
    state TEXT NOT NULL,
    outbound INTEGER NOT NULL DEFAULT 1,
    since INTEGER NOT NULL,
    node INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    last_event INTEGER,
    refused INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_flux_links_space ON srv_flux_links(space);
CREATE TABLE IF NOT EXISTS srv_flux_items(
    event TEXT PRIMARY KEY,
    link TEXT NOT NULL,
    dir TEXT NOT NULL,
    kind INTEGER NOT NULL,
    pubkey TEXT NOT NULL,
    post TEXT,
    comment TEXT,
    target TEXT,
    emoji TEXT,
    sig TEXT NOT NULL,
    raw TEXT NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_flux_items_post ON srv_flux_items(post);
CREATE INDEX IF NOT EXISTS srv_flux_items_comment ON srv_flux_items(comment);
CREATE INDEX IF NOT EXISTS srv_flux_items_target ON srv_flux_items(target);
CREATE TABLE IF NOT EXISTS srv_flux_seen(
    event TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_flux_outbox(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    relay TEXT NOT NULL,
    event TEXT NOT NULL,
    raw TEXT NOT NULL,
    link TEXT,
    state TEXT NOT NULL,
    error TEXT,
    tries INTEGER NOT NULL DEFAULT 0,
    sent_at INTEGER,
    created_at INTEGER NOT NULL,
    UNIQUE(relay, event)
);
CREATE TABLE IF NOT EXISTS srv_flux_parked(
    event TEXT PRIMARY KEY,
    relay TEXT NOT NULL,
    waits_for TEXT NOT NULL,
    raw TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_flux_parked_waits ON srv_flux_parked(waits_for);
CREATE TABLE IF NOT EXISTS srv_flux_days(
    link TEXT NOT NULL,
    day TEXT NOT NULL,
    post TEXT NOT NULL,
    PRIMARY KEY(link, day)
);
CREATE TABLE IF NOT EXISTS srv_flux_people(
    pubkey TEXT PRIMARY KEY,
    name TEXT NOT NULL DEFAULT '',
    picture TEXT,
    fetched_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_flux_identities(
    pubkey TEXT PRIMARY KEY,
    account TEXT NOT NULL UNIQUE,
    claim TEXT NOT NULL,
    attestation TEXT NOT NULL,
    linked_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_flux_challenges(
    account TEXT PRIMARY KEY,
    challenge TEXT NOT NULL UNIQUE,
    until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_flux_groups(
    relay TEXT NOT NULL,
    grp TEXT NOT NULL,
    name TEXT,
    mode TEXT,
    admins TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY(relay, grp)
);
CREATE TABLE IF NOT EXISTS srv_flux_relays(
    url TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    self_pubkey TEXT,
    authed INTEGER NOT NULL DEFAULT 0,
    refused INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    last_event INTEGER
);
CREATE TABLE IF NOT EXISTS srv_flux_policy(
    space TEXT PRIMARY KEY,
    policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_flux_requests(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    link TEXT NOT NULL,
    action TEXT NOT NULL,
    native INTEGER NOT NULL,
    event TEXT NOT NULL,
    summary TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_flux_requests_event ON srv_flux_requests(event);
CREATE TABLE IF NOT EXISTS srv_flux_approvals(
    event TEXT PRIMARY KEY,
    request TEXT NOT NULL,
    pubkey TEXT NOT NULL,
    account TEXT,
    approve INTEGER NOT NULL,
    assurance TEXT NOT NULL,
    counts INTEGER NOT NULL,
    reason TEXT NOT NULL,
    sig TEXT NOT NULL,
    raw TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

/// Relays one link may use.
const MAX_RELAYS: usize = 8;
/// An identity challenge lasts this long.
const CHALLENGE_MS: i64 = 30 * 60 * 1000;
/// How Buzz approvals are marked.
pub const CLASSICAL: &str = "classical-signed";

// MARK: keys

/// The furnace's Nostr key, made on first use and kept (hex) in the
/// encrypted database.
pub(crate) fn keys(s: &Store) -> Result<Keys> {
    if let Some(h) = s.meta_get("flux_key")? {
        return Keys::from_secret_hex(&h);
    }
    let k = Keys::generate();
    s.meta_set("flux_key", &hex::encode(&k.secret_bytes()[..]))?;
    Ok(k)
}

/// Keys retired by rotation, newest first.
fn old_keys(s: &Store) -> Result<Vec<Keys>> {
    let v: Vec<String> = s
        .meta_get("flux_old_keys")?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    Ok(v.iter()
        .filter_map(|h| Keys::from_secret_hex(h).ok())
        .collect())
}

/// Every key the furnace has signed with: current first.
pub(crate) fn my_pubkeys(s: &Store) -> Result<Vec<String>> {
    let mut v = vec![keys(s)?.public_hex()];
    v.extend(old_keys(s)?.iter().map(Keys::public_hex));
    Ok(v)
}

/// The key that signed `pubkey`'s events, if it was ours.
pub(crate) fn signer(s: &Store, pubkey: &str) -> Result<Option<Keys>> {
    let k = keys(s)?;
    if k.public_hex() == pubkey {
        return Ok(Some(k));
    }
    Ok(old_keys(s)?.into_iter().find(|k| k.public_hex() == pubkey))
}

/// A new Nostr key for the furnace (server admins). Links go back to
/// pending until each channel's admin adds the new key.
pub fn rotate(srv: &Shared, actor: &str) -> Result<Value> {
    let out = srv.with_store(|s| {
        ensure!(
            db::is_admin(s, actor)?,
            "forbidden: server admins rotate the furnace's Nostr key"
        );
        let old = keys(s)?;
        let mut list: Vec<String> = s
            .meta_get("flux_old_keys")?
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        list.insert(0, hex::encode(&old.secret_bytes()[..]));
        list.truncate(16);
        s.meta_set("flux_old_keys", &serde_json::to_string(&list)?)?;
        let k = Keys::generate();
        s.meta_set("flux_key", &hex::encode(&k.secret_bytes()[..]))?;
        s.conn().execute(
            "UPDATE srv_flux_links SET state = 'pending' WHERE state = 'active' AND node = 0",
            [],
        )?;
        db::audit(
            s,
            actor,
            "flux_key_rotated",
            &format!("{} -> {}", old.public_hex(), k.public_hex()),
        )?;
        Ok(json!({"pubkey": k.public_hex(), "npub": k.npub(), "previous": old.npub()}))
    })?;
    publish_discovery(srv);
    relay::restart_all(srv);
    Ok(out)
}

// MARK: node mode

/// The relay this server runs beside as a Flux node, if any.
pub(crate) fn node(s: &Store) -> Option<String> {
    s.meta_get("flux_node")
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

/// Turns node mode on (beside `relay`) or off (`None`). The `--flux-node`
/// flag and `flux_node` both end here.
pub fn set_node(srv: &Shared, relay: Option<&str>) -> Result<Option<String>> {
    let r = match relay.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => Some(relay_url(r)?),
        None => None,
    };
    srv.with_store(|s| {
        s.meta_set("flux_node", r.as_deref().unwrap_or(""))?;
        Ok(())
    })?;
    Ok(r)
}

// MARK: links

#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub id: String,
    pub space: String,
    pub relays: Vec<String>,
    pub grp: String,
    pub grp_name: String,
    pub mode: String,
    pub state: String,
    pub outbound: bool,
    pub since: i64,
    pub node: bool,
}

const LINK_COLS: &str = "id, space, relays, grp, grp_name, mode, state, outbound, since, node";

fn link_of(r: &rusqlite::Row) -> rusqlite::Result<Link> {
    Ok(Link {
        id: r.get(0)?,
        space: r.get(1)?,
        relays: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        grp: r.get(3)?,
        grp_name: r.get(4)?,
        mode: r.get(5)?,
        state: r.get(6)?,
        outbound: r.get(7)?,
        since: r.get(8)?,
        node: r.get(9)?,
    })
}

pub(crate) fn link_by_id(s: &Store, id: &str) -> Result<Link> {
    s.conn()
        .query_row(
            &format!("SELECT {LINK_COLS} FROM srv_flux_links WHERE id = ?1"),
            [id],
            link_of,
        )
        .optional()?
        .context("not found: no such Flux link")
}

/// The link for a group on a relay.
pub(crate) fn link_for(s: &Store, relay: &str, grp: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT {LINK_COLS} FROM srv_flux_links l WHERE grp = ?2
                 AND EXISTS (SELECT 1 FROM json_each(l.relays) WHERE value = ?1)
                 ORDER BY created_at LIMIT 1"
            ),
            params![relay, grp],
            link_of,
        )
        .optional()?)
}

/// Links that read from a relay (removed ones don't).
pub(crate) fn links_on(s: &Store, relay: &str) -> Result<Vec<Link>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {LINK_COLS} FROM srv_flux_links l WHERE state != 'removed'
         AND EXISTS (SELECT 1 FROM json_each(l.relays) WHERE value = ?1) ORDER BY created_at"
    ))?;
    let v = q.query_map([relay], link_of)?.collect::<Result<_, _>>()?;
    Ok(v)
}

fn all_links(s: &Store) -> Result<Vec<Link>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {LINK_COLS} FROM srv_flux_links ORDER BY created_at"
    ))?;
    let v = q.query_map([], link_of)?.collect::<Result<_, _>>()?;
    Ok(v)
}

/// Every relay the furnace keeps a connection to.
pub(crate) fn wanted_relays(s: &Store) -> Result<Vec<String>> {
    let mut v: Vec<String> = vec![];
    if let Some(n) = node(s) {
        v.push(n);
    }
    for l in all_links(s)? {
        if l.state == "removed" {
            continue;
        }
        for r in l.relays {
            if !v.contains(&r) {
                v.push(r);
            }
        }
    }
    Ok(v)
}

/// A relay's address, normalised: `wss://host[:port][/path]`, lower-case
/// scheme and host, no trailing slash. `ws://` only to this machine (a
/// relay beside the server), or to 127.0.0.1 in debug builds (tests).
pub(crate) fn relay_url(u: &str) -> Result<String> {
    let u = u.trim().trim_end_matches('/');
    let (scheme, rest) = u
        .split_once("://")
        .context("invalid: a relay address starts with wss://")?;
    let scheme = scheme.to_ascii_lowercase();
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = host.to_ascii_lowercase();
    ensure!(
        !host.is_empty()
            && host.len() <= 253
            && !host.contains(['@', ' ', '?', '#'])
            && !path.contains([' ', '#']),
        "invalid: odd relay address"
    );
    let out = format!("{scheme}://{host}{path}");
    ensure!(out.len() <= 300, "invalid: relay address too long");
    match scheme.as_str() {
        "wss" => Ok(out),
        "ws" if crate::slack::ws::loopback(&out)
            || (cfg!(debug_assertions) && host.starts_with("127.0.0.1:")) =>
        {
            Ok(out)
        }
        _ => anyhow::bail!("invalid: relays are reached with wss:// (ws:// only to this machine)"),
    }
}

fn valid_group(g: &str) -> bool {
    !g.is_empty() && g.len() <= 128 && g.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

#[derive(Debug, Deserialize)]
pub struct LinkReq {
    pub space: String,
    /// Relay addresses (`wss://…`); a list or a comma-separated string.
    pub relays: Value,
    /// The Buzz channel: its NIP-29 group id (`h` tag).
    pub group: String,
    /// `forum` (root events are posts) or `stream` (a chat).
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub outbound: Option<bool>,
    /// Read this many hours of history when linking (default 0, at most 720).
    #[serde(default)]
    pub backfill_hours: Option<i64>,
}

/// A Master Smith (server admin) links a space to a Buzz channel. The
/// link stays `pending` until the channel's admin adds the furnace's key
/// (seen as a NIP-29 put-user or member list naming it, or a relay
/// accepting the furnace's message), then `active`.
pub fn link(srv: &Shared, actor: &str, req: &LinkReq) -> Result<Value> {
    let relays: Vec<String> = match &req.relays {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(s) => s
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => vec![],
    };
    ensure!(
        !relays.is_empty() && relays.len() <= MAX_RELAYS,
        "invalid: name 1 to {MAX_RELAYS} relays (wss://…)"
    );
    let mut rs: Vec<String> = vec![];
    for r in relays {
        let r = relay_url(&r)?;
        if !rs.contains(&r) {
            rs.push(r);
        }
    }
    let grp = req.group.trim().to_string();
    ensure!(
        valid_group(&grp),
        "invalid: group is the Buzz channel's id (its h tag)"
    );
    let mode = req.mode.as_deref().unwrap_or("forum");
    ensure!(
        matches!(mode, "forum" | "stream"),
        "invalid: mode is forum or stream"
    );
    let back = req.backfill_hours.unwrap_or(0).clamp(0, 720);
    let out = srv.with_store(|s| {
        ensure!(
            db::is_admin(s, actor)?,
            "forbidden: a Master Smith (server admin) links spaces to Buzz"
        );
        ensure!(
            s.conn()
                .query_row("SELECT 1 FROM spaces WHERE id = ?1", [&req.space], |_| Ok(()))
                .optional()?
                .is_some(),
            "not found: no such space"
        );
        ensure!(
            s.role(&req.space, &srv.bot.account)?.is_some(),
            "add @furnace to the space as an agent first; it signs what comes from Buzz"
        );
        for r in &rs {
            if let Some(old) = link_for(s, r, &grp)? {
                ensure!(
                    old.space == req.space && old.state == "removed",
                    "invalid: that channel is already linked (link {})",
                    old.id
                );
            }
        }
        let id = new_id("fl");
        let since = now_secs() as i64 - back * 3600;
        let name = clip(req.name.as_deref().unwrap_or("").trim(), 80);
        s.conn().execute(
            "INSERT INTO srv_flux_links(id, space, relays, grp, grp_name, mode, state, outbound, since, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9, ?10)",
            params![id, req.space, serde_json::to_string(&rs)?, grp, name, mode, req.outbound.unwrap_or(true), since, actor, now_ms()],
        )?;
        db::audit(s, actor, "flux_linked", &format!("{id} {} {grp}", req.space))?;
        let k = keys(s)?;
        Ok(json!({
            "id": id, "space": req.space, "relays": rs, "group": grp, "mode": mode,
            "state": "pending", "outbound": req.outbound.unwrap_or(true),
            "furnace": {"pubkey": k.public_hex(), "npub": k.npub()},
            "next": format!(
                "A Buzz admin of the channel adds the furnace's key ({}) to it as a bot member; the link turns active when the relay accepts it.",
                k.npub()
            ),
        }))
    })?;
    publish_discovery(srv);
    relay::sync(srv);
    Ok(out)
}

fn link_json(s: &Store, l: &Link) -> Result<Value> {
    let (error, last, refused, by, at): (Option<String>, Option<i64>, i64, String, i64) =
        s.conn().query_row(
            "SELECT error, last_event, refused, created_by, created_at FROM srv_flux_links WHERE id = ?1",
            [&l.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let queued: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_flux_outbox WHERE link = ?1 AND state = 'queued'",
        [&l.id],
        |r| r.get(0),
    )?;
    let items: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_flux_items WHERE link = ?1",
        [&l.id],
        |r| r.get(0),
    )?;
    Ok(json!({
        "id": l.id, "space": l.space, "relays": l.relays, "group": l.group_name_or_id(),
        "group_id": l.grp, "mode": l.mode, "state": l.state, "outbound": l.outbound,
        "node": l.node, "error": error, "last_event": last, "refused": refused,
        "queued": queued, "bridged": items, "created_by": by, "created_at": at,
    }))
}

impl Link {
    fn group_name_or_id(&self) -> &str {
        if self.grp_name.is_empty() {
            &self.grp
        } else {
            &self.grp_name
        }
    }

    /// `#name` for cards.
    pub(crate) fn channel(&self) -> String {
        format!("#{}", self.group_name_or_id())
    }
}

pub fn links(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let mut out = vec![];
    for l in all_links(s)? {
        if space.is_some_and(|sp| sp != l.space) {
            continue;
        }
        if !admin && s.role(&l.space, account)?.is_none() {
            continue;
        }
        out.push(link_json(s, &l)?);
    }
    Ok(Value::Array(out))
}

/// Stops bridging (Master Smiths, or the space's admins); posts stay.
pub fn unlink(srv: &Shared, actor: &str, id: &str) -> Result<()> {
    srv.with_store(|s| {
        let l = link_by_id(s, id)?;
        ensure!(
            db::is_admin(s, actor)?
                || matches!(s.role(&l.space, actor)?.as_deref(), Some("owner" | "admin")),
            "forbidden: Master Smiths and space admins unlink"
        );
        s.conn()
            .execute("DELETE FROM srv_flux_links WHERE id = ?1", [id])?;
        s.conn()
            .execute("DELETE FROM srv_flux_outbox WHERE link = ?1", [id])?;
        db::audit(s, actor, "flux_unlinked", id)?;
        Ok(())
    })?;
    relay::sync(srv);
    Ok(())
}

// MARK: status and discovery

/// A relay's state, key, sign-in, refusals, error and last event.
type RelayRow = (
    String,
    Option<String>,
    bool,
    i64,
    Option<String>,
    Option<i64>,
);

pub fn status(srv: &Shared, s: &Store, account: &str) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let k = keys(s)?;
    let mut relays = vec![];
    for url in wanted_relays(s)? {
        let row: Option<RelayRow> = s
            .conn()
            .query_row(
                "SELECT state, self_pubkey, authed, refused, error, last_event FROM srv_flux_relays WHERE url = ?1",
                [&url],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let (queued, failed): (i64, i64) = s.conn().query_row(
            "SELECT count(CASE WHEN state = 'queued' THEN 1 END), count(CASE WHEN state = 'failed' THEN 1 END)
             FROM srv_flux_outbox WHERE relay = ?1",
            [&url],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (state, me, authed, refused, error, last) =
            row.unwrap_or(("connecting".into(), None, false, 0, None, None));
        let mut v = json!({
            "url": url, "state": state, "authed": authed, "queued": queued, "failed": failed,
            "refused": refused, "last_event": last, "relay_pubkey": me,
        });
        if admin {
            v["error"] = json!(error);
        }
        relays.push(v);
    }
    let links: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM srv_flux_links", [], |r| r.get(0))?;
    let ann = s
        .meta_get("flux_announcement")?
        .and_then(|j| serde_json::from_str::<Value>(&j).ok());
    Ok(json!({
        "enabled": true,
        "pubkey": k.public_hex(),
        "npub": k.npub(),
        "company": crate::dht::company_id(s)?,
        "endpoint": srv.config.public_url,
        "node": node(s),
        "relays": relays,
        "links": links,
        "announcement": ann.as_ref().map(|a| a["id"].clone()),
    }))
}

/// What `GET /v1/company` adds about Flux: the furnace's Nostr key, its
/// relays and its signed announcement (whose ML-DSA attestation binds the
/// key to the company). Nothing until Flux has been used.
pub fn public_record(s: &Store) -> Option<Value> {
    s.meta_get("flux_key").ok().flatten()?;
    let k = keys(s).ok()?;
    let relays = wanted_relays(s).ok()?;
    let ann = s
        .meta_get("flux_announcement")
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok());
    Some(json!({
        "pubkey": k.public_hex(), "npub": k.npub(), "relays": relays, "announcement": ann,
    }))
}

/// Signs and queues the furnace's profile, relay list and announcement to
/// every relay in use. On a hidden server (`unlisted`) the profile leaves
/// the address out, and an announcement made before is deleted.
pub(crate) fn publish_discovery(srv: &Shared) {
    let r = srv.with_store(|s| {
        let relays = wanted_relays(s)?;
        if relays.is_empty() {
            return Ok(());
        }
        let k = keys(s)?;
        let now = now_secs();
        let company = crate::dht::company_id(s)?;
        let ck = crate::dht::company_key(s)?;
        let hidden = srv.hidden();
        let endpoint = if hidden {
            String::new()
        } else {
            srv.config.public_url.trim_end_matches('/').to_string()
        };
        let att = flux::Attestation::new(&ck, "furnace", &k.public_hex(), None, now);
        let mut evs = vec![
            flux::profile(
                &srv.config.name,
                &format!("Blastfurnace server {company}, linked through Flux."),
                &endpoint,
                now,
            )
            .sign(&k),
            flux::relay_list(&relays, now).sign(&k),
        ];
        if hidden {
            let old = s
                .meta_get("flux_announcement")?
                .and_then(|j| serde_json::from_str::<Value>(&j).ok());
            if let Some(id) = old.as_ref().and_then(|v| v["id"].as_str()) {
                // Not sent where it still waits to be.
                s.conn().execute(
                    "DELETE FROM srv_flux_outbox WHERE event = ?1 AND state = 'queued'",
                    [id],
                )?;
                // NIP-09: asks each relay to delete it.
                evs.push(
                    Unsigned::new(5, "", now)
                        .tag(&["e", id])
                        .tag(&[
                            "a",
                            &format!(
                                "{}:{}:{company}",
                                blastfurnace_flux::kind::FLUX_ANNOUNCEMENT,
                                k.public_hex()
                            ),
                        ])
                        .tag(&["k", &blastfurnace_flux::kind::FLUX_ANNOUNCEMENT.to_string()])
                        .sign(&k),
                );
            }
            s.meta_delete("flux_announcement")?;
        } else {
            let ann = flux::announcement(&srv.config.name, &company, &endpoint, &relays, &att, now)
                .sign(&k);
            s.meta_set("flux_announcement", &ann.to_json())?;
            evs.push(ann);
        }
        for ev in &evs {
            for r in &relays {
                relay::enqueue(s, r, ev, None)?;
            }
        }
        Ok(())
    });
    if let Err(e) = r {
        crate::report!("flux: couldn't publish the announcement: {e:#}");
    }
}

// MARK: identity links

/// Starts an identity link: a one-time challenge and the claim to sign
/// with your Nostr key (in Buzz, say). `unlink` forgets your key instead.
pub fn identity_start(srv: &Shared, account: &str, unlink: bool) -> Result<Value> {
    srv.with_store(|s| {
        if unlink {
            s.conn()
                .execute("DELETE FROM srv_flux_identities WHERE account = ?1", [account])?;
            db::audit(s, account, "flux_identity_unlinked", account)?;
            return Ok(json!({"unlinked": true}));
        }
        let challenge = format!("flux-{}", &new_id("x")[2..]);
        let until = now_ms() + CHALLENGE_MS;
        s.conn().execute(
            "INSERT INTO srv_flux_challenges(account, challenge, until) VALUES (?1, ?2, ?3)
             ON CONFLICT(account) DO UPDATE SET challenge = excluded.challenge, until = excluded.until",
            params![account, challenge, until],
        )?;
        let company = crate::dht::company_id(s)?;
        let k = keys(s)?;
        let t = flux::identity_claim(&company, account, &k.public_hex(), &challenge, now_secs());
        Ok(json!({
            "challenge": challenge,
            "expires_at": until,
            "company": company,
            "account": account,
            "furnace": {"pubkey": k.public_hex(), "npub": k.npub()},
            "template": {"kind": t.kind, "created_at": t.created_at, "tags": t.tags, "content": t.content},
            "how": "Sign this event with your Nostr key (Buzz's Link yourself does it), then send it with flux_identity_finish, or publish it to a linked relay.",
        }))
    })
}

/// Finishes an identity link with the person's signed claim (kind 31641):
/// checks it, then signs the furnace's ML-DSA attestation of their key and
/// publishes it (kind 31642).
pub fn identity_finish(srv: &Shared, account: &str, ev: &Event) -> Result<Value> {
    let out = srv.with_store(|s| finish_claim(s, account, ev))?;
    relay::sync(srv);
    Ok(out)
}

/// Checks a claim for `account` and records the link (no I/O; the
/// attestation is queued for every relay in use).
pub(crate) fn finish_claim(s: &Store, account: &str, ev: &Event) -> Result<Value> {
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT challenge, until FROM srv_flux_challenges WHERE account = ?1",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (challenge, until) = row.context("invalid: start with flux_identity_start")?;
    ensure!(
        until > now_ms(),
        "invalid: the challenge expired; start again"
    );
    let company = crate::dht::company_id(s)?;
    let k = keys(s)?;
    flux::check_identity_claim(
        ev,
        &company,
        account,
        &k.public_hex(),
        &challenge,
        now_secs(),
    )
    .map_err(|e| anyhow::anyhow!("invalid: {e:#}"))?;
    let ck = crate::dht::company_key(s)?;
    let att = flux::Attestation::new(&ck, "identity", &ev.pubkey, Some(account), now_secs());
    let pub_ev = flux::identity_attestation(&att, &ev.id, now_secs()).sign(&k);
    s.conn().execute(
        "DELETE FROM srv_flux_identities WHERE account = ?1 OR pubkey = ?2",
        params![account, ev.pubkey],
    )?;
    s.conn().execute(
        "INSERT INTO srv_flux_identities(pubkey, account, claim, attestation, linked_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![ev.pubkey, account, ev.to_json(), serde_json::to_string(&att)?, now_ms()],
    )?;
    s.conn().execute(
        "DELETE FROM srv_flux_challenges WHERE account = ?1",
        [account],
    )?;
    db::audit(s, account, "flux_identity_linked", &ev.pubkey)?;
    // The claim itself isn't republished: relays take events only from the
    // key that signed in (NIP-42); the attestation names it (e tag).
    for r in wanted_relays(s)? {
        relay::enqueue(s, &r, &pub_ev, None)?;
    }
    Ok(json!({
        "pubkey": ev.pubkey,
        "npub": bech32::npub(&ev.pubkey),
        "account": account,
        "attestation": att,
        "event": pub_ev.id,
    }))
}

/// The account a Nostr key is linked to.
pub(crate) fn account_of(s: &Store, pubkey: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT account FROM srv_flux_identities WHERE pubkey = ?1",
            [pubkey],
            |r| r.get(0),
        )
        .optional()?)
}

/// The Nostr key linked to an account.
pub(crate) fn pubkey_of(s: &Store, account: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT pubkey FROM srv_flux_identities WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?)
}

// MARK: approvals

/// Which approvals a space accepts from Buzz. Buzz approvals are Schnorr
/// signatures, so by default release, merge to main, money and deletes
/// need a native (ML-DSA) approval in Blastfurnace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPolicy {
    /// Whether approvals from Buzz count at all.
    pub buzz: bool,
    /// Actions that need a native approval whatever Buzz says.
    pub native_only: Vec<String>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self {
            buzz: true,
            native_only: ["release", "merge_main", "money", "delete"]
                .map(str::to_string)
                .to_vec(),
        }
    }
}

impl ApprovalPolicy {
    pub fn needs_native(&self, action: &str) -> bool {
        !self.buzz || self.native_only.iter().any(|a| a == action)
    }
}

fn action_word(a: &str) -> Result<String> {
    let a = a.trim().to_ascii_lowercase();
    ensure!(
        !a.is_empty()
            && a.len() <= 40
            && a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'),
        "invalid: an action is a word such as release, merge_main, money, delete or deploy"
    );
    Ok(a)
}

pub fn policy(s: &Store, space: &str) -> Result<ApprovalPolicy> {
    Ok(s.conn()
        .query_row(
            "SELECT policy FROM srv_flux_policy WHERE space = ?1",
            [space],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default())
}

#[derive(Debug, Deserialize)]
pub struct PolicyReq {
    pub space: String,
    #[serde(default)]
    pub buzz: Option<bool>,
    #[serde(default)]
    pub native_only: Option<Vec<String>>,
}

/// Reads, or (space admins) changes, a space's ApprovalPolicy.
pub fn set_policy(s: &Store, actor: &str, req: &PolicyReq) -> Result<Value> {
    ensure!(
        s.role(&req.space, actor)?.is_some() || db::is_admin(s, actor)?,
        "forbidden: not a member of that space"
    );
    let mut p = policy(s, &req.space)?;
    if req.buzz.is_some() || req.native_only.is_some() {
        ensure!(
            matches!(
                s.role(&req.space, actor)?.as_deref(),
                Some("owner" | "admin")
            ) || db::is_admin(s, actor)?,
            "forbidden: space admins set the approval policy"
        );
        if let Some(b) = req.buzz {
            p.buzz = b;
        }
        if let Some(n) = &req.native_only {
            ensure!(n.len() <= 50, "invalid: at most 50 actions");
            p.native_only = n.iter().map(|a| action_word(a)).collect::<Result<_>>()?;
            p.native_only.sort();
            p.native_only.dedup();
        }
        s.conn().execute(
            "INSERT INTO srv_flux_policy(space, policy) VALUES (?1, ?2)
             ON CONFLICT(space) DO UPDATE SET policy = excluded.policy",
            params![req.space, serde_json::to_string(&p)?],
        )?;
        db::audit(
            s,
            actor,
            "flux_policy",
            &format!("{} {}", req.space, serde_json::to_string(&p)?),
        )?;
    }
    Ok(json!({"space": req.space, "policy": p}))
}

#[derive(Debug, Deserialize)]
pub struct ApprovalReq {
    pub post: String,
    pub action: String,
    #[serde(default)]
    pub summary: Option<String>,
}

/// Asks the post's linked channel for an approval (kind 4640). Reviewers
/// and up ask.
pub fn request_approval(srv: &Shared, actor: &str, req: &ApprovalReq) -> Result<Value> {
    let out = srv.with_store(|s| {
        let (space, title): (String, String) = s
            .conn()
            .query_row(
                "SELECT space, title FROM posts WHERE id = ?1 AND deleted = 0",
                [&req.post],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("not found: no such post")?;
        ensure!(
            matches!(s.role(&space, actor)?.as_deref(), Some("owner" | "admin" | "reviewer")),
            "forbidden: reviewers and admins ask for approvals"
        );
        let action = action_word(&req.action)?;
        let l = map::link_of_post(s, &req.post)?
            .context("invalid: this post's space isn't linked to Buzz")?;
        let native = policy(s, &space)?.needs_native(&action);
        let id = new_id("fa");
        let summary = clip(
            req.summary.as_deref().filter(|x| !x.trim().is_empty()).unwrap_or(&title),
            2000,
        );
        let k = keys(s)?;
        let company = crate::dht::company_id(s)?;
        let text = if native {
            format!("Approval asked: {action} — {summary}\n\nThis needs an approval in Blastfurnace itself; answers from Buzz are recorded but don't count.")
        } else {
            format!("Approval asked: {action} — {summary}\n\nAnswer with a Flux approval (approve or reject).")
        };
        let ev = flux::approval_request(&l.grp, &company, &id, &action, &text, native, now_secs()).sign(&k);
        s.conn().execute(
            "INSERT INTO srv_flux_requests(id, space, post, link, action, native, event, summary, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![id, space, req.post, l.id, action, native, ev.id, summary, actor, now_ms()],
        )?;
        for r in &l.relays {
            relay::enqueue(s, r, &ev, Some(&l.id))?;
        }
        Ok(json!({"request": id, "event": ev.id, "action": action, "native": native, "link": l.id}))
    })?;
    relay::sync(srv);
    Ok(out)
}

/// Approvals recorded for a request or a post.
pub fn approvals(
    s: &Store,
    account: &str,
    request: Option<&str>,
    post: Option<&str>,
) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT r.id, r.space, r.post, r.action, r.native, r.event, a.event, a.pubkey, a.account, a.approve, a.assurance, a.counts, a.reason, a.sig, a.at
         FROM srv_flux_requests r LEFT JOIN srv_flux_approvals a ON a.request = r.id
         WHERE (?1 IS NULL OR r.id = ?1) AND (?2 IS NULL OR r.post = ?2) ORDER BY r.created_at, a.at",
    )?;
    let rows = q
        .query_map(params![request, post], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                json!({
                    "request": r.get::<_, String>(0)?, "post": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?, "native": r.get::<_, bool>(4)?,
                    "request_event": r.get::<_, String>(5)?,
                    "event": r.get::<_, Option<String>>(6)?,
                    "pubkey": r.get::<_, Option<String>>(7)?,
                    "account": r.get::<_, Option<String>>(8)?,
                    "approve": r.get::<_, Option<bool>>(9)?,
                    "assurance": r.get::<_, Option<String>>(10)?,
                    "satisfies": r.get::<_, Option<bool>>(11)?.unwrap_or(false),
                    "reason": r.get::<_, Option<String>>(12)?,
                    "sig": r.get::<_, Option<String>>(13)?,
                    "at": r.get::<_, Option<i64>>(14)?,
                }),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for (_, space, v) in rows {
        if s.role(&space, account)?.is_some() || db::is_admin(s, account)? {
            out.push(v);
        }
    }
    Ok(Value::Array(out))
}

/// Whether Buzz approvals satisfy a request: some linked person approved,
/// and the action doesn't need a native approval. Code that gates an
/// action on an approval asks this; a `false` means "approve in
/// Blastfurnace".
pub fn buzz_approved(s: &Store, request: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_flux_approvals WHERE request = ?1 AND approve = 1 AND counts = 1 LIMIT 1",
            [request],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

// MARK: spawn

/// Starts Flux: relay connections for every link (and the node's relay),
/// the announcement, and the outbound loop.
pub fn spawn(srv: Shared) {
    let used = srv
        .with_store(|s| Ok(!wanted_relays(s)?.is_empty()))
        .unwrap_or(false);
    if used {
        publish_discovery(&srv);
        relay::sync(&srv);
    }
    map::spawn_outbound(srv);
}

// MARK: HTTP

#[derive(Deserialize)]
struct SpaceQ {
    #[serde(default)]
    space: Option<String>,
}

#[derive(Deserialize)]
struct NodeB {
    #[serde(default)]
    relay: Option<String>,
}

#[derive(Deserialize)]
struct StartB {
    #[serde(default)]
    unlink: bool,
}

#[derive(Deserialize)]
struct FinishB {
    event: Value,
}

#[derive(Deserialize)]
struct ApprovalsQ {
    #[serde(default)]
    request: Option<String>,
    #[serde(default)]
    post: Option<String>,
}

async fn status_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| status(&s2, s, &a.account))).await?,
    ))
}

async fn rotate_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(rotate(&srv, &a.account)?))
}

async fn node_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NodeB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let ok = srv.with_store(|s| db::is_admin(s, &a.account))?;
    if !ok {
        return Err(anyhow::anyhow!("forbidden: server admins set node mode").into());
    }
    let r = set_node(&srv, b.relay.as_deref())?;
    srv.with_store(|s| db::audit(s, &a.account, "flux_node", r.as_deref().unwrap_or("off")))?;
    publish_discovery(&srv);
    relay::sync(&srv);
    Ok(Json(json!({"node": r})))
}

async fn link_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(link(&srv, &a.account, &b)?))
}

async fn links_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| links(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn unlink_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    unlink(&srv, &a.account, &id)?;
    Ok(Json(json!({"ok": true})))
}

async fn start_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<StartB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(identity_start(&srv, &a.account, b.unlink)?))
}

async fn finish_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<FinishB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let ev: Event = match &b.event {
        Value::String(s) => serde_json::from_str(s),
        v => serde_json::from_value(v.clone()),
    }
    .map_err(|e| anyhow::anyhow!("invalid: event isn't a Nostr event: {e}"))?;
    Ok(Json(identity_finish(&srv, &a.account, &ev)?))
}

async fn policy_get(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = q.space.unwrap_or_default();
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                set_policy(
                    s,
                    &a.account,
                    &PolicyReq {
                        space,
                        buzz: None,
                        native_only: None,
                    },
                )
            })
        })
        .await?,
    ))
}

async fn policy_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<PolicyReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_policy(s, &a.account, &b))).await?,
    ))
}

async fn request_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ApprovalReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(request_approval(&srv, &a.account, &b)?))
}

async fn approvals_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ApprovalsQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| approvals(s, &a.account, q.request.as_deref(), q.post.as_deref()))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/flux", get(status_route))
        .route("/v1/flux/rotate", post(rotate_route))
        .route("/v1/flux/node", put(node_route))
        .route("/v1/flux/links", get(links_route).post(link_route))
        .route("/v1/flux/links/{id}", delete(unlink_route))
        .route("/v1/flux/identity/start", post(start_route))
        .route("/v1/flux/identity/finish", post(finish_route))
        .route("/v1/flux/policy", get(policy_get).put(policy_put))
        .route(
            "/v1/flux/approvals",
            get(approvals_route).post(request_route),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_addresses_and_policy() {
        assert_eq!(
            relay_url("WSS://Relay.Example.com/").unwrap(),
            "wss://relay.example.com"
        );
        assert_eq!(
            relay_url("ws://localhost:3000").unwrap(),
            "ws://localhost:3000"
        );
        assert!(relay_url("ws://relay.example.com").is_err());
        assert!(relay_url("https://relay.example.com").is_err());
        assert!(relay_url("wss://a@b").is_err());
        let p = ApprovalPolicy::default();
        for a in ["release", "merge_main", "money", "delete"] {
            assert!(p.needs_native(a), "{a}");
        }
        assert!(!p.needs_native("deploy"));
        let off = ApprovalPolicy {
            buzz: false,
            native_only: vec![],
        };
        assert!(off.needs_native("deploy"));
        assert!(action_word("Merge_Main").is_ok());
        assert!(action_word("rm -rf").is_err());
    }
}
