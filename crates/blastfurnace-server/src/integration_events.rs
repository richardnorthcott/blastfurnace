// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What happens in a space, told to another app (feature
//! `integrations.events`): the way out that goes with the REST writes, for
//! automation services such as n8n and Zapier.
//!
//! An integration token with the `events` scope either subscribes an
//! address (each event is POSTed there, signed like an app's webhook) or
//! asks for what is new since a cursor, for a receiver this server can't
//! reach. Both answer the same events.
//!
//! Safety: a token hears only of its own spaces, and only while its maker
//! is a full member of them; encrypted spaces never; what the token itself
//! wrote never (so an automation can't set itself off). The outbox keeps
//! pointers, not words: an event is written out when it is sent, so
//! something deleted before then is never sent. Addresses go through
//! [`crate::outbound`].

use crate::integrations::{get_row, usable, writer, Row, Writer};
use crate::{blocking, db, workflow, ApiError, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Op, PostState, TaskStatus};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_integration_subs(
    id TEXT PRIMARY KEY,
    integration TEXT NOT NULL,
    url TEXT NOT NULL,
    secret TEXT NOT NULL,
    events TEXT NOT NULL,
    space TEXT,
    created_at INTEGER NOT NULL,
    last_ok INTEGER,
    error TEXT,
    stopped_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_integration_subs_i ON srv_integration_subs(integration);
CREATE TABLE IF NOT EXISTS srv_integration_out(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sub TEXT NOT NULL,
    source TEXT NOT NULL,
    n INTEGER NOT NULL,
    type TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_integration_out_s ON srv_integration_out(sub, id);
"#;

/// The scope a token needs for all of this.
pub const SCOPE: &str = "events";

/// What a token can hear of.
pub const EVENTS: &[&str] = &[
    "comment",
    "form_submitted",
    "list_item",
    "post",
    "post_resolved",
    "reaction",
    "task",
    "task_done",
];

const MAX_SUBS: i64 = 50;
/// Events waiting for one address; past this the oldest go.
const MAX_WAITING: i64 = 1000;
/// Events one look at the log takes in.
const BATCH: i64 = 500;

/// An event in the log (`e`, its sequence number) or in the workflow queue
/// (`q`, its row), which carries what the log doesn't: form responses.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Source {
    Log(i64),
    Queue(i64),
}

impl Source {
    fn parts(self) -> (&'static str, i64) {
        match self {
            Source::Log(n) => ("e", n),
            Source::Queue(n) => ("q", n),
        }
    }

    fn of(source: &str, n: i64) -> Self {
        if source == "q" {
            Source::Queue(n)
        } else {
            Source::Log(n)
        }
    }
}

/// An event as found, before anything is read about it.
struct Found {
    source: Source,
    space: String,
    device: String,
    types: Vec<&'static str>,
}

// MARK: what happened

/// The log's event kinds that can make one of `types`.
fn log_kinds(types: &[String]) -> Vec<&'static str> {
    let has = |t: &str| types.iter().any(|x| x == t);
    let mut out = vec![];
    if has("post") {
        out.push("post_create");
    }
    if has("post_resolved") {
        out.push("post_set_state");
    }
    if has("comment") {
        out.push("comment_create");
    }
    if has("reaction") {
        out.push("react");
    }
    if has("task") || has("task_done") {
        out.push("task_set");
    }
    if has("list_item") {
        out.push("list_item_set");
    }
    out
}

/// The status a task had before event `seq`; `None` when `seq` made it.
fn status_before(s: &Store, space: &str, task: &str, seq: i64) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT coalesce(json_extract(json, '$.event.op.status'), 'todo') FROM events
             WHERE space = ?1 AND seq < ?2 AND kind = 'task_set'
               AND json_extract(json, '$.event.op.task') = ?3
             ORDER BY seq DESC LIMIT 1",
            params![space, seq, task],
            |r| r.get(0),
        )
        .optional()?)
}

