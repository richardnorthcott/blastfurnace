// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What happens around pull request posts beyond one pull request:
//! stacked changes (`forge_stacks`), the merge queue (`forge_queue`),
//! agent change swarms (`forge_stacks`) and releases (`forge_releases`).
//!
//! This module holds what they share: a snapshot of a pull request post
//! ([`Pr`]), the space's forge settings (which agent fixes conflicts,
//! which writes release retrospectives, whether releases are anchored),
//! asking an agent for a run, and the refresh that runs after every forge
//! delivery and every action that changes a pull request, so stack and
//! swarm cards and the queue stay current.

use crate::forge::Ctx;
use crate::forge_write::ActionB;
use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CommentKind, Op, RunState};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_settings(
    space TEXT PRIMARY KEY,
    fixer TEXT,
    scribe TEXT,
    anchor_releases INTEGER,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_forge_merged(
    post TEXT PRIMARY KEY,
    hook TEXT NOT NULL,
    merged_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_forge_merged_hook ON srv_forge_merged(hook, merged_at);
CREATE TABLE IF NOT EXISTS srv_change_parents(
    repo TEXT NOT NULL,
    change TEXT NOT NULL,
    parent TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(repo, change)
);
"#;

/// The `forge_action` values handled here.
pub const ACTIONS: [&str; 6] = [
    "merge_stack",
    "queue_add",
    "queue_remove",
    "swarm_approve",
    "swarm_close",
    "swarm_queue",
];

/// A pull request (or merge request, or Radicle patch) post as the server
/// knows it now.
#[derive(Debug, Clone)]
pub(crate) struct Pr {
    pub post: String,
    pub hook: String,
    pub space: String,
    /// gitea, forgejo, github, gitlab or radicle.
    pub forge: String,
    pub radicle: bool,
    pub repo: String,
    /// The number, or a Radicle patch's 7-character id.
    pub number: Value,
    /// `#12`, `!12` or `c7befa3`.
    pub label: String,
    pub title: String,
    pub body: String,
    /// open, merged or closed.
    pub state: String,
    pub checks: Option<String>,
    pub mergeable: Option<bool>,
    pub review: Option<String>,
    /// Branch names; for a Radicle patch, 8-character commit prefixes.
    pub head: String,
    pub base: String,
    /// The head commit, where known.
    pub sha: String,
    pub card: Option<Card>,
    pub url: String,
}

pub(crate) fn field(card: &Option<Card>, label: &str) -> String {
    card.as_ref()
        .and_then(|c| c.fields.iter().find(|f| f.label == label))
        .map(|f| f.value.clone())
        .unwrap_or_default()
}

type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    String,
);

fn from_row(r: Row) -> Pr {
    let (
        post,
        hook,
        space,
        forge,
        kind,
        key,
        title,
        body,
        card,
        sha,
        checks,
        mergeable,
        review,
        hrepo,
    ) = r;
    let card: Option<Card> = card.and_then(|c| serde_json::from_str(&c).ok());
    let state = match field(&card, "State").to_ascii_lowercase().as_str() {
        "merged" => "merged",
        "closed" | "archived" => "closed",
        _ => "open",
    }
    .to_string();
    let radicle = kind == "rad_patch";
    let (repo, number, label, title) = if radicle {
        let repo = field(&card, "Repository");
        let repo = if repo.is_empty() { hrepo } else { repo };
        let short = key.get(..7).unwrap_or(key.as_str()).to_string();
        let t = title
            .split_once(": ")
            .map(|(_, t)| t.to_string())
            .unwrap_or(title);
        (repo, json!(short), short, t)
    } else {
        let (repo, n) = key.rsplit_once(['#', '!']).unwrap_or((key.as_str(), ""));
        let mark = if key.contains('!') { "!" } else { "#" };
        let t = title
            .strip_prefix(&format!("{key}: "))
            .map(str::to_string)
            .unwrap_or(title.clone());
        (
            repo.to_string(),
            json!(n.parse::<i64>().ok()),
            format!("{mark}{n}"),
            t,
        )
    };
    let (head, base) = if radicle {
        // "base → head"
        let bh = field(&card, "Base/Head");
        let (b, h) = bh.split_once(" → ").unwrap_or(("", ""));
        (h.trim().to_string(), b.trim().to_string())
    } else {
        // "head → base"
        let br = field(&card, "Branch");
        let (h, b) = br.split_once(" → ").unwrap_or(("", ""));
        (h.trim().to_string(), b.trim().to_string())
    };
    Pr {
        url: field(&card, "Link"),
        post,
        hook,
        space,
        forge: if radicle { "radicle".into() } else { forge },
        radicle,
        repo,
        number,
        label,
        title,
        body,
        state,
        checks,
        mergeable: mergeable.map(|m| m != 0),
        review,
        head,
        base,
        sha,
        card,
    }
}

const PR_SQL: &str =
    "SELECT l.post, l.hook, p.space, h.forge, l.kind, l.key, p.title, p.body, p.card,
        coalesce(l.sha, ''), st.checks, st.mergeable, st.review, coalesce(h.repo, '')
     FROM srv_forge_links l
     JOIN posts p ON p.id = l.post AND p.deleted = 0
     JOIN srv_hooks h ON h.id = l.hook
     LEFT JOIN srv_forge_pr_status st ON st.post = l.post
     WHERE l.kind IN ('pr', 'rad_patch')";

fn query(s: &Store, cond: &str, arg: &str) -> Result<Vec<Pr>> {
    let mut q = s
        .conn()
        .prepare(&format!("{PR_SQL} AND {cond} ORDER BY p.created_at, p.id"))?;
    let rows = q.query_map([arg], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
            r.get(11)?,
            r.get(12)?,
            r.get(13)?,
        ))
    })?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<Row>>>()?
        .into_iter()
        .map(from_row)
        .collect())
}

