// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How long a sign-in lasts, and fresh sign-in for sensitive admin work.
//!
//! Every session has a kind, which the server decides from how the session
//! was made, never from what a client says it is:
//!
//! | Kind | Made by | Idle | Absolute |
//! | --- | --- | --- | --- |
//! | `web` | a browser (`/v1/login` with `Origin` or `Sec-Fetch-*`) | 12 h | 7 days |
//! | `app` | an app or the CLI (no browser headers), pairing | 30 days | 90 days |
//! | `agent` | an agent account's sign-in (`blastfurnace worker`) | automation lifetime | same; rotates |
//! | `internal` | the server's own clients (connectors, integrations, apps) | 30 days | ends with its credential |
//!
//! A browser can't leave `Origin` off a POST, so a page can't pass itself
//! off as an app; an app that sends browser headers only gets the shorter
//! web limits. The admin dashboard's sessions (`dashboard.rs`) last 15
//! minutes idle and 8 hours at most; an MCP connector's access token one
//! hour (`connect.rs`). Every limit is a server setting within bounds
//! ([`SETTINGS`]). An ended session answers 401 like a signed-out one, so
//! clients sign in again as they always have.
//!
//! **Automation credentials** (admin keys `bfadm_`, integration tokens
//! `bfit_`, app tokens `bfapp_`, agents' sessions) get a lifetime when
//! made (default 90 days), never past the server's maximum (180 days
//! unless an admin lowers or raises it, at most 365), and are rotated
//! before they end: rotating gives a new one and keeps the old one working
//! for a short overlap (an hour; five minutes for an agent's session,
//! which the client core rotates by itself), so automation doesn't break.
//! Lists show `expires_at` and `expires_soon`; the health page warns.
//!
//! **Fresh sign-in.** Sensitive admin requests ([`SENSITIVE`]) need the
//! password typed within the last few minutes (10 by default): the
//! session's sign-in counts, and `POST /v1/session/reauth` renews it.
//! Without it the answer is 403 `reauth_required`. The password is the
//! strong factor here: a device keeps its key and its session token side
//! by side, so whoever took one has usually taken both, but nobody keeps
//! the password on the device. Admin keys, held by a supervisor on the
//! server's machine that can't type a password, are exempt; they can't
//! make other admin keys or change these limits, and they expire.

use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::sync::RwLock;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

/// How long a rotated agent session keeps working beside the new one.
pub const SESSION_OVERLAP_MS: i64 = 5 * MINUTE;

/// The longest any warning before an automation credential ends.
const WARN_MAX_MS: i64 = 14 * DAY;

/// What kind of session a token is; see the module comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Web,
    App,
    Agent,
    Internal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Web => "web",
            Kind::App => "app",
            Kind::Agent => "agent",
            Kind::Internal => "internal",
        }
    }

    /// A stored kind; anything unknown gets the shortest limits.
    pub fn parse(s: &str) -> Kind {
        match s {
            "app" => Kind::App,
            "agent" => Kind::Agent,
            "internal" => Kind::Internal,
            _ => Kind::Web,
        }
    }

    /// The kind of a session made by a sign-in request: an agent account's
    /// is automation; a browser's (it always sends `Origin` or `Sec-Fetch-*`
    /// on a POST, and a page can't remove them) is web; anything else is an
    /// app. A client can only make its own session shorter this way.
    pub fn of_request(h: &HeaderMap, agent: bool) -> Kind {
        if agent {
            return Kind::Agent;
        }
        let browser = [
            "origin",
            "sec-fetch-mode",
            "sec-fetch-site",
            "sec-fetch-dest",
        ]
        .iter()
        .any(|k| h.contains_key(*k));
        if browser {
            Kind::Web
        } else {
            Kind::App
        }
    }
}

// MARK: limits

/// The limits in force, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub web_idle: i64,
    pub web_absolute: i64,
    pub app_idle: i64,
    pub app_absolute: i64,
    pub dashboard_idle: i64,
    pub dashboard_absolute: i64,
    /// How long a typed password counts as fresh.
    pub reauth: i64,
    /// A new automation credential's lifetime, unless asked for less.
    pub automation: i64,
    /// The longest an automation credential may be given.
    pub automation_max: i64,
    /// How long a rotated automation credential keeps working.
    pub overlap: i64,
}

/// One setting: key, unit (ms), least, most, default.
pub struct Setting {
    pub key: &'static str,
    pub unit: i64,
    pub min: i64,
    pub max: i64,
    pub default: i64,
}

