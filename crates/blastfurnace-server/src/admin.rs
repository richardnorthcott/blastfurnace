// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Running a server from an app: its health, its settings and its logs, for
//! server admins (Smithy's Server tab, Syrup's pane, the dashboard).
//!
//! Everything here is shaped so an app can draw it without knowing each
//! item: health is a list of checks, settings a list of typed fields.
//! Settings that the server reads at start are saved in the encrypted
//! database and used the next time it starts (a command-line flag given
//! explicitly still wins); those are marked `restart`.
//!
//! A supervisor on the server's machine (Syrup's agent, say) can hold an
//! admin key instead of a person's session: it reaches `/v1/admin/…` only,
//! acting as the admin who made it, and can be revoked on its own.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_admin_keys(
    id TEXT PRIMARY KEY,
    hash TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    account TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used INTEGER
);
"#;

/// Admin keys start with this, so they're told apart from sessions.
pub const KEY_PREFIX: &str = "bfadm_";

// MARK: the server's own log

#[derive(Clone)]
struct Line {
    at: i64,
    level: &'static str,
    target: String,
    message: String,
}

fn ring() -> &'static Mutex<VecDeque<Line>> {
    static R: OnceLock<Mutex<VecDeque<Line>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(VecDeque::with_capacity(1000)))
}

fn started() -> &'static Instant {
    static S: OnceLock<Instant> = OnceLock::new();
    S.get_or_init(Instant::now)
}

/// Marks the server's start (for uptime).
pub fn mark_start() {
    let _ = started();
}

/// Writes a line to stderr and keeps it for `admin_logs`. "error" lines
/// show on the health page for an hour.
pub fn log(level: &'static str, message: String) {
    eprintln!("{message}");
    let target = message
        .split_once(':')
        .map(|(t, _)| t)
        .filter(|t| t.len() <= 24 && !t.contains(' '))
        .unwrap_or("server")
        .to_string();
    let lower = message.to_lowercase();
    let level = if level == "info"
        && [
            "couldn't",
            "error",
            "failed",
            "can't",
            "not serving",
            "not announced",
        ]
        .iter()
        .any(|w| lower.contains(w))
    {
        "warning"
    } else {
        level
    };
    if let Ok(mut r) = ring().lock() {
        if r.len() >= 1000 {
            r.pop_front();
        }
        r.push_back(Line {
            at: now_ms(),
            level,
            target,
            message,
        });
    }
}

/// `eprintln!` that also keeps the line for the admin log.
#[macro_export]
macro_rules! report {
    ($($t:tt)*) => { $crate::admin::log("info", format!($($t)*)) };
}

fn rank(level: &str) -> u8 {
    match level {
        "error" => 3,
        "warning" => 2,
        _ => 1,
    }
}

pub fn logs(level: Option<&str>, since: Option<i64>, limit: Option<usize>) -> Value {
    let min = rank(level.unwrap_or("info"));
    let since = since.unwrap_or(0);
    let r = ring().lock().map(|r| r.clone()).unwrap_or_default();
    let mut out: Vec<Value> = r
        .iter()
        .rev()
        .filter(|l| rank(l.level) >= min && l.at >= since)
        .take(limit.unwrap_or(200).min(1000))
        .map(|l| json!({"at": l.at, "level": l.level, "target": l.target, "message": l.message}))
        .collect();
    out.reverse();
    json!(out)
}

// MARK: what the server is doing (set at start)

fn status_map() -> &'static Mutex<Map<String, Value>> {
    static S: OnceLock<Mutex<Map<String, Value>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Records how the server started a part (listeners, tailnet, Bonjour…).
pub fn set_status(key: &str, v: Value) {
    if let Ok(mut m) = status_map().lock() {
        m.insert(key.to_string(), v);
    }
}

/// Adds a listener that came up after the start, and its certificate, once.
pub(crate) fn add_listener(url: &str, cert: &std::path::Path) {
    if let Ok(mut m) = status_map().lock() {
        for (k, v) in [
            ("listeners", url.to_string()),
            ("certs", cert.display().to_string()),
        ] {
            let list = m.entry(k).or_insert_with(|| json!([]));
            if let Some(l) = list.as_array_mut() {
                if !l.iter().any(|x| x == &v) {
                    l.push(json!(v));
                }
            }
        }
    }
}

pub(crate) fn status_of(key: &str) -> Value {
    status_map()
        .lock()
        .ok()
        .and_then(|m| m.get(key).cloned())
        .unwrap_or(Value::Null)
}

// MARK: health

fn check(id: &str, label: &str, value: impl Into<Value>, status: &str) -> Value {
    json!({"id": id, "label": label, "value": value.into(), "status": status})
}

fn with_detail(mut c: Value, detail: impl Into<String>) -> Value {
    c["detail"] = json!(detail.into());
    c
}

fn dir_size(p: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

pub fn human(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", units[u])
    }
}

#[cfg(unix)]
fn free_disk(p: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid C string and st a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(not(unix))]
fn free_disk(_: &std::path::Path) -> Option<u64> {
    None
}

/// (peak memory in bytes, CPU seconds used).
#[cfg(unix)]
pub(crate) fn usage() -> Option<(u64, f64)> {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: ru is a writable rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return None;
    }
    let rss = ru.ru_maxrss as u64;
    let rss = if cfg!(target_os = "macos") {
        rss
    } else {
        rss * 1024
    };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some((rss, secs(ru.ru_utime) + secs(ru.ru_stime)))
}

#[cfg(not(unix))]
pub(crate) fn usage() -> Option<(u64, f64)> {
    None
}

/// The notAfter of the first certificate in a PEM file, as Unix ms.
fn cert_expiry(path: &std::path::Path) -> Option<i64> {
    let pem = std::fs::read_to_string(path).ok()?;
    let b64: String = pem
        .split("-----BEGIN CERTIFICATE-----")
        .nth(1)?
        .split("-----END CERTIFICATE-----")
        .next()?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let der = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).ok()?;
    // Certificate ::= SEQ { tbs SEQ { [0] version?, serial, sigAlg, issuer, validity SEQ { notBefore, notAfter } … } … }
    fn tlv(d: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let tag = *d.first()?;
        let l0 = *d.get(1)? as usize;
        let (len, head) = if l0 < 0x80 {
            (l0, 2)
        } else {
            let n = l0 & 0x7f;
            let mut len = 0usize;
            for i in 0..n {
                len = (len << 8) | *d.get(2 + i)? as usize;
            }
            (len, 2 + n)
        };
        let body = d.get(head..head + len)?;
        Some((tag, body, &d[head + len..]))
    }
    let (_, cert, _) = tlv(&der)?;
    let (_, tbs, _) = tlv(cert)?;
    let mut rest = tbs;
    let (tag, _, r) = tlv(rest)?;
    if tag == 0xa0 {
        rest = r;
    }
    for _ in 0..3 {
        rest = tlv(rest)?.2; // serial, signature algorithm, issuer
    }
    let (_, validity, _) = tlv(rest)?;
    let (_, _, after) = tlv(validity)?;
    let (tag, t, _) = tlv(after)?;
    let t = std::str::from_utf8(t).ok()?;
    let full = match tag {
        0x17 => {
            let yy: i32 = t.get(0..2)?.parse().ok()?;
            format!("{}{}", if yy < 50 { 2000 + yy } else { 1900 + yy }, &t[2..])
        }
        0x18 => t.to_string(),
        _ => return None,
    };
    blastfurnace_proto::time::parse_utc(full.trim_end_matches('Z'), "%Y%m%d%H%M%S")
}

fn count(s: &Store, sql: &str, p: impl rusqlite::Params) -> i64 {
    s.conn().query_row(sql, p, |r| r.get(0)).unwrap_or(0)
}

/// A certificate the server was started with, by file name.
pub(crate) struct Cert {
    pub name: String,
    /// Unix ms; none when the file couldn't be read.
    pub expires_at: Option<i64>,
}

