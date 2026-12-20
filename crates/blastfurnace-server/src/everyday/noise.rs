// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reduce noise (feature `noise`): a person's own setting for how much
//! reaches them, the same on every device and off the app.
//!
//! - **Settings** (`GET`/`PUT /v1/noise`): a level (`all`, `less`,
//!   `essential`), for good or `until` a time, with `agents`, `bots`,
//!   `reactions` and `threads_i_follow_only`, and rules per source (an
//!   agent, bot, person or workflow). Kept per person, synced to devices in
//!   `GET /v1/personal` (meta `noise`, `noise_bots`), so Needs you and feed
//!   marks work offline. The rules are `blastfurnace_proto::noise`, the same
//!   on the server and every client.
//! - **Applied here** to push wake-ups ([`wakes`], from `hub`), deliveries
//!   to messaging apps and email ([`notifies`], from `tuyeres`), and the
//!   daily digest (`bellows`), which says what was folded or hidden.
//! - **Suggestions** (`GET /v1/noise/suggestions`): sources ranked by how
//!   much they post against how often you open or answer them. Only your
//!   own reads and replies are counted, and only you can ask for yours:
//!   no route takes another person, and nothing here reads anyone else's
//!   read marks.
//! - **Apply and undo** (`POST /v1/noise/apply`, `/v1/noise/undo`): a batch
//!   of mutes, digests, results-only and unfollows through the existing
//!   mechanisms (mutes, read state) or the rules, each reverted exactly.
//! - **Digest** (`GET /v1/noise/digest`): what you missed since a time,
//!   grouped.

