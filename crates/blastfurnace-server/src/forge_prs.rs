// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Settling pull requests from Blastfurnace: merge, review, and a list of
//! them across your spaces.
//!
//! `forge_action do: "merge"` and `do: "review"` arrive here from
//! `forge_write`. Before acting the server reads the pull request from the
//! forge and refuses one that is already merged or closed, or that the
//! forge says can't be merged. After a merge it marks the post Merged at
//! once (note, resolved, card State and buttons); the forge's own webhook
//! then finds the card already Merged and adds nothing.
//!
//! What each forge is asked:
//!
//! | | Merge | Review |
//! | --- | --- | --- |
//! | Gitea, Forgejo | `POST /repos/{o}/{r}/pulls/{n}/merge` `{Do, delete_branch_after_merge, head_commit_id}` | `POST …/pulls/{n}/reviews` `{event: APPROVED \| REQUEST_CHANGES \| COMMENT, body}` |
//! | GitHub | `PUT /repos/{o}/{r}/pulls/{n}/merge` `{merge_method, sha}`, then `DELETE /repos/{o}/{r}/git/refs/heads/{branch}` | `POST …/pulls/{n}/reviews` `{event: APPROVE \| REQUEST_CHANGES \| COMMENT, body}` |
//! | GitLab | `PUT /projects/{id}/merge_requests/{iid}/merge` `{squash, should_remove_source_branch, sha}`; rebase first with `PUT …/rebase` | approve `POST …/approve`; request changes `POST …/unapprove` and a note; comment a note |
//! | GitCafe | `POST …/pulls/{n}/merge` with the exact head and base (`forge_gitcafe`) | `POST …/pulls/{n}/reviews` `{verdict, commitOid, …}` |
//! | Radicle | none: `rad` has no merge command | `rad patch review --accept \| --reject` |
//!
//! GitLab's REST API has no "request changes" review, so it is a note
//! saying so, after withdrawing any approval the person gave.
//!
//! The checks, mergeable and review state the forges report in webhooks
//! are kept per post in `srv_forge_pr_status`, for `GET /v1/forge/pulls`.

use crate::forge::Ctx;
use crate::forge_write::{gitlab_project, send, target, ActionB, Call, Target};
use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Card, PostState};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_pr_status(
    post TEXT PRIMARY KEY,
    checks TEXT,
    mergeable INTEGER,
    review TEXT,
    at INTEGER NOT NULL
);
"#;

fn set(s: &Store, post: &str, column: &str, v: rusqlite::types::Value) -> Result<()> {
    s.conn().execute(
        &format!(
            "INSERT INTO srv_forge_pr_status(post, {column}, at) VALUES (?1, ?2, ?3)
             ON CONFLICT(post) DO UPDATE SET {column} = excluded.{column}, at = excluded.at"
        ),
        params![post, v, now_ms()],
    )?;
    Ok(())
}

/// The pull request's CI: pending, passed or failed (None: unknown, as
/// after new commits).
pub fn set_checks(s: &Store, post: &str, checks: Option<&str>) -> Result<()> {
    set(s, post, "checks", checks.map(str::to_string).into())
}

/// Whether the forge says it can be merged.
pub fn set_mergeable(s: &Store, post: &str, m: Option<bool>) -> Result<()> {
    set(s, post, "mergeable", m.map(i64::from).into())
}

/// The latest verdict: approved or changes_requested.
pub fn set_review(s: &Store, post: &str, review: Option<&str>) -> Result<()> {
    set(s, post, "review", review.map(str::to_string).into())
}

/// GitLab's `detailed_merge_status` (or the older `merge_status`) as
/// mergeable or not; None while GitLab is still working it out.
pub fn gitlab_mergeable(status: &str) -> Option<bool> {
    match status {
        "" | "unchecked" | "checking" | "preparing" | "approvals_syncing" => None,
        "mergeable" | "can_be_merged" => Some(true),
        _ => Some(false),
    }
}

