// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Lending your AI (feature `ai.lend`): a member (the lender) offers the
//! AI on one of their nodes (a `blastfurnace worker` with Claude Code,
//! Codex, an ACP agent or a provider key signed in on their own machine)
//! to other people, user groups or the members of spaces, with limits.
//! Someone it's offered to (the borrower) asks for an agent run on it; the
//! run is an ordinary Forge Floor run, asked for by the borrower and placed
//! on the lender's node, so it is signed, reviewable and stoppable like any
//! other.
//!
//! The server only routes. It keeps the offers and requests, posts the
//! lender a card to approve or decline (in their direct messages with
//! @furnace, also a Bellows nudge), and answers the lender's worker when it
//! asks whether a run placed on it may start (`POST /v1/ai/check`). Keys,
//! sign-ins and the agent itself never leave the lender's machine; the
//! server never signs for a person: routes that change runs answer `sign`,
//! the ops for the caller's own device to sign (like Forge Floor's).
//!
//! Who may borrow: someone the offer names in `to.people` (people, and
//! also guests or agents, but only when named); or, through `to.groups`
//! or `to.spaces`, people (not agent accounts) who hold `ai.borrow` in the
//! space the run is in (members and up by default; guests don't). Both
//! must be members of that space and the lender's node must be taking work
//! in it, so a run never lands in a space the lender can't see.

use crate::{auth, blocking, db, ApiResult, Server, Shared};
use anyhow::{anyhow, bail, ensure, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    new_id, now_ms, Card, CardAction, CardField, CommentKind, Op, PostType, RunState,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_ai_offers(
    id TEXT PRIMARY KEY,
    lender TEXT NOT NULL,
    node TEXT NOT NULL,
    runner TEXT NOT NULL,
    label TEXT NOT NULL,
    to_json TEXT NOT NULL,
    limits_json TEXT NOT NULL,
    approve TEXT NOT NULL,
    agent TEXT,
    expires_at INTEGER,
    exclusive INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_ai_offers_lender ON srv_ai_offers(lender);
CREATE TABLE IF NOT EXISTS srv_ai_borrow(
    id TEXT PRIMARY KEY,
    offer TEXT NOT NULL,
    lender TEXT NOT NULL,
    borrower TEXT NOT NULL,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT NOT NULL,
    run TEXT NOT NULL UNIQUE,
    agent TEXT NOT NULL,
    prompt TEXT NOT NULL,
    repo TEXT,
    branch TEXT,
    status TEXT NOT NULL,
    limits_json TEXT NOT NULL DEFAULT '{}',
    card_post TEXT,
    card_space TEXT,
    nudge TEXT,
    answered_by TEXT,
    answered_at INTEGER,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    outcome TEXT,
    cost_micros INTEGER NOT NULL DEFAULT 0,
    tokens_in INTEGER NOT NULL DEFAULT 0,
    tokens_out INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_ai_borrow_offer ON srv_ai_borrow(offer, created_at);
CREATE INDEX IF NOT EXISTS srv_ai_borrow_borrower ON srv_ai_borrow(borrower, created_at);
"#;

const DAY: i64 = 86_400_000;
/// Run states that hold a place on the lender's AI.
const ACTIVE: &str = "('queued', 'running', 'paused')";

/// What an offer allows. Left out: 10 runs a day, one at a time, 30
/// minutes each, no spend cap, any space and repository.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_per_day: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_minutes: Option<i64>,
    /// US dollars a day, counted from what the lender's runner reports
    /// (`ai_borrow_done {cost_usd}`); runners that can't measure report
    /// nothing, and then only the other limits apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_cap_usd: Option<f64>,
    /// Only runs in these spaces (ids); empty: any space both share.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<String>,
    /// Only runs naming one of these repositories (`owner/name` or a
    /// URL); empty: any, or none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// What an ACP agent's tool requests on a borrowed run get:
    /// `ask_lender` (the default: the lender answers, never the borrower),
    /// `read_only` (only read-only kinds) or `allow_edits` (also file
    /// edits inside the run's folder; commands never).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
}

impl Limits {
    fn check(&self) -> Result<()> {
        let range = |v: Option<i64>, lo: i64, hi: i64, what: &str| -> Result<()> {
            if let Some(v) = v {
                ensure!(
                    (lo..=hi).contains(&v),
                    "invalid: {what} is {lo} to {hi}, not {v}"
                );
            }
            Ok(())
        };
        range(self.runs_per_day, 1, 1000, "runs_per_day")?;
        range(self.max_concurrent, 1, 20, "max_concurrent")?;
        range(self.max_minutes, 1, 1440, "max_minutes")?;
        if let Some(c) = self.spend_cap_usd {
            ensure!(
                c.is_finite() && c >= 0.0,
                "invalid: spend_cap_usd is a sum of dollars"
            );
        }
        if let Some(p) = &self.tools {
            ensure!(
                matches!(p.as_str(), "ask_lender" | "read_only" | "allow_edits"),
                "invalid: tools is ask_lender, read_only or allow_edits, not {p}"
            );
        }
        ensure!(
            self.spaces.len() <= 100 && self.repos.len() <= 100,
            "invalid: at most 100 spaces and 100 repos"
        );
        Ok(())
    }
    fn runs_per_day(&self) -> i64 {
        self.runs_per_day.unwrap_or(10)
    }
    fn max_concurrent(&self) -> i64 {
        self.max_concurrent.unwrap_or(1)
    }
    fn max_minutes(&self) -> i64 {
        self.max_minutes.unwrap_or(30)
    }
    fn tools(&self) -> &str {
        self.tools.as_deref().unwrap_or("ask_lender")
    }
    fn shown(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(json!({}));
        v["runs_per_day"] = json!(self.runs_per_day());
        v["max_concurrent"] = json!(self.max_concurrent());
        v["max_minutes"] = json!(self.max_minutes());
        v["tools"] = json!(self.tools());
        v
    }
}

/// Who an offer is for: account ids, user group handles, space ids.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct To {
    #[serde(default)]
    pub people: Vec<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub spaces: Vec<String>,
}

#[derive(Debug, Clone)]
struct Offer {
    id: String,
    lender: String,
    node: String,
    runner: String,
    label: String,
    to: To,
    limits: Limits,
    approve: String,
    agent: Option<String>,
    expires_at: Option<i64>,
    exclusive: bool,
    status: String,
    created_at: i64,
    updated_at: i64,
}

impl Offer {
    /// Active, or why not.
    fn live(&self, now: i64) -> Result<(), String> {
        match self.status.as_str() {
            "active" => {}
            "paused" => return Err("the lender paused this offer".into()),
            _ => return Err("the lender withdrew this offer".into()),
        }
        if self.expires_at.is_some_and(|e| e <= now) {
            return Err("this offer has expired".into());
        }
        Ok(())
    }
}

const OFFER_COLS: &str = "id, lender, node, runner, label, to_json, limits_json, approve, agent, expires_at, exclusive, status, created_at, updated_at";

fn offer_row(r: &rusqlite::Row) -> rusqlite::Result<Offer> {
    let to: String = r.get(5)?;
    let limits: String = r.get(6)?;
    Ok(Offer {
        id: r.get(0)?,
        lender: r.get(1)?,
        node: r.get(2)?,
        runner: r.get(3)?,
        label: r.get(4)?,
        to: serde_json::from_str(&to).unwrap_or_default(),
        limits: serde_json::from_str(&limits).unwrap_or_default(),
        approve: r.get(7)?,
        agent: r.get(8)?,
        expires_at: r.get(9)?,
        exclusive: r.get(10)?,
        status: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn offer(s: &Store, id: &str) -> Result<Option<Offer>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {OFFER_COLS} FROM srv_ai_offers WHERE id = ?1"),
            [id],
            offer_row,
        )
        .optional()?)
}

fn offers_where(s: &Store, clause: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Offer>> {
    let mut st = s.conn().prepare(&format!(
        "SELECT {OFFER_COLS} FROM srv_ai_offers WHERE {clause} ORDER BY created_at"
    ))?;
    let v = st.query_map(p, offer_row)?.collect::<Result<_, _>>()?;
    Ok(v)
}

fn person_json(s: &Store, id: &str) -> Value {
    match s.person(id) {
        Ok(p) => json!({"id": p.id, "handle": p.handle, "name": p.name, "agent": p.agent}),
        Err(_) => json!({"id": id}),
    }
}

fn handle(s: &Store, id: &str) -> String {
    s.person(id).map(|p| p.handle).unwrap_or_default()
}

fn space_name(s: &Store, space: &str) -> String {
    s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .unwrap_or_default()
}

fn node_name(s: &Store, node: &str) -> Option<String> {
    s.conn()
        .query_row(
            "SELECT name FROM nodes WHERE device = ?1 ORDER BY updated_at DESC LIMIT 1",
            [node],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

/// An account id from an id or @handle.
fn account_id(s: &Store, who: &str) -> Result<String> {
    let w = who.trim().trim_start_matches('@');
    let a = if w.starts_with("a_") {
        s.account(w)?
    } else {
        s.account_by_handle(w)?
    };
    a.map(|a| a.id)
        .ok_or_else(|| anyhow!("not found: no one called @{w}"))
}

fn is_agent(s: &Store, account: &str) -> bool {
    s.account(account).ok().flatten().is_some_and(|a| a.agent)
}

fn in_group(s: &Store, group: &str, account: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_usergroup_members m JOIN srv_usergroups g ON g.id = m.usergroup
                       WHERE g.handle = ?1 AND m.account = ?2)",
        params![group, account],
        |r| r.get(0),
    )?)
}

/// How `who` may use the offer in `space` (named, group or space), or
/// None. Agent accounts and guests only ever by name.
fn eligible(s: &Store, o: &Offer, who: &str, space: &str) -> Result<Option<&'static str>> {
    if who == o.lender || s.role(space, who)?.is_none() {
        return Ok(None);
    }
    if o.to.people.iter().any(|p| p == who) {
        return Ok(Some("named"));
    }
    if is_agent(s, who) {
        return Ok(None);
    }
    let how = if o.to.groups.iter().try_fold(false, |acc, g| {
        Ok::<_, anyhow::Error>(acc || in_group(s, g, who)?)
    })? {
        "group"
    } else if o.to.spaces.iter().try_fold(false, |acc, sp| {
        Ok::<_, anyhow::Error>(acc || s.role(sp, who)?.is_some())
    })? {
        "space"
    } else {
        return Ok(None);
    };
    Ok(crate::perms::can(s, who, space, "ai.borrow")?.then_some(how))
}