use super::personal;
use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::{Noise, Store};
use blastfurnace_proto::noise::{
    Agents, Bots, Choice, Item, Level, Settings, Signal, Source, SourceAction, Verdict,
};
use blastfurnace_proto::{new_id, now_ms, Op, RunState, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_noise(
    account TEXT PRIMARY KEY,
    json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_noise_batches(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    items TEXT NOT NULL,
    undo TEXT NOT NULL,
    at INTEGER NOT NULL,
    undone_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_noise_batches_account ON srv_noise_batches(account, at);
CREATE TABLE IF NOT EXISTS srv_workflow_outputs(
    seq INTEGER PRIMARY KEY,
    workflow TEXT NOT NULL,
    space TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

const DAY: i64 = 86_400_000;
/// Rules per person, at most.
const MAX_RULES: usize = 500;
/// Items in one apply.
const MAX_ITEMS: usize = 100;

// MARK: settings

pub fn settings(s: &Store, account: &str) -> Result<Settings> {
    Ok(s.conn()
        .query_row(
            "SELECT json FROM srv_noise WHERE account = ?1",
            [account],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default())
}

fn save(s: &Store, account: &str, st: &Settings) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_noise(account, json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(account) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at",
        params![account, serde_json::to_string(st)?, now_ms()],
    )?;
    personal::bump(s, account)?;
    Ok(())
}

/// Accounts that are bots: @furnace and bot apps.
pub fn bots(s: &Store) -> Result<Vec<String>> {
    let mut out: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM accounts WHERE handle = 'furnace'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if let Ok(mut q) = s.conn().prepare("SELECT account FROM srv_apps") {
        let v: Vec<String> = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        out.extend(v);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The answer to `GET /v1/noise`, and `noise` in `GET /v1/personal`.
pub fn get_json(s: &Store, account: &str) -> Result<Value> {
    let st = settings(s, account)?;
    let now = now_ms();
    let mut v = serde_json::to_value(&st)?;
    v["level"] = json!(st.choice.level);
    v["effective"] = serde_json::to_value(st.effective(now))?;
    v["expired"] = json!(st.expired(now));
    v["bot_accounts"] = json!(bots(s)?);
    Ok(v)
}

fn opt_enum<T: serde::de::DeserializeOwned>(b: &Value, k: &str, what: &str) -> Result<Option<T>> {
    match b.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            serde_json::from_value(v.clone())
                .map_err(|_| anyhow::anyhow!("invalid: {k} is {what}"))?,
        )),
    }
}

/// `PUT /v1/noise`: change the level and its parts. Giving `level` resets
/// the parts not given to the level's defaults. `until` (ms) makes it last
/// until then, after which the choice before it is back; without `until`
/// it lasts until changed.
pub fn set(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let now = now_ms();
    let cur = settings(s, account)?;
    let before = cur.choice_at(now);
    let mut c = before.clone();
    if let Some(l) = opt_enum::<Level>(b, "level", "all, less or essential")? {
        c = Choice {
            level: l,
            ..Default::default()
        };
        c.threads_i_follow_only = before.threads_i_follow_only;
    }
    if b.get("agents").is_some() {
        c.agents = opt_enum::<Agents>(b, "agents", "all, results or failures")?;
    }
    if b.get("bots").is_some() {
        c.bots = opt_enum::<Bots>(b, "bots", "all, digest or off")?;
    }
    if let Some(v) = b.get("reactions") {
        c.reactions = if v.is_null() {
            None
        } else {
            Some(v.as_bool().context("invalid: reactions is true or false")?)
        };
    }
    if let Some(v) = b.get("threads_i_follow_only") {
        c.threads_i_follow_only = v
            .as_bool()
            .context("invalid: threads_i_follow_only is true or false")?;
    }
    let mut next = Settings {
        choice: c,
        rules: cur.rules.clone(),
        ..Default::default()
    };
    match b.get("until") {
        Some(Value::Number(n)) => {
            let u = n.as_i64().context("invalid: until is a time in ms")?;
            ensure!(u > now, "invalid: until is a time to come");
            next.until = Some(u);
            // A timed choice on top of a timed one goes back to the first's.
            next.previous = Some(if cur.until.is_some() && !cur.expired(now) {
                cur.previous.clone().unwrap_or_default()
            } else {
                before
            });
        }
        // Only a part changed: a timed level stays timed.
        None if b.get("level").is_none() && cur.until.is_some() && !cur.expired(now) => {
            next.until = cur.until;
            next.previous = cur.previous.clone();
        }
        None | Some(Value::Null) => {}
        _ => bail!("invalid: until is a time in ms"),
    }
    save(s, account, &next)?;
    get_json(s, account)
}

// MARK: classifying on the server

/// What the server needs to classify for one person, or `None` when their
/// settings change nothing (the common case: no work).
pub struct Ctx {
    pub account: String,
    pub handle: String,
    pub noise: Noise,
}

pub fn ctx(s: &Store, account: &str) -> Result<Option<Ctx>> {
    let st = settings(s, account)?;
    let now = now_ms();
    if st.is_quiet_free(now) {
        return Ok(None);
    }
    let handle: String = s
        .conn()
        .query_row(
            "SELECT handle FROM accounts WHERE id = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    Ok(Some(Ctx {
        account: account.into(),
        handle,
        noise: Noise::new(&st, now, bots(s)?.into_iter().collect()),
    }))
}

/// Whether the person follows the post: as they set it, or because they
/// wrote it or commented on it.
pub fn followed(s: &Store, account: &str, post: &str) -> Result<bool> {
    let set: Option<Option<bool>> = s
        .conn()
        .query_row(
            "SELECT followed FROM srv_readmarks WHERE account = ?1 AND post = ?2",
            params![account, post],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(Some(f)) = set {
        return Ok(f);
    }
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM posts WHERE id = ?2 AND author = ?1)
             OR EXISTS(SELECT 1 FROM comments WHERE post = ?2 AND author = ?1)",
        params![account, post],
        |r| r.get(0),
    )?)
}

impl Ctx {
    fn verdict(
        &self,
        s: &Store,
        signal: Signal,
        author: Option<&str>,
        workflow: Option<&str>,
        post: Option<&str>,
    ) -> Result<Verdict> {
        let followed = match post {
            Some(p) => followed(s, &self.account, p)?,
            None => true,
        };
        let source = author.map_or(Source::Person, |a| self.noise.source(s, a));
        Ok(self.noise.verdict(&Item {
            signal,
            source,
            author,
            workflow,
            followed,
        }))
    }
}

/// Whether something for `account` may go out (a push, an email, a message
/// on another app) under their noise settings.
pub fn notifies(
    s: &Store,
    account: &str,
    signal: Signal,
    author: Option<&str>,
    post: Option<&str>,
) -> Result<bool> {
    match ctx(s, account)? {
        None => Ok(true),
        Some(c) => Ok(c.verdict(s, signal, author, None, post)?.notifies()),
    }
}

fn card_breach(card: &Option<blastfurnace_proto::Card>) -> bool {
    card.as_ref().is_some_and(|c| {
        c.kind == "sla"
            && c.fields
                .iter()
                .any(|f| f.label == "State" && f.value == "breached")
    })
}