/// Every pull request post of a forge connection, oldest first.
pub(crate) fn prs_of_hook(s: &Store, hook: &str) -> Result<Vec<Pr>> {
    query(s, "l.hook = ?1", hook)
}

/// The pull request a post is linked to.
pub(crate) fn pr_of_post(s: &Store, post: &str) -> Result<Option<Pr>> {
    Ok(query(s, "l.post = ?1", post)?.into_iter().next())
}

// MARK: Settings

/// Who fixes and who writes up, per space.
#[derive(Debug, Default)]
pub(crate) struct Settings {
    pub fixer: Option<String>,
    pub scribe: Option<String>,
    pub anchor_releases: Option<bool>,
}

pub(crate) fn settings(s: &Store, space: &str) -> Result<Settings> {
    Ok(s.conn()
        .query_row(
            "SELECT fixer, scribe, anchor_releases FROM srv_forge_settings WHERE space = ?1",
            [space],
            |r| {
                Ok(Settings {
                    fixer: r.get(0)?,
                    scribe: r.get(1)?,
                    anchor_releases: r.get::<_, Option<i64>>(2)?.map(|v| v != 0),
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// Whether the space anchors its releases: never while its blockchain
/// proofs are off; as set, else when any of its threads has been marked
/// for anchoring.
pub(crate) fn anchors(s: &Store, space: &str) -> Result<bool> {
    if crate::proof_switch::of_space(s, space, None)?.mode == blastfurnace_proto::ProofMode::Off {
        return Ok(false);
    }
    if let Some(v) = settings(s, space)?.anchor_releases {
        return Ok(v);
    }
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_anchor_leaves WHERE space = ?1 LIMIT 1",
            [space],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The configured agent, if it is still an agent in the space.
pub(crate) fn agent_in(s: &Store, space: &str, agent: Option<String>) -> Result<Option<String>> {
    let Some(a) = agent else { return Ok(None) };
    if s.role(space, &a)?.is_none() {
        return Ok(None);
    }
    Ok(Some(a))
}

fn settings_json(s: &Store, space: &str) -> Result<Value> {
    let st = settings(s, space)?;
    let handle = |a: &Option<String>| -> Value {
        a.as_ref()
            .and_then(|a| s.person(a).ok())
            .map(|p| json!(p.handle))
            .unwrap_or(Value::Null)
    };
    let mut out = json!({
        "space": space,
        "fixer": handle(&st.fixer),
        "scribe": handle(&st.scribe),
        "anchor_releases": st.anchor_releases,
        "anchors": anchors(s, space)?,
    });
    for (k, v) in crate::forge_tasks::flow_json(s, space)?
        .as_object()
        .into_iter()
        .flatten()
    {
        out[k] = v.clone();
    }
    Ok(out)
}

#[derive(Deserialize)]
struct SpaceQ {
    space: String,
}

async fn get_settings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.role(&q.space, &a.account)?.context("not found")?;
                settings_json(s, &q.space)
            })
        })
        .await?,
    ))
}