/// What the forge says about a pull request now.
#[derive(Debug, PartialEq)]
pub struct PrInfo {
    /// open, merged or closed.
    pub state: String,
    pub mergeable: Option<bool>,
    /// Why it can't be merged, when the forge says.
    pub why: String,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    /// The branch is in the same repository (not a fork).
    pub same_repo: bool,
    /// GitLab: a rebase is still running.
    pub rebasing: bool,
    /// GitLab: why the last merge or rebase failed.
    pub merge_error: String,
}

fn st(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// Reads a pull request (Gitea, GitHub) or merge request (GitLab).
pub fn parse_info(forge: &str, v: &Value) -> PrInfo {
    if forge == crate::forge_gitcafe::FORGE {
        return crate::forge_gitcafe::info(v);
    }
    if forge == "gitlab" {
        let status = v["detailed_merge_status"]
            .as_str()
            .or(v["merge_status"].as_str())
            .unwrap_or("");
        return PrInfo {
            state: match v["state"].as_str() {
                Some("opened") => "open",
                Some("merged") => "merged",
                _ => "closed",
            }
            .into(),
            mergeable: gitlab_mergeable(status),
            why: status.replace('_', " "),
            head_ref: st(&v["source_branch"]),
            head_sha: st(&v["sha"]),
            base_ref: st(&v["target_branch"]),
            same_repo: v["source_project_id"] == v["target_project_id"],
            rebasing: v["rebase_in_progress"].as_bool().unwrap_or(false),
            merge_error: st(&v["merge_error"]),
        };
    }
    let draft = v["draft"].as_bool().unwrap_or(false);
    let mut mergeable = v["mergeable"].as_bool();
    let mut why = String::new();
    if draft {
        mergeable = Some(false);
        why = "it's a draft".into();
    } else if v["mergeable_state"] == "dirty" || mergeable == Some(false) {
        mergeable = Some(false);
        why = "it has conflicts".into();
    }
    let repo_of = |side: &str| st(&v[side]["repo"]["full_name"]);
    PrInfo {
        state: if v["merged"].as_bool().unwrap_or(false) {
            "merged".into()
        } else if v["state"] == "open" {
            "open".into()
        } else {
            "closed".into()
        },
        mergeable,
        why,
        head_ref: st(&v["head"]["ref"]),
        head_sha: st(&v["head"]["sha"]),
        base_ref: st(&v["base"]["ref"]),
        same_repo: repo_of("head").is_empty() || repo_of("head") == repo_of("base"),
        rebasing: false,
        merge_error: String::new(),
    }
}

/// Where a pull request (or GitLab merge request) is read.
pub fn info_url(forge: &str, api: &str, repo: &str, number: i64) -> String {
    if forge == "gitlab" {
        format!(
            "{api}/projects/{}/merge_requests/{number}",
            gitlab_project(repo)
        )
    } else {
        format!("{api}/repos/{repo}/pulls/{number}")
    }
}

/// Refuses a merge or review the pull request's state rules out.
pub fn check_open(name: &str, info: &PrInfo, merging: bool) -> Result<()> {
    match info.state.as_str() {
        "merged" => bail!("invalid: {name} is already merged"),
        "closed" => bail!("invalid: {name} is closed; reopen it first"),
        _ => {}
    }
    if merging && info.mergeable == Some(false) {
        bail!(
            "invalid: the forge says {name} can't be merged{}",
            if info.why.is_empty() {
                String::new()
            } else {
                format!(" ({})", info.why)
            }
        );
    }
    Ok(())
}

/// The merge call. For GitLab's rebase, `rebase_plan` comes first.
pub fn merge_plan(
    forge: &str,
    api: &str,
    repo: &str,
    number: i64,
    method: &str,
    delete_branch: bool,
    sha: &str,
) -> Result<Call> {
    ensure!(
        matches!(method, "merge" | "squash" | "rebase"),
        "invalid: method is merge, squash or rebase, not {method}"
    );
    Ok(match forge {
        "github" => {
            let mut body = json!({ "merge_method": method });
            if !sha.is_empty() {
                body["sha"] = json!(sha);
            }
            Call {
                method: "PUT",
                url: format!("{api}/repos/{repo}/pulls/{number}/merge"),
                body,
            }
        }
        "gitlab" => {
            let mut body = json!({
                "squash": method == "squash",
                "should_remove_source_branch": delete_branch,
            });
            if !sha.is_empty() {
                body["sha"] = json!(sha);
            }
            Call {
                method: "PUT",
                url: format!("{}/merge", info_url(forge, api, repo, number)),
                body,
            }
        }
        _ => {
            let mut body = json!({
                "Do": method,
                "delete_branch_after_merge": delete_branch,
            });
            if !sha.is_empty() {
                body["head_commit_id"] = json!(sha);
            }
            Call {
                method: "POST",
                url: format!("{api}/repos/{repo}/pulls/{number}/merge"),
                body,
            }
        }
    })
}

/// GitLab: rebase the merge request's branch onto its target (it runs in
/// the background; poll the merge request until `rebase_in_progress` is false).
pub fn rebase_plan(api: &str, repo: &str, iid: i64) -> Call {
    Call {
        method: "PUT",
        url: format!("{}/rebase", info_url("gitlab", api, repo, iid)),
        body: json!({}),
    }
}

/// GitHub: delete a merged pull request's branch.
pub fn delete_branch_plan(api: &str, repo: &str, branch: &str) -> Call {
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
        method: "DELETE",
        url: format!("{api}/repos/{repo}/git/refs/heads/{enc}"),
        body: Value::Null,
    }
}

