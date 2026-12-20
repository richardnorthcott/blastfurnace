// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stacked changes and agent change swarms.
//!
//! **Stacks.** A change is stacked on another open change of the same
//! connection when
//!
//! - its base branch is the other's head branch (GitHub, Gitea, Forgejo,
//!   GitLab: how stacks pushed as a branch per change look);
//! - its jj change's parent is the other's jj change (`jj_publish` sends
//!   each change's parent; see `changes`);
//! - (Radicle) its base commit is the other's head commit.
//!
//! The bottom change's post becomes the stack's post: its card turns into
//! a `stack` card, the pull request's own card with a line per change in
//! order and a Merge stack button. Every other change keeps its own post
//! and card (reviewed piece by piece as before), with a Stack field saying
//! where it sits. `forge_action do: "merge_stack"` merges the stack bottom
//! up, moving each next change's base to the branch the one below merged
//! into, and stops at the first failure.
//!
//! **Swarms.** When two or more changes name the same post or task (its id,
//! `p_…` or `t_…`, in the pull request's title, description or branch, as
//! agents working for a task do), the server groups them: a post of its
//! own, "Swarm: <title>", with a `swarm` card (counts by state, checks and
//! reviews, one summary, a line per change) and Approve all, Queue all and
//! Close all buttons, and a note in the task's post pointing to it. The
//! card lives on the server's own post because only a post's author (or a
//! space admin) may change its card.

use crate::forge::Ctx;
use crate::forge_flow::{
    field, invalid, need_confirmed, note_id, pr_of_post, prs_of_hook, put_card, with_ctx, Pr,
};
use crate::forge_write::{send, target, ActionB, Call};
use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, Op, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_swarms(
    task_post TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    swarm_post TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_swarm_members(
    task_post TEXT NOT NULL,
    change_post TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(task_post, change_post)
);
CREATE INDEX IF NOT EXISTS srv_swarm_members_change ON srv_swarm_members(change_post);
"#;

// MARK: Stacks

/// Open changes stacked on one another, bottom first.
#[derive(Debug, Clone)]
pub(crate) struct Stack {
    /// branch, change or patch: how the second change was found to sit
    /// on the first.
    pub via: &'static str,
    pub members: Vec<Pr>,
    /// For each member, the index of the one it sits on.
    pub parent: Vec<Option<usize>>,
}

/// The parent of a jj change, if a client said.
fn parent_change(s: &Store, repo: &str, change: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT parent FROM srv_change_parents WHERE repo = ?1 AND change = ?2",
            params![repo, change],
            |r| r.get(0),
        )
        .optional()?)
}

/// The stacks among a connection's open changes.
pub(crate) fn stacks_of_hook(s: &Store, hook: &str) -> Result<Vec<Stack>> {
    let prs: Vec<Pr> = prs_of_hook(s, hook)?
        .into_iter()
        .filter(|p| p.state == "open")
        .collect();
    let n = prs.len();
    let changes: Vec<Vec<(String, String)>> = prs
        .iter()
        .map(|p| crate::changes::of_post(s, &p.post))
        .collect::<Result<_>>()?;
    let mut parent: Vec<Option<(usize, &'static str)>> = vec![None; n];
    for i in 0..n {
        let c = &prs[i];
        if !c.base.is_empty() {
            let via = if c.radicle { "patch" } else { "branch" };
            parent[i] = (0..n)
                .find(|&j| {
                    j != i
                        && prs[j].radicle == c.radicle
                        && !prs[j].head.is_empty()
                        && prs[j].head == c.base
                })
                .map(|j| (j, via));
        }
        if parent[i].is_none() {
            'found: for (repo, ch) in &changes[i] {
                if let Some(pc) = parent_change(s, repo, ch)? {
                    for (j, cj) in changes.iter().enumerate() {
                        if j != i && cj.iter().any(|(r, c)| r == repo && *c == pc) {
                            parent[i] = Some((j, "change"));
                            break 'found;
                        }
                    }
                }
            }
        }
    }
    // No loops: a change that leads back to itself loses its parent.
    for i in 0..n {
        let mut at = parent[i].map(|p| p.0);
        let mut steps = 0;
        while let Some(j) = at {
            if j == i || steps > n {
                parent[i] = None;
                break;
            }
            at = parent[j].map(|p| p.0);
            steps += 1;
        }
    }
    let mut children: Vec<Vec<usize>> = vec![vec![]; n];
    for (i, p) in parent.iter().enumerate() {
        if let Some((j, _)) = p {
            children[*j].push(i);
        }
    }
    let mut out = vec![];
    for root in 0..n {
        if parent[root].is_some() || children[root].is_empty() {
            continue;
        }
        let mut order = vec![];
        let mut todo = vec![root];
        while let Some(i) = todo.pop() {
            order.push(i);
            for c in children[i].iter().rev() {
                todo.push(*c);
            }
        }
        let via = order
            .iter()
            .filter_map(|&i| parent[i].map(|p| p.1))
            .find(|v| *v == "change")
            .or_else(|| order.get(1).and_then(|&i| parent[i].map(|p| p.1)))
            .unwrap_or("branch");
        let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(k, &i)| (i, k)).collect();
        out.push(Stack {
            via,
            parent: order
                .iter()
                .map(|&i| parent[i].and_then(|(j, _)| pos.get(&j).copied()))
                .collect(),
            members: order.iter().map(|&i| prs[i].clone()).collect(),
        });
    }
    Ok(out)
}

