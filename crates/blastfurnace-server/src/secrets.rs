// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An agent's run asking a person for a secret (feature
//! `agents.secret_requests`): the server's part.
//!
//! The device that runs the agent sends a signed request; only the person
//! the run works for sees it, and answers with a value sealed on their
//! device to a key of the one that asked. The server checks who may ask,
//! see and answer, holds the sealed value until it's taken once, and can't
//! read it. The name and purpose are in no event, notification or audit
//! entry.

use crate::{auth, blocking, db, ApiError, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::secrets::{Ask, Form, Sealed};
use blastfurnace_proto::{new_id, now_ms, PublicDeviceKey};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_secret_requests(
    id TEXT PRIMARY KEY,
    run TEXT NOT NULL,
    node TEXT NOT NULL,
    person TEXT NOT NULL,
    name TEXT NOT NULL,
    ask TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    form TEXT,
    enc TEXT,
    ct TEXT,
    answered_from TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    closed_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_secret_requests_person ON srv_secret_requests(person, state);
CREATE INDEX IF NOT EXISTS srv_secret_requests_run ON srv_secret_requests(run);
"#;

/// Waiting at once, and in all, for one run.
const MAX_PENDING: i64 = 8;
const MAX_RUN: i64 = 40;
/// A sealed value, base64: 64 KB of text, escaped in JSON, and a signature.
const MAX_SEALED: usize = 600 * 1024;
/// How long a closed request is remembered (ms).
const KEEP: i64 = 24 * 3_600_000;

/// Closes requests whose run has ended or moved to another node, or that
/// nobody answered (or took) in time, and drops what they held.
pub(crate) fn expire(s: &Store, now: i64) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_secret_requests SET state = 'expired', enc = NULL, ct = NULL, closed_at = ?1
         WHERE (state = 'pending' OR ct IS NOT NULL)
           AND (expires_at <= ?1 OR NOT EXISTS(
                SELECT 1 FROM runs r WHERE r.id = run
                  AND r.state IN ('running', 'needs_approval', 'paused')
                  AND (r.node IS NULL OR r.node = srv_secret_requests.node)))",
        [now],
    )?;
    s.conn().execute(
        "DELETE FROM srv_secret_requests WHERE closed_at < ?1",
        [now - KEEP],
    )?;
    Ok(())
}

/// Every minute, from the server's own loop.
pub fn tick(srv: &Server) -> Result<()> {
    srv.with_store(|s| expire(s, now_ms()))
}

struct RunNow {
    space: String,
    post: String,
    agent: String,
    state: String,
    node: Option<String>,
}

fn run_now(s: &Store, run: &str) -> Result<Option<RunNow>> {
    Ok(s.conn()
        .query_row(
            "SELECT space, post, agent, state, node FROM runs WHERE id = ?1",
            [run],
            |r| {
                Ok(RunNow {
                    space: r.get(0)?,
                    post: r.get(1)?,
                    agent: r.get(2)?,
                    state: r.get(3)?,
                    node: r.get(4)?,
                })
            },
        )
        .optional()?)
}

#[derive(Deserialize)]
struct AskB {
    request: Ask,
}