/// The calls for a review. `body` is already firewalled and signed. On
/// GitLab a failed `unapprove` (nothing to withdraw) is fine, so the bool
/// marks a call whose failure is ignored.
pub fn review_plan(
    forge: &str,
    api: &str,
    repo: &str,
    number: i64,
    event: &str,
    body: &str,
) -> Result<Vec<(Call, bool)>> {
    ensure!(
        matches!(event, "approve" | "request_changes" | "comment"),
        "invalid: event is approve, request_changes or comment, not {event}"
    );
    if forge == "gitlab" {
        let mr = info_url(forge, api, repo, number);
        let note = |text: String| Call {
            method: "POST",
            url: format!("{mr}/notes"),
            body: json!({ "body": text }),
        };
        let mut calls = vec![];
        match event {
            "approve" => {
                calls.push((
                    Call {
                        method: "POST",
                        url: format!("{mr}/approve"),
                        body: json!({}),
                    },
                    false,
                ));
                if !body.is_empty() {
                    calls.push((note(body.to_string()), false));
                }
            }
            "request_changes" => {
                calls.push((
                    Call {
                        method: "POST",
                        url: format!("{mr}/unapprove"),
                        body: json!({}),
                    },
                    true,
                ));
                calls.push((note(format!("**Changes requested.**\n\n{body}")), false));
            }
            _ => calls.push((note(body.to_string()), false)),
        }
        return Ok(calls);
    }
    let ev = match (forge, event) {
        ("github", "approve") => "APPROVE",
        (_, "approve") => "APPROVED",
        (_, "request_changes") => "REQUEST_CHANGES",
        _ => "COMMENT",
    };
    let mut b = json!({ "event": ev });
    if !body.is_empty() {
        b["body"] = json!(body);
    }
    Ok(vec![(
        Call {
            method: "POST",
            url: format!("{api}/repos/{repo}/pulls/{number}/reviews"),
            body: b,
        },
        false,
    )])
}

async fn read_info(t: &Target, extra: &str) -> Result<PrInfo, ApiError> {
    let v = send(
        t,
        &Call {
            method: "GET",
            url: format!("{}{extra}", info_url(&t.forge, &t.api, &t.repo, t.number)),
            body: Value::Null,
        },
    )
    .await?;
    Ok(parse_info(&t.forge, &v))
}

fn invalid(msg: String) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg)
}

/// `forge_action do: merge | review` on a post.
pub(crate) async fn act(
    srv: &Shared,
    account: &str,
    post: &str,
    b: ActionB,
) -> Result<Value, ApiError> {
    let p = post.to_string();
    if srv.with_store(|s| crate::radicle::is_radicle_post(s, &p))? {
        return radicle(srv, account, post, &b).await;
    }
    let (s2, acct, p) = (srv.clone(), account.to_string(), post.to_string());
    let t = blocking(move || s2.with_store(|s| target(s, &acct, &p))).await?;
    if !t.pr {
        return Err(invalid(format!(
            "invalid: {} is an issue; only pull requests can be merged or reviewed",
            t.name()
        )));
    }
    if b.action == "merge" && t.forge == crate::forge_gitcafe::FORGE {
        crate::forge_gitcafe::merge(srv, account, post, &b, t).await
    } else if b.action == "merge" {
        merge(srv, account, post, &b, t).await
    } else {
        review(srv, account, post, &b, t).await
    }
}