/// Which types of event a logged op is, if any.
fn types_of(s: &Store, space: &str, seq: i64, op: &Op) -> Result<Vec<&'static str>> {
    Ok(match op {
        Op::PostCreate { .. } => vec!["post"],
        Op::PostSetState {
            state: PostState::Resolved,
            ..
        } => vec!["post_resolved"],
        Op::CommentCreate { .. } => vec!["comment"],
        Op::React { on: true, .. } => vec!["reaction"],
        Op::ListItemSet { removed: false, .. } => vec!["list_item"],
        Op::TaskSet { task, status, .. } => {
            let was = status_before(s, space, task, seq)?;
            let mut t = vec![];
            if was.is_none() {
                t.push("task");
            }
            if *status == TaskStatus::Done && was.as_deref() != Some("done") {
                t.push("task_done");
            }
            t
        }
        _ => vec![],
    })
}

/// Logged events after `from`, up to `to`, of the kinds given (all spaces
/// when `spaces` is empty), oldest first; `newest` turns that round. The
/// second answer is how far the look got.
fn look(
    s: &Store,
    range: (i64, i64),
    kinds: &[&str],
    spaces: &[String],
    newest: bool,
    limit: i64,
) -> Result<(Vec<Found>, i64)> {
    if kinds.is_empty() {
        return Ok((vec![], range.1));
    }
    let order = if newest { "DESC" } else { "ASC" };
    let mut q = s.conn().prepare(&format!(
        "SELECT seq, space, json FROM events
         WHERE seq > ?1 AND seq <= ?2 AND redacted = 0
           AND kind IN (SELECT value FROM json_each(?3))
           AND (?4 = '[]' OR space IN (SELECT value FROM json_each(?4)))
         ORDER BY seq {order} LIMIT ?5"
    ))?;
    let rows: Vec<(i64, String, String)> = q
        .query_map(
            params![
                range.0,
                range.1,
                json!(kinds).to_string(),
                json!(spaces).to_string(),
                limit
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<Result<_, _>>()?;
    let full = rows.len() as i64 == limit;
    let last = rows.last().map(|r| r.0);
    let mut out = vec![];
    for (seq, space, j) in rows {
        let v: Value = serde_json::from_str(&j).unwrap_or_default();
        let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
            continue;
        };
        let types = types_of(s, &space, seq, &op)?;
        if !types.is_empty() {
            out.push(Found {
                source: Source::Log(seq),
                space,
                device: v["event"]["device"].as_str().unwrap_or("").to_string(),
                types,
            });
        }
    }
    let reached = match last {
        Some(l) if full => l,
        _ => range.1,
    };
    Ok((out, reached))
}

/// Form responses queued after `from`, as [`look`].
fn look_queue(
    s: &Store,
    range: (i64, i64),
    spaces: &[String],
    newest: bool,
    limit: i64,
) -> Result<(Vec<Found>, i64)> {
    let order = if newest { "DESC" } else { "ASC" };
    let mut q = s.conn().prepare(&format!(
        "SELECT id, space FROM srv_workflow_queue
         WHERE id > ?1 AND id <= ?2 AND trigger = 'form_submitted'
           AND (?3 = '[]' OR space IN (SELECT value FROM json_each(?3)))
         ORDER BY id {order} LIMIT ?4"
    ))?;
    let rows: Vec<(i64, String)> = q
        .query_map(
            params![range.0, range.1, json!(spaces).to_string(), limit],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_, _>>()?;
    let reached = match rows.last() {
        Some(l) if rows.len() as i64 == limit => l.0,
        _ => range.1,
    };
    let out = rows
        .into_iter()
        .map(|(id, space)| Found {
            source: Source::Queue(id),
            space,
            device: String::new(),
            types: vec!["form_submitted"],
        })
        .collect();
    Ok((out, reached))
}

fn tops(s: &Store) -> Result<(i64, i64)> {
    let q: i64 = s.conn().query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'srv_workflow_queue'), 0)",
        [],
        |r| r.get(0),
    )?;
    Ok((s.last_seq()?, q))
}