/// What the server measured about itself, once: health shows these as a
/// list of checks, the dashboard (`dashboard.rs`) as one document.
pub(crate) struct Facts {
    pub now: i64,
    pub up_secs: u64,
    pub sizes: Sizes,
    /// (peak memory in bytes, CPU seconds used).
    pub usage: Option<(u64, f64)>,
    pub accounts: i64,
    pub devices_today: i64,
    pub spaces: i64,
    pub events_today: i64,
    pub runs_queued: i64,
    pub runs_running: i64,
    pub runs_failed_today: i64,
    /// None: the server didn't record them (it runs inside another program).
    pub listeners: Option<Vec<String>>,
    pub certs: Vec<Cert>,
    pub tailscale: Value,
    pub bonjour: Value,
    pub mcp: i64,
    pub mcp_signed_out: i64,
    pub basecamp: i64,
    pub basecamp_bad: i64,
    pub forges: i64,
    pub connectors: i64,
    pub ai: crate::ai::AiConfig,
    pub problems: Problems,
}

/// Warnings and errors in the server's log since some time.
#[derive(Clone, Default)]
pub(crate) struct Problems {
    pub errors: usize,
    pub warnings: usize,
    pub last: Option<String>,
}

pub(crate) fn problems(from: i64, to: i64) -> Problems {
    let mut p = Problems::default();
    if let Ok(r) = ring().lock() {
        for l in r.iter().filter(|l| l.at > from && l.at <= to) {
            match rank(l.level) {
                3 => p.errors += 1,
                2 => p.warnings += 1,
                _ => continue,
            }
            p.last = Some(l.message.clone());
        }
    }
    p
}

/// The sizes of the data folder. Walking it takes a while on a big server,
/// so it is measured outside the store's lock (see [`sizes`]).
#[derive(Clone, Default)]
pub(crate) struct Sizes {
    pub data: Option<u64>,
    pub database: Option<u64>,
    pub logs: Option<u64>,
    pub free: Option<u64>,
}

/// Measures the data folder; all none without one.
pub(crate) fn sizes(dir: Option<&std::path::Path>) -> Sizes {
    let Some(d) = dir else {
        return Sizes::default();
    };
    // The database and its write-ahead files.
    let database = std::fs::read_dir(d).ok().map(|rd| {
        rd.flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("blastfurnace.db")
            })
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum()
    });
    // The other teams here count their own.
    let others: u64 = crate::hosting::FOLDERS
        .iter()
        .map(|n| dir_size(&d.join(n)))
        .sum();
    Sizes {
        data: Some(dir_size(d).saturating_sub(others)),
        database,
        logs: Some(dir_size(&d.join("logs"))),
        free: free_disk(d),
    }
}

/// ok, warning or error for this much free disk.
pub(crate) fn disk_status(free: u64) -> &'static str {
    if free < 1 << 30 {
        "error"
    } else if free < 5 << 30 {
        "warning"
    } else {
        "ok"
    }
}

/// ok, warning or error for a certificate with this many days left.
pub(crate) fn cert_status(days: i64) -> &'static str {
    if days < 3 {
        "error"
    } else if days < 14 {
        "warning"
    } else {
        "ok"
    }
}

pub(crate) fn facts(s: &Store, sizes: Sizes) -> Result<Facts> {
    let now = now_ms();
    let day = now - 86_400_000;
    let (queued, running, failed) = s.conn().query_row(
        "SELECT (SELECT count(*) FROM runs WHERE state = 'queued'),
                (SELECT count(*) FROM runs WHERE state = 'running'),
                (SELECT count(*) FROM runs WHERE state = 'failed' AND updated_at > ?1)",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let hour = now - 3_600_000;
    Ok(Facts {
        now,
        up_secs: started().elapsed().as_secs(),
        sizes,
        usage: usage(),
        accounts: db::account_count(s)?,
        devices_today: count(
            s,
            "SELECT count(DISTINCT device) FROM srv_tokens WHERE last_used > ?1",
            [day],
        ),
        spaces: count(s, "SELECT count(*) FROM spaces", []),
        events_today: count(s, "SELECT count(*) FROM events WHERE received > ?1", [day]),
        runs_queued: queued,
        runs_running: running,
        runs_failed_today: failed,
        listeners: status_of("listeners").as_array().map(|l| {
            l.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        }),
        certs: status_of("certs")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str())
            .map(|p| {
                let p = std::path::Path::new(p);
                Cert {
                    name: p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    expires_at: cert_expiry(p),
                }
            })
            .collect(),
        tailscale: status_of("tailscale"),
        bonjour: status_of("bonjour"),
        mcp: count(s, "SELECT count(*) FROM srv_mcp", []),
        mcp_signed_out: count(
            s,
            "SELECT count(*) FROM srv_mcp WHERE status != 'connected'",
            [],
        ),
        basecamp: count(s, "SELECT count(*) FROM srv_basecamp", []),
        basecamp_bad: count(
            s,
            "SELECT count(*) FROM srv_basecamp WHERE error IS NOT NULL OR status != 'connected'",
            [],
        ),
        forges: count(s, "SELECT count(*) FROM srv_hooks", []),
        connectors: count(s, "SELECT count(*) FROM srv_connectors", []),
        ai: crate::ai::get(s)?,
        problems: problems(hour, now),
    })
}

