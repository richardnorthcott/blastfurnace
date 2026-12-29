// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Community spaces (feature `community`): a space the public can join from
//! a link, the way a product's Discord or Slack community works.
//!
//! - **Joining.** A space admin turns a space into a community and makes
//!   join links (`/join/{code}`, role `guest` or `member`, optional expiry
//!   and use limit). Someone without an account registers with the link's
//!   code in place of an invite (a lightweight account: a handle and a
//!   password), then joins; @furnace, an admin of every community space,
//!   signs the `member_set`. Verification: `none`, `email` (a code sent
//!   through the community's notify hook) or `approved` (a moderator lets
//!   each person in).
//! - **What guests may do.** The engine already lets guests comment and
//!   react but not start posts. On top of that the host refuses a guest's
//!   comment outside the posts the community opens to guests (when
//!   `guest_write` is `open_posts`), a guest's files unless allowed, and
//!   holds every writer to the space's slow mode and guests to a rate
//!   limit. Member-only content lives in other spaces: a guest only sees
//!   the spaces a link added them to.
//! - **Moderation.** Mute, timeout (a mute that ends), ban (removed, and no
//!   link lets them back), reports into a moderator queue, slow mode.
//!   Timeouts, bans and slow mode are the roles system's (feature
//!   `moderation`): @furnace signs a `moderate` event for the moderator, so
//!   there is one model, kept in the space's log. A mute is a timeout of
//!   the longest length (366 days).
//! - **Self-serve.** Anyone may make a community on a server whose policy
//!   is `open` (the default with open registration), subject to a cap per
//!   person; `approval` waits for a server admin; `off` leaves it to server
//!   admins.
//! - **Forks.** A community exports as a signed bundle (its spaces' signed
//!   events, members' public profiles and keys, installed apps' manifests,
//!   no secrets) that another server imports as a new community marked
//!   `forked_from`; the original can be marked `moved_to`.

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::perms::{self, ModAction};
use blastfurnace_proto::{
    b64, canonical, new_id, now_ms, unb64, CommentKind, Op, PostType, PublicDeviceKey, Role,
    Signed, SpaceKind,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_communities(
    space TEXT PRIMARY KEY,
    settings TEXT NOT NULL,
    state TEXT NOT NULL,
    owner TEXT NOT NULL,
    notify_secret TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    forked_from TEXT,
    moved_to TEXT
);
CREATE TABLE IF NOT EXISTS srv_community_links(
    code TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    role TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    max_uses INTEGER,
    uses INTEGER NOT NULL DEFAULT 0,
    revoked INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_community_links_space ON srv_community_links(space);
CREATE TABLE IF NOT EXISTS srv_community_accounts(
    account TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_community_mod(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    kind TEXT NOT NULL,
    until INTEGER,
    reason TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(space, account, kind)
);
CREATE TABLE IF NOT EXISTS srv_community_reports(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    target TEXT NOT NULL,
    post TEXT NOT NULL,
    author TEXT NOT NULL,
    reporter TEXT NOT NULL,
    reason TEXT NOT NULL,
    state TEXT NOT NULL,
    resolution TEXT,
    resolved_by TEXT,
    created_at INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_community_reports_space ON srv_community_reports(space, state);
CREATE TABLE IF NOT EXISTS srv_community_pending(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    role TEXT NOT NULL,
    email TEXT,
    code_hash TEXT,
    state TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_community_open_posts(
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    PRIMARY KEY(space, post)
);
"#;

/// Verification levels.
pub const VERIFICATION: &[&str] = &["approved", "email", "none"];
/// What guests may comment on.
pub const GUEST_WRITE: &[&str] = &["all", "none", "open_posts"];
/// Self-serve policies.
pub const POLICIES: &[&str] = &["approval", "off", "open"];

/// Writes per minute for one guest in one community.
const GUEST_WRITES_PER_MINUTE: u32 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Shown in the server's public list of communities.
    #[serde(default)]
    pub listed: bool,
    #[serde(default)]
    pub description: String,
    /// `none`, `email` or `approved`.
    #[serde(default = "none_")]
    pub verification: String,
    /// Seconds each writer waits between posts and comments (0: off).
    /// Moderators, agents and apps are exempt.
    #[serde(default)]
    pub slow_mode_secs: u32,
    /// `all` (guests comment anywhere in the space), `open_posts` (only on
    /// posts opened to guests) or `none`.
    #[serde(default = "all_")]
    pub guest_write: String,
    #[serde(default)]
    pub guest_uploads: bool,
    /// Guests may run apps' slash commands.
    #[serde(default = "yes")]
    pub guest_commands: bool,
    /// The community's rules, shown on the join page.
    #[serde(default)]
    pub rules: String,
    /// Where email verification codes go (a mailer such as Syrup, like the
    /// Counter's notify_url); signed with the community's notify secret.
    #[serde(default)]
    pub notify_url: String,
    /// Proof-of-work bits a join needs (0: none), with a stamp from the
    /// Counter's stamp scheme (`GET /v1/public/join/{code}/stamp`).
    #[serde(default)]
    pub pow_bits: u32,
    /// The directory's category (one of [`CATEGORIES`], or empty).
    #[serde(default)]
    pub category: String,
    /// Up to 5 short lowercase tags for search.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The community's main language (BCP 47, such as `en` or `ja`).
    #[serde(default)]
    pub language: String,
    /// Also published to the hub's directory, when this server uses one
    /// (spec §16.9). Only a `listed` community is.
    #[serde(default)]
    pub hub_listed: bool,
}

/// Directory categories.
pub const CATEGORIES: &[&str] = &[
    "art",
    "business",
    "education",
    "entertainment",
    "gaming",
    "music",
    "open-source",
    "other",
    "science",
    "software",
    "sports",
    "support",
];

fn none_() -> String {
    "none".into()
}
fn all_() -> String {
    "all".into()
}
fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        serde_json::from_value(json!({})).expect("defaults")
    }
}

impl Settings {
    /// Checks the settings; `s` (the server's store) supplies the admin's
    /// list of private hosts a `notify_url` may name (none without it).
    pub fn check(&self, s: Option<&Store>) -> Result<()> {
        ensure!(
            VERIFICATION.contains(&self.verification.as_str()),
            "invalid: verification is none, email or approved"
        );
        ensure!(
            GUEST_WRITE.contains(&self.guest_write.as_str()),
            "invalid: guest_write is all, open_posts or none"
        );
        ensure!(
            self.slow_mode_secs <= 6 * 3600,
            "invalid: slow_mode_secs is at most 21600 (6 hours)"
        );
        ensure!(
            self.description.len() <= 2000 && self.rules.len() <= 8000,
            "invalid: description or rules too long"
        );
        if !self.notify_url.is_empty() {
            let lan = s.map(crate::outbound::Lan::of).unwrap_or_default();
            crate::outbound::check_url(&self.notify_url, cfg!(debug_assertions), &lan)?;
        }
        ensure!(self.pow_bits <= 24, "invalid: pow_bits is 0 to 24");
        ensure!(
            self.category.is_empty() || CATEGORIES.contains(&self.category.as_str()),
            "invalid: category is one of {}",
            CATEGORIES.join(", ")
        );
        ensure!(
            self.tags.len() <= 5
                && self.tags.iter().all(|t| {
                    (1..=24).contains(&t.len())
                        && t.chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                }),
            "invalid: up to 5 tags of 1 to 24 lowercase letters, digits or -"
        );
        ensure!(
            self.language.len() <= 16
                && self
                    .language
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "invalid: language is a tag such as en or ja"
        );
        ensure!(
            self.verification != "email" || !self.notify_url.is_empty(),
            "invalid: email verification needs a notify_url that sends the codes (Syrup, Butter or any mailer)"
        );
        Ok(())
    }
}

// MARK: policy

/// The server's self-serve policy for communities and apps.
pub fn policy(srv: &crate::Server, s: &Store) -> Result<Value> {
    let dflt = if srv.config.open_registration {
        "open"
    } else {
        "approval"
    };
    let get = |k: &str, d: &str| -> Result<String> {
        Ok(s.meta_get(k)?.unwrap_or_else(|| d.to_string()))
    };
    let num = |k: &str, d: i64| -> Result<i64> {
        Ok(s.meta_get(k)?.and_then(|v| v.parse().ok()).unwrap_or(d))
    };
    Ok(json!({
        "communities": get("community_policy", dflt)?,
        "apps": get("apps_policy", dflt)?,
        "communities_per_account": num("community_per_account", 3)?,
        "apps_per_account": num("apps_per_account", 5)?,
        "max_concurrency": num("apps_max_concurrency", 8)?,
    }))
}

pub fn set_policy(srv: &crate::Server, s: &Store, actor: &str, b: &Value) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins set the self-serve policy"
    );
    for (field, key) in [("communities", "community_policy"), ("apps", "apps_policy")] {
        if let Some(p) = b[field].as_str() {
            ensure!(
                POLICIES.contains(&p),
                "invalid: {field} is open, approval or off"
            );
            s.meta_set(key, p)?;
        }
    }
    for (field, key, max) in [
        ("communities_per_account", "community_per_account", 1000),
        ("apps_per_account", "apps_per_account", 1000),
        ("max_concurrency", "apps_max_concurrency", 32),
    ] {
        if let Some(n) = b[field].as_i64() {
            ensure!((0..=max).contains(&n), "invalid: {field} is 0 to {max}");
            s.meta_set(key, &n.to_string())?;
        }
    }
    db::audit(s, actor, "self_serve_policy", &b.to_string())?;
    policy(srv, s)
}

