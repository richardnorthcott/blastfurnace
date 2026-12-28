// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jobs a person writes to themself (feature `machines.jobs`): kept here
//! until a machine of theirs starts them.
//!
//! A job is private to its owner and is no event: nobody else sees it until
//! a machine starts it. A machine that takes jobs polls
//! `POST /v1/jobs/machine`; one that is asleep doesn't, and finds its jobs
//! when it does again. It checks the signature its owner's device made and
//! starts the agent itself, as that owner; the server never signs or starts
//! anything here.

use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::jobs::{Job, When, NOW_TTL};
use blastfurnace_proto::{now_ms, PublicDeviceKey};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_jobs(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    json TEXT NOT NULL,
    at INTEGER NOT NULL,
    machine TEXT,
    state TEXT NOT NULL,
    why TEXT,
    error TEXT,
    run TEXT,
    post TEXT,
    space TEXT,
    claimed_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_jobs_account ON srv_jobs(account, state);
CREATE INDEX IF NOT EXISTS srv_jobs_machine ON srv_jobs(machine, state);
CREATE TABLE IF NOT EXISTS srv_job_machines(
    device TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    name TEXT NOT NULL,
    runners TEXT NOT NULL,
    ai TEXT NOT NULL,
    seen_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_job_machines_account ON srv_job_machines(account);
"#;

/// A machine that hasn't asked for this long is taken to be asleep.
const GONE: Duration = Duration::from_secs(45);
/// A job taken this long ago with no word is offered again (ms); the
/// machine knows what it already started.
const LEASE: i64 = 60_000;
/// Jobs and notes one person may keep.
const MAX_JOBS: i64 = 500;

/// When each machine last asked, and how to wake its poll.
type Polls = HashMap<String, (Instant, Arc<Notify>)>;
static POLLS: LazyLock<Mutex<Polls>> = LazyLock::new(Default::default);

fn polls() -> std::sync::MutexGuard<'static, Polls> {
    let mut p = POLLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    p.retain(|_, (t, _)| now.duration_since(*t) < GONE);
    p
}

fn awake(device: &str) -> bool {
    polls().contains_key(device)
}

/// Takes a machine for asleep, as if it hadn't asked for a while (tests).
#[doc(hidden)]
pub fn put_to_sleep(device: &str) {
    polls().remove(device);
}

fn when(w: When) -> &'static str {
    match w {
        When::Wake | When::Now => "waiting",
        When::Review => "review",
        When::Note => "note",
    }
}

/// Jobs that can't start as they were signed go back to their owner: a
/// `now` its machine never took. Ones taken and never heard of again are
/// offered again.
fn sweep(s: &Store, account: &str) -> Result<()> {
    let now = now_ms();
    s.conn().execute(
        "UPDATE srv_jobs SET state = 'review', why = 'asleep', updated_at = ?2
         WHERE account = ?1 AND state = 'waiting' AND json_extract(json, '$.when') = 'now' AND updated_at < ?3",
        params![account, now, now - NOW_TTL],
    )?;
    s.conn().execute(
        "UPDATE srv_jobs SET state = 'waiting', claimed_at = NULL WHERE account = ?1 AND state = 'taken' AND claimed_at < ?2",
        params![account, now - LEASE],
    )?;
    Ok(())
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let job: Value = serde_json::from_str(&r.get::<_, String>("json")?).unwrap_or_default();
    Ok(json!({
        "id": r.get::<_, String>("id")?, "state": r.get::<_, String>("state")?,
        "why": r.get::<_, Option<String>>("why")?, "error": r.get::<_, Option<String>>("error")?,
        "run": r.get::<_, Option<String>>("run")?, "post": r.get::<_, Option<String>>("post")?,
        "started_in": r.get::<_, Option<String>>("space")?,
        "at": r.get::<_, i64>("at")?, "created_at": r.get::<_, i64>("created_at")?, "updated_at": r.get::<_, i64>("updated_at")?,
        "text": job["text"], "title": job["title"], "agent": job["agent"], "space": job["space"],
        "when": job["when"], "machine": job["machine"], "written_on": job["device"],
    }))
}

