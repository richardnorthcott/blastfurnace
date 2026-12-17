// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jujutsu changes.
//!
//! In Jujutsu (jj) a change keeps its change id while its commit is
//! rewritten again and again (amend, rebase, split). A post linked to a
//! change keeps pointing at the right work after every rewrite, where a
//! commit hash would go stale.
//!
//! Forges only see Git commits, so the people and agents working in a jj
//! repository tell the server which commits belong to which change
//! (`PUT /v1/changes`, done by the client's `jj_publish`). With that the
//! server:
//!
//! - links a pull request's post to the change at its head, both when the
//!   forge reports a new head and when the mapping arrives later;
//! - names the change in "pushed new commits" notes;
//! - answers which change a commit belongs to, its latest commit, its
//!   history and the posts linked to it (`GET /v1/changes`).
//!
//! Anyone can also link a post to a change by hand (`POST /v1/changes/link`).
//! Repositories are named as the forge names them (`owner/name`).

use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{ensure, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_changes(
    repo TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    change TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(repo, commit_id)
);
CREATE INDEX IF NOT EXISTS srv_changes_change ON srv_changes(repo, change, at);
CREATE TABLE IF NOT EXISTS srv_change_links(
    post TEXT NOT NULL,
    repo TEXT NOT NULL,
    change TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(post, repo, change)
);
CREATE INDEX IF NOT EXISTS srv_change_links_change ON srv_change_links(repo, change);
"#;

/// A jj change id: "reverse hex" (the letters k to z), shortened or full.
pub fn valid_change(c: &str) -> bool {
    (8..=64).contains(&c.len()) && c.bytes().all(|b| (b'k'..=b'z').contains(&b))
}

/// A Git commit id, SHA-1 or SHA-256.
pub fn valid_commit(c: &str) -> bool {
    (c.len() == 40 || c.len() == 64) && c.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_repo(r: &str) -> bool {
    !r.is_empty()
        && r.len() <= 200
        && r.contains('/')
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Seen {
    pub change: String,
    pub commit: String,
    #[serde(default)]
    pub title: String,
    /// The change this one sits on (its first parent): what makes a jj
    /// stack (`forge_stacks`). Left out keeps what's known; "" clears it.
    #[serde(default)]
    pub parent: Option<String>,
}

/// The change a commit belongs to, if someone has said.
pub fn change_of(s: &Store, repo: &str, commit: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT change FROM srv_changes WHERE repo = ?1 AND commit_id = ?2",
            params![repo, commit.to_ascii_lowercase()],
            |r| r.get(0),
        )
        .optional()?)
}

/// Links a post to a change; true when it's new.
pub fn link(s: &Store, post: &str, repo: &str, change: &str, by: &str) -> Result<bool> {
    Ok(s.conn().execute(
        "INSERT OR IGNORE INTO srv_change_links(post, repo, change, by, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![post, repo, change, by, blastfurnace_proto::now_ms()],
    )? == 1)
}

/// Records which commits belong to which changes, and links the posts of
/// pull requests whose head is one of those commits. Returns (recorded,
/// posts linked).
pub fn put(s: &Store, account: &str, repo: &str, seen: &[Seen]) -> Result<(usize, usize)> {
    ensure!(valid_repo(repo), "invalid: repo is owner/name");
    let now = blastfurnace_proto::now_ms();
    let (mut n, mut linked) = (0, 0);
    for x in seen.iter().take(2_000) {
        let commit = x.commit.to_ascii_lowercase();
        if !valid_change(&x.change) || !valid_commit(&commit) {
            continue;
        }
        let title: String = x.title.chars().take(200).collect();
        n += s.conn().execute(
            "INSERT INTO srv_changes(repo, commit_id, change, title, by, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(repo, commit_id) DO UPDATE SET change = excluded.change, title = excluded.title
             WHERE srv_changes.change != excluded.change OR srv_changes.title != excluded.title",
            params![repo, commit, x.change, title, account, now],
        )?;
        // Left out keeps what's known; "" says it sits on nothing sent.
        match x.parent.as_deref() {
            Some(p) if valid_change(p) && p != x.change => s.conn().execute(
                "INSERT INTO srv_change_parents(repo, change, parent, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, change) DO UPDATE SET parent = excluded.parent, at = excluded.at",
                params![repo, x.change, p, now],
            )?,
            Some(_) => s.conn().execute(
                "DELETE FROM srv_change_parents WHERE repo = ?1 AND change = ?2",
                params![repo, x.change],
            )?,
            None => 0,
        };
        // Pull requests in this repository with this commit at their head.
        let posts: Vec<String> = s
            .conn()
            .prepare(
                "SELECT l.post FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
                 WHERE l.sha = ?1 AND l.kind = 'pr' AND (l.key LIKE ?2 || '#%' OR l.key LIKE ?2 || '!%')",
            )?
            .query_map(params![commit, repo], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for p in posts {
            if link(s, &p, repo, &x.change, account)? {
                linked += 1;
            }
        }
    }
    Ok((n, linked))
}

fn can_see(s: &Store, account: &str, post: &str) -> Result<bool> {
    let space: Option<String> = s
        .conn()
        .query_row(
            "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match space {
        Some(sp) => s.role(&sp, account)?.is_some(),
        None => false,
    })
}

/// A change: its latest commit, history (newest first) and the posts
/// linked to it that `account` can see.
pub fn describe(s: &Store, account: &str, repo: &str, change: &str) -> Result<Value> {
    let history: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT commit_id, title, by, at FROM srv_changes WHERE repo = ?1 AND change = ?2
             ORDER BY at DESC, rowid DESC LIMIT 100",
        )?
        .query_map(params![repo, change], |r| {
            Ok(json!({
                "commit": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "by": r.get::<_, String>(2)?,
                "at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let posts: Vec<String> = s
        .conn()
        .prepare("SELECT post FROM srv_change_links WHERE repo = ?1 AND change = ?2 ORDER BY at")?
        .query_map(params![repo, change], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut visible = vec![];
    for p in posts {
        if can_see(s, account, &p)? {
            visible.push(p);
        }
    }
    Ok(json!({
        "repo": repo,
        "change": change,
        "commit": history.first().map(|h| h["commit"].clone()),
        "title": history.first().map(|h| h["title"].clone()),
        "history": history,
        "posts": visible,
    }))
}

/// The changes linked to a post.
pub fn of_post(s: &Store, post: &str) -> Result<Vec<(String, String)>> {
    Ok(s.conn()
        .prepare("SELECT repo, change FROM srv_change_links WHERE post = ?1 ORDER BY at")?
        .query_map([post], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

#[derive(Deserialize)]
struct PutB {
    repo: String,
    changes: Vec<Seen>,
}

#[derive(Deserialize)]
struct GetQ {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    change: Option<String>,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    post: Option<String>,
}

#[derive(Deserialize)]
struct LinkB {
    post: String,
    repo: String,
    change: String,
}

fn bad(m: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, format!("invalid: {m}"))
}

async fn put_changes(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PutB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if !valid_repo(&b.repo) {
        return Err(bad("repo is owner/name"));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let (n, linked) = put(s, &a.account, &b.repo, &b.changes)?;
                Ok(json!({ "ok": true, "recorded": n, "linked": linked }))
            })
        })
        .await?,
    ))
}

async fn get_changes(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<GetQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                if let Some(post) = &q.post {
                    if !can_see(s, &a.account, post)? {
                        return Ok(json!({ "changes": [] }));
                    }
                    let mut out = vec![];
                    for (repo, change) in of_post(s, post)? {
                        out.push(describe(s, &a.account, &repo, &change)?);
                    }
                    return Ok(json!({ "changes": out }));
                }
                let repo = q.repo.clone().unwrap_or_default();
                let change = match (&q.change, &q.commit) {
                    (Some(c), _) => Some(c.clone()),
                    (None, Some(c)) => change_of(s, &repo, c)?,
                    (None, None) => anyhow::bail!("invalid: give change, commit or post"),
                };
                match change {
                    Some(c) => describe(s, &a.account, &repo, &c),
                    None => Ok(json!({ "repo": repo, "change": null })),
                }
            })
        })
        .await?,
    ))
}

async fn link_change(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if !valid_repo(&b.repo) || !valid_change(&b.change) {
        return Err(bad("repo is owner/name and change a jj change id"));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(can_see(s, &a.account, &b.post)?, "no such post");
                let new = link(s, &b.post, &b.repo, &b.change, &a.account)?;
                Ok(json!({ "ok": true, "new": new }))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/changes", get(get_changes).put(put_changes))
        .route("/v1/changes/link", post(link_change))
}