// MARK: records

struct Community {
    space: String,
    settings: Settings,
    state: String,
    owner: String,
    notify_secret: String,
    forked_from: Option<Value>,
    moved_to: Option<Value>,
}

fn load(s: &Store, space: &str) -> Result<Option<Community>> {
    Ok(s.conn()
        .query_row(
            "SELECT space, settings, state, owner, notify_secret, forked_from, moved_to FROM srv_communities WHERE space = ?1",
            [space],
            |r| {
                let j = |i: usize| -> rusqlite::Result<Option<Value>> {
                    Ok(r.get::<_, Option<String>>(i)?
                        .and_then(|t| serde_json::from_str(&t).ok()))
                };
                Ok(Community {
                    space: r.get(0)?,
                    settings: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                    state: r.get(2)?,
                    owner: r.get(3)?,
                    notify_secret: r.get(4)?,
                    forked_from: j(5)?,
                    moved_to: j(6)?,
                })
            },
        )
        .optional()?)
}

/// A community's state, `forked_from` and `moved_to`.
pub(crate) type ForkRecord = (String, Option<Value>, Option<Value>);

/// A community's state, `forked_from` and `moved_to`, for fork links
/// (`federation::forks`).
pub(crate) fn fork_record(s: &Store, space: &str) -> Result<Option<ForkRecord>> {
    Ok(load(s, space)?.map(|c| (c.state, c.forked_from, c.moved_to)))
}

/// Whether `space` is a community (active or waiting for approval).
pub fn is_community(s: &Store, space: &str) -> Result<bool> {
    Ok(load(s, space)?.is_some())
}

fn space_row(s: &Store, space: &str) -> Result<(String, String, String)> {
    s.conn()
        .query_row(
            "SELECT name, topic, kind FROM spaces WHERE id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found: no such space")
}

fn role(s: &Store, space: &str, account: &str) -> Result<Option<Role>> {
    Ok(s.role(space, account)?
        .and_then(|r| serde_json::from_value::<Role>(json!(r)).ok()))
}

/// Permissions this module checks. They are the roles system's
/// ([`crate::perms::can`]), so custom roles and overrides change them; the
/// defaults are:
///
/// - `community.manage`: settings, export, links' policy (space admins)
/// - `invite.create`: join links (space admins)
/// - `members.moderate`: mute, timeout, ban, reports, admitting (reviewers
///   and up, and server admins)
/// - `apps.manage`: install, uninstall and scopes (space admins)
/// - `apps.use`: run commands and press app buttons (members; guests when
///   the community allows)
pub const PERMS: &[&str] = &[
    "apps.manage",
    "apps.use",
    "community.manage",
    "invite.create",
    "members.moderate",
];

/// Whether `account` holds `perm` in `space`: [`crate::perms::can`], with
/// the community's own settings on top (server admins moderate every
/// community; guests run commands only when the community allows).
pub fn can(s: &Store, space: &str, account: &str, perm: &str) -> Result<bool> {
    if !PERMS.contains(&perm) {
        return Ok(false);
    }
    if perm == "members.moderate" && db::is_admin(s, account)? {
        return Ok(true);
    }
    if perm == "apps.use"
        && role(s, space, account)? == Some(Role::Guest)
        && !guest_commands(s, space)?
    {
        return Ok(false);
    }
    crate::perms::can(s, account, space, perm)
}

/// A community's settings, for templates.
pub fn show_raw(s: &Store, space: &str) -> Result<Option<Settings>> {
    Ok(load(s, space)?.map(|c| c.settings))
}

/// Moderators: the space's reviewers, admins and owners, and server admins.
pub fn is_moderator(s: &Store, space: &str, account: &str) -> Result<bool> {
    can(s, space, account, "members.moderate")
}

fn is_space_admin(s: &Store, space: &str, account: &str) -> Result<bool> {
    can(s, space, account, "community.manage")
}

fn member_count(s: &Store, space: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM members WHERE space = ?1 AND account != 'a_furnace'",
        [space],
        |r| r.get(0),
    )?)
}

fn info(srv: &crate::Server, s: &Store, c: &Community, viewer: Option<&str>) -> Result<Value> {
    let (name, topic, _) = space_row(s, &c.space)?;
    let mut v = json!({
        "space": c.space, "name": name, "topic": topic, "state": c.state,
        "listed": c.settings.listed, "description": c.settings.description,
        "rules": c.settings.rules, "verification": c.settings.verification,
        "category": c.settings.category, "tags": c.settings.tags, "language": c.settings.language,
        "members": member_count(s, &c.space)?,
        "key": srv.bot.key.public().to_b64(),
        "server": srv.config.public_url,
    });
    // The same space's Counter, when it has one: customers without an
    // account ask there; people in the community talk here.
    let slug: Option<String> = s
        .conn()
        .query_row(
            "SELECT slug FROM srv_desks WHERE space = ?1",
            [&c.space],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(slug) = slug {
        v["counter"] = json!({"slug": slug, "url": format!("{}/desk/{slug}", srv.config.public_url.trim_end_matches('/'))});
    }
    if c.settings.pow_bits > 0 {
        v["pow_bits"] = json!(c.settings.pow_bits);
    }
    if let Some(f) = &c.forked_from {
        v["forked_from"] = f.clone();
    }
    if let Some(m) = &c.moved_to {
        v["moved_to"] = m.clone();
    }
    let forks = crate::federation::forks::public_links(s, &c.space)?;
    if !forks.is_empty() {
        v["fork_links"] = json!(forks);
    }
    if let Some(a) = viewer {
        let r = s.role(&c.space, a)?;
        v["role"] = json!(r);
        if is_moderator(s, &c.space, a)? {
            v["settings"] = serde_json::to_value(&c.settings)?;
            v["owner"] = json!(c.owner);
            v["open_posts"] = json!(open_posts(s, &c.space)?);
        }
    }
    Ok(v)
}

fn open_posts(s: &Store, space: &str) -> Result<Vec<String>> {
    let mut q = s
        .conn()
        .prepare("SELECT post FROM srv_community_open_posts WHERE space = ?1 ORDER BY post")?;
    let r = q
        .query_map([space], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(r)
}

fn audit(s: &Store, actor: &str, what: &str, detail: &str) -> Result<()> {
    db::audit(s, actor, what, detail)
}

// MARK: enabling

/// `community_enable {space, ...settings}`: turns a space into a community.
/// The space's admin calls it after adding @furnace as an admin (the client
/// action does both).
pub fn enable(
    srv: &crate::Server,
    s: &mut Store,
    actor: &str,
    space: &str,
    b: &Value,
) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins make a space a community"
    );
    ensure!(
        !crate::apps::is_app_account(s, actor)?,
        "forbidden: apps can't make communities"
    );
    crate::e2ee::refuse(s, space, "making it a community")?;
    let (_, _, kind) = space_row(s, space)?;
    ensure!(
        kind != "dm",
        "invalid: a direct message can't be a community"
    );
    ensure!(
        role(s, space, &srv.bot.account)?.is_some_and(|r| r.can_manage()),
        "add @furnace to the space as an admin first; it signs people in when they join"
    );
    if let Some(c) = load(s, space)? {
        return update(srv, s, actor, &c.space, b);
    }
    ensure!(
        !is_link_guest(s, actor)?,
        "forbidden: an account made from a join link can't start communities"
    );
    let p = policy(srv, s)?;
    let admin = db::is_admin(s, actor)?;
    let state = match p["communities"].as_str().unwrap_or("approval") {
        _ if admin => "active",
        "open" => "active",
        "approval" => "pending",
        _ => bail!("forbidden: on this server only server admins make communities"),
    };
    if !admin {
        let n: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_communities WHERE owner = ?1",
            [actor],
            |r| r.get(0),
        )?;
        ensure!(
            n < p["communities_per_account"].as_i64().unwrap_or(3),
            "slow down: you have as many communities as this server allows each person"
        );
    }
    let mut settings = Settings::default();
    merge(&mut settings, b)?;
    settings.check(Some(s))?;
    s.conn().execute(
        "INSERT INTO srv_communities(space, settings, state, owner, notify_secret, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![space, serde_json::to_string(&settings)?, state, actor, db::random_token(), now_ms()],
    )?;
    audit(s, actor, "community_enabled", &format!("{space} {state}"))?;
    sync_slow_mode(srv, s, space, settings.slow_mode_secs)?;
    let c = load(s, space)?.context("lost the community")?;
    let mut v = info(srv, s, &c, Some(actor))?;
    v["notify_secret"] = json!(c.notify_secret);
    Ok(v)
}

fn merge(settings: &mut Settings, b: &Value) -> Result<()> {
    let mut cur = serde_json::to_value(&*settings)?;
    if let Some(o) = b.as_object() {
        for (k, v) in o {
            if cur.get(k).is_some() && !v.is_null() {
                cur[k] = v.clone();
            }
        }
    }
    *settings = serde_json::from_value(cur).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
    Ok(())
}

