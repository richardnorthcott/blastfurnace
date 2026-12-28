// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's own dashboard (feature `dashboard`): one JSON document
//! with the state of everything, for server admins and admin keys
//! (`GET /v1/admin/dashboard`), and a page at `/dashboard` that draws it.
//!
//! The document is made from the same measurements as `/v1/admin/health`
//! (`admin::facts`), plus queues, connectors, federation, AI spend, recent
//! audit entries, a week of hourly samples and a list of alerts. It is
//! cheap enough to ask for every 10 seconds: every count has an index, and
//! the two slow things (the size of the data folder, checking the whole
//! audit chain) are measured now and then and remembered.
//!
//! It never has secrets, message text or customers' data in it. Errors of
//! connectors and partners can quote any of those, so they are answered as
//! one of a few codes with fixed words, never as the stored text; audit
//! entries come without their details. What the server can't measure is
//! `null`.
//!
//! Showing the page inside an app (Smithy's web view): the app asks for a
//! link (`POST /v1/admin/dashboard/link`) as the signed-in admin. Its code
//! works once, for a minute, and travels in the URL's fragment, which
//! browsers don't send. The page exchanges it for a read-only session that
//! reads this document and nothing else, for at most 8 hours, and ends
//! with the admin's own session or role. Codes and sessions are kept in
//! memory, hashed: a restart ends them.