/// Spaces where the lender's node takes work, both are members, and the
/// offer's space limit allows.
fn usable_spaces(s: &Store, o: &Offer) -> Result<Vec<String>> {
    let mut st = s.conn().prepare(
        "SELECT n.space FROM nodes n JOIN members m ON m.space = n.space AND m.account = n.account
         WHERE n.device = ?1 AND n.account = ?2 AND n.accepting = 1 ORDER BY n.space",
    )?;
    let v: Vec<String> = st
        .query_map(params![o.node, o.lender], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(v.into_iter()
        .filter(|sp| o.limits.spaces.is_empty() || o.limits.spaces.contains(sp))
        .collect())
}

/// How busy an offer is now: (runs asked for in the last day, approved
/// runs still under way, dollars reported in the last day).
fn load(s: &Store, offer: &str, now: i64) -> Result<(i64, i64, f64)> {
    let today: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_ai_borrow WHERE offer = ?1 AND status IN ('pending', 'approved') AND created_at > ?2",
        params![offer, now - DAY],
        |r| r.get(0),
    )?;
    let active: i64 = s.conn().query_row(
        &format!(
            "SELECT count(*) FROM srv_ai_borrow b JOIN runs r ON r.id = b.run
             WHERE b.offer = ?1 AND b.status = 'approved' AND r.state IN {ACTIVE}"
        ),
        [offer],
        |r| r.get(0),
    )?;
    let micros: i64 = s.conn().query_row(
        "SELECT coalesce(sum(cost_micros), 0) FROM srv_ai_borrow WHERE offer = ?1 AND coalesce(finished_at, created_at) > ?2",
        params![offer, now - DAY],
        |r| r.get(0),
    )?;
    Ok((today, active, micros as f64 / 1e6))
}

fn offer_json(s: &Store, o: &Offer, mine: bool, viewer: &str) -> Result<Value> {
    let now = now_ms();
    let (today, active, spent) = load(s, &o.id, now)?;
    let mut v = json!({
        "id": o.id,
        "lender": person_json(s, &o.lender),
        "node": o.node,
        "node_name": node_name(s, &o.node),
        "runner": o.runner,
        "label": o.label,
        "limits": o.limits.shown(),
        "approve": o.approve,
        "agent": o.agent.as_deref().map(|a| person_json(s, a)),
        "expires_at": o.expires_at,
        "status": if o.status == "active" && o.live(now).is_err() { "expired" } else { o.status.as_str() },
        "created_at": o.created_at,
        "updated_at": o.updated_at,
        "usage": {"runs_today": today, "active": active, "spent_usd_today": spent},
    });
    let spaces = usable_spaces(s, o)?;
    if mine {
        v["to"] = json!({
            "people": o.to.people.iter().map(|p| person_json(s, p)).collect::<Vec<_>>(),
            "groups": o.to.groups,
            "spaces": o.to.spaces.iter().map(|sp| json!({"id": sp, "name": space_name(s, sp)})).collect::<Vec<_>>(),
        });
        v["exclusive"] = json!(o.exclusive);
        v["spaces"] = json!(spaces
            .iter()
            .map(|sp| json!({"id": sp, "name": space_name(s, sp)}))
            .collect::<Vec<_>>());
    } else {
        // What the borrower may use, not who else it's for.
        let mut usable = Vec::new();
        for sp in spaces {
            if eligible(s, o, viewer, &sp)?.is_some() {
                usable.push(json!({"id": sp, "name": space_name(s, &sp)}));
            }
        }
        v["spaces"] = json!(usable);
    }
    Ok(v)
}

// ---- Offers ----

#[derive(Debug, Default, Deserialize)]
pub struct OfferB {
    #[serde(default)]
    pub offer: Option<String>,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub to: Option<To>,
    #[serde(default)]
    pub limits: Option<Limits>,
    /// auto or ask.
    #[serde(default)]
    pub approve: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub exclusive: Option<bool>,
}

