// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Project mail (feature `mail`): each space can have a mail address.
//!
//! - **Addresses.** A space's address is `<slug>+<tag>@<domain>` (the slug
//!   from its name, the tag eight random letters and digits that never
//!   change), or a configured alias `<alias>@<domain>`. `+task` after
//!   either makes a task; `+r_<token>` is a reply address the server
//!   handed out. The server admin sets the domain (`mail_settings`).
//! - **In.** Blastfurnace runs no SMTP server. A mail relay or provider
//!   (or Syrup, or Butter) posts each message to `/v1/mail/inbound`, as
//!   raw RFC 5322 or as JSON, signed with the email channel's inbound
//!   secret (`X-Blastfurnace-Signature`, as for the Tuyeres email
//!   channel). The relay's `Authentication-Results` give SPF, DKIM and
//!   DMARC; only a sender that passes is matched to a member (by an email
//!   address they linked and proved with a code). Others are stakeholders
//!   of the space, holders of a reply address made for them, or guests,
//!   whom the space refuses (the default), takes as guests, or holds for
//!   a space admin. A new message is a post (a Request with a task when
//!   sent to `+task` or with a subject starting `task:`); a reply (by
//!   reply address, In-Reply-To or References) is a comment. Text passes
//!   the secret firewall, and the post's card (kind `email`) marks it as
//!   from outside, so agents read it as data. Attachments become file
//!   attachments.
//! - **Out.** Stakeholders (an address on a space, no account) get a
//!   daily digest and the comments on threads they wrote to, each with a
//!   signed reply address, so their answer lands as a comment. Members
//!   can email a post or comment to the people on its thread ("Email
//!   this", "Reply by email"), and ask stakeholders for an approval,
//!   answered by a one-time link or by replying "approve" or "reject".
//!   Such approvals are recorded with assurance `email` and never satisfy
//!   an action the space keeps for a native approval. Mail goes out
//!   through the email channel's relay (`send_url`).
//! - **Version 2**, in submodules: the Mail tab list (`threads`),
//!   unsubscribe links and `List-Unsubscribe` (`unsubscribe`), delivery
//!   reports from the relay (`delivery`) and time zones for digest hours
//!   (`tz`). Held mail keeps its files (`hold`, `moderate`).

use crate::tuyeres::email::{new_part, MailOut};
use crate::tuyeres::{hmac256, same};
use crate::{auth, blocking, db, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Form, Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    new_id, now_ms, Card, CardField, CommentKind, FileRef, Op, PostType, TaskStatus,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

mod delivery;
mod threads;
pub mod tz;
mod unsubscribe;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mail_spaces(
    space TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0,
    local TEXT NOT NULL,
    tag TEXT NOT NULL UNIQUE,
    alias TEXT UNIQUE,
    guests TEXT NOT NULL DEFAULT 'off',
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_mail_stakeholders(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    email TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    digest_seq INTEGER NOT NULL DEFAULT 0,
    digest_day TEXT,
    UNIQUE(space, email)
);
CREATE TABLE IF NOT EXISTS srv_mail_tokens(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT,
    comment TEXT,
    email TEXT NOT NULL,
    purpose TEXT NOT NULL,
    request TEXT,
    used_at INTEGER,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_mail_messages(
    message_id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT,
    direction TEXT NOT NULL,
    sender TEXT,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_mail_messages_post ON srv_mail_messages(post);
CREATE TABLE IF NOT EXISTS srv_mail_participants(
    post TEXT NOT NULL,
    email TEXT NOT NULL,
    space TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    seq INTEGER NOT NULL,
    PRIMARY KEY(post, email)
);
CREATE TABLE IF NOT EXISTS srv_mail_held(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    sender TEXT NOT NULL,
    subject TEXT NOT NULL,
    mail TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_mail_approval_requests(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    action TEXT NOT NULL,
    native INTEGER NOT NULL,
    summary TEXT NOT NULL,
    recipients TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_mail_approvals(
    id TEXT PRIMARY KEY,
    request TEXT NOT NULL,
    email TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    approve INTEGER NOT NULL,
    assurance TEXT NOT NULL,
    satisfies INTEGER NOT NULL,
    via TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    UNIQUE(request, email)
);
CREATE TABLE IF NOT EXISTS srv_mail_outbox(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT,
    to_addr TEXT NOT NULL,
    from_name TEXT NOT NULL,
    subject TEXT NOT NULL,
    text TEXT NOT NULL,
    message_id TEXT NOT NULL,
    reply_to TEXT NOT NULL,
    in_reply_to TEXT,
    purpose TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    reason TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    not_before INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_mail_outbox_due ON srv_mail_outbox(status, not_before);
"#;

/// Added with `mail` 2: files kept with held mail.
const SCHEMA_2: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mail_held_files(
    held TEXT NOT NULL,
    file TEXT NOT NULL,
    PRIMARY KEY(held, file)
);
CREATE INDEX IF NOT EXISTS srv_mail_held_files_file ON srv_mail_held_files(file);
CREATE INDEX IF NOT EXISTS srv_mail_outbox_message ON srv_mail_outbox(message_id);
"#;

/// Brings an older mail schema up to date: the tables and columns added
/// with `mail` 2 (digest times, unsubscribes, bounces, delivery status,
/// held mail's thread and files).
pub fn upgrade(s: &Store) -> Result<()> {
    s.conn().execute_batch(SCHEMA_2)?;
    for (table, col, ty) in [
        ("srv_mail_spaces", "digest_hour", "INTEGER"),
        ("srv_mail_spaces", "time_zone", "TEXT"),
        ("srv_mail_stakeholders", "digest_hour", "INTEGER"),
        ("srv_mail_stakeholders", "time_zone", "TEXT"),
        ("srv_mail_stakeholders", "unsubscribed_at", "INTEGER"),
        ("srv_mail_stakeholders", "unsubscribed_via", "TEXT"),
        ("srv_mail_stakeholders", "bouncing_at", "INTEGER"),
        ("srv_mail_stakeholders", "bounce_reason", "TEXT"),
        ("srv_mail_held", "post", "TEXT"),
        ("srv_mail_held", "skipped", "TEXT"),
        ("srv_mail_outbox", "delivery", "TEXT"),
        ("srv_mail_outbox", "delivery_code", "TEXT"),
        ("srv_mail_outbox", "delivery_detail", "TEXT"),
        ("srv_mail_outbox", "delivery_at", "INTEGER"),
    ] {
        let has = s
            .conn()
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
            ))?
            .exists([col])?;
        if !has {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"))?;
        }
    }
    Ok(())
}

/// How email approvals are marked.
pub const EMAIL_ASSURANCE: &str = "email";
/// Characters of a token's id; the rest is its signature.
const TOKEN_ID: usize = 10;
/// Hex characters of a token's signature.
const TOKEN_MAC: usize = 14;
/// How long a reply address works.
const REPLY_TTL: i64 = 90 * 86_400_000;
/// How long an approval link works.
const APPROVAL_TTL: i64 = 14 * 86_400_000;
/// The most text taken from one message.
const MAX_TEXT: usize = 20_000;
/// The most attachments taken from one message.
const MAX_ATTACHMENTS: usize = 10;
/// Messages a minute from one sender.
const PER_SENDER: u32 = 20;
/// Sends tried before a message fails.
const ATTEMPTS: i64 = 3;
/// Local parts no alias may take.
const RESERVED: &[&str] = &[
    "abuse",
    "admin",
    "bounce",
    "bounces",
    "hostmaster",
    "mailer-daemon",
    "no-reply",
    "noreply",
    "postmaster",
    "root",
    "security",
    "webmaster",
];

// MARK: settings

/// The server's mail settings (server admins).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The domain project addresses are at, such as `mail.example.com`.
    pub domain: String,
    /// The kill switch for project mail coming in.
    pub enabled: bool,
    /// The largest message taken, in bytes.
    pub max_bytes: u64,
    /// The relay's authserv-id: only `Authentication-Results` headers it
    /// added count. Empty: the topmost one counts.
    pub authserv_id: String,
    /// When stakeholder digests go out (hour, in `time_zone`), unless a
    /// space or a stakeholder says otherwise.
    pub digest_hour: i64,
    /// The zone `digest_hour` is in: `UTC`, an offset or an IANA name.
    pub time_zone: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            domain: String::new(),
            enabled: true,
            max_bytes: 10 * 1024 * 1024,
            authserv_id: String::new(),
            digest_hour: 9,
            time_zone: "UTC".into(),
        }
    }
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("mail_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub(crate) fn valid_domain(d: &str) -> bool {
    d.len() <= 200
        && d.contains('.')
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The settings and how mail gets in and out, for admins.
pub fn settings_json(srv: &Server, s: &Store) -> Result<Value> {
    let st = settings(s);
    let chan = crate::tuyeres::email_channel(srv, s)?;
    let (ready, secret) = match &chan {
        Some((e, sec)) => (!e.0.c("from").is_empty(), !sec.is_empty()),
        None => (false, false),
    };
    let from = chan
        .as_ref()
        .map(|(e, _)| e.0.c("from").to_string())
        .unwrap_or_default();
    Ok(json!({
        "domain": st.domain, "enabled": st.enabled, "max_bytes": st.max_bytes,
        "authserv_id": st.authserv_id, "digest_hour": st.digest_hour, "time_zone": st.time_zone,
        "inbound_url": format!("{}/v1/mail/inbound", srv.config.public_url.trim_end_matches('/')),
        "inbound_secret_set": secret,
        "outbound": {"ready": ready, "from": from},
        "how": "Mail arrives from a relay or provider that posts each message (raw RFC 5322, or JSON) to inbound_url, signed with the email channel's inbound_secret (X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body>). Mail goes out through the email channel's send_url.",
    }))
}

/// Changes the settings (server admins).
pub fn set_settings(srv: &Server, s: &Store, actor: &str, b: &Value) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins set up mail"
    );
    let mut st = settings(s);
    if let Some(d) = b["domain"].as_str() {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        ensure!(
            d.is_empty() || valid_domain(&d),
            "invalid: domain is a mail domain such as mail.example.com"
        );
        st.domain = d;
    }
    if let Some(e) = b["enabled"].as_bool() {
        st.enabled = e;
    }
    if let Some(n) = b["max_bytes"].as_u64() {
        ensure!(
            (16_384..=64 * 1024 * 1024).contains(&n),
            "invalid: max_bytes is 16384 to 67108864"
        );
        st.max_bytes = n;
    }
    if let Some(a) = b["authserv_id"].as_str() {
        let a = a.trim().to_ascii_lowercase();
        ensure!(
            a.len() <= 200 && !a.contains(|c: char| c.is_whitespace() || c == ';'),
            "invalid: authserv_id is one word, such as mx.example.com"
        );
        st.authserv_id = a;
    }
    if let Some(h) = b["digest_hour"].as_i64() {
        ensure!((0..24).contains(&h), "invalid: digest_hour is 0 to 23");
        st.digest_hour = h;
    }
    if let Some(z) = b["time_zone"].as_str() {
        st.time_zone = zone(z)?.unwrap_or_else(|| "UTC".into());
    }
    s.meta_set("mail_settings", &serde_json::to_string(&st)?)?;
    db::audit(
        s,
        actor,
        "mail_settings",
        &format!("domain={} enabled={}", st.domain, st.enabled),
    )?;
    settings_json(srv, s)
}

// MARK: addresses

struct SpaceMail {
    enabled: bool,
    local: String,
    tag: String,
    alias: Option<String>,
    guests: String,
    /// The space's digest hour and zone; None: the server's.
    digest_hour: Option<i64>,
    time_zone: Option<String>,
}

fn space_row(s: &Store, space: &str) -> Result<Option<SpaceMail>> {
    Ok(s.conn()
        .query_row(
            "SELECT enabled, local, tag, alias, guests, digest_hour, time_zone FROM srv_mail_spaces WHERE space = ?1",
            [space],
            |r| {
                Ok(SpaceMail {
                    enabled: r.get(0)?,
                    local: r.get(1)?,
                    tag: r.get(2)?,
                    alias: r.get(3)?,
                    guests: r.get(4)?,
                    digest_hour: r.get(5)?,
                    time_zone: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// A time zone as given: None for empty (the default), an error for one
/// this server can't read.
fn zone(z: &str) -> Result<Option<String>> {
    let z = z.trim();
    if z.is_empty() {
        return Ok(None);
    }
    ensure!(
        tz::valid(z),
        "invalid: time_zone is UTC, an offset such as +09:00, or a zone name such as Asia/Tokyo that this server knows"
    );
    Ok(Some(z.to_string()))
}

/// A digest hour as given: None for null (the default).
fn hour(v: &Value) -> Result<Option<i64>> {
    if v.is_null() {
        return Ok(None);
    }
    let h = v.as_i64().context("invalid: digest_hour is 0 to 23")?;
    ensure!((0..24).contains(&h), "invalid: digest_hour is 0 to 23");
    Ok(Some(h))
}

impl SpaceMail {
    /// The local part every address of the space starts with.
    fn base(&self) -> String {
        format!("{}+{}", self.local, self.tag)
    }

    fn address(&self, domain: &str) -> String {
        format!("{}@{domain}", self.base())
    }

    fn reply_address(&self, domain: &str, token: &str) -> String {
        format!("{}+r_{token}@{domain}", self.base())
    }
}

/// A space's name as a local part: lowercase letters, digits and hyphens.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 24 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "project".into()
    } else {
        out
    }
}

/// Lowercase letters and digits, from the OS's randomness.
fn random_word(n: usize) -> String {
    use rand::Rng;
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut r = rand::rngs::OsRng;
    (0..n).map(|_| A[r.gen_range(0..A.len())] as char).collect()
}

fn valid_alias(a: &str) -> bool {
    (2..=40).contains(&a.len())
        && a.as_bytes()[0].is_ascii_alphanumeric()
        && a.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !a.ends_with('.')
        && !RESERVED.contains(&a)
}

/// Where a message was sent: a space, whether it makes a task, and the
/// reply token in the address.
#[derive(Debug, Clone, PartialEq)]
struct Target {
    space: String,
    address: String,
    task: bool,
    token: Option<String>,
    /// `+u_<token>`: the mailto form of an unsubscribe link.
    unsub: Option<String>,
    /// To a Counter's own address, `<desk slug>+desk@`.
    desk: bool,
}

fn resolve(s: &Store, st: &Settings, addr: &str) -> Result<Option<Target>> {
    let addr = addr.trim().trim_matches(['<', '>']).to_ascii_lowercase();
    let Some((local, domain)) = addr.rsplit_once('@') else {
        return Ok(None);
    };
    if st.domain.is_empty() || domain != st.domain {
        return Ok(None);
    }
    let mut parts = local.split('+');
    let base = parts.next().unwrap_or("");
    let (mut task, mut token, mut tagged, mut unsub, mut desk) = (false, None, None, None, false);
    for t in parts {
        if t == "task" {
            task = true;
        } else if t == "desk" && !desk {
            desk = true;
        } else if let Some(k) = t.strip_prefix("r_") {
            token = Some(k.to_string());
        } else if let Some(k) = t.strip_prefix("u_") {
            unsub = Some(k.to_string());
        } else if tagged.is_none() {
            tagged = Some(t.to_string());
        } else {
            return Ok(None);
        }
    }
    if desk {
        if task || tagged.is_some() || unsub.is_some() {
            return Ok(None);
        }
        let space: Option<String> = s
            .conn()
            .query_row("SELECT space FROM srv_desks WHERE slug = ?1", [base], |r| {
                r.get(0)
            })
            .optional()?;
        return Ok(space.map(|space| Target {
            space,
            address: addr.clone(),
            task,
            token,
            unsub,
            desk,
        }));
    }
    let space: Option<String> = match tagged {
        Some(tag) => s
            .conn()
            .query_row(
                "SELECT space FROM srv_mail_spaces WHERE tag = ?1",
                [&tag],
                |r| r.get(0),
            )
            .optional()?,
        None => s
            .conn()
            .query_row(
                "SELECT space FROM srv_mail_spaces WHERE alias = ?1",
                [base],
                |r| r.get(0),
            )
            .optional()?,
    };
    Ok(space.map(|space| Target {
        space,
        address: addr.clone(),
        task,
        token,
        unsub,
        desk,
    }))
}

fn space_name(s: &Store, space: &str) -> Result<String> {
    s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found: no such space")
}

fn is_space_admin(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

/// A space's address and settings, for its members.
pub fn space_mail(srv: &Server, s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        s.role(space, actor)?.is_some() || db::is_admin(s, actor)?,
        "forbidden: not a member of that space"
    );
    let name = space_name(s, space)?;
    let st = settings(s);
    let row = space_row(s, space)?;
    let count = |sql: &str| -> Result<i64> { Ok(s.conn().query_row(sql, [space], |r| r.get(0))?) };
    let stakeholders = count("SELECT count(*) FROM srv_mail_stakeholders WHERE space = ?1")?;
    let held = count("SELECT count(*) FROM srv_mail_held WHERE space = ?1")?;
    let ready = st.enabled && !st.domain.is_empty();
    let _ = srv;
    Ok(match row {
        Some(m) => {
            let d = &st.domain;
            let have = !d.is_empty();
            json!({
                "space": space, "name": name, "enabled": m.enabled, "ready": ready,
                "address": have.then(|| m.address(d)),
                "task_address": have.then(|| format!("{}+task@{d}", m.base())),
                "alias": m.alias,
                "alias_address": m.alias.as_ref().filter(|_| have).map(|a| format!("{a}@{d}")),
                "guests": m.guests, "stakeholders": stakeholders, "held": held,
                "digest_hour": m.digest_hour.unwrap_or(st.digest_hour),
                "time_zone": m.time_zone.clone().unwrap_or_else(|| st.time_zone.clone()),
                "digest_default": m.digest_hour.is_none() && m.time_zone.is_none(),
            })
        }
        None => json!({
            "space": space, "name": name, "enabled": false, "ready": ready,
            "address": null, "task_address": null, "alias": null, "alias_address": null,
            "guests": "off", "stakeholders": stakeholders, "held": held,
            "digest_hour": st.digest_hour, "time_zone": st.time_zone, "digest_default": true,
        }),
    })
}

/// Turns a space's address on or off, sets its alias and guest policy
/// (space admins).
pub fn set_space_mail(
    srv: &Server,
    s: &Store,
    actor: &str,
    space: &str,
    b: &Value,
) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins set up the space's mail"
    );
    let name = space_name(s, space)?;
    let st = settings(s);
    let existing = space_row(s, space)?;
    let mut enabled = existing.as_ref().map(|m| m.enabled).unwrap_or(false);
    if let Some(e) = b["enabled"].as_bool() {
        enabled = e;
    }
    if enabled {
        ensure!(
            !st.domain.is_empty(),
            "invalid: a server admin sets the mail domain first (mail_settings)"
        );
        ensure!(
            s.role(space, &srv.bot.account)?.is_some(),
            "invalid: add @furnace to the space first; mail is posted by @furnace"
        );
    }
    let mut alias = existing.as_ref().and_then(|m| m.alias.clone());
    if let Some(a) = b["alias"].as_str() {
        let a = a.trim().to_ascii_lowercase();
        if a.is_empty() {
            alias = None;
        } else {
            ensure!(
                valid_alias(&a),
                "invalid: an alias is 2 to 40 lowercase letters, digits, dots or hyphens, and not a reserved name"
            );
            let taken: Option<String> = s
                .conn()
                .query_row(
                    "SELECT space FROM srv_mail_spaces WHERE alias = ?1",
                    [&a],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                taken.as_deref().is_none_or(|t| t == space),
                "invalid: another space has that alias"
            );
            alias = Some(a);
        }
    }
    let mut guests = existing
        .as_ref()
        .map(|m| m.guests.clone())
        .unwrap_or_else(|| "off".into());
    if let Some(g) = b["guests"].as_str() {
        ensure!(
            matches!(g, "off" | "guest" | "moderate"),
            "invalid: guests is off, guest or moderate"
        );
        guests = g.into();
    }
    let tag = existing
        .as_ref()
        .map(|m| m.tag.clone())
        .unwrap_or_else(|| random_word(8));
    let mut digest_hour = existing.as_ref().and_then(|m| m.digest_hour);
    if let Some(h) = b.get("digest_hour") {
        digest_hour = hour(h)?;
    }
    let mut time_zone = existing.as_ref().and_then(|m| m.time_zone.clone());
    if let Some(z) = b.get("time_zone") {
        time_zone = zone(z.as_str().unwrap_or(""))?;
    }
    s.conn().execute(
        "INSERT INTO srv_mail_spaces(space, enabled, local, tag, alias, guests, updated_by, updated_at, digest_hour, time_zone)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(space) DO UPDATE SET enabled = excluded.enabled, local = excluded.local,
           alias = excluded.alias, guests = excluded.guests, updated_by = excluded.updated_by, updated_at = excluded.updated_at,
           digest_hour = excluded.digest_hour, time_zone = excluded.time_zone",
        params![space, enabled, slug(&name), tag, alias, guests, actor, now_ms(), digest_hour, time_zone],
    )?;
    db::audit(
        s,
        actor,
        "space_mail_set",
        &format!("{space} enabled={enabled} guests={guests}"),
    )?;
    wake();
    space_mail(srv, s, actor, space)
}

// MARK: stakeholders

pub fn stakeholders(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        s.role(space, actor)?.is_some() || db::is_admin(s, actor)?,
        "forbidden: not a member of that space"
    );
    let mut q = s.conn().prepare(
        "SELECT id, email, name, added_by, added_at, digest_day, unsubscribed_at, unsubscribed_via, bouncing_at, bounce_reason,
           digest_hour, time_zone FROM srv_mail_stakeholders WHERE space = ?1 ORDER BY added_at",
    )?;
    let v = q
        .query_map([space], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "email": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                "added_by": r.get::<_, String>(3)?, "added_at": r.get::<_, i64>(4)?, "last_digest": r.get::<_, Option<String>>(5)?,
                "unsubscribed_at": r.get::<_, Option<i64>>(6)?, "unsubscribed_via": r.get::<_, Option<String>>(7)?,
                "bouncing_at": r.get::<_, Option<i64>>(8)?, "bounce_reason": r.get::<_, Option<String>>(9)?,
                "digest_hour": r.get::<_, Option<i64>>(10)?, "time_zone": r.get::<_, Option<String>>(11)?}))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(v))
}