/// `community_update {space, ...settings}` (space admins).
pub fn update(
    srv: &crate::Server,
    s: &mut Store,
    actor: &str,
    space: &str,
    b: &Value,
) -> Result<Value> {
    let c = load(s, space)?.context("not found: that space isn't a community")?;
    ensure!(
        is_space_admin(s, space, actor)? || db::is_admin(s, actor)?,
        "forbidden: space admins change a community"
    );
    let mut settings = c.settings.clone();
    merge(&mut settings, b)?;
    settings.check(Some(s))?;
    s.conn().execute(
        "UPDATE srv_communities SET settings = ?2 WHERE space = ?1",
        params![space, serde_json::to_string(&settings)?],
    )?;
    audit(
        s,
        actor,
        "community_updated",
        &format!("{space} {}", serde_json::to_string(&settings)?),
    )?;
    sync_slow_mode(srv, s, space, settings.slow_mode_secs)?;
    let c = load(s, space)?.context("lost the community")?;
    info(srv, s, &c, Some(actor))
}

/// The community's slow mode is the space's (`moderate {slow_mode}`, signed
/// by @furnace), so the engine enforces it like any other space's.
fn sync_slow_mode(srv: &crate::Server, s: &mut Store, space: &str, secs: u32) -> Result<()> {
    if s.slow_mode(space)? != secs as i64 {
        crate::desk::bot_apply(
            srv,
            s,
            space,
            Op::Moderate {
                action: ModAction::SlowMode,
                account: None,
                until: None,
                seconds: Some(secs),
                reason: None,
                delete_hours: None,
            },
        )?;
    }
    Ok(())
}

/// A server admin lets a waiting community (or app) go live.
pub fn approve(srv: &crate::Server, s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins approve communities"
    );
    let n = s.conn().execute(
        "UPDATE srv_communities SET state = 'active' WHERE space = ?1",
        [space],
    )?;
    ensure!(n == 1, "not found: no such community");
    audit(s, actor, "community_approved", space)?;
    let c = load(s, space)?.context("lost the community")?;
    info(srv, s, &c, Some(actor))
}

pub fn show(srv: &crate::Server, s: &Store, actor: &str, space: &str) -> Result<Value> {
    let c = load(s, space)?.context("not found: that space isn't a community")?;
    ensure!(
        s.role(space, actor)?.is_some() || db::is_admin(s, actor)?,
        "not found: that space isn't a community"
    );
    info(srv, s, &c, Some(actor))
}

/// Listed, active communities, for anyone.
/// The server's directory: listed, live communities, filtered by `q`
/// (name, description, topic and tags), `category`, `tag` and `language`,
/// sorted by `sort`: `members` (default), `new` or `name`.
pub fn public_list(srv: &crate::Server, s: &Store, f: &HashMap<String, String>) -> Result<Value> {
    let mut q = s
        .conn()
        .prepare("SELECT space FROM srv_communities WHERE state = 'active' ORDER BY created_at")?;
    let spaces = q
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for sp in spaces {
        let c = load(s, &sp)?.context("lost")?;
        if !c.settings.listed {
            continue;
        }
        let mut v = info(srv, s, &c, None)?;
        // A link anyone may use, if the community published one.
        let code: Option<String> = s
            .conn()
            .query_row(
                "SELECT code FROM srv_community_links WHERE space = ?1 AND revoked = 0 AND max_uses IS NULL AND expires_at IS NULL ORDER BY created_at LIMIT 1",
                [&sp],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(code) = code {
            v["join_url"] = json!(join_url(srv, &code));
        }
        if crate::directory::matches(&v, f) {
            out.push(v);
        }
    }
    crate::directory::sort(&mut out, f.get("sort").map(String::as_str));
    let limit = f
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(100usize)
        .min(500);
    out.truncate(limit);
    Ok(json!({"communities": out, "categories": CATEGORIES}))
}

/// The communities to publish to the hub (listed, live, `hub_listed`),
/// each with a link to join here: the open join link, or the community's
/// public page.
pub fn hub_wanted(srv: &crate::Server, s: &Store) -> Result<Vec<Value>> {
    let all = public_list(
        srv,
        s,
        &HashMap::from([("limit".to_string(), "500".to_string())]),
    )?;
    let mut out = vec![];
    for mut v in all["communities"].as_array().cloned().unwrap_or_default() {
        let sp = v["space"].as_str().unwrap_or("").to_string();
        if !load(s, &sp)?.is_some_and(|c| c.settings.hub_listed) {
            continue;
        }
        if v["join_url"].as_str().is_none() {
            v["join_url"] = json!(format!(
                "{}/v1/public/communities/{sp}",
                srv.config.public_url.trim_end_matches('/')
            ));
        }
        out.push(v);
    }
    Ok(out)
}

pub fn public_one(srv: &crate::Server, s: &Store, space: &str) -> Result<Value> {
    let c = load(s, space)?
        .filter(|c| c.state == "active" && c.settings.listed)
        .context("not found")?;
    info(srv, s, &c, None)
}

// MARK: links

fn join_url(srv: &crate::Server, code: &str) -> String {
    format!(
        "{}/join/{code}",
        srv.config.public_url.trim_end_matches('/')
    )
}

/// `community_link_create {space, role: guest|member, expires?, max_uses?}`.
pub fn link_create(srv: &crate::Server, s: &Store, actor: &str, b: &Value) -> Result<Value> {
    let space = b["space"].as_str().context("invalid: space is required")?;
    let c = load(s, space)?.context("not found: that space isn't a community")?;
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins make join links"
    );
    ensure!(
        c.state == "active",
        "forbidden: this community waits for a server admin's approval"
    );
    let role = b["role"].as_str().unwrap_or("guest");
    ensure!(
        matches!(role, "guest" | "member"),
        "invalid: role is guest or member"
    );
    let expires = match &b["expires"] {
        Value::Null => None,
        v => {
            let e = v.as_i64().context("invalid: expires is ms since 1970")?;
            ensure!(e > now_ms(), "invalid: that expiry has passed");
            Some(e)
        }
    };
    let max_uses = match &b["max_uses"] {
        Value::Null => None,
        v => {
            let n = v.as_i64().context("invalid: max_uses is a number")?;
            ensure!(
                (1..=1_000_000).contains(&n),
                "invalid: max_uses is 1 to 1000000"
            );
            Some(n)
        }
    };
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_community_links WHERE space = ?1 AND revoked = 0",
        [space],
        |r| r.get(0),
    )?;
    ensure!(n < 100, "slow down: a community has at most 100 live links");
    // Short enough to type, long enough not to guess (72 bits).
    let mut b8 = [0u8; 9];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b8);
    let code = format!("j{}", hex::encode(b8));
    s.conn().execute(
        "INSERT INTO srv_community_links(code, space, role, created_by, created_at, expires_at, max_uses) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![code, space, role, actor, now_ms(), expires, max_uses],
    )?;
    audit(
        s,
        actor,
        "community_link_created",
        &format!("{space} {role} {code}"),
    )?;
    Ok(
        json!({"code": code, "url": join_url(srv, &code), "space": space, "role": role,
              "expires_at": expires, "max_uses": max_uses, "uses": 0}),
    )
}

pub fn links(srv: &crate::Server, s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins see join links"
    );
    let mut q = s.conn().prepare(
        "SELECT code, role, created_at, expires_at, max_uses, uses, revoked FROM srv_community_links WHERE space = ?1 ORDER BY created_at",
    )?;
    let rows = q
        .query_map([space], |r| {
            let code: String = r.get(0)?;
            Ok(
                json!({"code": code, "url": join_url(srv, &code), "role": r.get::<_, String>(1)?,
                      "created_at": r.get::<_, i64>(2)?, "expires_at": r.get::<_, Option<i64>>(3)?,
                      "max_uses": r.get::<_, Option<i64>>(4)?, "uses": r.get::<_, i64>(5)?,
                      "revoked": r.get::<_, bool>(6)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"links": rows}))
}

pub fn link_revoke(s: &Store, actor: &str, code: &str) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row(
            "SELECT space FROM srv_community_links WHERE code = ?1",
            [code],
            |r| r.get(0),
        )
        .optional()?
        .context("not found: no such link")?;
    ensure!(
        is_space_admin(s, &space, actor)?,
        "forbidden: space admins revoke join links"
    );
    s.conn().execute(
        "UPDATE srv_community_links SET revoked = 1 WHERE code = ?1",
        [code],
    )?;
    audit(
        s,
        actor,
        "community_link_revoked",
        &format!("{space} {code}"),
    )?;
    Ok(json!({"ok": true}))
}

struct Link {
    space: String,
    role: String,
}