async fn merge(
    srv: &Shared,
    account: &str,
    post: &str,
    b: &ActionB,
    t: Target,
) -> Result<Value, ApiError> {
    let method = b.method.clone().unwrap_or_else(|| "merge".into());
    let delete = b.delete_branch.unwrap_or(false);
    let name = t.name();
    let mut info = read_info(&t, "").await?;
    check_open(&name, &info, true)?;
    // Check the plan (and the method) before changing anything.
    merge_plan(&t.forge, &t.api, &t.repo, t.number, &method, delete, "")?;
    if t.forge == "gitlab" && method == "rebase" {
        send(&t, &rebase_plan(&t.api, &t.repo, t.number)).await?;
        let mut waited = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            info = read_info(&t, "?include_rebase_in_progress=true").await?;
            if !info.rebasing {
                break;
            }
            waited += 1;
            if waited >= 40 {
                return Err(invalid(format!(
                    "invalid: GitLab is still rebasing {name}; merge again in a moment"
                )));
            }
        }
        if !info.merge_error.is_empty() {
            return Err(invalid(format!(
                "invalid: GitLab couldn't rebase {name}: {}",
                info.merge_error
            )));
        }
    }
    // GitLab's own rebase is done above; its merge then fast-forwards or
    // merges as the project is set to.
    let call_method = if t.forge == "gitlab" && method == "rebase" {
        "merge"
    } else {
        method.as_str()
    };
    let call = merge_plan(
        &t.forge,
        &t.api,
        &t.repo,
        t.number,
        call_method,
        delete,
        &info.head_sha,
    )?;
    let out = send(&t, &call).await?;
    if t.forge == "github" && out["merged"] == false {
        return Err(invalid(format!(
            "invalid: GitHub didn't merge {name}: {}",
            out["message"].as_str().unwrap_or("")
        )));
    }
    // Gitea and GitLab delete the branch themselves; GitHub needs asking,
    // and only a branch in the same repository can be.
    let mut branch_deleted = Value::Null;
    let mut branch_error = Value::Null;
    if delete {
        if t.forge != "github" {
            branch_deleted = json!(true);
        } else if !info.same_repo {
            branch_deleted = json!(false);
            branch_error = json!("the branch is in a fork, which this token can't change");
        } else {
            match send(&t, &delete_branch_plan(&t.api, &t.repo, &info.head_ref)).await {
                Ok(_) => branch_deleted = json!(true),
                Err(e) => {
                    branch_deleted = json!(false);
                    branch_error = json!(e.1);
                }
            }
        }
    }
    let sha = out["sha"]
        .as_str()
        .or(out["merge_commit_sha"].as_str())
        .map(str::to_string);
    // Show it merged now; the webhook then finds nothing to add.
    let (srv2, hook, space, p2, a2, who, base, personal, n2, m2) = (
        srv.clone(),
        t.hook.clone(),
        t.space.clone(),
        post.to_string(),
        account.to_string(),
        t.who.clone(),
        info.base_ref.clone(),
        t.personal,
        name.clone(),
        method.clone(),
    );
    blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            let mut cx = Ctx {
                store: s,
                bot,
                hook: &hook,
                space: &space,
                applied: vec![],
                woke: 0,
            };
            if cx.card_label(&p2)?.as_deref() != Some("Merged") {
                cx.note(
                    &p2,
                    format!("{who} merged it into `{base}` from Blastfurnace ({m2})"),
                )?;
                cx.state(&p2, PostState::Resolved)?;
                cx.card_state(&p2, "Merged", false)?;
            }
            // Stacks, the queue and swarms move on.
            crate::forge_flow::refresh(&mut cx)?;
            db::audit(
                s,
                &a2,
                "forge_write",
                &format!(
                    "merge ({m2}) on {n2} from {p2} ({} token)",
                    if personal { "own" } else { "connection" }
                ),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(json!({
        "ok": true,
        "target": name,
        "action": "merge",
        "method": method,
        "merged": true,
        "sha": sha,
        "branch_deleted": branch_deleted,
        "branch_error": branch_error,
        "as": if t.personal { "you" } else { "the connection" },
        "url": if out["html_url"].is_null() { out["web_url"].clone() } else { out["html_url"].clone() },
    }))
}