use crate::admin::{self, Facts, Sizes};
use crate::{bearer, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{ensure, Result};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_dashboard_hours(
    hour INTEGER PRIMARY KEY,
    events INTEGER NOT NULL DEFAULT 0,
    people INTEGER NOT NULL DEFAULT 0,
    runs_done INTEGER NOT NULL DEFAULT 0,
    runs_failed INTEGER NOT NULL DEFAULT 0,
    problems INTEGER NOT NULL DEFAULT 0,
    waiting INTEGER,
    data_bytes INTEGER,
    disk_free INTEGER
);
CREATE INDEX IF NOT EXISTS srv_events_received ON events(received, author);
CREATE INDEX IF NOT EXISTS srv_runs_state ON runs(state, updated_at);
CREATE INDEX IF NOT EXISTS srv_app_inv_state ON srv_app_invocations(state, created_at);
"#;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Hourly samples kept: a week.
pub const HISTORY_HOURS: i64 = 7 * 24;
/// How often the current hour's sample is brought up to date.
const SAMPLE_EVERY: Duration = Duration::from_secs(300);
/// The data folder is measured at most this often.
const SIZES_FOR_MS: i64 = 60_000;
/// The whole audit chain is checked at most this often.
const AUDIT_FOR_MS: i64 = 10 * 60_000;
/// Connectors listed, those with problems first.
const MAX_CONNECTORS: usize = 100;

/// A dashboard session's token starts with this.
pub const SESSION_PREFIX: &str = "bfdash_";
const LINK_TTL_MS: i64 = 60_000;
/// Links and sessions alive at once; the oldest goes first.
const MAX_GRANTS: usize = 200;

/// What a link or a dashboard session stands for: the admin, and the
/// session they made it from.
#[derive(Clone, Debug)]
struct Grant {
    hash: String,
    account: String,
    parent: String,
    /// A link's end, or a session's absolute end.
    expires_at: i64,
    /// A session's last use: it ends when idle too long (`sessions`).
    last_used: i64,
}

/// The dashboard's state in memory, one per server.
#[derive(Default)]
pub(crate) struct Live {
    sizes: Mutex<Option<(i64, Sizes)>>,
    /// When the audit chain was last checked, and whether it was intact.
    audit: Mutex<Option<(i64, bool)>>,
    links: Mutex<Vec<Grant>>,
    sessions: Mutex<Vec<Grant>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

/// Keeps a new grant, forgetting expired ones and, past the limit, the
/// oldest.
fn keep(list: &Mutex<Vec<Grant>>, g: Grant, now: i64) {
    let mut l = locked(list);
    l.retain(|x| x.expires_at > now);
    if l.len() >= MAX_GRANTS {
        l.remove(0);
    }
    l.push(g);
}

impl Live {
    /// The data folder's sizes, at most a minute old. Walks the folder
    /// outside the store's lock.
    fn sizes(&self, dir: Option<&std::path::Path>) -> Sizes {
        let now = now_ms();
        if let Some((at, v)) = &*locked(&self.sizes) {
            if now - at < SIZES_FOR_MS {
                return v.clone();
            }
        }
        let v = admin::sizes(dir);
        *locked(&self.sizes) = Some((now, v.clone()));
        v
    }

    /// Whether the audit chain is intact, and when that was checked.
    fn audit_checked(&self, s: &Store) -> (i64, bool) {
        let now = now_ms();
        if let Some((at, ok)) = *locked(&self.audit) {
            if now - at < AUDIT_FOR_MS {
                return (at, ok);
            }
        }
        let v = (now, db::verify_audit(s).is_ok());
        *locked(&self.audit) = Some(v);
        v
    }

    /// A link code for `account`, made from the session `token`.
    fn new_link(&self, account: &str, token: &str, now: i64) -> String {
        let code = db::random_token();
        let g = Grant {
            hash: sha(&code),
            account: account.into(),
            parent: sha(token),
            expires_at: now + LINK_TTL_MS,
            last_used: now,
        };
        keep(&self.links, g, now);
        code
    }

    /// Uses a link's code up: it is gone whether or not it still worked.
    fn take_link(&self, code: &str, now: i64) -> Option<Grant> {
        let hash = sha(code);
        let mut l = locked(&self.links);
        let i = l.iter().position(|g| g.hash == hash)?;
        let g = l.remove(i);
        (g.expires_at > now).then_some(g)
    }

    /// A read-only session for a used link: `(token, expires_at)`, the
    /// absolute end; it also ends after a while unused.
    fn new_session(&self, link: &Grant, now: i64) -> (String, i64) {
        let token = format!("{SESSION_PREFIX}{}", db::random_token());
        let until = now + crate::sessions::policy().dashboard_absolute;
        let g = Grant {
            hash: sha(&token),
            expires_at: until,
            last_used: now,
            ..link.clone()
        };
        keep(&self.sessions, g, now);
        (token, until)
    }

    /// The live session of a token, its last use brought up to date.
    fn session(&self, token: &str, now: i64) -> Option<Grant> {
        let hash = sha(token);
        let idle = crate::sessions::policy().dashboard_idle;
        let mut l = locked(&self.sessions);
        let g = l
            .iter_mut()
            .find(|g| g.hash == hash && g.expires_at > now && now - g.last_used < idle)?;
        g.last_used = now;
        Some(g.clone())
    }
}

/// Whether the admin behind a link or session is still one, still has an
/// account, and is still signed in where they made it.
fn still_good(s: &Store, g: &Grant) -> Result<bool> {
    let parent = crate::sessions::live_hash_at(s, &g.parent, now_ms())?;
    Ok(parent.is_some_and(|p| p.account == g.account) && db::is_admin(s, &g.account)?)
}

/// Whether the page at `/dashboard` is on (setting `dashboard_page`).
pub fn page_on(s: &Store) -> bool {
    admin::saved(s)
        .get("dashboard_page")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

// MARK: the document

fn one(s: &Store, sql: &str, p: impl rusqlite::Params) -> Result<i64> {
    Ok(s.conn().query_row(sql, p, |r| r.get(0))?)
}

/// What a stored error is about. The text itself stays where it is: it can
/// quote an address with a token in it, a reply, or someone's message.
fn explain(error: &str) -> Value {
    let e = error.to_lowercase();
    let any = |w: &[&str]| w.iter().any(|w| e.contains(w));
    let (code, message) = if any(&["429", "rate limit", "too many requests", "slow down"]) {
        (
            "rate_limited",
            "The other side is limiting how often it answers.",
        )
    } else if any(&[
        "401",
        "403",
        "unauthor",
        "forbidden",
        "sign in",
        "sign-in",
        "credential",
        "invalid_auth",
        "invalid token",
        "expired",
        "revoked",
    ]) {
        (
            "sign_in",
            "It refused our sign-in; connect it again or renew its key.",
        )
    } else if any(&["404", "not found", "gone", "removed"]) {
        ("not_found", "What it is connected to isn't there any more.")
    } else if any(&[
        "timeout",
        "timed out",
        "connect",
        "dns",
        "resolve",
        "unreachable",
        "offline",
        "sending request",
    ]) {
        ("unreachable", "It can't be reached.")
    } else if any(&["500", "502", "503", "504"]) {
        ("their_error", "The other side answered with an error.")
    } else {
        ("failed", "The last try failed; its own page says more.")
    };
    json!({"code": code, "message": message})
}

/// Each kind of connector: its kind, its name for people, and
/// `name, state (ok|sign_in|pending|off), last success, error`.
const CONNECTORS: &[(&str, &str, &str)] = &[
    ("forge", "Forge", "SELECT coalesce(repo, forge), 'ok', last_delivery_at, NULL FROM srv_hooks"),
    ("radicle", "Radicle", "SELECT coalesce(name, rid), 'ok', last_sync, error FROM srv_radicle"),
    ("basecamp", "Basecamp", "SELECT name, CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, last_sync, error FROM srv_basecamp"),
    ("tongs", "Task tool", "SELECT name || ' (' || tool || ')', CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, last_sync, error FROM srv_tongs"),
    ("slack", "Slack", "SELECT team_name, CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, last_event, error FROM srv_slack"),
    ("teams", "Microsoft Teams", "SELECT tenant_name, CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, last_event,
        CASE status WHEN 'connected' THEN coalesce(error, (SELECT l.error FROM srv_teams_links l WHERE l.conn = c.id AND l.error IS NOT NULL LIMIT 1)) END FROM srv_teams c"),
    ("weld", "Weld", "SELECT channel_name, CASE state WHEN 'active' THEN 'ok' ELSE 'pending' END, NULL, error FROM weld_links WHERE state IN ('active', 'pending', 'invited')"),
    ("flux", "Buzz", "SELECT grp_name, CASE state WHEN 'active' THEN 'ok' ELSE 'pending' END, last_event, error FROM srv_flux_links"),
    ("t3code", "T3 Code", "SELECT name, CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, last_sync, error FROM srv_t3"),
    ("mcp", "MCP server", "SELECT name, CASE status WHEN 'connected' THEN 'ok' ELSE 'sign_in' END, (SELECT max(c.at) FROM srv_mcp_calls c WHERE c.mcp = m.id AND c.ok = 1), NULL FROM srv_mcp m"),
    ("files", "Files", "SELECT name, CASE status WHEN 'needs sign-in' THEN 'sign_in' ELSE 'ok' END, last_sync, CASE WHEN status LIKE 'error%' THEN status END FROM srv_file_sources"),
    ("meetings", "Meeting notes", "SELECT name, 'ok', last_sync, error FROM srv_meetings"),
    ("calendar", "Calendar", "SELECT name, 'ok', last_fetch, error FROM srv_cal_feeds WHERE private = 0"),
    ("channel", "Messaging channel", "SELECT kind, CASE enabled WHEN 1 THEN 'ok' ELSE 'off' END, NULL, error FROM srv_tuyere_adapters"),
];

fn connectors(s: &Store, personal: i64) -> Result<Value> {
    let mut items: Vec<Value> = vec![];
    for (kind, label, sql) in CONNECTORS {
        let mut q = s.conn().prepare_cached(sql)?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (name, state, last, error) = row?;
            let error = error.filter(|e| !e.is_empty() && state != "off");
            let name: String = name.chars().take(80).collect();
            items.push(json!({
                "kind": kind,
                "label": label,
                "name": if name.trim().is_empty() { label.to_string() } else { name },
                "state": if error.is_some() { "error" } else { state.as_str() },
                "last_success_at": last,
                "error": error.map(|e| explain(&e)),
            }));
        }
    }
    let bad = |v: &Value| matches!(v["state"].as_str(), Some("error" | "sign_in"));
    let total = items.len();
    let failing = items.iter().filter(|v| bad(v)).count();
    items.sort_by_key(|v| !bad(v));
    items.truncate(MAX_CONNECTORS);
    Ok(json!({"total": total, "failing": failing, "ai_apps": personal, "items": items}))
}

/// What waits to go out. `waiting`, `failed_24h` and `oldest_at` (when the
/// longest-waiting item that is due was queued) are null where the server
/// keeps no such record.
fn queues(s: &Store, now: i64) -> Result<Value> {
    let day = now - DAY;
    let mut out = vec![];
    let mut add = |id: &str, label: &str, sql: &str| -> Result<()> {
        let (w, f, o): (Option<i64>, Option<i64>, Option<i64>) = s
            .conn()
            .prepare_cached(sql)?
            .query_row(params![now, day], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        out.push(json!({"id": id, "label": label, "waiting": w, "failed_24h": f, "oldest_at": o}));
        Ok(())
    };
    add(
        "email",
        "Email",
        "SELECT (SELECT count(*) FROM srv_mail_outbox WHERE status = 'queued'),
                (SELECT count(*) FROM srv_mail_outbox WHERE status = 'failed' AND updated_at > ?2),
                (SELECT min(created_at) FROM srv_mail_outbox WHERE status = 'queued' AND (not_before <= ?1 OR attempts > 0))",
    )?;
    add(
        "channels",
        "Messaging channels",
        "SELECT (SELECT count(*) FROM srv_tuyere_outbox WHERE status IN ('queued', 'sending')),
                (SELECT count(*) FROM srv_tuyere_outbox WHERE status = 'failed' AND updated_at > ?2),
                (SELECT min(created_at) FROM srv_tuyere_outbox WHERE status = 'queued' AND (not_before <= ?1 OR attempts > 0))",
    )?;
    add(
        "webhooks",
        "Bot app deliveries",
        "SELECT (SELECT count(*) FROM srv_app_invocations WHERE state IN ('new', 'queued')),
                (SELECT count(*) FROM srv_app_invocations WHERE state = 'failed' AND created_at > ?2),
                (SELECT min(created_at) FROM srv_app_invocations WHERE state IN ('new', 'queued') AND created_at <= ?1)",
    )?;
    add(
        "schedules",
        "Scheduled messages",
        "SELECT (SELECT count(*) FROM srv_scheduled WHERE state = 'pending'),
                (SELECT count(*) FROM srv_scheduled WHERE state = 'failed' AND at > ?2),
                (SELECT min(at) FROM srv_scheduled WHERE state = 'pending' AND at <= ?1)",
    )?;
    add(
        "federation",
        "Federation",
        "SELECT (SELECT count(*) FROM fed_outbox), NULL, (SELECT min(queued_at) FROM fed_outbox WHERE queued_at <= ?1 AND ?2 = ?2)",
    )?;
    add(
        "buzz",
        "Buzz relays",
        "SELECT (SELECT count(*) FROM srv_flux_outbox WHERE state = 'queued'), NULL,
                (SELECT min(created_at) FROM srv_flux_outbox WHERE state = 'queued' AND created_at <= ?1 AND ?2 = ?2)",
    )?;
    add(
        "teams",
        "Microsoft Teams messages",
        "SELECT (SELECT count(*) FROM srv_teams_out WHERE state = 'queued'),
                (SELECT count(*) FROM srv_teams_out WHERE state = 'failed' AND queued_at > ?2),
                (SELECT min(queued_at) FROM srv_teams_out WHERE state = 'queued' AND next_try <= ?1)",
    )?;
    // Wake-ups go straight to the hub: nothing is queued and failures
    // aren't counted, so only the devices and the last wake-up are known.
    let (devices, woken): (i64, Option<i64>) = s.conn().query_row(
        "SELECT count(*), max(nullif(woken_at, 0)) FROM hub_push",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    out.insert(
        0,
        json!({"id": "push", "label": "Push wake-ups", "waiting": null, "failed_24h": null,
               "oldest_at": null, "devices": devices, "last_at": woken}),
    );
    Ok(json!(out))
}

fn peers(s: &Store) -> Result<Value> {
    let mut q = s.conn().prepare_cached(
        "SELECT l.peer, count(*), sum(l.state = 'active'), max(nullif(l.pulled_at, 0)),
                max(CASE WHEN l.state = 'active' THEN l.error END),
                (SELECT count(*) FROM fed_outbox o JOIN fed_links x ON x.id = o.link WHERE x.peer = l.peer)
         FROM fed_links l WHERE l.state IN ('active', 'pending', 'invited')
         GROUP BY l.peer ORDER BY l.peer LIMIT 200",
    )?;
    let rows = q.query_map([], |r| {
        let active: i64 = r.get(2)?;
        let error: Option<String> = r.get(4)?;
        let error = error.filter(|e| !e.is_empty());
        Ok(json!({
            "domain": r.get::<_, String>(0)?,
            "spaces": r.get::<_, i64>(1)?,
            "state": if error.is_some() { "error" } else if active > 0 { "ok" } else { "pending" },
            "last_sync_at": r.get::<_, Option<i64>>(3)?,
            "waiting": r.get::<_, i64>(5)?,
            "error": error.map(|e| explain(&e)),
        }))
    })?;
    Ok(json!(rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

/// The server's AI this calendar month (UTC), by currency.
fn ai(s: &Store, f: &Facts) -> Result<Value> {
    let (from, _) = crate::budgets::window("month", f.now, f.now);
    let mut q = s.conn().prepare_cached(
        "SELECT currency, sum(amount_micros), sum(tokens_in), sum(tokens_out),
                sum(amount_micros = 0 AND tokens_in + tokens_out > 0)
         FROM srv_spend WHERE at >= ?1 AND kind = 'ai' GROUP BY currency ORDER BY currency",
    )?;
    let (mut spend, mut tin, mut tout, mut unpriced) = (vec![], 0i64, 0i64, 0i64);
    for r in q.query_map([from], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })? {
        let (currency, micros, i, o, u) = r?;
        spend.push(json!({"currency": currency, "amount": micros as f64 / 1e6}));
        tin += i;
        tout += o;
        unpriced += u;
    }
    Ok(json!({
        "on": f.ai.enabled(),
        "provider": f.ai.enabled().then_some(&f.ai.provider),
        "model": f.ai.enabled().then_some(&f.ai.model).filter(|m| !m.is_empty()),
        "month_start": from,
        "spend": spend,
        "tokens_in": tin,
        "tokens_out": tout,
        "unpriced_calls": unpriced,
    }))
}

/// The latest audit entries: when, who and what, without the details
/// (they can name addresses, and what someone typed as a handle).
fn audit(s: &Store, checked: (i64, bool)) -> Result<Value> {
    let mut q = s.conn().prepare_cached(
        "SELECT u.seq, u.at, u.action, u.actor, a.handle FROM srv_audit u
         LEFT JOIN accounts a ON a.id = u.actor ORDER BY u.seq DESC LIMIT 20",
    )?;
    let rows = q.query_map([], |r| {
        let actor: String = r.get(3)?;
        let handle: Option<String> = r.get(4)?;
        let who = match (handle, actor.as_str()) {
            (Some(h), _) => Some(format!("@{h}")),
            (None, "cli") => Some("the server's command line".into()),
            (None, "server") => Some("the server".into()),
            // Someone who isn't signed in, or an address: not shown.
            _ => None,
        };
        Ok(
            json!({"seq": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "actor": who,
                  "action": r.get::<_, String>(2)?}),
        )
    })?;
    Ok(json!({
        "entries": one(s, "SELECT count(*) FROM srv_audit", [])?,
        "intact": checked.1,
        "checked_at": checked.0,
        "recent": rows.collect::<rusqlite::Result<Vec<_>>>()?,
    }))
}

/// Things worth an admin's attention, from the document itself, worst
/// first. `link` is the page section (and the document's part) it is about.
fn alerts(d: &Value) -> Vec<Value> {
    let mut out: Vec<(u8, Value)> = vec![];
    let mut add = |level: &str, code: &str, message: String, link: &str| {
        out.push((
            if level == "critical" { 0 } else { 1 },
            json!({"level": level, "code": code, "message": message, "link": link}),
        ));
    };
    let now = d["at"].as_i64().unwrap_or(0);
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let many = |n: i64, one: &str, more: &str| format!("{n} {}", if n == 1 { one } else { more });
    let level = |status: &str| match status {
        "error" => Some("critical"),
        "warning" => Some("warn"),
        _ => None,
    };
    if let Some(free) = d["storage"]["disk_free_bytes"].as_u64() {
        if let Some(l) = level(admin::disk_status(free)) {
            add(
                l,
                "disk_low",
                format!("Only {} of disk is free.", admin::human(free)),
                "#storage",
            );
        }
    }
    // In a hosted team, where the key is isn't its admins' to change.
    if d["storage"]["key"]["beside_database"] == true && !crate::hosting::hosted() {
        add(
            "warn",
            "key_beside_database",
            "The database key is in the same folder as the database, so any backup of that folder can be read by whoever has it. Move the key with blastfurnace-server key move.".into(),
            "#storage",
        );
    }
    let backup = &d["storage"]["backup"];
    if backup["made_at"].is_i64() {
        // Never checked counts as long ago.
        if now - backup["checked_at"].as_i64().unwrap_or(0) > 30 * DAY {
            add(
                "warn",
                "backup_unchecked",
                "No backup has been checked in the last 30 days. Run blastfurnace-server backup verify."
                    .into(),
                "#storage",
            );
        }
    }
    for c in d["network"]["certificates"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = c["name"].as_str().unwrap_or("");
        match c["expires_at"].as_i64() {
            None => add(
                "warn",
                "certificate_unreadable",
                format!("The certificate {name} can't be read, so its expiry isn't known."),
                "#network",
            ),
            Some(at) if at <= now => add(
                "critical",
                "certificate_expired",
                format!("The certificate {name} has expired."),
                "#network",
            ),
            Some(at) => {
                let days = (at - now) / DAY;
                if let Some(l) = level(admin::cert_status(days)) {
                    add(
                        l,
                        "certificate_expiring",
                        format!(
                            "The certificate {name} expires in {}.",
                            many(days, "day", "days")
                        ),
                        "#network",
                    );
                }
            }
        }
    }
    let ts = &d["network"]["tailscale"];
    if ts["wanted"] == true && ts["on"] != true {
        add(
            "critical",
            "tailscale_down",
            "The server couldn't start on Tailscale.".into(),
            "#network",
        );
    }
    if d["audit"]["intact"] == false {
        add(
            "critical",
            "audit_broken",
            "The audit log was altered: its chain of hashes doesn't hold.".into(),
            "#audit",
        );
    }
    let failed = n(&d["runs"]["failed_24h"]);
    if failed > 0 {
        add(
            "warn",
            "runs_failed",
            format!(
                "{} failed in the last day.",
                many(failed, "agent run", "agent runs")
            ),
            "#runs",
        );
    }
    for q in d["queues"].as_array().into_iter().flatten() {
        let label = q["label"].as_str().unwrap_or("");
        if let Some(at) = q["oldest_at"].as_i64() {
            let mins = (now - at) / 60_000;
            if mins >= 15 {
                let stuck = if mins >= 120 {
                    format!("{} hours", mins / 60)
                } else {
                    format!("{mins} minutes")
                };
                add(
                    if mins >= 120 { "critical" } else { "warn" },
                    "queue_stuck",
                    format!("{label}: something has waited {stuck} to go out."),
                    "#queues",
                );
            }
        }
        let f = n(&q["failed_24h"]);
        if f > 0 {
            add(
                "warn",
                "queue_failed",
                format!("{label}: {f} failed in the last day."),
                "#queues",
            );
        }
    }
    // One line for each kind of trouble, however many connectors have it.
    let items = d["connectors"]["items"].as_array();
    for (state, code, what) in [
        ("error", "connector_failing", "the last try failed"),
        ("sign_in", "connector_signed_out", "needs signing in"),
    ] {
        let names: Vec<&str> = items
            .into_iter()
            .flatten()
            .filter(|c| c["state"] == state)
            .filter_map(|c| c["name"].as_str())
            .collect();
        match names.as_slice() {
            [] => {}
            [one] => add("warn", code, format!("{one}: {what}."), "#connectors"),
            [first, rest @ ..] => add(
                "warn",
                code,
                format!(
                    "{first} and {}: {what}.",
                    many(rest.len() as i64, "other connector", "other connectors")
                ),
                "#connectors",
            ),
        }
    }
    for p in d["federation"]["peers"].as_array().into_iter().flatten() {
        if p["state"] == "error" {
            add(
                "warn",
                "federation_failing",
                format!(
                    "Federation with {} isn't working.",
                    p["domain"].as_str().unwrap_or("a partner")
                ),
                "#federation",
            );
        }
    }
    let (e, w) = (
        n(&d["problems"]["errors_1h"]),
        n(&d["problems"]["warnings_1h"]),
    );
    if e + w > 0 {
        add(
            if e > 0 { "critical" } else { "warn" },
            "log_problems",
            format!(
                "The server logged {} in the last hour.",
                many(e + w, "problem", "problems")
            ),
            "#server",
        );
    }
    out.sort_by_key(|(k, _)| *k);
    if out.is_empty() {
        return vec![
            json!({"level": "ok", "code": "all_well", "message": "Nothing needs your attention.", "link": null}),
        ];
    }
    out.into_iter().map(|(_, v)| v).collect()
}

/// The whole document.
fn document(srv: &crate::Server, s: &Store, sizes: Sizes, with_history: bool) -> Result<Value> {
    let f = admin::facts(s, sizes)?;
    let (now, day) = (f.now, f.now - DAY);
    let active = |agent: bool| {
        one(
            s,
            "SELECT count(*) FROM accounts WHERE agent = ?1 AND id != 'a_furnace' AND id IN (SELECT id FROM srv_accounts) AND (
               id IN (SELECT account FROM srv_tokens WHERE last_used > ?2)
               OR id IN (SELECT author FROM events WHERE received > ?2))",
            params![agent, day],
        )
    };
    let agents = one(
        s,
        "SELECT count(*) FROM accounts WHERE agent = 1 AND id IN (SELECT id FROM srv_accounts) AND id != 'a_furnace'",
        [],
    )?;
    let mut runs = serde_json::Map::new();
    let mut q = s
        .conn()
        .prepare_cached("SELECT state, count(*) FROM runs GROUP BY state")?;
    for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (k, v) = r?;
        runs.insert(k, json!(v));
    }
    let certs: Vec<Value> = f
        .certs
        .iter()
        .map(|c| {
            json!({"name": c.name, "expires_at": c.expires_at,
                   "days_left": c.expires_at.map(|e| (e - now).div_euclid(DAY))})
        })
        .collect();
    // On or off, and whether it was meant to be on; the server's log says why.
    let part = |v: &Value| match v {
        Value::Null => Value::Null,
        v => json!({"on": v["on"] == true, "wanted": v["wanted"] == true || v["on"] == true}),
    };
    let checked = srv.dash.audit_checked(s);
    let mut d = json!({
        "format": 1,
        "at": now,
        "server": {
            "name": srv.config.name,
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": srv.capabilities.version,
            "public_url": srv.config.public_url,
            "uptime_seconds": f.up_secs,
            "memory_peak_bytes": f.usage.map(|u| u.0),
            "cpu_seconds": f.usage.map(|u| u.1.round()),
        },
        "storage": {
            "data_bytes": f.sizes.data,
            "database_bytes": f.sizes.database,
            "log_bytes": f.sizes.logs,
            "disk_free_bytes": f.sizes.free,
            "key": admin::status_of("db_key"),
            "backup": crate::backup::status(s)?,
        },
        "network": {
            "listeners": f.listeners,
            "certificates": certs,
            "tailscale": part(&f.tailscale),
            "bonjour": part(&f.bonjour),
            "discovery_peers": srv.config.dht_peers.len(),
        },
        "counts": {
            "people": {"total": f.accounts - agents, "active_24h": active(false)?},
            "agents": {"total": agents, "active_24h": active(true)?},
            "devices": {
                "total": one(s, "SELECT count(*) FROM devices WHERE revoked = 0", [])?,
                "active_24h": f.devices_today,
            },
            "spaces": {"total": f.spaces},
        },
        "events": {
            "last_hour": one(s, "SELECT count(*) FROM events WHERE received > ?1", [now - HOUR])?,
            "last_24h": f.events_today,
        },
        "runs": {
            "queued": f.runs_queued,
            "running": f.runs_running,
            "failed_24h": f.runs_failed_today,
            "by_state": runs,
        },
        "queues": queues(s, now)?,
        "connectors": connectors(s, f.connectors)?,
        "federation": {"on": crate::federation::settings(s).enabled, "peers": peers(s)?},
        "ai": ai(s, &f)?,
        "audit": audit(s, checked)?,
        "problems": {"errors_1h": f.problems.errors, "warnings_1h": f.problems.warnings},
    });
    if with_history {
        d["history"] = history(s, now)?;
    }
    let list = alerts(&d);
    d["state"] = list[0]["level"].clone();
    d["alerts"] = json!(list);
    Ok(d)
}

/// How the server is, in short: its state (ok, warn, critical), its
/// people, and its sizes.
pub(crate) fn summary(srv: &crate::Server) -> Result<(String, i64, Sizes)> {
    let sizes = srv.dash.sizes(srv.config.data_dir.as_deref());
    let d = srv.with_store(|s| document(srv, s, sizes.clone(), false))?;
    Ok((
        d["state"].as_str().unwrap_or("ok").to_string(),
        d["counts"]["people"]["total"].as_i64().unwrap_or(0),
        sizes,
    ))
}

// MARK: a week of hours

fn hour_of(at: i64) -> i64 {
    at.div_euclid(HOUR) * HOUR
}

/// Brings the current hour's sample up to date (and the last hour's
/// counts, which may have grown after its last sample), and forgets hours
/// older than a week.
fn sample(s: &Store, sizes: &Sizes, now: i64) -> Result<()> {
    let cur = hour_of(now);
    let waiting = one(
        s,
        "SELECT (SELECT count(*) FROM srv_mail_outbox WHERE status = 'queued')
              + (SELECT count(*) FROM srv_tuyere_outbox WHERE status IN ('queued', 'sending'))
              + (SELECT count(*) FROM srv_app_invocations WHERE state IN ('new', 'queued'))
              + (SELECT count(*) FROM fed_outbox)
              + (SELECT count(*) FROM srv_flux_outbox WHERE state = 'queued')",
        [],
    )?;
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "INSERT INTO srv_dashboard_hours(hour, waiting, data_bytes, disk_free) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(hour) DO UPDATE SET waiting = excluded.waiting, data_bytes = excluded.data_bytes, disk_free = excluded.disk_free",
        params![cur, waiting, sizes.data.map(|v| v as i64), sizes.free.map(|v| v as i64)],
    )?;
    for h in [cur - HOUR, cur] {
        let p = admin::problems(h - 1, h + HOUR - 1);
        tx.execute(
            "UPDATE srv_dashboard_hours SET
               events = (SELECT count(*) FROM events WHERE received >= ?1 AND received < ?2),
               people = (SELECT count(*) FROM accounts WHERE agent = 0 AND id IN
                         (SELECT author FROM events WHERE received >= ?1 AND received < ?2)),
               runs_done = (SELECT count(*) FROM runs WHERE state = 'done' AND updated_at >= ?1 AND updated_at < ?2),
               runs_failed = (SELECT count(*) FROM runs WHERE state = 'failed' AND updated_at >= ?1 AND updated_at < ?2),
               problems = max(problems, ?3)
             WHERE hour = ?1",
            params![h, h + HOUR, (p.errors + p.warnings) as i64],
        )?;
    }
    tx.execute(
        "DELETE FROM srv_dashboard_hours WHERE hour <= ?1 OR hour > ?2",
        params![cur - HISTORY_HOURS * HOUR, cur],
    )?;
    tx.commit()?;
    Ok(())
}

/// The samples of the last week, oldest first. An hour the server wasn't
/// running for is missing, not zero.
fn history(s: &Store, now: i64) -> Result<Value> {
    let mut q = s.conn().prepare_cached(
        "SELECT hour, events, people, runs_done, runs_failed, problems, waiting, data_bytes, disk_free
         FROM srv_dashboard_hours WHERE hour > ?1 ORDER BY hour",
    )?;
    let rows = q.query_map([hour_of(now) - HISTORY_HOURS * HOUR], |r| {
        Ok(
            json!({"at": r.get::<_, i64>(0)?, "events": r.get::<_, i64>(1)?, "people": r.get::<_, i64>(2)?,
                  "runs_done": r.get::<_, i64>(3)?, "runs_failed": r.get::<_, i64>(4)?,
                  "problems": r.get::<_, i64>(5)?, "waiting": r.get::<_, Option<i64>>(6)?,
                  "data_bytes": r.get::<_, Option<i64>>(7)?, "disk_free_bytes": r.get::<_, Option<i64>>(8)?}),
        )
    })?;
    Ok(json!({
        "step_ms": HOUR,
        "hours": HISTORY_HOURS,
        "samples": rows.collect::<rusqlite::Result<Vec<_>>>()?,
    }))
}

/// Samples the server every few minutes.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        loop {
            let s2 = srv.clone();
            let r = blocking(move || {
                let sizes = s2.dash.sizes(s2.config.data_dir.as_deref());
                s2.with_store(|s| sample(s, &sizes, now_ms()))
            })
            .await;
            if let Err(e) = r {
                crate::report!("dashboard: couldn't keep this hour's sample: {}", e.1);
            }
            tokio::time::sleep(SAMPLE_EVERY).await;
        }
    });
}