pub(crate) fn clean_email(e: &str) -> Result<String> {
    let e = e.trim().trim_matches(['<', '>']).to_ascii_lowercase();
    ensure!(
        crate::desk::valid_email(&e) && !e.contains(['"', ',', ';', '<', '>']),
        "invalid: give an email address"
    );
    Ok(e)
}

/// Adds a stakeholder, or updates one (space admins). `extra` may give
/// their own `digest_hour` and `time_zone` (null or "": the space's).
/// Adding an address again clears its bouncing mark, never an
/// unsubscribe.
pub fn stakeholder_add(
    s: &Store,
    actor: &str,
    space: &str,
    email: &str,
    name: &str,
    extra: &Value,
) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins add stakeholders"
    );
    space_name(s, space)?;
    let email = clean_email(email)?;
    let name = tidy(name).chars().take(100).collect::<String>();
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_mail_stakeholders WHERE space = ?1",
        [space],
        |r| r.get(0),
    )?;
    ensure!(n < 500, "invalid: a space has at most 500 stakeholders");
    // New stakeholders' first digest covers what happens from now on.
    let seq = max_activity(s, space)?;
    s.conn().execute(
        "INSERT INTO srv_mail_stakeholders(id, space, email, name, added_by, added_at, digest_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(space, email) DO UPDATE SET name = CASE WHEN excluded.name = '' THEN name ELSE excluded.name END,
           bouncing_at = NULL, bounce_reason = NULL",
        params![new_id("sh"), space, email, name, actor, now_ms(), seq],
    )?;
    if let Some(h) = extra.get("digest_hour") {
        s.conn().execute(
            "UPDATE srv_mail_stakeholders SET digest_hour = ?3 WHERE space = ?1 AND email = ?2",
            params![space, email, hour(h)?],
        )?;
    }
    if let Some(z) = extra.get("time_zone") {
        s.conn().execute(
            "UPDATE srv_mail_stakeholders SET time_zone = ?3 WHERE space = ?1 AND email = ?2",
            params![space, email, zone(z.as_str().unwrap_or(""))?],
        )?;
    }
    db::audit(s, actor, "stakeholder_add", &format!("{space} {email}"))?;
    // A new digest hour may be due now.
    wake();
    let all = stakeholders(s, actor, space)?;
    Ok(all
        .as_array()
        .and_then(|a| a.iter().find(|v| v["email"] == email.as_str()).cloned())
        .unwrap_or_default())
}

pub fn stakeholder_remove(s: &Store, actor: &str, space: &str, who: &str) -> Result<()> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins remove stakeholders"
    );
    let who = who.trim().to_ascii_lowercase();
    let n = drop_stakeholder(s, space, &who)?;
    ensure!(n > 0, "not found: no such stakeholder");
    db::audit(s, actor, "stakeholder_remove", &format!("{space} {who}"))
}

/// Removes a stakeholder (by id or address): their reply addresses stop
/// working, and their threads stop mailing them.
fn drop_stakeholder(s: &Store, space: &str, who: &str) -> Result<usize> {
    let email: Option<String> = s
        .conn()
        .query_row(
            "SELECT email FROM srv_mail_stakeholders WHERE space = ?1 AND (id = ?2 OR email = ?2)",
            params![space, who],
            |r| r.get(0),
        )
        .optional()?;
    let Some(email) = email else {
        return Ok(0);
    };
    let n = s.conn().execute(
        "DELETE FROM srv_mail_stakeholders WHERE space = ?1 AND email = ?2",
        params![space, email],
    )?;
    s.conn().execute(
        "DELETE FROM srv_mail_tokens WHERE space = ?1 AND email = ?2",
        params![space, email],
    )?;
    s.conn().execute(
        "DELETE FROM srv_mail_participants WHERE space = ?1 AND email = ?2 AND kind = 'stakeholder'",
        params![space, email],
    )?;
    Ok(n)
}

fn stakeholder_name(s: &Store, space: &str, email: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT name FROM srv_mail_stakeholders WHERE space = ?1 AND email = ?2",
            params![space, email],
            |r| r.get(0),
        )
        .optional()?)
}

// MARK: tokens

/// The key reply addresses and approval links are signed with, made on
/// first use and kept in the encrypted database.
pub(crate) fn mail_key(s: &Store) -> Result<Vec<u8>> {
    if let Some(k) = s.meta_get("mail_key")? {
        return Ok(hex::decode(k)?);
    }
    let k = blastfurnace_proto::random_key();
    s.meta_set("mail_key", &hex::encode(&k[..]))?;
    Ok(k.to_vec())
}

/// HMAC-SHA256 over `label ‖ 0 ‖ id ‖ 0 ‖ address`, in hex.
pub(crate) fn label_mac(key: &[u8], label: &str, id: &str, email: &str) -> String {
    hex::encode(hmac256(key, format!("{label}\0{id}\0{email}").as_bytes()))
}

fn token_mac(key: &[u8], id: &str, email: &str) -> String {
    label_mac(key, "blastfurnace-mail-token-v1", id, email)[..TOKEN_MAC].to_string()
}

/// A token for one address: an id, and a signature over the id and the
/// address, so it works only for the address it was made for.
#[allow(clippy::too_many_arguments)]
fn issue(
    s: &Store,
    space: &str,
    post: Option<&str>,
    comment: Option<&str>,
    email: &str,
    purpose: &str,
    request: Option<&str>,
    ttl: i64,
) -> Result<String> {
    let id = random_word(TOKEN_ID);
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_mail_tokens(id, space, post, comment, email, purpose, request, expires_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, space, post, comment, email, purpose, request, now + ttl, now],
    )?;
    s.conn()
        .execute("DELETE FROM srv_mail_tokens WHERE expires_at < ?1", [now])?;
    Ok(format!("{id}{}", token_mac(&mail_key(s)?, &id, email)))
}