/// What one event is for the person, and the post it's in.
fn event_signal(s: &Store, c: &Ctx, op: &Op) -> Result<(Signal, Option<String>)> {
    let mentions_me = |source: &str| -> Result<bool> {
        Ok(s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM mentions WHERE source = ?1 AND handle = ?2)",
            params![source, c.handle],
            |r| r.get(0),
        )?)
    };
    let author_of = |table: &str, id: &str| -> Result<Option<String>> {
        Ok(s.conn()
            .query_row(
                &format!("SELECT author FROM {table} WHERE id = ?1"),
                [id],
                |r| r.get(0),
            )
            .optional()?)
    };
    Ok(match op {
        Op::React { target, .. } => {
            let post = crate::chat::target_of(s, target)?.map(|(_, p)| p);
            (Signal::Reaction, post)
        }
        Op::PostCreate { post, card, .. } => {
            let sig = if mentions_me(post)? {
                if card_breach(card) {
                    Signal::SlaBreach
                } else {
                    Signal::Mention
                }
            } else if card.as_ref().is_some_and(|k| k.kind == "digest") {
                Signal::BotDigest
            } else {
                Signal::Activity
            };
            (sig, Some(post.clone()))
        }
        Op::CommentCreate {
            comment,
            post,
            parent,
            comment_kind,
            card,
            ..
        } => {
            let me = Some(c.account.clone());
            let sig = if mentions_me(comment)? {
                if card_breach(card) {
                    Signal::SlaBreach
                } else {
                    Signal::Mention
                }
            } else if *comment_kind == blastfurnace_proto::CommentKind::RunResult {
                Signal::RunResult
            } else if parent
                .as_deref()
                .map(|p| author_of("comments", p))
                .transpose()?
                .flatten()
                == me
                || author_of("posts", post)? == me
            {
                Signal::Reply
            } else {
                Signal::Activity
            };
            (sig, Some(post.clone()))
        }
        Op::TaskSet { post, owner, .. } => {
            let sig = if owner.as_deref() == Some(c.account.as_str()) {
                Signal::Assigned
            } else {
                Signal::Activity
            };
            (sig, Some(post.clone()))
        }
        Op::RunSet {
            run, post, state, ..
        } => {
            let (by, pending): (Option<String>, bool) = s
                .conn()
                .query_row(
                    "SELECT requested_by, state = 'done' AND review IS NULL AND result_comment IS NOT NULL FROM runs WHERE id = ?1",
                    [run],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or((None, false));
            let mine = by.as_deref() == Some(c.account.as_str());
            let sig = match state {
                RunState::NeedsApproval if mine => Signal::Approval,
                RunState::Failed if mine => Signal::RunFailed,
                RunState::Done if mine && pending => Signal::Review,
                RunState::Done | RunState::Failed => Signal::RunResult,
                _ => Signal::AgentProgress,
            };
            (sig, Some(post.clone()))
        }
        Op::RunCheck { run, .. }
        | Op::RunArtifacts { run, .. }
        | Op::RunSandbox { run, .. } => {
            let post = s
                .conn()
                .query_row("SELECT post FROM runs WHERE id = ?1", [run], |r| r.get(0))
                .optional()?;
            (Signal::AgentProgress, post)
        }
        _ => (Signal::Activity, None),
    })
}

/// The workflow that wrote the event at `seq`, if one did.
fn workflow_at(s: &Store, seq: i64) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT workflow FROM srv_workflow_outputs WHERE seq = ?1",
            [seq],
            |r| r.get(0),
        )
        .optional()?)
}

/// One event, classified for the person.
fn classify_event(
    s: &Store,
    c: &Ctx,
    seq: i64,
    author: &str,
    json: &str,
) -> Result<(Verdict, Signal, Option<String>)> {
    let (signal, post) = match serde_json::from_str::<Signed>(json) {
        Ok(ev) => event_signal(s, c, &ev.event.op)?,
        Err(_) => (Signal::Activity, None),
    };
    let wf = workflow_at(s, seq)?;
    let v = c.verdict(s, signal, Some(author), wf.as_deref(), post.as_deref())?;
    // Muted spaces and posts stay muted too.
    let v = if v.notifies() && signal != Signal::Mention {
        let space: Option<String> = s
            .conn()
            .query_row("SELECT space FROM events WHERE seq = ?1", [seq], |r| {
                r.get(0)
            })
            .optional()?;
        match (space, &post) {
            (Some(sp), Some(p)) if personal::muted(s, &c.account, &sp, p)?.is_some() => {
                Verdict::Hide
            }
            _ => v,
        }
    } else {
        v
    };
    Ok((v, signal, post))
}