/// The review's text: trimmed, required unless approving, firewalled.
fn review_text(s: &Store, event: &str, body: Option<&str>) -> Result<String> {
    let body = body.map(str::trim).unwrap_or("");
    ensure!(
        event == "approve" || !body.is_empty(),
        "invalid: say what to change (body)"
    );
    ensure!(body.len() <= 60_000, "invalid: that review is too long");
    Ok(crate::guard::outbound(s, body))
}

async fn review(
    srv: &Shared,
    account: &str,
    post: &str,
    b: &ActionB,
    t: Target,
) -> Result<Value, ApiError> {
    let event = b.event.clone().unwrap_or_default();
    let name = t.name();
    // Validate before reading the forge.
    review_plan(&t.forge, &t.api, &t.repo, t.number, &event, "x")?;
    let (s2, ev, body) = (srv.clone(), event.clone(), b.body.clone());
    let text = blocking(move || s2.with_store(|s| review_text(s, &ev, body.as_deref()))).await?;
    let text = t.sign(&text);
    let mut out = Value::Null;
    let mut notes = vec![];
    let mut calls = vec![];
    if t.forge == crate::forge_gitcafe::FORGE {
        out = crate::forge_gitcafe::review(srv, &t, b, &event, &text).await?;
    } else {
        let info = read_info(&t, "").await?;
        check_open(&name, &info, false)?;
        calls = review_plan(&t.forge, &t.api, &t.repo, t.number, &event, &text)?;
    }
    for (call, optional) in calls {
        match send(&t, &call).await {
            Ok(v) => {
                if call.url.ends_with("/notes") {
                    if let Some(id) = v["id"].as_i64() {
                        notes.push(id.to_string());
                    }
                }
                if out.is_null() {
                    out = v;
                }
            }
            Err(_) if optional => {}
            Err(e) => return Err(e),
        }
    }
    let (srv2, hook, p2, a2, ev, personal, n2) = (
        srv.clone(),
        t.hook.clone(),
        post.to_string(),
        account.to_string(),
        event.clone(),
        t.personal,
        name.clone(),
    );
    let hook2 = t.hook.clone();
    blocking(move || {
        let srv3 = srv2.clone();
        srv2.with_store(|s| {
            // Notes the server wrote aren't echoed back by the webhook.
            for id in &notes {
                s.conn().execute(
                    "INSERT OR IGNORE INTO srv_forge_sent(hook, remote_id) VALUES (?1, ?2)",
                    params![hook, id],
                )?;
            }
            match ev.as_str() {
                "approve" => set_review(s, &p2, Some("approved"))?,
                "request_changes" => set_review(s, &p2, Some("changes_requested"))?,
                _ => {}
            }
            let kind = match ev.as_str() {
                "approve" | "request_changes" => ev.as_str(),
                _ => "review_comment",
            };
            crate::forge_heat::record_here(s, &p2, kind, &a2, now_ms())?;
            db::audit(
                s,
                &a2,
                "forge_write",
                &format!(
                    "review ({ev}) on {n2} from {p2} ({} token)",
                    if personal { "own" } else { "connection" }
                ),
            )
        })?;
        // Stack and swarm cards show the review.
        crate::forge_flow::refresh_hook(&srv3, &hook2)
    })
    .await?;
    Ok(json!({
        "ok": true,
        "target": name,
        "action": "review",
        "event": event,
        "as": if t.personal { "you" } else { "the connection" },
        "url": if out["html_url"].is_null() { out["web_url"].clone() } else { out["html_url"].clone() },
    }))
}