fn live_post(s: &Store, post: &str) -> Result<Option<Value>> {
    let ok: bool = s.conn().query_row(
        "SELECT count(*) > 0 FROM posts WHERE id = ?1 AND deleted = 0",
        [post],
        |r| r.get(0),
    )?;
    if !ok {
        return Ok(None);
    }
    let mut p = workflow::post_ctx(s, post);
    let author = p["author_id"].as_str().unwrap_or("").to_string();
    p["author"] = workflow::person(s, &author);
    if let Some(o) = p.as_object_mut() {
        o.remove("author_id");
    }
    Ok(Some(p))
}

fn live_comment(s: &Store, id: &str) -> Result<Option<(String, Value)>> {
    Ok(s.conn()
        .query_row(
            "SELECT post, body, parent FROM comments WHERE id = ?1 AND deleted = 0",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    json!({"id": id, "body": r.get::<_, String>(1)?, "parent": r.get::<_, Option<String>>(2)?}),
                ))
            },
        )
        .optional()?)
}

/// The event written out as it is now, or `None` when it is gone (deleted
/// since) or its space can't be read here.
fn payload(s: &Store, source: Source, ty: &str) -> Result<Option<Value>> {
    let seq = match source {
        Source::Queue(id) => {
            let row: Option<(String, String)> = s
                .conn()
                .query_row(
                    "SELECT space, json FROM srv_workflow_queue WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((space, j)) = row else {
                return Ok(None);
            };
            if s.space_e2ee(&space)?.unwrap_or(false) {
                return Ok(None);
            }
            let mut v: Value = serde_json::from_str(&j)?;
            if let Some(p) = v["post"]["id"].as_str().map(str::to_string) {
                match live_post(s, &p)? {
                    Some(p) => v["post"] = p,
                    None => return Ok(None),
                }
            }
            v["id"] = json!(format!("form_{id}"));
            v["type"] = json!(ty);
            return Ok(Some(v));
        }
        Source::Log(seq) => seq,
    };
    let row: Option<(String, String, String, String)> = s
        .conn()
        .query_row(
            "SELECT id, space, author, json FROM events WHERE seq = ?1 AND redacted = 0",
            [seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, space, author, j)) = row else {
        return Ok(None);
    };
    if s.space_e2ee(&space)?.unwrap_or(false) {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(&j)?;
    let op: Op = serde_json::from_value(v["event"]["op"].clone())?;
    let mut out = json!({
        "id": id, "type": ty, "at": v["event"]["ts"],
        "space": {"id": space, "name": workflow::space_name(s, &space)},
        "author": workflow::person(s, &author),
    });
    let post = match &op {
        Op::PostCreate { post, .. } | Op::PostSetState { post, .. } => post.clone(),
        Op::CommentCreate { comment, .. } => {
            let Some((post, c)) = live_comment(s, comment)? else {
                return Ok(None);
            };
            out["comment"] = c;
            post
        }
        Op::React { target, emoji, .. } => {
            out["emoji"] = json!(emoji);
            if target.starts_with("p_") {
                target.clone()
            } else {
                let Some((post, c)) = live_comment(s, target)? else {
                    return Ok(None);
                };
                out["comment"] = c;
                post
            }
        }
        Op::TaskSet { task, post, .. } => {
            let t = s
                .conn()
                .query_row(
                    "SELECT title, status, owner, due, priority, labels FROM tasks WHERE id = ?1",
                    [task],
                    |r| {
                        let owner: Option<String> = r.get(2)?;
                        let labels: String = r.get(5)?;
                        Ok(json!({"id": task, "title": r.get::<_, String>(0)?, "status": r.get::<_, String>(1)?,
                            "owner": owner.map(|o| workflow::person(s, &o)), "due": r.get::<_, Option<i64>>(3)?,
                            "priority": r.get::<_, i64>(4)?,
                            "labels": serde_json::from_str::<Value>(&labels).unwrap_or(json!([]))}))
                    },
                )
                .optional()?;
            let Some(t) = t else { return Ok(None) };
            out["task"] = t;
            post.clone()
        }
        Op::ListItemSet {
            item, list, values, ..
        } => {
            let name: Option<String> = s
                .conn()
                .query_row("SELECT name FROM lists WHERE id = ?1", [list], |r| r.get(0))
                .optional()?;
            out["list"] = json!({"id": list, "name": name});
            out["item"] = json!({"id": item, "values": values});
            return Ok(Some(out));
        }
        _ => return Ok(None),
    };
    let Some(p) = live_post(s, &post)? else {
        return Ok(None);
    };
    out["post"] = p;
    Ok(Some(out))
}

/// The spaces of `r` its maker may still hear of: a full member, not a
/// guest, and not encrypted.
fn heard(s: &Store, r: &Row) -> Result<Vec<String>> {
    let mut out = vec![];
    for sp in &r.spaces {
        let member = s.role(sp, &r.account)?.is_some_and(|x| x != "guest");
        if member && !s.space_e2ee(sp)?.unwrap_or(false) {
            out.push(sp.clone());
        }
    }
    Ok(out)
}

// MARK: subscriptions

fn list_of(v: &Value) -> Result<Vec<String>> {
    let mut out: Vec<String> = match v {
        Value::String(t) => t.split(',').map(|x| x.trim().to_string()).collect(),
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().unwrap_or("").to_string())
            .collect(),
        _ => vec![],
    };
    out.retain(|e| !e.is_empty());
    out.sort();
    out.dedup();
    ensure!(
        !out.is_empty() && out.iter().all(|e| EVENTS.contains(&e.as_str())),
        "invalid: events are from {}",
        EVENTS.join(", ")
    );
    Ok(out)
}