fn list(s: &Store, account: &str, state: Option<&str>) -> Result<Vec<Value>> {
    sweep(s, account)?;
    let v = s
        .conn()
        .prepare(
            "SELECT * FROM srv_jobs WHERE account = ?1 AND (?2 IS NULL OR state = ?2)
             ORDER BY updated_at DESC, id",
        )?
        .query_map(params![account, state], row)?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

fn one(s: &Store, account: &str, id: &str) -> Result<Value> {
    s.conn()
        .query_row(
            "SELECT * FROM srv_jobs WHERE id = ?1 AND account = ?2",
            [id, account],
            row,
        )
        .optional()?
        .ok_or_else(|| anyhow!("not found: no such job"))
}

/// The account's machine of that id that takes jobs.
fn takes_jobs(s: &Store, account: &str, device: &str) -> Result<bool> {
    let there: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_job_machines WHERE device = ?1 AND account = ?2)",
        [device, account],
        |r| r.get(0),
    )?;
    Ok(there && s.device(device)?.is_some_and(|d| !d.revoked))
}

/// Keeps a job, or a new version of one that hasn't started.
fn keep(s: &Store, account: &str, device: &str, job: &Job, awake: bool) -> Result<Value> {
    ensure!(
        job.account == account && job.device == device,
        "forbidden: a device can only write its own account's jobs"
    );
    let d = s.device(device)?.context("not found: no such device")?;
    job.verify(&PublicDeviceKey::from_b64(&d.public)?)?;
    let now = now_ms();
    ensure!(
        (now - job.at).abs() <= 5 * 60_000 || matches!(job.when, When::Review | When::Note),
        "invalid: this device's clock is more than 5 minutes off"
    );
    if let Some(sp) = &job.space {
        ensure!(s.role(sp, account)?.is_some(), "not found: no such space");
    }
    if let Some(a) = &job.agent {
        ensure!(
            s.account(a)?.is_some_and(|x| x.agent),
            "invalid: that account isn't an agent"
        );
    }
    if let (When::Wake | When::Now, Some(m)) = (job.when, &job.machine) {
        ensure!(
            takes_jobs(s, account, m)?,
            "invalid: that machine doesn't take jobs; turn it on there first"
        );
        // Never quietly later: its owner asked for now.
        ensure!(
            job.when != When::Now || awake,
            "asleep: that machine isn't awake"
        );
    }
    sweep(s, account)?;
    let old: Option<(String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT account, state, at FROM srv_jobs WHERE id = ?1",
            [&job.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match old {
        Some((a, _, _)) if a != account => bail!("not found: no such job"),
        // The same one sent twice.
        Some((_, _, at)) if at == job.at => return one(s, account, &job.id),
        Some((_, st, _)) if st == "taken" || st == "sent" => {
            bail!("conflict: this job has already started")
        }
        Some((_, _, at)) if at > job.at => {
            bail!("conflict: this job was changed on another device")
        }
        Some(_) => {}
        None => {
            let n: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_jobs WHERE account = ?1 AND state != 'sent'",
                [account],
                |r| r.get(0),
            )?;
            ensure!(
                n < MAX_JOBS,
                "invalid: you keep {MAX_JOBS} jobs and notes; delete some first"
            );
        }
    }
    s.conn().execute(
        "INSERT INTO srv_jobs(id, account, json, at, machine, state, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
         ON CONFLICT(id) DO UPDATE SET json = excluded.json, at = excluded.at, machine = excluded.machine, state = excluded.state,
            why = NULL, error = NULL, run = NULL, post = NULL, space = NULL, claimed_at = NULL, updated_at = excluded.updated_at",
        params![job.id, account, serde_json::to_string(job)?, job.at, job.machine, when(job.when), now],
    )?;
    one(s, account, &job.id)
}

/// The jobs waiting for this machine, now taken by it; none while tools are
/// down.
fn take(s: &Store, account: &str, device: &str) -> Result<Vec<Value>> {
    sweep(s, account)?;
    if s.tools_down()?.on {
        return Ok(vec![]);
    }
    let rows: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT id, json FROM srv_jobs WHERE account = ?1 AND machine = ?2 AND state = 'waiting' ORDER BY at, id LIMIT 20",
        )?
        .query_map([account, device], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, j) in rows {
        s.conn().execute(
            "UPDATE srv_jobs SET state = 'taken', claimed_at = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        out.push(serde_json::from_str(&j)?);
    }
    Ok(out)
}

/// The account was limited to areas (`access.areas`), and none of them has
/// jobs: nothing that waited may start, also not by itself should the
/// account get everything back. Then its owner looks at each.
pub(crate) fn close(s: &Store, account: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_jobs SET state = 'review', why = 'machine_off', claimed_at = NULL, updated_at = ?2
         WHERE account = ?1 AND state IN ('waiting', 'taken')",
        params![account, now_ms()],
    )?;
    s.conn()
        .execute("DELETE FROM srv_job_machines WHERE account = ?1", [account])?;
    Ok(())
}