/// The settings (`/v1/admin/settings`, group "Sessions") and their bounds.
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "session_web_idle_hours",
        unit: HOUR,
        min: 1,
        max: 72,
        default: 12,
    },
    Setting {
        key: "session_web_days",
        unit: DAY,
        min: 1,
        max: 30,
        default: 7,
    },
    Setting {
        key: "session_app_idle_days",
        unit: DAY,
        min: 1,
        max: 90,
        default: 30,
    },
    Setting {
        key: "session_app_days",
        unit: DAY,
        min: 1,
        max: 365,
        default: 90,
    },
    Setting {
        key: "session_dashboard_idle_minutes",
        unit: MINUTE,
        min: 5,
        max: 120,
        default: 15,
    },
    Setting {
        key: "session_dashboard_hours",
        unit: HOUR,
        min: 1,
        max: 24,
        default: 8,
    },
    Setting {
        key: "reauth_minutes",
        unit: MINUTE,
        min: 1,
        max: 60,
        default: 10,
    },
    Setting {
        key: "automation_days",
        unit: DAY,
        min: 1,
        max: 365,
        default: 90,
    },
    Setting {
        key: "automation_max_days",
        unit: DAY,
        min: 1,
        max: 365,
        default: 180,
    },
    Setting {
        key: "automation_overlap_minutes",
        unit: MINUTE,
        min: 1,
        max: 1440,
        default: 60,
    },
];

pub fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

impl Default for Policy {
    fn default() -> Self {
        Policy::from_saved(&Map::new())
    }
}

impl Policy {
    /// The limits from the saved settings, each kept within its bounds; an
    /// idle limit is never longer than the absolute one.
    pub fn from_saved(saved: &Map<String, Value>) -> Policy {
        let get = |key: &str| {
            let s = setting(key).expect("a known setting");
            saved
                .get(key)
                .and_then(Value::as_i64)
                .unwrap_or(s.default)
                .clamp(s.min, s.max)
                * s.unit
        };
        let web_absolute = get("session_web_days");
        let app_absolute = get("session_app_days");
        let dashboard_absolute = get("session_dashboard_hours");
        let automation_max = get("automation_max_days");
        Policy {
            web_idle: get("session_web_idle_hours").min(web_absolute),
            web_absolute,
            app_idle: get("session_app_idle_days").min(app_absolute),
            app_absolute,
            dashboard_idle: get("session_dashboard_idle_minutes").min(dashboard_absolute),
            dashboard_absolute,
            reauth: get("reauth_minutes"),
            automation: get("automation_days").min(automation_max),
            automation_max,
            overlap: get("automation_overlap_minutes"),
        }
    }

    /// (idle, absolute) for a kind of session; internal sessions have no
    /// absolute limit of their own (they end with their credential).
    pub fn limits(&self, kind: Kind) -> (i64, Option<i64>) {
        match kind {
            Kind::Web => (self.web_idle, Some(self.web_absolute)),
            Kind::App => (self.app_idle, Some(self.app_absolute)),
            Kind::Agent => (self.automation, Some(self.automation)),
            Kind::Internal => (self.app_idle, None),
        }
    }
}

static POLICY: RwLock<Option<Policy>> = RwLock::new(None);

/// Reads the limits from the saved settings: at start and after a change.
pub fn load(s: &Store) {
    let p = Policy::from_saved(&crate::admin::saved(s));
    if let Ok(mut g) = POLICY.write() {
        *g = Some(p);
    }
}

/// The limits in force.
pub fn policy() -> Policy {
    POLICY.read().ok().and_then(|g| *g).unwrap_or_default()
}

/// A setting's value as the settings list shows it (in its own unit).
pub fn current(s: &Store, key: &str) -> Value {
    let Some(st) = setting(key) else {
        return Value::Null;
    };
    json!(crate::admin::saved(s)
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(st.default)
        .clamp(st.min, st.max))
}

// MARK: sessions

pub(crate) fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

/// A stored session.
#[derive(Clone, Debug)]
pub struct Row {
    pub hash: String,
    pub account: String,
    pub device: String,
    pub kind: Kind,
    pub created_at: i64,
    pub last_used: i64,
    /// Set when the session was rotated: it ends here at the latest.
    pub ends_at: Option<i64>,
    /// When the password was last typed for this session.
    pub reauth_at: Option<i64>,
    pub disabled: bool,
}

fn row(s: &Store, hash: &str) -> Result<Option<Row>> {
    Ok(s.conn()
        .query_row(
            "SELECT t.account, t.device, t.kind, t.created_at, t.last_used, t.ends_at, t.reauth_at, a.disabled
             FROM srv_tokens t JOIN srv_accounts a ON a.id = t.account WHERE t.hash = ?1",
            [hash],
            |r| {
                Ok(Row {
                    hash: hash.to_string(),
                    account: r.get(0)?,
                    device: r.get(1)?,
                    kind: Kind::parse(&r.get::<_, Option<String>>(2)?.unwrap_or_default()),
                    created_at: r.get(3)?,
                    last_used: r.get(4)?,
                    ends_at: r.get(5)?,
                    reauth_at: r.get(6)?,
                    disabled: r.get(7)?,
                })
            },
        )
        .optional()?)
}

