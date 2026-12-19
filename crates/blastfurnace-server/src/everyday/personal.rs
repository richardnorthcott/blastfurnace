// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A person's own settings, the same on every device (feature `mute`,
//! `folders`, and the person's side of `receipts` and `translate`).
//!
//! - **Mutes**: a space or a post, until a time or for good. A muted space
//!   or post raises nothing in Needs you or off the app (the Tuyeres), except
//!   direct mentions of you, unless the mute says `mentions: false`.
//! - **Folders**: your own groups of spaces for the sidebar, in your order.
//!   Only you see them; a space can be in one folder of yours.
//! - **Preferences**: whether you share read receipts (`read_receipts`, on
//!   unless turned off; off also hides others' receipts from you), and the
//!   language to translate into (`translate_to`) and whether to do it by
//!   itself (`auto_translate`).
//!
//! - **Noise**: how much reaches you (feature `noise`, `super::noise`).
//!
//! Devices fetch them with `GET /v1/personal?since=REV` on every sync, as
//! they do read state: the answer is short when nothing changed. Only you
//! see your own.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mutes(
    account TEXT NOT NULL,
    target TEXT NOT NULL,
    kind TEXT NOT NULL,
    until INTEGER,
    mentions INTEGER NOT NULL DEFAULT 1,
    at INTEGER NOT NULL,
    PRIMARY KEY(account, target)
);
CREATE TABLE IF NOT EXISTS srv_folders(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    spaces TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_folders_account ON srv_folders(account, position);
CREATE TABLE IF NOT EXISTS srv_person_prefs(
    account TEXT PRIMARY KEY,
    read_receipts INTEGER,
    translate_to TEXT NOT NULL DEFAULT '',
    auto_translate INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_personal_rev(
    account TEXT PRIMARY KEY,
    rev INTEGER NOT NULL
);
"#;

/// Mutes per person, at most.
const MAX_MUTES: i64 = 2_000;
/// Folders per person, at most.
const MAX_FOLDERS: i64 = 100;

pub(crate) fn bump(s: &Store, account: &str) -> Result<i64> {
    s.conn().execute(
        "INSERT INTO srv_personal_rev(account, rev) VALUES (?1, 1)
         ON CONFLICT(account) DO UPDATE SET rev = rev + 1",
        [account],
    )?;
    rev(s, account)
}

fn rev(s: &Store, account: &str) -> Result<i64> {
    Ok(s.conn()
        .query_row(
            "SELECT rev FROM srv_personal_rev WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

// MARK: mutes

#[derive(Debug, Default, Deserialize)]
pub struct MuteReq {
    /// A space or a post (or comment: its post is muted).
    pub target: String,
    #[serde(default = "yes")]
    pub on: bool,
    /// When the mute ends (ms); none: until you unmute.
    #[serde(default)]
    pub until: Option<i64>,
    /// Whether direct mentions of you still come through (default yes).
    #[serde(default)]
    pub mentions: Option<bool>,
}

fn yes() -> bool {
    true
}

pub fn set_mute(s: &Store, account: &str, r: &MuteReq) -> Result<Value> {
    let t = r.target.trim();
    ensure!(!t.is_empty(), "invalid: give target, a space or a post");
    let is_space: bool = s
        .conn()
        .prepare("SELECT 1 FROM spaces WHERE id = ?1")?
        .exists([t])?;
    let (target, kind) = if is_space {
        ensure!(s.role(t, account)?.is_some(), "not found: no such space");
        (t.to_string(), "space")
    } else {
        let (space, post) =
            crate::chat::target_of(s, t)?.context("not found: no such space or post")?;
        ensure!(
            s.role(&space, account)?.is_some(),
            "not found: no such space or post"
        );
        (post, "post")
    };
    if !r.on {
        s.conn().execute(
            "DELETE FROM srv_mutes WHERE account = ?1 AND target = ?2",
            params![account, target],
        )?;
        bump(s, account)?;
        return Ok(json!({"target": target, "kind": kind, "muted": false}));
    }
    let now = now_ms();
    if let Some(u) = r.until {
        ensure!(u > now, "invalid: until is a time to come");
    }
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_mutes WHERE account = ?1",
        [account],
        |x| x.get(0),
    )?;
    ensure!(
        n < MAX_MUTES,
        "invalid: you have {MAX_MUTES} mutes; unmute some first"
    );
    s.conn().execute(
        "INSERT INTO srv_mutes(account, target, kind, until, mentions, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account, target) DO UPDATE SET until = excluded.until, mentions = excluded.mentions, at = excluded.at",
        params![account, target, kind, r.until, r.mentions.unwrap_or(true), now],
    )?;
    bump(s, account)?;
    Ok(
        json!({"target": target, "kind": kind, "muted": true, "until": r.until, "mentions": r.mentions.unwrap_or(true)}),
    )
}

/// Your mutes in force, newest first.
pub fn mutes(s: &Store, account: &str) -> Result<Value> {
    let now = now_ms();
    s.conn().execute(
        "DELETE FROM srv_mutes WHERE account = ?1 AND until IS NOT NULL AND until <= ?2",
        params![account, now],
    )?;
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT m.target, m.kind, m.until, m.mentions, m.at,
                    coalesce((SELECT name FROM spaces WHERE id = m.target), (SELECT title FROM posts WHERE id = m.target), '')
             FROM srv_mutes m WHERE m.account = ?1 ORDER BY m.at DESC, m.target",
        )?
        .query_map([account], |r| {
            Ok(json!({"target": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?,
                      "until": r.get::<_, Option<i64>>(2)?, "mentions": r.get::<_, bool>(3)?,
                      "muted_at": r.get::<_, i64>(4)?, "name": r.get::<_, String>(5)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
}

/// Whether `account` muted the space or post now: `Some(mentions pass)`.
pub fn muted(s: &Store, account: &str, space: &str, post: &str) -> Result<Option<bool>> {
    let now = now_ms();
    let rows: Vec<bool> = s
        .conn()
        .prepare(
            "SELECT mentions FROM srv_mutes WHERE account = ?1 AND target IN (?2, ?3)
             AND (until IS NULL OR until > ?4)",
        )?
        .query_map(params![account, space, post, now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok((!rows.is_empty()).then(|| rows.iter().all(|m| *m)))
}

// MARK: folders

#[derive(Debug, Default, Deserialize)]
pub struct FolderReq {
    /// A folder of yours to change; none makes one.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// The spaces in it, in order (replaces the list).
    #[serde(default)]
    pub spaces: Option<Vec<String>>,
    /// Its place among your folders, from 0.
    #[serde(default)]
    pub position: Option<i64>,
}

pub fn set_folder(s: &Store, account: &str, r: &FolderReq) -> Result<Value> {
    let now = now_ms();
    let id = match &r.id {
        Some(id) => {
            let mine: bool = s
                .conn()
                .prepare("SELECT 1 FROM srv_folders WHERE id = ?1 AND account = ?2")?
                .exists(params![id, account])?;
            ensure!(mine, "not found: no such folder");
            id.clone()
        }
        None => {
            let n: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_folders WHERE account = ?1",
                [account],
                |x| x.get(0),
            )?;
            ensure!(n < MAX_FOLDERS, "invalid: at most {MAX_FOLDERS} folders");
            let name = r.name.as_deref().map(str::trim).unwrap_or("");
            ensure!(!name.is_empty(), "invalid: give the folder a name");
            let id = new_id("fd");
            s.conn().execute(
                "INSERT INTO srv_folders(id, account, name, position, spaces, updated_at) VALUES (?1, ?2, ?3, ?4, '[]', ?5)",
                params![id, account, name, n, now],
            )?;
            id
        }
    };
    if let Some(n) = &r.name {
        let n: String = n.trim().chars().take(80).collect();
        ensure!(!n.is_empty(), "invalid: give the folder a name");
        s.conn().execute(
            "UPDATE srv_folders SET name = ?2 WHERE id = ?1",
            params![id, n],
        )?;
    }
    if let Some(list) = &r.spaces {
        let mut keep: Vec<String> = vec![];
        for sp in list {
            ensure!(
                s.role(sp, account)?.is_some(),
                "not found: no such space {sp}"
            );
            if !keep.contains(sp) {
                keep.push(sp.clone());
            }
        }
        ensure!(
            keep.len() <= 500,
            "invalid: a folder holds at most 500 spaces"
        );
        // A space is in one folder of yours: take it out of the others.
        let others: Vec<(String, String)> = s
            .conn()
            .prepare("SELECT id, spaces FROM srv_folders WHERE account = ?1 AND id != ?2")?
            .query_map(params![account, id], |x| Ok((x.get(0)?, x.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (oid, j) in others {
            let v: Vec<String> = serde_json::from_str(&j).unwrap_or_default();
            let left: Vec<&String> = v.iter().filter(|x| !keep.contains(x)).collect();
            if left.len() != v.len() {
                s.conn().execute(
                    "UPDATE srv_folders SET spaces = ?2, updated_at = ?3 WHERE id = ?1",
                    params![oid, serde_json::to_string(&left)?, now],
                )?;
            }
        }
        s.conn().execute(
            "UPDATE srv_folders SET spaces = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&keep)?],
        )?;
    }
    if let Some(p) = r.position {
        let mut ids: Vec<String> = s
            .conn()
            .prepare(
                "SELECT id FROM srv_folders WHERE account = ?1 AND id != ?2 ORDER BY position, id",
            )?
            .query_map(params![account, id], |x| x.get(0))?
            .collect::<Result<_, _>>()?;
        let at = (p.max(0) as usize).min(ids.len());
        ids.insert(at, id.clone());
        for (i, f) in ids.iter().enumerate() {
            s.conn().execute(
                "UPDATE srv_folders SET position = ?2 WHERE id = ?1",
                params![f, i as i64],
            )?;
        }
    }
    s.conn().execute(
        "UPDATE srv_folders SET updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    bump(s, account)?;
    let all = folders(s, account)?;
    Ok(all
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["id"] == id.as_str())
        .cloned()
        .unwrap_or(Value::Null))
}

pub fn delete_folder(s: &Store, account: &str, id: &str) -> Result<Value> {
    let n = s.conn().execute(
        "DELETE FROM srv_folders WHERE id = ?1 AND account = ?2",
        params![id, account],
    )?;
    ensure!(n == 1, "not found: no such folder");
    bump(s, account)?;
    Ok(json!({"deleted": id}))
}

/// Your folders in order; spaces you left drop out.
pub fn folders(s: &Store, account: &str) -> Result<Value> {
    let rows: Vec<(String, String, i64, String)> = s
        .conn()
        .prepare(
            "SELECT id, name, position, spaces FROM srv_folders WHERE account = ?1 ORDER BY position, id",
        )?
        .query_map([account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, name, pos, j) in rows {
        let v: Vec<String> = serde_json::from_str(&j).unwrap_or_default();
        let mut spaces = vec![];
        for sp in v {
            if s.role(&sp, account)?.is_some() {
                spaces.push(sp);
            }
        }
        out.push(json!({"id": id, "name": name, "position": pos, "spaces": spaces}));
    }
    Ok(json!(out))
}

// MARK: preferences

#[derive(Debug, Clone, Default)]
pub struct Prefs {
    /// Share (and see) read receipts; `None` is the default, on.
    pub read_receipts: Option<bool>,
    pub translate_to: String,
    pub auto_translate: bool,
}

pub fn prefs(s: &Store, account: &str) -> Result<Prefs> {
    Ok(s.conn()
        .query_row(
            "SELECT read_receipts, translate_to, auto_translate FROM srv_person_prefs WHERE account = ?1",
            [account],
            |r| {
                Ok(Prefs {
                    read_receipts: r.get(0)?,
                    translate_to: r.get(1)?,
                    auto_translate: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn prefs_json(p: &Prefs) -> Value {
    json!({"read_receipts": p.read_receipts.unwrap_or(true), "read_receipts_set": p.read_receipts.is_some(),
           "translate_to": p.translate_to, "auto_translate": p.auto_translate})
}

/// A language tag such as `en`, `ja` or `pt-BR`.
pub fn lang_ok(l: &str) -> bool {
    let mut parts = l.split('-');
    let first = parts.next().unwrap_or("");
    (2..=3).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
        && l.len() <= 20
}

pub fn set_prefs(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let mut p = prefs(s, account)?;
    if let Some(v) = b.get("read_receipts") {
        p.read_receipts = if v.is_null() {
            None
        } else {
            Some(
                v.as_bool()
                    .context("invalid: read_receipts is true or false")?,
            )
        };
    }
    if let Some(v) = b.get("translate_to") {
        let l = v.as_str().unwrap_or("").trim().to_string();
        ensure!(
            l.is_empty() || lang_ok(&l),
            "invalid: translate_to is a language tag such as en, ja or pt-BR"
        );
        p.translate_to = l;
    }
    if let Some(v) = b.get("auto_translate") {
        p.auto_translate = v
            .as_bool()
            .context("invalid: auto_translate is true or false")?;
    }
    ensure!(
        !p.auto_translate || !p.translate_to.is_empty(),
        "invalid: auto_translate needs translate_to, the language to translate into"
    );
    s.conn().execute(
        "INSERT INTO srv_person_prefs(account, read_receipts, translate_to, auto_translate, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(account) DO UPDATE SET read_receipts = excluded.read_receipts, translate_to = excluded.translate_to,
           auto_translate = excluded.auto_translate, updated_at = excluded.updated_at",
        params![account, p.read_receipts, p.translate_to, p.auto_translate, now_ms()],
    )?;
    bump(s, account)?;
    Ok(prefs_json(&p))
}

/// Everything personal, or `{rev, changed: false}` when nothing changed
/// since `since`.
pub fn personal(s: &Store, account: &str, since: i64) -> Result<Value> {
    let r = rev(s, account)?;
    // Mutes that ended since are dropped here, which changes the answer.
    let ended: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_mutes WHERE account = ?1 AND until IS NOT NULL AND until <= ?2",
        params![account, now_ms()],
        |x| x.get(0),
    )?;
    if since == r && ended == 0 && since > 0 {
        return Ok(json!({"rev": r, "changed": false}));
    }
    let r = if ended > 0 {
        s.conn().execute(
            "DELETE FROM srv_mutes WHERE account = ?1 AND until IS NOT NULL AND until <= ?2",
            params![account, now_ms()],
        )?;
        bump(s, account)?
    } else {
        r
    };
    Ok(json!({
        "rev": r, "changed": true,
        "mutes": mutes(s, account)?,
        "folders": folders(s, account)?,
        "prefs": prefs_json(&prefs(s, account)?),
        "noise": super::noise::get_json(s, account)?,
    }))
}

// MARK: routes

#[derive(Deserialize)]
struct SinceQ {
    #[serde(default)]
    since: i64,
}

async fn personal_get(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SinceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| personal(s, &a.account, q.since))).await?,
    ))
}

async fn mutes_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| mutes(s, &a.account))).await?,
    ))
}

async fn mutes_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<MuteReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_mute(s, &a.account, &b))).await?,
    ))
}

async fn folders_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| folders(s, &a.account))).await?,
    ))
}

async fn folders_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<FolderReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_folder(s, &a.account, &b))).await?,
    ))
}

async fn folder_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| delete_folder(s, &a.account, &id))).await?,
    ))
}

async fn prefs_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_prefs(s, &a.account, &b))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/personal", get(personal_get))
        .route("/v1/personal/prefs", put(prefs_put))
        .route("/v1/mutes", get(mutes_get).put(mutes_put))
        .route("/v1/folders", get(folders_get).put(folders_put))
        .route("/v1/folders/{id}", delete(folder_delete))
}