/// The integration record behind a writer: integration tokens only.
fn row_of(s: &Store, w: &Writer) -> Result<Row> {
    w.need(SCOPE)?;
    get_row(s, &w.id)?.context("forbidden: only an integration token hears of events")
}

fn one_space(s: &Store, r: &Row, space: Option<&str>) -> Result<Vec<String>> {
    let all = heard(s, r)?;
    let Some(sp) = space.filter(|x| !x.is_empty()) else {
        return Ok(all);
    };
    ensure!(
        r.spaces.iter().any(|x| x == sp),
        "forbidden: this integration token isn't for that space"
    );
    crate::e2ee::refuse(s, sp, "telling another app what happens")?;
    ensure!(
        all.iter().any(|x| x == sp),
        "forbidden: the token's maker is no longer a member of that space"
    );
    Ok(vec![sp.to_string()])
}

fn subscribe(s: &Store, w: &Writer, b: &Value) -> Result<Value> {
    let r = row_of(s, w)?;
    let events = list_of(&b["events"])?;
    let url = b["url"].as_str().context("invalid: url is required")?;
    ensure!(url.len() <= 2000, "invalid: that url is too long");
    crate::apps::check_outbound_url(s, url)?;
    let space = b["space"].as_str().filter(|x| !x.is_empty());
    one_space(s, &r, space)?;
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_integration_subs WHERE integration = ?1",
        [&r.id],
        |x| x.get(0),
    )?;
    ensure!(
        n < MAX_SUBS,
        "slow down: a token has at most {MAX_SUBS} subscriptions; delete one first"
    );
    let id = new_id("is");
    let secret = db::random_token();
    s.conn().execute(
        "INSERT INTO srv_integration_subs(id, integration, url, secret, events, space, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            r.id,
            url,
            secret,
            json!(events).to_string(),
            space,
            now_ms()
        ],
    )?;
    db::audit(
        s,
        &r.account,
        "integration_subscribed",
        &format!(
            "{} {} {id} to {} for {}",
            r.id,
            r.name,
            host(url),
            events.join(",")
        ),
    )?;
    Ok(json!({"id": id, "secret": secret, "events": events, "space": space}))
}