pub(crate) fn health(srv: &crate::Server, s: &Store, sizes: Sizes) -> Result<Value> {
    let f = facts(s, sizes)?;
    let now = f.now;
    let mut checks = vec![];
    checks.push(check(
        "version",
        "Version",
        format!(
            "{} (protocol {} v{})",
            env!("CARGO_PKG_VERSION"),
            srv.capabilities.protocol,
            srv.capabilities.version
        ),
        "ok",
    ));
    let up = f.up_secs;
    checks.push(check(
        "uptime",
        "Up for",
        format!("{}d {}h {}m", up / 86_400, up / 3600 % 24, up / 60 % 60),
        "ok",
    ));
    if let (Some(size), Some(logs)) = (f.sizes.data, f.sizes.logs) {
        checks.push(with_detail(
            check("data", "Data", human(size), "ok"),
            format!("{} of it encrypted logs", human(logs)),
        ));
    }
    if let Some(free) = f.sizes.free {
        checks.push(check("disk", "Free disk", human(free), disk_status(free)));
    }
    if let Some((rss, cpu)) = f.usage {
        checks.push(check("memory", "Memory (peak)", human(rss), "ok"));
        checks.push(with_detail(
            check("cpu", "CPU time", format!("{cpu:.0} s"), "ok"),
            format!(
                "{:.1}% of one core since start",
                100.0 * cpu / up.max(1) as f64
            ),
        ));
    }
    checks.push(check("accounts", "Accounts", f.accounts, "ok"));
    checks.push(check(
        "devices",
        "Devices seen today",
        f.devices_today,
        "ok",
    ));
    checks.push(check("spaces", "Workspaces", f.spaces, "ok"));
    checks.push(check("events", "Events today", f.events_today, "ok"));
    let (queued, running, failed) = (f.runs_queued, f.runs_running, f.runs_failed_today);
    checks.push(with_detail(
        check(
            "runs",
            "Apprentice runs",
            format!("{running} running, {queued} queued"),
            if failed > 0 { "warning" } else { "ok" },
        ),
        format!("{failed} failed today"),
    ));
    // Listeners and certificates.
    if let Some(list) = &f.listeners {
        checks.push(check("listeners", "Listening on", list.join(", "), "ok"));
    }
    checks.push(check(
        "public_url",
        "Public address",
        srv.config.public_url.clone(),
        "ok",
    ));
    for c in &f.certs {
        let Some(exp) = c.expires_at else { continue };
        let days = (exp - now) / 86_400_000;
        checks.push(with_detail(
            check(
                &format!("cert:{}", c.name),
                "Certificate",
                format!("expires in {days} days"),
                cert_status(days),
            ),
            c.name.clone(),
        ));
    }
    let ts = &f.tailscale;
    if !ts.is_null() {
        let st = if ts["on"] == true {
            "ok"
        } else if ts["wanted"] == true {
            "error"
        } else {
            "off"
        };
        checks.push(check("tailscale", "Tailscale", ts["detail"].clone(), st));
    }
    let bj = &f.bonjour;
    if !bj.is_null() {
        let st = if bj["on"] == true { "ok" } else { "off" };
        checks.push(check(
            "bonjour",
            "Bonjour (local network)",
            bj["detail"].clone(),
            st,
        ));
    }
    let peers = srv.config.dht_peers.len();
    checks.push(check(
        "dht",
        "Discovery peers",
        format!("{peers} configured"),
        "ok",
    ));
    checks.push(check(
        "signpost",
        "DHT signpost",
        if srv.config.signpost {
            "published"
        } else {
            "off"
        },
        if srv.config.signpost { "ok" } else { "off" },
    ));
    // Connectors.
    let mcp_bad = f.mcp_signed_out;
    checks.push(check(
        "mcp",
        "MCP servers",
        format!("{} ({mcp_bad} need sign-in)", f.mcp),
        if mcp_bad > 0 { "warning" } else { "ok" },
    ));
    let bc_bad = f.basecamp_bad;
    checks.push(check(
        "basecamp",
        "Basecamp",
        format!("{} ({bc_bad} with problems)", f.basecamp),
        if bc_bad > 0 { "warning" } else { "ok" },
    ));
    checks.push(check("forges", "Forge webhooks", f.forges, "ok"));
    checks.push(check(
        "connectors",
        "Claude/ChatGPT connectors",
        f.connectors,
        "ok",
    ));
    let ai = &f.ai;
    checks.push(check(
        "ai",
        "Server AI",
        if ai.enabled() {
            format!("{} {}", ai.provider, ai.model).trim().to_string()
        } else {
            "off".into()
        },
        if ai.enabled() { "ok" } else { "off" },
    ));
    let audit = db::verify_audit(s);
    checks.push(check(
        "audit",
        "Audit log",
        match &audit {
            Ok(n) => format!("{n} entries, chain intact"),
            Err(e) => format!("{e:#}"),
        },
        if audit.is_ok() { "ok" } else { "error" },
    ));
    let p = &f.problems;
    let recent = p.errors + p.warnings;
    let mut c = check(
        "errors",
        "Problems in the last hour",
        recent,
        if p.errors > 0 {
            "error"
        } else if recent > 0 {
            "warning"
        } else {
            "ok"
        },
    );
    if let Some(l) = &p.last {
        c = with_detail(c, l.clone());
    }
    checks.push(c);
    // Automation credentials to rotate before they end.
    let soon = crate::sessions::ending_soon(s, now)?;
    let mut c = check(
        "credentials",
        "Keys and tokens to rotate",
        soon.len(),
        if soon.is_empty() { "ok" } else { "warning" },
    );
    if !soon.is_empty() {
        let list: Vec<String> = soon
            .iter()
            .take(5)
            .map(|(what, id, name, exp)| {
                format!(
                    "{what} {name} ({id}) ends in {} days",
                    (exp - now).div_euclid(86_400_000)
                )
            })
            .collect();
        c = with_detail(c, list.join("; "));
    }
    checks.push(c);
    let worst = checks
        .iter()
        .map(|c| match c["status"].as_str() {
            Some("error") => 2,
            Some("warning") => 1,
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    let status = ["ok", "warning", "error"][worst];
    Ok(json!({
        "status": status,
        "checks": checks,
    }))
}

// MARK: settings

/// Settings saved for the next start, as the server read them at start.
// MARK: limits an admin can change
use std::sync::atomic::{AtomicI64, Ordering};

static SIGN_IN_ATTEMPTS: AtomicI64 = AtomicI64::new(20);
static AI_ASKS_PER_HOUR: AtomicI64 = AtomicI64::new(60);
static UNFURLS_PER_HOUR: AtomicI64 = AtomicI64::new(120);
static DIGEST_HOUR: AtomicI64 = AtomicI64::new(9);

/// Sign-in attempts allowed per address per 5 minutes.
pub fn sign_in_attempts() -> u32 {
    SIGN_IN_ATTEMPTS.load(Ordering::Relaxed).clamp(1, 10_000) as u32
}

/// `ai_complete` answers per account per hour.
pub fn ai_asks_per_hour() -> usize {
    AI_ASKS_PER_HOUR.load(Ordering::Relaxed).clamp(1, 100_000) as usize
}

/// Link previews fetched (not from the cache) per account per hour.
pub fn unfurls_per_hour() -> usize {
    UNFURLS_PER_HOUR.load(Ordering::Relaxed).clamp(1, 100_000) as usize
}

/// The digest hour for people who haven't picked one.
pub fn digest_hour() -> i64 {
    DIGEST_HOUR.load(Ordering::Relaxed).clamp(0, 23)
}

/// The largest request body, in bytes (read when the server starts).
pub fn upload_limit_bytes(s: &Store) -> usize {
    let mb = saved(s)
        .get("upload_limit_mb")
        .and_then(Value::as_i64)
        .unwrap_or(4)
        .clamp(1, 1024);
    mb as usize * 1024 * 1024
}

/// The biggest file uploaded in pieces (`file_limit_mb`, 25 MB unless
/// set, and never less than the request limit): mail attachments and
/// documents. A single request is still held to `upload_limit_mb`.
pub fn file_limit_bytes(s: &Store) -> u64 {
    let mb = saved(s)
        .get("file_limit_mb")
        .and_then(Value::as_i64)
        .unwrap_or(25)
        .clamp(1, 16_384);
    (mb as u64 * 1024 * 1024).max(upload_limit_bytes(s) as u64)
}

/// `--video-limit-mb` given at start (0: none), which wins over the setting.
static VIDEO_LIMIT_FLAG: AtomicI64 = AtomicI64::new(0);

/// Sets the video limit from a command-line flag (MB; 0 clears it).
pub fn set_video_limit_flag(mb: i64) {
    VIDEO_LIMIT_FLAG.store(mb.clamp(0, 16_384), Ordering::Relaxed);
}

/// The largest video (MP4, QuickTime or WebM) an upload may be, in bytes:
/// `--video-limit-mb`, else the `video_limit_mb` setting, else 500 MB.
/// Read on every upload, so a change applies at once.
pub fn video_limit_bytes(s: &Store) -> u64 {
    let flag = VIDEO_LIMIT_FLAG.load(Ordering::Relaxed);
    let mb = if flag > 0 {
        flag
    } else {
        saved(s)
            .get("video_limit_mb")
            .and_then(Value::as_i64)
            .unwrap_or(500)
            .clamp(1, 16_384)
    };
    mb as u64 * 1024 * 1024
}

/// Loads the saved limits; called when the server starts.
pub fn load_limits(s: &Store) {
    let saved = saved(s);
    let get = |k: &str| saved.get(k).and_then(Value::as_i64);
    if let Some(v) = get("sign_in_attempts") {
        SIGN_IN_ATTEMPTS.store(v, Ordering::Relaxed);
    }
    if let Some(v) = get("ai_asks_per_hour") {
        AI_ASKS_PER_HOUR.store(v, Ordering::Relaxed);
    }
    if let Some(v) = get("digest_hour") {
        DIGEST_HOUR.store(v, Ordering::Relaxed);
    }
    if let Some(v) = get("unfurls_per_hour") {
        UNFURLS_PER_HOUR.store(v, Ordering::Relaxed);
    }
}

/// Settings a command-line flag set at start, overriding what's saved.
pub fn set_flags(keys: &[&str]) {
    set_status("flags", json!(keys));
}

pub fn saved(s: &Store) -> Map<String, Value> {
    s.meta_get("admin_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

struct Field {
    key: &'static str,
    label: &'static str,
    group: &'static str,
    kind: &'static str,
    restart: bool,
    help: &'static str,
    options: &'static [(&'static str, &'static str)],
}

const FIELDS: &[Field] = &[
    Field { key: "name", label: "Server name", group: "Server", kind: "text", restart: true, help: "Shown to people signing in and on the local network.", options: &[] },
    Field { key: "public_url", label: "Public address", group: "Server", kind: "text", restart: true, help: "The address people, forges and connectors reach the server at. Empty: worked out at start.", options: &[] },
    Field { key: "writes_per_minute", label: "Writes a minute (people)", group: "Budgets", kind: "number", restart: false, help: "Events one person may send a minute; 0 for no cap. An admin can set it for one account (quotas).", options: &[] },
    Field { key: "agent_writes_per_minute", label: "Writes a minute (agents)", group: "Budgets", kind: "number", restart: false, help: "Events one agent may send a minute; 0 for no cap.", options: &[] },
    Field { key: "integration_writes_per_minute", label: "Writes a minute (integrations)", group: "Budgets", kind: "number", restart: false, help: "Writes one integration token may make a minute; 0 for no cap.", options: &[] },
    Field { key: "storage_gb", label: "Files each account keeps (GB)", group: "Budgets", kind: "number", restart: false, help: "How much of the files it uploaded one account may keep; 0 for no cap.", options: &[] },
    Field { key: "server_storage_gb", label: "Files the server keeps (GB)", group: "Budgets", kind: "number", restart: false, help: "All files together; 0: as the disk allows.", options: &[] },
    Field { key: "agent_runs_per_day", label: "Runs each agent starts a day", group: "Budgets", kind: "number", restart: false, help: "Runs one agent may start in 24 hours; 0 for no cap.", options: &[] },
    Field { key: "agent_run_minutes_per_day", label: "Minutes each agent runs a day", group: "Budgets", kind: "number", restart: false, help: "Minutes one agent's runs may run in 24 hours; 0 for no cap.", options: &[] },
    Field { key: "admin_mfa", label: "Admins' second factor", group: "Server", kind: "choice", restart: false, help: "Required: admins need an authenticator app's code (and recovery codes) before sensitive admin changes; until they turn one on, those changes are refused. Admin keys are exempt.", options: &[("optional", "Optional"), ("required", "Required")] },
    Field { key: "update_check", label: "Look for new versions", group: "Server", kind: "bool", restart: false, help: "Once a day the server asks GitHub for the latest Blastfurnace release, sending nothing about itself, and the admin page says when there's a newer one. Off: only when an admin presses Check.", options: &[] },
    Field { key: "newcomer_app_name", label: "App for newcomers", group: "Server", kind: "text", restart: false, help: "The app an invite link's page suggests to people who have none yet, such as the one your team uses. Empty: the page suggests no app.", options: &[] },
    Field { key: "newcomer_app_url", label: "Where to get it", group: "Server", kind: "text", restart: false, help: "Its download or web page (https://…).", options: &[] },
    Field { key: "dashboard_page", label: "Dashboard page", group: "Server", kind: "bool", restart: false, help: "The status page this server shows admins at /dashboard. Off: the page, its links and their sessions stop working; apps still read the same numbers through the API.", options: &[] },
    Field { key: "hidden", label: "Hidden server", group: "Server", kind: "bool", restart: false, help: "On: the server isn't announced or listed anywhere (local network, discovery table, hub, public lists, search engines). People need its address or an invite; anyone who has the address still reaches the sign-in. Certificates from public authorities name the server in public logs.", options: &[] },
    Field { key: "registration", label: "New accounts", group: "Server", kind: "choice", restart: false, help: "Who can create an account. Anyone: whoever can reach this server makes one without an invite or an admin's OK. They see who is here, and can read and join every workspace that isn't only for invited people.", options: &[("invite", "With an invite"), ("open", "Anyone")] },
    Field { key: "tailscale", label: "Tailscale", group: "Network", kind: "choice", restart: true, help: "Serve HTTPS on this machine's tailnet with Tailscale's certificate.", options: &[("auto", "When connected"), ("on", "Always (fail if it can't)"), ("off", "Off")] },
    Field { key: "tailscale_port", label: "Tailscale port", group: "Network", kind: "number", restart: true, help: "Empty: the same port as the main address.", options: &[] },
    Field { key: "bonjour", label: "Announce on the local network", group: "Network", kind: "bool", restart: true, help: "Bonjour (mDNS), so apps nearby find the server.", options: &[] },
    Field { key: "https_listen", label: "Also serve HTTPS at", group: "Network", kind: "text", restart: true, help: "address:port, such as 0.0.0.0:443, to open the server to the web. Needs a certificate given at start.", options: &[] },
    Field { key: "pq_only", label: "Post-quantum TLS only", group: "Network", kind: "bool", restart: true, help: "Refuse TLS clients that don't use post-quantum key exchange.", options: &[] },
    Field { key: "outbound_lan_allow", label: "Private hosts webhooks may reach", group: "Network", kind: "text", restart: false, help: "Webhooks, notify addresses and workflow calls reach only the internet unless their host is listed here: names, host:port or address ranges such as 10.0.0.0/8, separated by commas. Listed hosts may also use plain http (not workflow calls). Empty: none.", options: &[] },
    Field { key: "dht_peers", label: "Discovery peers", group: "Discovery", kind: "text", restart: true, help: "Blastfurnace nodes to join the discovery table through, separated by commas.", options: &[] },
    Field { key: "signpost", label: "Publish a DHT signpost", group: "Discovery", kind: "bool", restart: true, help: "Makes this server's address public on BitTorrent's DHT. Off unless you mean it.", options: &[] },
    Field { key: "upload_limit_mb", label: "Largest upload (MB)", group: "Limits", kind: "number", restart: true, help: "The biggest single request the server takes, and so the biggest file sent in one piece. 1 to 1024.", options: &[] },
    Field { key: "file_limit_mb", label: "Largest file (MB)", group: "Limits", kind: "number", restart: false, help: "The biggest file sent in pieces, such as a mail attachment (videos have their own limit). 1 to 16384; 25 unless set.", options: &[] },
    Field { key: "video_limit_mb", label: "Largest video (MB)", group: "Limits", kind: "number", restart: false, help: "The biggest screen recording (MP4, QuickTime or WebM) an upload may be; uploads stream to disk, so this needs disk, not memory. 1 to 16384.", options: &[] },
    Field { key: "sign_in_attempts", label: "Sign-in attempts per address", group: "Limits", kind: "number", restart: false, help: "Allowed every 5 minutes from one address before it has to wait.", options: &[] },
    Field { key: "ai_asks_per_hour", label: "AI answers per person per hour", group: "Limits", kind: "number", restart: false, help: "For asking the server's AI from an app.", options: &[] },
    Field { key: "unfurls_per_hour", label: "Link previews per person per hour", group: "Limits", kind: "number", restart: false, help: "Pages the server fetches for one person's link previews in an hour; previews already cached don't count.", options: &[] },
    Field { key: "digest_hour", label: "Digest hour", group: "Bellows", kind: "number", restart: false, help: "When the daily digest goes out (0 to 23, each person's own time) for people who haven't picked an hour.", options: &[] },
    Field { key: "counter_gravatar_default", label: "Counter customers use Gravatar unless they choose", group: "Counter", kind: "bool", restart: false, help: "Off: a customer has no picture until they pick one. On: customers who haven't chosen show their Gravatar, which this server fetches (sending Gravatar a hash of their address) and serves itself.", options: &[] },
    Field { key: "link_schemes", label: "App links in cards", group: "Integrations", kind: "text", restart: false, help: "Schemes besides http and https that apps open from a card without asking, separated by commas. javascript, data, file and vbscript are never allowed.", options: &[] },
    Field { key: "log_retention_days", label: "Keep encrypted logs for (days)", group: "Logs", kind: "number", restart: false, help: "Older log segments are shredded.", options: &[] },
    Field { key: "session_web_idle_hours", label: "Browser sign-in: hours unused", group: "Sessions", kind: "number", restart: false, help: "A web client's session ends after this long unused. 1 to 72.", options: &[] },
    Field { key: "session_web_days", label: "Browser sign-in: days at most", group: "Sessions", kind: "number", restart: false, help: "A web client's session ends this long after sign-in, however much it is used. 1 to 30.", options: &[] },
    Field { key: "session_app_idle_days", label: "App sign-in: days unused", group: "Sessions", kind: "number", restart: false, help: "An app's (or the command line's) session ends after this long unused. 1 to 90.", options: &[] },
    Field { key: "session_app_days", label: "App sign-in: days at most", group: "Sessions", kind: "number", restart: false, help: "An app's session ends this long after sign-in. 1 to 365.", options: &[] },
    Field { key: "session_dashboard_idle_minutes", label: "Dashboard: minutes unused", group: "Sessions", kind: "number", restart: false, help: "A dashboard session ends after this long unused. 5 to 120.", options: &[] },
    Field { key: "session_dashboard_hours", label: "Dashboard: hours at most", group: "Sessions", kind: "number", restart: false, help: "A dashboard session ends this long after its link was opened. 1 to 24.", options: &[] },
    Field { key: "reauth_minutes", label: "Password stays fresh for (minutes)", group: "Sessions", kind: "number", restart: false, help: "Sensitive admin changes (admin keys, sign-up, federation, secrets, exports) need the password typed this recently. 1 to 60.", options: &[] },
    Field { key: "automation_days", label: "Keys and tokens last (days)", group: "Sessions", kind: "number", restart: false, help: "How long a new admin key, integration token, app token or agent sign-in lasts unless asked for less. Rotate before it ends. 1 to 365.", options: &[] },
    Field { key: "automation_max_days", label: "Keys and tokens last at most (days)", group: "Sessions", kind: "number", restart: false, help: "Nobody can make a key or token that lasts longer. 1 to 365.", options: &[] },
    Field { key: "automation_overlap_minutes", label: "Old key works after rotating (minutes)", group: "Sessions", kind: "number", restart: false, help: "After a key or token is rotated the old one keeps working this long, so automation can switch. 1 to 1440.", options: &[] },
    Field { key: "anchor_default", label: "Blockchain proofs", group: "Anchoring", kind: "choice", restart: false, help: "For every space that hasn't its own setting. Every thread: each one is recorded again whenever it changed. Only a hash is ever written, never words.", options: &[("off", "Off"), ("marked", "Threads someone marks"), ("all", "Every thread")] },
    Field { key: "anchor_chain", label: "Anchor chain", group: "Anchoring", kind: "text", restart: false, help: "bch, btc, eth… The program that writes to the chain is set on the server's machine.", options: &[] },
    Field { key: "anchor_every_minutes", label: "Minutes between anchor batches", group: "Anchoring", kind: "number", restart: false, help: "", options: &[] },
    Field { key: "anchor_explorer", label: "Transaction link", group: "Anchoring", kind: "text", restart: false, help: "For chains without a built-in one, with {txid}.", options: &[] },
    Field { key: "anchor_multi_chain", label: "Anchor on a second chain as well", group: "Anchoring", kind: "bool", restart: false, help: "Writes to both chains, each on its own schedule (Algorand every 5 minutes, BCH every hour, unless set). Its programs are set on the server's machine.", options: &[] },
    Field { key: "anchor_second_chain", label: "Second chain", group: "Anchoring", kind: "text", restart: false, help: "algorand (the fast, inexpensive option) unless set.", options: &[] },
    Field { key: "anchor_second_every_minutes", label: "Minutes between anchors on the second chain", group: "Anchoring", kind: "number", restart: false, help: "", options: &[] },
];

/// The allowed range of a number setting (inclusive).
fn range(key: &str) -> (i64, i64) {
    match key {
        "tailscale_port" => (1, 65_535),
        "upload_limit_mb" => (1, 1024),
        "file_limit_mb" => (1, 16_384),
        "video_limit_mb" => (1, 16_384),
        "sign_in_attempts" => (1, 10_000),
        "ai_asks_per_hour" => (1, 100_000),
        "unfurls_per_hour" => (1, 100_000),
        "digest_hour" => (0, 23),
        "log_retention_days" => (1, 3650),
        "anchor_every_minutes" | "anchor_second_every_minutes" => (1, 10_080),
        k if crate::quotas::BUDGETS.iter().any(|b| b.0 == k) => {
            let b = crate::quotas::BUDGETS
                .iter()
                .find(|b| b.0 == k)
                .expect("found");
            (0, b.2)
        }
        k => match crate::sessions::setting(k) {
            Some(st) => (st.min, st.max),
            None => (0, 1_000_000),
        },
    }
}

fn current(srv: &crate::Server, s: &Store, key: &str) -> Result<Value> {
    let saved = saved(s);
    let net = status_of("startup");
    let pick = |k: &str, live: Value| saved.get(k).cloned().unwrap_or(live);
    Ok(match key {
        "name" => pick(key, json!(srv.config.name)),
        "public_url" => pick(key, json!(srv.config.public_url)),
        "registration" => json!(if srv.open_registration() {
            "open"
        } else {
            "invite"
        }),
        "hidden" => json!(srv.hidden()),
        "tailscale" => pick(key, net.get("tailscale").cloned().unwrap_or(json!("auto"))),
        "tailscale_port" => pick(
            key,
            net.get("tailscale_port").cloned().unwrap_or(Value::Null),
        ),
        "bonjour" => pick(key, net.get("bonjour").cloned().unwrap_or(json!(true))),
        "https_listen" => pick(key, net.get("https_listen").cloned().unwrap_or(json!(""))),
        "pq_only" => pick(key, net.get("pq_only").cloned().unwrap_or(json!(false))),
        "dht_peers" => pick(key, json!(srv.config.dht_peers.join(", "))),
        "signpost" => pick(key, json!(srv.config.signpost)),
        "link_schemes" => json!(crate::integrations::link_schemes(s).join(", ")),
        "outbound_lan_allow" => json!(crate::outbound::Lan::of(s).to_text()),
        "counter_gravatar_default" => json!(crate::avatars::gravatar_default(s)),
        "dashboard_page" => json!(crate::dashboard::page_on(s)),
        "update_check" => json!(crate::upkeep::check_on(s)),
        "newcomer_app_name" | "newcomer_app_url" => saved.get(key).cloned().unwrap_or(json!("")),
        k if crate::quotas::BUDGETS.iter().any(|b| b.0 == k) => {
            json!(crate::quotas::default_of(s, k))
        }
        "admin_mfa" => json!(if crate::mfa::required_for_admins(s) {
            "required"
        } else {
            "optional"
        }),
        "log_retention_days" => json!(crate::logs::retention_days(s)),
        "upload_limit_mb" => pick(key, json!(4)),
        "file_limit_mb" => json!(file_limit_bytes(s) / (1024 * 1024)),
        "video_limit_mb" => json!(video_limit_bytes(s) / (1024 * 1024)),
        "sign_in_attempts" => json!(sign_in_attempts()),
        "ai_asks_per_hour" => json!(ai_asks_per_hour()),
        "unfurls_per_hour" => json!(unfurls_per_hour()),
        "digest_hour" => json!(digest_hour()),
        "anchor_default" => json!(crate::proof_switch::default_mode(s)?.as_str()),
        "anchor_chain" => json!(crate::anchor::config(s)?.chain),
        "anchor_every_minutes" => json!(crate::anchor::config(s)?.every_minutes),
        "anchor_explorer" => json!(crate::anchor::config(s)?.explorer),
        "anchor_multi_chain" => json!(crate::anchor::config(s)?.multi_chain),
        "anchor_second_chain" => json!(
            crate::anchor::config(s)?
                .second
                .unwrap_or_else(crate::anchor::algorand)
                .chain
        ),
        "anchor_second_every_minutes" => json!(
            crate::anchor::config(s)?
                .second
                .unwrap_or_else(crate::anchor::algorand)
                .every_minutes
        ),
        k if crate::sessions::setting(k).is_some() => crate::sessions::current(s, k),
        _ => Value::Null,
    })
}

pub fn settings(srv: &crate::Server, s: &Store) -> Result<Value> {
    let flags = flags();
    let mut out = vec![];
    for f in FIELDS {
        if crate::hosting::locked(f.key) {
            continue;
        }
        let mut v = json!({
            "key": f.key, "label": f.label, "group": f.group, "kind": f.kind,
            "value": current(srv, s, f.key)?, "restart": f.restart,
            "default": default_of(f.key),
        });
        if flags.iter().any(|k| k == f.key) {
            v["flag"] = json!(true);
        }
        let why = confirm(srv, s, f.key)?;
        if !why.is_null() {
            v["confirm"] = why;
        }
        if f.kind == "number" {
            let (min, max) = range(f.key);
            v["min"] = json!(min);
            v["max"] = json!(max);
            v["step"] = json!(1);
        }
        if !f.help.is_empty() {
            v["help"] = json!(f.help);
        }
        if !f.options.is_empty() {
            v["options"] = json!(f
                .options
                .iter()
                .map(|(v, l)| json!({"value": v, "label": l}))
                .collect::<Vec<_>>());
        }
        out.push(v);
    }
    Ok(json!({"settings": out}))
}

/// The app an invite link's page suggests to newcomers: `{name, url}`, or
/// null where an admin named none.
pub fn newcomer_app(s: &Store) -> Value {
    let saved = saved(s);
    let get = |k: &str| {
        saved
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let (name, url) = (get("newcomer_app_name"), get("newcomer_app_url"));
    if name.is_empty() || !url.starts_with("https://") {
        return Value::Null;
    }
    json!({"name": name, "url": url})
}

/// A setting's value when nobody has set it: what the server uses with
/// nothing saved and no flag given at start.
pub fn default_of(key: &str) -> Value {
    if let Some(b) = crate::quotas::BUDGETS.iter().find(|b| b.0 == key) {
        return json!(b.1);
    }
    if let Some(st) = crate::sessions::setting(key) {
        return json!(st.default);
    }
    let algorand = crate::anchor::algorand();
    let anchor = crate::anchor::Config::default();
    match key {
        "name" => json!("Blastfurnace"),
        "registration" => json!("invite"),
        "tailscale" => json!("auto"),
        "bonjour" | "dashboard_page" => json!(true),
        "tailscale_port" => Value::Null,
        "pq_only" | "signpost" | "hidden" | "counter_gravatar_default" | "update_check" => {
            json!(false)
        }
        "admin_mfa" => json!("optional"),
        "link_schemes" => json!(blastfurnace_proto::links::DEFAULT_LINK_SCHEMES.join(", ")),
        "upload_limit_mb" => json!(4),
        "file_limit_mb" => json!(25),
        "video_limit_mb" => json!(500),
        "sign_in_attempts" => json!(20),
        "ai_asks_per_hour" => json!(60),
        "unfurls_per_hour" => json!(120),
        "digest_hour" => json!(9),
        "log_retention_days" => json!(90),
        "anchor_default" => json!("marked"),
        "anchor_chain" => json!(anchor.chain),
        "anchor_every_minutes" => json!(anchor.every_minutes),
        "anchor_explorer" => json!(anchor.explorer),
        "anchor_multi_chain" => json!(anchor.multi_chain),
        "anchor_second_chain" => json!(algorand.chain),
        "anchor_second_every_minutes" => json!(algorand.every_minutes),
        // public_url, https_listen, outbound_lan_allow, dht_peers.
        _ => json!(""),
    }
}

/// Why putting `key` back to its default needs a second look: it may cut
/// off the way this admin reached the server (`host`, from the request),
/// or sign people out. `None`: nothing to say.
pub fn restore_warning(
    srv: &crate::Server,
    s: &Store,
    key: &str,
    host: &str,
) -> Result<Option<String>> {
    let now = current(srv, s, key)?;
    let def = default_of(key);
    if now == def {
        return Ok(None);
    }
    let host = host.trim().to_ascii_lowercase();
    let port_of = |h: &str| h.rsplit_once(':').map(|(_, p)| p.to_string());
    Ok(match key {
        "https_listen" => {
            let at = now.as_str().unwrap_or("");
            let same = port_of(at).is_some() && port_of(at) == port_of(&host);
            Some(if same {
                format!("You're connected through {at}. After the next start the server stops answering there, and you'd need another way in.")
            } else {
                format!("After the next start the server stops answering at {at}.")
            })
        }
        "public_url" => {
            let url = now.as_str().unwrap_or("");
            let theirs = url
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split('/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            Some(if !theirs.is_empty() && (theirs == host || theirs.split(':').next() == host.split(':').next()) {
                format!("You reached the server at {url}. After the next start it works out its address by itself, and invites, apps and connectors made for {url} may stop reaching it.")
            } else {
                format!("Invites, apps and connectors made for {url} may stop reaching the server after the next start.")
            })
        }
        "tailscale" if host.ends_with(".ts.net") || host.starts_with("100.") => {
            Some("You're connected over Tailscale; check that it still answers there after the next start.".into())
        }
        k if crate::sessions::setting(k).is_some()
            && now.as_i64().unwrap_or(0) > def.as_i64().unwrap_or(0) =>
        {
            Some("The default is shorter than now: sign-ins, keys or tokens older than it end, which may sign you out.".into())
        }
        _ => None,
    })
}

/// Puts settings back to their defaults (a flag given at start still wins
/// over them). Each one is checked and audited as a change is.
pub fn restore(srv: &crate::Server, s: &Store, actor: &str, keys: &[String]) -> Result<Value> {
    let mut restart = false;
    for k in keys {
        let f = FIELDS
            .iter()
            .find(|f| f.key == k)
            .with_context(|| format!("invalid: no setting {k}"))?;
        ensure!(!crate::hosting::locked(k), "{}", crate::hosting::LOCKED_WHY);
        let def = default_of(k);
        if current(srv, s, k)? != def {
            let mut one = Map::new();
            one.insert(k.clone(), def);
            let r = set_settings(srv, s, actor, &one)?;
            restart |= r["restart_needed"] == true;
        }
        // Follow the default from now on, rather than keep its value.
        let mut saved = saved(s);
        if saved.remove(k.as_str()).is_some() {
            s.meta_set("admin_settings", &Value::Object(saved).to_string())?;
            restart |= f.restart;
        }
        db::audit(s, actor, "setting_restored", k)?;
    }
    crate::sessions::load(s);
    load_limits(s);
    Ok(json!({"restart_needed": restart}))
}

fn as_text(v: &Value) -> Result<String> {
    Ok(match v {
        Value::String(s) => s.trim().to_string(),
        Value::Null => String::new(),
        Value::Number(n) => n.to_string(),
        _ => bail!("invalid: expected text"),
    })
}

pub fn set_settings(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    values: &Map<String, Value>,
) -> Result<Value> {
    let mut saved = saved(s);
    let mut restart = false;
    let mut anchor = crate::anchor::config(s)?;
    let mut anchor_changed = false;
    for (k, v) in values {
        let f = FIELDS
            .iter()
            .find(|f| f.key == k)
            .with_context(|| format!("invalid: no setting {k}"))?;
        ensure!(!crate::hosting::locked(k), "{}", crate::hosting::LOCKED_WHY);
        if current(srv, s, k)? == *v {
            continue;
        }
        let clean = match f.kind {
            "bool" => json!(v
                .as_bool()
                .with_context(|| format!("invalid: {k} is true or false"))?),
            "number" => match v {
                Value::Null => Value::Null,
                Value::String(t) if t.trim().is_empty() => Value::Null,
                _ => {
                    let n = v
                        .as_i64()
                        .or_else(|| v.as_str().and_then(|t| t.trim().parse().ok()))
                        .with_context(|| format!("invalid: {k} is a number"))?;
                    let (lo, hi) = range(k);
                    ensure!((lo..=hi).contains(&n), "invalid: {k} is {lo} to {hi}");
                    json!(n)
                }
            },
            "choice" => {
                let t = as_text(v)?;
                ensure!(
                    f.options.iter().any(|(o, _)| *o == t),
                    "invalid: {k} is one of {}",
                    f.options.iter().map(|o| o.0).collect::<Vec<_>>().join(", ")
                );
                json!(t)
            }
            _ => {
                let t = as_text(v)?;
                let max = if k == crate::outbound::LAN_SETTING {
                    4000
                } else {
                    500
                };
                ensure!(t.len() <= max, "invalid: {k} is too long");
                json!(t)
            }
        };
        match k.as_str() {
            "public_url" => {
                let t = clean.as_str().unwrap_or("");
                ensure!(
                    t.is_empty() || t.starts_with("https://") || t.starts_with("http://"),
                    "invalid: public_url starts with https://"
                );
            }
            "newcomer_app_url" => {
                let t = clean.as_str().unwrap_or("");
                ensure!(
                    t.is_empty()
                        || (t.starts_with("https://") && !t.contains(['"', '<', '>', ' '])),
                    "invalid: newcomer_app_url is an https:// address"
                );
                saved.insert(k.clone(), clean.clone());
            }
            "newcomer_app_name" => {
                ensure!(
                    clean.as_str().unwrap_or("").chars().count() <= 60,
                    "invalid: newcomer_app_name is 60 characters at most"
                );
                saved.insert(k.clone(), clean.clone());
            }
            "https_listen" => {
                let t = clean.as_str().unwrap_or("");
                ensure!(
                    t.is_empty() || t.parse::<std::net::SocketAddr>().is_ok(),
                    "invalid: https_listen is address:port"
                );
            }
            "name" => ensure!(
                !clean.as_str().unwrap_or("").is_empty(),
                "invalid: the server needs a name"
            ),
            "log_retention_days" => {
                let n = clean.as_i64().unwrap_or(90);
                ensure!((1..=3650).contains(&n), "invalid: keep logs 1 to 3650 days");
                s.meta_set("log_retention_days", &n.to_string())?;
            }
            "link_schemes" => {
                let list = crate::integrations::parse_schemes(clean.as_str().unwrap_or(""))?;
                saved.insert(k.clone(), json!(list.join(", ")));
            }
            "outbound_lan_allow" => {
                let lan = crate::outbound::Lan::parse(clean.as_str().unwrap_or(""))?;
                saved.insert(k.clone(), json!(lan.to_text()));
            }
            "upload_limit_mb" => {
                let n = clean.as_i64().unwrap_or(4);
                ensure!((1..=1024).contains(&n), "invalid: uploads are 1 to 1024 MB");
            }
            "file_limit_mb" => {
                let n = clean.as_i64().context("invalid: a number is needed")?;
                ensure!(
                    (1..=16_384).contains(&n),
                    "invalid: files are 1 to 16384 MB"
                );
                saved.insert(k.clone(), json!(n));
            }
            "video_limit_mb" => {
                let n = clean.as_i64().context("invalid: a number is needed")?;
                ensure!(
                    (1..=16_384).contains(&n),
                    "invalid: videos are 1 to 16384 MB"
                );
                saved.insert(k.clone(), json!(n));
            }
            "sign_in_attempts" | "ai_asks_per_hour" | "unfurls_per_hour" | "digest_hour" => {
                let n = clean.as_i64().context("invalid: a number is needed")?;
                let (lo, hi, cell) = match k.as_str() {
                    "sign_in_attempts" => (1, 10_000, &SIGN_IN_ATTEMPTS),
                    "ai_asks_per_hour" => (1, 100_000, &AI_ASKS_PER_HOUR),
                    "unfurls_per_hour" => (1, 100_000, &UNFURLS_PER_HOUR),
                    _ => (0, 23, &DIGEST_HOUR),
                };
                ensure!((lo..=hi).contains(&n), "invalid: {k} is {lo} to {hi}");
                cell.store(n, Ordering::Relaxed);
                saved.insert(k.clone(), json!(n));
            }
            k if crate::quotas::BUDGETS.iter().any(|b| b.0 == k) => {
                saved.insert(k.to_string(), clean.clone());
            }
            "registration" | "hidden" => {
                saved.insert(k.clone(), clean.clone());
            }
            "counter_gravatar_default" | "dashboard_page" | "admin_mfa" | "update_check" => {
                saved.insert(k.clone(), clean.clone());
            }
            k if crate::sessions::setting(k).is_some() => {
                saved.insert(k.to_string(), clean.clone());
            }
            "anchor_default" => {
                let mode = clean
                    .as_str()
                    .and_then(blastfurnace_proto::ProofMode::parse)
                    .context("invalid: anchor_default is off, marked or all")?;
                crate::proof_switch::set_default(s, actor, mode)?;
            }
            "anchor_chain" => {
                anchor.chain = clean.as_str().unwrap_or("bch").to_string();
                anchor_changed = true;
            }
            "anchor_every_minutes" => {
                anchor.every_minutes = clean.as_i64().unwrap_or(60).max(1) as u64;
                anchor_changed = true;
            }
            "anchor_explorer" => {
                anchor.explorer = clean.as_str().unwrap_or("").to_string();
                anchor_changed = true;
            }
            "anchor_multi_chain" => {
                anchor.multi_chain = clean.as_bool().unwrap_or(false);
                anchor_changed = true;
            }
            "anchor_second_chain" => {
                let mut c = anchor
                    .second
                    .clone()
                    .unwrap_or_else(crate::anchor::algorand);
                c.chain = clean.as_str().unwrap_or("algorand").to_string();
                anchor.second = Some(c);
                anchor_changed = true;
            }
            "anchor_second_every_minutes" => {
                let mut c = anchor
                    .second
                    .clone()
                    .unwrap_or_else(crate::anchor::algorand);
                c.every_minutes = clean.as_i64().unwrap_or(5).max(1) as u64;
                anchor.second = Some(c);
                anchor_changed = true;
            }
            _ => {}
        }
        if f.restart {
            saved.insert(k.clone(), clean.clone());
            restart = true;
        }
        db::audit(
            s,
            actor,
            "setting_changed",
            &format!("{k} = {}", crate::forge::clip(&clean.to_string(), 120)),
        )?;
    }
    if anchor_changed {
        crate::anchor::set_config(s, &anchor)?;
    }
    s.meta_set("admin_settings", &Value::Object(saved).to_string())?;
    // At once, unless a flag given at start decides.
    let flags = flags();
    let live = |k: &str| values.get(k).filter(|_| !flags.iter().any(|f| f == k));
    if let Some(v) = live("registration") {
        srv.set_open_registration(v == "open");
    }
    if let Some(v) = live("hidden") {
        srv.set_hidden(v == true);
    }
    crate::sessions::load(s);
    Ok(json!({"restart_needed": restart}))
}

/// What an admin should know before a setting takes a value: `{value: why}`,
/// or null.
fn confirm(srv: &crate::Server, s: &Store, key: &str) -> Result<Value> {
    Ok(match key {
        "registration" => {
            let mut why = String::from("Whoever can reach this server can then make an account, without an invite or your OK, and see who is here.");
            let open = s.joinable_spaces("")?;
            if open.is_empty() {
                why.push_str(" Every workspace here is only for invited people, so they get into none by themselves.");
            } else {
                let names: Vec<String> = open
                    .iter()
                    .take(5)
                    .map(|x| format!("“{}”", x.name))
                    .collect();
                let more = open.len() - names.len();
                why.push_str(&format!(
                    " They can read and join {}{}.",
                    names.join(", "),
                    if more > 0 {
                        format!(" and {more} more")
                    } else {
                        String::new()
                    }
                ));
            }
            if !srv.limits.borrow().is_empty() {
                why.push_str(
                    " Someone whose account you limited could make a second one without the limit.",
                );
            }
            json!({"open": why})
        }
        crate::unlisted::SETTING => {
            json!({"true": crate::unlisted::notes(srv, s)?.join(" ")})
        }
        _ => Value::Null,
    })
}

fn flags() -> Vec<String> {
    serde_json::from_value(status_of("flags")).unwrap_or_default()
}

// MARK: admin keys

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

/// Makes an admin key for `account` (a server admin). Shown once. It ends
/// at `expires` (ms since 1970) or after the automation lifetime, never
/// past the server's maximum (`sessions`).
pub fn create_key(s: &Store, account: &str, name: &str, expires: Option<i64>) -> Result<Value> {
    ensure!(
        db::is_admin(s, account)?,
        "forbidden: server admins make admin keys"
    );
    let name: String = name.trim().chars().take(60).collect();
    ensure!(!name.is_empty(), "invalid: name the key (who holds it)");
    let now = now_ms();
    let until = crate::sessions::automation_expiry(&crate::sessions::policy(), now, expires)?;
    let key = format!("{KEY_PREFIX}{}", db::random_token());
    let id = new_id("ak");
    s.conn().execute(
        "INSERT INTO srv_admin_keys(id, hash, name, account, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, sha(&key), name, account, now, until],
    )?;
    db::audit(s, account, "admin_key_created", &format!("{id} {name}"))?;
    Ok(json!({"id": id, "name": name, "key": key, "expires_at": until}))
}

/// A new key in place of admin key `id`, for the automation lifetime; the
/// old one keeps working for the overlap (an hour unless changed), so a
/// supervisor can switch without a gap. Shown once.
pub fn rotate_key_at(s: &Store, actor: &str, id: &str, now: i64) -> Result<Value> {
    let (name, hash): (String, String) = s
        .conn()
        .query_row(
            "SELECT name, hash FROM srv_admin_keys WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such admin key")?;
    let p = crate::sessions::policy();
    let key = format!("{KEY_PREFIX}{}", db::random_token());
    let until = crate::sessions::automation_expiry(&p, now, None)?;
    s.conn().execute(
        "UPDATE srv_admin_keys SET hash = ?2, prev_hash = ?3, prev_until = MIN(?4, COALESCE(expires_at, ?4)),
           expires_at = ?5, created_at = ?6 WHERE id = ?1",
        params![id, sha(&key), hash, now + p.overlap, until, now],
    )?;
    db::audit(s, actor, "admin_key_rotated", &format!("{id} {name}"))?;
    Ok(
        json!({"id": id, "name": name, "key": key, "expires_at": until, "old_ends_at": now + p.overlap}),
    )
}

pub fn list_keys(s: &Store) -> Result<Value> {
    let now = now_ms();
    let mut q = s.conn().prepare(
        "SELECT id, name, account, created_at, last_used, expires_at FROM srv_admin_keys ORDER BY created_at",
    )?;
    let v: Vec<Value> = q
        .query_map([], |r| {
            let (made, exp): (i64, Option<i64>) = (r.get(3)?, r.get(5)?);
            let mut v = json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "account": r.get::<_, String>(2)?,
                      "created_at": made, "last_used": r.get::<_, Option<i64>>(4)?});
            if let Some(e) = exp {
                if let (Some(o), Value::Object(m)) = (v.as_object_mut(), crate::sessions::expiry_json(now, made, e)) {
                    o.extend(m);
                }
            }
            Ok(v)
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn revoke_key(s: &Store, actor: &str, id: &str) -> Result<()> {
    let n = s
        .conn()
        .execute("DELETE FROM srv_admin_keys WHERE id = ?1", [id])?;
    ensure!(n == 1, "no such admin key");
    db::audit(s, actor, "admin_key_revoked", id)
}

/// The admin an admin key acts as, if it's live and they're still an admin.
pub fn key_account(s: &Store, key: &str) -> Result<Option<String>> {
    Ok(key_at(s, key, now_ms())?.map(|(_, a)| a))
}

/// `(id, account)` of a live admin key at `now`: unexpired, or the key it
/// replaced, during the overlap.
pub fn key_at(s: &Store, key: &str, now: i64) -> Result<Option<(String, String)>> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT id, account FROM srv_admin_keys
             WHERE (hash = ?1 AND (expires_at IS NULL OR expires_at > ?2))
                OR (prev_hash = ?1 AND prev_until > ?2)",
            params![sha(key), now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, account)) = row else {
        return Ok(None);
    };
    if !db::is_admin(s, &account)? {
        return Ok(None);
    }
    s.conn().execute(
        "UPDATE srv_admin_keys SET last_used = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(Some((id, account)))
}

/// Admin keys reach `/v1/admin/…` and nothing else.
pub async fn keys_only_for_admin(req: Request, next: Next) -> Response {
    if bearer_is_key(req.headers()) && !req.uri().path().starts_with("/v1/admin/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "forbidden: admin keys reach /v1/admin/ only"})),
        )
            .into_response();
    }
    next.run(req).await
}

// MARK: HTTP

pub(crate) async fn admin(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = auth(srv, h).await?;
    let s2 = srv.clone();
    let acct = a.account.clone();
    let ok = blocking(move || s2.with_store(|s| db::is_admin(s, &acct))).await?;
    if !ok {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

async fn health_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            let sizes = sizes(s2.config.data_dir.as_deref());
            s2.with_store(|s| health(&s2, s, sizes))
        })
        .await?,
    ))
}

