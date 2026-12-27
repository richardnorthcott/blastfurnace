// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scheduled messages (feature `scheduled`).
//!
//! The author's device signs the post or comment now, dated the time it is
//! to go out, and gives it to the server, which keeps it unpublished until
//! then and applies it like any other event: the same rules, the secret
//! firewall and the author's role in the space at that moment. The server
//! never writes for the author; it only holds what they signed. To change
//! the text or time, cancel it and schedule a new one. Encrypted spaces and
//! spaces another server hosts are refused (their events can't wait here).

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Op, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_scheduled(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    at INTEGER NOT NULL,
    json TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    error TEXT,
    seq INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_scheduled_due ON srv_scheduled(state, at);
CREATE INDEX IF NOT EXISTS srv_scheduled_account ON srv_scheduled(account, at);
"#;

/// The furthest ahead a message may be scheduled.
const MAX_AHEAD: i64 = 366 * 24 * 3_600_000;
/// Messages one person may have waiting.
const MAX_PENDING: i64 = 200;

fn summary(ev: &Signed) -> Value {
    match &ev.event.op {
        Op::PostCreate {
            post, title, body, ..
        } => json!({"kind": "post", "post": post, "title": title, "body": body}),
        Op::CommentCreate {
            comment,
            post,
            parent,
            body,
            ..
        } => {
            json!({"kind": "comment", "comment": comment, "post": post, "parent": parent, "body": body})
        }
        _ => json!({"kind": "other"}),
    }
}

/// Takes a signed post or comment to publish at its own time.
pub fn schedule(s: &Store, account: &str, device: &str, ev: &Signed) -> Result<Value> {
    let e = &ev.event;
    ensure!(
        e.author == account && e.device == device,
        "forbidden: a device can only schedule its own account's events"
    );
    ensure!(
        matches!(e.op, Op::PostCreate { .. } | Op::CommentCreate { .. }),
        "invalid: only posts and comments can be scheduled"
    );
    let now = now_ms();
    ensure!(
        e.ts > now + 10_000,
        "invalid: a scheduled message is dated at least a few seconds ahead"
    );
    ensure!(
        e.ts <= now + MAX_AHEAD,
        "invalid: schedule at most a year ahead"
    );
    ensure!(e.e2ee.is_none(), "invalid: encrypted spaces can't schedule");
    s.verify(ev).map_err(|x| anyhow!("invalid: {x}"))?;
    ensure!(
        s.role(&e.space, account)?.is_some(),
        "not found: no such space"
    );
    let e2ee: bool = s
        .conn()
        .query_row("SELECT e2ee FROM spaces WHERE id = ?1", [&e.space], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false);
    ensure!(
        !e2ee,
        "invalid: an end-to-end encrypted space can't schedule; its server can't hold your words"
    );
    ensure!(
        crate::federation::replica_link(s, &e.space)?.is_none(),
        "invalid: another server hosts this space; schedule there"
    );
    if let Op::CommentCreate { post, .. } = &e.op {
        let sp: Option<String> = s
            .conn()
            .query_row(
                "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                [post],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            sp.as_deref() == Some(e.space.as_str()),
            "not found: no such post"
        );
    }
    // The secret firewall now, so it isn't a surprise later.
    crate::guard::check_event(s, ev)?;
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_scheduled WHERE account = ?1 AND state = 'pending'",
        [account],
        |r| r.get(0),
    )?;
    ensure!(
        n < MAX_PENDING,
        "invalid: you have {MAX_PENDING} scheduled messages waiting"
    );
    s.conn().execute(
        "INSERT INTO srv_scheduled(id, account, space, at, json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO NOTHING",
        params![ev.id, account, e.space, e.ts, serde_json::to_string(ev)?, now],
    )?;
    let mut v = summary(ev);
    v["id"] = json!(ev.id);
    v["space"] = json!(e.space);
    v["at"] = json!(e.ts);
    v["state"] = json!("pending");
    Ok(v)
}