/// Make or change an offer of the caller's AI.
pub fn offer_set(s: &Store, lender: &str, device: &str, b: OfferB) -> Result<Value> {
    ensure!(
        !is_agent(s, lender),
        "forbidden: only a person can lend their AI"
    );
    let now = now_ms();
    let old = match &b.offer {
        Some(id) => {
            let o = offer(s, id)?
                .filter(|o| o.lender == lender)
                .ok_or_else(|| anyhow!("not found: no such offer of yours"))?;
            ensure!(
                o.status != "revoked",
                "invalid: that offer was withdrawn; make a new one"
            );
            Some(o)
        }
        None => None,
    };
    let node = match b.node.as_deref().map(str::trim) {
        Some("here") => device.to_string(),
        Some(n) if !n.is_empty() => n.to_string(),
        _ => old.as_ref().map(|o| o.node.clone()).ok_or_else(|| {
            anyhow!("invalid: say which node runs it (node: a device id or \"here\")")
        })?,
    };
    let runners: Option<String> = s
        .conn()
        .query_row(
            "SELECT runners FROM nodes WHERE device = ?1 AND account = ?2 ORDER BY updated_at DESC LIMIT 1",
            params![node, lender],
            |r| r.get(0),
        )
        .optional()?;
    let runners = runners.ok_or_else(|| {
        anyhow!("invalid: that isn't one of your nodes; start `blastfurnace worker` (or offer_node) on it first")
    })?;
    let runners: Vec<String> = serde_json::from_str(&runners).unwrap_or_default();
    let runner = match b.runner.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => {
            ensure!(r.len() <= 64, "invalid: runner is too long");
            r.to_string()
        }
        None => old
            .as_ref()
            .map(|o| o.runner.clone())
            .unwrap_or_else(|| blastfurnace_engine::runner_name(&runners)),
    };
    let label = match b.label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
        Some(l) => {
            ensure!(l.chars().count() <= 100, "invalid: label is too long");
            l.to_string()
        }
        None => old.as_ref().map(|o| o.label.clone()).unwrap_or_else(|| {
            format!(
                "@{}'s {}",
                handle(s, lender),
                node_name(s, &node).unwrap_or_else(|| "AI".into())
            )
        }),
    };
    let to = match b.to {
        Some(t) => {
            let mut out = To::default();
            for p in &t.people {
                let id = account_id(s, p)?;
                if id != lender && !out.people.contains(&id) {
                    out.people.push(id);
                }
            }
            for g in &t.groups {
                let g = g.trim().trim_start_matches('@').to_string();
                let found: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM srv_usergroups WHERE handle = ?1)",
                    [&g],
                    |r| r.get(0),
                )?;
                ensure!(found, "not found: no user group @{g}");
                if !out.groups.contains(&g) {
                    out.groups.push(g);
                }
            }
            for sp in &t.spaces {
                ensure!(
                    s.role(sp, lender)?.is_some(),
                    "not found: no such space of yours ({sp})"
                );
                if !out.spaces.contains(sp) {
                    out.spaces.push(sp.clone());
                }
            }
            ensure!(
                out.people.len() + out.groups.len() + out.spaces.len() <= 200,
                "invalid: at most 200 people, groups and spaces"
            );
            out
        }
        None => old.as_ref().map(|o| o.to.clone()).unwrap_or_default(),
    };
    let limits = match b.limits {
        Some(l) => l,
        None => old.as_ref().map(|o| o.limits.clone()).unwrap_or_default(),
    };
    limits.check()?;
    for sp in &limits.spaces {
        ensure!(
            s.role(sp, lender)?.is_some(),
            "not found: no such space of yours ({sp})"
        );
    }
    let approve = match b.approve.as_deref() {
        Some(a @ ("auto" | "ask")) => a.to_string(),
        Some(other) => bail!("invalid: approve is auto or ask, not {other}"),
        None => old
            .as_ref()
            .map(|o| o.approve.clone())
            .unwrap_or_else(|| "ask".into()),
    };
    let agent = match b.agent.as_deref().map(str::trim) {
        Some("") => None,
        Some(a) => Some(account_id(s, a)?),
        None => old.as_ref().and_then(|o| o.agent.clone()),
    };
    let expires_at = match b.expires_at {
        Some(0) => None,
        Some(e) => {
            ensure!(e > now, "invalid: expires_at is in the past");
            Some(e)
        }
        None => old.as_ref().and_then(|o| o.expires_at),
    };
    let exclusive = b
        .exclusive
        .unwrap_or_else(|| old.as_ref().is_none_or(|o| o.exclusive));
    let status = match b.paused {
        Some(true) => "paused",
        Some(false) => "active",
        None => old.as_ref().map_or("active", |o| {
            if o.status == "paused" {
                "paused"
            } else {
                "active"
            }
        }),
    };
    let id = old
        .as_ref()
        .map(|o| o.id.clone())
        .unwrap_or_else(|| new_id("lo"));
    s.conn().execute(
        "INSERT INTO srv_ai_offers(id, lender, node, runner, label, to_json, limits_json, approve, agent, expires_at, exclusive, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)
         ON CONFLICT(id) DO UPDATE SET node = excluded.node, runner = excluded.runner, label = excluded.label,
           to_json = excluded.to_json, limits_json = excluded.limits_json, approve = excluded.approve,
           agent = excluded.agent, expires_at = excluded.expires_at, exclusive = excluded.exclusive,
           status = excluded.status, updated_at = excluded.updated_at",
        params![
            id, lender, node, runner, label, serde_json::to_string(&to)?, serde_json::to_string(&limits)?,
            approve, agent, expires_at, exclusive, status, now
        ],
    )?;
    db::audit(
        s,
        lender,
        "ai_offer_set",
        &format!(
            "{id} node={node} runner={runner} approve={approve} status={status} people={} groups={} spaces={} limits={}",
            to.people.len(),
            to.groups.len(),
            to.spaces.len(),
            serde_json::to_string(&limits)?
        ),
    )?;
    let o = offer(s, &id)?.ok_or_else(|| anyhow!("offer vanished"))?;
    offer_json(s, &o, true, lender)
}

/// The caller's own offers, and the live ones they may use.
pub fn offers(s: &Store, viewer: &str) -> Result<Value> {
    let mine = offers_where(s, "lender = ?1 AND status != 'revoked'", &[&viewer])?;
    let others = offers_where(s, "lender != ?1 AND status = 'active'", &[&viewer])?;
    let now = now_ms();
    let mut available = Vec::new();
    for o in &others {
        if o.live(now).is_err() {
            continue;
        }
        let v = offer_json(s, o, false, viewer)?;
        if v["spaces"].as_array().is_some_and(|a| !a.is_empty()) {
            available.push(v);
        }
    }
    Ok(json!({
        "mine": mine.iter().map(|o| offer_json(s, o, true, viewer)).collect::<Result<Vec<_>>>()?,
        "available": available,
    }))
}

/// The ops that stop a run, for the lender (its node's owner) to sign.
fn stop_op(s: &Store, run: &str) -> Result<Option<Value>> {
    let Some(r) = s.run(run)? else {
        return Ok(None);
    };
    if !matches!(
        r.state.as_str(),
        "queued" | "running" | "paused" | "needs_approval"
    ) {
        return Ok(None);
    }
    let space: String = s
        .conn()
        .query_row("SELECT space FROM runs WHERE id = ?1", [run], |x| x.get(0))?;
    Ok(Some(json!({"space": space, "op": Op::RunSet {
        run: r.id.clone(),
        post: r.post.clone(),
        request_comment: None,
        agent: r.agent.id.clone(),
        state: RunState::Stopped,
        steps: serde_json::from_value(r.steps.clone()).unwrap_or_default(),
        summary: Some("Stopped: the lender withdrew their AI".into()),
        result_comment: None,
        node: None,
    }})))
}