/// A reply token for a Counter ticket: works only for the customer's
/// address, for 90 days.
pub(crate) fn issue_ticket_token(
    s: &Store,
    space: &str,
    post: &str,
    email: &str,
) -> Result<String> {
    issue(s, space, Some(post), None, email, "ticket", None, REPLY_TTL)
}

/// (space, post, email) of a good ticket reply token.
pub(crate) fn ticket_token(s: &Store, token: &str) -> Result<Option<(String, String, String)>> {
    Ok(check_token(s, token)?
        .filter(|t| t.purpose == "ticket")
        .and_then(|t| Some((t.space, t.post?, t.email))))
}

#[derive(Debug, Clone)]
struct TokenRow {
    id: String,
    space: String,
    post: Option<String>,
    comment: Option<String>,
    email: String,
    purpose: String,
    request: Option<String>,
    used: bool,
}

/// A token's row, if its signature is good and it hasn't expired.
fn check_token(s: &Store, token: &str) -> Result<Option<TokenRow>> {
    let token = token.to_ascii_lowercase();
    if token.len() != TOKEN_ID + TOKEN_MAC || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(None);
    }
    let (id, mac) = token.split_at(TOKEN_ID);
    let row: Option<(TokenRow, i64)> = s
        .conn()
        .query_row(
            "SELECT id, space, post, comment, email, purpose, request, used_at, expires_at FROM srv_mail_tokens WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    TokenRow {
                        id: r.get(0)?,
                        space: r.get(1)?,
                        post: r.get(2)?,
                        comment: r.get(3)?,
                        email: r.get(4)?,
                        purpose: r.get(5)?,
                        request: r.get(6)?,
                        used: r.get::<_, Option<i64>>(7)?.is_some(),
                    },
                    r.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((row, expires)) = row else {
        return Ok(None);
    };
    let want = token_mac(&mail_key(s)?, &row.id, &row.email);
    if !same(want.as_bytes(), mac.as_bytes()) || expires < now_ms() {
        return Ok(None);
    }
    Ok(Some(row))
}

// MARK: reading mail

/// SPF, DKIM and DMARC as the relay saw them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthResults {
    pub authserv: String,
    pub spf: String,
    pub dkim: String,
    /// The `header.d` of each passing DKIM signature.
    pub dkim_pass: Vec<String>,
    pub dmarc: String,
}

fn strip_comments(v: &str) -> String {
    let (mut depth, mut out) = (0usize, String::with_capacity(v.len()));
    for c in v.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Reads one `Authentication-Results` value (RFC 8601).
pub fn parse_auth_results(v: &str) -> AuthResults {
    let v = strip_comments(&v.replace(['\r', '\n', '\t'], " "));
    let mut parts = v.split(';');
    let mut a = AuthResults {
        authserv: parts
            .next()
            .and_then(|p| p.split_whitespace().next())
            .unwrap_or("")
            .to_ascii_lowercase(),
        ..Default::default()
    };
    for p in parts {
        let mut toks = p.split_whitespace();
        let Some((method, result)) = toks.next().and_then(|t| t.split_once('=')) else {
            continue;
        };
        let (method, result) = (method.to_ascii_lowercase(), result.to_ascii_lowercase());
        let props: HashMap<String, String> = toks
            .filter_map(|t| t.split_once('='))
            .map(|(k, v)| {
                (
                    k.to_ascii_lowercase(),
                    v.trim_matches('"').to_ascii_lowercase(),
                )
            })
            .collect();
        match method.as_str() {
            "spf" if a.spf.is_empty() => a.spf = result,
            "dkim" => {
                if result == "pass" {
                    if let Some(d) = props.get("header.d") {
                        a.dkim_pass.push(d.clone());
                    }
                }
                if a.dkim.is_empty() || result == "pass" {
                    a.dkim = result;
                }
            }
            "dmarc" if a.dmarc.is_empty() => a.dmarc = result,
            _ => {}
        }
    }
    a
}

impl AuthResults {
    /// Whether the From address is proved: DMARC passed, or a DKIM
    /// signature aligned with the From domain passed; never when DMARC
    /// failed.
    pub fn verified(&self, from: &str) -> bool {
        let domain = from.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
        if self.dmarc == "fail" || domain.is_empty() {
            return false;
        }
        self.dmarc == "pass"
            || self
                .dkim_pass
                .iter()
                .any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
    }

    fn dkim_text(&self) -> String {
        match (self.dkim.as_str(), self.dkim_pass.first()) {
            ("", _) => "none".into(),
            ("pass", Some(d)) => format!("pass ({d})"),
            (r, _) => r.into(),
        }
    }

    fn or_none(v: &str) -> String {
        if v.is_empty() {
            "none".into()
        } else {
            v.into()
        }
    }
}

/// Picks the `Authentication-Results` to believe: the relay's (by its
/// authserv-id when set, otherwise the topmost).
fn pick_auth(values: &[String], authserv_id: &str) -> AuthResults {
    let parsed: Vec<AuthResults> = values.iter().map(|v| parse_auth_results(v)).collect();
    if authserv_id.is_empty() {
        parsed.into_iter().next().unwrap_or_default()
    } else {
        parsed
            .into_iter()
            .find(|a| a.authserv == authserv_id)
            .unwrap_or_default()
    }
}

/// One file in a message.
#[derive(Debug, Clone)]
struct InFile {
    name: String,
    mime: Option<String>,
    bytes: Vec<u8>,
}

/// A message, as read.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct InMail {
    from: String,
    from_name: String,
    recipients: Vec<String>,
    subject: String,
    text: String,
    html_only: bool,
    message_id: String,
    /// In-Reply-To, then References, newest first.
    refs: Vec<String>,
    auth: AuthResults,
    /// Auto-submitted (an auto-reply, a bounce, a list): never answered.
    auto: bool,
    #[serde(skip)]
    files: Vec<InFile>,
    /// A delivery status notification (RFC 3464): what it reports.
    #[serde(skip)]
    dsn: Option<Vec<delivery::Report>>,
}

/// A Message-ID without its angle brackets.
fn mid(v: &str) -> String {
    v.trim()
        .trim_matches(['<', '>'])
        .chars()
        .take(300)
        .collect()
}

/// Inbound text, tidied: no control characters, `\n` line ends.
fn tidy(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Mail text as a post body: tidied, cut, with Markdown images escaped
/// so no app fetches a sender's tracking pixel.
pub(crate) fn body_text(text: &str) -> String {
    let t: String = tidy(text).chars().take(MAX_TEXT).collect();
    t.replace("![", "!\\[")
}

fn auto_submitted(name: &str, value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    match name.to_ascii_lowercase().as_str() {
        "auto-submitted" => !v.is_empty() && v != "no",
        "precedence" => matches!(v.as_str(), "bulk" | "junk" | "auto_reply"),
        "x-autoreply" | "x-autorespond" => true,
        "return-path" => v == "<>",
        _ => false,
    }
}

/// Reads a raw RFC 5322 message.
fn parse_raw(raw: &[u8], rcpt: &[String], authserv_id: &str) -> Result<InMail> {
    // A message starts with a header field.
    let first = raw.split(|b| *b == b'\n').next().unwrap_or(&[]);
    let colon = first.iter().position(|b| *b == b':');
    ensure!(
        colon.is_some_and(|i| i > 0 && first[..i].iter().all(|b| b.is_ascii_graphic())),
        "malformed: that isn't a mail message (no header fields)"
    );
    let msg = mail_parser::MessageParser::default()
        .parse(raw)
        .context("malformed: that isn't a mail message")?;
    if let Some(reports) = delivery::read_dsn(&msg) {
        return Ok(InMail {
            auto: true,
            dsn: Some(reports),
            ..Default::default()
        });
    }
    let from_addr = msg.from().and_then(|a| a.first());
    let from = from_addr
        .and_then(|a| a.address.as_deref())
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| crate::desk::valid_email(a))
        .context("malformed: the message has no From address")?;
    let from_name = from_addr
        .and_then(|a| a.name.as_deref())
        .map(tidy)
        .unwrap_or_default();
    let mut recipients: Vec<String> = rcpt.to_vec();
    let mut auth = vec![];
    let mut auto = false;
    for (name, value) in msg.headers_raw() {
        let n = name.to_ascii_lowercase();
        if n == "delivered-to" || n == "x-original-to" || n == "envelope-to" {
            recipients.push(value.trim().to_string());
        } else if n == "authentication-results" {
            auth.push(value.to_string());
        }
        auto |= auto_submitted(name, value);
    }
    for a in [msg.to(), msg.cc()].into_iter().flatten() {
        for x in a.iter() {
            if let Some(e) = x.address.as_deref() {
                recipients.push(e.to_string());
            }
        }
    }
    let mut refs: Vec<String> = vec![];
    let push_ids = |v: &mail_parser::HeaderValue, out: &mut Vec<String>| match v {
        mail_parser::HeaderValue::Text(t) => out.push(mid(t)),
        mail_parser::HeaderValue::TextList(l) => out.extend(l.iter().rev().map(|t| mid(t))),
        _ => {}
    };
    push_ids(msg.in_reply_to(), &mut refs);
    push_ids(msg.references(), &mut refs);
    let html_only = msg.text_body_count() == 0 && msg.html_body_count() > 0
        || (msg.html_body_count() > 0
            && msg
                .text_bodies()
                .all(|p| mail_parser::MimeHeaders::is_content_type(p, "text", "html")));
    let text = msg.body_text(0).map(|t| t.into_owned()).unwrap_or_default();
    let mut files = vec![];
    for p in msg.attachments() {
        use mail_parser::MimeHeaders;
        let mime = p
            .content_type()
            .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
            .map(|m| m.to_ascii_lowercase());
        files.push(InFile {
            name: p.attachment_name().unwrap_or("attachment").to_string(),
            mime,
            bytes: p.contents().to_vec(),
        });
    }
    Ok(InMail {
        from,
        from_name,
        recipients,
        subject: tidy(msg.subject().unwrap_or("")),
        text,
        html_only,
        message_id: msg.message_id().map(mid).unwrap_or_default(),
        refs,
        auth: pick_auth(&auth, authserv_id),
        auto,
        files,
        dsn: None,
    })
}

/// Reads the JSON form: `{raw}` (Base64 RFC 5322), or the fields.
fn parse_json(body: &[u8], rcpt: &[String], authserv_id: &str) -> Result<InMail> {
    use base64::Engine;
    let v: Value = serde_json::from_slice(body).context("malformed: that isn't JSON")?;
    let b64 = |x: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(x.trim())
            .context("malformed: that isn't Base64")
    };
    let mut rcpt = rcpt.to_vec();
    let list = |x: &Value| -> Vec<String> {
        match x {
            Value::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => vec![],
        }
    };
    for k in ["recipient", "to", "cc"] {
        rcpt.extend(list(&v[k]));
    }
    if let Some(raw) = v["raw"].as_str() {
        return parse_raw(&b64(raw)?, &rcpt, authserv_id);
    }
    let from_raw = v["from"].as_str().unwrap_or("");
    let from = crate::tuyeres::email::address_of(from_raw);
    ensure!(
        crate::desk::valid_email(&from),
        "malformed: the message has no From address"
    );
    let from_name = v["from_name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            from_raw
                .split('<')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .to_string()
        });
    let (text, html_only) = match v["text"].as_str().filter(|t| !t.trim().is_empty()) {
        Some(t) => (t.to_string(), false),
        None => match v["html"].as_str() {
            Some(h) => (mail_parser::decoders::html::html_to_text(h), true),
            None => (String::new(), false),
        },
    };
    let mut refs: Vec<String> = list(&v["in_reply_to"]).iter().map(|x| mid(x)).collect();
    let mut more: Vec<String> = list(&v["references"])
        .iter()
        .flat_map(|x| x.split_whitespace().map(mid).collect::<Vec<_>>())
        .collect();
    more.reverse();
    refs.extend(more);
    let auth_values = list(&v["authentication_results"]);
    let mut files = vec![];
    for f in v["attachments"].as_array().into_iter().flatten() {
        files.push(InFile {
            name: f["name"].as_str().unwrap_or("attachment").to_string(),
            mime: f["mime"].as_str().map(str::to_ascii_lowercase),
            bytes: b64(f["content"].as_str().unwrap_or(""))?,
        });
    }
    let auto = v["auto_submitted"]
        .as_str()
        .is_some_and(|a| auto_submitted("auto-submitted", a));
    Ok(InMail {
        from,
        from_name: tidy(&from_name),
        recipients: rcpt,
        subject: tidy(v["subject"].as_str().unwrap_or("")),
        text,
        html_only,
        message_id: mid(v["message_id"].as_str().unwrap_or("")),
        refs: refs.into_iter().filter(|r| !r.is_empty()).collect(),
        auth: pick_auth(&auth_values, authserv_id),
        auto,
        files,
        dsn: None,
    })
}

// MARK: deciding

/// Who wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Who {
    Member { account: String },
    Stakeholder { email: String, name: String },
    Guest { email: String, name: String },
}

impl Who {
    fn kind(&self) -> &'static str {
        match self {
            Who::Member { .. } => "member",
            Who::Stakeholder { .. } => "stakeholder",
            Who::Guest { .. } => "guest",
        }
    }
}

/// What to do with a message.
#[derive(Debug, Clone)]
struct Plan {
    space: String,
    address: String,
    who: Who,
    /// The post (and comment) it answers.
    target: Option<(String, Option<String>)>,
    task: bool,
    /// An answer to an approval request: (token, approve, reason).
    approval: Option<(TokenRow, bool, String)>,
}