// MARK: HTTP

/// A dashboard session reads the dashboard document and nothing else.
pub async fn sessions_only_for_dashboard(req: Request, next: Next) -> Response {
    let mine = bearer(req.headers()).is_some_and(|t| t.starts_with(SESSION_PREFIX));
    if mine && !(req.method() == Method::GET && req.uri().path() == "/v1/admin/dashboard") {
        return ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: a dashboard session reads the dashboard only".into(),
        )
        .into_response();
    }
    next.run(req).await
}

/// These answers hold codes or the server's state: nobody stores them.
async fn no_store(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn ended() -> ApiError {
    ApiError(
        StatusCode::UNAUTHORIZED,
        "unauthorized: this dashboard session has ended; open the dashboard again".into(),
    )
}

#[derive(Deserialize)]
struct DashQ {
    /// `false` leaves the week of samples out (they change once in a
    /// few minutes).
    #[serde(default)]
    history: Option<bool>,
}

/// The server's state in one document, for server admins, admin keys and
/// read-only dashboard sessions.
async fn dashboard_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<DashQ>,
) -> ApiResult {
    let token = bearer(&h).unwrap_or_default();
    let mut expires_at = None;
    if token.starts_with(SESSION_PREFIX) {
        let g = srv.dash.session(&token, now_ms()).ok_or_else(ended)?;
        expires_at = Some(g.expires_at);
        let s2 = srv.clone();
        let good =
            blocking(move || s2.with_store(|s| Ok(page_on(s) && still_good(s, &g)?))).await?;
        if !good {
            return Err(ended());
        }
    } else {
        admin::admin(&srv, &h).await?;
    }
    let mut d = blocking(move || {
        let sizes = srv.dash.sizes(srv.config.data_dir.as_deref());
        srv.with_store(|s| document(&srv, s, sizes, q.history.unwrap_or(true)))
    })
    .await?;
    d["viewer"] = json!({"read_only": expires_at.is_some(), "expires_at": expires_at});
    Ok(Json(d))
}

