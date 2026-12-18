// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Weekly capacity for workload views (feature `workload`).
//!
//! How many minutes a week someone can work is about the person, not any
//! one space, so it isn't an event: the server keeps it. Anyone sets their
//! own; a server admin may set anyone's (written to the audit log). Each
//! person sees their own and those of the people they share a space with.
//! Tasks' estimates and time entries are signed events (`task_set`,
//! `time_set`), and the client works out the rest of a workload from its
//! replica.

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Result};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_capacity(
    account TEXT PRIMARY KEY,
    minutes_per_week INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

/// A week of minutes: the most anyone can work in one.
pub const MAX_MINUTES_PER_WEEK: i64 = 7 * 24 * 60;

#[derive(Debug, Clone, Deserialize)]
pub struct CapacityB {
    #[serde(default)]
    pub person: Option<String>,
    /// None clears it.
    pub minutes_per_week: Option<i64>,
}

/// The capacities the viewer may see.
pub fn list(s: &Store, viewer: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT c.account, c.minutes_per_week, c.updated_at FROM srv_capacity c
         WHERE c.account = ?1 OR EXISTS(
           SELECT 1 FROM members a JOIN members b ON a.space = b.space
           WHERE a.account = ?1 AND b.account = c.account)
         ORDER BY c.account",
    )?;
    let rows: Vec<Value> = q
        .query_map([viewer], |r| {
            Ok(json!({
                "person": r.get::<_, String>(0)?,
                "minutes_per_week": r.get::<_, i64>(1)?,
                "updated_at": r.get::<_, i64>(2)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!({ "capacity": rows }))
}

/// Sets (or with no minutes clears) someone's weekly capacity.
pub fn set(s: &Store, actor: &str, b: &CapacityB, now: i64) -> Result<Value> {
    let person = b.person.clone().unwrap_or_else(|| actor.to_string());
    if person != actor {
        ensure!(
            db::is_admin(s, actor)?,
            "forbidden: only a server admin can set someone else's capacity"
        );
    }
    let known: Option<i64> = s
        .conn()
        .query_row("SELECT 1 FROM accounts WHERE id = ?1", [&person], |r| {
            r.get(0)
        })
        .optional()?;
    ensure!(known.is_some(), "not found: no such person");
    match b.minutes_per_week {
        Some(m) => {
            ensure!(
                (0..=MAX_MINUTES_PER_WEEK).contains(&m),
                "invalid: minutes_per_week is 0 to {MAX_MINUTES_PER_WEEK}"
            );
            s.conn().execute(
                "INSERT INTO srv_capacity(account, minutes_per_week, updated_by, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(account) DO UPDATE SET minutes_per_week = excluded.minutes_per_week,
                   updated_by = excluded.updated_by, updated_at = excluded.updated_at",
                params![person, m, actor, now],
            )?;
        }
        None => {
            s.conn()
                .execute("DELETE FROM srv_capacity WHERE account = ?1", [&person])?;
        }
    }
    if person != actor {
        db::audit(
            s,
            actor,
            "workload.capacity",
            &format!("{person}: {:?}", b.minutes_per_week),
        )?;
    }
    Ok(json!({ "person": person, "minutes_per_week": b.minutes_per_week }))
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn put_one(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<CapacityB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set(s, &a.account, &b, blastfurnace_proto::now_ms())))
            .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/workload/capacity", get(get_list).put(put_one))
}