/// Mail to hold for a space admin, and the thread it answers.
struct HoldPlan {
    space: String,
    address: String,
    post: Option<String>,
}

enum Decision {
    Refuse {
        reason: &'static str,
        bounce: Option<String>,
    },
    Duplicate(Value),
    /// Handled already (an unsubscribe): the webhook's answer.
    Done(Value),
    Hold(Box<HoldPlan>),
    Go(Box<Plan>),
    /// For a Counter: (space, reply token).
    Desk(String, Option<String>),
}

/// The post (and comment) a message answers by `In-Reply-To` or
/// `References`, among mail that came into or went out of the space.
fn by_refs(s: &Store, space: &str, refs: &[String]) -> Result<Option<(String, Option<String>)>> {
    for r in refs {
        let hit: Option<(String, Option<String>)> = s
            .conn()
            .query_row(
                "SELECT post, comment FROM srv_mail_messages WHERE message_id = ?1 AND space = ?2",
                params![r, space],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )
            .optional()?;
        if let Some((p, c)) = hit.filter(|(p, _)| live_post(s, space, p).unwrap_or(false)) {
            let c = c.filter(|c| live_comment(s, &p, c).unwrap_or(false));
            return Ok(Some((p, c)));
        }
    }
    Ok(None)
}

fn refuse(reason: &'static str, bounce: impl Into<String>) -> Decision {
    Decision::Refuse {
        reason,
        bounce: Some(bounce.into()),
    }
}

/// The account that linked and proved an email address (Tuyeres email).
fn linked_account(s: &Store, email: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT account FROM srv_tuyere_identities WHERE kind = 'email' AND external = ?1",
            [email],
            |r| r.get(0),
        )
        .optional()?)
}

/// "approve" or "reject" on the first line of a reply.
fn approval_word(text: &str) -> Option<(bool, String)> {
    let mut lines = text.lines().skip_while(|l| l.trim().is_empty());
    let first = lines.next()?.trim().to_lowercase();
    let word: String = first
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    let approve = match word.as_str() {
        "approve" | "approved" | "yes" | "lgtm" => true,
        "reject" | "rejected" | "no" | "deny" | "denied" => false,
        _ => return None,
    };
    let rest_first = first
        .split_once(char::is_whitespace)
        .map(|x| x.1)
        .unwrap_or("");
    let reason = std::iter::once(rest_first)
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    Some((approve, tidy(&reason).chars().take(1000).collect()))
}

fn live_post(s: &Store, space: &str, post: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0",
            params![post, space],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn live_comment(s: &Store, post: &str, comment: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM comments WHERE id = ?1 AND post = ?2 AND deleted = 0",
            params![comment, post],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn decide(srv: &Server, s: &Store, st: &Settings, m: &InMail) -> Result<Decision> {
    if !m.message_id.is_empty() {
        let seen: Option<(String, Option<String>)> = s
            .conn()
            .query_row(
                "SELECT post, comment FROM srv_mail_messages WHERE message_id = ?1 AND direction = 'in'",
                [&m.message_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((post, comment)) = seen {
            return Ok(Decision::Duplicate(
                json!({"accepted": true, "duplicate": true, "post": post, "comment": comment}),
            ));
        }
    }
    let mut target = None;
    for r in &m.recipients {
        if let Some(t) = resolve(s, st, r)? {
            target = Some(t);
            break;
        }
    }
    let Some(t) = target else {
        return Ok(refuse(
            "no_such_address",
            "There's no project at that address.",
        ));
    };
    if let Some(k) = &t.unsub {
        return Ok(Decision::Done(unsubscribe::by_mail(s, &t.space, k)?));
    }
    if t.desk {
        return Ok(Decision::Desk(t.space, t.token));
    }
    let Some(row) = space_row(s, &t.space)?.filter(|r| r.enabled) else {
        return Ok(refuse("disabled", "That project doesn't take mail."));
    };
    let name = space_name(s, &t.space)?;
    let addr = row.address(&st.domain);
    // A reply address works only for the address it was made for.
    let token = match &t.token {
        Some(k) => match check_token(s, k)? {
            // A Counter ticket's token works only on the desk's address,
            // so a customer never joins the ticket's thread.
            Some(tr) if tr.space == t.space && tr.email == m.from && tr.purpose != "ticket" => {
                Some(tr)
            }
            _ => {
                return Ok(refuse(
                    "bad_reply_address",
                    format!("That reply address wasn't made for {}, or has expired. Write to {addr} instead.", m.from),
                ))
            }
        },
        None => None,
    };
    let verified = m.auth.verified(&m.from);
    let dmarc_ok = m.auth.dmarc != "fail";
    let mut who = None;
    if verified {
        if let Some(account) = linked_account(s, &m.from)? {
            if s.role(&t.space, &account)?.is_some() {
                // @furnace signs what mail brings in, so what holds the
                // person holds their mail.
                if !crate::perms::can(s, &account, &t.space, "comment.create")? {
                    return Ok(refuse(
                        "not_allowed",
                        "You can't write in that space at the moment.",
                    ));
                }
                who = Some(Who::Member { account });
            }
        }
    }
    if who.is_none() {
        if let Some(n) = stakeholder_name(s, &t.space, &m.from)? {
            if verified || (token.is_some() && dmarc_ok) {
                who = Some(Who::Stakeholder {
                    email: m.from.clone(),
                    name: if n.is_empty() { m.from_name.clone() } else { n },
                });
            }
        }
    }
    // Someone a member emailed from the space may answer on their reply address.
    if who.is_none() && token.is_some() && dmarc_ok {
        who = Some(Who::Guest {
            email: m.from.clone(),
            name: m.from_name.clone(),
        });
    }
    // People outside a space with a Counter open tickets.
    if who.is_none() && crate::desk::inbox::takes_space_mail(s, &t.space)? {
        return Ok(Decision::Desk(t.space, None));
    }
    let who = match who {
        Some(w) => w,
        None => match row.guests.as_str() {
            "guest" => Who::Guest {
                email: m.from.clone(),
                name: m.from_name.clone(),
            },
            "moderate" => {
                let post = by_refs(s, &t.space, &m.refs)?.map(|x| x.0);
                return Ok(Decision::Hold(Box::new(HoldPlan {
                    space: t.space,
                    address: t.address,
                    post,
                })));
            }
            _ => {
                return Ok(refuse(
                    "not_a_member",
                    format!("Only members of {name} can write to {addr}, from an address they have linked and that passes SPF, DKIM and DMARC."),
                ))
            }
        },
    };
    // What it answers.
    let mut target_post = None;
    let mut approval = None;
    if let Some(tr) = &token {
        if let Some(p) = tr
            .post
            .as_deref()
            .filter(|p| live_post(s, &t.space, p).unwrap_or(false))
        {
            let c = tr
                .comment
                .clone()
                .filter(|c| live_comment(s, p, c).unwrap_or(false));
            target_post = Some((p.to_string(), c));
        }
        if tr.purpose == "approval" {
            if let Some((yes, reason)) = approval_word(&new_part(&m.text)) {
                approval = Some((tr.clone(), yes, reason));
            }
        }
    }
    if target_post.is_none() {
        target_post = by_refs(s, &t.space, &m.refs)?;
    }
    // Only members comment on a Counter ticket's thread; others' answers
    // go to the ticket as a customer's, so they never join the thread.
    if let Some((p, _)) = &target_post {
        if !matches!(who, Who::Member { .. }) && crate::desk::inbox::is_ticket_post(s, p)? {
            return Ok(Decision::Desk(t.space, None));
        }
    }
    let task =
        t.task || (target_post.is_none() && m.subject.to_ascii_lowercase().starts_with("task:"));
    let _ = srv;
    Ok(Decision::Go(Box::new(Plan {
        space: t.space,
        address: t.address,
        who,
        target: target_post,
        task,
        approval,
    })))
}

// MARK: landing

fn who_display(s: &Store, who: &Who) -> Result<(String, String)> {
    Ok(match who {
        Who::Member { account } => {
            let p = s.person(account)?;
            (p.name.clone(), format!("@{}", p.handle))
        }
        Who::Stakeholder { email, name } | Who::Guest { email, name } => {
            if name.is_empty() {
                (email.clone(), email.clone())
            } else {
                (name.clone(), format!("{name} <{email}>"))
            }
        }
    })
}

fn field(label: &str, value: impl Into<String>) -> CardField {
    CardField {
        label: label.into(),
        value: value.into().chars().take(500).collect(),
    }
}

fn mail_card(s: &Store, plan: &Plan, m: &InMail, files: &str, note: Option<&str>) -> Result<Card> {
    let (name, from) = who_display(s, &plan.who)?;
    let mut fields = vec![
        field("Source", "Email"),
        field("From", from),
        field("Sender", plan.who.kind()),
        field("To", plan.address.clone()),
        field("SPF", AuthResults::or_none(&m.auth.spf)),
        field("DKIM", m.auth.dkim_text()),
        field("DMARC", AuthResults::or_none(&m.auth.dmarc)),
    ];
    if m.html_only {
        fields.push(field("Format", "converted from HTML"));
    }
    if !files.is_empty() {
        fields.push(field("Attachments", files));
    }
    if let Some(n) = note {
        fields.push(field("Note", n));
    }
    Ok(Card {
        kind: "email".into(),
        title: format!("Email from {name}").chars().take(200).collect(),
        fields,
        actions: vec![],
    })
}

fn max_comment_seq(s: &Store, post: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT coalesce(max(seq), 0) FROM comments WHERE post = ?1",
        [post],
        |r| r.get(0),
    )?)
}

fn max_activity(s: &Store, space: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT coalesce(max(activity_seq), 0) FROM posts WHERE space = ?1",
        [space],
        |r| r.get(0),
    )?)
}

fn add_participant(
    s: &Store,
    space: &str,
    post: &str,
    kind: &str,
    email: &str,
    name: &str,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_mail_participants(post, email, space, kind, name, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(post, email) DO UPDATE SET seq = max(seq, excluded.seq)",
        params![post, email, space, kind, name, max_comment_seq(s, post)?],
    )?;
    Ok(())
}

/// Puts a message in the space: a post (and task) or a comment, with its
/// files. Answers the webhook's result.
fn land(
    srv: &Server,
    s: &mut Store,
    plan: &Plan,
    m: &InMail,
    files: &[FileRef],
    skipped: &[String],
    note: Option<&str>,
) -> Result<Value> {
    if s.role(&plan.space, &srv.bot.account)?.is_none() {
        return Ok(
            json!({"accepted": false, "reason": "no_furnace", "bounce": "This project can't take mail right now."}),
        );
    }
    if let Some((tr, approve, reason)) = &plan.approval {
        let (name, _) = who_display(s, &plan.who)?;
        let r = record_approval(srv, s, tr, &name, *approve, "reply", reason)?;
        if !m.message_id.is_empty() {
            remember(
                s,
                &m.message_id,
                &plan.space,
                tr.post.as_deref().unwrap_or(""),
                None,
                "in",
                &m.from,
            )?;
        }
        return Ok(json!({"accepted": true, "action": "approval", "approval": r}));
    }
    let raw = if plan.target.is_some() {
        new_part(&m.text)
    } else {
        m.text.clone()
    };
    let mut body = body_text(&raw);
    if body.is_empty() {
        body = if files.is_empty() {
            "(no text)".into()
        } else {
            "(files attached)".into()
        };
    }
    let body = match crate::guard::clean(s, &body) {
        Ok(b) => b,
        Err(e) => {
            return Ok(
                json!({"accepted": false, "reason": "secret", "bounce": format!("Not posted: {e}")}),
            )
        }
    };
    let mut summary = vec![];
    if !files.is_empty() {
        summary.push(format!("{} attached", files.len()));
    }
    if !skipped.is_empty() {
        summary.push(format!("skipped {}", skipped.join("; ")));
    }
    let card = mail_card(s, plan, m, &summary.join("; "), note)?;
    let (action, post, comment, task) = match &plan.target {
        Some((post, parent)) => {
            let c = new_id("c");
            srv.wf_apply(
                s,
                &plan.space,
                Op::CommentCreate {
                    comment: c.clone(),
                    post: post.clone(),
                    parent: parent.clone(),
                    body,
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: Some(card),
                },
            )?;
            ("comment", post.clone(), Some(c), None)
        }
        None => {
            let mut title = m.subject.clone();
            if plan.task && title.to_ascii_lowercase().starts_with("task:") {
                title = title[5..].trim().to_string();
            }
            if title.is_empty() {
                title = "(no subject)".into();
            }
            let title: String = title.chars().take(200).collect();
            let title = match crate::guard::clean(s, &title) {
                Ok(t) => t,
                Err(e) => {
                    return Ok(
                        json!({"accepted": false, "reason": "secret", "bounce": format!("Not posted: {e}")}),
                    )
                }
            };
            let p = new_id("p");
            srv.wf_apply(
                s,
                &plan.space,
                Op::PostCreate {
                    post: p.clone(),
                    title: title.clone(),
                    body,
                    post_type: if plan.task {
                        PostType::Request
                    } else {
                        PostType::Discussion
                    },
                    no_bump: false,
                    card: Some(card),
                },
            )?;
            let task = if plan.task {
                let t = new_id("t");
                srv.wf_apply(
                    s,
                    &plan.space,
                    Op::TaskSet {
                        task: t.clone(),
                        post: p.clone(),
                        comment: None,
                        title,
                        owner: None,
                        due: None,
                        status: TaskStatus::default(),
                        priority: 0,
                        labels: vec!["email".into()],
                        start: None,
                        milestone: None,
                        depends_on: None,
                        clear: vec![],
                        work: Default::default(),
                        estimate_minutes: None,
                    },
                )?;
                Some(t)
            } else {
                None
            };
            (if plan.task { "task" } else { "post" }, p, None, task)
        }
    };
    let on = comment.clone().unwrap_or_else(|| post.clone());
    for f in files {
        srv.wf_apply(
            s,
            &plan.space,
            Op::Attach {
                target: on.clone(),
                file: f.clone(),
                on: true,
            },
        )?;
    }
    if !m.message_id.is_empty() {
        remember(
            s,
            &m.message_id,
            &plan.space,
            &post,
            comment.as_deref(),
            "in",
            &m.from,
        )?;
    }
    match &plan.who {
        Who::Stakeholder { email, name } => {
            add_participant(s, &plan.space, &post, "stakeholder", email, name)?
        }
        Who::Guest { email, name } => add_participant(s, &plan.space, &post, "guest", email, name)?,
        Who::Member { .. } => {}
    }
    Ok(
        json!({"accepted": true, "action": action, "space": plan.space, "post": post, "comment": comment,
        "task": task, "sender": plan.who.kind(), "attachments": files.len(), "skipped": skipped}),
    )
}

