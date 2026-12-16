// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read state across devices.
//!
//! What you've read, what you follow and what you've snoozed is kept per
//! device in its replica; this keeps them the same on every device you sign
//! in on. A device sends its changes (`PUT /v1/readstate`) and fetches the
//! ones made elsewhere (`GET /v1/readstate?since=`). Each field merges on
//! its own, and the latest change wins: marking a post unread on your phone
//! after reading it on your Mac leaves it unread everywhere. Read marks are
//! event sequence numbers from the server's log, so a mark covers exactly
//! what that device had seen. Only you can see your own read state.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::Result;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_readmarks(
    account TEXT NOT NULL,
    post TEXT NOT NULL,
    seen_seq INTEGER NOT NULL DEFAULT 0,
    seen_at INTEGER NOT NULL DEFAULT 0,
    followed INTEGER,
    followed_at INTEGER NOT NULL DEFAULT 0,
    snoozed_until INTEGER,
    snoozed_at INTEGER NOT NULL DEFAULT 0,
    rev INTEGER NOT NULL,
    PRIMARY KEY(account, post)
);
CREATE INDEX IF NOT EXISTS srv_readmarks_rev ON srv_readmarks(account, rev);
"#;

/// One device's change to one post. Each part is optional and carries the
/// time it was made on the device (ms).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Mark {
    pub post: String,
    /// `{seq, at}`: read up to this event; seq 0 marks it unread.
    #[serde(default)]
    pub seen: Option<Stamped<i64>>,
    /// `{value, at}`: following it or not.
    #[serde(default)]
    pub followed: Option<Stamped<bool>>,
    /// `{value, at}`: snoozed until a time, or null to unsnooze.
    #[serde(default)]
    pub snoozed: Option<Stamped<Option<i64>>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Stamped<T> {
    pub value: T,
    pub at: i64,
}

/// Merges one device's marks; returns how many changed anything.
pub fn put(s: &Store, account: &str, marks: &[Mark]) -> Result<usize> {
    let now = blastfurnace_proto::now_ms();
    let mut changed = 0;
    for m in marks.iter().take(5_000) {
        // Only posts the person can see; unknown ones are skipped.
        let space: Option<String> = s
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [&m.post], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(space) = space else { continue };
        if s.role(&space, account)?.is_none() {
            continue;
        }
        let rev: i64 = s.conn().query_row(
            "SELECT coalesce(max(rev), 0) + 1 FROM srv_readmarks WHERE account = ?1",
            [account],
            |r| r.get(0),
        )?;
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_readmarks(account, post, rev) VALUES (?1, ?2, ?3)",
            params![account, m.post, rev],
        )?;
        // A device clock a little ahead is fine; one far in the future isn't.
        let at = |t: i64| t.min(now + 300_000);
        let mut n = 0;
        if let Some(v) = &m.seen {
            n += s.conn().execute(
                "UPDATE srv_readmarks SET seen_seq = ?3, seen_at = ?4, rev = ?5
                 WHERE account = ?1 AND post = ?2 AND seen_at < ?4",
                params![account, m.post, v.value.max(0), at(v.at), rev],
            )?;
        }
        if let Some(v) = &m.followed {
            n += s.conn().execute(
                "UPDATE srv_readmarks SET followed = ?3, followed_at = ?4, rev = ?5
                 WHERE account = ?1 AND post = ?2 AND followed_at < ?4",
                params![account, m.post, v.value, at(v.at), rev],
            )?;
        }
        if let Some(v) = &m.snoozed {
            n += s.conn().execute(
                "UPDATE srv_readmarks SET snoozed_until = ?3, snoozed_at = ?4, rev = ?5
                 WHERE account = ?1 AND post = ?2 AND snoozed_at < ?4",
                params![account, m.post, v.value, at(v.at), rev],
            )?;
        }
        if n > 0 {
            changed += 1;
            // Mirror into the server's own read state, which the web
            // client's views (`/v1/view`) read.
            s.conn().execute(
                "INSERT OR IGNORE INTO readstate(account, post) VALUES (?1, ?2)",
                params![account, m.post],
            )?;
            s.conn().execute(
                "UPDATE readstate SET
                    seen_seq = (SELECT CASE WHEN seen_at > 0 THEN seen_seq ELSE readstate.seen_seq END FROM srv_readmarks WHERE account = ?1 AND post = ?2),
                    followed = (SELECT CASE WHEN followed_at > 0 THEN followed ELSE readstate.followed END FROM srv_readmarks WHERE account = ?1 AND post = ?2),
                    snoozed_until = (SELECT CASE WHEN snoozed_at > 0 THEN snoozed_until ELSE readstate.snoozed_until END FROM srv_readmarks WHERE account = ?1 AND post = ?2)
                 WHERE account = ?1 AND post = ?2",
                params![account, m.post],
            )?;
        }
    }
    Ok(changed)
}

/// Marks changed since `since` (a rev from an earlier answer), oldest first.
pub fn since(s: &Store, account: &str, since: i64, limit: i64) -> Result<Value> {
    let limit = limit.clamp(1, 2_000);
    let mut q = s.conn().prepare(
        "SELECT post, seen_seq, seen_at, followed, followed_at, snoozed_until, snoozed_at, rev FROM srv_readmarks
         WHERE account = ?1 AND rev > ?2 ORDER BY rev LIMIT ?3",
    )?;
    // Only the parts that were ever set: a post someone only followed
    // mustn't come back as unread.
    let rows: Vec<(Value, i64)> = q
        .query_map(params![account, since, limit + 1], |r| {
            let mut m = json!({ "post": r.get::<_, String>(0)? });
            if r.get::<_, i64>(2)? > 0 {
                m["seen_seq"] = json!(r.get::<_, i64>(1)?);
            }
            if r.get::<_, i64>(4)? > 0 {
                m["followed"] = json!(r.get::<_, Option<bool>>(3)?);
            }
            if r.get::<_, i64>(6)? > 0 {
                m["snoozed_until"] = json!(r.get::<_, Option<i64>>(5)?);
            }
            Ok((m, r.get::<_, i64>(7)?))
        })?
        .collect::<Result<_, _>>()?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<(Value, i64)> = rows.into_iter().take(limit as usize).collect();
    let rev = rows.last().map(|(_, r)| *r).unwrap_or(since);
    Ok(
        json!({ "marks": rows.into_iter().map(|(v, _)| v).collect::<Vec<_>>(), "rev": rev, "more": more }),
    )
}

#[derive(Deserialize)]
struct PutB {
    marks: Vec<Mark>,
}

#[derive(Deserialize)]
struct SinceQ {
    #[serde(default)]
    since: i64,
    #[serde(default)]
    limit: Option<i64>,
}

async fn put_marks(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PutB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let n = put(s, &a.account, &b.marks)?;
                Ok(json!({ "ok": true, "changed": n }))
            })
        })
        .await?,
    ))
}

async fn get_marks(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SinceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| since(s, &a.account, q.since, q.limit.unwrap_or(1_000)))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/readstate", get(get_marks).put(put_marks))
}