/// `{space, fixer?, scribe?, anchor_releases?}`: a member left out keeps
/// its value; `null` (or "") clears it.
async fn put_settings(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let space = b["space"].as_str().context("invalid: space is required")?;
                let role = s.role(space, &a.account)?.context("not found")?;
                ensure!(
                    role == "owner" || role == "admin",
                    "forbidden: only space admins can change the space's forge settings"
                );
                let mut st = settings(s, space)?;
                let agent = |k: &str| -> Result<Option<String>> {
                    let h = b[k].as_str().map(str::trim).unwrap_or("");
                    if h.is_empty() {
                        return Ok(None);
                    }
                    let acct = s
                        .account_by_handle(h)?
                        .with_context(|| format!("invalid: no account @{}", h.trim_start_matches('@')))?;
                    ensure!(acct.agent, "invalid: @{} isn't an agent", acct.handle);
                    ensure!(
                        s.role(space, &acct.id)?.is_some(),
                        "invalid: add @{} to the space first",
                        acct.handle
                    );
                    Ok(Some(acct.id))
                };
                if b.get("fixer").is_some() {
                    st.fixer = agent("fixer")?;
                }
                if b.get("scribe").is_some() {
                    st.scribe = agent("scribe")?;
                }
                if let Some(v) = b.get("anchor_releases") {
                    st.anchor_releases = v.as_bool();
                }
                s.conn().execute(
                    "INSERT INTO srv_forge_settings(space, fixer, scribe, anchor_releases, at) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(space) DO UPDATE SET fixer = excluded.fixer, scribe = excluded.scribe,
                        anchor_releases = excluded.anchor_releases, at = excluded.at",
                    params![space, st.fixer, st.scribe, st.anchor_releases.map(i64::from), now_ms()],
                )?;
                crate::forge_tasks::set_flow(s, space, &b)?;
                db::audit(s, &a.account, "forge_settings", space)?;
                settings_json(s, space)
            })
        })
        .await?,
    ))
}

// MARK: Runs and notes

/// A system note in a post; answers the comment's id.
pub(crate) fn note_id(cx: &mut Ctx, post: &str, body: String) -> Result<String> {
    let comment = new_id("c");
    cx.apply(Op::CommentCreate {
        comment: comment.clone(),
        post: post.to_string(),
        parent: None,
        body,
        comment_kind: CommentKind::System,
        anchor: None,
        card: None,
    })?;
    Ok(comment)
}

/// Asks `agent` for a run on `post`: a comment mentioning it, and a queued
/// run request answering that comment (on the node most recently offering
/// work in the space, if any). Answers the run's id.
pub(crate) fn request_run(
    cx: &mut Ctx,
    post: &str,
    agent: &str,
    ask: &str,
    summary: &str,
) -> Result<String> {
    let handle = cx.store.person(agent)?.handle;
    let comment = new_id("c");
    cx.apply(Op::CommentCreate {
        comment: comment.clone(),
        post: post.to_string(),
        parent: None,
        body: format!("@{handle} {ask}"),
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: None,
    })?;
    let node: Option<String> = cx
        .store
        .conn()
        .query_row(
            "SELECT device FROM nodes WHERE space = ?1 AND accepting = 1 ORDER BY updated_at DESC LIMIT 1",
            [cx.space],
            |r| r.get(0),
        )
        .optional()?;
    let run = new_id("r");
    cx.apply(Op::RunSet {
        run: run.clone(),
        post: post.to_string(),
        request_comment: Some(comment),
        agent: agent.to_string(),
        state: RunState::Queued,
        steps: vec![],
        summary: Some(summary.chars().take(300).collect()),
        result_comment: None,
        node,
    })?;
    Ok(run)
}

/// Replaces a post's card (stamping the post into its buttons) when it
/// differs from the stored one.
pub(crate) fn put_card(cx: &mut Ctx, post: &str, mut card: Card) -> Result<bool> {
    crate::forge::stamp(&mut card, post);
    let now: Option<String> = cx
        .store
        .conn()
        .query_row("SELECT card FROM posts WHERE id = ?1", [post], |r| r.get(0))
        .optional()?
        .flatten();
    let same = now
        .and_then(|c| serde_json::from_str::<Card>(&c).ok())
        .is_some_and(|c| c == card);
    if same {
        return Ok(false);
    }
    cx.apply(Op::PostEdit {
        post: post.to_string(),
        title: None,
        body: None,
        card: Some(card),
    })?;
    Ok(true)
}

/// Refuses a request the person hasn't said yes to.
pub(crate) fn need_confirmed(b: &ActionB, what: &str) -> Result<(), ApiError> {
    if b.confirmed == Some(true) {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::BAD_REQUEST,
        format!("confirm: {what}; ask, then send it again with confirmed: true"),
    ))
}