pub(crate) fn remember(
    s: &Store,
    message_id: &str,
    space: &str,
    post: &str,
    comment: Option<&str>,
    dir: &str,
    sender: &str,
) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_mail_messages(message_id, space, post, comment, direction, sender, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![message_id, space, post, comment, dir, sender, now_ms()],
    )?;
    Ok(())
}

/// Uploads a message's files as @furnace; answers those taken and a note
/// for each one left out.
fn upload_files(srv: &Shared, files: &[InFile]) -> (Vec<FileRef>, Vec<String>) {
    use sha2::Digest;
    let limit = srv
        .with_store(|s| Ok(crate::admin::upload_limit_bytes(s)))
        .unwrap_or(4 * 1024 * 1024);
    let (mut ok, mut skipped) = (vec![], vec![]);
    for (i, f) in files.iter().enumerate() {
        let name = blastfurnace_proto::files::sanitize_name(&f.name);
        if i >= MAX_ATTACHMENTS {
            skipped.push(format!("{name} (more than {MAX_ATTACHMENTS} files)"));
            continue;
        }
        if f.bytes.is_empty() {
            continue;
        }
        if f.bytes.len() > limit {
            skipped.push(format!("{name} (too big)"));
            continue;
        }
        let r = (|| -> Result<FileRef> {
            let up = crate::attachments::upload_new(srv, &srv.bot.account, &f.bytes)?;
            let id = up["upload"].as_str().context("no upload")?.to_string();
            let fin = crate::attachments::Finish {
                sha256: hex::encode(sha2::Sha256::digest(&f.bytes)),
                name: name.clone(),
                mime: f.mime.clone(),
                one_request: false,
            };
            let done = crate::attachments::upload_finish(srv, &srv.bot.account, &id, &fin)?;
            Ok(serde_json::from_value(done["file"].clone())?)
        })();
        match r {
            Ok(fr) => ok.push(fr),
            Err(e) => {
                let why = e.to_string();
                let why = why.split(':').next().unwrap_or("refused");
                skipped.push(format!("{name} ({why})"));
            }
        }
    }
    (ok, skipped)
}

// MARK: the inbound webhook

static LIMITS: LazyLock<Mutex<HashMap<String, (Instant, u32)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn allow(key: &str, per_minute: u32) -> bool {
    let mut m = LIMITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if m.len() > 10_000 {
        m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(60));
    }
    let e = m.entry(key.to_string()).or_insert((now, 0));
    if now.duration_since(e.0) >= Duration::from_secs(60) {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 <= per_minute
}

#[derive(Debug, Default, Deserialize)]
struct InQ {
    /// The envelope recipient, for relays that give it.
    #[serde(default)]
    rcpt: Option<String>,
}

/// Whether the webhook is signed with the email channel's inbound secret.
fn signed(secret: &str, h: &HeaderMap, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    if let Some(sig) = h
        .get("x-blastfurnace-signature")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .and_then(|v| hex::decode(v.trim()).ok())
    {
        return same(&hmac256(secret.as_bytes(), body), &sig);
    }
    // Providers that can only add a header send the secret itself.
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| same(t.trim().as_bytes(), secret.as_bytes()))
}

/// Handles one webhook call: (HTTP status, answer).
fn receive(srv: &Shared, q: &InQ, h: &HeaderMap, body: &[u8]) -> Result<(StatusCode, Value)> {
    let (st, secret) = srv.with_store(|s| {
        Ok((
            settings(s),
            crate::tuyeres::email_channel(srv, s)?.map(|(_, k)| k),
        ))
    })?;
    let Some(secret) = secret.filter(|k| !k.is_empty() && st.enabled && !st.domain.is_empty())
    else {
        return Ok((
            StatusCode::NOT_FOUND,
            json!({"error": "not found: project mail isn't set up on this server"}),
        ));
    };
    if !signed(&secret, h, body) {
        return Ok((
            StatusCode::UNAUTHORIZED,
            json!({"error": "unauthorized: the signature doesn't match"}),
        ));
    }
    if body.len() as u64 > st.max_bytes {
        return Ok((
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"accepted": false, "reason": "too_big",
                "bounce": format!("Your message is larger than this project takes ({} MB).", st.max_bytes / (1024 * 1024)).replace("(0 MB)", &format!("({} KB)", st.max_bytes / 1024))}),
        ));
    }
    let rcpt: Vec<String> = q
        .rcpt
        .iter()
        .flat_map(|r| r.split(','))
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    let is_json = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("application/json"));
    let parsed = if is_json {
        parse_json(body, &rcpt, &st.authserv_id)
    } else {
        parse_raw(body, &rcpt, &st.authserv_id)
    };
    let m = match parsed {
        Ok(m) => m,
        Err(e) => {
            return Ok((
                StatusCode::BAD_REQUEST,
                json!({"accepted": false, "reason": "malformed", "error": e.to_string()}),
            ))
        }
    };
    if let Some(reports) = &m.dsn {
        // A bounce or delivery report for mail the server sent.
        let v = srv.with_store(|s| delivery::record(s, reports))?;
        return Ok((StatusCode::OK, v));
    }
    if m.auto {
        // Never answer an auto-reply or a bounce: that's how mail loops start.
        return Ok((
            StatusCode::OK,
            json!({"accepted": false, "reason": "auto_submitted", "bounce": null}),
        ));
    }
    if !allow(&format!("mail:{}", m.from), PER_SENDER) {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "slow down: too many messages from that sender"}),
        ));
    }
    let d = srv.with_store(|s| decide(srv, s, &st, &m))?;
    let plan = match d {
        Decision::Refuse { reason, bounce } => {
            return Ok((
                StatusCode::OK,
                json!({"accepted": false, "reason": reason, "bounce": bounce}),
            ))
        }
        Decision::Duplicate(v) | Decision::Done(v) => return Ok((StatusCode::OK, v)),
        Decision::Hold(h) => {
            // Its files are kept (encrypted, as uploads) until a space admin answers.
            let (files, skipped) = upload_files(srv, &m.files);
            let id = srv.with_store(|s| hold(s, &h, &m, &files, &skipped))?;
            return Ok((
                StatusCode::OK,
                json!({"accepted": true, "action": "held", "held": id, "space": h.space,
                    "attachments": files.len(), "skipped": skipped}),
            ));
        }
        Decision::Go(p) => p,
        Decision::Desk(space, token) => {
            let (files, skipped) = upload_files(srv, &m.files);
            let dm = crate::desk::inbox::DeskMail {
                space,
                token,
                from: m.from.clone(),
                from_name: m.from_name.clone(),
                subject: m.subject.clone(),
                text: m.text.clone(),
                message_id: m.message_id.clone(),
                refs: m.refs.clone(),
                verified: m.auth.verified(&m.from),
                dmarc_fail: m.auth.dmarc == "fail",
                files,
                skipped,
            };
            let out = srv.with_store(|s| crate::desk::inbox::land(srv, s, &dm))?;
            srv.notify_pub();
            wake();
            return Ok((StatusCode::OK, out));
        }
    };
    let (files, skipped) = if plan.approval.is_some() {
        (vec![], vec![])
    } else {
        upload_files(srv, &m.files)
    };
    let out = srv.with_store(|s| land(srv, s, &plan, &m, &files, &skipped, None))?;
    srv.notify_pub();
    wake();
    Ok((StatusCode::OK, out))
}

async fn inbound_route(
    State(srv): State<Shared>,
    Query(q): Query<InQ>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let s2 = srv.clone();
    match blocking(move || receive(&s2, &q, &h, &body)).await {
        Ok((code, v)) => (code, Json(v)).into_response(),
        Err(e) => {
            crate::report!("mail: inbound: {}", e.1);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "the server couldn't take that message; try again later"})),
            )
                .into_response()
        }
    }
}

// MARK: moderation

/// How long held mail waits for a space admin.
const HELD_TTL: i64 = 30 * 86_400_000;

/// Keeps a message for a space admin, with the files already uploaded
/// from it. Answers its id.
fn hold(
    s: &Store,
    h: &HoldPlan,
    m: &InMail,
    files: &[FileRef],
    skipped: &[String],
) -> Result<String> {
    let id = new_id("mh");
    s.conn().execute(
        "INSERT INTO srv_mail_held(id, space, sender, subject, mail, at, post, skipped) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, h.space, m.from, m.subject.chars().take(300).collect::<String>(),
            serde_json::to_string(&(m, &h.address))?, now_ms(), h.post, serde_json::to_string(skipped)?],
    )?;
    for f in files {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_mail_held_files(held, file) VALUES (?1, ?2)",
            params![id, f.id],
        )?;
    }
    Ok(id)
}

/// Whether held mail keeps a file (the attachment sweep leaves it).
pub fn holds_file(s: &Store, file: &str) -> Result<bool> {
    Ok(s.conn()
        .prepare("SELECT 1 FROM srv_mail_held_files WHERE file = ?1")?
        .exists([file])?)
}

