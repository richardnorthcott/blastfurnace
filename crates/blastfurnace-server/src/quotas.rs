// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Resource budgets (feature `quotas`): how much of the server one
//! account, agent, integration or the whole server may use, so one of them
//! can't crowd out the rest by accident or on purpose.
//!
//! | Budget | Default | For |
//! | --- | --- | --- |
//! | `writes_per_minute` | 3000 | each person: events signed and sent |
//! | `agent_writes_per_minute` | 6000 | each agent account |
//! | `integration_writes_per_minute` | 60 | each integration token |
//! | `storage_gb` | 50 | each account: files it uploaded and still kept |
//! | `server_storage_gb` | 0 (no cap but the disk) | every file on the server |
//! | `agent_runs_per_day` | 0 (no cap) | each agent: runs started in 24 hours |
//! | `agent_run_minutes_per_day` | 0 (no cap) | each agent: minutes its runs ran in 24 hours |
//!
//! The defaults are server settings (Settings ▸ Budgets). A server admin
//! can set any of them for one account, agent or integration
//! (`PUT /v1/admin/quotas {subject, key, value}`, `value: null` to go back
//! to the default), which is how a busy agent gets more and a noisy
//! integration less. 0 means no cap. An answer over a budget is 429
//! `slow down: …` with `code: quota_exceeded`; storage answers 413. The
//! per-space limits for guests and the AI asks per hour stay as they
//! were.

use crate::{blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Op, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_quotas(
    subject TEXT NOT NULL,
    key TEXT NOT NULL,
    value INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(subject, key)
);
"#;

/// Each budget: key, default, highest value, what it's for.
pub const BUDGETS: &[(&str, i64, i64, &str)] = &[
    (
        "writes_per_minute",
        3000,
        100_000,
        "Events one person may send a minute",
    ),
    (
        "agent_writes_per_minute",
        6000,
        100_000,
        "Events one agent may send a minute",
    ),
    (
        "integration_writes_per_minute",
        60,
        100_000,
        "Writes one integration token may make a minute",
    ),
    (
        "storage_gb",
        50,
        100_000,
        "Files one account may keep, in GB",
    ),
    (
        "server_storage_gb",
        0,
        1_000_000,
        "Files the whole server may keep, in GB (0: as the disk allows)",
    ),
    (
        "agent_runs_per_day",
        0,
        100_000,
        "Runs one agent may start in 24 hours (0: no cap)",
    ),
    (
        "agent_run_minutes_per_day",
        0,
        1_440_000,
        "Minutes one agent's runs may run in 24 hours (0: no cap)",
    ),
];

const GB: i64 = 1024 * 1024 * 1024;
const DAY: i64 = 86_400_000;

fn budget(key: &str) -> Result<&'static (&'static str, i64, i64, &'static str)> {
    BUDGETS
        .iter()
        .find(|b| b.0 == key)
        .with_context(|| format!("invalid: no budget {key:?}"))
}

/// The server-wide value of a budget (its setting, else the default).
pub fn default_of(s: &Store, key: &str) -> i64 {
    let Ok(b) = budget(key) else { return 0 };
    crate::admin::saved(s)
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(b.1)
        .clamp(0, b.2)
}

/// A budget for one subject: its own value if an admin set one, else the
/// server's. 0 is no cap.
pub fn limit(s: &Store, key: &str, subject: &str) -> Result<i64> {
    let own: Option<i64> = s
        .conn()
        .query_row(
            "SELECT value FROM srv_quotas WHERE subject = ?1 AND key = ?2",
            params![subject, key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(own.unwrap_or_else(|| default_of(s, key)))
}

// MARK: rates

/// Counts in a sliding minute, per key: (window start, count).
static RATES: Mutex<Option<HashMap<String, (i64, i64)>>> = Mutex::new(None);

/// Spends `n` of a per-minute budget; refuses when it would go over.
fn spend_rate(key: &str, n: i64, cap: i64, what: &str) -> Result<()> {
    if cap <= 0 {
        return Ok(());
    }
    let now = now_ms();
    let mut g = RATES.lock().map_err(|_| anyhow::anyhow!("quotas"))?;
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 20_000 {
        m.retain(|_, (t, _)| now - *t < 60_000);
    }
    let e = m.entry(key.to_string()).or_insert((now, 0));
    if now - e.0 >= 60_000 {
        *e = (now, 0);
    }
    ensure!(
        e.1 + n <= cap,
        "slow down: quota: {what} may send {cap} a minute; wait a little"
    );
    e.1 += n;
    Ok(())
}

/// Before applying a batch of events from an account.
pub fn charge_writes(s: &Store, account: &str, n: usize) -> Result<()> {
    let agent = s.account(account)?.is_some_and(|a| a.agent);
    let key = if agent {
        "agent_writes_per_minute"
    } else {
        "writes_per_minute"
    };
    let cap = limit(s, key, account)?;
    spend_rate(
        &format!("w:{account}"),
        n as i64,
        cap,
        if agent { "this agent" } else { "you" },
    )
}

/// One write by an integration token.
pub fn charge_integration(s: &Store, integration: &str) -> Result<()> {
    let cap = limit(s, "integration_writes_per_minute", integration)?;
    spend_rate(&format!("i:{integration}"), 1, cap, "this integration")
}

// MARK: storage

/// Bytes of files an account uploaded that the server still keeps.
pub fn stored_by(s: &Store, account: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT coalesce(sum(size), 0) FROM srv_att_files WHERE uploader = ?1",
        [account],
        |r| r.get(0),
    )?)
}