#[derive(Deserialize)]
struct LinkB {
    /// Hide the page's own header, for showing inside an app.
    #[serde(default)]
    embed: bool,
}

/// A link that opens the dashboard page read-only, once, within a minute
/// (server admins, signed in as themselves).
async fn link_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkB>) -> ApiResult {
    let account = admin::admin(&srv, &h).await?;
    if admin::bearer_is_key(&h) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: an admin key reads the dashboard itself; links are for people".into(),
        ));
    }
    let token = bearer(&h).unwrap_or_default();
    let s2 = srv.clone();
    let who = account.clone();
    blocking(move || {
        s2.with_store(|s| {
            let agent = one(
                s,
                "SELECT count(*) FROM accounts WHERE id = ?1 AND agent = 1",
                [&who],
            )?;
            ensure!(agent == 0, "forbidden: links are for people, not agents");
            ensure!(
                page_on(s),
                "forbidden: the dashboard page is turned off (setting dashboard_page)"
            );
            db::audit(s, &who, "dashboard_link", "")
        })
    })
    .await?;
    let code = srv.dash.new_link(&account, &token, now_ms());
    let path = format!(
        "/dashboard{}#link={code}",
        if b.embed { "?embed=1" } else { "" }
    );
    Ok(Json(json!({
        "url": format!("{}{path}", srv.config.public_url.trim_end_matches('/')),
        "path": path,
        "expires_in": LINK_TTL_MS / 1000,
        "read_only": true,
    })))
}