/// Pause or withdraw an offer. Waiting requests are cancelled (withdraw)
/// or wait (pause); runs not started yet stop (withdraw) or wait (pause);
/// runs under way stop or finish, as `running` says (stop or finish).
pub fn offer_revoke(
    srv: &Server,
    s: &mut Store,
    lender: &str,
    id: &str,
    pause: bool,
    running: &str,
) -> Result<Value> {
    let o = offer(s, id)?
        .filter(|o| o.lender == lender)
        .ok_or_else(|| anyhow!("not found: no such offer of yours"))?;
    ensure!(
        matches!(running, "stop" | "finish"),
        "invalid: running is stop or finish, not {running}"
    );
    ensure!(o.status != "revoked", "invalid: already withdrawn");
    let status = if pause { "paused" } else { "revoked" };
    s.conn().execute(
        "UPDATE srv_ai_offers SET status = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, status, now_ms()],
    )?;
    let mut sign = Vec::new();
    let rows: Vec<(String, String, String, Option<i64>)> = {
        let mut st = s.conn().prepare(
            "SELECT id, run, status, started_at FROM srv_ai_borrow WHERE offer = ?1 AND status IN ('pending', 'approved')",
        )?;
        let v = st
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        v
    };
    let mut cancelled = 0;
    for (req, run, st, started) in rows {
        let stop = match (pause, st.as_str(), started.is_some()) {
            (true, _, true) => running == "stop",
            (true, _, false) => false,
            (false, "pending", _) => {
                s.conn().execute(
                    "UPDATE srv_ai_borrow SET status = 'cancelled', answered_at = ?2 WHERE id = ?1",
                    params![req, now_ms()],
                )?;
                close_card(srv, s, &req, "Withdrawn: the offer ended")?;
                notify_borrower(
                    srv,
                    s,
                    &req,
                    "withdrew the offer your request was waiting on",
                )?;
                cancelled += 1;
                true
            }
            (false, _, started) => !started || running == "stop",
        };
        if stop {
            sign.extend(stop_op(s, &run)?);
        }
    }
    db::audit(
        s,
        lender,
        if pause {
            "ai_offer_pause"
        } else {
            "ai_offer_revoke"
        },
        &format!("{id} running={running} stopping={}", sign.len()),
    )?;
    Ok(json!({"offer": id, "status": status, "cancelled": cancelled, "sign": sign}))
}

// ---- Borrowing ----

#[derive(Debug, Default, Deserialize)]
pub struct BorrowB {
    pub lender: String,
    #[serde(default)]
    pub offer: Option<String>,
    pub space: String,
    #[serde(default)]
    pub post: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

fn clip(t: &str, n: usize) -> String {
    let mut out: String = t.chars().take(n).collect();
    if t.chars().count() > n {
        out.push('…');
    }
    out
}

/// Ask for an agent run on a lender's AI. Answers the request and the ops
/// for the borrower to sign: a Request post (unless `post`), the asking
/// comment (with a card saying whose agent it is and on whose AI), and
/// the run, placed on the lender's node: queued when the offer approves
/// by itself, waiting for approval otherwise (and the lender gets a card).
pub fn borrow(srv: &Server, s: &mut Store, borrower: &str, b: BorrowB) -> Result<Value> {
    let now = now_ms();
    let lender = account_id(s, &b.lender)?;
    ensure!(
        lender != borrower,
        "invalid: that's your own AI; use agent_start"
    );
    let space = b.space.trim().to_string();
    ensure!(
        s.role(&space, borrower)?.is_some(),
        "not found: no such space"
    );
    let prompt = b.prompt.trim();
    ensure!(!prompt.is_empty(), "invalid: say what to do (prompt)");
    ensure!(prompt.len() <= 20_000, "invalid: the prompt is too long");
    let candidates = match &b.offer {
        Some(id) => vec![offer(s, id)?
            .filter(|o| o.lender == lender)
            .ok_or_else(|| anyhow!("not found: no such offer"))?],
        None => offers_where(s, "lender = ?1 AND status != 'revoked'", &[&lender])?,
    };
    // The first offer the borrower may use here, or the clearest refusal.
    let mut why: Option<String> = None;
    let mut picked = None;
    for o in candidates {
        if eligible(s, &o, borrower, &space)?.is_none() {
            continue;
        }
        if s.role(&space, &lender)?.is_none() {
            why = Some("the lender isn't in this space".into());
            continue;
        }
        if !usable_spaces(s, &o)?.contains(&space) {
            why = Some(
                if !o.limits.spaces.is_empty() && !o.limits.spaces.contains(&space) {
                    "the offer doesn't cover this space".into()
                } else {
                    "the lender's node isn't taking work in this space".into()
                },
            );
            continue;
        }
        if let Err(e) = o.live(now) {
            why = Some(e);
            continue;
        }
        picked = Some(o);
        break;
    }
    let o = picked.ok_or_else(|| match why {
        Some(w) => anyhow!("forbidden: {w}"),
        None => anyhow!(
            "forbidden: @{} hasn't lent you their AI",
            handle(s, &lender)
        ),
    })?;
    let repo = b.repo.as_deref().map(str::trim).filter(|r| !r.is_empty());
    let branch = b.branch.as_deref().map(str::trim).filter(|r| !r.is_empty());
    for (v, what) in [(repo, "repo"), (branch, "branch")] {
        if let Some(v) = v {
            ensure!(
                v.len() <= 300 && !v.chars().any(char::is_control),
                "invalid: bad {what}"
            );
        }
    }
    if !o.limits.repos.is_empty() {
        ensure!(
            repo.is_some_and(|r| o.limits.repos.iter().any(|x| x == r)),
            "forbidden: the offer only covers {}",
            o.limits.repos.join(", ")
        );
    }
    let (today, active, spent) = load(s, &o.id, now)?;
    ensure!(
        today < o.limits.runs_per_day(),
        "limit: you've reached this offer's {} runs a day; try tomorrow",
        o.limits.runs_per_day()
    );
    ensure!(
        active < o.limits.max_concurrent(),
        "limit: the lender's AI is busy ({} at a time); try again when a run finishes",
        o.limits.max_concurrent()
    );
    if let Some(cap) = o.limits.spend_cap_usd {
        ensure!(
            spent < cap,
            "limit: today's spend cap (${cap:.2}) is used up"
        );
    }
    let agent = match b.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => {
            let id = account_id(s, a)?;
            ensure!(
                id == lender || is_agent(s, &id),
                "invalid: @{} isn't an agent",
                handle(s, &id)
            );
            id
        }
        None => o
            .agent
            .clone()
            .filter(|a| s.role(&space, a).ok().flatten().is_some())
            .unwrap_or_else(|| lender.clone()),
    };
    ensure!(
        s.role(&space, &agent)?.is_some(),
        "invalid: @{} isn't in this space",
        handle(s, &agent)
    );
    let auto = o.approve == "auto";
    let (bh, lh) = (handle(s, borrower), handle(s, &lender));
    let mut ops = Vec::new();
    let post = match b.post.as_deref() {
        Some(p) => {
            let ok: Option<(String, bool)> = s
                .conn()
                .query_row("SELECT space, deleted FROM posts WHERE id = ?1", [p], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            ensure!(
                ok.is_some_and(|(sp, d)| sp == space && !d),
                "not found: no such post in this space"
            );
            p.to_string()
        }
        None => {
            let p = new_id("p");
            let title = match b.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => clip(t, 200),
                None => clip(prompt.lines().next().unwrap_or(prompt).trim(), 80),
            };
            ops.push(Op::PostCreate {
                post: p.clone(),
                title,
                body: prompt.to_string(),
                post_type: PostType::Request,
                no_bump: false,
                card: None,
            });
            p
        }
    };
    let attribution = format!("Agent of @{bh}, on @{lh}'s AI");
    let mut fields = vec![
        CardField {
            label: "Agent of".into(),
            value: format!("@{bh}"),
        },
        CardField {
            label: "On".into(),
            value: format!("@{lh}'s AI ({})", clip(&o.label, 80)),
        },
        CardField {
            label: "Runner".into(),
            value: o.runner.clone(),
        },
    ];
    if let Some(r) = repo {
        fields.push(CardField {
            label: "Repo".into(),
            value: r.to_string(),
        });
    }
    if let Some(br) = branch {
        fields.push(CardField {
            label: "Branch".into(),
            value: br.to_string(),
        });
    }
    let card = Card {
        kind: "ai_borrow".into(),
        title: attribution.clone(),
        fields,
        actions: vec![],
    };
    let mention = if agent != lender {
        format!("@{} ", handle(s, &agent))
    } else {
        String::new()
    };
    let mut body = format!("{mention}{prompt}");
    if let Some(r) = repo {
        body.push_str(&format!("\n\nRepo: {r}"));
        if let Some(br) = branch {
            body.push_str(&format!(" (branch {br})"));
        }
    }
    let comment = new_id("c");
    ops.push(Op::CommentCreate {
        comment: comment.clone(),
        post: post.clone(),
        parent: None,
        body,
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: Some(card),
    });
    let run = new_id("r");
    // A guest the lender names may borrow; guests start no other runs.
    s.lend_run(&run)?;
    ops.push(Op::RunSet {
        run: run.clone(),
        post: post.clone(),
        request_comment: Some(comment.clone()),
        agent: agent.clone(),
        state: if auto {
            RunState::Queued
        } else {
            RunState::NeedsApproval
        },
        steps: vec![],
        summary: Some(if auto {
            attribution.clone()
        } else {
            format!("{attribution}: waiting for @{lh} to approve")
        }),
        result_comment: None,
        node: Some(o.node.clone()),
    });
    let id = new_id("ab");
    let status = if auto { "approved" } else { "pending" };
    s.conn().execute(
        "INSERT INTO srv_ai_borrow(id, offer, lender, borrower, space, post, comment, run, agent, prompt, repo, branch, status, created_at, answered_at, answered_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            id, o.id, lender, borrower, space, post, comment, run, agent, prompt, repo, branch, status, now,
            auto.then_some(now), auto.then_some("auto")
        ],
    )?;
    db::audit(
        s,
        borrower,
        "ai_borrow_request",
        &format!(
            "{id} offer={} lender={lender} space={space} run={run} status={status}",
            o.id
        ),
    )?;
    if !auto {
        ask_lender(srv, s, &id, &o, borrower, &space, prompt, repo, branch)?;
    }
    Ok(json!({
        "request": id,
        "offer": o.id,
        "status": status,
        "lender": person_json(s, &lender),
        "node": o.node,
        "post": post,
        "comment": comment,
        "run": run,
        "attribution": attribution,
        "sign": ops.into_iter().map(|op| json!({"space": space, "op": op})).collect::<Vec<_>>(),
    }))
}

