// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pull requests that name tasks (feature `forge.tasks`).
//!
//! A pull request's branch name, title or description naming a task's
//! key (`WEB-12`, see `tasks.numbers`) links the two: the task's row lists
//! the pull request (`changes`), and the pull request's post says which
//! tasks it carries. A key after a closing word (`fixes`, `closes`,
//! `resolves`, `completes` and their other forms) marks it as one the pull
//! request finishes; any other mention only links.
//!
//! Then the server moves the tasks, as `@furnace`, by the space's flow
//! (`forge_settings`): when the pull request opens (`task_on_open`,
//! `doing` unless set), when a review is asked for or given
//! (`task_on_review`, `doing`), and when it merges (`task_on_merge`,
//! `done`, only the tasks it finishes). `none` leaves the task. A task
//! that is done or cancelled is never moved back, and only tasks in the
//! pull request's own space are moved.

use crate::forge::Ctx;
use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Op};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_task_links(
    pr_post TEXT NOT NULL,
    task TEXT NOT NULL,
    space TEXT NOT NULL,
    closes INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(pr_post, task)
);
CREATE INDEX IF NOT EXISTS srv_forge_task_links_task ON srv_forge_task_links(task);
CREATE TABLE IF NOT EXISTS srv_forge_task_flow(
    space TEXT PRIMARY KEY,
    on_open TEXT,
    on_review TEXT,
    on_merge TEXT,
    at INTEGER NOT NULL
);
"#;

const CLOSING: &[&str] = &[
    "close",
    "closes",
    "closed",
    "closing",
    "fix",
    "fixes",
    "fixed",
    "fixing",
    "resolve",
    "resolves",
    "resolved",
    "resolving",
    "complete",
    "completes",
    "completed",
    "completing",
];

/// The task keys a text names, each with whether a closing word comes
/// right before it (`Fixes WEB-12`, `closes: web-3`). Branch names count
/// too: `ken/web-12-login` names WEB-12.
pub fn keys_in(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = vec![];
    let mut prev = String::new();
    for raw in
        text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']'))
    {
        let word = raw.trim_matches(|c: char| matches!(c, ':' | '.' | '!' | '?' | '"' | '\''));
        if word.is_empty() {
            continue;
        }
        // A branch name: look at each part between slashes and underscores.
        for part in word.split(['/', '_']) {
            if let Some(k) = key_at_start(part) {
                let closes = CLOSING.contains(&prev.as_str());
                match out.iter_mut().find(|(x, _)| *x == k) {
                    Some(e) => e.1 |= closes,
                    None => out.push((k, closes)),
                }
            }
        }
        prev = word.to_ascii_lowercase();
    }
    out
}

/// `WEB-12`, `web-12` or `web-12-login` at the start of a word, as `WEB-12`.
fn key_at_start(w: &str) -> Option<String> {
    let (p, rest) = w.split_once('-')?;
    if !(1..=8).contains(&p.len())
        || !p.starts_with(|c: char| c.is_ascii_alphabetic())
        || !p.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 9 {
        return None;
    }
    let after = &rest[digits.len()..];
    if !(after.is_empty() || after.starts_with('-')) {
        return None;
    }
    Some(format!("{}-{digits}", p.to_ascii_uppercase()))
}

/// What moves a task when its pull request does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Moment {
    Open,
    Review,
    Merge,
}

/// The space's flow: the status for each moment, or None to leave it.
pub fn flow(s: &Store, space: &str) -> Result<[Option<String>; 3]> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT on_open, on_review, on_merge FROM srv_forge_task_flow WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (o, r, m) = row.unwrap_or_default();
    let pick = |v: Option<String>, d: &str| -> Option<String> {
        match v.as_deref() {
            None => Some(d.to_string()),
            Some("none") => None,
            Some(x) => Some(x.to_string()),
        }
    };
    Ok([pick(o, "doing"), pick(r, "doing"), pick(m, "done")])
}

/// `{task_on_open, task_on_review, task_on_merge}` for `forge_settings`.
pub fn flow_json(s: &Store, space: &str) -> Result<Value> {
    let [o, r, m] = flow(s, space)?;
    let v = |x: Option<String>| json!(x.unwrap_or_else(|| "none".into()));
    Ok(json!({"task_on_open": v(o), "task_on_review": v(r), "task_on_merge": v(m)}))
}