/// id, space, at, event, state, error, seq.
type Row = (
    String,
    String,
    i64,
    String,
    String,
    Option<String>,
    Option<i64>,
);

/// Your scheduled messages: waiting ones, and ones sent or failed in the
/// last week.
pub fn list(s: &Store, account: &str) -> Result<Value> {
    let rows: Vec<Row> = s
        .conn()
        .prepare(
            "SELECT id, space, at, json, state, error, seq FROM srv_scheduled
             WHERE account = ?1 AND (state = 'pending' OR at > ?2) ORDER BY at, id",
        )?
        .query_map(params![account, now_ms() - 7 * 24 * 3_600_000], |r| {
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
        .collect::<Result<_, _>>()?;
    let out: Vec<Value> = rows
        .into_iter()
        .filter_map(|(id, space, at, j, state, error, seq)| {
            let ev: Signed = serde_json::from_str(&j).ok()?;
            let mut v = summary(&ev);
            v["id"] = json!(id);
            v["space"] = json!(space);
            v["at"] = json!(at);
            v["state"] = json!(state);
            v["error"] = json!(error);
            v["seq"] = json!(seq);
            Some(v)
        })
        .collect();
    Ok(json!(out))
}

pub fn cancel(s: &Store, account: &str, id: &str) -> Result<Value> {
    let n = s.conn().execute(
        "DELETE FROM srv_scheduled WHERE id = ?1 AND account = ?2 AND state = 'pending'",
        params![id, account],
    )?;
    ensure!(n == 1, "not found: no such scheduled message waiting");
    Ok(json!({"id": id, "cancelled": true}))
}

/// Applies what is due. Answers how many went out.
pub fn send_due(srv: &Shared) -> Result<usize> {
    let bot = srv.bot.account.clone();
    let sent = srv.with_store(|s| {
        let due: Vec<(String, String)> = s
            .conn()
            .prepare(
                "SELECT id, json FROM srv_scheduled WHERE state = 'pending' AND at <= ?1 ORDER BY at, id LIMIT 200",
            )?
            .query_map([now_ms()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut sent = 0;
        let down = s.tools_down()?.on;
        for (id, j) in due {
            // An agent's waits until tools are up again; a person's goes.
            if down
                && serde_json::from_str::<Signed>(&j)
                    .is_ok_and(|ev| crate::tools_down::check_event(s, &ev).is_err())
            {
                continue;
            }
            let r: Result<i64> = (|| {
                let ev: Signed = serde_json::from_str(&j).context("unreadable")?;
                crate::guard::check_event(s, &ev)?;
                crate::e2ee::guard(s, &ev, &bot)?;
                match s.host_apply(&ev) {
                    Ok(a) => Ok(a.seq),
                    Err(e) => {
                        let msg = e.to_string();
                        match msg.strip_prefix("duplicate:").and_then(|n| n.parse().ok()) {
                            Some(seq) => Ok(seq),
                            None => Err(e),
                        }
                    }
                }
            })();
            match r {
                Ok(seq) => {
                    sent += 1;
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'sent', seq = ?2 WHERE id = ?1",
                        params![id, seq],
                    )?;
                }
                Err(e) => {
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'failed', error = ?2 WHERE id = ?1",
                        params![id, e.to_string()],
                    )?;
                }
            }
        }
        Ok(sent)
    })?;
    if sent > 0 {
        srv.notify_pub();
    }
    Ok(sent)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        loop {
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || send_due(&s2)).await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
}

#[derive(Deserialize)]
struct ScheduleReq {
    event: Signed,
}

async fn post_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ScheduleReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| schedule(s, &a.account, &a.device, &b.event))).await?,
    ))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn cancel_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| cancel(s, &a.account, &id))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/scheduled", get(list_route).post(post_route))
        .route("/v1/scheduled/{id}", delete(cancel_route))
}
