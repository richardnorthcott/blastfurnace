// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tools Down (feature `tools_down`): a server admin stops all agent and
//! automated work on the server at once, for an emergency, with a notice to
//! everyone. The notice can be reworded while the order holds.
//!
//! The order is one record in the store, so it outlives a restart, and the
//! engine refuses agents' events and every run that would start or go on
//! while it holds ([`blastfurnace_engine::ToolsDown`]). Here is the rest:
//!
//! - **The runs under way** are paused, in every space this server hosts,
//!   each signed by the server's own account; its nodes hold them as they
//!   hold any paused run. T3 Code threads, which only T3 Code can stop, are
//!   asked to stop their turn there.
//! - **What the server does by itself** asks [`up`] first: workflows and
//!   standing work, automatic routing, the server's AI, sandboxes, merges
//!   that wait their turn, sprints on a schedule, bot apps, and deliveries
//!   to outside automations. What happened while tools were down starts no
//!   workflow afterwards.
//! - **The notice** goes out three ways: with every answer to
//!   `GET /v1/events` (an app shows it at once, on top of everything), as a
//!   direct message from @furnace, and through people's messaging channels.
//!
//! What goes on: people's own writing (scheduled messages of theirs too),
//! bridges that carry it, reminders, calendars, backups, and what comes in
//! from forges, mail and project tools.
//!
//! Lifting it puts the runs it paused back in their queue, unless the admin
//! says not to. It takes a person with a freshly typed password; giving the
//! order doesn't, as that may be urgent.

use crate::{auth, blocking, db, ApiResult, Server, Shared};
use anyhow::{ensure, Result};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::{Store, ToolsDown, TOOLS_DOWN_KEY, TOOLS_DOWN_REFUSAL};
use blastfurnace_proto::{new_id, now_ms, CommentKind, Event, Op, PostType, RunState, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Mutex;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_tools_down_runs(
    run TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    was TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tools_down_notes(
    account TEXT NOT NULL,
    order_id TEXT NOT NULL,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    rev INTEGER NOT NULL,
    PRIMARY KEY(account, order_id)
);
"#;

/// The longest notice, in characters.
pub const MESSAGE_MAX: usize = 2_000;
const TITLE: &str = "Tools down";
const STANDARD: &str = "All agents and automated work are paused. You can go on writing and working yourself; please don't start agents or automations elsewhere until this is lifted.";

/// Whether automated work may go on. A store that can't be read says no.
pub fn up(srv: &Server) -> bool {
    srv.with_store(|s| s.tools_up()).is_ok()
}

/// The host's rule for an event a client sends, also one bound for another
/// server's space.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    s.check_tools_down(ev)?;
    if s.tools_down()?.on
        && !matches!(
            &ev.event.op,
            Op::RunSet { .. } | Op::NodeSet { .. } | Op::MlsCommit { .. }
        )
        && crate::integrations::is_via(s, &ev.event.device)?
    {
        anyhow::bail!(TOOLS_DOWN_REFUSAL);
    }
    Ok(())
}

fn save(s: &Store, t: &ToolsDown) -> Result<()> {
    s.meta_set(TOOLS_DOWN_KEY, &serde_json::to_string(t)?)
}

fn who(s: &Store, account: &str) -> Value {
    if account.is_empty() {
        return Value::Null;
    }
    crate::workflow::person(s, account)
}

/// The order as `account` may see it; none for an account made from a
/// community's join link, which isn't part of the team.
pub fn view(s: &Store, account: &str) -> Result<Value> {
    if crate::community::is_link_guest(s, account)? {
        return Ok(Value::Null);
    }
    let t = s.tools_down()?;
    let mut v = json!({
        "on": t.on, "rev": t.rev, "message": t.message, "by": who(s, &t.by), "since": t.since,
        "edited_by": t.edited_by.as_deref().map(|a| who(s, a)), "edited_at": t.edited_at,
    });
    if !t.on {
        v["lifted_by"] = t.lifted_by.as_deref().map_or(Value::Null, |a| who(s, a));
        v["lifted_at"] = json!(t.lifted_at);
    }
    Ok(v)
}

/// As [`view`], with what an admin acts on.
fn full(s: &Store, account: &str) -> Result<Value> {
    let mut v = view(s, account)?;
    if v.is_null() {
        return Ok(json!({"on": false, "rev": 0, "can_change": false}));
    }
    let admin = db::is_admin(s, account)? && !s.person(account)?.agent;
    v["can_change"] = json!(admin);
    if admin {
        let paused: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_tools_down_runs t JOIN runs r ON r.id = t.run WHERE r.state = 'paused'",
            [],
            |r| r.get(0),
        )?;
        v["paused_runs"] = json!(paused);
        // Threads in another program that didn't confirm they stopped.
        v["not_stopped"] = s
            .meta_get(OUTSIDE)?
            .and_then(|x| serde_json::from_str(&x).ok())
            .unwrap_or_else(|| json!([]));
    }
    Ok(v)
}