/// Whether anything after `after` should wake `account`'s devices. People
/// whose settings change nothing are woken as before.
pub fn wakes(s: &Store, account: &str, after: i64) -> Result<bool> {
    let Some(c) = ctx(s, account)? else {
        return Ok(true);
    };
    let rows: Vec<(i64, String, String)> = s
        .conn()
        .prepare(
            "SELECT e.seq, e.author, e.json FROM events e JOIN members m ON m.space = e.space AND m.account = ?1
             WHERE e.seq > ?2 AND e.author != ?1 ORDER BY e.seq LIMIT 500",
        )?
        .query_map(params![account, after], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (seq, author, json) in rows {
        if classify_event(s, &c, seq, &author, &json)?.0.notifies() {
            return Ok(true);
        }
    }
    Ok(false)
}

// MARK: digest

/// `GET /v1/noise/digest`: what was folded or hidden for you since `since`
/// (default: a day ago), past digests aside: counts by kind, and per space the posts with most.
pub fn digest(s: &Store, account: &str, since: Option<i64>) -> Result<Value> {
    let now = now_ms();
    let since = since.unwrap_or(now - DAY);
    // Classify even at level all, so mutes and rules show up.
    let st = settings(s, account)?;
    let handle: String = s
        .conn()
        .query_row(
            "SELECT handle FROM accounts WHERE id = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let c = Ctx {
        account: account.into(),
        handle,
        noise: Noise::new(&st, now, bots(s)?.into_iter().collect()),
    };
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, String, String, String, String)> = s
        .conn()
        .prepare(
            "SELECT e.seq, e.author, e.json, e.space, sp.name FROM events e
             JOIN members m ON m.space = e.space AND m.account = ?1
             JOIN spaces sp ON sp.id = e.space
             WHERE e.received >= ?2 AND e.author != ?1
               AND e.space NOT IN (SELECT space FROM srv_bot_dm WHERE account = ?1)
             ORDER BY e.seq LIMIT 5000",
        )?
        .query_map(params![account, since], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut groups: BTreeMap<&'static str, i64> = BTreeMap::new();
    // space -> (name, count, post -> count)
    let mut spaces: HashMap<String, (String, i64, HashMap<String, i64>)> = HashMap::new();
    let mut total = 0;
    for (seq, author, json, space, name) in rows {
        let (v, _, post) = classify_event(s, &c, seq, &author, &json)?;
        let kind = match v {
            Verdict::Show => continue,
            Verdict::Fold(f) => match f {
                blastfurnace_proto::noise::Fold::AgentProgress => "agent_progress",
                blastfurnace_proto::noise::Fold::Bot => "bot",
                blastfurnace_proto::noise::Fold::Reaction => "reaction",
            },
            Verdict::Hide => "hidden",
        };
        total += 1;
        *groups.entry(kind).or_default() += 1;
        let e = spaces
            .entry(space)
            .or_insert_with(|| (name, 0, HashMap::new()));
        e.1 += 1;
        if let Some(p) = post {
            *e.2.entry(p).or_default() += 1;
        }
    }
    let mut sp: Vec<Value> = spaces
        .into_iter()
        .map(|(id, (name, count, posts))| {
            let mut posts: Vec<(String, i64)> = posts.into_iter().collect();
            posts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let top: Vec<Value> = posts
                .into_iter()
                .take(3)
                .map(|(p, n)| {
                    let title: String = s
                        .conn()
                        .query_row("SELECT title FROM posts WHERE id = ?1", [&p], |r| r.get(0))
                        .optional()
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    json!({"post": p, "title": title, "count": n})
                })
                .collect();
            json!({"space": id, "name": name, "count": count, "top": top})
        })
        .collect();
    sp.sort_by(|a, b| {
        b["count"]
            .as_i64()
            .cmp(&a["count"].as_i64())
            .then(a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(k, n)| json!({"kind": k, "count": n}))
        .collect();
    Ok(json!({"since": since, "until": now, "total": total, "groups": groups, "spaces": sp}))
}

/// The digest as text for the daily Bellows digest; None when nothing was
/// folded or hidden, or the person reads everything.
pub fn digest_text(s: &Store, account: &str, since: i64) -> Result<Option<String>> {
    if settings(s, account)?.is_quiet_free(now_ms()) {
        return Ok(None);
    }
    let d = digest(s, account, Some(since))?;
    let total = d["total"].as_i64().unwrap_or(0);
    if total == 0 {
        return Ok(None);
    }
    let mut out = format!(
        "What you missed: {total} thing{} folded or hidden by Reduce noise",
        if total == 1 { "" } else { "s" }
    );
    let parts: Vec<String> = d["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| {
            let k = match g["kind"].as_str().unwrap_or("") {
                "agent_progress" => "agent progress",
                "bot" => "from bots",
                "reaction" => "reactions",
                _ => "hidden",
            };
            format!("{} {k}", g["count"])
        })
        .collect();
    out.push_str(&format!(" ({}).\n", parts.join(", ")));
    for sp in d["spaces"].as_array().into_iter().flatten().take(5) {
        out.push_str(&format!(
            "\n**{}** ({})\n",
            sp["name"].as_str().unwrap_or(""),
            sp["count"]
        ));
        for p in sp["top"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "- [{}](blastfurnace://post/{}) ({})\n",
                p["title"].as_str().unwrap_or(""),
                p["post"].as_str().unwrap_or(""),
                p["count"]
            ));
        }
    }
    Ok(Some(out))
}