/// The lender's card (in their direct messages with @furnace) with
/// Approve and Decline, and a Bellows nudge.
#[allow(clippy::too_many_arguments)]
fn ask_lender(
    srv: &Server,
    s: &mut Store,
    req: &str,
    o: &Offer,
    borrower: &str,
    space: &str,
    prompt: &str,
    repo: Option<&str>,
    branch: Option<&str>,
) -> Result<()> {
    let bh = handle(s, borrower);
    let dm = srv.bot_dm(s, &o.lender)?;
    let ask = crate::guard::outbound(s, &clip(prompt, 400));
    let mut fields = vec![
        CardField {
            label: "From".into(),
            value: format!("@{bh}"),
        },
        CardField {
            label: "Space".into(),
            value: clip(&space_name(s, space), 200),
        },
        CardField {
            label: "Ask".into(),
            value: ask.clone(),
        },
        CardField {
            label: "On".into(),
            value: clip(&o.label, 200),
        },
        CardField {
            label: "Limit".into(),
            value: format!("{} minutes", o.limits.max_minutes()),
        },
    ];
    if let Some(r) = repo {
        fields.push(CardField {
            label: "Repo".into(),
            value: clip(r, 300),
        });
    }
    if let Some(br) = branch {
        fields.push(CardField {
            label: "Branch".into(),
            value: clip(br, 300),
        });
    }
    let card = Card {
        kind: "ai_borrow_request".into(),
        title: format!("@{bh} asks to run an agent on your AI"),
        fields,
        actions: vec![
            CardAction {
                id: "approve".into(),
                label: "Approve".into(),
                action: "ai_borrow_answer".into(),
                params: json!({"request": req, "approve": true}),
            },
            CardAction {
                id: "decline".into(),
                label: "Decline".into(),
                action: "ai_borrow_answer".into(),
                params: json!({"request": req, "approve": false}),
            },
        ],
    };
    let post = new_id("p");
    srv.wf_apply(
        s,
        &dm,
        Op::PostCreate {
            post: post.clone(),
            title: format!("@{bh} asks to use your AI"),
            body: ask,
            post_type: PostType::Request,
            no_bump: false,
            card: Some(card),
        },
    )?;
    let why = format!("@{bh} asks to run an agent on your AI ({})", o.label);
    let nudge = new_id("ng");
    s.conn().execute(
        "INSERT INTO srv_nudges(id, account, space, post, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, 2, 'thread', ?6)",
        params![nudge, o.lender, dm, post, why, now_ms()],
    )?;
    s.conn().execute(
        "UPDATE srv_ai_borrow SET card_post = ?2, card_space = ?3, nudge = ?4 WHERE id = ?1",
        params![req, post, dm, nudge],
    )?;
    if let Err(e) = crate::tuyeres::nudge(s, &o.lender, &nudge, &why, &dm, Some(&post), None, false)
    {
        crate::report!("tuyeres: {e:#}");
    }
    Ok(())
}

/// A note from @furnace in `account`'s direct messages, with a Bellows
/// nudge (and their messaging apps) pointing at it: `post` (in `space`) is
/// what it is about.
fn notify(
    srv: &Server,
    s: &mut Store,
    account: &str,
    why: &str,
    space: &str,
    post: &str,
) -> Result<()> {
    let dm = srv.bot_dm(s, account)?;
    let why = crate::guard::outbound(s, &clip(why, 190));
    let note = new_id("p");
    srv.wf_apply(
        s,
        &dm,
        Op::PostCreate {
            post: note.clone(),
            title: why.clone(),
            body: String::new(),
            post_type: PostType::Discussion,
            no_bump: false,
            card: Some(Card {
                kind: "ai_lend_notice".into(),
                title: why.clone(),
                fields: vec![
                    CardField {
                        label: "Space".into(),
                        value: clip(&space_name(s, space), 200),
                    },
                    CardField {
                        label: "Post".into(),
                        value: post.into(),
                    },
                ],
                actions: vec![],
            }),
        },
    )?;
    let nudge = new_id("ng");
    s.conn().execute(
        "INSERT INTO srv_nudges(id, account, space, post, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, 2, 'thread', ?6)",
        params![nudge, account, dm, note, why, now_ms()],
    )?;
    if let Err(e) = crate::tuyeres::nudge(s, account, &nudge, &why, &dm, Some(&note), None, false) {
        crate::report!("tuyeres: {e:#}");
    }
    Ok(())
}