/// `POST /v1/secrets {request}`: the device that runs the agent asks; the
/// request is signed by it.
async fn r_ask(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AskB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let v = blocking(move || {
        srv.with_store(|s| {
            let now = now_ms();
            expire(s, now)?;
            let q = &b.request;
            ensure!(
                q.id.len() == 27 && q.id.starts_with("sr_"),
                "invalid: id is sr_ and 24 hex digits"
            );
            let d = s
                .device(&a.device)?
                .filter(|d| !d.revoked && d.account == a.account)
                .context("not found: no such device")?;
            q.verify(&PublicDeviceKey::from_b64(&d.public)?, now)?;
            // No run, another's run and one in a space not seen here look
            // the same to who asks.
            let no = "forbidden: only the device that works on a run can ask for a secret for it";
            let r = run_now(s, &q.run)?.context(no)?;
            let holds = match &r.node {
                Some(n) => *n == a.device,
                None => r.agent == a.account,
            };
            ensure!(
                holds && r.space == q.space && r.post == q.post && r.agent == q.agent,
                "{no}"
            );
            ensure!(
                matches!(r.state.as_str(), "running" | "needs_approval"),
                "conflict: the run isn't under way"
            );
            ensure!(
                !s.space_e2ee(&r.space)?.unwrap_or(false),
                "forbidden: agents can't ask for secrets in an end-to-end encrypted space"
            );
            let person = s.run_person(&q.run)?.context(
                "forbidden: no person asked for this run, so there is no one to ask for a secret",
            )?;
            ensure!(
                crate::federation::home_of(s, &person)?.is_none(),
                "forbidden: the person this run works for is on another server, where they can't be asked yet"
            );
            let policy = crate::isolation::effective(s, &r.agent, Some(&r.space))?;
            if let Some(names) = &policy.credentials {
                ensure!(
                    names.contains(&q.name),
                    "forbidden: this agent's policy names the credentials it may have, and this isn't one of them"
                );
            }
            let (pending, all, same): (i64, i64, i64) = s.conn().query_row(
                "SELECT count(*) FILTER (WHERE state = 'pending'), count(*),
                        count(*) FILTER (WHERE state = 'pending' AND name = ?2)
                 FROM srv_secret_requests WHERE run = ?1",
                params![q.run, q.name],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
            )?;
            ensure!(
                same == 0,
                "conflict: this run is already waiting for that secret"
            );
            ensure!(
                pending < MAX_PENDING && all < MAX_RUN,
                "too many: this run has asked for too many secrets"
            );
            let new = s.conn().execute(
                "INSERT OR IGNORE INTO srv_secret_requests(id, run, node, person, name, ask, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![q.id, q.run, a.device, person, q.name, serde_json::to_string(q)?, now, q.expires_at],
            )?;
            ensure!(new == 1, "conflict: that request was already sent");
            db::audit(
                s,
                &a.account,
                "secret_requested",
                &format!("request {} for run {}", q.id, q.run),
            )?;
            if let Err(e) = tell(s, &person, &r) {
                crate::report!("secrets: {e:#}");
            }
            Ok(json!({"request": q.id, "state": "pending", "expires_at": q.expires_at}))
        })
    })
    .await?;
    Ok(Json(v))
}

/// A nudge to who should answer: that they are asked, not for what.
fn tell(s: &Store, person: &str, r: &RunNow) -> Result<()> {
    let agent = s.person(&r.agent)?;
    let who = if agent.name.trim().is_empty() {
        agent.handle
    } else {
        agent.name
    };
    let why = crate::guard::outbound(
        s,
        &format!("{who} needs a private answer from you to go on"),
    );
    let id = new_id("ng");
    s.conn().execute(
        "INSERT INTO srv_nudges(id, account, space, post, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, 2, 'thread', ?6)",
        params![id, person, r.space, r.post, why, now_ms()],
    )?;
    crate::tuyeres::nudge(s, person, &id, &why, &r.space, Some(&r.post), None, false)?;
    Ok(())
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    state: Option<String>,
}