fn may(s: &Store, account: &str) -> Result<()> {
    ensure!(
        db::is_admin(s, account)? && !s.person(account)?.agent,
        "forbidden: only a server admin, in person, can call tools down or lift it"
    );
    Ok(())
}

fn clean(message: &str) -> Result<String> {
    let m = message.trim();
    ensure!(
        m.chars().count() <= MESSAGE_MAX,
        "invalid: a notice is at most {MESSAGE_MAX} characters"
    );
    Ok(m.to_string())
}

/// Sets a run's state as the server. The server's account needn't be in the
/// run's space, so the event is ordered without the host's membership
/// checks, which replicas don't repeat.
fn set_run(srv: &Server, s: &mut Store, run: &str, space: &str, state: RunState) -> Result<()> {
    let r = match s.run(run)? {
        Some(r) => r,
        None => return Ok(()),
    };
    let op = Op::RunSet {
        run: run.into(),
        post: r.post,
        request_comment: None,
        agent: r.agent.id,
        state,
        steps: serde_json::from_value(r.steps).unwrap_or_default(),
        summary: None,
        result_comment: None,
        node: None,
    };
    let ev = Event::new(space, &srv.bot.account, &srv.bot.key.public().id(), op).sign(&srv.bot.key);
    s.host_apply_own(&ev)?;
    Ok(())
}

/// Pauses every run under way that this server orders. Safe to repeat.
fn pause_runs(srv: &Server, s: &mut Store) -> Result<usize> {
    let mut n = 0;
    for (run, space, was) in s.runs_under_way()? {
        if crate::federation::replica_link(s, &space)?.is_some() || s.run_follows_t3(&run)? {
            continue;
        }
        // One run that can't be paused doesn't keep the others going.
        if let Err(e) = set_run(srv, s, &run, &space, RunState::Paused) {
            crate::report!("tools down: run {run} wasn't paused: {e:#}");
            continue;
        }
        s.conn().execute(
            "INSERT OR REPLACE INTO srv_tools_down_runs(run, space, was) VALUES (?1, ?2, ?3)",
            params![run, space, was],
        )?;
        n += 1;
    }
    Ok(n)
}

/// Gives the order. Given again while it holds, it pauses whatever still
/// runs, and rewords the notice when `message` says something.
fn order(srv: &Server, s: &mut Store, actor: &str, message: Option<&str>) -> Result<Value> {
    may(s, actor)?;
    let old = s.tools_down()?;
    if old.on {
        if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
            reword(s, actor, m)?;
        }
    } else {
        let t = ToolsDown {
            on: true,
            rev: old.rev + 1,
            order: new_id("td"),
            message: clean(message.unwrap_or(""))?,
            by: actor.into(),
            since: now_ms(),
            ..Default::default()
        };
        // Kept first, so nothing starts while the runs are paused.
        save(s, &t)?;
        s.meta_set(OUTSIDE, "[]")?;
        s.conn().execute("DELETE FROM srv_tools_down_runs", [])?;
        db::audit(s, actor, "tools_down", &t.message)?;
    }
    pause_runs(srv, s)?;
    full(s, actor)
}

fn reword(s: &Store, actor: &str, message: &str) -> Result<()> {
    may(s, actor)?;
    let mut t = s.tools_down()?;
    ensure!(t.on, "invalid: tools aren't down");
    let m = clean(message)?;
    if m == t.message {
        return Ok(());
    }
    t.message = m;
    t.rev += 1;
    t.edited_by = Some(actor.into());
    t.edited_at = Some(now_ms());
    save(s, &t)?;
    db::audit(s, actor, "tools_down_notice", &t.message)
}