fn live_link(s: &Store, code: &str) -> Result<Link> {
    #[allow(clippy::type_complexity)]
    let r: Option<(String, String, Option<i64>, Option<i64>, i64, bool)> = s
        .conn()
        .query_row(
            "SELECT space, role, expires_at, max_uses, uses, revoked FROM srv_community_links WHERE code = ?1",
            [code],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (space, role, exp, max, uses, revoked) =
        r.context("not found: that join link doesn't exist")?;
    ensure!(!revoked, "forbidden: that join link was revoked");
    ensure!(
        exp.is_none_or(|e| e > now_ms()),
        "forbidden: that join link has expired"
    );
    ensure!(
        max.is_none_or(|m| uses < m),
        "forbidden: that join link has been used up"
    );
    let c = load(s, &space)?.context("not found: that community is gone")?;
    ensure!(
        c.state == "active",
        "forbidden: that community isn't open yet"
    );
    Ok(Link { space, role })
}

/// For `/v1/register`: a live join link lets someone make an account on a
/// server whose registration is by invite.
pub fn link_valid(s: &Store, code: &str) -> Result<bool> {
    Ok(live_link(s, code).is_ok())
}

/// Marks an account made from a join link: a lightweight account that
/// can't start communities or apps or make spaces other than DMs.
pub fn note_registered(s: &Store, account: &str, code: &str) -> Result<()> {
    if let Ok(l) = live_link(s, code) {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_community_accounts(account, space, created_at) VALUES (?1, ?2, ?3)",
            params![account, l.space, now_ms()],
        )?;
    }
    Ok(())
}

/// Marks an account made from an invite by someone who isn't a server
/// admin, as [`note_registered`] does for a join link.
pub fn note_lightweight(s: &Store, account: &str, space: &str) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_community_accounts(account, space, created_at) VALUES (?1, ?2, ?3)",
        params![account, space, now_ms()],
    )?;
    Ok(())
}

/// Whether the community takes people without checking them first.
pub fn joins_freely(s: &Store, space: &str) -> Result<bool> {
    Ok(load(s, space)?.is_none_or(|c| c.settings.verification == "none"))
}