// MARK: suggestions

struct Tally {
    target: String,
    kind: &'static str,
    name: String,
    volume: i64,
    opened: i64,
    replied: i64,
}

/// `GET /v1/noise/suggestions`: what to quiet, ranked. Only the caller's
/// own read marks (`srv_readmarks`) and writing are counted.
pub fn suggestions(s: &Store, account: &str, days: i64) -> Result<Value> {
    let days = days.clamp(1, 90);
    let now = now_ms();
    let from = now - days * DAY;
    let st = settings(s, account)?;
    let mut out: Vec<Tally> = Vec::new();
    // My reads in the window, by post.
    let opened: HashSet<String> = s
        .conn()
        .prepare(
            "SELECT post FROM srv_readmarks WHERE account = ?1 AND seen_seq > 0 AND seen_at >= ?2",
        )?
        .query_map(params![account, from], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    // Everything others wrote in my spaces in the window: (post, space, author, is_post).
    let writes: Vec<(String, String, String)> = s
        .conn()
        .prepare(
            "SELECT p.id, p.space, p.author FROM posts p JOIN members m ON m.space = p.space AND m.account = ?1
             WHERE p.deleted = 0 AND p.created_at >= ?2 AND p.author != ?1
             UNION ALL
             SELECT c.post, p.space, c.author FROM comments c JOIN posts p ON p.id = c.post
             JOIN members m ON m.space = p.space AND m.account = ?1
             WHERE c.deleted = 0 AND c.created_at >= ?2 AND c.author != ?1",
        )?
        .query_map(params![account, from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    // My own writing in the window, by post.
    let mine: HashMap<String, i64> = {
        let rows: Vec<String> = s
            .conn()
            .prepare(
                "SELECT id FROM posts WHERE author = ?1 AND created_at >= ?2
                 UNION ALL SELECT post FROM comments WHERE author = ?1 AND created_at >= ?2 AND deleted = 0",
            )?
            .query_map(params![account, from], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut m = HashMap::new();
        for p in rows {
            *m.entry(p).or_default() += 1;
        }
        m
    };
    let noise = Noise::new(&st, now, bots(s)?.into_iter().collect());
    // Group by space and by author: volume, and the distinct posts.
    let mut by_space: HashMap<String, (i64, HashSet<String>)> = HashMap::new();
    let mut by_author: HashMap<String, (i64, HashSet<String>)> = HashMap::new();
    let mut by_post: HashMap<String, i64> = HashMap::new();
    for (post, space, author) in &writes {
        let e = by_space.entry(space.clone()).or_default();
        e.0 += 1;
        e.1.insert(post.clone());
        let e = by_author.entry(author.clone()).or_default();
        e.0 += 1;
        e.1.insert(post.clone());
        *by_post.entry(post.clone()).or_default() += 1;
    }
    let tally = |posts: &HashSet<String>| -> (i64, i64) {
        let o = posts.iter().filter(|p| opened.contains(*p)).count() as i64;
        let r: i64 = posts
            .iter()
            .map(|p| mine.get(p).copied().unwrap_or(0))
            .sum();
        (o, r)
    };
    let mutes = personal::mutes(s, account)?;
    let muted: HashSet<String> = mutes
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["target"].as_str().map(str::to_string))
        .collect();
    for (space, (volume, posts)) in &by_space {
        if muted.contains(space) {
            continue;
        }
        let (o, r) = tally(posts);
        let name: String = s
            .conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |x| {
                x.get(0)
            })
            .unwrap_or_default();
        out.push(Tally {
            target: space.clone(),
            kind: "space",
            name,
            volume: *volume,
            opened: o,
            replied: r,
        });
    }
    for (author, (volume, posts)) in &by_author {
        if st.rules.contains_key(author) {
            continue;
        }
        let (o, r) = tally(posts);
        let kind = match noise.source(s, author) {
            Source::Bot => "bot",
            Source::Agent => "agent",
            Source::Person => "person",
        };
        let name: String = s
            .conn()
            .query_row("SELECT name FROM accounts WHERE id = ?1", [author], |x| {
                x.get(0)
            })
            .unwrap_or_default();
        out.push(Tally {
            target: author.clone(),
            kind,
            name,
            volume: *volume,
            opened: o,
            replied: r,
        });
    }
    // Threads you follow that run on without you.
    for (post, volume) in &by_post {
        if muted.contains(post) || !followed(s, account, post)? {
            continue;
        }
        let one: HashSet<String> = [post.clone()].into_iter().collect();
        let (o, r) = tally(&one);
        let name: String = s
            .conn()
            .query_row("SELECT title FROM posts WHERE id = ?1", [post], |x| {
                x.get(0)
            })
            .unwrap_or_default();
        out.push(Tally {
            target: post.clone(),
            kind: "post",
            name,
            volume: *volume,
            opened: o,
            replied: r,
        });
    }
    // Workflows writing in your spaces.
    let wf: Vec<(String, String, i64)> = s
        .conn()
        .prepare(
            "SELECT o.workflow, coalesce(w.name, ''), count(*) FROM srv_workflow_outputs o
             JOIN members m ON m.space = o.space AND m.account = ?1
             LEFT JOIN srv_workflows w ON w.id = o.workflow
             WHERE o.at >= ?2 GROUP BY o.workflow",
        )?
        .query_map(params![account, from], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    for (id, name, volume) in wf {
        if st.rules.contains_key(&id) {
            continue;
        }
        out.push(Tally {
            target: id,
            kind: "workflow",
            name,
            volume,
            opened: 0,
            replied: 0,
        });
    }
    let mut rows: Vec<Value> = out
        .into_iter()
        .filter(|t| t.volume >= 3)
        .filter_map(|t| {
            // How much of it you take up: opens, and replies counting double.
            let engaged = ((t.opened + 2 * t.replied) as f64 / t.volume as f64).min(1.0);
            let score = ((t.volume as f64) * (1.0 - engaged) * 100.0).round() / 100.0;
            if score <= 0.0 {
                return None;
            }
            let silent = t.opened == 0 && t.replied == 0;
            let suggest = match t.kind {
                "space" if silent => "mute",
                "space" => "digest",
                "post" => "unfollow",
                "agent" => "results_only",
                "bot" if silent => "mute",
                "bot" => "digest",
                "workflow" => "mute",
                _ => "digest",
            };
            let reason = format!(
                "{} post{} and comment{} in {days} day{}; you opened {} and replied {} time{}",
                t.volume,
                if t.volume == 1 { "" } else { "s" },
                if t.volume == 1 { "" } else { "s" },
                if days == 1 { "" } else { "s" },
                t.opened,
                t.replied,
                if t.replied == 1 { "" } else { "s" }
            );
            Some(
                json!({"target": t.target, "kind": t.kind, "name": t.name, "volume": t.volume,
                        "opened": t.opened, "replied": t.replied, "score": score,
                        "suggest": suggest, "reason": reason}),
            )
        })
        .collect();
    rows.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["score"].as_f64().unwrap_or(0.0))
            .then(b["volume"].as_i64().cmp(&a["volume"].as_i64()))
            .then(a["target"].as_str().cmp(&b["target"].as_str()))
    });
    rows.truncate(30);
    Ok(json!(rows))
}