fn waiting_review(s: &Store, account: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM srv_jobs WHERE account = ?1 AND state = 'review'",
        [account],
        |r| r.get(0),
    )?)
}

async fn person(srv: &Shared, h: &HeaderMap) -> Result<crate::Authed, ApiError> {
    let a = auth(srv, h).await?;
    let (s2, acct) = (srv.clone(), a.account.clone());
    let agent =
        blocking(move || s2.with_store(|s| Ok(s.account(&acct)?.is_some_and(|x| x.agent)))).await?;
    if agent {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: only people write jobs to themselves".into(),
        ));
    }
    Ok(a)
}

fn wake(device: &str) {
    if let Some((_, n)) = polls().get(device) {
        n.notify_one();
    }
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    state: Option<String>,
}

/// `GET /v1/jobs?state=`: your jobs and notes, latest first.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = person(&srv, &h).await?;
    Ok(Json(json!(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.state.as_deref()))).await?
    )))
}

#[derive(Deserialize)]
struct KeepB {
    job: Job,
}

/// `PUT /v1/jobs {job}`: keeps a signed job, or its next version.
async fn r_keep(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<KeepB>) -> ApiResult {
    let a = person(&srv, &h).await?;
    let up = b.job.machine.as_deref().is_some_and(awake);
    let machine = b.job.machine.clone();
    let mut v =
        blocking(move || srv.with_store(|s| keep(s, &a.account, &a.device, &b.job, up))).await?;
    if let Some(m) = machine {
        wake(&m);
        v["machine_awake"] = json!(up);
    }
    Ok(Json(v))
}

/// `DELETE /v1/jobs/{id}`: forgets one that isn't starting right now.
async fn r_drop(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = person(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            sweep(s, &a.account)?;
            ensure!(
                one(s, &a.account, &id)?["state"] != "taken",
                "conflict: this job is starting; stop its run instead"
            );
            s.conn()
                .execute("DELETE FROM srv_jobs WHERE id = ?1", [&id])?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

/// `GET /v1/jobs/machines`: your machines that take jobs.
async fn r_machines(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = person(&srv, &h).await?;
    type R = (String, String, String, String, i64);
    let rows: Vec<R> = blocking(move || {
        srv.with_store(|s| {
            let v: Vec<R> = s
                .conn()
                .prepare(
                    "SELECT device, name, runners, ai, seen_at FROM srv_job_machines WHERE account = ?1 ORDER BY name, device",
                )?
                .query_map([&a.account], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            let mut out = vec![];
            for x in v {
                if s.device(&x.0)?.is_some_and(|d| !d.revoked) {
                    out.push(x);
                }
            }
            Ok(out)
        })
    })
    .await?;
    let p = polls();
    let parse = |t: &str| serde_json::from_str::<Value>(t).unwrap_or_else(|_| json!([]));
    Ok(Json(json!(rows
        .iter()
        .map(|(d, name, runners, ai, seen)| json!({
            "device": d, "name": name, "runners": parse(runners), "ai": parse(ai),
            "seen_at": seen, "online": p.contains_key(d),
        }))
        .collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct Ai {
    /// `claude`.
    ai: String,
    /// Made from the account it is signed in as; the same on machines that
    /// share it. Never the address or id itself.
    tag: String,
}

#[derive(Deserialize)]
struct MachineB {
    name: String,
    #[serde(default)]
    runners: Vec<String>,
    #[serde(default)]
    ai: Vec<Ai>,
    #[serde(default)]
    wait: Option<u64>,
}

/// `POST /v1/jobs/machine {name, runners, ai, wait?}` (the machine): takes
/// jobs, and answers `{jobs: [signed job], review}`; waits up to `wait`
/// seconds (20 at most). `review` is how many wait for the person's look.
async fn r_machine(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<MachineB>) -> ApiResult {
    let a = person(&srv, &h).await?;
    let name = b.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 80 || name.contains(char::is_control) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: a machine's name is one line of 1 to 80 characters".into(),
        ));
    }
    if b.runners.len() > 32
        || b.runners.iter().any(|r| r.len() > 64)
        || b.ai.len() > 8
        || b.ai.iter().any(|x| x.ai.len() > 32 || x.tag.len() > 64)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: too much about that machine".into(),
        ));
    }
    let ai: Vec<Value> =
        b.ai.iter()
            .map(|x| json!({"ai": x.ai, "tag": x.tag}))
            .collect();
    let (s2, acct, me) = (srv.clone(), a.account.clone(), a.device.clone());
    blocking(move || {
        s2.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_job_machines(device, account, name, runners, ai, seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(device) DO UPDATE SET account = excluded.account, name = excluded.name,
                    runners = excluded.runners, ai = excluded.ai, seen_at = excluded.seen_at",
                params![me, acct, name, serde_json::to_string(&b.runners)?, json!(ai).to_string(), now_ms()],
            )?;
            Ok(())
        })
    })
    .await?;
    let deadline = Instant::now() + Duration::from_secs(b.wait.unwrap_or(20).min(20));
    loop {
        let bell = {
            let mut p = polls();
            let n = p
                .entry(a.device.clone())
                .or_insert_with(|| (Instant::now(), Arc::new(Notify::new())));
            n.0 = Instant::now();
            n.1.clone()
        };
        let (s2, acct, me) = (srv.clone(), a.account.clone(), a.device.clone());
        let (jobs, review) = blocking(move || {
            s2.with_store(|s| Ok((take(s, &acct, &me)?, waiting_review(s, &acct)?)))
        })
        .await?;
        if !jobs.is_empty() || Instant::now() >= deadline {
            return Ok(Json(json!({"jobs": jobs, "review": review})));
        }
        // Looked at every few seconds besides, for tools being lifted.
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(left.min(Duration::from_secs(5)), bell.notified()).await;
    }
}