pub fn is_link_guest(s: &Store, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_community_accounts WHERE account = ?1",
            [account],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// What a join link leads to, for anyone holding it (the join page).
pub fn link_info(srv: &crate::Server, s: &Store, base: &str, code: &str) -> Result<Value> {
    if let Some(v) = crate::onboarding::invites::setup_info(srv, s, base, code)? {
        return Ok(v);
    }
    // An invite's link has the same form (feature `invites` 2).
    if let Some(v) = crate::onboarding::invites::info(srv, s, base, code)? {
        return Ok(v);
    }
    let l = live_link(s, code)?;
    let c = load(s, &l.space)?.context("not found")?;
    let mut v = info(srv, s, &c, None)?;
    v["role"] = json!(l.role);
    v["code"] = json!(code);
    v["registration"] = json!(if srv.config.open_registration {
        "open"
    } else {
        "link"
    });
    Ok(v)
}

fn banned(s: &Store, space: &str, account: &str) -> Result<bool> {
    s.is_banned(space, account)
}

/// A mail the server should send (an email verification code).
pub struct Outgoing {
    pub url: String,
    pub secret: String,
    pub body: Value,
}

/// `community_join {code, email?}` for a signed-in person.
pub fn join(
    srv: &crate::Server,
    s: &mut Store,
    account: &str,
    code: &str,
    email: Option<&str>,
    stamp: Option<(&str, &str)>,
) -> Result<(Value, Option<Outgoing>)> {
    let l = live_link(s, code)?;
    ensure!(
        !banned(s, &l.space, account)?,
        "forbidden: you're banned from this community"
    );
    let c = load(s, &l.space)?.context("not found")?;
    let current = role(s, &l.space, account)?;
    if current.is_some() {
        return Ok((
            json!({"space": l.space, "state": "member", "role": s.role(&l.space, account)?}),
            None,
        ));
    }
    if c.settings.pow_bits > 0 {
        let (st, nonce) = stamp.context(
            "invalid: this community asks for a stamp: GET /v1/public/join/{code}/stamp, then send stamp and nonce",
        )?;
        crate::desk::check_pow(s, &stamp_key(&l.space), st, nonce, c.settings.pow_bits)?;
    }
    let mut out = None;
    let state = match c.settings.verification.as_str() {
        "none" => {
            add(srv, s, &l.space, account, &l.role)?;
            "member"
        }
        "approved" => {
            pending(s, &l.space, account, &l.role, None, None)?;
            "waiting_approval"
        }
        _ => {
            let email = email
                .map(str::trim)
                .filter(|e| crate::desk::valid_email(e))
                .context("invalid: this community checks your email address; give email")?;
            let n: u32 = rand::Rng::gen_range(&mut rand::rngs::OsRng, 0..1_000_000);
            let code6 = format!("{n:06}");
            let id = pending(s, &l.space, account, &l.role, Some(email), Some(&code6))?;
            let (name, _, _) = space_row(s, &l.space)?;
            out = Some(Outgoing {
                url: c.settings.notify_url.clone(),
                secret: c.notify_secret.clone(),
                body: json!({"type": "verify_email", "community": name, "space": l.space,
                             "email": email, "code": code6, "request": id}),
            });
            "verify_email"
        }
    };
    s.conn().execute(
        "UPDATE srv_community_links SET uses = uses + 1 WHERE code = ?1",
        [code],
    )?;
    audit(
        s,
        account,
        "community_join",
        &format!("{} {} {state}", l.space, l.role),
    )?;
    Ok((
        json!({"space": l.space, "state": state, "role": l.role}),
        out,
    ))
}

fn stamp_key(space: &str) -> String {
    format!("community:{space}")
}

/// A proof-of-work challenge for joining (the Counter's stamps).
pub fn stamp(s: &Store, code: &str) -> Result<Value> {
    let l = live_link(s, code)?;
    let c = load(s, &l.space)?.context("not found")?;
    Ok(
        json!({"stamp": crate::desk::challenge(s, &stamp_key(&l.space))?, "bits": c.settings.pow_bits}),
    )
}

fn pending(
    s: &Store,
    space: &str,
    account: &str,
    role: &str,
    email: Option<&str>,
    code: Option<&str>,
) -> Result<String> {
    s.conn().execute(
        "DELETE FROM srv_community_pending WHERE space = ?1 AND account = ?2",
        params![space, account],
    )?;
    let id = new_id("jr");
    s.conn().execute(
        "INSERT INTO srv_community_pending(id, space, account, role, email, code_hash, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'waiting', ?7)",
        params![id, space, account, role, email, code.map(sha), now_ms()],
    )?;
    Ok(id)
}

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

fn add(srv: &crate::Server, s: &mut Store, space: &str, account: &str, role: &str) -> Result<()> {
    let role: Role = serde_json::from_value(json!(role))?;
    crate::desk::bot_apply(
        srv,
        s,
        space,
        Op::MemberSet {
            account: account.into(),
            role,
        },
    )
}

/// `community_verify {space, code}`: the code from the email.
pub fn verify(
    srv: &crate::Server,
    s: &mut Store,
    account: &str,
    space: &str,
    code: &str,
) -> Result<Value> {
    let r: Option<(String, String, String)> = s
        .conn()
        .query_row(
            "SELECT id, role, code_hash FROM srv_community_pending WHERE space = ?1 AND account = ?2 AND state = 'waiting' AND code_hash IS NOT NULL",
            params![space, account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (id, role, hash) = r.context("not found: nothing waits for a code")?;
    crate::desk::limit(&format!("cv:{account}"), 10, 600_000)?;
    ensure!(sha(code.trim()) == hash, "invalid: that code is wrong");
    s.conn().execute(
        "UPDATE srv_community_pending SET state = 'approved' WHERE id = ?1",
        [&id],
    )?;
    add(srv, s, space, account, &role)?;
    Ok(json!({"space": space, "state": "member", "role": role}))
}

/// People waiting for a moderator (verification `approved`).
pub fn waiting(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        is_moderator(s, space, actor)?,
        "forbidden: moderators see who waits"
    );
    let mut q = s.conn().prepare(
        "SELECT id, account, role, created_at FROM srv_community_pending WHERE space = ?1 AND state = 'waiting' ORDER BY created_at",
    )?;
    let rows = q
        .query_map([space], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = vec![];
    for (id, a, role, at) in rows {
        let acc = s.account(&a)?;
        out.push(
            json!({"id": id, "account": a, "handle": acc.as_ref().map(|x| &x.handle),
                        "name": acc.as_ref().map(|x| &x.name), "role": role, "created_at": at}),
        );
    }
    Ok(json!({"waiting": out}))
}

/// `community_admit {id, accept}` (moderators).
pub fn admit(
    srv: &crate::Server,
    s: &mut Store,
    actor: &str,
    id: &str,
    accept: bool,
) -> Result<Value> {
    let r: Option<(String, String, String)> = s
        .conn()
        .query_row(
            "SELECT space, account, role FROM srv_community_pending WHERE id = ?1 AND state = 'waiting'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (space, account, role) = r.context("not found: no such request")?;
    ensure!(
        is_moderator(s, &space, actor)?,
        "forbidden: moderators let people in"
    );
    s.conn().execute(
        "UPDATE srv_community_pending SET state = ?2 WHERE id = ?1",
        params![id, if accept { "approved" } else { "refused" }],
    )?;
    if accept {
        add(srv, s, &space, &account, &role)?;
    }
    audit(
        s,
        actor,
        "community_admit",
        &format!("{space} {account} {accept}"),
    )?;
    Ok(json!({"id": id, "accepted": accept}))
}

// MARK: moderation

/// `community_moderate {space, handle, do: mute|timeout|ban|unmute|unban, minutes?, reason?}`.
pub fn moderate(srv: &crate::Server, s: &mut Store, actor: &str, b: &Value) -> Result<Value> {
    let space = b["space"].as_str().context("invalid: space is required")?;
    ensure!(
        load(s, space)?.is_some(),
        "not found: that space isn't a community"
    );
    ensure!(
        is_moderator(s, space, actor)?,
        "forbidden: moderators do that"
    );
    let who = b["handle"]
        .as_str()
        .or(b["account"].as_str())
        .context("invalid: handle is required")?;
    let account = match s.account_by_handle(who.trim_start_matches('@'))? {
        Some(a) => a.id,
        None => s.account(who)?.context("not found: no such person")?.id,
    };
    ensure!(account != actor, "invalid: you can't moderate yourself");
    let theirs = role(s, space, &account)?;
    let mine = role(s, space, actor)?;
    ensure!(
        theirs.is_none_or(|t| t < Role::Reviewer)
            || (mine == Some(Role::Owner) && theirs != Some(Role::Owner)),
        "forbidden: moderators can't moderate other moderators"
    );
    let what = b["do"]
        .as_str()
        .context("invalid: do is mute, timeout, ban, unmute or unban")?;
    let reason: String = b["reason"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(500)
        .collect();
    let now = now_ms();
    let minutes = match b["minutes"].as_i64() {
        Some(m) => {
            ensure!(
                (1..=525_600).contains(&m),
                "invalid: minutes is 1 to 525600"
            );
            Some(m)
        }
        None => None,
    };
    let reason = (!reason.trim().is_empty()).then_some(reason);
    let sign = |s: &mut Store, action: ModAction, until: Option<i64>| {
        crate::desk::bot_apply(
            srv,
            s,
            space,
            Op::Moderate {
                action,
                account: Some(account.clone()),
                until,
                seconds: None,
                reason: reason.clone(),
                delete_hours: None,
            },
        )
    };
    match what {
        "mute" | "timeout" => {
            // A mute is the longest timeout.
            let until = match (what, minutes) {
                (_, Some(m)) => now + m * 60_000,
                ("timeout", None) => now + 10 * 60_000,
                _ => now + perms::MAX_TIMEOUT_MS - 60_000,
            };
            ensure!(theirs.is_some(), "not found: they aren't in this community");
            sign(s, ModAction::Timeout, Some(until))?;
            audit(
                s,
                actor,
                &format!("community_{what}"),
                &format!(
                    "{space} {account} until {until} {}",
                    reason.as_deref().unwrap_or("")
                ),
            )?;
            Ok(json!({"space": space, "account": account, "do": what, "until": until}))
        }
        "ban" => {
            ensure!(
                minutes.is_none(),
                "invalid: a ban lasts until it is lifted; use timeout for a while"
            );
            sign(s, ModAction::Ban, None)?;
            if theirs.is_some() {
                crate::desk::bot_apply(
                    srv,
                    s,
                    space,
                    Op::MemberRemove {
                        account: account.clone(),
                    },
                )?;
            }
            audit(
                s,
                actor,
                "community_ban",
                &format!("{space} {account} {}", reason.as_deref().unwrap_or("")),
            )?;
            Ok(json!({"space": space, "account": account, "do": what, "until": null}))
        }
        "unmute" | "unban" => {
            let action = if what == "unban" {
                ModAction::Unban
            } else {
                ModAction::Untimeout
            };
            sign(s, action, None)?;
            audit(
                s,
                actor,
                &format!("community_{what}"),
                &format!("{space} {account}"),
            )?;
            Ok(json!({"space": space, "account": account, "do": what}))
        }
        _ => bail!("invalid: do is mute, timeout, ban, unmute or unban"),
    }
}

/// Who is muted, timed out or banned (moderators).
pub fn moderation(s: &Store, actor: &str, space: &str) -> Result<Value> {
    ensure!(
        is_moderator(s, space, actor)?,
        "forbidden: moderators see this"
    );
    // From the space's signed moderation (`moderate` events): bans, and
    // timeouts still running, with the latest reason given for each.
    let st = s.mod_state(space)?;
    let log = s.mod_log(space, 500)?;
    let last = |account: &str, actions: &[&str]| {
        log.iter()
            .find(|e| e.account.as_deref() == Some(account) && actions.contains(&e.action.as_str()))
            .map(|e| (e.reason.clone().unwrap_or_default(), e.actor.clone(), e.at))
    };
    let mut rows = vec![];
    for (list, kind, actions) in [
        ("timeouts", "mute", &["timeout"][..]),
        ("bans", "ban", &["ban"][..]),
    ] {
        for t in st[list].as_array().into_iter().flatten() {
            let account = t["account"].as_str().unwrap_or_default();
            let (reason, by, at) = last(account, actions).unwrap_or_default();
            rows.push(
                json!({"account": account, "kind": kind, "until": t.get("until"),
                             "reason": reason, "by": by, "at": at}),
            );
        }
    }
    Ok(json!({"space": space, "moderation": rows, "slow_mode": st["slow_mode"]}))
}

/// The end of a mute or timeout that stops `account` writing in `space`.
/// From the roles system's moderation: a ban (no end) or a timeout.
pub fn muted_until(s: &Store, space: &str, account: &str) -> Result<Option<Option<i64>>> {
    if s.is_banned(space, account)? {
        return Ok(Some(None));
    }
    Ok(s.timed_out_until(space, account)?.map(Some))
}

/// `community_report {target, reason}`: any member reports a post or comment.
pub fn report(s: &Store, actor: &str, target: &str, reason: &str) -> Result<Value> {
    let (space, post, author): (String, String, String) = match s
        .conn()
        .query_row(
            "SELECT space, id, author FROM posts WHERE id = ?1 AND deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    {
        Some(x) => x,
        None => s
            .conn()
            .query_row(
                "SELECT p.space, c.post, c.author FROM comments c JOIN posts p ON p.id = c.post WHERE c.id = ?1 AND c.deleted = 0",
                [target],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("not found: no such post or comment")?,
    };
    ensure!(
        s.role(&space, actor)?.is_some(),
        "not found: no such post or comment"
    );
    ensure!(
        load(s, &space)?.is_some(),
        "invalid: reports are for community spaces"
    );
    crate::desk::limit(&format!("cr:{actor}"), 20, 3_600_000)?;
    let reason: String = reason.trim().chars().take(1000).collect();
    let id = new_id("rp");
    s.conn().execute(
        "INSERT INTO srv_community_reports(id, space, target, post, author, reporter, reason, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', ?8)",
        params![id, space, target, post, author, actor, reason, now_ms()],
    )?;
    Ok(json!({"report": id, "space": space, "state": "open"}))
}

/// The moderator queue.
pub fn reports(s: &Store, actor: &str, space: &str, state: &str) -> Result<Value> {
    ensure!(
        is_moderator(s, space, actor)?,
        "forbidden: moderators see reports"
    );
    let mut q = s.conn().prepare(
        "SELECT id, target, post, author, reporter, reason, state, resolution, resolved_by, created_at, resolved_at
         FROM srv_community_reports WHERE space = ?1 AND (?2 = 'all' OR state = ?2) ORDER BY created_at",
    )?;
    let rows = q
        .query_map(params![space, state], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "target": r.get::<_, String>(1)?, "post": r.get::<_, String>(2)?,
                      "author": r.get::<_, String>(3)?, "reporter": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?,
                      "state": r.get::<_, String>(6)?, "resolution": r.get::<_, Option<String>>(7)?,
                      "resolved_by": r.get::<_, Option<String>>(8)?, "created_at": r.get::<_, i64>(9)?,
                      "resolved_at": r.get::<_, Option<i64>>(10)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"space": space, "reports": rows}))
}

/// `community_report_resolve {id, do: dismiss|delete|mute|timeout|ban, minutes?}`.
pub fn resolve(
    srv: &crate::Server,
    s: &mut Store,
    actor: &str,
    id: &str,
    b: &Value,
) -> Result<Value> {
    let r: Option<(String, String, String)> = s
        .conn()
        .query_row(
            "SELECT space, target, author FROM srv_community_reports WHERE id = ?1 AND state = 'open'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (space, target, author) = r.context("not found: no open report")?;
    ensure!(
        is_moderator(s, &space, actor)?,
        "forbidden: moderators resolve reports"
    );
    let what = b["do"].as_str().unwrap_or("dismiss");
    match what {
        "dismiss" => {}
        "delete" => {
            crate::desk::bot_apply(
                srv,
                s,
                &space,
                Op::Delete {
                    target: target.clone(),
                },
            )?;
        }
        "mute" | "timeout" | "ban" => {
            let mut req = json!({"space": space, "account": author, "do": what, "reason": format!("report {id}")});
            if let Some(m) = b["minutes"].as_i64() {
                req["minutes"] = json!(m);
            }
            moderate(srv, s, actor, &req)?;
        }
        _ => bail!("invalid: do is dismiss, delete, mute, timeout or ban"),
    }
    s.conn().execute(
        "UPDATE srv_community_reports SET state = 'resolved', resolution = ?2, resolved_by = ?3, resolved_at = ?4 WHERE id = ?1",
        params![id, what, actor, now_ms()],
    )?;
    audit(
        s,
        actor,
        "community_report_resolved",
        &format!("{space} {id} {what}"),
    )?;
    Ok(json!({"id": id, "state": "resolved", "resolution": what}))
}

/// `community_post_open {post, open}`: lets guests comment on a post when
/// the community's guest_write is `open_posts`.
pub fn post_open(s: &Store, actor: &str, post: &str, open: bool) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row(
            "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| r.get(0),
        )
        .optional()?
        .context("not found: no such post")?;
    ensure!(
        load(s, &space)?.is_some(),
        "invalid: that post isn't in a community"
    );
    ensure!(
        is_moderator(s, &space, actor)?,
        "forbidden: moderators open posts to guests"
    );
    if open {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_community_open_posts(space, post) VALUES (?1, ?2)",
            params![space, post],
        )?;
    } else {
        s.conn().execute(
            "DELETE FROM srv_community_open_posts WHERE space = ?1 AND post = ?2",
            params![space, post],
        )?;
    }
    Ok(json!({"post": post, "open": open}))
}

/// Whether a guest may write on `post` (comment, or have a command answered there).
pub fn guest_may_write(s: &Store, space: &str, post: &str) -> Result<bool> {
    let Some(c) = load(s, space)? else {
        return Ok(true);
    };
    Ok(match c.settings.guest_write.as_str() {
        "all" => true,
        "none" => false,
        _ => s
            .conn()
            .query_row(
                "SELECT 1 FROM srv_community_open_posts WHERE space = ?1 AND post = ?2",
                params![space, post],
                |_| Ok(()),
            )
            .optional()?
            .is_some(),
    })
}

/// Whether guests may run commands in `space`.
pub fn guest_commands(s: &Store, space: &str) -> Result<bool> {
    Ok(load(s, space)?.is_none_or(|c| c.settings.guest_commands))
}

/// Refuses `account` writing in `space` while muted, timed out or banned.
pub fn check_may_write(s: &Store, space: &str, account: &str) -> Result<()> {
    if let Some(until) = muted_until(s, space, account)? {
        match until {
            Some(t) => bail!(
                "forbidden: you're timed out in this community for {} more minute(s)",
                ((t - now_ms()) / 60_000).max(1)
            ),
            None => bail!("forbidden: you're muted in this community"),
        }
    }
    Ok(())
}

/// The host's community rules for a new event (lib.rs runs this with the
/// other guards). Replicas don't apply these; they only decide whether the
/// host takes the event.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    let e = &ev.event;
    let author = e.author.as_str();
    if let Op::SpaceCreate { space_kind, .. } = &e.op {
        if *space_kind != SpaceKind::Dm && is_link_guest(s, author)? {
            bail!("forbidden: an account made from a join link can only start direct messages");
        }
        return Ok(());
    }
    let community = load(s, &e.space)?;
    if let Op::MemberSet { account, .. } = &e.op {
        // Adding yourself to an open space. A community is joined by its
        // own way in, which has its rules; and an account made from a join
        // link stays in the space the link was for.
        if account == author && s.role(&e.space, author)?.is_none() {
            ensure!(
                community.is_none(),
                "forbidden: join this community from its page or a join link"
            );
            ensure!(
                !is_link_guest(s, author)?,
                "forbidden: an account made from a join link can't join other spaces by itself"
            );
        }
        return Ok(());
    }
    let Some(c) = community else {
        return Ok(());
    };
    let writes = matches!(
        e.op,
        Op::PostCreate { .. }
            | Op::PostEdit { .. }
            | Op::CommentCreate { .. }
            | Op::CommentEdit { .. }
            | Op::React { .. }
            | Op::Attach { .. }
            | Op::DocSet { .. }
            | Op::DocVersion { .. }
            | Op::TaskSet { .. }
            | Op::Branch { .. }
    );
    if !writes {
        return Ok(());
    }
    check_may_write(s, &e.space, author)?;
    let r = role(s, &e.space, author)?;
    if r == Some(Role::Guest) {
        crate::desk::limit(
            &format!("cg:{}:{author}", e.space),
            GUEST_WRITES_PER_MINUTE,
            60_000,
        )?;
        match &e.op {
            Op::CommentCreate { post, .. } => ensure!(
                guest_may_write(s, &e.space, post)?,
                "forbidden: guests can't comment on this post"
            ),
            Op::Attach { .. } | Op::DocSet { .. } | Op::DocVersion { .. } => ensure!(
                c.settings.guest_uploads,
                "forbidden: guests can't attach files in this community"
            ),
            _ => {}
        }
    }
    // Slow mode is the space's own (`moderate {slow_mode}`); the engine
    // holds writers to it.
    Ok(())
}

// MARK: forks: export and import

const BUNDLE_FORMAT: &str = "blastfurnace.community-bundle";
const BUNDLE_CTX: &[u8] = b"blastfurnace-community-bundle-v1";
const MAX_EVENTS: i64 = 100_000;

/// `community_export {space}` (space admins): a signed bundle of the
/// community, without secrets.
pub fn export(srv: &crate::Server, s: &Store, actor: &str, space: &str) -> Result<Value> {
    let c = load(s, space)?.context("not found: that space isn't a community")?;
    ensure!(
        is_space_admin(s, space, actor)?,
        "forbidden: space admins export a community"
    );
    let (name, topic, kind) = space_row(s, space)?;
    let entries = s.space_events(space, 0, MAX_EVENTS)?;
    let mut members = vec![];
    let mut q = s
        .conn()
        .prepare("SELECT account, role FROM members WHERE space = ?1 ORDER BY account")?;
    let rows = q
        .query_map([space], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (a, r) in rows {
        if let Some(acc) = s.account(&a)? {
            members.push(json!({"account": a, "handle": acc.handle, "name": acc.name, "agent": acc.agent, "role": r,
                "avatar": acc.avatar.as_deref().map(blastfurnace_proto::avatar::json)}));
        }
    }
    let mut device_ids: Vec<String> = entries
        .iter()
        .flat_map(|e| {
            let mut v = vec![e.event.event.device.clone()];
            if let Some(r) = &e.redaction {
                v.push(r.event.device.clone());
            }
            v
        })
        .collect();
    device_ids.sort();
    device_ids.dedup();
    let mut devices = vec![];
    for d in device_ids {
        if let Some(dv) = s.device(&d)? {
            devices.push(json!({"id": dv.id, "account": dv.account, "public": dv.public}));
        }
    }
    let mut settings = serde_json::to_value(&c.settings)?;
    settings["notify_url"] = json!("");
    let body = json!({
        "format": BUNDLE_FORMAT,
        "version": 1,
        "exported_at": now_ms(),
        "server": {"name": srv.config.name, "url": srv.config.public_url, "bot": srv.bot.account},
        "key": srv.bot.key.public().to_b64(),
        "community": {"space": space, "name": name, "topic": topic, "kind": kind,
                      "settings": settings, "forked_from": c.forked_from},
        "entries": entries,
        "members": members,
        "devices": devices,
        "apps": crate::apps::bundle_apps(s, space)?,
    });
    let bytes = canonical::to_vec(&body);
    let digest = hex::encode(Sha256::digest(&bytes));
    let sig = b64(&srv.bot.key.sign(BUNDLE_CTX, &bytes));
    audit(s, actor, "community_exported", &format!("{space} {digest}"))?;
    Ok(json!({"bundle": body, "digest": digest, "sig": sig}))
}

/// Checks a bundle's signature and every entry's: answers its digest and
/// the parsed body.
pub fn verify_bundle(b: &Value) -> Result<(String, Value)> {
    let body = &b["bundle"];
    ensure!(
        body["format"] == BUNDLE_FORMAT,
        "invalid: not a community bundle"
    );
    ensure!(
        body["version"] == 1,
        "invalid: a bundle version this server doesn't know"
    );
    let key = PublicDeviceKey::from_b64(body["key"].as_str().context("invalid: bundle key")?)?;
    let bytes = canonical::to_vec(body);
    let sig = unb64(b["sig"].as_str().context("invalid: bundle sig")?)?;
    key.verify(BUNDLE_CTX, &bytes, &sig)
        .map_err(|_| anyhow::anyhow!("invalid: the bundle's signature doesn't verify"))?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let mut keys: HashMap<String, PublicDeviceKey> = HashMap::new();
    for d in body["devices"].as_array().into_iter().flatten() {
        if let (Some(id), Some(p)) = (d["id"].as_str(), d["public"].as_str()) {
            let k = PublicDeviceKey::from_b64(p)?;
            ensure!(
                k.id() == id,
                "invalid: a device key in the bundle doesn't match its id"
            );
            keys.insert(id.to_string(), k);
        }
    }
    for e in body["entries"].as_array().into_iter().flatten() {
        let ev: Signed = serde_json::from_value(e["event"].clone())?;
        let signed = if e["redacted"] == true {
            serde_json::from_value::<Signed>(e["redaction"].clone())?
        } else {
            ev
        };
        let k = keys
            .get(&signed.event.device)
            .context("invalid: an event's device isn't in the bundle")?;
        signed
            .verify(k)
            .map_err(|x| anyhow::anyhow!("invalid: event {} doesn't verify: {x}", signed.id))?;
    }
    Ok((digest, body.clone()))
}

/// `community_import {bundle}`: makes a new community on this server from
/// another server's bundle. Posts and comments are written by @furnace
/// with their original author and time, like the Smelter's imports; the
/// original signed events stay verifiable in the bundle.
pub fn import(srv: &crate::Server, s: &mut Store, actor: &str, b: &Value) -> Result<Value> {
    ensure!(
        !is_link_guest(s, actor)?,
        "forbidden: an account made from a join link can't import communities"
    );
    let p = policy(srv, s)?;
    let admin = db::is_admin(s, actor)?;
    let state = match p["communities"].as_str().unwrap_or("approval") {
        _ if admin => "active",
        "open" => "active",
        "approval" => "pending",
        _ => bail!("forbidden: on this server only server admins make communities"),
    };
    let (digest, body) = verify_bundle(b)?;
    let origin = body["server"]["url"].as_str().unwrap_or("").to_string();
    let origin_name = body["server"]["name"]
        .as_str()
        .unwrap_or("another server")
        .to_string();
    let com = &body["community"];
    let name: String = com["name"]
        .as_str()
        .unwrap_or("Community")
        .chars()
        .take(80)
        .collect();
    let topic: String = com["topic"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect();
    let space = new_id("s");
    crate::desk::bot_apply(
        srv,
        s,
        &space,
        Op::SpaceCreate {
            name: name.clone(),
            topic,
            space_kind: SpaceKind::Closed,
            project: false,
            e2ee: false,
        },
    )?;
    crate::desk::bot_apply(
        srv,
        s,
        &space,
        Op::MemberSet {
            account: actor.into(),
            role: Role::Owner,
        },
    )?;
    // The history as it stands now: latest text, deleted things left out.
    let mut handles: HashMap<String, String> = HashMap::new();
    for m in body["members"].as_array().into_iter().flatten() {
        if let (Some(a), Some(h)) = (m["account"].as_str(), m["handle"].as_str()) {
            handles.insert(
                a.into(),
                format!("{} (@{h})", m["name"].as_str().unwrap_or(h)),
            );
        }
    }
    struct Item {
        id: String,
        post: Option<String>,
        parent: Option<String>,
        title: String,
        body: String,
        author: String,
        ts: i64,
        gone: bool,
    }
    let mut items: Vec<Item> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for e in body["entries"].as_array().into_iter().flatten() {
        if e["redacted"] == true {
            continue;
        }
        let ev: Signed = serde_json::from_value(e["event"].clone())?;
        let ev = ev.event;
        match ev.op {
            Op::PostCreate {
                post, title, body, ..
            } => {
                at.insert(post.clone(), items.len());
                items.push(Item {
                    id: post,
                    post: None,
                    parent: None,
                    title,
                    body,
                    author: ev.author,
                    ts: ev.ts,
                    gone: false,
                });
            }
            Op::CommentCreate {
                comment,
                post,
                parent,
                body,
                ..
            } => {
                at.insert(comment.clone(), items.len());
                items.push(Item {
                    id: comment,
                    post: Some(post),
                    parent,
                    title: String::new(),
                    body,
                    author: ev.author,
                    ts: ev.ts,
                    gone: false,
                });
            }
            Op::PostEdit {
                post, title, body, ..
            } => {
                if let Some(&i) = at.get(&post) {
                    if let Some(t) = title {
                        items[i].title = t;
                    }
                    if let Some(b) = body {
                        items[i].body = b;
                    }
                }
            }
            Op::CommentEdit { comment, body } => {
                if let Some(&i) = at.get(&comment) {
                    items[i].body = body;
                }
            }
            Op::Delete { target } => {
                if let Some(&i) = at.get(&target) {
                    items[i].gone = true;
                }
            }
            _ => {}
        }
    }
    let mut new_ids: HashMap<String, String> = HashMap::new();
    let (mut posts, mut comments) = (0, 0);
    for it in items.iter().filter(|i| !i.gone).take(20_000) {
        let who = handles
            .get(&it.author)
            .cloned()
            .unwrap_or_else(|| it.author.clone());
        let when = chrono_like(it.ts);
        let line = format!("\n\n*— {who} on {origin_name}, {when}*");
        let mut text = it.body.clone();
        text.truncate(250_000);
        text.push_str(&line);
        match &it.post {
            None => {
                let id = new_id("p");
                crate::desk::bot_apply(
                    srv,
                    s,
                    &space,
                    Op::PostCreate {
                        post: id.clone(),
                        title: it.title.chars().take(300).collect(),
                        body: text,
                        post_type: PostType::Discussion,
                        no_bump: true,
                        card: None,
                    },
                )?;
                new_ids.insert(it.id.clone(), id);
                posts += 1;
            }
            Some(p) => {
                let Some(np) = new_ids.get(p).cloned() else {
                    continue;
                };
                let id = new_id("c");
                let parent = it.parent.as_ref().and_then(|x| new_ids.get(x).cloned());
                crate::desk::bot_apply(
                    srv,
                    s,
                    &space,
                    Op::CommentCreate {
                        comment: id.clone(),
                        post: np,
                        parent,
                        body: text,
                        comment_kind: CommentKind::Comment,
                        anchor: None,
                        card: None,
                    },
                )?;
                new_ids.insert(it.id.clone(), id);
                comments += 1;
            }
        }
    }
    let mut settings: Settings =
        serde_json::from_value(com["settings"].clone()).unwrap_or_default();
    settings.notify_url.clear();
    if settings.verification == "email" {
        settings.verification = "none".into();
    }
    let forked = json!({"server": origin, "server_name": origin_name, "space": com["space"],
                        "digest": digest, "exported_at": body["exported_at"], "key": body["key"]});
    s.conn().execute(
        "INSERT INTO srv_communities(space, settings, state, owner, notify_secret, created_at, forked_from) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![space, serde_json::to_string(&settings)?, state, actor, db::random_token(), now_ms(), forked.to_string()],
    )?;
    audit(
        s,
        actor,
        "community_imported",
        &format!("{space} from {origin} {digest}"),
    )?;
    // Apps are registered by their owners: the manifest is the same here.
    let apps: Vec<Value> = body["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let m = &a["manifest"];
            let here = crate::apps::find_by_digest(s, a["digest"].as_str().unwrap_or("")).ok().flatten();
            json!({"name": m["name"], "handle": m["handle"], "digest": a["digest"], "scopes": a["scopes"],
                   "registered_here": here, "manifest": m})
        })
        .collect();
    Ok(
        json!({"space": space, "name": name, "state": state, "posts": posts, "comments": comments,
              "forked_from": forked, "apps": apps}),
    )
}

pub(crate) fn chrono_like(ts: i64) -> String {
    // YYYY-MM-DD from ms since 1970 (UTC), without a date crate.
    let days = ts.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", if m <= 2 { y + 1 } else { y })
}

/// `community_moved {space, to: {server, space?, url?}, note?}` (space
/// owners): marks the community as moved; clients show where it went.
/// `to: null` clears it.
pub fn moved(srv: &crate::Server, s: &Store, actor: &str, space: &str, b: &Value) -> Result<Value> {
    ensure!(
        load(s, space)?.is_some(),
        "not found: that space isn't a community"
    );
    ensure!(
        role(s, space, actor)? == Some(Role::Owner),
        "forbidden: the community's owners mark it moved"
    );
    let to = &b["to"];
    let v = if to.is_null() {
        None
    } else {
        let server = to["server"]
            .as_str()
            .context("invalid: to.server is required")?;
        crate::apps::check_outbound_url(s, server)?;
        let mut m = json!({"server": server, "at": now_ms()});
        for k in ["space", "url", "note"] {
            if let Some(x) = to[k].as_str().or(b[k].as_str()) {
                m[k] = json!(x.chars().take(500).collect::<String>());
            }
        }
        Some(m.to_string())
    };
    s.conn().execute(
        "UPDATE srv_communities SET moved_to = ?2 WHERE space = ?1",
        params![space, v],
    )?;
    audit(s, actor, "community_moved", &format!("{space} {v:?}"))?;
    let c = load(s, space)?.context("lost")?;
    info(srv, s, &c, Some(actor))
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/community/{space}", get(r_show).put(r_update))
        .route("/v1/community/{space}/enable", post(r_enable))
        .route("/v1/community/{space}/approve", post(r_approve))
        .route(
            "/v1/community/{space}/links",
            get(r_links).post(r_link_create),
        )
        .route(
            "/v1/community/links/{code}",
            axum::routing::delete(r_link_revoke),
        )
        .route("/v1/community/join", post(r_join))
        .route("/v1/community/{space}/verify", post(r_verify))
        .route("/v1/community/{space}/waiting", get(r_waiting))
        .route("/v1/community/waiting/{id}", post(r_admit))
        .route("/v1/community/{space}/moderate", post(r_moderate))
        .route("/v1/community/{space}/moderation", get(r_moderation))
        .route("/v1/community/reports", post(r_report))
        .route("/v1/community/{space}/reports", get(r_reports))
        .route("/v1/community/reports/{id}", post(r_resolve))
        .route("/v1/community/posts/{post}/open", post(r_post_open))
        .route("/v1/community/{space}/export", post(r_export))
        .route("/v1/community/import", post(r_import))
        .route("/v1/community/{space}/moved", post(r_moved))
        .route("/v1/admin/self-serve", get(r_policy).put(r_set_policy))
        .route("/v1/public/communities", get(r_public))
        .route("/v1/public/communities/{space}", get(r_public_one))
        .route("/v1/public/join/{code}", get(r_link_info))
        .route("/v1/public/join/{code}/stamp", get(r_stamp))
        .route("/join/{code}", get(r_join_page))
}

async fn r_show(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| show(&s2, s, &a.account, &space))).await?,
    ))
}

