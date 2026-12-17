// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Categories (feature `categories`): ordered, named groups of the
//! server's spaces, the same for everyone, like Discord's channel
//! categories. A server here is what Discord calls a server, so its
//! categories are the server's.
//!
//! Server admins make, rename, order and delete categories. Putting a
//! space in a category (or taking it out) is managing that space: it needs
//! `manage.space` there (`perms::can`), or a server admin. Everyone sees
//! the categories with the spaces in them they can see (theirs, and open
//! ones). The community directory's `category` (art, gaming…) is something
//! else: what a listed community is about, for finding it.
//!
//! Personal folders, which only you see, are in `personal`.

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_categories(
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_space_category(
    space TEXT PRIMARY KEY,
    category TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_space_category_cat ON srv_space_category(category, position);
"#;

const MAX_CATEGORIES: i64 = 200;

#[derive(Debug, Default, Deserialize)]
pub struct CategoryReq {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub position: Option<i64>,
    #[serde(default)]
    pub delete: bool,
}

fn reorder(s: &Store, id: &str, p: i64) -> Result<()> {
    let mut ids: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_categories WHERE id != ?1 ORDER BY position, id")?
        .query_map([id], |x| x.get(0))?
        .collect::<Result<_, _>>()?;
    let at = (p.max(0) as usize).min(ids.len());
    ids.insert(at, id.to_string());
    for (i, c) in ids.iter().enumerate() {
        s.conn().execute(
            "UPDATE srv_categories SET position = ?2 WHERE id = ?1",
            params![c, i as i64],
        )?;
    }
    Ok(())
}

/// Makes, renames, moves or deletes a category (server admins).
pub fn set(s: &Store, actor: &str, r: &CategoryReq) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins make and order categories"
    );
    let id = match &r.id {
        Some(id) => {
            let have: bool = s
                .conn()
                .prepare("SELECT 1 FROM srv_categories WHERE id = ?1")?
                .exists([id])?;
            ensure!(have, "not found: no such category");
            if r.delete {
                s.conn()
                    .execute("DELETE FROM srv_categories WHERE id = ?1", [id])?;
                s.conn()
                    .execute("DELETE FROM srv_space_category WHERE category = ?1", [id])?;
                db::audit(s, actor, "category_delete", id)?;
                return Ok(json!({"deleted": id}));
            }
            id.clone()
        }
        None => {
            let name = r.name.as_deref().map(str::trim).unwrap_or("");
            ensure!(!name.is_empty(), "invalid: give the category a name");
            let n: i64 = s
                .conn()
                .query_row("SELECT count(*) FROM srv_categories", [], |x| x.get(0))?;
            ensure!(
                n < MAX_CATEGORIES,
                "invalid: at most {MAX_CATEGORIES} categories"
            );
            let id = new_id("cat");
            s.conn().execute(
                "INSERT INTO srv_categories(id, name, position, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, name.chars().take(80).collect::<String>(), n, actor, now_ms()],
            )?;
            id
        }
    };
    if let Some(n) = &r.name {
        let n: String = n.trim().chars().take(80).collect();
        ensure!(!n.is_empty(), "invalid: give the category a name");
        s.conn().execute(
            "UPDATE srv_categories SET name = ?2 WHERE id = ?1",
            params![id, n],
        )?;
    }
    if let Some(p) = r.position {
        reorder(s, &id, p)?;
    }
    db::audit(s, actor, "category_set", &id)?;
    one(s, actor, &id)
}