fn stored_all(s: &Store) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT coalesce(sum(size), 0) FROM srv_att_files",
        [],
        |r| r.get(0),
    )?)
}

/// Before taking `adding` more bytes of files from an account.
pub fn check_storage(s: &Store, account: &str, adding: i64) -> Result<()> {
    let cap = limit(s, "storage_gb", account)?;
    if cap > 0 {
        let used = stored_by(s, account)?;
        ensure!(
            used + adding <= cap * GB,
            "too large: quota: your files take {:.1} GB of the {cap} GB you may keep; delete some, or ask an admin for more",
            used as f64 / GB as f64
        );
    }
    let all = default_of(s, "server_storage_gb");
    if all > 0 {
        ensure!(
            stored_all(s)? + adding <= all * GB,
            "too large: quota: the server keeps as many files as its admins allow ({all} GB); ask an admin"
        );
    }
    Ok(())
}

// MARK: agent runs

/// Runs an agent started in the last 24 hours, and the minutes they ran
/// in that time (a run still going counts up to now).
pub fn agent_use(s: &Store, agent: &str, now: i64) -> Result<(i64, i64)> {
    let since = now - DAY;
    let (runs, ms): (i64, i64) = s.conn().query_row(
        "SELECT
            (SELECT count(*) FROM runs WHERE agent = ?1 AND created_at > ?2),
            coalesce((SELECT sum(max(0,
                (CASE WHEN state IN ('queued', 'running', 'waiting', 'paused') THEN ?3 ELSE updated_at END)
                - max(created_at, ?2))) FROM runs WHERE agent = ?1 AND (updated_at > ?2 OR state IN ('queued', 'running', 'waiting', 'paused'))), 0)",
        params![agent, since, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((runs, ms / 60_000))
}

/// For an event that would start a new run: the agent must have runs and
/// minutes left today.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    let Op::RunSet { run, agent, .. } = &ev.event.op else {
        return Ok(());
    };
    let exists: bool = s
        .conn()
        .query_row("SELECT 1 FROM runs WHERE id = ?1", [run], |_| Ok(()))
        .optional()?
        .is_some();
    if exists {
        return Ok(());
    }
    let (runs, minutes) = agent_use(s, agent, now_ms())?;
    let cap = limit(s, "agent_runs_per_day", agent)?;
    ensure!(
        cap == 0 || runs < cap,
        "slow down: quota: this agent started {runs} runs in the last 24 hours, its limit; ask an admin for more"
    );
    let cap = limit(s, "agent_run_minutes_per_day", agent)?;
    ensure!(
        cap == 0 || minutes < cap,
        "slow down: quota: this agent's runs used {minutes} of its {cap} minutes in the last 24 hours; ask an admin for more"
    );
    Ok(())
}

// MARK: admin