/// Where an address is, without the part that would let someone else use it.
fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// A token's subscriptions as lists show them: hosts, never the whole
/// address or the secret.
pub(crate) fn of_token(s: &Store, integration: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare(
        "SELECT id, url, events, space, created_at, last_ok, error, stopped_at,
                (SELECT count(*) FROM srv_integration_out o WHERE o.sub = b.id)
         FROM srv_integration_subs b WHERE integration = ?1 ORDER BY created_at",
    )?;
    let v = q
        .query_map([integration], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "host": host(&r.get::<_, String>(1)?),
                "events": serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap_or(json!([])),
                "space": r.get::<_, Option<String>>(3)?, "created_at": r.get::<_, i64>(4)?,
                "last_ok": r.get::<_, Option<i64>>(5)?, "error": r.get::<_, Option<String>>(6)?,
                "stopped_at": r.get::<_, Option<i64>>(7)?, "waiting": r.get::<_, i64>(8)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// Forgets everything a token subscribed (when it is revoked).
pub(crate) fn forget(s: &Store, integration: &str) -> Result<()> {
    s.conn().execute(
        "DELETE FROM srv_integration_out WHERE sub IN (SELECT id FROM srv_integration_subs WHERE integration = ?1)",
        [integration],
    )?;
    s.conn().execute(
        "DELETE FROM srv_integration_subs WHERE integration = ?1",
        [integration],
    )?;
    Ok(())
}

fn unsubscribe(s: &Store, integration: &str, id: &str) -> Result<()> {
    let n = s.conn().execute(
        "DELETE FROM srv_integration_subs WHERE id = ?1 AND integration = ?2",
        [id, integration],
    )?;
    ensure!(n > 0, "not found: no such subscription");
    s.conn()
        .execute("DELETE FROM srv_integration_out WHERE sub = ?1", [id])?;
    Ok(())
}

// MARK: asking

/// `log.queue`, where a token that asks has got to.
fn cursor(t: &str) -> Result<(i64, i64)> {
    let (a, b) = t
        .split_once('.')
        .context("invalid: after is a next answered before")?;
    match (a.parse(), b.parse()) {
        (Ok(a), Ok(b)) if a >= 0 && b >= 0 => Ok((a, b)),
        _ => anyhow::bail!("invalid: after is a next answered before"),
    }
}

#[derive(Deserialize)]
struct AskQ {
    events: Option<String>,
    space: Option<String>,
    after: Option<String>,
    limit: Option<i64>,
}

/// What is new since `after`, oldest first; without it the last few, to
/// show what events look like and where to go on from.
fn ask(s: &Store, w: &Writer, q: &AskQ) -> Result<Value> {
    let r = row_of(s, w)?;
    let events = match q.events.as_deref().filter(|e| !e.is_empty()) {
        Some(e) => list_of(&json!(e))?,
        None => EVENTS.iter().map(|e| e.to_string()).collect(),
    };
    let spaces = one_space(s, &r, q.space.as_deref())?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let top = tops(s)?;
    let newest = q.after.is_none();
    let from = match &q.after {
        Some(a) => {
            let c = cursor(a)?;
            (c.0.min(top.0), c.1.min(top.1))
        }
        None => (0, 0),
    };
    if spaces.is_empty() {
        return Ok(json!({"events": [], "next": format!("{}.{}", top.0, top.1), "more": false}));
    }
    // The last few: look a little further back, as some may be gone.
    let take = if newest { limit * 3 } else { limit };
    let (mut found, mut a) = look(
        s,
        (from.0, top.0),
        &log_kinds(&events),
        &spaces,
        newest,
        take,
    )?;
    let mut b = top.1;
    if events.iter().any(|e| e == "form_submitted") {
        let (f, l) = look_queue(s, (from.1, top.1), &spaces, newest, take)?;
        found.extend(f);
        b = l;
    }
    if newest {
        (a, b) = top;
    }
    let mut out: Vec<Value> = vec![];
    for f in found {
        if f.device == r.device {
            continue;
        }
        for ty in f.types.iter().filter(|t| events.iter().any(|e| e == *t)) {
            if let Some(p) = payload(s, f.source, ty)? {
                out.push(p);
            }
        }
    }
    out.sort_by_key(|e| e["at"].as_i64().unwrap_or(0));
    if newest && out.len() > limit as usize {
        out.drain(..out.len() - limit as usize);
    }
    Ok(json!({"events": out, "next": format!("{a}.{b}"), "more": (a, b) != top}))
}

// MARK: telling

struct Sub {
    id: String,
    events: Vec<String>,
    spaces: Vec<String>,
    device: String,
}

/// Live subscriptions with the spaces each may hear of now.
fn live(s: &Store) -> Result<Vec<Sub>> {
    let mut q = s.conn().prepare(
        "SELECT id, integration, events, space FROM srv_integration_subs WHERE stopped_at IS NULL",
    )?;
    let rows: Vec<(String, String, String, Option<String>)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, integration, events, space) in rows {
        let Some(r) = get_row(s, &integration)? else {
            continue;
        };
        if !usable(s, &r)? {
            continue;
        }
        let mut spaces = heard(s, &r)?;
        if let Some(sp) = space {
            spaces.retain(|x| *x == sp);
        }
        out.push(Sub {
            id,
            events: serde_json::from_str(&events).unwrap_or_default(),
            spaces,
            device: r.device,
        });
    }
    Ok(out)
}

fn meta(s: &Store, key: &str) -> Result<Option<i64>> {
    Ok(s.meta_get(key)?.and_then(|v| v.parse().ok()))
}

/// Puts what happened since the last look in the outbox of whoever asked
/// to hear of it. Answers whether there is more to look at.
fn collect(s: &Store) -> Result<bool> {
    let top = tops(s)?;
    let subs = live(s)?;
    let from = (
        meta(s, "integration_events_seq")?.unwrap_or(top.0),
        meta(s, "integration_events_queue")?.unwrap_or(top.1),
    );
    let mut reached = top;
    if !subs.is_empty() && from != top {
        let mut events: Vec<String> = subs.iter().flat_map(|x| x.events.clone()).collect();
        events.sort();
        events.dedup();
        let (mut found, a) = look(s, (from.0, top.0), &log_kinds(&events), &[], false, BATCH)?;
        let (f, b) = look_queue(s, (from.1, top.1), &[], false, BATCH)?;
        found.extend(f);
        reached = (a, b);
        let now = now_ms();
        for f in &found {
            for sub in &subs {
                if f.device == sub.device || !sub.spaces.contains(&f.space) {
                    continue;
                }
                for ty in f
                    .types
                    .iter()
                    .filter(|t| sub.events.iter().any(|e| e == *t))
                {
                    let (source, n) = f.source.parts();
                    s.conn().execute(
                        "INSERT INTO srv_integration_out(sub, source, n, type, next_at)
                         VALUES (?1, ?2, ?3, ?4, coalesce((SELECT max(next_at) FROM srv_integration_out WHERE sub = ?1 AND attempts > 0), ?5))",
                        params![sub.id, source, n, ty, now],
                    )?;
                }
            }
        }
        for sub in &subs {
            s.conn().execute(
                "DELETE FROM srv_integration_out WHERE sub = ?1 AND id NOT IN
                   (SELECT id FROM srv_integration_out WHERE sub = ?1 ORDER BY id DESC LIMIT ?2)",
                params![sub.id, MAX_WAITING],
            )?;
        }
    }
    if reached != from || meta(s, "integration_events_seq")?.is_none() {
        s.meta_set("integration_events_seq", &reached.0.to_string())?;
        s.meta_set("integration_events_queue", &reached.1.to_string())?;
    }
    Ok(reached != top)
}

/// The next event due for a subscription, written out: `None` when
/// nothing is due. Entries that are gone, or no longer theirs to hear, are
/// dropped on the way.
#[allow(clippy::type_complexity)]
fn next_due(s: &Store, sub: &str) -> Result<Option<(i64, i64, String, String, Value)>> {
    loop {
        // Strictly the oldest: a failed one holds back those after it, so
        // events arrive in order.
        let row: Option<(i64, String, i64, String, i64, i64)> = s
            .conn()
            .query_row(
                "SELECT id, source, n, type, attempts, next_at FROM srv_integration_out WHERE sub = ?1 ORDER BY id LIMIT 1",
                [sub],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((id, source, n, ty, attempts, next_at)) = row else {
            return Ok(None);
        };
        if next_at > now_ms() {
            return Ok(None);
        }
        let Some(live) = live(s)?.into_iter().find(|x| x.id == sub) else {
            return Ok(None);
        };
        let body = payload(s, Source::of(&source, n), &ty)?.filter(|p| {
            p["space"]["id"]
                .as_str()
                .is_some_and(|x| live.spaces.iter().any(|y| y == x))
        });
        let Some(body) = body else {
            s.conn()
                .execute("DELETE FROM srv_integration_out WHERE id = ?1", [id])?;
            continue;
        };
        let (url, secret) = s.conn().query_row(
            "SELECT url, secret FROM srv_integration_subs WHERE id = ?1",
            [sub],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        return Ok(Some((id, attempts, url, secret, body)));
    }
}

/// Takes in how a delivery went; answers whether to go on with the next.
fn went(s: &Store, sub: &str, out: i64, attempts: i64, r: &Result<u16>) -> Result<bool> {
    let c = s.conn();
    if matches!(r, Ok(200..=299)) {
        c.execute("DELETE FROM srv_integration_out WHERE id = ?1", [out])?;
        c.execute(
            "UPDATE srv_integration_subs SET last_ok = ?2, error = NULL WHERE id = ?1",
            params![sub, now_ms()],
        )?;
        return Ok(true);
    }
    // Gone: how a receiver says it doesn't want any more.
    if matches!(r, Ok(410)) {
        c.execute("DELETE FROM srv_integration_out WHERE sub = ?1", [sub])?;
        c.execute("DELETE FROM srv_integration_subs WHERE id = ?1", [sub])?;
        return Ok(false);
    }
    let why = match r {
        Ok(status) => format!("it answered {status}"),
        // The address is a secret of the receiver's: leave it out.
        Err(e) => match e.downcast_ref::<reqwest::Error>() {
            Some(_) => "it couldn't be reached".to_string(),
            None => crate::forge::clip(&e.to_string(), 200),
        },
    };
    match crate::tuyeres::hand_on_wait(attempts + 1) {
        Some(wait) => {
            c.execute(
                "UPDATE srv_integration_out SET attempts = attempts + 1, next_at = ?2 WHERE id = ?1",
                params![out, now_ms() + wait],
            )?;
            c.execute(
                "UPDATE srv_integration_subs SET error = ?2 WHERE id = ?1",
                params![sub, why],
            )?;
        }
        None => {
            c.execute("DELETE FROM srv_integration_out WHERE sub = ?1", [sub])?;
            c.execute(
                "UPDATE srv_integration_subs SET error = ?2, stopped_at = ?3 WHERE id = ?1",
                params![sub, why, now_ms()],
            )?;
            crate::report!("integrations: stopped telling {sub}: {why}");
        }
    }
    Ok(false)
}

/// Sends what is due to one subscription, in order, for a few seconds.
async fn tell(srv: Shared, sub: String) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let (s2, id) = (srv.clone(), sub.clone());
        let due = tokio::task::spawn_blocking(move || {
            s2.with_store(|s| Ok((next_due(s, &id)?, crate::outbound::Lan::of(s))))
        })
        .await??;
        let (Some((out, attempts, url, secret, mut body)), lan) = due else {
            break;
        };
        body["subscription"] = json!(sub);
        let r = crate::apps::send_signed(&url, &secret, &body, &lan).await;
        let (s2, id) = (srv.clone(), sub.clone());
        let more =
            tokio::task::spawn_blocking(move || s2.with_store(|s| went(s, &id, out, attempts, &r)))
                .await??;
        if !more {
            break;
        }
    }
    Ok(())
}

async fn pass(srv: &Shared) -> Result<()> {
    // Automations elsewhere hear nothing while tools are down; what they
    // missed goes out afterwards, as after any time out of reach.
    if !crate::tools_down::up(srv) {
        return Ok(());
    }
    let s2 = srv.clone();
    let due: Vec<String> = tokio::task::spawn_blocking(move || {
        while s2.with_store(|s| collect(s))? {}
        s2.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT sub FROM srv_integration_out GROUP BY sub HAVING min(next_at) <= ?1",
            )?;
            let v = q
                .query_map([now_ms()], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })
    })
    .await??;
    // Each address on its own, so a slow one doesn't hold up the others.
    for group in due.chunks(16) {
        let mut set = tokio::task::JoinSet::new();
        for sub in group {
            set.spawn(tell(srv.clone(), sub.clone()));
        }
        while let Some(r) = set.join_next().await {
            if let Ok(Err(e)) = r {
                crate::report!("integrations: telling: {e:#}");
            }
        }
    }
    Ok(())
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.stir.subscribe();
        loop {
            if let Err(e) = pass(&srv).await {
                crate::report!("integrations: events: {e:#}");
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(15)) => {}
            }
        }
    });
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/integration/events", get(r_ask))
        .route(
            "/v1/integration/subscriptions",
            get(r_list).post(r_subscribe),
        )
        .route(
            "/v1/integration/subscriptions/{id}",
            get(r_one).delete(r_unsubscribe),
        )
}