/// One change as a line on a stack or swarm card.
fn line(p: &Pr, queued: Option<usize>) -> String {
    let mut parts = vec![p.title.clone(), p.state.clone()];
    if let Some(c) = &p.checks {
        parts.push(format!("checks {c}"));
    }
    match p.review.as_deref() {
        Some("approved") => parts.push("approved".into()),
        Some("changes_requested") => parts.push("changes requested".into()),
        _ => {}
    }
    if p.mergeable == Some(false) && p.state == "open" {
        parts.push("can't be merged".into());
    }
    if let Some(q) = queued {
        parts.push(format!("queued #{q}"));
    }
    crate::forge::clip(&parts.join(" · "), 500)
}

/// A stack card's own fields: "Stack" and numbered lines.
fn is_stack_field(label: &str) -> bool {
    if label == "Stack" {
        return true;
    }
    let digits = label.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && label[digits..].starts_with(". ")
}

/// A change's card with nothing of a stack on it.
fn plain_card(p: &Pr) -> Option<Card> {
    let mut c = p.card.clone()?;
    if c.kind == "stack" {
        c.kind = if p.radicle {
            "radicle_patch".into()
        } else {
            "pull_request".into()
        };
    }
    c.fields.retain(|f| !is_stack_field(&f.label));
    c.actions.retain(|a| a.id != "merge_stack");
    Some(c)
}

fn stack_card(st: &Stack, queued: &HashMap<String, usize>) -> Option<Card> {
    let bottom = &st.members[0];
    let mut c = plain_card(bottom)?;
    c.kind = "stack".into();
    let n = st.members.len();
    c.fields.push(CardField {
        label: "Stack".into(),
        value: format!("{n} changes, bottom first"),
    });
    let room = 20usize.saturating_sub(c.fields.len());
    let shown = if n > room { room.saturating_sub(1) } else { n };
    for (i, m) in st.members.iter().take(shown).enumerate() {
        c.fields.push(CardField {
            label: format!("{}. {}", i + 1, m.label),
            value: line(m, queued.get(&m.post).copied()),
        });
    }
    if shown < n {
        c.fields.push(CardField {
            label: format!("{}. …", shown + 1),
            value: format!("and {} more (stacks lists them all)", n - shown),
        });
    }
    // Merging the stack, next to the pull request's own Merge.
    if !bottom.radicle && c.actions.len() < 8 {
        let at = c
            .actions
            .iter()
            .position(|a| a.id == "merge")
            .map(|i| i + 1)
            .unwrap_or(c.actions.len());
        c.actions.insert(
            at,
            CardAction {
                id: "merge_stack".into(),
                label: "Merge stack".into(),
                action: "forge_action".into(),
                params: json!({ "do": "merge_stack", "confirm": true }),
            },
        );
    }
    Some(c)
}

/// Brings every stack and pull request card of the connection up to date.
pub(crate) fn refresh_stacks(cx: &mut Ctx) -> Result<()> {
    let stacks = stacks_of_hook(cx.store, cx.hook)?;
    let queued = crate::forge_queue::positions(cx.store, cx.hook)?;
    let mut want: HashMap<String, Card> = HashMap::new();
    for st in &stacks {
        if let Some(c) = stack_card(st, &queued) {
            want.insert(st.members[0].post.clone(), c);
        }
        let n = st.members.len();
        let bottom = &st.members[0];
        for (i, m) in st.members.iter().enumerate().skip(1) {
            if let Some(mut c) = plain_card(m) {
                c.fields.push(CardField {
                    label: "Stack".into(),
                    value: format!(
                        "{} of {n} in the stack on {} ({})",
                        i + 1,
                        bottom.label,
                        bottom.post
                    ),
                });
                want.insert(m.post.clone(), c);
            }
        }
    }
    for p in prs_of_hook(cx.store, cx.hook)? {
        let c = match want.remove(&p.post) {
            Some(c) => c,
            None => {
                let had = p.card.as_ref().is_some_and(|c| {
                    c.kind == "stack" || c.fields.iter().any(|f| is_stack_field(&f.label))
                });
                if !had {
                    continue;
                }
                match plain_card(&p) {
                    Some(c) => c,
                    None => continue,
                }
            }
        };
        if p.card.as_ref() != Some(&c) {
            put_card(cx, &p.post, c)?;
        }
    }
    Ok(())
}