async fn settings_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| settings(&s2, s))).await?,
    ))
}

#[derive(Deserialize)]
struct SetB {
    values: Map<String, Value>,
}

async fn set_settings_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<SetB>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    // A key can't lengthen its own life, or anyone's sign-in: a stolen one
    // would, and nobody types a password for a key.
    if bearer_is_key(&h)
        && b.values
            .keys()
            .any(|k| crate::sessions::setting(k).is_some())
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: an admin key can't change how long sessions, keys and tokens last".into(),
        ));
    }
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| set_settings(&s2, s, &a, &b.values))).await?,
    ))
}

#[derive(Deserialize)]
struct LogQ {
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    since: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    path: Option<String>,
}

async fn logs_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<LogQ>) -> ApiResult {
    admin(&srv, &h).await?;
    Ok(Json(logs(q.level.as_deref(), q.since, q.limit)))
}

async fn segments_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<LogQ>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    let dir = srv
        .config
        .data_dir
        .clone()
        .context("the server has no data folder")?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| match &q.path {
                None => Ok(json!(crate::logs::list(&dir)?)),
                Some(p) => {
                    db::audit(s, &a, "log_read", p)?;
                    crate::logs::read(&dir, s, &s2.bot.key, p)
                }
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct KeyB {
    name: String,
    /// When it ends (ms since 1970); default: the automation lifetime.
    #[serde(default)]
    expires: Option<i64>,
}

async fn keys_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list_keys(s))).await?,
    ))
}