/// The category named `name`, made if there isn't one (imports, as @furnace).
pub fn ensure_named(s: &Store, by: &str, name: &str) -> Result<String> {
    let name: String = name.trim().chars().take(80).collect();
    if let Some(id) = s
        .conn()
        .query_row(
            "SELECT id FROM srv_categories WHERE lower(name) = lower(?1) ORDER BY position LIMIT 1",
            [&name],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    let n: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM srv_categories", [], |x| x.get(0))?;
    let id = new_id("cat");
    s.conn().execute(
        "INSERT INTO srv_categories(id, name, position, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, name, n, by, now_ms()],
    )?;
    Ok(id)
}

/// Puts a space in a category at a place (or takes it out), without the
/// permission check (imports).
pub fn place(s: &Store, space: &str, category: Option<&str>, position: Option<i64>) -> Result<()> {
    match category {
        None => {
            s.conn()
                .execute("DELETE FROM srv_space_category WHERE space = ?1", [space])?;
        }
        Some(c) => {
            let p = match position {
                Some(p) => p,
                None => s.conn().query_row(
                    "SELECT coalesce(max(position) + 1, 0) FROM srv_space_category WHERE category = ?1 AND space != ?2",
                    params![c, space],
                    |x| x.get(0),
                )?,
            };
            // Put it at that place, and number the category's spaces again.
            let mut order: Vec<String> = s
                .conn()
                .prepare(
                    "SELECT space FROM srv_space_category WHERE category = ?1 AND space != ?2
                     ORDER BY position, space",
                )?
                .query_map(params![c, space], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let at = (p.max(0) as usize).min(order.len());
            order.insert(at, space.to_string());
            s.conn().execute(
                "INSERT INTO srv_space_category(space, category, position) VALUES (?1, ?2, ?3)
                 ON CONFLICT(space) DO UPDATE SET category = excluded.category, position = excluded.position",
                params![space, c, at as i64],
            )?;
            for (i, sp) in order.iter().enumerate() {
                s.conn().execute(
                    "UPDATE srv_space_category SET position = ?1 WHERE space = ?2",
                    params![i as i64, sp],
                )?;
            }
        }
    }
    Ok(())
}

/// `space_category {space, category | null, position?}`: needs
/// `manage.space` in the space, or a server admin.
pub fn set_space(
    s: &Store,
    actor: &str,
    space: &str,
    category: Option<&str>,
    position: Option<i64>,
) -> Result<Value> {
    ensure!(
        s.role(space, actor)?.is_some() || db::is_admin(s, actor)?,
        "not found: no such space"
    );
    ensure!(
        crate::perms::can(s, actor, space, "manage.space")? || db::is_admin(s, actor)?,
        "forbidden: putting a space in a category needs manage.space there"
    );
    if let Some(c) = category {
        let have: bool = s
            .conn()
            .prepare("SELECT 1 FROM srv_categories WHERE id = ?1")?
            .exists([c])?;
        ensure!(have, "not found: no such category");
    }
    place(s, space, category, position)?;
    Ok(json!({"space": space, "category": category, "position": position}))
}

fn visible_spaces(s: &Store, viewer: &str, category: &str) -> Result<Vec<Value>> {
    let rows: Vec<(String, String, String, i64)> = s
        .conn()
        .prepare(
            "SELECT c.space, sp.name, sp.kind, c.position FROM srv_space_category c JOIN spaces sp ON sp.id = c.space
             WHERE c.category = ?1 AND sp.archived = 0
               AND (sp.kind = 'open' OR EXISTS (SELECT 1 FROM members m WHERE m.space = sp.id AND m.account = ?2))
             ORDER BY c.position, lower(sp.name)",
        )?
        .query_map(params![category, viewer], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, name, kind, p)| json!({"space": id, "name": name, "kind": kind, "position": p}))
        .collect())
}

fn one(s: &Store, viewer: &str, id: &str) -> Result<Value> {
    let (name, pos): (String, i64) = s
        .conn()
        .query_row(
            "SELECT name, position FROM srv_categories WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such category")?;
    Ok(json!({"id": id, "name": name, "position": pos, "spaces": visible_spaces(s, viewer, id)?}))
}

/// Every category in order, each with the spaces in it the viewer can see.
pub fn list(s: &Store, viewer: &str) -> Result<Value> {
    let ids: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_categories ORDER BY position, id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let out = ids
        .iter()
        .map(|id| one(s, viewer, id))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!(out))
}

#[derive(Deserialize)]
struct PlaceReq {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    position: Option<i64>,
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn set_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<CategoryReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set(s, &a.account, &b))).await?,
    ))
}

async fn place_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<PlaceReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| set_space(s, &a.account, &space, b.category.as_deref(), b.position))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/categories", get(list_route).post(set_route))
        .route("/v1/spaces/{id}/category", put(place_route))
}