/// `GET /v1/secrets?state=`: the requests you are asked to answer.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let v = blocking(move || {
        srv.with_store(|s| {
            expire(s, now_ms())?;
            let mut st = s.conn().prepare(
                "SELECT q.ask, q.state, coalesce(n.name, d.name, ''), coalesce(n.account, d.account), d.public
                 FROM srv_secret_requests q
                 LEFT JOIN runs r ON r.id = q.run
                 LEFT JOIN nodes n ON n.space = r.space AND n.device = q.node
                 LEFT JOIN devices d ON d.id = q.node
                 WHERE q.person = ?1 AND (?2 IS NULL OR q.state = ?2)
                 ORDER BY q.created_at DESC LIMIT 200",
            )?;
            type R = (String, String, String, Option<String>, Option<String>);
            let rows: Vec<R> = st
                .query_map(params![a.account, q.state], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            let mut out = vec![];
            for (ask, state, node_name, owner, public) in rows {
                let ask: Value = serde_json::from_str(&ask)?;
                out.push(json!({
                    "request": ask, "state": state, "node_name": node_name, "node_public": public,
                    "node_owner": owner.map(|o| s.person(&o)).transpose()?,
                    "agent": s.person(ask["agent"].as_str().unwrap_or(""))?,
                }));
            }
            Ok(json!(out))
        })
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct AnswerB {
    #[serde(rename = "as")]
    form: Form,
    #[serde(flatten)]
    sealed: Sealed,
}

/// Closes a pending request of `account`'s, as `state`. Answers its run.
fn close(
    s: &Store,
    account: &str,
    id: &str,
    state: &str,
    sealed: Option<(&AnswerB, &str)>,
) -> Result<()> {
    let now = now_ms();
    expire(s, now)?;
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT run, state FROM srv_secret_requests WHERE id = ?1 AND person = ?2",
            [id, account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (run, was) = row.context("not found: no such request for you")?;
    ensure!(was == "pending", "conflict: that request is already {was}");
    // They may have left the space since it was asked.
    if s.run_person(&run)?.as_deref() != Some(account) {
        bail!("not found: no such request for you");
    }
    s.conn().execute(
        "UPDATE srv_secret_requests SET state = ?2, form = ?3, enc = ?4, ct = ?5, answered_from = ?6, closed_at = ?7
         WHERE id = ?1 AND state = 'pending'",
        params![
            id,
            state,
            sealed.map(|(b, _)| match b.form {
                Form::Env => "env",
                Form::File => "file",
            }),
            sealed.map(|(b, _)| b.sealed.enc.clone()),
            sealed.map(|(b, _)| b.sealed.ct.clone()),
            sealed.map(|(_, d)| d),
            now
        ],
    )?;
    db::audit(
        s,
        account,
        &format!("secret_{state}"),
        &format!("request {id} for run {run}"),
    )
}

/// `POST /v1/secrets/{id}/answer {as, enc, ct}`: the person's value, sealed
/// on their device.
async fn r_answer(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<AnswerB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if b.sealed.enc.len() + b.sealed.ct.len() > MAX_SEALED {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: a value is at most 64 KB".into(),
        ));
    }
    let v = blocking(move || {
        srv.with_store(|s| {
            close(s, &a.account, &id, "granted", Some((&b, &a.device)))?;
            Ok(json!({"request": id, "state": "granted"}))
        })
    })
    .await?;
    Ok(Json(v))
}

/// `POST /v1/secrets/{id}/decline`.
async fn r_decline(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let v = blocking(move || {
        srv.with_store(|s| {
            close(s, &a.account, &id, "declined", None)?;
            Ok(json!({"request": id, "state": "declined"}))
        })
    })
    .await?;
    Ok(Json(v))
}

/// `POST /v1/secrets/{id}/take` (the device that asked): how the request
/// stands; when granted, the sealed value, once.
async fn r_take(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let v = blocking(move || {
        srv.with_store(|s| {
            expire(s, now_ms())?;
            type R = (String, String, Option<String>, Option<String>, Option<String>, Option<String>);
            let row: Option<R> = s
                .conn()
                .query_row(
                    "SELECT run, state, form, enc, ct, answered_from FROM srv_secret_requests WHERE id = ?1 AND node = ?2",
                    [&id, &a.device],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let (run, state, form, enc, ct, from) = row.context("not found: no such request")?;
            let mut out = json!({"request": id, "state": state});
            if let (Some(enc), Some(ct)) = (enc, ct) {
                s.conn().execute(
                    "UPDATE srv_secret_requests SET enc = NULL, ct = NULL WHERE id = ?1",
                    [&id],
                )?;
                db::audit(
                    s,
                    &a.account,
                    "secret_delivered",
                    &format!("request {id} for run {run}"),
                )?;
                out["as"] = json!(form);
                out["enc"] = json!(enc);
                out["ct"] = json!(ct);
                out["from"] = json!(from);
            }
            Ok(out)
        })
    })
    .await?;
    Ok(Json(v))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/secrets", get(r_list).post(r_ask))
        .route("/v1/secrets/{id}/answer", post(r_answer))
        .route("/v1/secrets/{id}/decline", post(r_decline))
        .route("/v1/secrets/{id}/take", post(r_take))
}