async fn r_update(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| update(&s2, s, &a.account, &space, &b))).await?;
    crate::hub::listings::sync_soon(&srv);
    Ok(Json(out))
}

async fn r_enable(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| enable(&s2, s, &a.account, &space, &b))).await?,
    ))
}

async fn r_approve(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| approve(&s2, s, &a.account, &space))).await?,
    ))
}

async fn r_links(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| links(&s2, s, &a.account, &space))).await?,
    ))
}

async fn r_link_create(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(mut b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    b["space"] = json!(space);
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| link_create(&s2, s, &a.account, &b))).await?,
    ))
}

async fn r_link_revoke(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| link_revoke(s, &a.account, &code))).await?,
    ))
}

#[derive(Deserialize)]
struct JoinReq {
    code: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    stamp: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
}

async fn r_join(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<JoinReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let (out, mail) = blocking(move || {
        s2.with_store(|s| {
            crate::desk::limit(&format!("cj:{}", a.account), 30, 600_000)?;
            let stamp = b.stamp.as_deref().zip(b.nonce.as_deref());
            join(&s2, s, &a.account, b.code.trim(), b.email.as_deref(), stamp)
        })
    })
    .await?;
    if let Some(m) = mail {
        let s3 = srv.clone();
        tokio::spawn(async move {
            let lan = s3
                .with_store(|s| Ok(crate::outbound::Lan::of(s)))
                .unwrap_or_default();
            let _ = crate::apps::send_signed(&m.url, &m.secret, &m.body, &lan).await;
        });
    }
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct CodeReq {
    code: String,
}

async fn r_verify(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<CodeReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out =
        blocking(move || s2.with_store(|s| verify(&s2, s, &a.account, &space, &b.code))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_waiting(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| waiting(s, &a.account, &space))).await?,
    ))
}