async fn create_key_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<KeyB>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    if bearer_is_key(&h) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: an admin key can't make another".into(),
        ));
    }
    Ok(Json(
        blocking(move || srv.with_store(|s| create_key(s, &a, &b.name, b.expires))).await?,
    ))
}

/// `POST /v1/admin/keys/{id}/rotate`: an admin (with a fresh password),
/// or the key itself, rotates it.
async fn rotate_key_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    let own = crate::bearer(&h).filter(|t| t.starts_with(KEY_PREFIX));
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let now = now_ms();
                if let Some(k) = own {
                    let mine = key_at(s, &k, now)?.is_some_and(|(kid, _)| kid == id);
                    ensure!(mine, "forbidden: an admin key rotates only itself");
                    // Not the old key during its overlap: it would live on.
                    let current: bool = s.conn().query_row(
                        "SELECT hash = ?2 FROM srv_admin_keys WHERE id = ?1",
                        params![id, sha(&k)],
                        |r| r.get(0),
                    )?;
                    ensure!(
                        current,
                        "forbidden: this key was rotated already; use its new one"
                    );
                }
                rotate_key_at(s, &a, &id, now)
            })
        })
        .await?,
    ))
}

async fn revoke_key_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    blocking(move || srv.with_store(|s| revoke_key(s, &a, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

pub(crate) fn bearer_is_key(h: &HeaderMap) -> bool {
    crate::bearer(h).is_some_and(|t| t.starts_with(KEY_PREFIX))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/health", get(health_route))
        .route(
            "/v1/admin/settings",
            get(settings_route).put(set_settings_route),
        )
        .route("/v1/admin/logs", get(logs_route))
        .route("/v1/admin/logs/segments", get(segments_route))
        .route("/v1/admin/keys", get(keys_route).post(create_key_route))
        .route("/v1/admin/keys/{id}", delete(revoke_key_route))
        .route("/v1/admin/keys/{id}/rotate", post(rotate_key_route))
}