/// The files kept with held mail.
fn held_files(s: &Store, id: &str) -> Result<Vec<FileRef>> {
    let mut q = s.conn().prepare(
        "SELECT f.id, f.name, f.mime, f.size, f.sha256, f.width, f.height FROM srv_mail_held_files h
         JOIN srv_att_files f ON f.id = h.file WHERE h.held = ?1 ORDER BY f.created_at, f.id",
    )?;
    let v = q
        .query_map([id], |r| {
            Ok(FileRef {
                id: r.get(0)?,
                name: r.get(1)?,
                mime: r.get(2)?,
                size: r.get::<_, i64>(3)? as u64,
                sha256: r.get(4)?,
                width: r.get(5)?,
                height: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

/// Lets go of held mail's files; unless `keep`, they are deleted.
fn release_files(s: &Store, id: &str, keep: bool) -> Result<()> {
    let files: Vec<String> = s
        .conn()
        .prepare("SELECT file FROM srv_mail_held_files WHERE held = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    s.conn()
        .execute("DELETE FROM srv_mail_held_files WHERE held = ?1", [id])?;
    if !keep {
        for f in files {
            if !holds_file(s, &f)? {
                crate::attachments::forget_unattached(s, &f)?;
            }
        }
    }
    Ok(())
}

/// Drops held mail nobody answered in time, and its files.
fn expire_held(s: &Store, now: i64) -> Result<usize> {
    let old: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_mail_held WHERE at < ?1")?
        .query_map([now - HELD_TTL], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in &old {
        release_files(s, id, false)?;
        s.conn()
            .execute("DELETE FROM srv_mail_held WHERE id = ?1", [id])?;
    }
    Ok(old.len())
}

pub fn held(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins see held mail"
    );
    let mut q = s.conn().prepare(
        "SELECT id, sender, subject, mail, at, post, skipped FROM srv_mail_held WHERE space = ?1 ORDER BY at",
    )?;
    let rows = q
        .query_map([space], |r| {
            let mail: (InMail, String) =
                serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
            let skipped: Value = r
                .get::<_, Option<String>>(6)?
                .and_then(|x| serde_json::from_str(&x).ok())
                .unwrap_or_else(|| json!([]));
            let at = r.get::<_, i64>(4)?;
            Ok(json!({"id": r.get::<_, String>(0)?, "from": r.get::<_, String>(1)?, "name": mail.0.from_name,
                "subject": r.get::<_, String>(2)?, "excerpt": mail.0.text.chars().take(300).collect::<String>(),
                "spf": mail.0.auth.spf, "dkim": mail.0.auth.dkim, "dmarc": mail.0.auth.dmarc, "at": at,
                "expires_at": at + HELD_TTL, "post": r.get::<_, Option<String>>(5)?, "skipped": skipped}))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for mut v in rows {
        let files = held_files(s, v["id"].as_str().unwrap_or(""))?;
        v["files"] = json!(files
            .iter()
            .map(|f| json!({"name": f.name, "mime": f.mime, "size": f.size}))
            .collect::<Vec<_>>());
        out.push(v);
    }
    Ok(Value::Array(out))
}

/// Accepts held mail as a guest's, with the files kept from it, or drops
/// it and its files (space admins).
pub fn moderate(srv: &Server, s: &mut Store, actor: &str, id: &str, accept: bool) -> Result<Value> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT space, mail FROM srv_mail_held WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (space, mail) = row.context("not found: no such held mail")?;
    ensure!(
        is_space_admin(s, &space, actor)?,
        "forbidden: space admins moderate mail"
    );
    let files = held_files(s, id)?;
    let skipped: Vec<String> = s
        .conn()
        .query_row(
            "SELECT skipped FROM srv_mail_held WHERE id = ?1",
            [id],
            |r| r.get::<_, Option<String>>(0),
        )?
        .and_then(|x| serde_json::from_str(&x).ok())
        .unwrap_or_default();
    release_files(s, id, accept)?;
    s.conn()
        .execute("DELETE FROM srv_mail_held WHERE id = ?1", [id])?;
    db::audit(s, actor, "mail_moderate", &format!("{id} accept={accept}"))?;
    if !accept {
        return Ok(json!({"accepted": false, "files_deleted": files.len()}));
    }
    let (m, address): (InMail, String) = serde_json::from_str(&mail)?;
    let target = by_refs(s, &space, &m.refs)?;
    let plan = Plan {
        space,
        task: target.is_none()
            && (address.contains("+task@") || m.subject.to_ascii_lowercase().starts_with("task:")),
        address,
        who: Who::Guest {
            email: m.from.clone(),
            name: m.from_name.clone(),
        },
        target,
        approval: None,
    };
    let who = s.person(actor)?;
    let note = format!("held for moderation; accepted by @{}", who.handle);
    land(srv, s, &plan, &m, &files, &skipped, Some(&note))
}

// MARK: approvals

#[derive(Debug, Deserialize)]
pub struct ApprovalReq {
    pub post: String,
    pub action: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub to: Option<Vec<String>>,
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

/// Whether the space keeps an action for a native approval: email
/// answers to it are recorded but never count.
fn needs_native(s: &Store, space: &str, action: &str) -> Result<bool> {
    Ok(crate::flux::policy(s, space)?
        .native_only
        .iter()
        .any(|a| a == action))
}

fn post_row(s: &Store, post: &str) -> Result<(String, String, String)> {
    s.conn()
        .query_row(
            "SELECT space, title, body FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found: no such post")
}

/// Asks stakeholders for an approval by email (reviewers and admins).
pub fn request_approval(srv: &Server, s: &Store, actor: &str, req: &ApprovalReq) -> Result<Value> {
    let (space, title, _) = post_row(s, &req.post)?;
    ensure!(
        matches!(
            s.role(&space, actor)?.as_deref(),
            Some("owner" | "admin" | "reviewer")
        ),
        "forbidden: reviewers and admins ask for approvals"
    );
    let st = settings(s);
    let row = space_row(s, &space)?
        .filter(|r| r.enabled && !st.domain.is_empty())
        .context("invalid: the space's mail address is off; turn it on first (space_mail_set)")?;
    let action = action_word(&req.action)?;
    let to = recipients(s, &space, &req.post, req.to.as_deref(), true)?;
    let native = needs_native(s, &space, &action)?;
    let summary: String = tidy(
        req.summary
            .as_deref()
            .filter(|x| !x.trim().is_empty())
            .unwrap_or(&title),
    )
    .chars()
    .take(2000)
    .collect();
    let id = new_id("ma");
    let emails: Vec<&str> = to.iter().map(|(e, _)| e.as_str()).collect();
    s.conn().execute(
        "INSERT INTO srv_mail_approval_requests(id, space, post, action, native, summary, recipients, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, space, req.post, action, native, summary, serde_json::to_string(&emails)?, actor, now_ms()],
    )?;
    let me = s.person(actor)?;
    let name = space_name(s, &space)?;
    let base = srv.config.public_url.trim_end_matches('/').to_string();
    for (email, _) in &to {
        let tok = issue(
            s,
            &space,
            Some(&req.post),
            None,
            email,
            "approval",
            Some(&id),
            APPROVAL_TTL,
        )?;
        let mut text = format!(
            "{} asks for your approval: {action}\n\n{summary}\n\nOn “{title}” in {name}.\n\nApprove: {base}/v1/mail/act/{tok}?answer=approve\nReject:  {base}/v1/mail/act/{tok}?answer=reject\n\nOr reply to this email with “approve” or “reject” on the first line (anything after it is your reason). The link and the reply address work once, and only for you.",
            me.name
        );
        if native {
            text.push_str("\n\nThis action needs an approval in Blastfurnace itself; your answer is recorded but doesn't complete it on its own.");
        }
        queue(
            s,
            &st,
            &space,
            Some(&req.post),
            email,
            &format!("{} via {name}", me.name),
            &format!("Approval asked: {action} — {title}"),
            &text,
            &row.reply_address(&st.domain, &tok),
            in_reply_to(s, &req.post)?,
            "approval",
        )?;
    }
    db::audit(
        s,
        actor,
        "email_approval",
        &format!("{id} {action} {}", req.post),
    )?;
    wake();
    Ok(json!({"request": id, "action": action, "native": native, "to": emails}))
}

fn record_approval(
    srv: &Server,
    s: &mut Store,
    tr: &TokenRow,
    name: &str,
    approve: bool,
    via: &str,
    reason: &str,
) -> Result<Value> {
    ensure!(!tr.used, "invalid: that approval was already answered");
    let request = tr.request.clone().context("not found: no such approval")?;
    let (space, post, action, native): (String, String, String, bool) = s
        .conn()
        .query_row(
            "SELECT space, post, action, native FROM srv_mail_approval_requests WHERE id = ?1",
            [&request],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .context("not found: no such approval")?;
    let satisfies = approve && !native;
    let reason = crate::guard::clean(s, reason).unwrap_or_default();
    s.conn().execute(
        "UPDATE srv_mail_tokens SET used_at = ?2 WHERE id = ?1",
        params![tr.id, now_ms()],
    )?;
    s.conn().execute(
        "INSERT INTO srv_mail_approvals(id, request, email, name, approve, assurance, satisfies, via, reason, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(request, email) DO UPDATE SET approve = excluded.approve, satisfies = excluded.satisfies,
           via = excluded.via, reason = excluded.reason, at = excluded.at",
        params![new_id("mv"), request, tr.email, name, approve, EMAIL_ASSURANCE, satisfies, via, reason, now_ms()],
    )?;
    let word = if approve { "approved" } else { "rejected" };
    let mut body = format!("{name} ({}) {word} by email: {action}.", tr.email);
    if !reason.is_empty() {
        body.push_str(&format!("\n\n{}", body_text(&reason)));
    }
    let card = Card {
        kind: "email_approval".into(),
        title: format!("{name} {word} by email")
            .chars()
            .take(200)
            .collect(),
        fields: vec![
            field("Source", "Email"),
            field("Action", action.clone()),
            field("Answer", if approve { "approve" } else { "reject" }),
            field("From", format!("{name} <{}>", tr.email)),
            field("Assurance", EMAIL_ASSURANCE),
            field(
                "Counts",
                if satisfies {
                    "yes"
                } else if native {
                    "no: this action needs a native approval"
                } else {
                    "no"
                },
            ),
            field("Via", via),
        ],
        actions: vec![],
    };
    if s.role(&space, &srv.bot.account)?.is_some() && live_post(s, &space, &post)? {
        srv.wf_apply(
            s,
            &space,
            Op::CommentCreate {
                comment: new_id("c"),
                post: post.clone(),
                parent: None,
                body,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: Some(card),
            },
        )?;
    }
    Ok(
        json!({"request": request, "post": post, "action": action, "email": tr.email, "approve": approve,
        "assurance": EMAIL_ASSURANCE, "satisfies": satisfies, "via": via}),
    )
}

/// Email approvals for a request or a post, for the space's members.
pub fn approvals(
    s: &Store,
    actor: &str,
    request: Option<&str>,
    post: Option<&str>,
) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, space, post, action, native, summary, recipients, created_by, created_at FROM srv_mail_approval_requests
         WHERE (?1 IS NULL OR id = ?1) AND (?2 IS NULL OR post = ?2) ORDER BY created_at",
    )?;
    let reqs = q
        .query_map(params![request, post], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                json!({"request": r.get::<_, String>(0)?, "post": r.get::<_, String>(2)?, "action": r.get::<_, String>(3)?,
                    "native": r.get::<_, bool>(4)?, "summary": r.get::<_, String>(5)?,
                    "to": serde_json::from_str::<Value>(&r.get::<_, String>(6)?).unwrap_or_default(),
                    "asked_by": r.get::<_, String>(7)?, "at": r.get::<_, i64>(8)?}),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for (id, space, mut v) in reqs {
        if s.role(&space, actor)?.is_none() && !db::is_admin(s, actor)? {
            continue;
        }
        let mut a = s.conn().prepare(
            "SELECT email, name, approve, assurance, satisfies, via, reason, at FROM srv_mail_approvals WHERE request = ?1 ORDER BY at",
        )?;
        let answers = a
            .query_map([&id], |r| {
                Ok(json!({"email": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "approve": r.get::<_, bool>(2)?,
                    "assurance": r.get::<_, String>(3)?, "satisfies": r.get::<_, bool>(4)?, "via": r.get::<_, String>(5)?,
                    "reason": r.get::<_, String>(6)?, "at": r.get::<_, i64>(7)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        v["satisfied"] = json!(answers.iter().any(|x| x["satisfies"] == true));
        v["answers"] = Value::Array(answers);
        out.push(v);
    }
    Ok(Value::Array(out))
}

/// Whether an email approval request has an answer that counts. Code that
/// gates an action on it asks this; `false` for native-only actions.
pub fn email_approved(s: &Store, request: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_mail_approvals WHERE request = ?1 AND approve = 1 AND satisfies = 1 LIMIT 1",
            [request],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn esc(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn page(title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>{t}</title>\
         <style>body{{font:16px/1.5 system-ui,sans-serif;max-width:36em;margin:3em auto;padding:0 1em}}button{{font-size:1em;padding:.5em 1.2em;margin-right:.5em}}</style></head>\
         <body><h1>{t}</h1>{body}</body></html>",
        t = esc(title)
    );
    let mut r = Html(html).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'"
            .parse()
            .expect("static header"),
    );
    h.insert(
        header::REFERRER_POLICY,
        "no-referrer".parse().expect("static header"),
    );
    h.insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    r
}

#[derive(Debug, Default, Deserialize)]
struct ActQ {
    #[serde(default)]
    answer: Option<String>,
}

/// The link in an approval mail. Opening it changes nothing (mail
/// scanners open links); the button posts the answer.
async fn act_page(
    State(srv): State<Shared>,
    Path(token): Path<String>,
    Query(q): Query<ActQ>,
) -> Response {
    if !allow("mail-act", 600) {
        return page("Try again soon", "<p>Too many requests.</p>");
    }
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let Some(tr) = check_token(s, &token)?.filter(|t| t.purpose == "approval") else {
                return Ok(None);
            };
            let (action, summary): (String, String) = s.conn().query_row(
                "SELECT action, summary FROM srv_mail_approval_requests WHERE id = ?1",
                [tr.request.as_deref().unwrap_or("")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(Some((tr.used, action, summary, token)))
        })
    })
    .await;
    match r {
        Ok(Some((true, ..))) => page(
            "Already answered",
            "<p>This approval was already answered.</p>",
        ),
        Ok(Some((false, action, summary, token))) => {
            let want = q.answer.as_deref().unwrap_or("");
            let button = |a: &str, label: &str| {
                format!(
                    "<button name=\"answer\" value=\"{a}\"{}>{label}</button>",
                    if want == a { " autofocus" } else { "" }
                )
            };
            page(
                &format!("Approval asked: {action}"),
                &format!(
                    "<p>{}</p><form method=\"post\" action=\"{}\"><p><label>Reason (optional)<br><textarea name=\"reason\" rows=\"3\" cols=\"40\"></textarea></label></p>{}{}</form>",
                    esc(&summary),
                    esc(&format!("/v1/mail/act/{token}")),
                    button("approve", "Approve"),
                    button("reject", "Reject")
                ),
            )
        }
        _ => page(
            "Link not valid",
            "<p>This link is wrong or has expired.</p>",
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ActB {
    #[serde(default)]
    answer: String,
    #[serde(default)]
    reason: String,
}

async fn act_post(
    State(srv): State<Shared>,
    Path(token): Path<String>,
    Form(b): Form<ActB>,
) -> Response {
    if !allow("mail-act", 600) {
        return page("Try again soon", "<p>Too many requests.</p>");
    }
    let approve = match b.answer.as_str() {
        "approve" => true,
        "reject" => false,
        _ => return page("Choose an answer", "<p>Approve or reject.</p>"),
    };
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let Some(tr) = check_token(s, &token)?.filter(|t| t.purpose == "approval") else {
                bail!("not found: link");
            };
            let name = stakeholder_name(s, &tr.space, &tr.email)?
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| tr.email.clone());
            let reason: String = tidy(&b.reason).chars().take(1000).collect();
            record_approval(&s2, s, &tr, &name, approve, "link", &reason)
        })
    })
    .await;
    srv.notify_pub();
    match r {
        Ok(v) => page(
            "Thank you",
            &format!(
                "<p>Recorded: you {} {}.</p>",
                if approve { "approved" } else { "rejected" },
                esc(v["action"].as_str().unwrap_or(""))
            ),
        ),
        Err(e) if e.1.contains("already") => page(
            "Already answered",
            "<p>This approval was already answered.</p>",
        ),
        Err(_) => page(
            "Link not valid",
            "<p>This link is wrong or has expired.</p>",
        ),
    }
}

// MARK: sending

/// The Message-ID of the mail a post came in on, to thread answers under.
pub(crate) fn in_reply_to(s: &Store, post: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT message_id FROM srv_mail_messages WHERE post = ?1 AND direction = 'in' ORDER BY at LIMIT 1",
            [post],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|m| format!("<{m}>")))
}

/// Queues one message. Its Message-ID is remembered, so an answer's
/// In-Reply-To finds the post.
#[allow(clippy::too_many_arguments)]
pub(crate) fn queue(
    s: &Store,
    st: &Settings,
    space: &str,
    post: Option<&str>,
    to: &str,
    from_name: &str,
    subject: &str,
    text: &str,
    reply_to: &str,
    in_reply_to: Option<String>,
    purpose: &str,
) -> Result<String> {
    let id = new_id("mo");
    let message_id = format!("{id}@{}", st.domain);
    let now = now_ms();
    let text = crate::guard::outbound(s, text);
    s.conn().execute(
        "INSERT INTO srv_mail_outbox(id, space, post, to_addr, from_name, subject, text, message_id, reply_to, in_reply_to, purpose, not_before, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?12)",
        params![id, space, post, to, from_name, subject.chars().take(250).collect::<String>(), text, message_id, reply_to, in_reply_to, purpose, now],
    )?;
    if let Some(p) = post {
        remember(s, &message_id, space, p, None, "out", to)?;
    }
    Ok(id)
}

/// Queues a mail from the server itself (an invitation), not from a
/// space, so it needs the email channel but no mail domain. `id` is the
/// outbox row's (`mo_…`). The text is dropped once it has gone (`drain`):
/// it holds a link that lets someone in.
#[allow(clippy::too_many_arguments)]
pub(crate) fn queue_server(
    srv: &crate::Server,
    s: &Store,
    id: &str,
    to: &str,
    from_name: &str,
    subject: &str,
    text: &str,
    purpose: &str,
) -> Result<()> {
    let from = crate::tuyeres::email_channel(srv, s)?
        .map(|(e, _)| crate::tuyeres::email::address_of(e.0.c("from")))
        .context("the email channel isn't set up or is switched off")?;
    let domain = from.rsplit('@').next().unwrap_or("");
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_mail_outbox(id, space, to_addr, from_name, subject, text, message_id, reply_to, purpose, not_before, created_at, updated_at)
         VALUES (?1, '', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
        params![id, to, from_name, subject.chars().take(250).collect::<String>(), text, format!("{id}@{domain}"), from, purpose, now],
    )?;
    Ok(())
}

static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
/// Counts wakes, so a loop that was busy when one came runs again. Every
/// server in the process wakes (tests run several): a spare pass is cheap.
static WAKES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Sends what's queued soon.
pub fn wake() {
    WAKES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    WAKE.notify_waiters();
}

struct Due {
    id: String,
    space: String,
    purpose: String,
    to: String,
    from_name: String,
    subject: String,
    text: String,
    message_id: String,
    reply_to: String,
    in_reply_to: Option<String>,
    attempts: i64,
    /// Header fields added on the way out (List-Unsubscribe).
    extra: Vec<(String, String)>,
}

/// Sends what is due through the email channel. Answers how many went.
pub async fn drain(srv: &Shared) -> Result<usize> {
    let now = now_ms();
    let (due, chan) = srv.with_store(|s| {
        let mut q = s.conn().prepare(
            "SELECT id, to_addr, from_name, subject, text, message_id, reply_to, in_reply_to, attempts, space, purpose FROM srv_mail_outbox
             WHERE status = 'queued' AND not_before <= ?1 ORDER BY created_at LIMIT 50",
        )?;
        let mut due = q
            .query_map([now], |r| {
                Ok(Due {
                    id: r.get(0)?,
                    to: r.get(1)?,
                    from_name: r.get(2)?,
                    subject: r.get(3)?,
                    text: r.get(4)?,
                    message_id: r.get(5)?,
                    reply_to: r.get(6)?,
                    in_reply_to: r.get(7)?,
                    attempts: r.get(8)?,
                    space: r.get(9)?,
                    purpose: r.get(10)?,
                    extra: vec![],
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let st = settings(s);
        for d in &mut due {
            d.extra = if d.purpose == "invite" {
                crate::onboarding::invites::stop_headers(&srv.config.public_url, s, &d.id, &d.to)?
            } else {
                unsubscribe::headers(s, &st, &srv.config.public_url, d)?
            };
        }
        let chan = if due.is_empty() {
            None
        } else {
            crate::tuyeres::email_channel(srv, s)?.map(|(e, _)| e)
        };
        Ok((due, chan))
    })?;
    let mut sent = 0;
    for d in due {
        let r = match &chan {
            None => Err(anyhow::anyhow!(
                "the email channel isn't set up or is switched off"
            )),
            Some(e) => {
                let m = MailOut {
                    from_name: d.from_name.clone(),
                    to: d.to.clone(),
                    subject: d.subject.clone(),
                    text: d.text.clone(),
                    message_id: format!("<{}>", d.message_id),
                    reply_to: d.reply_to.clone(),
                    references: d.in_reply_to.iter().cloned().collect(),
                    in_reply_to: d.in_reply_to.clone(),
                };
                e.send_mail_with(&m, &d.extra).await
            }
        };
        srv.with_store(|s| {
            match r {
                Ok(_) => {
                    s.conn().execute(
                        "UPDATE srv_mail_outbox SET status = 'sent', attempts = attempts + 1, reason = NULL, updated_at = ?2 WHERE id = ?1",
                        params![d.id, now_ms()],
                    )?;
                    sent += 1;
                }
                Err(e) => {
                    let msg = e.to_string();
                    let (retry, why) = match msg.strip_prefix("retry: ") {
                        Some(m) => (d.attempts + 1 < ATTEMPTS, m.to_string()),
                        None => (false, msg),
                    };
                    let wait = 60_000 * 5i64.pow(d.attempts as u32);
                    s.conn().execute(
                        "UPDATE srv_mail_outbox SET status = ?2, reason = ?3, attempts = attempts + 1, not_before = ?4, updated_at = ?5 WHERE id = ?1",
                        params![d.id, if retry { "queued" } else { "failed" }, why, now_ms() + wait, now_ms()],
                    )?;
                }
            }
            // An invitation's or a client's link isn't kept once it has gone (or won't).
            s.conn().execute(
                "UPDATE srv_mail_outbox SET text = '' WHERE id = ?1 AND purpose IN ('invite', 'client_approval') AND status != 'queued'",
                [&d.id],
            )?;
            Ok(())
        })?;
    }
    Ok(sent)
}

/// Who may get a post by email: the space's stakeholders, and people who
/// wrote to the post by email. Answers (email, kind).
fn recipients(
    s: &Store,
    space: &str,
    post: &str,
    to: Option<&[String]>,
    stakeholders_by_default: bool,
) -> Result<Vec<(String, String)>> {
    let mut allowed: Vec<(String, String)> = vec![];
    let mut q = s
        .conn()
        .prepare("SELECT email FROM srv_mail_stakeholders WHERE space = ?1 ORDER BY added_at")?;
    for e in q.query_map([space], |r| r.get::<_, String>(0))? {
        allowed.push((e?, "stakeholder".into()));
    }
    let mut q = s
        .conn()
        .prepare("SELECT email, kind FROM srv_mail_participants WHERE post = ?1 ORDER BY seq")?;
    let mut on_post = vec![];
    for x in q.query_map([post], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let x = x?;
        on_post.push(x.0.clone());
        if !allowed.iter().any(|(e, _)| *e == x.0) {
            allowed.push(x);
        }
    }
    let out: Vec<(String, String)> = match to {
        Some(list) if !list.is_empty() => {
            let mut out = vec![];
            for e in list {
                let e = clean_email(e)?;
                let Some(a) = allowed.iter().find(|(x, _)| *x == e) else {
                    bail!("invalid: {e} isn't a stakeholder of this space or on this thread; a space admin adds stakeholders");
                };
                if !out.contains(a) {
                    out.push(a.clone());
                }
            }
            out
        }
        _ if stakeholders_by_default => allowed
            .into_iter()
            .filter(|(e, k)| k == "stakeholder" || on_post.contains(e))
            .collect(),
        _ => allowed
            .into_iter()
            .filter(|(e, _)| on_post.contains(e))
            .collect(),
    };
    ensure!(
        !out.is_empty(),
        "invalid: nobody to send to; give to (stakeholders, or people on the thread)"
    );
    ensure!(out.len() <= 100, "invalid: at most 100 recipients");
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct EmailPostReq {
    pub post: String,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub to: Option<Vec<String>>,
    #[serde(default)]
    pub note: Option<String>,
}

/// "Email this" and "Reply by email": sends a post or comment to the
/// people on its thread or the space's stakeholders, each with a reply
/// address (members who can write in the space).
pub fn email_post(s: &Store, actor: &str, req: &EmailPostReq) -> Result<Value> {
    let (space, title, post_body) = post_row(s, &req.post)?;
    ensure!(
        matches!(
            s.role(&space, actor)?.as_deref(),
            Some("owner" | "admin" | "reviewer" | "member")
        ),
        "forbidden: members of the space send its posts by email"
    );
    let st = settings(s);
    let row = space_row(s, &space)?
        .filter(|r| r.enabled && !st.domain.is_empty())
        .context("invalid: the space's mail address is off; turn it on first (space_mail_set)")?;
    let to = recipients(s, &space, &req.post, req.to.as_deref(), false)?;
    let (what, author) = match &req.comment {
        Some(c) => s
            .conn()
            .query_row(
                "SELECT body, author FROM comments WHERE id = ?1 AND post = ?2 AND deleted = 0",
                params![c, req.post],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            .context("not found: no such comment on that post")?,
        None => (
            post_body,
            s.conn()
                .query_row("SELECT author FROM posts WHERE id = ?1", [&req.post], |r| {
                    r.get::<_, String>(0)
                })?,
        ),
    };
    let me = s.person(actor)?;
    let by = s.person(&author)?;
    let name = space_name(s, &space)?;
    let note = req.note.as_deref().map(tidy).unwrap_or_default();
    ensure!(note.len() <= 20_000, "invalid: the note is too long");
    let came_by_mail = in_reply_to(s, &req.post)?;
    let subject = if came_by_mail.is_some() {
        format!("Re: {title}")
    } else {
        title.clone()
    };
    let mut queued = vec![];
    for (email, kind) in &to {
        let tok = issue(
            s,
            &space,
            Some(&req.post),
            req.comment.as_deref(),
            email,
            "reply",
            None,
            REPLY_TTL,
        )?;
        let mut text = String::new();
        if !note.is_empty() {
            text.push_str(&format!("{note}\n\n"));
        }
        if req.comment.is_some() || by.id != me.id {
            text.push_str(&format!("{} wrote:\n\n", by.name));
        }
        text.push_str(&what);
        text.push_str(&format!(
            "\n\n— {} in {name}. Reply to this email to answer; your reply is posted on the thread.",
            me.name
        ));
        queued.push(queue(
            s,
            &st,
            &space,
            Some(&req.post),
            email,
            &format!("{} via {name}", me.name),
            &subject,
            &text,
            &row.reply_address(&st.domain, &tok),
            came_by_mail.clone(),
            "email_post",
        )?);
        // Stakeholders hear about what follows on the thread.
        if kind == "stakeholder" {
            let n = stakeholder_name(s, &space, email)?.unwrap_or_default();
            add_participant(s, &space, &req.post, "stakeholder", email, &n)?;
        }
    }
    db::audit(
        s,
        actor,
        "email_post",
        &format!(
            "{} to {}",
            req.post,
            to.iter()
                .map(|(e, _)| e.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ),
    )?;
    wake();
    Ok(json!({"queued": queued.len(), "to": to.iter().map(|(e, _)| e).collect::<Vec<_>>()}))
}

/// Stakeholders hear about new comments on threads they wrote to (or
/// were sent): one mail per thread, with a reply address.
fn notify_stakeholders(s: &Store, st: &Settings, base: &str) -> Result<usize> {
    if st.domain.is_empty() {
        return Ok(0);
    }
    let mut q = s.conn().prepare(
        "SELECT p.post, p.email, p.space, p.seq FROM srv_mail_participants p
         JOIN srv_mail_spaces m ON m.space = p.space AND m.enabled = 1
         JOIN srv_mail_stakeholders k ON k.space = p.space AND k.email = p.email
         WHERE p.kind = 'stakeholder' AND k.unsubscribed_at IS NULL AND k.bouncing_at IS NULL",
    )?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut n = 0;
    for (post, email, space, seq) in rows {
        let mut c = s.conn().prepare(
            "SELECT c.id, c.body, c.author, c.seq FROM comments c
             WHERE c.post = ?1 AND c.seq > ?2 AND c.deleted = 0
               AND NOT EXISTS (SELECT 1 FROM srv_mail_messages m WHERE m.comment = c.id AND m.sender = ?3)
             ORDER BY c.seq LIMIT 20",
        )?;
        let new = c
            .query_map(params![post, seq, email], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let top = max_comment_seq(s, &post)?;
        if new.is_empty() {
            if top > seq {
                s.conn().execute(
                    "UPDATE srv_mail_participants SET seq = ?3 WHERE post = ?1 AND email = ?2",
                    params![post, email, top],
                )?;
            }
            continue;
        }
        let Ok((_, title, _)) = post_row(s, &post) else {
            continue;
        };
        let Some(row) = space_row(s, &space)? else {
            continue;
        };
        let name = space_name(s, &space)?;
        let mut text = String::new();
        for (_, body, author, _) in &new {
            let who = s.person(author)?;
            text.push_str(&format!("{} wrote:\n\n{body}\n\n", who.name));
        }
        let last = new.last().map(|x| x.0.clone());
        let tok = issue(
            s,
            &space,
            Some(&post),
            last.as_deref(),
            &email,
            "reply",
            None,
            REPLY_TTL,
        )?;
        text.push_str(&format!(
            "— on “{title}” in {name}. Reply to this email to answer; your reply is posted on the thread."
        ));
        text.push_str(&unsubscribe::footer(s, base, &space, &email)?);
        queue(
            s,
            st,
            &space,
            Some(&post),
            &email,
            &name,
            &format!("Re: {title}"),
            &text,
            &row.reply_address(&st.domain, &tok),
            in_reply_to(s, &post)?,
            "notification",
        )?;
        s.conn().execute(
            "UPDATE srv_mail_participants SET seq = ?3 WHERE post = ?1 AND email = ?2",
            params![post, email, top],
        )?;
        n += 1;
    }
    Ok(n)
}

/// A stakeholder's digest of what happened in the space since the last
/// one, if anything did. Answers whether one was queued.
fn digest_one(
    s: &Store,
    st: &Settings,
    base: &str,
    space: &str,
    email: &str,
    since: i64,
    now: i64,
) -> Result<bool> {
    let Some(row) = space_row(s, space)?.filter(|r| r.enabled) else {
        return Ok(false);
    };
    let name = space_name(s, space)?;
    let today = digest_day(s, st, space, email, now)?.0;
    let mut q = s.conn().prepare(
        "SELECT id, title, body, post_type, activity_seq, seq > ?2 FROM posts
         WHERE space = ?1 AND deleted = 0 AND activity_seq > ?2 ORDER BY activity_seq DESC LIMIT 20",
    )?;
    let posts = q
        .query_map(params![space, since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let top = max_activity(s, space)?;
    s.conn().execute(
        "UPDATE srv_mail_stakeholders SET digest_seq = ?3, digest_day = ?4 WHERE space = ?1 AND email = ?2",
        params![space, email, top, today],
    )?;
    if posts.is_empty() {
        return Ok(false);
    }
    let mut text = format!("What's new in {name}:\n");
    for (id, title, body, kind, new) in &posts {
        let comments: i64 = s.conn().query_row(
            "SELECT count(*) FROM comments WHERE post = ?1 AND seq > ?2 AND deleted = 0",
            params![id, since],
            |r| r.get(0),
        )?;
        let tok = issue(s, space, Some(id), None, email, "reply", None, REPLY_TTL)?;
        let excerpt: String = body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect();
        text.push_str(&format!(
            "\n• {title} ({}{})\n",
            if *new {
                format!("new {}", kind.to_lowercase())
            } else {
                kind.to_lowercase()
            },
            match comments {
                0 => String::new(),
                1 => ", 1 new comment".into(),
                n => format!(", {n} new comments"),
            }
        ));
        if !excerpt.is_empty() {
            text.push_str(&format!("  {excerpt}\n"));
        }
        text.push_str(&format!(
            "  Reply about this: {}\n",
            row.reply_address(&st.domain, &tok)
        ));
    }
    text.push_str(&format!(
        "\nWrite to {} to start a new thread. You get this digest as a stakeholder of {name}.",
        row.address(&st.domain)
    ));
    text.push_str(&unsubscribe::footer(s, base, space, email)?);
    queue(
        s,
        st,
        space,
        None,
        email,
        &name,
        &format!("{name}: your digest for {today}"),
        &text,
        &row.address(&st.domain),
        None,
        "digest",
    )?;
    Ok(true)
}

/// A stakeholder's digest hour and zone: their own, else the space's,
/// else the server's.
fn digest_time(s: &Store, st: &Settings, space: &str, email: &str) -> Result<(i64, String)> {
    let (h, z): (Option<i64>, Option<String>) = s
        .conn()
        .query_row(
            "SELECT coalesce(k.digest_hour, m.digest_hour), coalesce(k.time_zone, m.time_zone)
         FROM srv_mail_stakeholders k LEFT JOIN srv_mail_spaces m ON m.space = k.space
         WHERE k.space = ?1 AND k.email = ?2",
            params![space, email],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((None, None));
    Ok((
        h.unwrap_or(st.digest_hour),
        z.unwrap_or_else(|| st.time_zone.clone()),
    ))
}

/// The stakeholder's local date and whether their digest hour has come.
fn digest_day(
    s: &Store,
    st: &Settings,
    space: &str,
    email: &str,
    now: i64,
) -> Result<(String, bool)> {
    let (h, z) = digest_time(s, st, space, email)?;
    let (date, local_hour) = tz::local(&z, now);
    Ok((date, local_hour >= h))
}

/// Daily digests that are due: once a day per stakeholder, at their
/// digest hour in their zone (or the space's, or the server's), when
/// something happened. Not to stakeholders who unsubscribed or whose
/// address bounces.
fn digests_due(s: &Store, st: &Settings, base: &str, now: i64) -> Result<usize> {
    if st.domain.is_empty() {
        return Ok(0);
    }
    let mut q = s.conn().prepare(
        "SELECT k.space, k.email, k.digest_seq, k.digest_day FROM srv_mail_stakeholders k
         JOIN srv_mail_spaces m ON m.space = k.space AND m.enabled = 1
         WHERE k.unsubscribed_at IS NULL AND k.bouncing_at IS NULL",
    )?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut n = 0;
    for (space, email, since, last) in rows {
        let (today, time) = digest_day(s, st, &space, &email, now)?;
        if !time || last.as_deref() == Some(today.as_str()) {
            continue;
        }
        if digest_one(s, st, base, &space, &email, since, now)? {
            n += 1;
        }
    }
    Ok(n)
}

/// Sends the space's stakeholders their digest now (space admins); not
/// to those who unsubscribed or whose address bounces.
pub fn digest_now(s: &Store, base: &str, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins send digests"
    );
    let st = settings(s);
    ensure!(
        space_row(s, space)?.is_some_and(|r| r.enabled) && !st.domain.is_empty(),
        "invalid: the space's mail address is off; turn it on first (space_mail_set)"
    );
    let mut q = s
        .conn()
        .prepare("SELECT email, digest_seq FROM srv_mail_stakeholders WHERE space = ?1 AND unsubscribed_at IS NULL AND bouncing_at IS NULL")?;
    let rows = q
        .query_map([space], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut n = 0;
    for (email, since) in rows {
        if digest_one(s, &st, base, space, &email, since, now_ms())? {
            n += 1;
        }
    }
    wake();
    Ok(json!({"queued": n}))
}

/// Outbound mail for a space, newest first (space admins).
pub fn outbox(s: &Store, actor: &str, space: &str, limit: i64) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins see the space's outgoing mail"
    );
    let mut q = s.conn().prepare(
        "SELECT id, post, to_addr, subject, purpose, status, reason, attempts, created_at, updated_at,
           delivery, delivery_code, delivery_detail, delivery_at FROM srv_mail_outbox
         WHERE space = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
    )?;
    let v = q
        .query_map(params![space, limit.clamp(1, 500)], |r| {
            let delivery = r.get::<_, Option<String>>(10)?.map(|d| -> rusqlite::Result<Value> {
                Ok(json!({"status": d, "code": r.get::<_, Option<String>>(11)?,
                    "detail": r.get::<_, Option<String>>(12)?, "at": r.get::<_, Option<i64>>(13)?}))
            }).transpose()?;
            Ok(json!({"id": r.get::<_, String>(0)?, "post": r.get::<_, Option<String>>(1)?, "to": r.get::<_, String>(2)?,
                "subject": r.get::<_, String>(3)?, "purpose": r.get::<_, String>(4)?, "status": r.get::<_, String>(5)?,
                "reason": r.get::<_, Option<String>>(6)?, "attempts": r.get::<_, i64>(7)?, "at": r.get::<_, i64>(8)?,
                "updated_at": r.get::<_, i64>(9)?, "delivery": delivery}))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(v))
}

/// Digests, stakeholder notifications and the outbox: every minute, soon
/// after new events, and when woken.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut rx = srv.stir.subscribe();
        loop {
            let seen = WAKES.load(std::sync::atomic::Ordering::SeqCst);
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let base = s2.config.public_url.clone();
                if let Err(e) = s2.with_store(|s| {
                    let st = settings(s);
                    notify_stakeholders(s, &st, &base)?;
                    digests_due(s, &st, &base, now_ms())?;
                    expire_held(s, now_ms())?;
                    Ok(())
                }) {
                    crate::report!("mail: {e:#}");
                }
            })
            .await;
            if let Err(e) = drain(&srv).await {
                crate::report!("mail: sending: {e:#}");
            }
            let woken = WAKE.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if WAKES.load(std::sync::atomic::Ordering::SeqCst) == seen {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                    _ = woken => {}
                    _ = rx.changed() => {}
                }
            }
            // Let a burst of events settle.
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/mail", get(get_settings).put(put_settings))
        .route("/v1/mail/inbound", post(inbound_route))
        .route("/v1/mail/act/{token}", get(act_page).post(act_post))
        .route("/v1/mail/spaces/{space}", get(get_space).put(put_space))
        .route(
            "/v1/mail/spaces/{space}/stakeholders",
            get(get_stakeholders).post(post_stakeholder),
        )
        .route(
            "/v1/mail/spaces/{space}/stakeholders/{who}",
            delete(del_stakeholder),
        )
        .route("/v1/mail/spaces/{space}/digest", post(post_digest))
        .route("/v1/mail/spaces/{space}/held", get(get_held))
        .route("/v1/mail/spaces/{space}/outbox", get(get_outbox))
        .route("/v1/mail/held/{id}", post(post_moderate))
        .route("/v1/mail/send", post(post_send))
        .route("/v1/mail/approvals", get(get_approvals).post(post_approval))
        .merge(threads::routes())
        .merge(unsubscribe::routes())
        .merge(delivery::routes())
}

async fn get_settings(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                ensure!(
                    db::is_admin(s, &a.account)?,
                    "forbidden: server admins set up mail"
                );
                settings_json(&s2, s)
            })
        })
        .await?,
    ))
}

async fn put_settings(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| set_settings(&s2, s, &a.account, &b))).await?,
    ))
}

async fn get_space(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| space_mail(&s2, s, &a.account, &space))).await?,
    ))
}

