// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read receipts (feature `receipts`): who in a space has read a post, and
//! how far down its comments.
//!
//! Off unless the space turns them on, direct messages too: neither Slack
//! nor Discord shows who read what, so nobody moving from them is surprised.
//! Turning them on is managing the space (`manage.space`, `perms::can`); in
//! a direct message, any of its people may. Each person can stop sharing
//! theirs (`personal_prefs {read_receipts: false}`): they're left out, and,
//! as fair exchange, they don't see anyone else's either.
//!
//! The marks are the read state every device already syncs
//! (`/v1/readstate`): event numbers, never words. In an end-to-end
//! encrypted space the server holds those marks too, but it shows them to
//! the space only when every member has turned read receipts on themselves
//! (`read_receipts: true`, not just left at the default) as well as the
//! space; otherwise the answer says why and lists no one.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_receipts_space(
    space TEXT PRIMARY KEY,
    on_ INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

fn space_on(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT on_ FROM srv_receipts_space WHERE space = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn kind_e2ee(s: &Store, space: &str) -> Result<(String, bool)> {
    s.conn()
        .query_row(
            "SELECT kind, e2ee FROM spaces WHERE id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such space")
}

/// Turns a space's read receipts on or off.
pub fn set_space(s: &Store, actor: &str, space: &str, on: bool) -> Result<Value> {
    ensure!(s.role(space, actor)?.is_some(), "not found: no such space");
    let (kind, _) = kind_e2ee(s, space)?;
    ensure!(
        kind == "dm" || crate::perms::can(s, actor, space, "manage.space")?,
        "forbidden: turning read receipts on or off needs manage.space"
    );
    s.conn().execute(
        "INSERT INTO srv_receipts_space(space, on_, set_by, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(space) DO UPDATE SET on_ = excluded.on_, set_by = excluded.set_by, at = excluded.at",
        params![space, on, actor, now_ms()],
    )?;
    crate::db::audit(s, actor, "receipts_set", &format!("{space} {on}"))?;
    status(s, actor, space)
}

/// Whether receipts show in a space for this viewer, and if not, why.
pub fn status(s: &Store, viewer: &str, space: &str) -> Result<Value> {
    ensure!(s.role(space, viewer)?.is_some(), "not found: no such space");
    let (_, e2ee) = kind_e2ee(s, space)?;
    let on = space_on(s, space)?;
    let mine = super::personal::prefs(s, viewer)?.read_receipts;
    let mut why = None;
    if !on {
        why = Some("off in this space");
    } else if mine == Some(false) {
        why = Some("you turned your own read receipts off");
    } else if e2ee {
        let members: Vec<String> = s
            .conn()
            .prepare("SELECT account FROM members WHERE space = ?1 AND role != 'agent'")?
            .query_map([space], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for m in members {
            if super::personal::prefs(s, &m)?.read_receipts != Some(true) {
                why = Some(
                    "end-to-end encrypted: every member must turn read receipts on themselves",
                );
                break;
            }
        }
    }
    Ok(json!({"space": space, "on": on, "e2ee": e2ee, "shown": why.is_none(), "why": why}))
}

/// Who has read a post, and how far: `{readers: [{handle, name, upto,
/// upto_kind, all, seen_at}], unread: [handles]}`.
pub fn readers(s: &Store, viewer: &str, post: &str) -> Result<Value> {
    let (space, post_seq, activity_seq): (String, i64, i64) = s
        .conn()
        .query_row(
            "SELECT space, seq, activity_seq FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found: no such post")?;
    let st = status(s, viewer, &space)?;
    if st["shown"] != true {
        let mut v = st;
        v["post"] = json!(post);
        v["readers"] = json!([]);
        return Ok(v);
    }
    let comments: Vec<(String, i64)> = s
        .conn()
        .prepare("SELECT id, seq FROM comments WHERE post = ?1 AND deleted = 0 ORDER BY seq")?
        .query_map([post], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, String, String, Option<i64>, Option<i64>)> = s
        .conn()
        .prepare(
            "SELECT m.account, a.handle, a.name, r.seen_seq, k.seen_at FROM members m JOIN accounts a ON a.id = m.account
             LEFT JOIN readstate r ON r.account = m.account AND r.post = ?2
             LEFT JOIN srv_readmarks k ON k.account = m.account AND k.post = ?2
             WHERE m.space = ?1 AND m.account != ?3 AND m.role != 'agent' AND a.agent = 0
             ORDER BY lower(a.handle)",
        )?
        .query_map(params![space, post, viewer], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut read = vec![];
    let mut unread = vec![];
    for (account, handle, name, seen, at) in rows {
        if super::personal::prefs(s, &account)?.read_receipts == Some(false) {
            continue;
        }
        let seen = seen.unwrap_or(0);
        if seen < post_seq {
            unread.push(json!(handle));
            continue;
        }
        let upto = comments.iter().rev().find(|(_, q)| *q <= seen);
        read.push(json!({
            "account": account, "handle": handle, "name": name,
            "upto": upto.map(|u| u.0.clone()).unwrap_or_else(|| post.to_string()),
            "upto_kind": if upto.is_some() { "comment" } else { "post" },
            "all": seen >= activity_seq,
            "seen_at": at.filter(|t| *t > 0),
        }));
    }
    let mut v = st;
    v["post"] = json!(post);
    v["readers"] = json!(read);
    v["unread"] = json!(unread);
    Ok(v)
}

#[derive(Deserialize)]
struct OnReq {
    on: bool,
}

#[derive(Deserialize)]
struct PostQ {
    post: String,
}

async fn set_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<OnReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_space(s, &a.account, &space, b.on))).await?,
    ))
}

async fn status_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| status(s, &a.account, &space))).await?,
    ))
}

async fn readers_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<PostQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| readers(s, &a.account, &q.post))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/spaces/{id}/receipts", put(set_route).get(status_route))
        .route("/v1/receipts", get(readers_route))
}
