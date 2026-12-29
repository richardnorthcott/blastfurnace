// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The merge queue: one per forge connection (repository).
//!
//! `queue_add` puts an open pull request in the queue. On GitHub, when the
//! base branch's rules include a merge queue, the pull request goes into
//! GitHub's own queue (GraphQL `enqueuePullRequest`) and GitHub merges it;
//! the server follows along from webhooks. Everywhere else the server runs
//! a serial queue: the first pull request is merged once its checks have
//! passed (or it has none), with the method it was queued with and as the
//! person who queued it; then the next. A pull request whose checks fail,
//! that the forge says can't be merged, or whose merge the forge refuses
//! is dropped, with a note in its post saying why; if the space has a
//! fixer agent (`forge_settings`), a run is asked of it to fix it,
//! otherwise the note says nobody was asked. Mergeability is read again
//! from the forge before every merge, so a pull request that the previous
//! merge put in conflict is dropped rather than merged.
//!
//! The queue moves when it changes, after every delivery from the forge
//! (a check finishing, say) and once a minute.

use crate::forge::Ctx;
use crate::forge_flow::{
    agent_in, invalid, note_id, pr_of_post, request_run, settings, with_ctx, Pr,
};
use crate::forge_write::{send, target, ActionB, Call, Target};
use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_merge_queue(
    id TEXT PRIMARY KEY,
    hook TEXT NOT NULL,
    post TEXT NOT NULL,
    method TEXT NOT NULL,
    added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    reason TEXT,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_merge_queue_hook ON srv_merge_queue(hook, state, added_at);
CREATE INDEX IF NOT EXISTS srv_merge_queue_post ON srv_merge_queue(post, state);
"#;

/// States an item is in while it is in the queue: waiting, being merged
/// now, or handed to GitHub's own merge queue.
const ACTIVE: &str = "('queued', 'merging', 'forge')";

#[derive(Debug, Clone)]
struct Item {
    id: String,
    hook: String,
    post: String,
    method: String,
    added_by: String,
    state: String,
}

fn items(s: &Store, hook: &str, active: bool) -> Result<Vec<Item>> {
    let sql = if active {
        format!("SELECT id, hook, post, method, added_by, state FROM srv_merge_queue WHERE hook = ?1 AND state IN {ACTIVE} ORDER BY added_at, id")
    } else {
        "SELECT id, hook, post, method, added_by, state FROM srv_merge_queue WHERE hook = ?1 AND state NOT IN ('queued', 'merging', 'forge') ORDER BY updated_at DESC, id LIMIT 10".to_string()
    };
    Ok(s.conn()
        .prepare(&sql)?
        .query_map([hook], |r| {
            Ok(Item {
                id: r.get(0)?,
                hook: r.get(1)?,
                post: r.get(2)?,
                method: r.get(3)?,
                added_by: r.get(4)?,
                state: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn active_item(s: &Store, post: &str) -> Result<Option<Item>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT id, hook, post, method, added_by, state FROM srv_merge_queue WHERE post = ?1 AND state IN {ACTIVE}"),
            [post],
            |r| {
                Ok(Item {
                    id: r.get(0)?,
                    hook: r.get(1)?,
                    post: r.get(2)?,
                    method: r.get(3)?,
                    added_by: r.get(4)?,
                    state: r.get(5)?,
                })
            },
        )
        .optional()?)
}

/// Each queued pull request's place in its connection's queue, from 1.
pub(crate) fn positions(s: &Store, hook: &str) -> Result<HashMap<String, usize>> {
    Ok(items(s, hook, true)?
        .into_iter()
        .enumerate()
        .map(|(i, it)| (it.post, i + 1))
        .collect())
}

fn set_state(s: &Store, id: &str, state: &str, reason: Option<&str>) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_merge_queue SET state = ?2, reason = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, state, reason, now_ms()],
    )?;
    Ok(())
}

/// Drops an item: a note in its post saying why, and a run asked of the
/// space's fixer agent if there is one.
fn drop_item(cx: &mut Ctx, it: &Item, reason: &str) -> Result<Option<String>> {
    set_state(cx.store, &it.id, "dropped", Some(reason))?;
    let fixer = agent_in(cx.store, cx.space, settings(cx.store, cx.space)?.fixer)?;
    let name = pr_of_post(cx.store, &it.post)?
        .map(|p| format!("{}{}", p.repo, p.label))
        .unwrap_or_default();
    match fixer {
        Some(agent) => {
            note_id(
                cx,
                &it.post,
                format!("Dropped from the merge queue: {reason}."),
            )?;
            let run = request_run(
                cx,
                &it.post,
                &agent,
                &format!("the merge queue dropped this pull request ({reason}). Please fix it, push the fix to its branch, and say when it's ready to queue again."),
                &format!("Fix {name} for the merge queue: {reason}"),
            )?;
            Ok(Some(run))
        }
        None => {
            note_id(
                cx,
                &it.post,
                format!("Dropped from the merge queue: {reason}. No fixer agent is set for this space (forge_settings fixer), so nobody was asked to fix it; fix it and queue it again."),
            )?;
            Ok(None)
        }
    }
}

/// Takes what deliveries say about queued pull requests: merged or closed
/// on the forge, and GitHub's queue letting one go.
pub(crate) fn sweep(cx: &mut Ctx) -> Result<()> {
    for it in items(cx.store, cx.hook, true)? {
        if it.state == "merging" {
            continue;
        }
        let Some(pr) = pr_of_post(cx.store, &it.post)? else {
            set_state(cx.store, &it.id, "removed", Some("the post was deleted"))?;
            continue;
        };
        match pr.state.as_str() {
            "merged" => {
                set_state(cx.store, &it.id, "merged", None)?;
                if it.state == "forge" {
                    note_id(cx, &it.post, "Merged by GitHub's merge queue".into())?;
                }
            }
            "closed" => {
                set_state(cx.store, &it.id, "removed", Some("closed"))?;
                note_id(
                    cx,
                    &it.post,
                    "Taken out of the merge queue: it was closed".into(),
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// GitHub: `pull_request` `dequeued` (it left GitHub's merge queue
/// without merging).
pub(crate) fn on_delivery(cx: &mut Ctx, event: &str, p: &Value) -> Result<()> {
    if event != "pull_request" || p["action"] != "dequeued" {
        return Ok(());
    }
    let key = format!(
        "{}#{}",
        p["repository"]["full_name"].as_str().unwrap_or(""),
        p["pull_request"]["number"]
            .as_i64()
            .or(p["number"].as_i64())
            .unwrap_or(0)
    );
    let Some(post) = cx.link("pr", &key)? else {
        return Ok(());
    };
    if let Some(it) = active_item(cx.store, &post)?.filter(|i| i.state == "forge") {
        let why = p["reason"]
            .as_str()
            .filter(|r| !r.is_empty())
            .map(|r| {
                format!(
                    "GitHub's merge queue let it go ({})",
                    r.to_lowercase().replace('_', " ")
                )
            })
            .unwrap_or_else(|| "GitHub's merge queue let it go".into());
        drop_item(cx, &it, &why)?;
    }
    Ok(())
}

// MARK: GitHub's merge queue

/// GitHub's GraphQL endpoint for a REST API base.
fn graphql_url(api: &str) -> String {
    match api.strip_suffix("/api/v3") {
        Some(web) => format!("{web}/api/graphql"),
        None => format!("{api}/graphql"),
    }
}

/// The calls: the base branch's rules, then the GraphQL mutation.
pub fn rules_plan(api: &str, repo: &str, branch: &str) -> Call {
    let enc: String = branch
        .bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                (c as char).to_string()
            }
            _ => format!("%{c:02X}"),
        })
        .collect();
    Call {
        method: "GET",
        url: format!("{api}/repos/{repo}/rules/branches/{enc}"),
        body: Value::Null,
    }
}

pub fn enqueue_plan(api: &str, node_id: &str, on: bool) -> Call {
    let query = if on {
        "mutation($id: ID!) { enqueuePullRequest(input: {pullRequestId: $id}) { mergeQueueEntry { position } } }"
    } else {
        "mutation($id: ID!) { dequeuePullRequest(input: {id: $id}) { mergeQueueEntry { id } } }"
    };
    Call {
        method: "POST",
        url: graphql_url(api),
        body: json!({ "query": query, "variables": { "id": node_id } }),
    }
}

/// Whether the branch has a merge queue on GitHub (unknown counts as no).
async fn github_has_queue(t: &Target, branch: &str) -> bool {
    match send(t, &rules_plan(&t.api, &t.repo, branch)).await {
        Ok(v) => v
            .as_array()
            .is_some_and(|rules| rules.iter().any(|r| r["type"] == "merge_queue")),
        Err(_) => false,
    }
}

async fn github_queue(t: &Target, on: bool) -> Result<(), ApiError> {
    let pr = send(
        t,
        &Call {
            method: "GET",
            url: format!("{}/repos/{}/pulls/{}", t.api, t.repo, t.number),
            body: Value::Null,
        },
    )
    .await?;
    let node = pr["node_id"]
        .as_str()
        .ok_or_else(|| invalid("invalid: GitHub didn't say the pull request's node id"))?;
    let out = send(t, &enqueue_plan(&t.api, node, on)).await?;
    if let Some(e) = out["errors"].as_array().and_then(|e| e.first()) {
        return Err(invalid(format!(
            "invalid: GitHub refused that: {}",
            e["message"].as_str().unwrap_or("")
        )));
    }
    Ok(())
}

// MARK: Adding and removing

fn view_of(s: &Store, hook: &str) -> Result<Value> {
    let (space, sp_name, forge, repo): (String, String, String, String) = s.conn().query_row(
        "SELECT h.space, sp.name, h.forge, coalesce(h.repo, '') FROM srv_hooks h JOIN spaces sp ON sp.id = h.space WHERE h.id = ?1",
        [hook],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let row = |it: &Item, pos: Option<usize>| -> Result<Value> {
        let pr = pr_of_post(s, &it.post)?;
        let (added_at, updated_at, reason): (i64, i64, Option<String>) = s.conn().query_row(
            "SELECT added_at, updated_at, reason FROM srv_merge_queue WHERE id = ?1",
            [&it.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let by = s.person(&it.added_by).map(|p| p.handle).unwrap_or_default();
        Ok(json!({
            "post": it.post,
            "number": pr.as_ref().map(|p| p.number.clone()),
            "label": pr.as_ref().map(|p| p.label.clone()),
            "title": pr.as_ref().map(|p| p.title.clone()),
            "state": it.state,
            "position": pos,
            "checks": pr.as_ref().and_then(|p| p.checks.clone()),
            "mergeable": pr.as_ref().and_then(|p| p.mergeable),
            "review": pr.as_ref().and_then(|p| p.review.clone()),
            "method": it.method,
            "added_by": by,
            "added_at": added_at,
            "updated_at": updated_at,
            "reason": reason,
            "url": pr.as_ref().map(|p| p.url.clone()),
        }))
    };
    let active = items(s, hook, true)?;
    let mode = if active.iter().any(|i| i.state == "forge") {
        "github"
    } else {
        "server"
    };
    Ok(json!({
        "hook": hook,
        "space": space,
        "space_name": sp_name,
        "forge": forge,
        "repo": repo,
        "mode": mode,
        "items": active.iter().enumerate().map(|(i, it)| row(it, Some(i + 1))).collect::<Result<Vec<_>>>()?,
        "recent": items(s, hook, false)?.iter().map(|it| row(it, None)).collect::<Result<Vec<_>>>()?,
    }))
}

/// `queue_add {post, method?}` (and `forge_action do: "queue_add"`).
pub(crate) async fn add(
    srv: &Shared,
    account: &str,
    post: &str,
    method: Option<&str>,
) -> Result<Value, ApiError> {
    let method = method.unwrap_or("merge").to_string();
    if !matches!(method.as_str(), "merge" | "squash" | "rebase") {
        return Err(invalid(format!(
            "invalid: method is merge, squash or rebase, not {method}"
        )));
    }
    let (s2, a2, p2) = (srv.clone(), account.to_string(), post.to_string());
    let (t, pr): (Target, Pr) = blocking(move || {
        s2.with_store(|s| {
            if crate::radicle::is_radicle_post(s, &p2)? {
                anyhow::bail!("invalid: Radicle has no merge command, so its patches can't be queued; a delegate merges by pushing to the default branch");
            }
            let t = target(s, &a2, &p2)?;
            anyhow::ensure!(t.pr, "invalid: {} is an issue; only pull requests can be queued", t.name());
            let pr = pr_of_post(s, &p2)?.context("invalid: that post isn't a pull request")?;
            anyhow::ensure!(pr.state == "open", "invalid: {} is {}", t.name(), pr.state);
            anyhow::ensure!(
                active_item(s, &p2)?.is_none(),
                "invalid: {} is already in the merge queue",
                t.name()
            );
            Ok((t, pr))
        })
    })
    .await?;
    let github = t.forge == "github" && github_has_queue(&t, &pr.base).await;
    if github {
        github_queue(&t, true).await?;
    }
    let (s2, a2, p2, m2, hook) = (
        srv.clone(),
        account.to_string(),
        post.to_string(),
        method.clone(),
        pr.hook.clone(),
    );
    let out = blocking(move || {
        with_ctx(&s2, &hook, |cx| {
            let id = new_id("q");
            let now = now_ms();
            cx.store.conn().execute(
                "INSERT INTO srv_merge_queue(id, hook, post, method, added_by, added_at, state, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6)",
                params![id, cx.hook, p2, m2, a2, now, if github { "forge" } else { "queued" }],
            )?;
            let pos = positions(cx.store, cx.hook)?;
            let who = cx.store.person(&a2).map(|p| p.name).unwrap_or_default();
            note_id(
                cx,
                &p2,
                format!(
                    "{who} added this to the merge queue{} ({m2}); {} of {}",
                    if github { " (GitHub's merge queue)" } else { "" },
                    pos.get(&p2).copied().unwrap_or(0),
                    pos.len()
                ),
            )?;
            crate::db::audit(cx.store, &a2, "merge_queue_add", &format!("{p2} ({m2})"))?;
            crate::forge_flow::refresh(cx)?;
            Ok(json!({
                "ok": true,
                "post": p2,
                "mode": if github { "github" } else { "server" },
                "position": pos.get(&p2),
                "queue": view_of(cx.store, cx.hook)?,
            }))
        })
    })
    .await?;
    if !github {
        kick(srv, &pr.hook);
    }
    Ok(out)
}

/// `queue_remove {post}`.
pub(crate) async fn remove(srv: &Shared, account: &str, post: &str) -> Result<Value, ApiError> {
    let (s2, a2, p2) = (srv.clone(), account.to_string(), post.to_string());
    let (t, it) = blocking(move || {
        s2.with_store(|s| {
            let t = target(s, &a2, &p2)?;
            let it = active_item(s, &p2)?
                .with_context(|| format!("invalid: {} isn't in the merge queue", t.name()))?;
            anyhow::ensure!(
                it.state != "merging",
                "invalid: {} is being merged right now",
                t.name()
            );
            Ok((t, it))
        })
    })
    .await?;
    if it.state == "forge" {
        github_queue(&t, false).await?;
    }
    let (s2, a2) = (srv.clone(), account.to_string());
    blocking(move || {
        with_ctx(&s2, &it.hook, |cx| {
            set_state(cx.store, &it.id, "removed", Some("taken out"))?;
            let who = cx.store.person(&a2).map(|p| p.name).unwrap_or_default();
            note_id(
                cx,
                &it.post,
                format!("{who} took this out of the merge queue"),
            )?;
            crate::db::audit(cx.store, &a2, "merge_queue_remove", &it.post)?;
            crate::forge_flow::refresh(cx)?;
            Ok(json!({ "ok": true, "post": it.post, "queue": view_of(cx.store, cx.hook)? }))
        })
    })
    .await
}

// MARK: Moving the queue

fn busy() -> &'static Mutex<HashMap<String, bool>> {
    static B: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Moves the connection's queue in the background, unless it's moving
/// already (then it looks again when it's done).
pub fn kick(srv: &Shared, hook: &str) {
    let has = srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT 1 FROM srv_merge_queue WHERE hook = ?1 AND state = 'queued' LIMIT 1",
                    [hook],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
        .unwrap_or(false);
    if !has {
        return;
    }
    {
        let mut b = busy()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(again) = b.get_mut(hook) {
            *again = true;
            return;
        }
        b.insert(hook.to_string(), false);
    }
    let (srv, hook) = (srv.clone(), hook.to_string());
    tokio::spawn(async move {
        loop {
            // Nothing merges by itself while tools are down; the minute's
            // round takes the queue up again.
            if !crate::tools_down::up(&srv) {
                busy()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&hook);
                break;
            }
            if let Err(e) = advance(&srv, &hook).await {
                crate::report!("merge queue {hook}: {e:#}");
            }
            let mut b = busy()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if b.get(&hook) == Some(&true) {
                b.insert(hook.clone(), false);
                continue;
            }
            b.remove(&hook);
            break;
        }
    });
}

/// The checks on a pull request's head, read from the forge: passed,
/// failed, pending, or none.
async fn live_checks(t: &Target, sha: &str) -> Result<String, ApiError> {
    let get = |url: String| Call {
        method: "GET",
        url,
        body: Value::Null,
    };
    if t.forge == "gitlab" {
        let mr = send(
            t,
            &get(crate::forge_prs::info_url(
                &t.forge, &t.api, &t.repo, t.number,
            )),
        )
        .await?;
        return Ok(match mr["head_pipeline"]["status"].as_str() {
            None => "none",
            Some("success") | Some("skipped") | Some("manual") => "passed",
            Some("failed") | Some("canceled") => "failed",
            Some(_) => "pending",
        }
        .into());
    }
    if t.forge == crate::forge_gitcafe::FORGE {
        return crate::forge_gitcafe::live_checks(t).await;
    }
    if sha.is_empty() {
        return Ok("pending".into());
    }
    let st = send(
        t,
        &get(format!("{}/repos/{}/commits/{sha}/status", t.api, t.repo)),
    )
    .await?;
    let mut total = st["total_count"].as_i64().unwrap_or(0);
    let mut state = match st["state"].as_str().unwrap_or("") {
        _ if total == 0 => "none",
        "success" => "passed",
        "pending" | "" => "pending",
        _ => "failed",
    };
    if t.forge == "github" {
        let cr = send(
            t,
            &get(format!(
                "{}/repos/{}/commits/{sha}/check-runs",
                t.api, t.repo
            )),
        )
        .await?;
        let runs = cr["check_runs"].as_array().cloned().unwrap_or_default();
        total += runs.len() as i64;
        for r in &runs {
            if r["status"] != "completed" {
                if state != "failed" {
                    state = "pending";
                }
            } else if matches!(
                r["conclusion"].as_str().unwrap_or(""),
                "failure" | "cancelled" | "timed_out" | "action_required"
            ) {
                state = "failed";
            } else if state == "none" {
                state = "passed";
            }
        }
        if total == 0 {
            state = "none";
        }
    }
    Ok(state.into())
}

/// Merges queued pull requests one at a time while they can be.
async fn advance(srv: &Shared, hook: &str) -> Result<()> {
    loop {
        if !crate::tools_down::up(srv) {
            return Ok(());
        }
        let (s2, h2) = (srv.clone(), hook.to_string());
        let next = blocking(move || {
            with_ctx(&s2, &h2, |cx| {
                sweep(cx)?;
                let Some(it) = items(cx.store, cx.hook, true)?
                    .into_iter()
                    .find(|i| i.state != "forge")
                else {
                    return Ok(None);
                };
                if it.state == "merging" {
                    return Ok(None);
                }
                let pr = pr_of_post(cx.store, &it.post)?;
                Ok(pr.map(|p| (it, p)))
            })
        })
        .await
        .map_err(|e| anyhow::anyhow!(e.1))?;
        let Some((it, pr)) = next else { return Ok(()) };
        // GitCafe: a merge already sent whose answer was lost is sent again;
        // its deliveries don't cover every check, so those are read.
        let gitcafe = pr.forge == crate::forge_gitcafe::FORGE;
        let resume = gitcafe && srv.with_store(|s| crate::forge_gitcafe::unsettled(s, &it.post))?;
        let checks = match pr.checks.clone().filter(|_| !gitcafe) {
            _ if resume => "passed".into(),
            Some(c) => c,
            None => {
                let (s2, a2, p2) = (srv.clone(), it.added_by.clone(), it.post.clone());
                let t = blocking(move || s2.with_store(|s| target(s, &a2, &p2))).await;
                match t {
                    Ok(t) => live_checks(&t, &pr.sha)
                        .await
                        .unwrap_or_else(|_| "pending".into()),
                    Err(e) => {
                        finish(
                            srv,
                            &it,
                            Err(format!("its queuer can't act on it any more ({})", e.1)),
                        )
                        .await?;
                        continue;
                    }
                }
            }
        };
        match checks.as_str() {
            "pending" => return Ok(()),
            "failed" => {
                let sha = pr.sha.get(..10).unwrap_or(&pr.sha).to_string();
                finish(srv, &it, Err(format!("checks failed on `{sha}`"))).await?;
                continue;
            }
            _ => {}
        }
        {
            let (s2, id) = (srv.clone(), it.id.clone());
            blocking(move || s2.with_store(|s| set_state(s, &id, "merging", None)))
                .await
                .map_err(|e| anyhow::anyhow!(e.1))?;
        }
        let mut ab = ActionB::new("merge");
        ab.method = Some(it.method.clone());
        let r = crate::forge_prs::act(srv, &it.added_by, &it.post, ab).await;
        // GitCafe is still merging: `settle_gitcafe` finishes it.
        if r.as_ref().is_ok_and(|v| v["merging"] == true) {
            return Ok(());
        }
        // Or never answered: ask again, the same way, in a minute.
        if r.is_err()
            && gitcafe
            && srv.with_store(|s| crate::forge_gitcafe::unsettled(s, &it.post))?
        {
            return srv.with_store(|s| set_state(s, &it.id, "queued", None));
        }
        let r = match r {
            Ok(_) => Ok(()),
            Err(e) if e.1.contains("can't be merged") => Err(
                "it conflicts with the target branch (the forge says it can't be merged)"
                    .to_string(),
            ),
            Err(e) => Err(format!(
                "the merge failed: {}",
                e.1.trim_start_matches("invalid: ")
            )),
        };
        finish(srv, &it, r).await?;
    }
}

async fn finish(srv: &Shared, it: &Item, r: Result<(), String>) -> Result<()> {
    let (s2, it) = (srv.clone(), it.clone());
    blocking(move || {
        with_ctx(&s2, &it.hook, |cx| {
            match &r {
                Ok(()) => {
                    set_state(cx.store, &it.id, "merged", None)?;
                    note_id(cx, &it.post, "Merged by the merge queue".into())?;
                }
                Err(reason) => {
                    drop_item(cx, &it, reason)?;
                }
            }
            crate::forge_flow::refresh(cx)
        })
    })
    .await
    .map_err(|e| anyhow::anyhow!(e.1))
}

/// Finishes queued merges that GitCafe did in the background.
pub(crate) async fn settle_gitcafe(srv: &Shared) -> Result<()> {
    let found: Vec<(String, String)> = srv.with_store(|s| {
        Ok(s.conn()
            .prepare(
                "SELECT q.hook, q.post FROM srv_merge_queue q JOIN srv_hooks h ON h.id = q.hook
                 WHERE q.state = 'merging' AND h.forge = 'gitcafe'",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    for (hook, post) in found {
        // The queue is at it itself.
        if busy()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&hook)
        {
            continue;
        }
        let (it, end) = srv.with_store(|s| {
            Ok((
                active_item(s, &post)?.filter(|i| i.state == "merging"),
                crate::forge_gitcafe::ended(s, &post)?,
            ))
        })?;
        if let (Some(it), Some(end)) = (it, end) {
            finish(
                srv,
                &it,
                end.map_err(|e| format!("the merge failed: {}", e.trim_start_matches("invalid: "))),
            )
            .await?;
            kick(srv, &hook);
        }
    }
    Ok(())
}

/// Moves every queue once a minute (for forges that don't say when
/// checks finish, and after a restart).
pub fn spawn(srv: Shared) {
    if let Err(e) = srv.with_store(recover) {
        crate::report!("merge queue: {e:#}");
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let hooks: Vec<String> = srv
                .with_store(|s| {
                    Ok(s.conn()
                        .prepare(
                            "SELECT DISTINCT hook FROM srv_merge_queue WHERE state = 'queued'",
                        )?
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?)
                })
                .unwrap_or_default();
            for h in hooks {
                kick(&srv, &h);
            }
            crate::forge_prs::auto_tick(&srv);
            if crate::tools_down::up(&srv) {
                crate::sprint_auto::tick(&srv, blastfurnace_proto::now_ms());
            }
            if let Err(e) =
                srv.with_store(|s| crate::signoffs::tick(s, blastfurnace_proto::now_ms()))
            {
                crate::report!("sign-offs: {e:#}");
            }
            // Not only when someone asks: a sealed value nobody took goes.
            if let Err(e) = crate::secrets::tick(&srv) {
                crate::report!("secrets: {e:#}");
            }
            if let Err(e) = crate::mail_asks::tick(&srv) {
                crate::report!("mail requests: {e:#}");
            }
        }
    });
}

/// A server restart leaves no merge half done in our books: one marked
/// merging goes back to waiting (the forge's read before merging tells
/// whether it happened).
pub fn recover(s: &mut Store) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_merge_queue SET state = 'queued' WHERE state = 'merging'",
        [],
    )?;
    Ok(())
}

// MARK: The view

#[derive(Deserialize)]
struct ViewQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    repo: Option<String>,
}

/// The queues of the caller's spaces (or one space, or one repository):
/// every connection with something queued, or that recently had.
pub fn view(s: &Store, account: &str, space: Option<&str>, repo: Option<&str>) -> Result<Value> {
    let hooks: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT h.id, coalesce(h.repo, '') FROM srv_hooks h JOIN members m ON m.space = h.space AND m.account = ?1
             WHERE (?2 IS NULL OR h.space = ?2) ORDER BY h.created_at",
        )?
        .query_map(params![account, space], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (hook, hrepo) in hooks {
        if let Some(r) = repo {
            if r != hrepo {
                continue;
            }
        } else {
            let any: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT 1 FROM srv_merge_queue WHERE hook = ?1 LIMIT 1",
                    [&hook],
                    |r| r.get(0),
                )
                .optional()?;
            if any.is_none() {
                continue;
            }
        }
        out.push(view_of(s, &hook)?);
    }
    Ok(json!(out))
}

async fn view_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ViewQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space = q.space.as_deref().filter(|x| !x.is_empty());
                if let Some(sp) = space {
                    s.role(sp, &a.account)?.context("not found")?;
                }
                view(
                    s,
                    &a.account,
                    space,
                    q.repo.as_deref().filter(|x| !x.is_empty()),
                )
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/forge/queue", get(view_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_calls() {
        assert_eq!(
            graphql_url("https://api.github.com"),
            "https://api.github.com/graphql"
        );
        assert_eq!(
            graphql_url("https://ghe.example/api/v3"),
            "https://ghe.example/api/graphql"
        );
        assert_eq!(
            rules_plan("https://api.github.com", "o/r", "release/1.0").url,
            "https://api.github.com/repos/o/r/rules/branches/release/1.0"
        );
        let c = enqueue_plan("https://api.github.com", "PR_x", true);
        assert!(c.body["query"]
            .as_str()
            .unwrap()
            .contains("enqueuePullRequest"));
        assert_eq!(c.body["variables"]["id"], "PR_x");
    }
}