fn lift(srv: &Server, s: &mut Store, actor: &str, resume: bool) -> Result<Value> {
    may(s, actor)?;
    let mut t = s.tools_down()?;
    ensure!(t.on, "invalid: tools aren't down");
    t.on = false;
    t.rev += 1;
    t.lifted_by = Some(actor.into());
    t.lifted_at = Some(now_ms());
    save(s, &t)?;
    let mut resumed = 0;
    if resume {
        let runs: Vec<(String, String)> = s
            .conn()
            .prepare(
                "SELECT t.run, t.space FROM srv_tools_down_runs t JOIN runs r ON r.id = t.run
                 WHERE r.state = 'paused' ORDER BY r.created_at",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (run, space) in runs {
            // One whose commission was stopped meanwhile stays paused.
            if s.run_held(&run)? {
                continue;
            }
            match set_run(srv, s, &run, &space, RunState::Queued) {
                Ok(()) => resumed += 1,
                Err(e) => crate::report!("tools down: run {run} didn't go on: {e:#}"),
            }
        }
    }
    s.conn().execute("DELETE FROM srv_tools_down_runs", [])?;
    db::audit(
        s,
        actor,
        "tools_down_lifted",
        &format!("resumed {resumed} runs"),
    )?;
    let mut v = full(s, actor)?;
    v["resumed_runs"] = json!(resumed);
    Ok(v)
}

// MARK: The notice as a message

/// The people of the team: accounts that can sign in here, without agents,
/// ones turned off and a community's guests.
fn team(s: &Store) -> Result<Vec<String>> {
    let mut q = s.conn().prepare(
        "SELECT a.id FROM accounts a JOIN srv_accounts x ON x.id = a.id
         WHERE a.agent = 0 AND x.disabled = 0
           AND NOT EXISTS (SELECT 1 FROM srv_community_accounts c WHERE c.account = a.id)
         ORDER BY a.id",
    )?;
    let v = q
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn words(s: &Store, t: &ToolsDown) -> String {
    let handle = |a: &str| s.person(a).map(|p| p.handle).unwrap_or_default();
    let text = if t.message.is_empty() {
        STANDARD
    } else {
        &t.message
    };
    let mut out = format!("{text}\n\nCalled by @{}.", handle(&t.by));
    if let Some(e) = &t.edited_by {
        out.push_str(&format!(" Notice changed by @{}.", handle(e)));
    }
    out
}

/// Brings one person's message up to date with the order.
fn tell(srv: &Server, s: &mut Store, account: &str) -> Result<()> {
    let t = s.tools_down()?;
    let known: Option<(String, String, i64)> = s
        .conn()
        .query_row(
            "SELECT space, post, rev FROM srv_tools_down_notes WHERE account = ?1 AND order_id = ?2",
            [account, &t.order],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (space, note) = match known {
        Some((_, _, rev)) if rev >= t.rev => return Ok(()),
        // Lifted before they were told: nothing to say.
        None if !t.on => return Ok(()),
        Some((space, note, _)) => {
            let op = if t.on {
                Op::PostEdit {
                    post: note.clone(),
                    title: None,
                    body: Some(words(s, &t)),
                    card: None,
                }
            } else {
                Op::CommentCreate {
                    comment: new_id("c"),
                    post: note.clone(),
                    parent: None,
                    body: "Tools down is over. Agents and automated work can go on.".into(),
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: None,
                }
            };
            srv.wf_apply(s, &space, op)?;
            (space, note)
        }
        None => {
            let space = srv.bot_dm(s, account)?;
            let note = new_id("p");
            let body = words(s, &t);
            srv.wf_apply(
                s,
                &space,
                Op::PostCreate {
                    post: note.clone(),
                    title: TITLE.into(),
                    body: body.clone(),
                    post_type: PostType::Announcement,
                    no_bump: false,
                    card: None,
                },
            )?;
            let why: String = format!("{TITLE}: {body}").chars().take(400).collect();
            let nudge = new_id("ng");
            s.conn().execute(
                "INSERT INTO srv_nudges(id, account, space, post, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, 2, 'thread', ?6)",
                params![nudge, account, space, note, why, now_ms()],
            )?;
            if let Err(e) =
                crate::tuyeres::nudge(s, account, &nudge, &why, &space, Some(&note), None, false)
            {
                crate::report!("tools down: telling {account}: {e:#}");
            }
            (space, note)
        }
    };
    s.conn().execute(
        "INSERT OR REPLACE INTO srv_tools_down_notes(account, order_id, space, post, rev) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![account, t.order, space, note, t.rev],
    )?;
    Ok(())
}

/// Tells everyone what they haven't been told, one at a time so the server
/// goes on answering. A restart picks up where it stopped.
fn tell_all(srv: &Server) -> Result<()> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let people = srv.with_store(|s| {
        if s.tools_down()?.order.is_empty() {
            return Ok(vec![]);
        }
        team(s)
    })?;
    for a in people {
        if let Err(e) = srv.with_store(|s| tell(srv, s, &a)) {
            crate::report!("tools down: telling {a}: {e:#}");
        }
    }
    srv.notify_pub();
    Ok(())
}

// MARK: Work in other programs

/// The meta key: titles of T3 Code threads that didn't confirm they stopped.
const OUTSIDE: &str = "tools_down_outside";

/// Asks T3 Code to stop the turns under way there, and keeps which didn't.
async fn stop_outside(srv: &Shared) {
    for wait in [0u64, 10, 60] {
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        if up(srv) {
            return;
        }
        let left = crate::t3code::stop_turns(srv).await;
        let _ = srv.with_store(|s| s.meta_set(OUTSIDE, &json!(left).to_string()));
        if left.is_empty() {
            return;
        }
    }
}

/// After a change: wakes every waiting client, then tells people.
fn after(srv: &Shared, stop: bool) {
    srv.wake_all();
    if stop {
        let s2 = srv.clone();
        tokio::spawn(async move { stop_outside(&s2).await });
    }
    let s2 = srv.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = tell_all(&s2) {
            crate::report!("tools down: {e:#}");
        }
    });
}