fn stack_json(st: &Stack, queued: &HashMap<String, usize>) -> Value {
    let b = &st.members[0];
    json!({
        "post": b.post,
        "space": b.space,
        "hook": b.hook,
        "forge": b.forge,
        "repo": b.repo,
        "via": st.via,
        "title": b.title,
        "changes": st.members.iter().enumerate().map(|(i, m)| json!({
            "post": m.post,
            "number": m.number,
            "label": m.label,
            "title": m.title,
            "state": m.state,
            "checks": m.checks,
            "mergeable": m.mergeable,
            "review": m.review,
            "head": m.head,
            "base": m.base,
            "on": st.parent[i].map(|j| st.members[j].post.clone()),
            "queued": queued.get(&m.post),
            "url": m.url,
        })).collect::<Vec<_>>(),
    })
}

/// The stacks in the spaces `account` is in (or one space, or one
/// repository).
pub fn list(s: &Store, account: &str, space: Option<&str>, repo: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT h.id, h.space, sp.name FROM srv_hooks h
         JOIN members m ON m.space = h.space AND m.account = ?1
         JOIN spaces sp ON sp.id = h.space
         WHERE (?2 IS NULL OR h.space = ?2) ORDER BY h.created_at",
    )?;
    let hooks: Vec<(String, String, String)> = q
        .query_map(params![account, space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (hook, _, name) in hooks {
        let queued = crate::forge_queue::positions(s, &hook)?;
        for st in stacks_of_hook(s, &hook)? {
            if repo.is_some_and(|r| r != st.members[0].repo) {
                continue;
            }
            let mut v = stack_json(&st, &queued);
            v["space_name"] = json!(name);
            out.push(v);
        }
    }
    Ok(json!(out))
}

/// GitHub and Gitea: `PATCH …/pulls/{n}` `{base}`; GitLab: `PUT
/// …/merge_requests/{iid}` `{target_branch}`.
pub fn retarget_plan(forge: &str, api: &str, repo: &str, number: i64, base: &str) -> Call {
    if forge == crate::forge_gitcafe::FORGE {
        Call {
            method: "PATCH",
            url: format!("{api}/repos/{repo}/pulls/{number}"),
            body: json!({ "expectedVersion": null, "targetBranch": base }),
        }
    } else if forge == "gitlab" {
        Call {
            method: "PUT",
            url: crate::forge_prs::info_url(forge, api, repo, number),
            body: json!({ "target_branch": base }),
        }
    } else {
        Call {
            method: "PATCH",
            url: format!("{api}/repos/{repo}/pulls/{number}"),
            body: json!({ "base": base }),
        }
    }
}

/// `forge_action do: "merge_stack"`: merges the stack the post is in,
/// bottom first, stopping at the first failure.
pub(crate) async fn merge_stack(
    srv: &Shared,
    account: &str,
    post: &str,
    b: ActionB,
) -> Result<Value, ApiError> {
    let (s2, p2, a2) = (srv.clone(), post.to_string(), account.to_string());
    let st = blocking(move || {
        s2.with_store(|s| {
            target(s, &a2, &p2).or_else(|e| {
                if crate::radicle::is_radicle_post(s, &p2)? {
                    anyhow::bail!("invalid: Radicle has no merge command, so a stack of patches can't be merged from here; a delegate merges by pushing to the default branch")
                }
                Err(e)
            })?;
            let pr = pr_of_post(s, &p2)?.context("invalid: that post isn't a pull request")?;
            stacks_of_hook(s, &pr.hook)?
                .into_iter()
                .find(|st| st.members.iter().any(|m| m.post == p2))
                .context("invalid: that pull request isn't part of a stack of open changes")
        })
    })
    .await?;
    let method = b.method.clone().unwrap_or_else(|| "merge".into());
    if !matches!(method.as_str(), "merge" | "squash" | "rebase") {
        return Err(invalid(format!(
            "invalid: method is merge, squash or rebase, not {method}"
        )));
    }
    let gitcafe = st.members[0].forge == crate::forge_gitcafe::FORGE;
    if gitcafe && b.delete_branch == Some(true) {
        return Err(invalid(crate::forge_gitcafe::NO_DELETE));
    }
    let labels: Vec<String> = st.members.iter().map(|m| m.label.clone()).collect();
    need_confirmed(
        &b,
        &format!(
            "merging the stack merges {} pull requests in order ({})",
            labels.len(),
            labels.join(", ")
        ),
    )?;
    let delete = b.delete_branch.unwrap_or(false);
    // Head branch of each change merged here → the branch it went into.
    let mut merged_into: HashMap<String, String> = HashMap::new();
    let (mut merged, mut skipped) = (vec![], vec![]);
    let mut failed = Value::Null;
    for (i, m) in st.members.iter().enumerate() {
        let item = json!({"post": m.post, "number": m.number, "label": m.label});
        if !failed.is_null() {
            skipped.push(item);
            continue;
        }
        // Its base was the branch of a change just merged: point it at
        // where that change went, or it would merge into a dead branch.
        let below_merged = st.parent[i].is_some() && merged_into.contains_key(&m.base);
        let mut into = m.base.clone();
        if below_merged {
            into = merged_into[&m.base].clone();
            let (s2, a2, p2) = (srv.clone(), account.to_string(), m.post.clone());
            let t = blocking(move || s2.with_store(|s| target(s, &a2, &p2))).await?;
            if let Err(e) = send(
                &t,
                &retarget_plan(&t.forge, &t.api, &t.repo, t.number, &into),
            )
            .await
            {
                failed = json!({"post": m.post, "number": m.number, "label": m.label,
                    "error": format!("couldn't move its base to `{into}`: {}", e.1)});
                continue;
            }
            if gitcafe {
                // The merge below checks nothing moved since the thread was
                // brought up to date.
                crate::forge_gitcafe::reread(srv, &t).await?;
            }
        }
        let has_above = st.parent.contains(&Some(i));
        let mut ab = ActionB::new("merge");
        ab.method = Some(method.clone());
        ab.delete_branch = Some(delete && !has_above);
        match crate::forge_prs::act(srv, account, &m.post, ab).await {
            Ok(v) if v["merging"] == true => {
                failed = json!({"post": m.post, "number": m.number, "label": m.label, "merging": true,
                    "error": "GitCafe is still merging it; merge the rest of the stack once the thread says it's merged"});
            }
            Ok(v) => {
                let mut it = item;
                it["sha"] = v["sha"].clone();
                merged.push(it);
                merged_into.insert(m.head.clone(), into);
            }
            Err(e) => {
                failed =
                    json!({"post": m.post, "number": m.number, "label": m.label, "error": e.1});
            }
        }
    }
    let bottom = st.members[0].clone();
    let (mc, fc, sc) = (merged.clone(), failed.clone(), skipped.clone());
    let (srv2, a2, method2) = (srv.clone(), account.to_string(), method.clone());
    blocking(move || {
        with_ctx(&srv2, &bottom.hook, |cx| {
            let method = method2;
            let who = cx.store.person(&a2).map(|p| p.name).unwrap_or_default();
            let names = |v: &[Value]| {
                v.iter()
                    .filter_map(|x| x["label"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut text = format!("{who} merged the stack from Blastfurnace ({method})");
            if !mc.is_empty() {
                text.push_str(&format!("; merged {}", names(&mc)));
            }
            if !fc.is_null() {
                text.push_str(&format!(
                    "; stopped at {}: {}",
                    fc["label"].as_str().unwrap_or(""),
                    fc["error"].as_str().unwrap_or("")
                ));
            }
            if !sc.is_empty() {
                text.push_str(&format!("; not merged: {}", names(&sc)));
            }
            note_id(cx, &bottom.post, text)?;
            crate::db::audit(
                cx.store,
                &a2,
                "forge_write",
                &format!(
                    "merge_stack on {} from {} ({} merged)",
                    bottom.repo,
                    bottom.post,
                    mc.len()
                ),
            )?;
            crate::forge_flow::refresh(cx)
        })
    })
    .await?;
    Ok(json!({
        "ok": failed.is_null(),
        "stack": st.members[0].post,
        "method": method,
        "merged": merged,
        "failed": failed,
        "skipped": skipped,
    }))
}

// MARK: Swarms

/// Ids of posts (`p_…`) and tasks (`t_…`) named in a text.
fn refs(text: &str) -> BTreeSet<String> {
    let b = text.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i + 26 <= b.len() {
        let start_ok = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if start_ok && (b[i] == b'p' || b[i] == b't') && b[i + 1] == b'_' {
            let hex = &b[i + 2..i + 26];
            let end_ok = b.get(i + 26).is_none_or(|c| !c.is_ascii_alphanumeric());
            if end_ok
                && hex
                    .iter()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                out.insert(text[i..i + 26].to_string());
                i += 26;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// The task post a reference names, if it's in the space and isn't itself
/// a forge post.
fn task_post(s: &Store, space: &str, id: &str) -> Result<Option<String>> {
    let post: Option<String> = if id.starts_with("t_") {
        s.conn()
            .query_row(
                "SELECT post FROM tasks WHERE id = ?1 AND space = ?2",
                params![id, space],
                |r| r.get(0),
            )
            .optional()?
    } else {
        Some(id.to_string())
    };
    let Some(post) = post else { return Ok(None) };
    let ok: Option<i64> = s
        .conn()
        .query_row(
            "SELECT 1 FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0
               AND NOT EXISTS (SELECT 1 FROM srv_forge_links l WHERE l.post = posts.id)
               AND NOT EXISTS (SELECT 1 FROM srv_swarms w WHERE w.swarm_post = posts.id)",
            params![post, space],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ok.map(|_| post))
}

/// A swarm: its task post, its own post and its changes.
#[derive(Debug)]
pub(crate) struct Swarm {
    pub task_post: String,
    pub task_title: String,
    pub space: String,
    pub swarm_post: Option<String>,
    pub members: Vec<Pr>,
}

fn swarm(s: &Store, task_post: &str) -> Result<Option<Swarm>> {
    let row: Option<(String, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT space, swarm_post FROM srv_swarms WHERE task_post = ?1",
            [task_post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((space, swarm_post)) = row else {
        return Ok(None);
    };
    let posts: Vec<String> = s
        .conn()
        .prepare("SELECT change_post FROM srv_swarm_members WHERE task_post = ?1 ORDER BY at, change_post")?
        .query_map([task_post], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut members = vec![];
    for p in posts {
        if let Some(pr) = pr_of_post(s, &p)? {
            members.push(pr);
        }
    }
    let task_title: String = s
        .conn()
        .query_row("SELECT title FROM posts WHERE id = ?1", [task_post], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default();
    Ok(Some(Swarm {
        task_post: task_post.to_string(),
        task_title,
        space,
        swarm_post,
        members,
    }))
}

struct Counts {
    open: usize,
    merged: usize,
    closed: usize,
    passed: usize,
    failed: usize,
    pending: usize,
    approved: usize,
    changes_requested: usize,
    queued: usize,
}

fn counts(w: &Swarm, queued: &HashMap<String, usize>) -> Counts {
    let open: Vec<&Pr> = w.members.iter().filter(|m| m.state == "open").collect();
    let count = |f: &dyn Fn(&Pr) -> bool| open.iter().filter(|m| f(m)).count();
    Counts {
        open: open.len(),
        merged: w.members.iter().filter(|m| m.state == "merged").count(),
        closed: w.members.iter().filter(|m| m.state == "closed").count(),
        passed: count(&|m| m.checks.as_deref() == Some("passed")),
        failed: count(&|m| m.checks.as_deref() == Some("failed")),
        pending: count(&|m| m.checks.as_deref() == Some("pending")),
        approved: count(&|m| m.review.as_deref() == Some("approved")),
        changes_requested: count(&|m| m.review.as_deref() == Some("changes_requested")),
        queued: count(&|m| queued.contains_key(&m.post)),
    }
}

fn summary(w: &Swarm, c: &Counts) -> String {
    let mut open = format!("{} open", c.open);
    let mut more = vec![];
    if c.failed > 0 {
        more.push(format!("{} failing checks", c.failed));
    }
    if c.approved > 0 {
        more.push(format!("{} approved", c.approved));
    }
    if c.queued > 0 {
        more.push(format!("{} queued", c.queued));
    }
    if !more.is_empty() {
        open.push_str(&format!(" ({})", more.join(", ")));
    }
    format!(
        "{} agent changes for “{}”: {} merged, {open}, {} closed",
        w.members.len(),
        w.task_title,
        c.merged,
        c.closed
    )
}

fn swarm_card(w: &Swarm, queued: &HashMap<String, usize>) -> Card {
    let c = counts(w, queued);
    let mut fields = vec![
        ("Task", format!("{} ({})", w.task_title, w.task_post)),
        (
            "Changes",
            format!(
                "{}: {} open, {} merged, {} closed",
                w.members.len(),
                c.open,
                c.merged,
                c.closed
            ),
        ),
        (
            "Checks",
            format!(
                "{} passed, {} failed, {} pending",
                c.passed, c.failed, c.pending
            ),
        ),
        (
            "Reviews",
            format!(
                "{} approved, {} changes requested",
                c.approved, c.changes_requested
            ),
        ),
        ("Queued", c.queued.to_string()),
        ("Summary", summary(w, &c)),
    ]
    .into_iter()
    .map(|(l, v)| CardField {
        label: l.into(),
        value: crate::forge::clip(&v, 500),
    })
    .collect::<Vec<_>>();
    let room = 20 - fields.len();
    let n = w.members.len();
    let shown = if n > room { room - 1 } else { n };
    for m in w.members.iter().take(shown) {
        fields.push(CardField {
            label: crate::forge::clip(&format!("{}{}", m.repo, m.label), 60),
            value: line(m, queued.get(&m.post).copied()),
        });
    }
    if shown < n {
        fields.push(CardField {
            label: "More".into(),
            value: format!("and {} more (swarms lists them all)", n - shown),
        });
    }
    let act = |id: &str, label: &str, d: &str| CardAction {
        id: id.into(),
        label: label.into(),
        action: "forge_action".into(),
        params: json!({ "do": d, "confirm": true }),
    };
    let actions = if c.open > 0 {
        vec![
            act("approve_all", "Approve all", "swarm_approve"),
            act("queue_all", "Queue all", "swarm_queue"),
            act("close_all", "Close all", "swarm_close"),
        ]
    } else {
        vec![]
    };
    Card {
        kind: "swarm".into(),
        title: crate::forge::clip(&format!("Swarm: {}", w.task_title), 200),
        fields,
        actions,
    }
}

/// Finds the changes of this connection that name a task, groups them,
/// and keeps the swarm posts' cards current.
pub(crate) fn refresh_swarms(cx: &mut Ctx) -> Result<()> {
    let mut touched = BTreeSet::new();
    for p in prs_of_hook(cx.store, cx.hook)? {
        let text = format!("{}\n{}\n{}", p.title, p.body, field(&p.card, "Branch"));
        for id in refs(&text) {
            let Some(task) = task_post(cx.store, &p.space, &id)? else {
                continue;
            };
            cx.store.conn().execute(
                "INSERT OR IGNORE INTO srv_swarms(task_post, space, swarm_post, created_at) VALUES (?1, ?2, NULL, ?3)",
                params![task, p.space, now_ms()],
            )?;
            cx.store.conn().execute(
                "INSERT OR IGNORE INTO srv_swarm_members(task_post, change_post, at) VALUES (?1, ?2, ?3)",
                params![task, p.post, now_ms()],
            )?;
            touched.insert(task);
        }
    }
    for task in touched {
        update_swarm(cx, &task)?;
    }
    Ok(())
}

/// Makes the swarm's post once it has two changes, and keeps its card current.
fn update_swarm(cx: &mut Ctx, task: &str) -> Result<()> {
    let Some(w) = swarm(cx.store, task)? else {
        return Ok(());
    };
    if w.members.len() < 2 || w.space != cx.space {
        return Ok(());
    }
    let mut queued = HashMap::new();
    let hooks: BTreeSet<String> = w.members.iter().map(|m| m.hook.clone()).collect();
    for h in &hooks {
        queued.extend(crate::forge_queue::positions(cx.store, h)?);
    }
    let card = swarm_card(&w, &queued);
    match &w.swarm_post {
        Some(post) => {
            put_card(cx, post, card)?;
        }
        None => {
            let post = new_id("p");
            let mut card = card;
            crate::forge::stamp(&mut card, &post);
            cx.apply(Op::PostCreate {
                post: post.clone(),
                title: crate::forge::clip(&format!("Swarm: {}", w.task_title), 290),
                body: format!(
                    "Changes made for **{}** ({}), grouped here: one summary, and approve, queue or close them all at once. Each change keeps its own post for review.",
                    w.task_title, w.task_post
                ),
                post_type: PostType::Change,
                no_bump: false,
                card: Some(card),
            })?;
            cx.store.conn().execute(
                "UPDATE srv_swarms SET swarm_post = ?2 WHERE task_post = ?1",
                params![task, post],
            )?;
            note_id(
                cx,
                task,
                format!(
                    "{} changes made for this post are grouped in the swarm “Swarm: {}” ({post})",
                    w.members.len(),
                    w.task_title
                ),
            )?;
        }
    }
    Ok(())
}

fn swarm_json(w: &Swarm, queued: &HashMap<String, usize>) -> Value {
    let c = counts(w, queued);
    json!({
        "task_post": w.task_post,
        "task_title": w.task_title,
        "space": w.space,
        "swarm_post": w.swarm_post,
        "summary": summary(w, &c),
        "counts": {
            "total": w.members.len(), "open": c.open, "merged": c.merged, "closed": c.closed,
            "checks": {"passed": c.passed, "failed": c.failed, "pending": c.pending},
            "approved": c.approved, "changes_requested": c.changes_requested, "queued": c.queued,
        },
        "changes": w.members.iter().map(|m| json!({
            "post": m.post, "forge": m.forge, "repo": m.repo, "number": m.number, "label": m.label,
            "title": m.title, "state": m.state, "checks": m.checks, "mergeable": m.mergeable,
            "review": m.review, "queued": queued.get(&m.post), "url": m.url,
        })).collect::<Vec<_>>(),
    })
}

fn queued_for(s: &Store, w: &Swarm) -> Result<HashMap<String, usize>> {
    let mut queued = HashMap::new();
    let hooks: BTreeSet<String> = w.members.iter().map(|m| m.hook.clone()).collect();
    for h in &hooks {
        queued.extend(crate::forge_queue::positions(s, h)?);
    }
    Ok(queued)
}

/// Swarms (two or more changes) in the spaces `account` is in.
pub fn swarms(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let tasks: Vec<String> = s
        .conn()
        .prepare(
            "SELECT w.task_post FROM srv_swarms w JOIN members m ON m.space = w.space AND m.account = ?1
             JOIN posts p ON p.id = w.task_post AND p.deleted = 0
             WHERE w.swarm_post IS NOT NULL AND (?2 IS NULL OR w.space = ?2) ORDER BY w.created_at",
        )?
        .query_map(params![account, space], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for t in tasks {
        if let Some(w) = swarm(s, &t)? {
            let q = queued_for(s, &w)?;
            out.push(swarm_json(&w, &q));
        }
    }
    Ok(json!(out))
}

/// `forge_action do: swarm_approve | swarm_close | swarm_queue` on the
/// swarm's post or its task's post: every open change, continuing past
/// failures.
pub(crate) async fn swarm_action(
    srv: &Shared,
    account: &str,
    post: &str,
    b: ActionB,
) -> Result<Value, ApiError> {
    let what = b.action.trim_start_matches("swarm_").to_string();
    let (s2, p2, a2) = (srv.clone(), post.to_string(), account.to_string());
    let w = blocking(move || {
        s2.with_store(|s| {
            let task: Option<String> = s
                .conn()
                .query_row(
                    "SELECT task_post FROM srv_swarms WHERE (swarm_post = ?1 OR task_post = ?1) AND swarm_post IS NOT NULL",
                    [&p2],
                    |r| r.get(0),
                )
                .optional()?;
            let task = task.context("invalid: that post isn't a swarm or a task with a swarm")?;
            let w = swarm(s, &task)?.context("not found")?;
            s.role(&w.space, &a2)?.context("not found")?;
            Ok(w)
        })
    })
    .await?;
    let open: Vec<&Pr> = w.members.iter().filter(|m| m.state == "open").collect();
    let verb = match what.as_str() {
        "approve" => "approving",
        "close" => "closing",
        _ => "queueing",
    };
    need_confirmed(
        &b,
        &format!(
            "{verb} the swarm's {} open changes ({})",
            open.len(),
            open.iter()
                .map(|m| format!("{}{}", m.repo, m.label))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    let queued = {
        let (s2, task) = (srv.clone(), w.task_post.clone());
        blocking(move || {
            s2.with_store(|s| {
                let w = swarm(s, &task)?.context("not found")?;
                queued_for(s, &w)
            })
        })
        .await?
    };
    let (mut done, mut skipped, mut failed) = (vec![], vec![], vec![]);
    for m in &open {
        let item = json!({"post": m.post, "repo": m.repo, "number": m.number, "label": m.label});
        let skip = match what.as_str() {
            "approve" if m.review.as_deref() == Some("approved") => Some("already approved"),
            "queue" if queued.contains_key(&m.post) => Some("already queued"),
            _ => None,
        };
        if let Some(why) = skip {
            let mut it = item;
            it["why"] = json!(why);
            skipped.push(it);
            continue;
        }
        let r = match what.as_str() {
            "approve" => {
                let mut ab = ActionB::new("review");
                ab.event = Some("approve".into());
                crate::forge_prs::act(srv, account, &m.post, ab).await
            }
            "close" => {
                crate::forge_write::simple_action(srv, account, &m.post, ActionB::new("close"))
                    .await
            }
            _ => crate::forge_queue::add(srv, account, &m.post, b.method.as_deref()).await,
        };
        match r {
            Ok(_) => done.push(item),
            Err(e) => {
                let mut it = item;
                it["error"] = json!(e.1);
                failed.push(it);
            }
        }
    }
    // Closing from here: show it at once, as merging does.
    if what == "close" {
        for d in &done {
            let p = d["post"].as_str().unwrap_or("").to_string();
            let (srv2, a2) = (srv.clone(), account.to_string());
            blocking(move || {
                let hook = srv2
                    .with_store(|s| Ok(pr_of_post(s, &p)?.map(|x| x.hook).unwrap_or_default()))?;
                with_ctx(&srv2, &hook, |cx| {
                    if cx.card_label(&p)?.as_deref() == Some("Open") {
                        let who = cx.store.person(&a2).map(|x| x.name).unwrap_or_default();
                        cx.note(&p, format!("{who} closed it from Blastfurnace (swarm)"))?;
                        cx.state(&p, blastfurnace_proto::PostState::Resolved)?;
                        cx.card_state(&p, "Closed", false)?;
                    }
                    Ok(())
                })
            })
            .await?;
        }
    }
    let (srv2, a2, wp, task) = (
        srv.clone(),
        account.to_string(),
        w.swarm_post.clone().unwrap_or_default(),
        w.task_post.clone(),
    );
    let hooks: BTreeSet<String> = w.members.iter().map(|m| m.hook.clone()).collect();
    let (dn, sk, fl) = (done.len(), skipped.len(), failed.len());
    let what2 = what.clone();
    blocking(move || {
        for h in &hooks {
            crate::forge_flow::refresh_hook(&srv2, h)?;
        }
        let first = hooks.iter().next().cloned().unwrap_or_default();
        with_ctx(&srv2, &first, |cx| {
            let who = cx.store.person(&a2).map(|p| p.name).unwrap_or_default();
            let verb = match what2.as_str() {
                "approve" => "approved",
                "close" => "closed",
                _ => "queued",
            };
            note_id(
                cx,
                &wp,
                format!("{who} {verb} {dn} changes from the swarm ({sk} skipped, {fl} failed)"),
            )?;
            crate::db::audit(
                cx.store,
                &a2,
                "forge_write",
                &format!("swarm_{what2} on {task} ({dn} done)"),
            )?;
            if let Some(w) = swarm(cx.store, &task)? {
                let q = queued_for(cx.store, &w)?;
                put_card(cx, &wp, swarm_card(&w, &q))?;
            }
            Ok(())
        })
    })
    .await?;
    Ok(json!({
        "ok": failed.is_empty(),
        "swarm": w.swarm_post,
        "task_post": w.task_post,
        "do": what,
        "done": done,
        "skipped": skipped,
        "failed": failed,
    }))
}

// MARK: Routes

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    repo: Option<String>,
}

async fn stacks_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ListQ>,
) -> ApiResult {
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
                    q.repo.as_deref().filter(|x| !x.is_empty()),
                )
            })
        })
        .await?,
    ))
}

async fn swarms_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ListQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space = q.space.as_deref().filter(|x| !x.is_empty());
                if let Some(sp) = space {
                    s.role(sp, &a.account)?.context("not found")?;
                }
                swarms(s, &a.account, space)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/forge/stacks", get(stacks_route))
        .route("/v1/forge/swarms", get(swarms_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_post_and_task_ids() {
        let p = "p_0123456789abcdef01234567";
        let t = "t_89abcdef0123456789abcdef";
        let text = format!("Fixes {p}.\nagent/{t}-retry xp_0123456789abcdef01234567 p_0123");
        let r = refs(&text);
        assert_eq!(r.into_iter().collect::<Vec<_>>(), [p, t]);
    }

    #[test]
    fn stack_fields_are_told_apart() {
        assert!(is_stack_field("Stack"));
        assert!(is_stack_field("1. #12"));
        assert!(is_stack_field("12. c7befa3"));
        assert!(!is_stack_field("State"));
        assert!(!is_stack_field("1.5"));
    }

    #[test]
    fn retargets() {
        assert_eq!(
            retarget_plan("gitea", "https://g/api/v1", "o/r", 3, "main"),
            Call {
                method: "PATCH",
                url: "https://g/api/v1/repos/o/r/pulls/3".into(),
                body: json!({"base": "main"})
            }
        );
        assert_eq!(
            retarget_plan("gitlab", "https://g/api/v4", "g/p", 3, "main").body,
            json!({"target_branch": "main"})
        );
    }
}