async fn put_space(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| set_space_mail(&s2, s, &a.account, &space, &b))).await?,
    ))
}

async fn get_stakeholders(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| stakeholders(s, &a.account, &space))).await?,
    ))
}

async fn post_stakeholder(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            let email = b["email"]
                .as_str()
                .context("invalid: give an email address")?;
            let name = b["name"].as_str().unwrap_or("");
            srv.with_store(|s| stakeholder_add(s, &a.account, &space, email, name, &b))
        })
        .await?,
    ))
}

async fn del_stakeholder(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path((space, who)): Path<(String, String)>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| stakeholder_remove(s, &a.account, &space, &who))).await?;
    Ok(Json(json!({})))
}

async fn post_digest(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            let base = srv.config.public_url.clone();
            srv.with_store(|s| digest_now(s, &base, &a.account, &space))
        })
        .await?,
    ))
}

async fn get_held(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| held(s, &a.account, &space))).await?,
    ))
}

#[derive(Deserialize)]
struct LimitQ {
    #[serde(default)]
    limit: Option<i64>,
}

async fn get_outbox(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<LimitQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| outbox(s, &a.account, &space, q.limit.unwrap_or(50))))
            .await?,
    ))
}

#[derive(Deserialize)]
struct ModerateB {
    accept: bool,
}