/// When the session ends at the latest, whatever its use.
pub fn absolute_end(p: &Policy, r: &Row) -> Option<i64> {
    let (_, abs) = p.limits(r.kind);
    abs.map(|a| r.created_at + a)
        .into_iter()
        .chain(r.ends_at)
        .min()
}

/// When the session ends if it isn't used again.
pub fn ends(p: &Policy, r: &Row) -> i64 {
    let (idle, _) = p.limits(r.kind);
    let e = r.last_used + idle;
    absolute_end(p, r).map_or(e, |a| e.min(a))
}

fn warn_before(lifetime: i64) -> i64 {
    (lifetime / 4).min(WARN_MAX_MS)
}

/// What a client may know about its own session.
pub fn info(p: &Policy, r: &Row, now: i64) -> Value {
    let (idle, _) = p.limits(r.kind);
    let abs = absolute_end(p, r);
    let mut v = json!({
        "kind": r.kind.as_str(),
        "created_at": r.created_at,
        "last_used": r.last_used,
        "idle_minutes": idle / MINUTE,
        "expires_at": ends(p, r),
        "absolute_expires_at": abs,
        "reauth_at": r.reauth_at,
        "fresh": fresh(p, r, now),
        "fresh_until": r.reauth_at.map(|t| t + p.reauth),
    });
    if r.kind == Kind::Agent && r.ends_at.is_none() {
        if let Some(a) = abs {
            let rotate = a - warn_before(a - r.created_at);
            v["rotate_after"] = json!(rotate);
            v["expires_soon"] = json!(now >= rotate);
        }
    }
    v
}

/// Whether the password was typed for this session within the window.
pub fn fresh(p: &Policy, r: &Row, now: i64) -> bool {
    r.reauth_at.is_some_and(|t| now >= t && now - t <= p.reauth)
}

/// A new session token. `fresh`: it was made with the password just now.
pub fn issue_at(
    s: &Store,
    account: &str,
    device: &str,
    kind: Kind,
    fresh: bool,
    now: i64,
) -> Result<String> {
    let t = db::random_token();
    let p = policy();
    let r = Row {
        hash: sha(&t),
        account: account.into(),
        device: device.into(),
        kind,
        created_at: now,
        last_used: now,
        ends_at: None,
        reauth_at: fresh.then_some(now),
        disabled: false,
    };
    s.conn().execute(
        "INSERT INTO srv_tokens(hash, account, device, created_at, last_used, expires_at, kind, reauth_at)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)",
        params![r.hash, account, device, now, ends(&p, &r), kind.as_str(), r.reauth_at],
    )?;
    Ok(t)
}

/// A person's (or agent's) session, made now.
pub fn issue(s: &Store, account: &str, device: &str, kind: Kind, fresh: bool) -> Result<String> {
    issue_at(s, account, device, kind, fresh, now_ms())
}

/// A session for one of the server's own clients (a connector's, an
/// integration's, an app's device).
pub fn issue_internal(s: &Store, account: &str, device: &str) -> Result<String> {
    issue_at(s, account, device, Kind::Internal, false, now_ms())
}

/// The live session of a token at `now`, ended sessions forgotten; its
/// last use is brought up to date (at most once a minute).
pub fn live_at(s: &Store, token: &str, now: i64) -> Result<Option<Row>> {
    let h = sha(token);
    let Some(mut r) = row(s, &h)? else {
        return Ok(None);
    };
    let p = policy();
    if r.disabled || now >= ends(&p, &r) {
        s.conn()
            .execute("DELETE FROM srv_tokens WHERE hash = ?1", [&h])?;
        return Ok(None);
    }
    if now - r.last_used > MINUTE {
        r.last_used = now;
        s.conn().execute(
            "UPDATE srv_tokens SET last_used = ?2, expires_at = ?3 WHERE hash = ?1",
            params![h, now, ends(&p, &r)],
        )?;
    }
    Ok(Some(r))
}

/// Whether the session with this hash is live at `now` (not refreshed);
/// the dashboard asks this of the session its links were made from.
pub fn live_hash_at(s: &Store, hash: &str, now: i64) -> Result<Option<Row>> {
    let p = policy();
    Ok(row(s, hash)?.filter(|r| !r.disabled && now < ends(&p, r)))
}

/// Marks the session's password fresh at `now`.
pub fn mark_fresh_at(s: &Store, token: &str, now: i64) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_tokens SET reauth_at = ?2 WHERE hash = ?1",
        params![sha(token), now],
    )?;
    Ok(())
}