/// After the host takes an event: a lender stopping a borrowed run that
/// was under way tells the borrower (a nudge).
pub fn after_event(srv: &Server, s: &mut Store, ev: &blastfurnace_proto::Signed) -> Result<()> {
    let Op::RunSet {
        run,
        state: RunState::Stopped,
        ..
    } = &ev.event.op
    else {
        return Ok(());
    };
    let row: Option<(String, String, String, String)> = s
        .conn()
        .query_row(
            "SELECT lender, borrower, space, post FROM srv_ai_borrow WHERE run = ?1 AND status = 'approved'",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((lender, borrower, space, post)) = row else {
        return Ok(());
    };
    if ev.event.author != lender {
        return Ok(());
    }
    let why = format!("@{} stopped your agent run on their AI", handle(s, &lender));
    notify(srv, s, &borrower, &why, &space, &post)
}

/// The lender's node asks the lender about an agent's tool request on a
/// borrowed run: a nudge (and a note in their messages) pointing at the
/// run's post, where the request's card is.
pub fn tool_ask(
    srv: &Server,
    s: &mut Store,
    account: &str,
    run: &str,
    tool: &str,
) -> Result<Value> {
    let row: Option<(String, String, String)> = s
        .conn()
        .query_row(
            "SELECT borrower, space, post FROM srv_ai_borrow WHERE run = ?1 AND lender = ?2",
            params![run, account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (borrower, space, post) =
        row.ok_or_else(|| anyhow!("not found: no borrowed run of yours"))?;
    let why = format!(
        "@{}'s agent on your AI asks to use a tool: {}",
        handle(s, &borrower),
        clip(tool, 120)
    );
    notify(srv, s, account, &why, &space, &post)?;
    Ok(json!({"run": run, "nudged": true}))
}

/// Replace the lender's card with one saying how it ended, without buttons.
fn close_card(srv: &Server, s: &mut Store, req: &str, outcome: &str) -> Result<()> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT card_post, card_space, nudge FROM srv_ai_borrow WHERE id = ?1",
            [req],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((Some(post), Some(space), nudge)) = row else {
        return Ok(());
    };
    if let Some(n) = nudge {
        s.conn()
            .execute("UPDATE srv_nudges SET done = 1 WHERE id = ?1", [n])?;
    }
    let old: Option<String> = s
        .conn()
        .query_row("SELECT card FROM posts WHERE id = ?1", [&post], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let Some(mut card) = old.and_then(|c| serde_json::from_str::<Card>(&c).ok()) else {
        return Ok(());
    };
    card.actions.clear();
    card.fields.push(CardField {
        label: "Answer".into(),
        value: outcome.into(),
    });
    card.fields.truncate(20);
    srv.wf_apply(
        s,
        &space,
        Op::PostEdit {
            post,
            title: None,
            body: None,
            card: Some(card),
        },
    )
}

/// Tells a request's borrower what the lender did: "@ken {what}".
fn notify_borrower(srv: &Server, s: &mut Store, req: &str, what: &str) -> Result<()> {
    let (lender, borrower, space, post): (String, String, String, String) = s.conn().query_row(
        "SELECT lender, borrower, space, post FROM srv_ai_borrow WHERE id = ?1",
        [req],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let why = format!("@{} {what}", handle(s, &lender));
    notify(srv, s, &borrower, &why, &space, &post)
}

#[derive(Debug, Default, Deserialize)]
pub struct AnswerB {
    pub approve: bool,
    /// This run only: `max_minutes`, `spend_cap_usd`.
    #[serde(default)]
    pub limits: Option<Limits>,
    /// A card press sends the card's post: it must be this request's card.
    #[serde(default)]
    pub post: Option<String>,
}

/// The lender approves or declines a waiting request. Answers the ops for
/// the lender to sign (as the node's owner): queue the run, or stop it.
pub fn answer(srv: &Server, s: &mut Store, lender: &str, req: &str, b: AnswerB) -> Result<Value> {
    let row: Option<(String, String, String, String, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT lender, borrower, run, status, card_post FROM srv_ai_borrow WHERE id = ?1",
            [req],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (owner, borrower, run, status, card_post) =
        row.ok_or_else(|| anyhow!("not found: no such request"))?;
    ensure!(
        owner == lender,
        "forbidden: only the lender can answer this request"
    );
    if let Some(p) = &b.post {
        ensure!(
            card_post.as_deref() == Some(p.as_str()),
            "forbidden: that card isn't this request's"
        );
    }
    ensure!(
        status == "pending",
        "invalid: this request was already answered ({status})"
    );
    let r = s.run(&run)?;
    let mut sign = Vec::new();
    if b.approve {
        let r = r.ok_or_else(|| {
            anyhow!("invalid: the borrower's run hasn't reached the server yet; try again shortly")
        })?;
        ensure!(
            r.requested_by.id == borrower,
            "invalid: that run isn't the borrower's"
        );
        ensure!(
            r.state == "needs_approval",
            "invalid: the run is {} now",
            r.state
        );
        if let Some(l) = &b.limits {
            l.check()?;
        }
        let space: String =
            s.conn()
                .query_row("SELECT space FROM runs WHERE id = ?1", [&run], |x| x.get(0))?;
        sign.push(json!({"space": space, "op": Op::RunSet {
            run: r.id.clone(),
            post: r.post.clone(),
            request_comment: None,
            agent: r.agent.id.clone(),
            state: RunState::Queued,
            steps: vec![],
            summary: Some(format!("Agent of @{}, on @{}'s AI", handle(s, &borrower), handle(s, lender))),
            result_comment: None,
            node: None,
        }}));
    } else if r.is_some() {
        sign.extend(stop_op(s, &run)?);
    }
    let new = if b.approve { "approved" } else { "declined" };
    s.conn().execute(
        "UPDATE srv_ai_borrow SET status = ?2, answered_by = ?3, answered_at = ?4, limits_json = ?5 WHERE id = ?1",
        params![req, new, lender, now_ms(), serde_json::to_string(&b.limits.unwrap_or_default())?],
    )?;
    close_card(srv, s, req, if b.approve { "Approved" } else { "Declined" })?;
    notify_borrower(
        srv,
        s,
        req,
        if b.approve {
            "approved your agent run on their AI"
        } else {
            "declined your agent run on their AI"
        },
    )?;
    db::audit(
        s,
        lender,
        if b.approve {
            "ai_borrow_approve"
        } else {
            "ai_borrow_decline"
        },
        &format!("{req} borrower={borrower} run={run}"),
    )?;
    Ok(json!({"request": req, "status": new, "run": run, "sign": sign}))
}

fn request_json(s: &Store, r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let (lender, borrower, space, run, agent): (String, String, String, String, String) =
        (r.get(2)?, r.get(3)?, r.get(4)?, r.get(7)?, r.get(8)?);
    let started: Option<i64> = r.get(18)?;
    let finished: Option<i64> = r.get(19)?;
    let run_row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT state, updated_at FROM runs WHERE id = ?1",
            [&run],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )
        .optional()?;
    let minutes = started.map(|st| {
        let end = finished
            .or_else(|| {
                run_row
                    .as_ref()
                    .filter(|(state, _)| !ACTIVE.contains(&format!("'{state}'")))
                    .map(|(_, at)| *at)
            })
            .unwrap_or_else(now_ms);
        ((end - st).max(0) as f64 / 60_000.0 * 10.0).round() / 10.0
    });
    let limits: String = r.get(13)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "offer": r.get::<_, String>(1)?,
        "lender": person_json(s, &lender),
        "borrower": person_json(s, &borrower),
        "space": space,
        "space_name": space_name(s, &space),
        "post": r.get::<_, String>(5)?,
        "comment": r.get::<_, String>(6)?,
        "run": run,
        "run_state": run_row.map(|x| x.0),
        "agent": person_json(s, &agent),
        "prompt": r.get::<_, String>(9)?,
        "repo": r.get::<_, Option<String>>(10)?,
        "branch": r.get::<_, Option<String>>(11)?,
        "status": r.get::<_, String>(12)?,
        "limits": serde_json::from_str::<Value>(&limits).unwrap_or(json!({})),
        "card_post": r.get::<_, Option<String>>(14)?,
        "answered_by": r.get::<_, Option<String>>(15)?,
        "answered_at": r.get::<_, Option<i64>>(16)?,
        "created_at": r.get::<_, i64>(17)?,
        "started_at": started,
        "finished_at": finished,
        "outcome": r.get::<_, Option<String>>(20)?,
        "minutes": minutes,
        "cost_usd": r.get::<_, i64>(21)? as f64 / 1e6,
        "attribution": format!("Agent of @{}, on @{}'s AI", handle(s, &borrower), handle(s, &lender)),
    }))
}

const REQ_COLS: &str = "id, offer, lender, borrower, space, post, comment, run, agent, prompt, repo, branch, status, limits_json, card_post, answered_by, answered_at, created_at, started_at, finished_at, outcome, cost_micros";

/// Requests to the caller's AI (incoming) and theirs to others' (outgoing).
pub fn requests(s: &Store, viewer: &str, dir: Option<&str>, status: Option<&str>) -> Result<Value> {
    let list = |col: &str| -> Result<Vec<Value>> {
        let mut st = s.conn().prepare(&format!(
            "SELECT {REQ_COLS} FROM srv_ai_borrow WHERE {col} = ?1 AND (?2 IS NULL OR status = ?2)
             ORDER BY created_at DESC LIMIT 200"
        ))?;
        let v = st
            .query_map(params![viewer, status], |r| request_json(s, r))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    };
    let mut out = json!({});
    if dir != Some("outgoing") {
        out["incoming"] = json!(list("lender")?);
    }
    if dir != Some("incoming") {
        out["outgoing"] = json!(list("borrower")?);
    }
    Ok(out)
}

/// The lender's worker asks whether a run placed on it may start. Runs
/// the lender asked for are theirs; a borrowed run starts only when its
/// request was approved and the offer is still live and has room. A run
/// someone else placed on a node lent with `exclusive` (the default) but
/// outside any offer is refused. Starting is recorded (usage, audit).
pub fn check(s: &Store, account: &str, device: &str, run: &str, sandbox: bool) -> Result<Value> {
    let r = s
        .run(run)?
        .ok_or_else(|| anyhow!("not found: no such run"))?;
    ensure!(
        r.node.as_deref() == Some(device),
        "forbidden: that run isn't placed on this device"
    );
    // Its commission is stopped: wait, whoever asked for the run.
    if r.held {
        return Ok(json!({"allowed": false, "borrowed": false, "wait": true,
                         "reason": "the run's commission is stopped"}));
    }
    // A run given a sandbox works only in one, never straight on the node.
    if !sandbox && crate::sandboxes::has_sandbox(s, run)? {
        return Ok(json!({"allowed": false, "borrowed": false, "wait": false,
                         "reason": "this run works in a sandbox, and this worker doesn't make them (start it with sandbox=docker)"}));
    }
    if r.requested_by.id == account {
        return Ok(json!({"allowed": true, "borrowed": false}));
    }
    let row: Option<(String, String, String, String, Option<i64>, String)> = s
        .conn()
        .query_row(
            "SELECT id, offer, borrower, status, started_at, limits_json FROM srv_ai_borrow WHERE run = ?1 AND lender = ?2",
            params![run, account],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?, x.get(5)?)),
        )
        .optional()?;
    let Some((req, offer_id, borrower, status, started, limits)) = row else {
        let lent: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM srv_ai_offers WHERE lender = ?1 AND node = ?2 AND exclusive = 1 AND status != 'revoked')",
            params![account, device],
            |x| x.get(0),
        )?;
        return Ok(if lent {
            json!({"allowed": false, "borrowed": false, "wait": false,
                   "reason": "this node is lent through offers; ask for it with ai_borrow_request"})
        } else {
            json!({"allowed": true, "borrowed": false})
        });
    };
    let o = offer(s, &offer_id)?.ok_or_else(|| anyhow!("not found: no such offer"))?;
    let lim: Limits = serde_json::from_str(&limits).unwrap_or_default();
    let max_minutes = lim
        .max_minutes
        .unwrap_or_else(|| o.limits.max_minutes())
        .min(o.limits.max_minutes());
    // The lender's edits on approving may only tighten the tool policy.
    let tools = match (o.limits.tools(), lim.tools.as_deref()) {
        ("allow_edits", Some(p @ ("ask_lender" | "read_only"))) => p,
        ("ask_lender", Some("read_only")) => "read_only",
        (p, _) => p,
    };
    let attribution = format!(
        "Agent of @{}, on @{}'s AI",
        handle(s, &borrower),
        handle(s, account)
    );
    let base = json!({"borrowed": true, "request": req, "offer": offer_id,
        "borrower": person_json(s, &borrower), "lender": person_json(s, account),
        "attribution": attribution, "max_minutes": max_minutes, "tools": tools});
    let deny = |wait: bool, reason: String| {
        let mut v = base.clone();
        v["allowed"] = json!(false);
        v["wait"] = json!(wait);
        v["reason"] = json!(reason);
        Ok(v)
    };
    if r.requested_by.id != borrower {
        return deny(false, "the run isn't the borrower's".into());
    }
    match status.as_str() {
        "approved" => {}
        "pending" => return deny(true, "waiting for the lender's approval".into()),
        other => return deny(false, format!("the request was {other}")),
    }
    if started.is_none() {
        let now = now_ms();
        if let Err(e) = o.live(now) {
            return deny(o.status == "paused", e);
        }
        let running: i64 = s.conn().query_row(
            &format!(
                "SELECT count(*) FROM srv_ai_borrow b JOIN runs r ON r.id = b.run
                 WHERE b.offer = ?1 AND b.id != ?2 AND b.started_at IS NOT NULL AND b.finished_at IS NULL
                   AND r.state IN {ACTIVE}"
            ),
            params![offer_id, req],
            |x| x.get(0),
        )?;
        if running >= o.limits.max_concurrent() {
            return deny(true, "the lender's AI is busy".into());
        }
        let (_, _, spent) = load(s, &offer_id, now)?;
        if o.limits.spend_cap_usd.is_some_and(|c| spent >= c) {
            return deny(true, "today's spend cap is used up".into());
        }
        s.conn().execute(
            "UPDATE srv_ai_borrow SET started_at = ?2 WHERE id = ?1",
            params![req, now],
        )?;
        db::audit(
            s,
            account,
            "ai_lend_use",
            &format!("{req} borrower={borrower} run={run}"),
        )?;
    }
    let mut v = base;
    v["allowed"] = json!(true);
    Ok(v)
}