// MARK: apply and undo

#[derive(Debug, Clone, Deserialize)]
pub struct ApplyItem {
    pub target: String,
    pub kind: String,
    pub action: String,
}

/// An account id, or a handle (with or without @).
fn account_of(s: &Store, t: &str) -> Result<Option<String>> {
    if s.conn()
        .prepare("SELECT 1 FROM accounts WHERE id = ?1")?
        .exists([t])?
    {
        return Ok(Some(t.to_string()));
    }
    Ok(s.account_by_handle(t.trim_start_matches('@'))?
        .map(|a| a.id))
}

fn mute_row(s: &Store, account: &str, target: &str) -> Result<Value> {
    Ok(s.conn()
        .query_row(
            "SELECT until, mentions FROM srv_mutes WHERE account = ?1 AND target = ?2",
            params![account, target],
            |r| Ok(json!({"until": r.get::<_, Option<i64>>(0)?, "mentions": r.get::<_, bool>(1)?})),
        )
        .optional()?
        .unwrap_or(Value::Null))
}

fn restore_mute(s: &Store, account: &str, target: &str, prior: &Value) -> Result<()> {
    if prior.is_null() {
        s.conn().execute(
            "DELETE FROM srv_mutes WHERE account = ?1 AND target = ?2",
            params![account, target],
        )?;
    } else {
        s.conn().execute(
            "UPDATE srv_mutes SET until = ?3, mentions = ?4 WHERE account = ?1 AND target = ?2",
            params![
                account,
                target,
                prior["until"].as_i64(),
                prior["mentions"].as_bool().unwrap_or(true)
            ],
        )?;
    }
    personal::bump(s, account)?;
    Ok(())
}