/// Runs `f` with the token's writer, on a blocking thread.
async fn with<F>(srv: Shared, h: HeaderMap, f: F) -> ApiResult
where
    F: FnOnce(&Store, &Writer) -> Result<Value> + Send + 'static,
{
    let w = writer(&srv, &h).await?;
    if w.kind != "integration" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: only an integration token (bfit_…) hears of events".into(),
        ));
    }
    Ok(Json(blocking(move || srv.with_store(|s| f(s, &w))).await?))
}

/// `GET /v1/integration/events?events&space&after&limit`: what is new.
async fn r_ask(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<AskQ>) -> ApiResult {
    with(srv, h, move |s, w| ask(s, w, &q)).await
}

/// `GET /v1/integration/subscriptions`: this token's.
async fn r_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    with(srv, h, |s, w| {
        row_of(s, w)?;
        Ok(json!({"subscriptions": of_token(s, &w.id)?}))
    })
    .await
}

/// `POST /v1/integration/subscriptions {url, events, space?}`.
async fn r_subscribe(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    with(srv, h, move |s, w| subscribe(s, w, &b)).await
}

/// `GET /v1/integration/subscriptions/{id}`: whether it is still there.
async fn r_one(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    with(srv, h, move |s, w| {
        row_of(s, w)?;
        of_token(s, &w.id)?
            .into_iter()
            .find(|x| x["id"] == json!(id))
            .context("not found: no such subscription")
    })
    .await
}

/// `DELETE /v1/integration/subscriptions/{id}`.
async fn r_unsubscribe(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    with(srv, h, move |s, w| {
        row_of(s, w)?;
        unsubscribe(s, &w.id, &id)?;
        Ok(json!({"ok": true}))
    })
    .await
}