/// Radicle: reviews through `rad patch review`; there is no merge.
async fn radicle(srv: &Shared, account: &str, post: &str, b: &ActionB) -> Result<Value, ApiError> {
    let action = match (b.action.as_str(), b.event.as_deref().unwrap_or("")) {
        ("merge", _) => {
            return Err(invalid(
                "invalid: Radicle has no merge command; a delegate merges a patch by pushing its commits to the default branch (git push rad), and the post shows it merged at the next sync".into(),
            ))
        }
        (_, "approve") => "accept",
        (_, "request_changes") => "reject",
        (_, "comment") => "comment",
        (_, other) => {
            return Err(invalid(format!(
                "invalid: event is approve, request_changes or comment, not {other}"
            )))
        }
    };
    if action == "reject" && b.body.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return Err(invalid("invalid: say what to change (body)".into()));
    }
    let mut out = crate::radicle::act(srv, account, post, action, b.body.as_deref()).await?;
    out["action"] = json!("review");
    out["event"] = json!(b.event);
    Ok(out)
}

// MARK: The list

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    sort: Option<String>,
}

fn field(card: &Option<Card>, label: &str) -> String {
    card.as_ref()
        .and_then(|c| c.fields.iter().find(|f| f.label == label))
        .map(|f| f.value.clone())
        .unwrap_or_default()
}