fn set_followed(s: &Store, account: &str, post: &str, on: bool) -> Result<()> {
    crate::readstate::put(
        s,
        account,
        &[crate::readstate::Mark {
            post: post.into(),
            followed: Some(crate::readstate::Stamped {
                value: on,
                at: now_ms(),
            }),
            ..Default::default()
        }],
    )?;
    Ok(())
}

/// `POST /v1/noise/apply`: apply suggestions (or any such items) in one
/// batch that `undo` reverts exactly.
pub fn apply(s: &Store, account: &str, items: &[ApplyItem]) -> Result<Value> {
    ensure!(!items.is_empty(), "invalid: give items");
    ensure!(
        items.len() <= MAX_ITEMS,
        "invalid: at most {MAX_ITEMS} items at once"
    );
    // All or nothing.
    s.conn().execute_batch("SAVEPOINT noise_apply")?;
    match apply_all(s, account, items) {
        Ok(v) => {
            s.conn().execute_batch("RELEASE noise_apply")?;
            Ok(v)
        }
        Err(e) => {
            s.conn()
                .execute_batch("ROLLBACK TO noise_apply; RELEASE noise_apply")?;
            Err(e)
        }
    }
}

fn apply_all(s: &Store, account: &str, items: &[ApplyItem]) -> Result<Value> {
    let mut undo: Vec<Value> = Vec::new();
    let mut applied: Vec<Value> = Vec::new();
    let mut st = settings(s, account)?;
    let mut rules_changed = false;
    for it in items {
        let t = it.target.trim();
        match (it.kind.as_str(), it.action.as_str()) {
            ("space" | "post", "mute" | "digest") => {
                // What the mute lands on: the space, or the post (of a comment).
                let is_space = s
                    .conn()
                    .prepare("SELECT 1 FROM spaces WHERE id = ?1")?
                    .exists([t])?;
                let target = if is_space {
                    t.to_string()
                } else {
                    crate::chat::target_of(s, t)?
                        .map(|(_, p)| p)
                        .unwrap_or_else(|| t.to_string())
                };
                let prior = mute_row(s, account, &target)?;
                personal::set_mute(
                    s,
                    account,
                    &personal::MuteReq {
                        target: t.into(),
                        on: true,
                        until: None,
                        mentions: Some(true),
                    },
                )?;
                undo.push(json!({"do": "mute", "target": target, "prior": prior}));
            }
            ("post", "unfollow") => {
                let (space, post) = crate::chat::target_of(s, t)?.context("not found: no such post")?;
                ensure!(s.role(&space, account)?.is_some(), "not found: no such post");
                let prior = followed(s, account, &post)?;
                set_followed(s, account, &post, false)?;
                undo.push(json!({"do": "follow", "target": post, "prior": prior}));
            }
            ("agent" | "bot" | "person", "mute" | "digest" | "results_only") => {
                let id = account_of(s, t)?.context("not found: no such account")?;
                ensure!(id != account, "invalid: that's you");
                ensure!(
                    it.action != "results_only" || it.kind == "agent",
                    "invalid: results_only is for agents"
                );
                let prior = st.rules.get(&id).copied();
                st.rules
                    .insert(id.clone(), SourceAction::parse(&it.action).context("invalid action")?);
                rules_changed = true;
                undo.push(json!({"do": "rule", "target": id, "prior": prior}));
            }
            ("workflow", "mute" | "digest") => {
                let space: Option<String> = s
                    .conn()
                    .query_row("SELECT space FROM srv_workflows WHERE id = ?1", [t], |r| r.get(0))
                    .optional()?;
                let ok = match space {
                    Some(sp) => s.role(&sp, account)?.is_some(),
                    None => false,
                };
                ensure!(ok, "not found: no such workflow");
                let prior = st.rules.get(t).copied();
                st.rules
                    .insert(t.into(), SourceAction::parse(&it.action).context("invalid action")?);
                rules_changed = true;
                undo.push(json!({"do": "rule", "target": t, "prior": prior}));
            }
            (k, a) => bail!(
                "invalid: {a} doesn't apply to a {k} (space, post: mute, digest; post: unfollow; agent: mute, digest, results_only; bot, person, workflow: mute, digest)"
            ),
        }
        applied.push(json!({"target": t, "kind": it.kind, "action": it.action}));
    }
    ensure!(
        st.rules.len() <= MAX_RULES,
        "invalid: at most {MAX_RULES} rules"
    );
    if rules_changed {
        save(s, account, &st)?;
    }
    let id = new_id("nb");
    s.conn().execute(
        "INSERT INTO srv_noise_batches(id, account, items, undo, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id,
            account,
            serde_json::to_string(&applied)?,
            serde_json::to_string(&undo)?,
            now_ms()
        ],
    )?;
    Ok(json!({"id": id, "applied": applied}))
}