/// Sets what a `forge_settings` body names of the flow.
pub fn set_flow(s: &Store, space: &str, b: &Value) -> Result<()> {
    let keys = ["task_on_open", "task_on_review", "task_on_merge"];
    if !keys.iter().any(|k| b.get(*k).is_some()) {
        return Ok(());
    }
    let [mut o, mut r, mut m] = flow(s, space)?.map(|x| x.unwrap_or_else(|| "none".into()));
    for (k, slot) in keys.iter().zip([&mut o, &mut r, &mut m]) {
        if let Some(v) = b.get(*k) {
            let v = v.as_str().unwrap_or("none");
            anyhow::ensure!(
                matches!(v, "todo" | "doing" | "done" | "none"),
                "invalid: {k} is todo, doing, done or none"
            );
            *slot = v.to_string();
        }
    }
    s.conn().execute(
        "INSERT INTO srv_forge_task_flow(space, on_open, on_review, on_merge, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(space) DO UPDATE SET on_open = excluded.on_open, on_review = excluded.on_review,
           on_merge = excluded.on_merge, at = excluded.at",
        params![space, o, r, m, now_ms()],
    )?;
    Ok(())
}

/// Reads the keys a pull request names (title, description and branch),
/// links the tasks they name in the space, and moves them for `moment`.
/// Returns the tasks it moved.
pub(crate) fn on_pr(
    cx: &mut Ctx,
    pr_post: &str,
    texts: &[&str],
    moment: Moment,
) -> Result<Vec<String>> {
    let space = cx.space.to_string();
    let bot = cx.bot.account.clone();
    let mut keys: Vec<(String, bool)> = vec![];
    // The post's own title and description say it too (GitCafe, and
    // merges made from Blastfurnace, give no text).
    let own: Option<(String, String)> = cx
        .store
        .conn()
        .query_row(
            "SELECT title, body FROM posts WHERE id = ?1",
            [pr_post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let own = own.unwrap_or_default();
    for t in texts
        .iter()
        .copied()
        .chain([own.0.as_str(), own.1.as_str()])
    {
        for (k, c) in keys_in(t) {
            match keys.iter_mut().find(|(x, _)| *x == k) {
                Some(e) => e.1 |= c,
                None => keys.push((k, c)),
            }
        }
    }
    for (key, closes) in keys.iter().take(50) {
        let Some(task) = cx.store.task_by_key(&bot, key, Some(&space))? else {
            continue;
        };
        cx.store.conn().execute(
            "INSERT INTO srv_forge_task_links(pr_post, task, space, closes, at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(pr_post, task) DO UPDATE SET closes = max(closes, excluded.closes)",
            params![pr_post, task, space, closes, now_ms()],
        )?;
    }
    let linked: Vec<(String, bool)> = {
        let mut q = cx.store.conn().prepare(
            "SELECT task, closes FROM srv_forge_task_links WHERE pr_post = ?1 AND space = ?2",
        )?;
        let rows = q
            .query_map(params![pr_post, space], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    let [o, r, m] = flow(cx.store, &space)?;
    let want = match moment {
        Moment::Open => o,
        Moment::Review => r,
        Moment::Merge => m,
    };
    let Some(want) = want else {
        return Ok(vec![]);
    };
    let mut moved = vec![];
    for (task, closes) in linked {
        // Merging moves only what the pull request finishes.
        if moment == Moment::Merge && !closes {
            continue;
        }
        if move_task(cx, &task, &want)? {
            moved.push(task);
        }
    }
    Ok(moved)
}

/// Sets a task's status, keeping the rest; never reopens a closed task
/// or moves one backwards (doing to todo).
fn move_task(cx: &mut Ctx, task: &str, want: &str) -> Result<bool> {
    type Row = (
        String,
        Option<String>,
        String,
        Option<String>,
        Option<i64>,
        String,
        i64,
        String,
    );
    let row: Option<Row> = cx
        .store
        .conn()
        .query_row(
            "SELECT post, comment, title, owner, due, status, priority, labels FROM tasks WHERE id = ?1",
            [task],
            |x| {
                Ok((
                    x.get(0)?,
                    x.get(1)?,
                    x.get(2)?,
                    x.get(3)?,
                    x.get(4)?,
                    x.get(5)?,
                    x.get(6)?,
                    x.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((post, comment, title, owner, due, status, priority, labels)) = row else {
        return Ok(false);
    };
    let rank = |s: &str| match s {
        "todo" => 0,
        "doing" => 1,
        _ => 2,
    };
    if status == want || rank(&status) >= rank(want) {
        return Ok(false);
    }
    cx.apply(Op::TaskSet {
        task: task.to_string(),
        post,
        comment,
        title,
        owner,
        due,
        status: serde_json::from_value(json!(want))?,
        priority: priority.clamp(0, 255) as u8,
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        start: None,
        milestone: None,
        depends_on: None,
        clear: vec![],
        estimate_minutes: None,
        work: Default::default(),
    })?;
    Ok(true)
}

/// The pull requests linked to a task: `[{post, title, state, closes}]`.
pub fn changes_of(s: &Store, task: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare(
        "SELECT l.pr_post, p.title, l.closes, p.card FROM srv_forge_task_links l
         JOIN posts p ON p.id = l.pr_post AND p.deleted = 0 WHERE l.task = ?1 ORDER BY l.at",
    )?;
    let rows: Vec<(String, String, bool, Option<String>)> = q
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(post, title, closes, card)| {
            let state = card
                .and_then(|c| serde_json::from_str::<Value>(&c).ok())
                .and_then(|c| {
                    c["fields"].as_array().and_then(|f| {
                        f.iter()
                            .find(|x| x["label"] == "State")
                            .and_then(|x| x["value"].as_str().map(str::to_ascii_lowercase))
                    })
                })
                .unwrap_or_else(|| "open".into());
            json!({"post": post, "title": title, "state": state, "closes": closes})
        })
        .collect())
}

/// The tasks a pull request's post carries: `[{task, key, title, status, closes}]`.
pub fn tasks_of(s: &Store, pr_post: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare(
        "SELECT l.task, t.title, t.status, l.closes FROM srv_forge_task_links l
         JOIN tasks t ON t.id = l.task WHERE l.pr_post = ?1 ORDER BY t.number",
    )?;
    let rows: Vec<(String, String, String, bool)> = q
        .query_map([pr_post], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(task, title, status, closes)| {
            let key = s.task_number(&task)?.map(|(_, k)| k);
            Ok(json!({"task": task, "key": key, "title": title, "status": status, "closes": closes}))
        })
        .collect()
}

#[derive(serde::Deserialize)]
struct TaskQ {
    task: String,
}

/// `GET /v1/forge/task-changes?task=`: the pull requests linked to a task,
/// for people in its space.
async fn task_changes(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<TaskQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space: String = s
                    .conn()
                    .query_row("SELECT space FROM tasks WHERE id = ?1", [&q.task], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .context("not found")?;
                s.role(&space, &a.account)?.context("not found")?;
                Ok(json!({"task": q.task, "changes": changes_of(s, &q.task)?}))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/forge/task-changes", get(task_changes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_keys_and_closing_words() {
        assert_eq!(
            keys_in("Fixes WEB-12 and refs web-3. Closes: API-7"),
            vec![
                ("WEB-12".to_string(), true),
                ("WEB-3".to_string(), false),
                ("API-7".to_string(), true)
            ]
        );
        assert_eq!(
            keys_in("ken/web-12-login"),
            vec![("WEB-12".to_string(), false)]
        );
        assert_eq!(
            keys_in("feature_WEB-4_x"),
            vec![("WEB-4".to_string(), false)]
        );
        // Not keys: versions, dates, words with hyphens.
        assert_eq!(keys_in("2026-12-22 re-run"), vec![]);
        assert_eq!(
            keys_in("fixes (WEB-1), WEB-1"),
            vec![("WEB-1".to_string(), true)]
        );
        assert_eq!(key_at_start("WEB-12a"), None);
        assert_eq!(key_at_start("TOOLONGPREFIX-1"), None);
    }
}