/// `DELETE /v1/jobs/machine` (the machine): takes no more jobs. Those
/// waiting for it go back to the person.
async fn r_off(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = person(&srv, &h).await?;
    polls().remove(&a.device);
    blocking(move || {
        srv.with_store(|s| {
            s.conn()
                .execute("DELETE FROM srv_job_machines WHERE device = ?1", [&a.device])?;
            s.conn().execute(
                "UPDATE srv_jobs SET state = 'review', why = 'machine_off', updated_at = ?2 WHERE machine = ?1 AND state = 'waiting'",
                params![a.device, now_ms()],
            )?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct ReportB {
    /// `sent`, `failed` or `review`.
    state: String,
    #[serde(default)]
    why: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    post: Option<String>,
    #[serde(default)]
    space: Option<String>,
}

/// `POST /v1/jobs/{id}/report` (the machine that took it): what became of it.
async fn r_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ReportB>,
) -> ApiResult {
    let a = person(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            ensure!(
                matches!(b.state.as_str(), "sent" | "failed" | "review"),
                "invalid: state is sent, failed or review"
            );
            let short = |t: Option<String>, n: usize| t.map(|t| t.chars().take(n).collect::<String>());
            let n = s.conn().execute(
                "UPDATE srv_jobs SET state = ?4, why = ?5, error = ?6, run = ?7, post = ?8, space = ?9, claimed_at = NULL, updated_at = ?10
                 WHERE id = ?1 AND account = ?2 AND machine = ?3 AND (state IN ('taken', 'waiting') OR (state = 'review' AND ?4 = 'sent'))",
                params![
                    id, a.account, a.device, b.state, short(b.why, 40), short(b.error, 500),
                    short(b.run, 64), short(b.post, 64), short(b.space, 64), now_ms()
                ],
            )?;
            ensure!(n == 1, "not found: no such job here");
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/jobs", get(r_list))
        .route("/v1/jobs", put(r_keep))
        .route("/v1/jobs/machines", get(r_machines))
        .route("/v1/jobs/machine", post(r_machine).delete(r_off))
        .route("/v1/jobs/{id}", axum::routing::delete(r_drop))
        .route("/v1/jobs/{id}/report", post(r_report))
}