/// `POST /v1/noise/undo {id}`: put back what a batch changed.
pub fn undo(s: &Store, account: &str, id: &str) -> Result<Value> {
    let row: Option<(String, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT undo, undone_at FROM srv_noise_batches WHERE id = ?1 AND account = ?2",
            params![id, account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (undo, undone) = row.context("not found: no such batch of yours")?;
    ensure!(undone.is_none(), "invalid: already undone");
    let list: Vec<Value> = serde_json::from_str(&undo)?;
    let mut st = settings(s, account)?;
    let mut rules_changed = false;
    // Last change first, so two changes to one target end where they began.
    for u in list.iter().rev() {
        let t = u["target"].as_str().unwrap_or("");
        match u["do"].as_str() {
            Some("mute") => restore_mute(s, account, t, &u["prior"])?,
            Some("follow") => set_followed(s, account, t, u["prior"].as_bool().unwrap_or(false))?,
            Some("rule") => {
                match serde_json::from_value::<Option<SourceAction>>(u["prior"].clone())? {
                    Some(a) => st.rules.insert(t.into(), a),
                    None => st.rules.remove(t),
                };
                rules_changed = true;
            }
            _ => {}
        }
    }
    if rules_changed {
        save(s, account, &st)?;
    }
    s.conn().execute(
        "UPDATE srv_noise_batches SET undone_at = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )?;
    Ok(json!({"id": id, "undone": list.len()}))
}

// MARK: workflows

thread_local! {
    static RUNNING: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Marks what the workflow writes while `f` runs, so its outputs can be
/// muted on their own.
pub fn as_workflow<T>(id: &str, f: impl FnOnce() -> T) -> T {
    RUNNING.with(|r| *r.borrow_mut() = Some(id.to_string()));
    let out = f();
    RUNNING.with(|r| *r.borrow_mut() = None);
    out
}

/// Called after @furnace applies an event: notes the workflow, if one runs.
pub fn note_output(s: &Store, seq: i64, space: &str) -> Result<()> {
    if let Some(w) = RUNNING.with(|r| r.borrow().clone()) {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_workflow_outputs(seq, workflow, space, at) VALUES (?1, ?2, ?3, ?4)",
            params![seq, w, space, now_ms()],
        )?;
    }
    Ok(())
}

// MARK: routes

#[derive(Deserialize)]
struct DaysQ {
    #[serde(default)]
    days: Option<i64>,
}

#[derive(Deserialize)]
struct SinceQ {
    #[serde(default)]
    since: Option<i64>,
}

#[derive(Deserialize)]
struct ApplyB {
    items: Vec<ApplyItem>,
}

#[derive(Deserialize)]
struct UndoB {
    id: String,
}

async fn noise_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| get_json(s, &a.account))).await?,
    ))
}

async fn noise_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set(s, &a.account, &b))).await?,
    ))
}

async fn suggestions_get(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<DaysQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| suggestions(s, &a.account, q.days.unwrap_or(14))))
            .await?,
    ))
}

async fn digest_get(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SinceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| digest(s, &a.account, q.since))).await?,
    ))
}

async fn apply_post(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<ApplyB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| apply(s, &a.account, &b.items))).await?,
    ))
}

async fn undo_post(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<UndoB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| undo(s, &a.account, &b.id))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/noise", get(noise_get).put(noise_put))
        .route("/v1/noise/suggestions", get(suggestions_get))
        .route("/v1/noise/digest", get(digest_get))
        .route("/v1/noise/apply", post(apply_post))
        .route("/v1/noise/undo", post(undo_post))
}