/// A new token for an agent's session; the old one keeps working for
/// [`SESSION_OVERLAP_MS`] and can't be rotated again.
pub fn rotate_at(s: &Store, token: &str, now: i64) -> Result<Value> {
    let r =
        live_at(s, token, now)?.context("unauthorized: your session has ended; sign in again")?;
    ensure!(
        r.kind == Kind::Agent,
        "invalid: only an agent's session rotates; a person's ends and they sign in again"
    );
    ensure!(
        r.ends_at.is_none(),
        "invalid: this session was rotated already; use its new token"
    );
    let p = policy();
    let t = issue_at(s, &r.account, &r.device, Kind::Agent, false, now)?;
    let until = (now + SESSION_OVERLAP_MS).min(ends(&p, &r));
    s.conn().execute(
        "UPDATE srv_tokens SET ends_at = ?2, expires_at = MIN(expires_at, ?2) WHERE hash = ?1",
        params![r.hash, until],
    )?;
    db::audit(
        s,
        &r.account,
        "session_rotated",
        &format!("device {}", r.device),
    )?;
    let new = row(s, &sha(&t))?.context("lost the new session")?;
    Ok(json!({"token": t, "session": info(&p, &new, now), "old_ends_at": until}))
}

/// Gives sessions from before kinds existed a kind, so their absolute
/// limit counts from when they were made (not from now): the server's own
/// clients' are internal, agents' are agent, and the rest web, the
/// shortest, since nothing says which were browsers. Automation
/// credentials without an end get one, counted from when they were made.
pub fn migrate(s: &Store) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_tokens SET kind = CASE
           WHEN device IN (SELECT device FROM srv_connectors UNION SELECT device FROM srv_integrations
                           UNION SELECT device FROM srv_apps) THEN 'internal'
           WHEN account IN (SELECT id FROM accounts WHERE agent = 1) THEN 'agent'
           ELSE 'web' END
         WHERE kind IS NULL",
        [],
    )?;
    let p = Policy::from_saved(&crate::admin::saved(s));
    s.conn().execute(
        "UPDATE srv_admin_keys SET expires_at = created_at + ?1 WHERE expires_at IS NULL",
        [p.automation],
    )?;
    s.conn().execute(
        "UPDATE srv_integrations SET expires_at = created_at + ?1 WHERE expires_at IS NULL AND kind = 'token'",
        [p.automation],
    )?;
    s.conn().execute(
        "UPDATE srv_apps SET token_expires_at = created_at + ?1 WHERE token_expires_at IS NULL",
        [p.automation],
    )?;
    Ok(())
}

// MARK: automation credentials

/// When a new automation credential made at `now` ends: `asked` (ms since
/// 1970) if given, else the default lifetime; never past the maximum.
pub fn automation_expiry(p: &Policy, now: i64, asked: Option<i64>) -> Result<i64> {
    match asked {
        None => Ok(now + p.automation),
        Some(e) => {
            ensure!(e > now, "invalid: that expiry has passed");
            ensure!(
                e <= now + p.automation_max,
                "invalid: on this server automation credentials last at most {} days; rotate them before they end",
                p.automation_max / DAY
            );
            Ok(e)
        }
    }
}

/// Whether an automation credential made (or last rotated) at `from` and
/// ending at `expires` is due for rotation.
pub fn expires_soon(now: i64, from: i64, expires: i64) -> bool {
    expires - now <= warn_before(expires - from)
}

/// `expires_at`, `expires_soon` and `rotate_by` for a list.
pub fn expiry_json(now: i64, from: i64, expires: i64) -> Value {
    json!({
        "expires_at": expires,
        "expires_soon": expires_soon(now, from, expires),
        "rotate_by": expires - warn_before(expires - from),
    })
}

/// Automation credentials that end within their warning window, for the
/// health page: `(what, id, name, expires_at)`.
pub fn ending_soon(s: &Store, now: i64) -> Result<Vec<(String, String, String, i64)>> {
    let mut out = vec![];
    let mut q = s.conn().prepare(
        "SELECT 'admin key', id, name, created_at, expires_at FROM srv_admin_keys WHERE expires_at IS NOT NULL
         UNION ALL SELECT 'integration token', id, name, created_at, expires_at FROM srv_integrations
           WHERE kind = 'token' AND revoked_at IS NULL AND expires_at IS NOT NULL
         UNION ALL SELECT 'app token', id, name, updated_at, token_expires_at FROM srv_apps
           WHERE token_hash IS NOT NULL AND token_expires_at IS NOT NULL AND state != 'deleted'",
    )?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    for x in rows {
        let (what, id, name, from, exp) = x?;
        if exp > now && expires_soon(now, from.min(exp), exp) {
            out.push((what, id, name, exp));
        }
    }
    Ok(out)
}

// MARK: fresh sign-in for sensitive requests