/// At start: an order from before still holds. Pauses what an
/// interruption left going and tells whoever wasn't told.
pub fn spawn(srv: Shared) {
    if up(&srv) {
        let s2 = srv.clone();
        tokio::task::spawn_blocking(move || tell_all(&s2));
        return;
    }
    if let Err(e) = srv.with_store(|s| pause_runs(&srv, s).map(|_| ())) {
        crate::report!("tools down: {e:#}");
    }
    after(&srv, true);
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/tools-down", get(get_view))
        .route("/v1/admin/tools-down", post(post_order).put(put_notice))
        .route("/v1/admin/tools-down/lift", post(post_lift))
}

/// Middleware: while tools are down, the tokens of integrations and bot
/// apps only read. 503, so a sender that tries again gets through later.
pub async fn tokens_only_read(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let writes = req.method() != Method::GET && req.method() != Method::HEAD;
    let theirs = crate::bearer(req.headers()).is_some_and(|t| {
        t.starts_with(crate::integrations::TOKEN_PREFIX)
            || t.starts_with(crate::apps::APP_TOKEN_PREFIX)
            || t.starts_with(crate::apps::INTERACTION_PREFIX)
    });
    // The MCP tools check for themselves; what a token does to itself is
    // its keeper's upkeep.
    let exempt = path == "/mcp"
        || path == "/v1/integration/rotate"
        || path.starts_with("/v1/integration/subscriptions");
    if writes && theirs && !exempt && !up(&srv) {
        return refusal();
    }
    next.run(req).await
}

pub(crate) fn refusal() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(axum::http::header::RETRY_AFTER, "300")],
        Json(json!({"error": TOOLS_DOWN_REFUSAL, "code": "tools_down"})),
    )
        .into_response()
}

#[derive(Deserialize)]
struct Notice {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct Lift {
    /// Whether the runs it paused go on by themselves.
    #[serde(default = "yes")]
    resume: bool,
}

fn yes() -> bool {
    true
}

/// Whether tools are down, and the notice.
async fn get_view(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| full(s, &a.account))).await?,
    ))
}

/// Calls tools down: pauses all agent and automated work on the server.
async fn post_order(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Notice>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| order(&s2, s, &a.account, b.message.as_deref())))
        .await?;
    after(&srv, true);
    Ok(Json(v))
}

/// Changes the notice while tools are down. An empty one is the standard one.
async fn put_notice(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Notice>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || {
        s2.with_store(|s| {
            reword(s, &a.account, b.message.as_deref().unwrap_or(""))?;
            full(s, &a.account)
        })
    })
    .await?;
    after(&srv, false);
    Ok(Json(v))
}

/// Lifts it. A person's to do: an admin key can't.
async fn post_lift(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Lift>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || {
        ensure!(
            a.device != "admin-key",
            "forbidden: a person lifts tools down, not an admin key"
        );
        s2.with_store(|s| {
            ensure!(
                !crate::integrations::is_via(s, &a.device)?,
                "forbidden: a person lifts tools down, not an integration"
            );
            lift(&s2, s, &a.account, b.resume)
        })
    })
    .await?;
    after(&srv, false);
    let s3 = srv.clone();
    // Commands that waited for a bot app.
    tokio::task::spawn_blocking(move || crate::apps::pump_all(&s3));
    Ok(Json(v))
}