#[derive(Deserialize)]
struct SessionB {
    code: String,
}

/// Exchanges a link's code, once, for a read-only dashboard session.
// Codes are 256 random bits, so guessing needs no rate limit, and a wrong
// one touches neither the database nor the audit log.
async fn session_route(State(srv): State<Shared>, Json(b): Json<SessionB>) -> ApiResult {
    let refused = || {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "unauthorized: that link was used or has expired; open the dashboard again".into(),
        )
    };
    let g = srv.dash.take_link(&b.code, now_ms()).ok_or_else(refused)?;
    let (s2, g2) = (srv.clone(), g.clone());
    let good = blocking(move || {
        s2.with_store(|s| {
            let good = page_on(s) && still_good(s, &g2)?;
            if good {
                db::audit(s, &g2.account, "dashboard_opened", "read-only, from a link")?;
            }
            Ok(good)
        })
    })
    .await?;
    if !good {
        return Err(refused());
    }
    let (token, expires_at) = srv.dash.new_session(&g, now_ms());
    Ok(Json(
        json!({"token": token, "expires_at": expires_at, "read_only": true}),
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/dashboard", get(dashboard_route))
        .route("/v1/admin/dashboard/link", post(link_route))
        .route("/v1/dashboard/session", post(session_route))
        .layer(axum::middleware::from_fn(no_store))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db"), &[7u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        (dir, s)
    }

    fn codes(d: &Value) -> Vec<(String, String)> {
        alerts(d)
            .iter()
            .map(|a| {
                (
                    a["code"].as_str().unwrap().to_string(),
                    a["level"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn alerts_are_worst_first_and_quiet_when_all_is_well() {
        let now = 1_000 * DAY;
        assert_eq!(
            codes(&json!({"at": now})),
            [("all_well".to_string(), "ok".to_string())]
        );
        // Nothing measured isn't a problem, and a short wait isn't either.
        let calm = json!({"at": now, "storage": {"disk_free_bytes": null, "key": {"place": "env", "beside_database": null},
                "backup": {"made_at": now, "checked_at": now - DAY}}, "audit": {"intact": true},
            "network": {"tailscale": {"on": false, "wanted": false}},
            "queues": [{"label": "Email", "failed_24h": null, "oldest_at": now - 60_000}]});
        assert_eq!(codes(&calm)[0].0, "all_well");
        let d = json!({
            "at": now,
            "storage": {"disk_free_bytes": 3u64 << 30, "key": {"place": "data", "beside_database": true},
                "backup": {"made_at": now - DAY, "checked_at": now - 31 * DAY}},
            "audit": {"intact": false},
            "runs": {"failed_24h": 2},
            "network": {"certificates": [
                {"name": "a.pem", "expires_at": now - 1},
                {"name": "b.pem", "expires_at": now + 10 * DAY},
                {"name": "c.pem", "expires_at": now + 90 * DAY},
                {"name": "d.pem", "expires_at": null}]},
            "queues": [
                {"label": "Email", "oldest_at": now - 3 * HOUR, "failed_24h": 0},
                {"label": "Channels", "oldest_at": now - HOUR / 3, "failed_24h": 4}],
            "connectors": {"items": [
                {"name": "Team tracker", "state": "error"}, {"name": "Docs", "state": "sign_in"},
                {"name": "Fine", "state": "ok"}, {"name": "Second", "state": "error"}]},
            "federation": {"peers": [{"domain": "partner.example", "state": "error"}]},
            "problems": {"errors_1h": 0, "warnings_1h": 1},
        });
        let got = codes(&d);
        let want = |c: &str, l: &str| got.contains(&(c.to_string(), l.to_string()));
        for (c, l) in [
            ("audit_broken", "critical"),
            ("certificate_expired", "critical"),
            ("queue_stuck", "critical"),
            ("queue_stuck", "warn"),
            ("queue_failed", "warn"),
            ("disk_low", "warn"),
            ("key_beside_database", "warn"),
            ("backup_unchecked", "warn"),
            ("certificate_expiring", "warn"),
            ("certificate_unreadable", "warn"),
            ("runs_failed", "warn"),
            ("connector_failing", "warn"),
            ("connector_signed_out", "warn"),
            ("federation_failing", "warn"),
            ("log_problems", "warn"),
        ] {
            assert!(want(c, l), "{c} {l} not in {got:?}");
        }
        assert_eq!(got.len(), 15, "{got:?}");
        let first_warn = got.iter().position(|(_, l)| l == "warn").unwrap();
        assert!(got[first_warn..].iter().all(|(_, l)| l == "warn"));
        let text = json!(alerts(&d)).to_string();
        assert!(text.contains("Team tracker and 1 other connector: the last try failed."));
        assert!(text.contains("Docs: needs signing in."));
    }

    #[test]
    fn errors_are_explained_without_being_quoted() {
        for (e, code) in [
            ("HTTP 401: bad key k-123", "sign_in"),
            (
                "error sending request for url (https://cal.example/private-abc.ics)",
                "unreachable",
            ),
            ("429 Too Many Requests", "rate_limited"),
            ("404 not found", "not_found"),
            ("502 bad gateway: <html>", "their_error"),
            ("Aiko wrote: lunch?", "failed"),
        ] {
            let v = explain(e);
            assert_eq!(v["code"], code, "{e}");
            assert!(!v.to_string().contains(e));
        }
    }

    #[test]
    fn a_link_works_once_and_for_a_minute() {
        let l = Live::default();
        let code = l.new_link("a_1", "parent", 1000);
        assert!(l.take_link("nope", 1001).is_none());
        let g = l.take_link(&code, 1001).expect("fresh");
        assert!(l.take_link(&code, 1002).is_none(), "used twice");
        let late = l.new_link("a_1", "parent", 1000);
        assert!(l.take_link(&late, 1000 + LINK_TTL_MS).is_none());
        // Its session: 8 hours at most, 15 minutes idle, and only with
        // its own token.
        let p = crate::sessions::policy();
        let (t, until) = l.new_session(&g, 2000);
        assert!(t.starts_with(SESSION_PREFIX) && until == 2000 + p.dashboard_absolute);
        assert_eq!(p.dashboard_absolute, 8 * HOUR);
        assert_eq!(p.dashboard_idle, 15 * 60_000);
        let mut n = 2000;
        while n + 10 * 60_000 < until {
            n += 10 * 60_000;
            assert_eq!(l.session(&t, n).unwrap().account, "a_1", "in use at {n}");
        }
        assert!(l.session(&t, until).is_none(), "absolute");
        let (t2, _) = l.new_session(&g, 2000);
        assert!(l.session(&t2, 2000 + 14 * 60_000).is_some());
        assert!(l.session(&t2, 2000 + 30 * 60_000).is_none(), "idle");
        assert!(l.session(&code, 2001).is_none());
        // Neither list grows without end.
        for _ in 0..MAX_GRANTS + 20 {
            l.new_link("a_1", "parent", 3000);
        }
        assert_eq!(locked(&l.links).len(), MAX_GRANTS);
        l.new_link("a_1", "parent", 3000 + LINK_TTL_MS);
        assert_eq!(locked(&l.links).len(), 1);
    }

    #[test]
    fn history_keeps_a_week_and_no_more() {
        let (_d, s) = store();
        let start = 500_000 * HOUR;
        let sizes = Sizes {
            data: Some(10),
            free: Some(20),
            ..Default::default()
        };
        for h in 0..HISTORY_HOURS + 50 {
            // Several samples in an hour make one row.
            for m in [1, 20] {
                sample(&s, &sizes, start + h * HOUR + m * 60_000).unwrap();
            }
        }
        let now = start + (HISTORY_HOURS + 49) * HOUR + 59 * 60_000;
        let n = one(&s, "SELECT count(*) FROM srv_dashboard_hours", []).unwrap();
        assert_eq!(n, HISTORY_HOURS);
        let v = history(&s, now).unwrap();
        let list = v["samples"].as_array().unwrap();
        assert_eq!(list.len() as i64, HISTORY_HOURS);
        assert_eq!(list.last().unwrap()["at"], hour_of(now));
        assert_eq!(list[0]["data_bytes"], 10);
        // A long stop: the hours before it go, those in it are missing.
        sample(&s, &Sizes::default(), now + 100 * DAY).unwrap();
        let v = history(&s, now + 100 * DAY).unwrap();
        assert_eq!(v["samples"].as_array().unwrap().len(), 1);
        assert_eq!(v["samples"][0]["data_bytes"], Value::Null);
    }

    /// The counts asked for every few seconds use an index, not a scan of
    /// the event log or the runs.
    #[test]
    fn counting_events_and_runs_uses_an_index() {
        let (_d, s) = store();
        for sql in [
            "SELECT count(*) FROM events WHERE received > 5",
            "SELECT count(*) FROM runs WHERE state = 'failed' AND updated_at > 5",
        ] {
            let plan: String = s
                .conn()
                .query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get(3))
                .unwrap();
            assert!(plan.contains("USING COVERING INDEX"), "{sql}: {plan}");
        }
    }
}