/// Requests that need a fresh password: (method, path; `*` is one
/// segment, admin: only server admins are asked, others get the handler's
/// own answer). Add to this list rather than checking in a handler.
pub const SENSITIVE: &[(&str, &str, bool)] = &[
    // Admin keys and who looks after what.
    ("POST", "/v1/admin/keys", true),
    ("POST", "/v1/admin/keys/*/rotate", true),
    ("PUT", "/v1/admin/maesters", true),
    // Settings: sign-up, network, limits, session lifetimes.
    ("PUT", "/v1/admin/settings", true),
    ("PUT", "/v1/admin/quotas", true),
    ("PUT", "/v1/admin/signup", true),
    ("PUT", "/v1/admin/directory", true),
    ("PUT", "/v1/admin/firewall", true),
    ("PUT", "/v1/admin/anchor", true),
    ("POST", "/v1/admin/settings/restore", true),
    // Stopping the server, for its service manager to start it again.
    ("POST", "/v1/admin/restart", true),
    // Taking a team off a server that runs several.
    ("POST", "/v1/admin/teams/*/remove", true),
    // Letting agents and automations go on after an emergency stop (calling
    // it isn't here: that may be urgent).
    ("POST", "/v1/admin/tools-down/lift", true),
    // Secrets the server holds for others: AI keys, mail, channel bots.
    ("PUT", "/v1/admin/ai", true),
    ("PUT", "/v1/admin/translate-ai", true),
    ("PUT", "/v1/admin/mail", true),
    ("PUT", "/v1/admin/channels/*", true),
    // Sandbox providers (a paid key, and whether the AI key may go in) and
    // how far apart agents' runs are kept. (A space's own policy is a
    // signed event, and can only tighten the server's floor.)
    ("POST", "/v1/sandboxes/providers", true),
    ("POST", "/v1/sandboxes/providers/*", true),
    ("DELETE", "/v1/sandboxes/providers/*", true),
    ("POST", "/v1/isolation", true),
    ("POST", "/v1/isolation/policy", true),
    // Federation, hubs and welds: trusting other servers.
    ("PUT", "/v1/admin/federation", true),
    ("POST", "/v1/admin/federation/requests/*/accept", true),
    ("POST", "/v1/admin/federation/links/*", true),
    ("POST", "/v1/admin/federation/blocks", true),
    ("POST", "/v1/admin/federation/rotate", true),
    ("PUT", "/v1/admin/hub", true),
    ("POST", "/v1/admin/hub/publish", true),
    ("PUT", "/v1/admin/carriers/settings/*", true),
    ("POST", "/v1/admin/carriers/peers", true),
    ("POST", "/v1/admin/weld/requests/*/accept", true),
    ("PUT", "/v1/admin/weld/gateway", true),
    ("POST", "/v1/admin/weld/gateway/installs", true),
    // Reading what others wrote: encrypted server logs, community exports.
    ("GET", "/v1/admin/logs/segments", true),
    ("POST", "/v1/community/*/export", false),
];

fn matches(pattern: &str, path: &str) -> bool {
    let a: Vec<&str> = pattern.trim_end_matches('/').split('/').collect();
    let b: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    a.len() == b.len() && a.iter().zip(&b).all(|(p, x)| *p == "*" || p == x)
}

/// The entry of [`SENSITIVE`] a request matches.
pub fn sensitive(method: &Method, path: &str) -> Option<bool> {
    SENSITIVE
        .iter()
        .find(|(m, p, _)| *m == method.as_str() && matches(p, path))
        .map(|(_, _, admin)| *admin)
}

pub const REAUTH_MESSAGE: &str =
    "reauth_required: confirm your password to do that (POST /v1/session/reauth)";

fn reauth_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error": REAUTH_MESSAGE, "code": "reauth_required"})),
    )
        .into_response()
}

/// Why a request with this bearer token may not go on without a fresh
/// password, if it may not. Tokens that aren't sessions (admin keys and
/// the others with a prefix) pass: their own checks decide.
fn needs_reauth(s: &Store, token: &str, admin_only: bool, now: i64) -> Result<bool> {
    if prefixed(token) {
        return Ok(false);
    }
    let Some(r) = live_hash_at(s, &sha(token), now)? else {
        return Ok(false);
    };
    if admin_only && !db::is_admin(s, &r.account)? {
        return Ok(false);
    }
    Ok(!fresh(&policy(), &r, now))
}

/// Middleware: answers `reauth_required` for a [`SENSITIVE`] request whose
/// session hasn't had its password typed in the last few minutes.
pub async fn fresh_for_sensitive(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    let Some(admin_only) = sensitive(req.method(), req.uri().path()) else {
        return next.run(req).await;
    };
    let Some(token) = crate::bearer(req.headers()) else {
        return next.run(req).await;
    };
    let r = blocking(move || {
        srv.with_store(|s| {
            let now = now_ms();
            if needs_mfa_setup(s, &token, now)? {
                anyhow::bail!("{}", crate::mfa::SETUP_REQUIRED);
            }
            needs_reauth(s, &token, admin_only, now)
        })
    })
    .await;
    match r {
        Ok(false) => next.run(req).await,
        Ok(true) => reauth_response(),
        Err(e) => e.into_response(),
    }
}