/// What a subject (an account, agent or integration id) may use, what it
/// uses, and which budgets are its own.
pub fn report(s: &Store, subject: Option<&str>) -> Result<Value> {
    let defaults: Vec<Value> = BUDGETS
        .iter()
        .map(|(k, d, max, what)| json!({"key": k, "value": default_of(s, k), "default": d, "max": max, "what": what}))
        .collect();
    let mut out = json!({"defaults": defaults, "server_storage_bytes": stored_all(s)?});
    let mut q = s.conn().prepare(
        "SELECT subject, key, value, set_by, at FROM srv_quotas WHERE ?1 IS NULL OR subject = ?1 ORDER BY subject, key",
    )?;
    let own: Vec<Value> = q
        .query_map([subject], |r| {
            Ok(json!({"subject": r.get::<_, String>(0)?, "key": r.get::<_, String>(1)?,
                      "value": r.get::<_, i64>(2)?, "set_by": r.get::<_, String>(3)?, "at": r.get::<_, i64>(4)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    out["set"] = json!(own);
    if let Some(sub) = subject {
        let mut used = json!({"storage_bytes": stored_by(s, sub)?});
        if s.account(sub)?.is_some_and(|a| a.agent) {
            let (runs, minutes) = agent_use(s, sub, now_ms())?;
            used["runs_today"] = json!(runs);
            used["run_minutes_today"] = json!(minutes);
        }
        out["used"] = used;
        out["limits"] = json!(BUDGETS
            .iter()
            .map(|(k, ..)| Ok((k.to_string(), json!(limit(s, k, sub)?))))
            .collect::<Result<serde_json::Map<String, Value>>>()?);
    }
    Ok(out)
}

/// Sets (or, with `None`, clears) one subject's own budget.
pub fn set(s: &Store, actor: &str, subject: &str, key: &str, value: Option<i64>) -> Result<Value> {
    let b = budget(key)?;
    ensure!(
        key != "server_storage_gb",
        "invalid: server_storage_gb is for the whole server; change it in the settings"
    );
    let known = s.account(subject)?.is_some()
        || s.conn()
            .query_row(
                "SELECT 1 FROM srv_integrations WHERE id = ?1",
                [subject],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some();
    ensure!(known, "not found: no such account, agent or integration");
    match value {
        Some(v) => {
            ensure!((0..=b.2).contains(&v), "invalid: {key} is 0 to {}", b.2);
            s.conn().execute(
                "INSERT INTO srv_quotas(subject, key, value, set_by, at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(subject, key) DO UPDATE SET value = excluded.value, set_by = excluded.set_by, at = excluded.at",
                params![subject, key, v, actor, now_ms()],
            )?;
        }
        None => {
            s.conn().execute(
                "DELETE FROM srv_quotas WHERE subject = ?1 AND key = ?2",
                params![subject, key],
            )?;
        }
    }
    db::audit(
        s,
        actor,
        "quota_set",
        &format!(
            "{subject} {key} = {}",
            value.map(|v| v.to_string()).unwrap_or("default".into())
        ),
    )?;
    report(s, Some(subject))
}

#[derive(Deserialize)]
struct ReportQ {
    #[serde(default)]
    subject: Option<String>,
}

async fn get_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ReportQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                // People see their own; admins see anyone's.
                let sub = q.subject.clone().unwrap_or_else(|| a.account.clone());
                ensure!(
                    sub == a.account || db::is_admin(s, &a.account)?,
                    "forbidden: server admins only"
                );
                report(s, Some(&sub))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct SetB {
    subject: String,
    key: String,
    value: Option<i64>,
}

async fn put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SetB>) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(
                    db::is_admin(s, &a.account)?,
                    "forbidden: server admins only"
                );
                set(s, &a.account, &b.subject, &b.key, b.value)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/admin/quotas", get(get_report).put(put))
}

/// The status a refusal over a storage budget gets.
pub fn status_of(msg: &str) -> Option<StatusCode> {
    msg.starts_with("too large: quota")
        .then_some(StatusCode::PAYLOAD_TOO_LARGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_count_and_subjects_get_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db"), &[5u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        let admin = db::create_account(
            &s,
            "aiko",
            "Aiko",
            Some("a long test password"),
            true,
            false,
        )
        .unwrap()
        .id;
        let ken = db::create_account(&s, "ken", "Ken", Some("a long test password"), false, false)
            .unwrap()
            .id;
        assert_eq!(limit(&s, "writes_per_minute", &ken).unwrap(), 3000);
        set(&s, &admin, &ken, "writes_per_minute", Some(3)).unwrap();
        assert_eq!(limit(&s, "writes_per_minute", &ken).unwrap(), 3);
        charge_writes(&s, &ken, 2).unwrap();
        let e = charge_writes(&s, &ken, 2).unwrap_err();
        assert!(e.to_string().starts_with("slow down: quota"), "{e}");
        charge_writes(&s, &ken, 1).unwrap();
        // Others aren't touched.
        charge_writes(&s, &admin, 50).unwrap();
        set(&s, &admin, &ken, "writes_per_minute", None).unwrap();
        assert_eq!(limit(&s, "writes_per_minute", &ken).unwrap(), 3000);
        assert!(set(&s, &admin, &ken, "writes_per_minute", Some(-1)).is_err());
        assert!(set(&s, &admin, "nobody", "storage_gb", Some(1)).is_err());
        assert!(set(&s, &admin, &ken, "no_such", Some(1)).is_err());

        // Storage: 1 GB for Ken, and a file of 600 MB already kept.
        set(&s, &admin, &ken, "storage_gb", Some(1)).unwrap();
        s.conn()
            .execute(
                "INSERT INTO srv_att_files(id, blob, sha256, size, mime, name, uploader, created_at)
                 VALUES ('f1', 'b1', 'x', ?1, 'application/pdf', 'a.pdf', ?2, 0)",
                params![600 * 1024 * 1024i64, ken],
            )
            .unwrap();
        check_storage(&s, &ken, 100 * 1024 * 1024).unwrap();
        let e = check_storage(&s, &ken, 500 * 1024 * 1024).unwrap_err();
        assert!(status_of(&e.to_string()).is_some(), "{e}");
        let r = report(&s, Some(&ken)).unwrap();
        assert_eq!(r["limits"]["storage_gb"], 1);
        assert_eq!(r["used"]["storage_bytes"], 600 * 1024 * 1024i64);
    }
}