async fn r_admit(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let accept = b["accept"].as_bool().unwrap_or(false);
    let out = blocking(move || s2.with_store(|s| admit(&s2, s, &a.account, &id, accept))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_moderate(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(mut b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    b["space"] = json!(space);
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| moderate(&s2, s, &a.account, &b))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_moderation(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| moderation(s, &a.account, &space))).await?,
    ))
}

async fn r_report(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                report(
                    s,
                    &a.account,
                    b["target"].as_str().unwrap_or(""),
                    b["reason"].as_str().unwrap_or(""),
                )
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct StateQ {
    #[serde(default)]
    state: Option<String>,
}

async fn r_reports(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<StateQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let st = q.state.unwrap_or_else(|| "open".into());
    Ok(Json(
        blocking(move || srv.with_store(|s| reports(s, &a.account, &space, &st))).await?,
    ))
}

async fn r_resolve(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| resolve(&s2, s, &a.account, &id, &b))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_post_open(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let open = b["open"].as_bool().unwrap_or(true);
    Ok(Json(
        blocking(move || srv.with_store(|s| post_open(s, &a.account, &post, open))).await?,
    ))
}

async fn r_export(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| export(&s2, s, &a.account, &space))).await?,
    ))
}

async fn r_import(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| import(&s2, s, &a.account, &b))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn r_moved(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| moved(&s2, s, &a.account, &space, &b))).await?,
    ))
}