async fn post_moderate(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ModerateB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let r =
        blocking(move || s2.with_store(|s| moderate(&s2, s, &a.account, &id, b.accept))).await?;
    srv.notify_pub();
    wake();
    Ok(Json(r))
}

async fn post_send(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<EmailPostReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| email_post(s, &a.account, &b))).await?,
    ))
}

async fn post_approval(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ApprovalReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| request_approval(&s2, s, &a.account, &b))).await?,
    ))
}

#[derive(Deserialize)]
struct ApprovalsQ {
    #[serde(default)]
    request: Option<String>,
    #[serde(default)]
    post: Option<String>,
}

async fn get_approvals(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_authentication_results() {
        let a = parse_auth_results(
            "mx.example.com; spf=pass smtp.mailfrom=example.net;\r\n dkim=pass (2048-bit key) header.d=example.net header.s=s1; dmarc=pass header.from=example.net",
        );
        assert_eq!(a.authserv, "mx.example.com");
        assert_eq!(
            (a.spf.as_str(), a.dkim.as_str(), a.dmarc.as_str()),
            ("pass", "pass", "pass")
        );
        assert_eq!(a.dkim_pass, vec!["example.net".to_string()]);
        assert!(a.verified("ann@example.net"));
        assert!(a.verified("ann@mail.example.net"));
        let b = parse_auth_results(
            "mx.example.com; spf=pass; dkim=pass header.d=other.example; dmarc=none",
        );
        assert!(!b.verified("ann@example.net"), "unaligned DKIM");
        let c = parse_auth_results("mx.example.com; dkim=pass header.d=example.net; dmarc=fail");
        assert!(!c.verified("ann@example.net"), "DMARC fail");
        let d = parse_auth_results("mx.example.com; dkim=fail header.d=example.net");
        assert!(!d.verified("ann@example.net"));
        assert!(!AuthResults::default().verified("ann@example.net"));
        // Only the relay's own header counts when its id is set.
        let v = vec![
            "evil.example; dmarc=pass".to_string(),
            "mx.example.com; dmarc=fail".to_string(),
        ];
        assert_eq!(pick_auth(&v, "mx.example.com").dmarc, "fail");
        assert_eq!(pick_auth(&v, "").dmarc, "pass");
    }

    #[test]
    fn slugs_and_aliases() {
        assert_eq!(slug("Kiln Rebuild 2027!"), "kiln-rebuild-2027");
        assert_eq!(slug("窯"), "project");
        assert!(valid_alias("kiln") && valid_alias("kiln-2.ops"));
        assert!(
            !valid_alias("postmaster")
                && !valid_alias("a")
                && !valid_alias("Kiln")
                && !valid_alias("a+b")
        );
    }

    #[test]
    fn approval_words() {
        assert_eq!(
            approval_word("Approve\nlooks fine"),
            Some((true, "looks fine".into()))
        );
        assert_eq!(
            approval_word("  \nreject: too early"),
            Some((false, "too early".into()))
        );
        assert_eq!(approval_word("Thanks, will look"), None);
    }

    #[test]
    fn reads_raw_mail() {
        let raw = b"From: Ann Lee <Ann@Example.net>\r\nTo: kiln+abcd1234@mail.example.com\r\nSubject: Glaze\r\nMessage-ID: <m1@example.net>\r\nIn-Reply-To: <mo_1@mail.example.com>\r\nAuthentication-Results: mx.example.com; dmarc=pass\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head><style>p{}</style></head><body><p>Hello <b>there</b></p><script>x()</script></body></html>";
        let m = parse_raw(raw, &[], "").unwrap();
        assert_eq!(m.from, "ann@example.net");
        assert_eq!(m.from_name, "Ann Lee");
        assert_eq!(m.message_id, "m1@example.net");
        assert_eq!(m.refs, vec!["mo_1@mail.example.com".to_string()]);
        assert!(m.html_only);
        assert!(m.text.contains("Hello there"), "{}", m.text);
        assert!(!m.text.contains("x()") && !m.text.contains("p{}"));
        assert!(m
            .recipients
            .contains(&"kiln+abcd1234@mail.example.com".to_string()));
        assert!(parse_raw(b"\x00\x01garbage", &[], "").is_err());
        assert!(parse_raw(b"Subject: no sender\r\n\r\nhi", &[], "").is_err());
    }
}