pub(crate) fn invalid(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

// MARK: After a delivery

/// After every forge delivery: a pull request whose base branch changed
/// gets its card's Branch updated, GitHub's merge queue reports are taken,
/// then the connection is refreshed.
pub(crate) fn after_delivery(cx: &mut Ctx, event: &str, p: &Value) -> Result<()> {
    rebased_card(cx, event, p)?;
    crate::forge_queue::on_delivery(cx, event, p)?;
    refresh(cx)
}

/// GitHub and Gitea say `changes.base` on `edited`; GitLab
/// `changes.target_branch` on an update.
fn rebased_card(cx: &mut Ctx, event: &str, p: &Value) -> Result<()> {
    let (key, base) = match event {
        "pull_request" if p["changes"]["base"].is_object() => {
            let pr = &p["pull_request"];
            (
                format!(
                    "{}#{}",
                    p["repository"]["full_name"].as_str().unwrap_or(""),
                    pr["number"].as_i64().or(p["number"].as_i64()).unwrap_or(0)
                ),
                pr["base"]["ref"].as_str().unwrap_or("").to_string(),
            )
        }
        "Merge Request Hook" if p["changes"]["target_branch"].is_object() => (
            format!(
                "{}!{}",
                p["project"]["path_with_namespace"].as_str().unwrap_or(""),
                p["object_attributes"]["iid"].as_i64().unwrap_or(0)
            ),
            p["changes"]["target_branch"]["current"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        ),
        _ => return Ok(()),
    };
    if base.is_empty() {
        return Ok(());
    }
    let Some(post) = cx.link("pr", &key)? else {
        return Ok(());
    };
    let Some(pr) = pr_of_post(cx.store, &post)? else {
        return Ok(());
    };
    if let Some(mut card) = pr.card.clone() {
        if let Some(f) = card.fields.iter_mut().find(|f| f.label == "Branch") {
            f.value = format!("{} → {base}", pr.head);
            put_card(cx, &post, card)?;
            note_id(cx, &post, format!("Its base is now `{base}`"))?;
        }
    }
    Ok(())
}

/// Keeps a connection's derived state current: when changes were merged
/// (for releases), the merge queue, stack cards and swarm cards.
pub(crate) fn refresh(cx: &mut Ctx) -> Result<()> {
    record_merged(cx.store, cx.hook)?;
    crate::forge_queue::sweep(cx)?;
    crate::forge_stacks::refresh_stacks(cx)?;
    crate::forge_stacks::refresh_swarms(cx)?;
    Ok(())
}

/// Notes when each of the connection's changes was first seen merged.
pub(crate) fn record_merged(s: &Store, hook: &str) -> Result<()> {
    let now = now_ms();
    for pr in prs_of_hook(s, hook)? {
        if pr.state == "merged" {
            s.conn().execute(
                "INSERT OR IGNORE INTO srv_forge_merged(post, hook, merged_at) VALUES (?1, ?2, ?3)",
                params![pr.post, hook, now],
            )?;
        }
    }
    Ok(())
}

/// [`refresh`] from outside a delivery.
pub(crate) fn refresh_hook(srv: &Shared, hook: &str) -> Result<()> {
    let bot = &srv.bot;
    srv.with_store(|s| {
        let space: Option<String> = s
            .conn()
            .query_row("SELECT space FROM srv_hooks WHERE id = ?1", [hook], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(space) = space else { return Ok(()) };
        let mut cx = Ctx {
            store: s,
            bot,
            hook,
            space: &space,
            applied: vec![],
            woke: 0,
        };
        refresh(&mut cx)
    })?;
    srv.notify_pub();
    Ok(())
}

/// Runs `f` with a Ctx for `hook`, then tells waiting clients.
pub(crate) fn with_ctx<T>(
    srv: &Shared,
    hook: &str,
    f: impl FnOnce(&mut Ctx) -> Result<T>,
) -> Result<T> {
    let bot = &srv.bot;
    let out = srv.with_store(|s| {
        let space: String = s
            .conn()
            .query_row("SELECT space FROM srv_hooks WHERE id = ?1", [hook], |r| {
                r.get(0)
            })
            .optional()?
            .context("invalid: the forge connection was removed")?;
        let mut cx = Ctx {
            store: s,
            bot,
            hook,
            space: &space,
            applied: vec![],
            woke: 0,
        };
        f(&mut cx)
    })?;
    srv.notify_pub();
    Ok(out)
}

/// `forge_action` with one of [`ACTIONS`].
pub(crate) async fn act(
    srv: &Shared,
    account: &str,
    post: &str,
    b: ActionB,
) -> Result<Value, ApiError> {
    match b.action.as_str() {
        "merge_stack" => crate::forge_stacks::merge_stack(srv, account, post, b).await,
        "queue_add" => crate::forge_queue::add(srv, account, post, b.method.as_deref()).await,
        "queue_remove" => crate::forge_queue::remove(srv, account, post).await,
        _ => crate::forge_stacks::swarm_action(srv, account, post, b).await,
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/forge/settings", get(get_settings).put(put_settings))
        .merge(crate::forge_stacks::routes())
        .merge(crate::forge_queue::routes())
        .merge(crate::forge_releases::routes())
}