#[derive(Debug, Default, Deserialize)]
pub struct DoneB {
    pub run: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub tokens_in: Option<i64>,
    #[serde(default)]
    pub tokens_out: Option<i64>,
    /// done, failed, stopped or timed_out.
    #[serde(default)]
    pub outcome: Option<String>,
}

/// The lender's worker reports a borrowed run finished, with what it cost
/// when its runner can tell.
pub fn done(s: &Store, account: &str, b: DoneB) -> Result<Value> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT id, borrower FROM srv_ai_borrow WHERE run = ?1 AND lender = ?2",
            params![b.run, account],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )
        .optional()?;
    let Some((req, borrower)) = row else {
        return Ok(json!({"borrowed": false}));
    };
    let cost = b.cost_usd.unwrap_or(0.0);
    ensure!(
        cost.is_finite() && (0.0..1e6).contains(&cost),
        "invalid: cost_usd"
    );
    let outcome = b
        .outcome
        .unwrap_or_else(|| if b.ok { "done" } else { "failed" }.into());
    ensure!(
        matches!(
            outcome.as_str(),
            "done" | "failed" | "stopped" | "timed_out"
        ),
        "invalid: outcome is done, failed, stopped or timed_out"
    );
    s.conn().execute(
        "UPDATE srv_ai_borrow SET finished_at = coalesce(finished_at, ?2), outcome = ?3,
           cost_micros = cost_micros + ?4, tokens_in = tokens_in + ?5, tokens_out = tokens_out + ?6 WHERE id = ?1",
        params![
            req,
            now_ms(),
            outcome,
            (cost * 1e6).round() as i64,
            b.tokens_in.unwrap_or(0).max(0),
            b.tokens_out.unwrap_or(0).max(0)
        ],
    )?;
    db::audit(
        s,
        account,
        "ai_lend_done",
        &format!(
            "{req} borrower={borrower} run={} outcome={outcome} cost_usd={cost:.4}",
            b.run
        ),
    )?;
    Ok(json!({"borrowed": true, "request": req, "outcome": outcome}))
}

