// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Portfolios: a named set of project spaces, seen at a glance.
//!
//! A portfolio spans spaces, so it isn't an event in any one of them: the
//! server keeps it for the person who made it, who may share it with
//! everyone on the server. Whoever opens one sees a roll-up (open, done and
//! overdue tasks, milestones coming, goals, heat and a risk status) of only
//! the spaces they are in themselves; the others are counted, not shown.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_portfolios(
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    spaces TEXT NOT NULL DEFAULT '[]',
    shared INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_portfolios_owner ON srv_portfolios(owner);
"#;

#[derive(Debug, Clone, Deserialize)]
pub struct PortfolioB {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub spaces: Vec<String>,
    #[serde(default)]
    pub shared: bool,
}

struct Row {
    id: String,
    owner: String,
    name: String,
    spaces: Vec<String>,
    shared: bool,
    updated_at: i64,
}

fn row(s: &Store, id: &str) -> Result<Option<Row>> {
    Ok(s.conn()
        .query_row(
            "SELECT id, owner, name, spaces, shared, updated_at FROM srv_portfolios WHERE id = ?1",
            [id],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    owner: r.get(1)?,
                    name: r.get(2)?,
                    spaces: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    shared: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            },
        )
        .optional()?)
}

/// The spaces of a portfolio the viewer is in, and how many others it has.
fn visible(s: &Store, viewer: &str, spaces: &[String]) -> Result<(Vec<String>, usize)> {
    let mut seen = Vec::new();
    for sp in spaces {
        if s.role(sp, viewer)?.is_some() {
            seen.push(sp.clone());
        }
    }
    let hidden = spaces.len() - seen.len();
    Ok((seen, hidden))
}

fn summary(s: &Store, viewer: &str, r: &Row) -> Result<Value> {
    let (spaces, hidden) = visible(s, viewer, &r.spaces)?;
    Ok(json!({
        "id": r.id, "name": r.name, "owner": s.person(&r.owner)?, "shared": r.shared,
        "mine": r.owner == viewer, "spaces": spaces, "hidden": hidden, "updated_at": r.updated_at,
    }))
}

/// Portfolios the viewer made, and ones shared with everyone.
pub fn list(s: &Store, viewer: &str) -> Result<Value> {
    let ids: Vec<String> = s
        .conn()
        .prepare(
            "SELECT id FROM srv_portfolios WHERE owner = ?1 OR shared = 1
             ORDER BY owner != ?1, name COLLATE NOCASE",
        )?
        .query_map([viewer], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(r) = row(s, &id)? {
            out.push(summary(s, viewer, &r)?);
        }
    }
    Ok(json!({ "portfolios": out }))
}

/// Make or change a portfolio; only its maker may change it. Every space
/// must be one the maker is in.
pub fn save(s: &Store, actor: &str, b: &PortfolioB) -> Result<Value> {
    let name = b.name.trim();
    ensure!(
        !name.is_empty() && name.len() <= 200,
        "a portfolio needs a short name"
    );
    ensure!(
        b.spaces.len() <= 200,
        "a portfolio holds at most 200 spaces"
    );
    let mut spaces: Vec<String> = Vec::new();
    for sp in &b.spaces {
        ensure!(
            s.role(sp, actor)?.is_some(),
            "not found: no such space {sp}"
        );
        if !spaces.contains(sp) {
            spaces.push(sp.clone());
        }
    }
    let now = blastfurnace_proto::now_ms();
    let id = match b.id.as_deref().filter(|i| !i.is_empty()) {
        Some(id) => {
            let r = row(s, id)?.context("not found: no such portfolio")?;
            ensure!(
                r.owner == actor,
                "forbidden: only its maker can change a portfolio"
            );
            id.to_string()
        }
        None => blastfurnace_proto::new_id("pf"),
    };
    s.conn().execute(
        "INSERT INTO srv_portfolios(id, owner, name, spaces, shared, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, spaces = excluded.spaces,
           shared = excluded.shared, updated_at = excluded.updated_at",
        params![
            id,
            actor,
            name,
            serde_json::to_string(&spaces)?,
            b.shared,
            now
        ],
    )?;
    Ok(json!({ "ok": true, "id": id }))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let r = row(s, id)?.context("not found: no such portfolio")?;
    ensure!(
        r.owner == actor,
        "forbidden: only its maker can remove a portfolio"
    );
    s.conn()
        .execute("DELETE FROM srv_portfolios WHERE id = ?1", [id])?;
    Ok(())
}

/// One portfolio with the roll-up of each space the viewer is in, and
/// totals across them.
pub fn open(s: &Store, viewer: &str, id: &str, now: i64) -> Result<Value> {
    let r = row(s, id)?
        .filter(|r| r.owner == viewer || r.shared)
        .context("not found: no such portfolio")?;
    let mut v = summary(s, viewer, &r)?;
    let (spaces, _) = visible(s, viewer, &r.spaces)?;
    let rollup = s.portfolio_rollup(viewer, &spaces, now)?;
    let sum = |f: fn(&blastfurnace_engine::SpaceRollup) -> i64| rollup.iter().map(f).sum::<i64>();
    let count = |risk: &str| rollup.iter().filter(|x| x.risk == risk).count();
    v["totals"] = json!({
        "open": sum(|x| x.open), "done": sum(|x| x.done), "overdue": sum(|x| x.overdue),
        "milestones": sum(|x| x.milestones.len() as i64),
        "on_track": count("on_track"), "at_risk": count("at_risk"), "off_track": count("off_track"),
    });
    v["now"] = json!(now);
    v["spaces"] = serde_json::to_value(rollup)?;
    Ok(v)
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn put_one(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PortfolioB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| save(s, &a.account, &b))).await?,
    ))
}

async fn get_one(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| open(s, &a.account, &id, blastfurnace_proto::now_ms()))
        })
        .await?,
    ))
}

async fn del_one(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| remove(s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/portfolios", get(get_list).put(put_one))
        .route("/v1/portfolios/{id}", get(get_one).delete(del_one))
}