/// Pull requests (and Radicle patches) in the spaces `account` is in,
/// most recently active first, or hottest first with `sort: "heat"`; each
/// with its heat (see `forge_heat`).
pub fn list(
    s: &Store,
    account: &str,
    space: Option<&str>,
    state: Option<&str>,
    sort: Option<&str>,
    limit: usize,
) -> Result<Value> {
    let by_heat = match sort {
        None | Some("updated") => false,
        Some("heat") => true,
        Some(_) => bail!("invalid: sort is updated or heat"),
    };
    if let Some(st) = state {
        ensure!(
            matches!(st, "open" | "merged" | "closed"),
            "invalid: state is open, merged or closed"
        );
    }
    let mut q = s.conn().prepare(
        "SELECT l.post, p.space, sp.name, h.forge, l.kind, l.key, p.title, p.card, p.activity_at,
                st.checks, st.mergeable, st.review, coalesce(h.repo, '')
         FROM srv_forge_links l
         JOIN posts p ON p.id = l.post AND p.deleted = 0
         JOIN srv_hooks h ON h.id = l.hook
         JOIN members m ON m.space = p.space AND m.account = ?1
         JOIN spaces sp ON sp.id = p.space
         LEFT JOIN srv_forge_pr_status st ON st.post = l.post
         WHERE l.kind IN ('pr', 'rad_patch') AND (?2 IS NULL OR p.space = ?2)
         ORDER BY p.activity_at DESC, p.id",
    )?;
    let rows = q.query_map(params![account, space], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<i64>>(10)?,
            r.get::<_, Option<String>>(11)?,
            r.get::<_, String>(12)?,
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (
            post,
            sp,
            sp_name,
            forge,
            kind,
            key,
            title,
            card,
            at,
            checks,
            mergeable,
            review,
            hrepo,
        ) = row?;
        let card: Option<Card> = card.and_then(|c| serde_json::from_str(&c).ok());
        let pr_state = match field(&card, "State").to_ascii_lowercase().as_str() {
            "merged" => "merged",
            "closed" | "archived" => "closed",
            _ => "open",
        };
        if state.is_some_and(|w| w != pr_state) {
            continue;
        }
        let (repo, number, title) = if kind == "rad_patch" {
            let repo = field(&card, "Repository");
            let repo = if repo.is_empty() { hrepo } else { repo };
            let t = title
                .split_once(": ")
                .map(|(_, t)| t.to_string())
                .unwrap_or(title);
            (repo, json!(key.get(..7).unwrap_or(key.as_str())), t)
        } else {
            let (repo, n) = key.rsplit_once(['#', '!']).unwrap_or((key.as_str(), ""));
            let t = title
                .strip_prefix(&format!("{key}: "))
                .map(str::to_string)
                .unwrap_or(title.clone());
            (repo.to_string(), json!(n.parse::<i64>().ok()), t)
        };
        out.push(json!({
            "post": post,
            "space": sp,
            "space_name": sp_name,
            "forge": forge,
            "repo": repo,
            "number": number,
            "title": title,
            "author": field(&card, "Author"),
            "state": pr_state,
            "checks": checks,
            "mergeable": mergeable.map(|m| m != 0),
            "review": review,
            "updated_at": at,
            "url": field(&card, "Link"),
        }));
        if out.len() >= limit && !by_heat {
            break;
        }
    }
    // GitCafe: the commits to send back with a merge or review.
    for r in out.iter_mut().filter(|r| r["forge"] == "gitcafe") {
        let more = crate::forge_gitcafe::list_extra(s, r["post"].as_str().unwrap_or_default())?;
        for (k, v) in more.as_object().into_iter().flatten() {
            r[k] = v.clone();
        }
    }
    // Heat for the open ones, in one query; merged and closed have none.
    let open: Vec<(String, String)> = out
        .iter()
        .filter(|r| r["state"] == "open")
        .map(|r| {
            let p = r["post"].as_str().unwrap_or_default().to_string();
            (p, r["author"].as_str().unwrap_or_default().to_string())
        })
        .collect();
    let mut heats = crate::forge_heat::heats(s, &open, now_ms())?;
    let none = crate::forge_heat::none();
    for r in &mut out {
        let h = heats
            .remove(r["post"].as_str().unwrap_or_default())
            .unwrap_or_else(|| none.clone());
        r["heat"] = serde_json::to_value(h)?;
    }
    if by_heat {
        // Hottest first; at the same score open before merged or closed,
        // then the most recently active (the order they came in).
        let key = |r: &Value| (r["heat"]["score"].as_i64(), r["heat"]["level"] != "none");
        out.sort_by_key(|r| std::cmp::Reverse(key(r)));
        out.truncate(limit);
    }
    Ok(json!(out))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space = q.space.as_deref().filter(|x| !x.is_empty());
                if let Some(sp) = space {
                    s.role(sp, &a.account)?.context("not found")?;
                }
                list(
                    s,
                    &a.account,
                    space,
                    q.state.as_deref().filter(|x| !x.is_empty()),
                    q.sort.as_deref().filter(|x| !x.is_empty()),
                    q.limit.unwrap_or(50).clamp(1, 200),
                )
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/forge/pulls", get(list_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_plans() {
        let c = merge_plan(
            "github",
            "https://api.github.com",
            "o/r",
            7,
            "squash",
            true,
            "abc",
        )
        .unwrap();
        assert_eq!(c.method, "PUT");
        assert_eq!(c.url, "https://api.github.com/repos/o/r/pulls/7/merge");
        assert_eq!(c.body, json!({"merge_method": "squash", "sha": "abc"}));
        let c = merge_plan("gitea", "https://g/api/v1", "o/r", 7, "rebase", true, "abc").unwrap();
        assert_eq!(c.method, "POST");
        assert_eq!(c.url, "https://g/api/v1/repos/o/r/pulls/7/merge");
        assert_eq!(
            c.body,
            json!({"Do": "rebase", "delete_branch_after_merge": true, "head_commit_id": "abc"})
        );
        let c = merge_plan(
            "gitlab",
            "https://gl/api/v4",
            "grp/sub/p",
            3,
            "squash",
            true,
            "abc",
        )
        .unwrap();
        assert_eq!(c.method, "PUT");
        assert_eq!(
            c.url,
            "https://gl/api/v4/projects/grp%2Fsub%2Fp/merge_requests/3/merge"
        );
        assert_eq!(
            c.body,
            json!({"squash": true, "should_remove_source_branch": true, "sha": "abc"})
        );
        let c = merge_plan("gitlab", "https://gl/api/v4", "g/p", 3, "merge", false, "").unwrap();
        assert_eq!(
            c.body,
            json!({"squash": false, "should_remove_source_branch": false})
        );
        let c = rebase_plan("https://gl/api/v4", "g/p", 3);
        assert_eq!(
            (c.method, c.url.as_str()),
            (
                "PUT",
                "https://gl/api/v4/projects/g%2Fp/merge_requests/3/rebase"
            )
        );
        assert!(merge_plan("github", "x", "o/r", 1, "octopus", false, "").is_err());
        let c = delete_branch_plan("https://api.github.com", "o/r", "feat/x y");
        assert_eq!(c.method, "DELETE");
        assert_eq!(
            c.url,
            "https://api.github.com/repos/o/r/git/refs/heads/feat/x%20y"
        );
    }

    #[test]
    fn review_plans() {
        let c = review_plan("github", "a", "o/r", 7, "approve", "").unwrap();
        assert_eq!(c[0].0.url, "a/repos/o/r/pulls/7/reviews");
        assert_eq!(c[0].0.body, json!({"event": "APPROVE"}));
        let c = review_plan("gitea", "a", "o/r", 7, "approve", "ok").unwrap();
        assert_eq!(c[0].0.body, json!({"event": "APPROVED", "body": "ok"}));
        let c = review_plan("forgejo", "a", "o/r", 7, "request_changes", "fix").unwrap();
        assert_eq!(
            c[0].0.body,
            json!({"event": "REQUEST_CHANGES", "body": "fix"})
        );
        let c = review_plan("github", "a", "o/r", 7, "comment", "hm").unwrap();
        assert_eq!(c[0].0.body["event"], "COMMENT");
        let c = review_plan("gitlab", "a", "g/p", 4, "approve", "").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0.url, "a/projects/g%2Fp/merge_requests/4/approve");
        let c = review_plan("gitlab", "a", "g/p", 4, "request_changes", "fix it").unwrap();
        assert_eq!(c[0].0.url, "a/projects/g%2Fp/merge_requests/4/unapprove");
        assert!(c[0].1, "withdrawing an approval may find none");
        assert_eq!(c[1].0.url, "a/projects/g%2Fp/merge_requests/4/notes");
        assert_eq!(
            c[1].0.body,
            json!({"body": "**Changes requested.**\n\nfix it"})
        );
        assert!(!c[1].1);
        assert!(review_plan("github", "a", "o/r", 7, "lgtm", "").is_err());
    }

    #[test]
    fn reading_pull_requests() {
        let gh = json!({"state": "open", "merged": false, "mergeable": true, "mergeable_state": "clean",
            "head": {"ref": "f", "sha": "abc", "repo": {"full_name": "o/r"}},
            "base": {"ref": "main", "repo": {"full_name": "o/r"}}});
        let i = parse_info("github", &gh);
        assert_eq!(
            (i.state.as_str(), i.mergeable, i.same_repo),
            ("open", Some(true), true)
        );
        assert!(check_open("o/r#1", &i, true).is_ok());
        let i = parse_info("github", &json!({"state": "closed", "merged": true}));
        assert!(check_open("o/r#1", &i, true)
            .unwrap_err()
            .to_string()
            .contains("already merged"));
        let i = parse_info("gitea", &json!({"state": "closed", "merged": false}));
        assert!(check_open("o/r#1", &i, false)
            .unwrap_err()
            .to_string()
            .contains("closed"));
        let i = parse_info(
            "gitea",
            &json!({"state": "open", "mergeable": false,
            "head": {"repo": {"full_name": "fork/r"}}, "base": {"repo": {"full_name": "o/r"}}}),
        );
        assert!(!i.same_repo);
        assert!(check_open("o/r#1", &i, true)
            .unwrap_err()
            .to_string()
            .contains("can't be merged"));
        assert!(
            check_open("o/r#1", &i, false).is_ok(),
            "reviews don't need it mergeable"
        );
        let gl = json!({"state": "opened", "detailed_merge_status": "ci_must_pass", "sha": "s",
            "source_branch": "f", "target_branch": "main", "source_project_id": 1, "target_project_id": 1,
            "rebase_in_progress": true, "merge_error": null});
        let i = parse_info("gitlab", &gl);
        assert_eq!(
            (i.mergeable, i.rebasing, i.why.as_str()),
            (Some(false), true, "ci must pass")
        );
        assert_eq!(gitlab_mergeable("checking"), None);
        assert_eq!(gitlab_mergeable("mergeable"), Some(true));
        assert_eq!(
            info_url("gitlab", "a", "g/p", 2),
            "a/projects/g%2Fp/merge_requests/2"
        );
    }
}