/// Whether a session's admin has to turn a second factor on before this
/// sensitive request (`admin_mfa: required`).
fn needs_mfa_setup(s: &Store, token: &str, now: i64) -> Result<bool> {
    if prefixed(token) {
        return Ok(false);
    }
    match live_hash_at(s, &sha(token), now)? {
        Some(r) => crate::mfa::needs_setup(s, &r.account),
        None => Ok(false),
    }
}

/// For a handler whose request is sensitive only with some bodies (a
/// whole-space export): refuses without a fresh password.
pub async fn require_fresh(srv: &Shared, h: &HeaderMap) -> Result<(), ApiError> {
    let Some(token) = crate::bearer(h) else {
        return Ok(());
    };
    let srv = srv.clone();
    if blocking(move || srv.with_store(|s| needs_reauth(s, &token, false, now_ms()))).await? {
        return Err(ApiError(StatusCode::FORBIDDEN, REAUTH_MESSAGE.into()));
    }
    Ok(())
}

/// A token of another kind than a session (admin key, integration or app
/// token, dashboard session, app interaction).
pub(crate) fn prefixed(token: &str) -> bool {
    [
        crate::admin::KEY_PREFIX,
        crate::integrations::TOKEN_PREFIX,
        crate::apps::APP_TOKEN_PREFIX,
        crate::apps::INTERACTION_PREFIX,
        crate::dashboard::SESSION_PREFIX,
    ]
    .iter()
    .any(|p| token.starts_with(p))
}

// MARK: HTTP

fn session_of(h: &HeaderMap) -> Result<String, ApiError> {
    crate::bearer(h)
        .filter(|t| !prefixed(t))
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "unauthorized: sign in".into()))
}

fn ended() -> anyhow::Error {
    anyhow::anyhow!("unauthorized: your session has ended; sign in again")
}

/// `GET /v1/session`: this session's kind and limits.
async fn get_session(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let token = session_of(&h)?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let now = now_ms();
                let r = live_at(s, &token, now)?.ok_or_else(ended)?;
                Ok(info(&policy(), &r, now))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct ReauthB {
    password: String,
    /// The second factor's code, when the account has one on.
    #[serde(default)]
    code: Option<String>,
    /// Or a passkey's answer.
    #[serde(default)]
    passkey: Option<Value>,
}

/// `POST /v1/session/reauth {password}`: the password typed again, for
/// sensitive admin requests in the next few minutes.
async fn reauth(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<ReauthB>,
) -> ApiResult {
    let token = session_of(&h)?;
    // Checking a password is a sign-in attempt: the same limit.
    if !srv.rate_ok("password", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let now = now_ms();
                let r = live_at(s, &token, now)?.ok_or_else(ended)?;
                ensure!(
                    r.kind != Kind::Internal,
                    "forbidden: this session can't confirm a password"
                );
                let handle = crate::hidden::own(s, &r.account)?
                    .context("no such account")?
                    .handle;
                if db::check_password(s, &handle, &b.password)?.as_deref()
                    != Some(r.account.as_str())
                {
                    db::audit(
                        s,
                        &r.account,
                        "reauth_failed",
                        &format!("from {}", addr.ip()),
                    )?;
                    anyhow::bail!("invalid: the password is wrong");
                }
                crate::mfa::verify_for(
                    s,
                    &r.account,
                    crate::mfa::Proof {
                        code: b.code.as_deref(),
                        passkey: b.passkey.as_ref(),
                        public_url: &srv.config.public_url,
                    },
                    &format!("fresh sign-in from {}", addr.ip()),
                )?;
                mark_fresh_at(s, &token, now)?;
                db::audit(
                    s,
                    &r.account,
                    "reauth",
                    &format!("device {} from {}", r.device, addr.ip()),
                )?;
                let r = live_at(s, &token, now)?.ok_or_else(ended)?;
                Ok(json!({"ok": true, "session": info(&policy(), &r, now)}))
            })
        })
        .await?,
    ))
}