/// Usage of lent AI: what others ran on the caller's (`lent`, per offer
/// and per borrower) and what the caller ran on others' (`borrowed`, per
/// lender). `with` narrows to one person.
pub fn usage(s: &Store, viewer: &str, side: Option<&str>, with: Option<&str>) -> Result<Value> {
    let with = match with {
        Some(w) if !w.trim().is_empty() => Some(account_id(s, w)?),
        _ => None,
    };
    let now = now_ms();
    let agg = |me_col: &str, other_col: &str| -> Result<Vec<Value>> {
        let mut st = s.conn().prepare(&format!(
            "SELECT {other_col}, offer,
                    sum(CASE WHEN created_at > ?3 AND status IN ('pending', 'approved') THEN 1 ELSE 0 END),
                    sum(CASE WHEN status = 'approved' THEN 1 ELSE 0 END),
                    sum(CASE WHEN status = 'pending' THEN 1 ELSE 0 END),
                    sum(CASE WHEN status = 'declined' THEN 1 ELSE 0 END),
                    coalesce(sum(CASE WHEN started_at IS NOT NULL THEN coalesce(finished_at, ?4) - started_at ELSE 0 END), 0),
                    coalesce(sum(cost_micros), 0), coalesce(sum(tokens_in), 0), coalesce(sum(tokens_out), 0)
             FROM srv_ai_borrow WHERE {me_col} = ?1 AND (?2 IS NULL OR {other_col} = ?2)
             GROUP BY {other_col}, offer ORDER BY {other_col}, offer"
        ))?;
        type Row = (String, String, i64, i64, i64, i64, i64, i64, i64, i64);
        let rows: Vec<Row> = st
            .query_map(params![viewer, with, now - DAY, now], |r| {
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
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .into_iter()
            .map(
                |(who, offer, today, approved, pending, declined, ms, micros, ti, to)| {
                    json!({
                        "person": person_json(s, &who),
                        "offer": offer,
                        "runs_today": today,
                        "approved": approved,
                        "pending": pending,
                        "declined": declined,
                        "minutes": ((ms.max(0) as f64) / 60_000.0 * 10.0).round() / 10.0,
                        "cost_usd": micros as f64 / 1e6,
                        "tokens_in": ti,
                        "tokens_out": to,
                    })
                },
            )
            .collect())
    };
    let mut out = json!({});
    if side != Some("borrower") {
        out["lent"] = json!(agg("lender", "borrower")?);
    }
    if side != Some("lender") {
        out["borrowed"] = json!(agg("borrower", "lender")?);
    }
    Ok(out)
}

// ---- HTTP ----

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/ai/offers", get(get_offers).post(post_offer))
        .route("/v1/ai/offers/{id}/revoke", post(post_revoke))
        .route("/v1/ai/borrow", get(get_requests).post(post_borrow))
        .route("/v1/ai/borrow/{id}/answer", post(post_answer))
        .route("/v1/ai/check", post(post_check))
        .route("/v1/ai/done", post(post_done))
        .route("/v1/ai/tool_ask", post(post_tool_ask))
        .route("/v1/ai/usage", get(get_usage))
}

async fn get_offers(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| offers(s, &a.account))).await?,
    ))
}

async fn post_offer(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<OfferB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| offer_set(s, &a.account, &a.device, b))).await?,
    ))
}

#[derive(Deserialize)]
struct RevokeB {
    #[serde(default)]
    pause: bool,
    #[serde(default)]
    running: Option<String>,
}

async fn post_revoke(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<RevokeB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            offer_revoke(
                &s2,
                s,
                &a.account,
                &id,
                b.pause,
                b.running.as_deref().unwrap_or("finish"),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn post_borrow(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<BorrowB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| borrow(&s2, s, &a.account, b))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct ReqQ {
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

async fn get_requests(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ReqQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| requests(s, &a.account, q.dir.as_deref(), q.status.as_deref()))
        })
        .await?,
    ))
}

async fn post_answer(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<AnswerB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| answer(&s2, s, &a.account, &id, b))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct CheckB {
    run: String,
    /// The worker makes sandboxes (feature `sandboxes`).
    #[serde(default)]
    sandbox: bool,
}

async fn post_check(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<CheckB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| check(s, &a.account, &a.device, &b.run, b.sandbox)))
            .await?,
    ))
}

async fn post_done(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<DoneB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| done(s, &a.account, b))).await?,
    ))
}

#[derive(Deserialize)]
struct ToolAskB {
    run: String,
    #[serde(default)]
    tool: Option<String>,
}

async fn post_tool_ask(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ToolAskB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            tool_ask(
                &s2,
                s,
                &a.account,
                &b.run,
                b.tool.as_deref().unwrap_or("a tool"),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct UsageQ {
    #[serde(default, rename = "as")]
    side: Option<String>,
    #[serde(default)]
    with: Option<String>,
}

async fn get_usage(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<UsageQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| usage(s, &a.account, q.side.as_deref(), q.with.as_deref()))
        })
        .await?,
    ))
}