async fn r_policy(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| policy(&s2, s))).await?,
    ))
}

async fn r_set_policy(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| set_policy(&s2, s, &a.account, &b))).await?,
    ))
}

async fn r_public(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(f): Query<HashMap<String, String>>,
) -> ApiResult {
    crate::desk::limit(
        &format!("pc:{}", crate::desk::ip_key(&addr, &h)),
        120,
        60_000,
    )?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| public_list(&s2, s, &f))).await?,
    ))
}

async fn r_public_one(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    crate::desk::limit(
        &format!("pc:{}", crate::desk::ip_key(&addr, &h)),
        120,
        60_000,
    )?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| public_one(&s2, s, &space))).await?,
    ))
}

async fn r_link_info(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    uri: axum::http::Uri,
    Path(code): Path<String>,
) -> ApiResult {
    crate::desk::limit(
        &format!("pj:{}", crate::desk::ip_key(&addr, &h)),
        60,
        60_000,
    )?;
    let base = crate::reach::base_for(&srv, &h, &uri);
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| link_info(&s2, s, &base, &code))).await?,
    ))
}

async fn r_stamp(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult {
    crate::desk::limit(
        &format!("pj:{}", crate::desk::ip_key(&addr, &h)),
        60,
        60_000,
    )?;
    Ok(Json(
        blocking(move || srv.with_store(|s| stamp(s, &code))).await?,
    ))
}

fn esc(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The join page: what the community is, its rules, and how to join from
/// the apps (a `blastfurnace://join` link) or the web client.
async fn r_join_page(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    uri: axum::http::Uri,
    Path(code): Path<String>,
) -> Response {
    if crate::desk::limit(
        &format!("pj:{}", crate::desk::ip_key(&addr, &h)),
        60,
        60_000,
    )
    .is_err()
    {
        return (StatusCode::TOO_MANY_REQUESTS, "Slow down").into_response();
    }
    let s2 = srv.clone();
    let c2 = code.clone();
    let base = crate::reach::base_for(&srv, &h, &uri);
    let b2 = base.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let mut v = link_info(&s2, s, &b2, &c2)?;
            v["get_app"] = crate::admin::newcomer_app(s);
            Ok(v)
        })
    })
    .await;
    let status = match &r {
        Ok(_) => StatusCode::OK,
        Err(e) => e.0,
    };
    let body = match r {
        Ok(v) if v["kind"] == "invite" => crate::onboarding::invites::page_body(&v),
        Ok(v) if v["kind"] == "setup" => crate::onboarding::invites::setup_page_body(&v),
        Ok(v) => {
            let server = base.as_str();
            let app_link = format!(
                "blastfurnace://join?server={}&code={}",
                urlenc(server),
                urlenc(&code)
            );
            let moved = v["moved_to"]["server"]
                .as_str()
                .map(|m| format!("<p class=moved>This community has moved to {}.</p>", esc(m)))
                .unwrap_or_default();
            let mut ways = v.clone();
            ways["app_link"] = json!(app_link);
            format!(
                "<h1>{}</h1><p>{}</p>{moved}<p>{} members · you join as a {}</p>{}{}",
                esc(v["name"].as_str().unwrap_or("")),
                esc(v["description"]
                    .as_str()
                    .or(v["topic"].as_str())
                    .unwrap_or("")),
                v["members"],
                esc(v["role"].as_str().unwrap_or("guest")),
                if v["rules"].as_str().is_some_and(|r| !r.is_empty()) {
                    format!(
                        "<h2>Rules</h2><pre>{}</pre>",
                        esc(v["rules"].as_str().unwrap_or(""))
                    )
                } else {
                    String::new()
                },
                crate::onboarding::invites::ways_in(
                    &ways,
                    &format!("blastfurnace join {}", join_url(&srv, &code))
                ),
            )
        }
        Err(e) => {
            let (b3, c3) = (srv.clone(), code.clone());
            let dead = blocking(move || {
                b3.with_store(|s| crate::onboarding::invites::dead_reason(s, &c3))
            })
            .await
            .ok()
            .flatten();
            match dead {
                Some(why) => format!(
                    "<h1>This invite doesn't work any more</h1><p>{why} Ask whoever sent it for a new invite.</p>"
                ),
                None if e.0 == StatusCode::NOT_FOUND => "<h1>This link doesn't work</h1>\
                    <p>It may have been mistyped, used, withdrawn or expired. Ask whoever sent it for a new invite.</p>"
                    .to_string(),
                None => format!("<h1>Can't join</h1><p>{}</p>", esc(&e.1)),
            }
        }
    };
    (
        status,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
        ],
        Html(format!(
            "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
             <title>Join</title><style>body{{font:16px system-ui;max-width:36em;margin:3em auto;padding:0 1em}}\
             .button{{display:inline-block;padding:.6em 1.2em;background:#c2410c;color:#fff;border-radius:6px;text-decoration:none}}\
             pre{{white-space:pre-wrap}}</style></head><body>{body}</body></html>"
        )),
    )
        .into_response()
}

fn urlenc(t: &str) -> String {
    t.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