/// `POST /v1/session/rotate`: an agent's session, renewed.
async fn rotate(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let token = session_of(&h)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| rotate_at(s, &token, now_ms()))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/session", get(get_session))
        .route("/v1/session/reauth", post(reauth))
        .route("/v1/session/rotate", post(rotate))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("t.db"), &[1u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        (d, s)
    }

    fn person(s: &Store, handle: &str, agent: bool) -> (String, String) {
        let a =
            db::create_account(s, handle, "", Some("a long test password"), false, agent).unwrap();
        let k = blastfurnace_proto::DeviceKey::generate();
        let d = db::register_device(s, &a.id, &k.public().to_b64(), "test").unwrap();
        (a.id, d)
    }

    /// Uses a session at each time, in order; answers whether it was live.
    fn alive(s: &Store, t: &str, at: &[i64]) -> Vec<bool> {
        at.iter()
            .map(|&n| live_at(s, t, n).unwrap().is_some())
            .collect()
    }

    #[test]
    fn kinds_come_from_the_request() {
        let mut h = HeaderMap::new();
        assert_eq!(Kind::of_request(&h, false), Kind::App);
        assert_eq!(Kind::of_request(&h, true), Kind::Agent);
        h.insert("origin", "https://bf.example".parse().unwrap());
        assert_eq!(Kind::of_request(&h, false), Kind::Web);
        let mut h = HeaderMap::new();
        h.insert("sec-fetch-mode", "cors".parse().unwrap());
        assert_eq!(Kind::of_request(&h, false), Kind::Web);
    }

    #[test]
    fn each_kind_ends_when_idle_and_at_its_absolute_limit() {
        let (_d, s) = store();
        let p = Policy::default();
        let (a, d) = person(&s, "ida", false);
        let (g, gd) = person(&s, "bot-ida", true);
        let t0 = 1_000_000_000_000;
        for (kind, idle, abs) in [
            (Kind::Web, 12 * HOUR, Some(7 * DAY)),
            (Kind::App, 30 * DAY, Some(90 * DAY)),
            (Kind::Agent, 90 * DAY, Some(90 * DAY)),
            (Kind::Internal, 30 * DAY, None),
        ] {
            assert_eq!(p.limits(kind), (idle, abs), "{kind:?}");
            let (acct, dev) = if kind == Kind::Agent {
                (&g, &gd)
            } else {
                (&a, &d)
            };
            // Idle: used once, then not until just after the idle limit.
            let t = issue_at(&s, acct, dev, kind, false, t0).unwrap();
            assert_eq!(
                alive(&s, &t, &[t0 + idle - MINUTE, t0 + idle - MINUTE + idle + 1]),
                [true, false],
                "{kind:?} idle"
            );
            // Absolute: used often, still ends at its limit.
            let t = issue_at(&s, acct, dev, kind, false, t0).unwrap();
            let step = idle / 2;
            let mut n = t0;
            let end = t0 + abs.unwrap_or(400 * DAY);
            while n + step < end {
                n += step;
                assert!(
                    live_at(&s, &t, n).unwrap().is_some(),
                    "{kind:?} alive at {}",
                    n - t0
                );
            }
            assert_eq!(
                live_at(&s, &t, end).unwrap().is_some(),
                abs.is_none(),
                "{kind:?} absolute"
            );
        }
    }

    #[test]
    fn limits_follow_settings_within_bounds() {
        let mut m = Map::new();
        m.insert("session_web_idle_hours".into(), json!(48));
        m.insert("session_web_days".into(), json!(1));
        m.insert("session_dashboard_idle_minutes".into(), json!(1));
        m.insert("automation_days".into(), json!(300));
        m.insert("automation_max_days".into(), json!(9999));
        let p = Policy::from_saved(&m);
        assert_eq!(p.web_absolute, DAY);
        assert_eq!(p.web_idle, DAY, "idle never past absolute");
        assert_eq!(p.dashboard_idle, 5 * MINUTE, "at least 5 minutes");
        assert_eq!(p.automation_max, 365 * DAY, "at most a year");
        assert_eq!(p.automation, 300 * DAY);
        m.insert("automation_max_days".into(), json!(30));
        assert_eq!(
            Policy::from_saved(&m).automation,
            30 * DAY,
            "default never past max"
        );
    }

    #[test]
    fn old_sessions_get_a_kind_and_end_from_when_they_were_made() {
        let (_d, s) = store();
        let (a, d) = person(&s, "old", false);
        let (g, gd) = person(&s, "old-bot", true);
        let now = now_ms();
        // As the server before kinds wrote them: 90 days from last use.
        for (h, acct, dev, made) in [
            ("h1", &a, &d, now - 30 * DAY),
            ("h2", &a, &d, now - DAY),
            ("h3", &g, &gd, now - 100 * DAY),
        ] {
            s.conn()
                .execute(
                    "INSERT INTO srv_tokens(hash, account, device, created_at, last_used, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![sha(h), acct, dev, made, now - MINUTE, now + 89 * DAY],
                )
                .unwrap();
        }
        s.conn()
            .execute("UPDATE srv_tokens SET kind = NULL", [])
            .unwrap();
        migrate(&s).unwrap();
        let kind = |h: &str| -> String {
            s.conn()
                .query_row(
                    "SELECT kind FROM srv_tokens WHERE hash = ?1",
                    [sha(h)],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(kind("h1"), "web");
        assert_eq!(kind("h3"), "agent");
        // A month-old web session is past its 7 days; a day-old one isn't.
        assert!(live_at(&s, "h1", now).unwrap().is_none());
        assert!(live_at(&s, "h2", now).unwrap().is_some());
        assert!(live_at(&s, "h2", now + 7 * DAY).unwrap().is_none());
        // A 100-day-old agent session is past 90 days.
        assert!(live_at(&s, "h3", now).unwrap().is_none());
    }

    #[test]
    fn reauth_is_fresh_for_minutes() {
        let (_d, s) = store();
        let (a, d) = person(&s, "fresh", false);
        let p = Policy::default();
        let t0 = now_ms();
        let t = issue_at(&s, &a, &d, Kind::App, true, t0).unwrap();
        let r = live_at(&s, &t, t0 + 9 * MINUTE).unwrap().unwrap();
        assert!(fresh(&p, &r, t0 + 9 * MINUTE));
        assert!(!fresh(&p, &r, t0 + 11 * MINUTE));
        assert!(needs_reauth(&s, &t, false, t0 + 11 * MINUTE).unwrap());
        mark_fresh_at(&s, &t, t0 + 12 * MINUTE).unwrap();
        assert!(!needs_reauth(&s, &t, false, t0 + 13 * MINUTE).unwrap());
        // Not an admin: an admin-only entry leaves it to the handler.
        assert!(!needs_reauth(&s, &t, true, t0 + 60 * MINUTE).unwrap());
        // A pairing's session (no password) isn't fresh.
        let t2 = issue_at(&s, &a, &d, Kind::App, false, t0).unwrap();
        assert!(needs_reauth(&s, &t2, false, t0).unwrap());
    }

    #[test]
    fn agent_sessions_rotate_once_with_an_overlap() {
        let (_d, s) = store();
        let (g, gd) = person(&s, "rotor", true);
        let (a, d) = person(&s, "human", false);
        let t0 = now_ms();
        let old = issue_at(&s, &g, &gd, Kind::Agent, false, t0).unwrap();
        let v = rotate_at(&s, &old, t0 + DAY).unwrap();
        let new = v["token"].as_str().unwrap().to_string();
        assert_eq!(v["session"]["kind"], "agent");
        assert!(
            live_at(&s, &old, t0 + DAY + 4 * MINUTE).unwrap().is_some(),
            "overlap"
        );
        assert!(rotate_at(&s, &old, t0 + DAY + MINUTE).is_err(), "only once");
        assert!(
            live_at(&s, &old, t0 + DAY + 6 * MINUTE).unwrap().is_none(),
            "then ends"
        );
        // The new one lasts its own lifetime from the rotation.
        assert!(live_at(&s, &new, t0 + 60 * DAY).unwrap().is_some());
        assert!(live_at(&s, &new, t0 + 90 * DAY).unwrap().is_some());
        assert!(live_at(&s, &new, t0 + 92 * DAY).unwrap().is_none());
        let p = issue_at(&s, &a, &d, Kind::App, false, t0).unwrap();
        assert!(rotate_at(&s, &p, t0).is_err(), "people sign in again");
    }

    #[test]
    fn automation_lifetimes_stop_at_the_maximum() {
        let p = Policy::default();
        let now = 1_000;
        assert_eq!(automation_expiry(&p, now, None).unwrap(), now + 90 * DAY);
        assert!(automation_expiry(&p, now, Some(now + 180 * DAY)).is_ok());
        assert!(automation_expiry(&p, now, Some(now + 181 * DAY)).is_err());
        assert!(automation_expiry(&p, now, Some(now - 1)).is_err());
        assert!(!expires_soon(now + 60 * DAY, now, now + 90 * DAY));
        assert!(expires_soon(now + 77 * DAY, now, now + 90 * DAY));
    }

    #[test]
    fn sensitive_paths_match_by_segment() {
        assert_eq!(sensitive(&Method::PUT, "/v1/admin/settings"), Some(true));
        assert_eq!(sensitive(&Method::GET, "/v1/admin/settings"), None);
        assert_eq!(
            sensitive(&Method::PUT, "/v1/admin/channels/telegram"),
            Some(true)
        );
        assert_eq!(
            sensitive(&Method::POST, "/v1/admin/keys/ak_1/rotate"),
            Some(true)
        );
        assert_eq!(
            sensitive(&Method::POST, "/v1/community/s_1/export"),
            Some(false)
        );
        assert_eq!(sensitive(&Method::POST, "/v1/admin/keys/x/y/rotate"), None);
    }
}
