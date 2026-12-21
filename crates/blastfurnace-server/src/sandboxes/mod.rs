// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sandboxes for agent runs (feature `sandboxes`): a machine of its own
//! for one run, in the cloud (Boat) or in a container on a node, deleted
//! at the end. See `docs/protocol/agents.md#sandboxes-sandboxes`.
//!
//! **Money.** A cloud sandbox's cost to its time limit is reserved before
//! anything starts, under the store's lock, so two starts at once can't
//! both slip under a provider's monthly limit. The sandbox is recorded
//! before the provider is asked to make it, and carries our id as a label,
//! so a restart finds it again ([`manager`]); one the provider has that we
//! don't know of is deleted. Each one is an ordinary spend line (kind
//! `sandbox`), estimated until the provider says what it cost.
//!
//! **Who.** Server admins connect providers, in person. Members start
//! sandboxes with `agent_start`; agents only where the provider allows it,
//! and then on behalf of the person whose run they work on. The rules for
//! the signed events (`run_sandbox`: only the node the run is placed on)
//! are in the engine.
//!
//! **What goes out.** To a cloud provider: the run's code (fetched by this
//! server with the forge token it already holds), the thread, approved
//! skills granted to the agent, and the AI key the agent needs. Never a
//! forge credential: the work comes back as files, and this server pushes
//! them to a new branch. Encrypted spaces don't use cloud sandboxes.

pub mod boat;
pub mod code;
pub mod manager;
#[cfg(debug_assertions)]
pub mod standin;

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_client::sandbox::container::local_sizes;
use blastfurnace_client::sandbox::{Provider, Size};
use blastfurnace_engine::Store;
use blastfurnace_proto::policy::Level;
use blastfurnace_proto::{new_id, now_ms};
use code::Repo;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_sandbox_providers(
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    key TEXT NOT NULL,
    base TEXT NOT NULL,
    spaces TEXT,
    usd_month INTEGER,
    minutes INTEGER NOT NULL,
    running INTEGER NOT NULL,
    agents INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    error TEXT,
    caps TEXT NOT NULL DEFAULT '{}',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS srv_sandbox_nodes(
    device TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    info TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_sandboxes(
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    local INTEGER NOT NULL,
    node TEXT NOT NULL,
    run TEXT NOT NULL,
    post TEXT NOT NULL,
    space TEXT NOT NULL,
    agent TEXT NOT NULL,
    started_by TEXT NOT NULL,
    asked_by TEXT,
    size TEXT NOT NULL,
    cpus REAL NOT NULL,
    memory_gb REAL NOT NULL,
    rate INTEGER,
    minutes INTEGER NOT NULL,
    offline INTEGER NOT NULL DEFAULT 0,
    skills TEXT NOT NULL DEFAULT '[]',
    repo TEXT,
    state TEXT NOT NULL,
    phase TEXT NOT NULL,
    remote TEXT,
    handle TEXT,
    delete_op TEXT,
    tries INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    ends_at INTEGER NOT NULL,
    ended_at INTEGER,
    cost INTEGER,
    estimated INTEGER NOT NULL DEFAULT 1,
    spend TEXT,
    error TEXT,
    still INTEGER NOT NULL DEFAULT 0,
    stop TEXT,
    work_left TEXT,
    comment TEXT,
    seen_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_sandboxes_run ON srv_sandboxes(run);
CREATE INDEX IF NOT EXISTS srv_sandboxes_phase ON srv_sandboxes(phase);
"#;

/// The shortest and default time limits, in minutes.
pub const MIN_MINUTES: i64 = 5;
pub const DEFAULT_MINUTES: i64 = 60;
/// The longest a run may have in a container on a node.
pub const LOCAL_MINUTES: i64 = 240;
/// How long a reservation waits for its run to arrive.
pub const RESERVE_MS: i64 = 120_000;
/// `ending_soon`: in its last minutes.
const SOON_MS: i64 = 5 * 60_000;
/// Phases of a sandbox that still holds (or may hold) a machine.
pub(crate) const LIVE: &str =
    "('reserved', 'creating', 'booting', 'working', 'collecting', 'deleting', 'claimed')";

// MARK: Rows

#[derive(Debug, Clone)]
pub(crate) struct Prov {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub key: String,
    pub base: String,
    pub spaces: Option<Vec<String>>,
    /// Millionths of a dollar.
    pub usd_month: Option<i64>,
    pub minutes: i64,
    pub running: i64,
    pub agents: bool,
    pub status: String,
    pub error: Option<String>,
    pub caps: Value,
    pub removed: bool,
    /// An admin let sandboxes here hold the server's AI key.
    pub ai_key: bool,
}

/// Why a run that needs the server's AI key is refused.
pub(crate) const NO_AI_KEY: &str = "This run needs the server's AI key inside the sandbox, where the agent can read it. A server admin allows that for this provider with allow_ai_key (sandbox_update); use a separate key with a spending limit";

const PROV_COLS: &str =
    "id, kind, name, key, base, spaces, usd_month, minutes, running, agents, status, error, caps, removed, ai_key";

fn prov_row(r: &rusqlite::Row) -> rusqlite::Result<Prov> {
    Ok(Prov {
        id: r.get(0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        key: r.get(3)?,
        base: r.get(4)?,
        spaces: r
            .get::<_, Option<String>>(5)?
            .and_then(|x| serde_json::from_str(&x).ok()),
        usd_month: r.get(6)?,
        minutes: r.get(7)?,
        running: r.get(8)?,
        agents: r.get(9)?,
        status: r.get(10)?,
        error: r.get(11)?,
        caps: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
        removed: r.get(13)?,
        ai_key: r.get(14)?,
    })
}

pub(crate) fn provs(s: &Store, removed: bool) -> Result<Vec<Prov>> {
    Ok(s.conn()
        .prepare(&format!(
            "SELECT {PROV_COLS} FROM srv_sandbox_providers WHERE removed = 0 OR ?1 ORDER BY created_at"
        ))?
        .query_map([removed], prov_row)?
        .collect::<Result<_, _>>()?)
}

pub(crate) fn prov(s: &Store, id: &str) -> Result<Option<Prov>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {PROV_COLS} FROM srv_sandbox_providers WHERE id = ?1"),
            [id],
            prov_row,
        )
        .optional()?)
}

impl Prov {
    /// The provider itself, to talk to.
    pub(crate) fn open(&self, s: &Store) -> Result<Box<dyn Provider>> {
        match self.kind.as_str() {
            "boat" => Ok(Box::new(boat::Boat::new(
                &self.base,
                &self.key,
                &instance(s)?,
                self.caps["inbound"] == true,
            )?)),
            // Another cloud provider goes here, beside Boat.
            k => bail!("unsupported: no provider called {k}"),
        }
    }

    pub(crate) fn sizes(&self) -> Vec<Size> {
        match self.kind.as_str() {
            "boat" => boat::sizes(),
            _ => vec![],
        }
    }

    fn reaches(&self, space: &str) -> bool {
        self.spaces
            .as_ref()
            .is_none_or(|l| l.iter().any(|x| x == space))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Sb {
    pub id: String,
    pub provider: String,
    pub kind: String,
    pub name: String,
    pub local: bool,
    pub node: String,
    pub run: String,
    pub post: String,
    pub space: String,
    pub agent: String,
    pub started_by: String,
    pub asked_by: Option<String>,
    pub size: String,
    pub cpus: f64,
    pub memory_gb: f64,
    pub rate: Option<i64>,
    pub minutes: i64,
    pub offline: bool,
    pub skills: Vec<String>,
    pub repo: Option<Repo>,
    pub state: String,
    pub phase: String,
    pub remote: Option<String>,
    pub handle: Option<String>,
    pub delete_op: Option<String>,
    pub tries: i64,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ends_at: i64,
    pub ended_at: Option<i64>,
    pub cost: Option<i64>,
    pub estimated: bool,
    pub spend: Option<String>,
    pub error: Option<String>,
    pub still: bool,
    pub stop: Option<String>,
    pub left: Option<blastfurnace_proto::RunLeft>,
    /// The result comment, once posted (kept for a retried collect).
    #[allow(dead_code)]
    pub comment: Option<String>,
}

const SB_COLS: &str = "id, provider, kind, name, local, node, run, post, space, agent, started_by, asked_by, size, cpus,
    memory_gb, rate, minutes, offline, skills, repo, state, phase, remote, handle, delete_op, tries, created_at,
    started_at, ends_at, ended_at, cost, estimated, spend, error, still, stop, work_left, comment";

fn sb_row(r: &rusqlite::Row) -> rusqlite::Result<Sb> {
    Ok(Sb {
        id: r.get(0)?,
        provider: r.get(1)?,
        kind: r.get(2)?,
        name: r.get(3)?,
        local: r.get(4)?,
        node: r.get(5)?,
        run: r.get(6)?,
        post: r.get(7)?,
        space: r.get(8)?,
        agent: r.get(9)?,
        started_by: r.get(10)?,
        asked_by: r.get(11)?,
        size: r.get(12)?,
        cpus: r.get(13)?,
        memory_gb: r.get(14)?,
        rate: r.get(15)?,
        minutes: r.get(16)?,
        offline: r.get(17)?,
        skills: serde_json::from_str(&r.get::<_, String>(18)?).unwrap_or_default(),
        repo: r
            .get::<_, Option<String>>(19)?
            .and_then(|x| serde_json::from_str(&x).ok()),
        state: r.get(20)?,
        phase: r.get(21)?,
        remote: r.get(22)?,
        handle: r.get(23)?,
        delete_op: r.get(24)?,
        tries: r.get(25)?,
        created_at: r.get(26)?,
        started_at: r.get(27)?,
        ends_at: r.get(28)?,
        ended_at: r.get(29)?,
        cost: r.get(30)?,
        estimated: r.get(31)?,
        spend: r.get(32)?,
        error: r.get(33)?,
        still: r.get(34)?,
        stop: r.get(35)?,
        left: r
            .get::<_, Option<String>>(36)?
            .and_then(|x| serde_json::from_str(&x).ok()),
        comment: r.get(37)?,
    })
}

pub(crate) fn sbs(s: &Store, filter: &str, p: impl rusqlite::Params) -> Result<Vec<Sb>> {
    Ok(s.conn()
        .prepare(&format!("SELECT {SB_COLS} FROM srv_sandboxes {filter}"))?
        .query_map(p, sb_row)?
        .collect::<Result<_, _>>()?)
}

pub(crate) fn sb(s: &Store, id: &str) -> Result<Option<Sb>> {
    Ok(sbs(s, "WHERE id = ?1", [id])?.pop())
}

/// The latest sandbox of a run.
pub(crate) fn of_run(s: &Store, run: &str) -> Result<Option<Sb>> {
    Ok(sbs(s, "WHERE run = ?1 ORDER BY created_at DESC LIMIT 1", [run])?.pop())
}

/// Whether a run was ever given a sandbox: then it works only in one.
pub fn has_sandbox(s: &Store, run: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_sandboxes WHERE run = ?1)",
        [run],
        |r| r.get(0),
    )?)
}

/// This server's name for itself on providers, kept forever.
pub fn instance(s: &Store) -> Result<String> {
    if let Some(i) = s.meta_get("sandbox_instance")? {
        return Ok(i);
    }
    let i = new_id("bfs");
    s.meta_set("sandbox_instance", &i)?;
    Ok(i)
}

pub(crate) fn usd(micros: i64) -> f64 {
    (micros as f64 / 1e4).round() / 100.0
}

fn micros(usd: f64) -> Result<i64> {
    ensure!(
        usd.is_finite() && (0.0..1e7).contains(&usd),
        "invalid: that amount doesn't look right"
    );
    Ok((usd * 1e6).round() as i64)
}

/// Cost from `from` to `to` at `rate` a hour.
pub(crate) fn cost_of(rate: i64, from: i64, to: i64) -> i64 {
    ((to - from).max(0) as i128 * rate as i128 / 3_600_000) as i64
}

/// The UTC month that holds `now`: [start, end).
pub(crate) fn month(now: i64) -> (i64, i64) {
    let (a, b) = crate::budgets::window("month", now, 0);
    (a, b.unwrap_or(i64::MAX))
}

/// What a provider's sandboxes cost, or will cost, inside [from, to):
/// finished ones at what they cost, live ones to the end of their time
/// (`reserve`) or to now. One whose deletion keeps failing counts an hour
/// past now, and more as time goes by.
pub(crate) fn committed(
    s: &Store,
    provider: &str,
    from: i64,
    to: i64,
    now: i64,
    reserve: bool,
    spaces: Option<&[String]>,
) -> Result<(i64, bool)> {
    let mut total = 0i64;
    let mut estimated = false;
    for x in sbs(
        s,
        "WHERE provider = ?1 AND rate IS NOT NULL AND (ended_at IS NULL OR ended_at >= ?2) AND created_at < ?3",
        params![provider, from, to],
    )? {
        if spaces.is_some_and(|l| !l.contains(&x.space)) {
            continue;
        }
        let rate = x.rate.unwrap_or(0);
        let start = x.started_at.unwrap_or(x.created_at);
        let (end, whole) = match x.ended_at {
            Some(e) => (e, x.cost.unwrap_or_else(|| cost_of(rate, start, e))),
            None if reserve => {
                let e = if x.still {
                    x.ends_at.max(now + 3_600_000)
                } else {
                    x.ends_at.max(now)
                };
                (e, cost_of(rate, start, e))
            }
            None => (now, cost_of(rate, start, now)),
        };
        if x.ended_at.is_none() && x.phase == "reserved" && !reserve {
            continue;
        }
        let a = start.max(from);
        let b = end.min(to);
        if b <= a && !(end <= start && start >= from && start < to) {
            continue;
        }
        let share = if end > start {
            whole as i128 * (b - a).max(0) as i128 / (end - start) as i128
        } else {
            whole as i128
        };
        total += share as i64;
        estimated |= x.estimated || x.ended_at.is_none();
    }
    Ok((total, estimated))
}

/// Sandboxes of a provider that hold, or may hold, a machine.
fn live_count(s: &Store, provider: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        &format!("SELECT count(*) FROM srv_sandboxes WHERE provider = ?1 AND (phase IN {LIVE} OR still = 1)"),
        [provider],
        |r| r.get(0),
    )?)
}

fn person(s: &Store, id: &str) -> Value {
    s.person(id)
        .map(|p| json!({"id": p.id, "handle": p.handle, "name": p.name}))
        .unwrap_or(json!({"id": id}))
}

fn is_agent(s: &Store, account: &str) -> Result<bool> {
    Ok(s.account(account)?.is_some_and(|a| a.agent))
}

fn space_admin(s: &Store, space: &str, who: &str) -> Result<bool> {
    Ok(matches!(
        s.role(space, who)?.as_deref(),
        Some("admin" | "owner")
    ))
}

// MARK: Providers

/// The command, its variables, and what the key is called.
pub(crate) type Harness = (String, Vec<(String, String)>, String);

/// The AI a cloud sandbox's agent works with.
pub(crate) fn harness(s: &Store) -> Result<Harness, String> {
    let cfg = crate::ai::get(s).map_err(|e| e.to_string())?;
    let key = s.meta_get("ai_key").ok().flatten().unwrap_or_default();
    let plain = cfg
        .model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b));
    let model = if !cfg.model.is_empty() && plain {
        format!(" --model {}", cfg.model)
    } else {
        String::new()
    };
    match cfg.provider.as_str() {
        _ if key.is_empty() || !cfg.endpoint.is_empty() => {}
        "anthropic" | "claude" => {
            return Ok((
                format!("claude -p --dangerously-skip-permissions{model}"),
                vec![("ANTHROPIC_API_KEY".into(), key)],
                "the server's Anthropic API key".into(),
            ))
        }
        "openai" => {
            return Ok((
                format!("codex exec --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check{model} -"),
                vec![("OPENAI_API_KEY".into(), key.clone()), ("CODEX_API_KEY".into(), key)],
                "the server's OpenAI API key".into(),
            ))
        }
        _ => {}
    }
    Err("An agent in a cloud sandbox uses the server's AI, set to an Anthropic or OpenAI API key; a server admin can set one".into())
}

/// One row of `sandbox_providers`.
fn prov_json(s: &Store, p: &Prov, viewer: &str, space: Option<&str>, now: i64) -> Result<Value> {
    let admin = db::is_admin(s, viewer)?;
    let mine: Option<Vec<String>> = if admin {
        None
    } else {
        Some(
            s.conn()
                .prepare("SELECT space FROM members WHERE account = ?1")?
                .query_map([viewer], |r| r.get(0))?
                .collect::<Result<_, _>>()?,
        )
    };
    let (ms, me) = month(now);
    let (used, estimated) = committed(s, &p.id, ms, me, now, false, mine.as_deref())?;
    let (all_used, _) = committed(s, &p.id, ms, me, now, false, None)?;
    let running: i64 = live_count(s, &p.id)?;
    let running_cost: i64 = sbs(
        s,
        &format!("WHERE provider = ?1 AND phase IN {LIVE} AND phase != 'reserved'"),
        [&p.id],
    )?
    .iter()
    .filter(|x| mine.as_ref().is_none_or(|l| l.contains(&x.space)))
    .map(|x| {
        cost_of(
            x.rate.unwrap_or(0),
            x.started_at.unwrap_or(x.created_at),
            now,
        )
    })
    .sum();
    let limit = if p.usd_month.is_some_and(|l| all_used >= l) {
        Some(json!({"kind": "usd_month", "resets_at": me}))
    } else if running >= p.running {
        Some(json!({"kind": "running"}))
    } else {
        None
    };
    let status = match (p.status.as_str(), &limit) {
        ("ready", Some(_)) => "limit_reached",
        (st, _) => st,
    };
    let mut reason = match status {
        "sign_in" => Some(
            "The provider's key no longer works; a server admin can give a new one".to_string(),
        ),
        "error" => Some(
            p.error
                .clone()
                .unwrap_or_else(|| "The provider can't be reached".into()),
        ),
        "limit_reached" if limit.as_ref().is_some_and(|l| l["kind"] == "running") => Some(format!(
            "{} sandboxes are running, the most there may be",
            p.running
        )),
        "limit_reached" => Some("This month's limit is used up".into()),
        _ => None,
    };
    let mut sends = vec![json!({"kind": "thread"}), json!({"kind": "skills"})];
    match harness(s) {
        Ok((_, _, name)) => sends.push(json!({"kind": "ai_key", "name": name})),
        Err(e) => {
            reason.get_or_insert(e);
        }
    }
    if let Some(sp) = space {
        if let Some((_, repo)) = code::connection(s, sp, None)? {
            sends.insert(0, json!({"kind": "code", "name": repo}));
        }
        if reason.is_none() {
            reason = cloud_refusal(s, p, sp, viewer)?;
        }
    } else if reason.is_none() && is_agent(s, viewer)? && !p.agents {
        reason = Some("Agents may not start sandboxes on this provider".into());
    }
    let mut warnings = vec![];
    if p.caps["inbound"] != true {
        warnings.push("Boat's plan or key doesn't let the server close sandboxes to the internet (inbound boat-only), so code in one could open a port");
    }
    warnings.push("Sandboxes reach the internet: an agent needs its AI and package registries");
    Ok(json!({
        "id": p.id, "provider": p.kind, "name": p.name, "paid": true, "local": false,
        "status": status, "error": p.error.as_ref().filter(|_| status == "error"),
        "can_start": reason.is_none(), "reason": reason, "limit": limit,
        "sends": sends, "allow_ai_key": p.ai_key,
        "sizes": p.sizes().iter().map(size_json).collect::<Vec<_>>(),
        "limits": {
            "usd_month": p.usd_month.map(usd), "minutes_per_run": p.minutes, "running": p.running,
            "agents_may_start": p.agents,
            "spaces": p.spaces,
        },
        "used": {
            "usd_month": usd(used), "usd_running": usd(running_cost), "running": running,
            "estimated": estimated, "month_start": ms,
        },
        "warnings": warnings,
    }))
}

fn size_json(z: &Size) -> Value {
    let mut v = json!({"id": z.id, "label": z.label, "cpus": z.cpus, "memory_gb": z.memory_gb});
    // The exact rate, not rounded to cents; left out when it isn't known.
    if let Some(m) = z.micros_per_hour {
        v["usd_per_hour"] = json!(m as f64 / 1e6);
    }
    v
}

/// Why a cloud sandbox can't be had in this space, by this caller.
fn cloud_refusal(s: &Store, p: &Prov, space: &str, viewer: &str) -> Result<Option<String>> {
    if s.space_e2ee(space)?.unwrap_or(false) {
        return Ok(Some("This space is end-to-end encrypted: sending its code or words to a cloud provider would break that. Use a sandbox on a node of your own".into()));
    }
    if let Err(e) = crate::guard::ai_allowed(s, space, false) {
        return Ok(Some(
            e.to_string().trim_start_matches("forbidden: ").to_string(),
        ));
    }
    if !p.reaches(space) {
        return Ok(Some("This provider isn't open to this space".into()));
    }
    if is_agent(s, viewer)? && !p.agents {
        return Ok(Some(
            "Agents may not start sandboxes on this provider".into(),
        ));
    }
    let bot = "a_furnace";
    if s.role(space, bot)?.is_none() {
        return Ok(Some(
            "Add @furnace to this space: the server runs cloud sandboxes as it".into(),
        ));
    }
    Ok(None)
}

/// Nodes in a space that offer containers: (device, name, account, info).
fn nodes(s: &Store, space: &str) -> Result<Vec<(String, String, String, Value)>> {
    let rows: Vec<(String, String, String, String)> = s
        .conn()
        .prepare(
            "SELECT n.device, n.name, n.account, x.info FROM nodes n JOIN srv_sandbox_nodes x ON x.device = n.device
             WHERE n.space = ?1 AND n.accepting = 1
               AND EXISTS (SELECT 1 FROM json_each(n.runners) j WHERE j.value LIKE 'sandbox:%')
             ORDER BY (SELECT count(*) FROM runs r WHERE r.node = n.device AND r.state IN ('queued', 'running', 'paused')),
                      n.updated_at DESC",
        )?
        .query_map([space], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(d, n, a, i)| (d, n, a, serde_json::from_str(&i).unwrap_or_default()))
        .collect())
}

/// `sandbox_providers`: every way there is to get a sandbox, for a space.
pub fn list_providers(s: &Store, viewer: &str, space: Option<&str>, now: i64) -> Result<Value> {
    if let Some(sp) = space {
        ensure!(s.role(sp, viewer)?.is_some(), "not found: no such space");
    }
    let mut out = vec![];
    let local_row = |id: String, name: String, reason: Option<String>| {
        json!({
            "id": id, "provider": "local", "name": name, "paid": false, "local": true, "status": "ready",
            "can_start": reason.is_none(), "reason": reason,
            "sends": [{"kind": "code"}, {"kind": "thread"}, {"kind": "skills"}],
            "sizes": local_sizes().iter().map(size_json).collect::<Vec<_>>(),
            "limits": {"usd_month": null, "minutes_per_run": LOCAL_MINUTES, "running": 1, "agents_may_start": true},
            "used": {"usd_month": 0.0, "usd_running": 0.0, "running": 0, "estimated": false, "month_start": month(now).0},
        })
    };
    match space {
        Some(sp) => {
            let e2ee = s.space_e2ee(sp)?.unwrap_or(false);
            let ns = nodes(s, sp)?;
            let usable = ns.iter().filter(|n| !e2ee || n.2 == viewer).count();
            out.push(local_row(
                "local".into(),
                "Any node with containers".into(),
                (usable == 0).then(|| {
                    if e2ee && !ns.is_empty() {
                        "In an encrypted space, only a node of your own".to_string()
                    } else {
                        "No node in this space offers containers: run `blastfurnace worker … sandbox=docker`".to_string()
                    }
                }),
            ));
            for (d, name, acct, _) in ns {
                out.push(local_row(
                    format!("local:{d}"),
                    name,
                    (e2ee && acct != viewer)
                        .then(|| "In an encrypted space, only a node of your own".to_string()),
                ));
            }
        }
        None => out.push(local_row(
            "local".into(),
            "A node with containers".into(),
            None,
        )),
    }
    for p in provs(s, false)? {
        out.push(prov_json(s, &p, viewer, space, now)?);
    }
    Ok(json!(out))
}

#[derive(Debug, Default, Deserialize)]
pub struct LimitsB {
    /// Required on connect: a number, or null for no monthly limit.
    #[serde(default, deserialize_with = "some")]
    pub usd_month: Option<Option<f64>>,
    #[serde(default)]
    pub minutes_per_run: Option<i64>,
    #[serde(default)]
    pub running: Option<i64>,
    #[serde(default)]
    pub agents_may_start: Option<bool>,
}

fn some<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

#[derive(Debug, Default, Deserialize)]
pub struct ConnectB {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Space ids, or null for every space.
    #[serde(default, deserialize_with = "some_list")]
    pub spaces: Option<Option<Vec<String>>>,
    #[serde(default)]
    pub limits: Option<LimitsB>,
    /// Sandboxes here may hold the server's AI key (the agent can read
    /// it). False until an admin says so.
    #[serde(default)]
    pub allow_ai_key: Option<bool>,
    /// A stand-in on this machine (debug builds only).
    #[serde(default)]
    pub base: Option<String>,
}

/// Present (even as null) versus left out.
pub(crate) fn present<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

fn some_list<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<Vec<String>>>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Some)
}

/// Server admins, in person (agents and admin keys don't).
fn admin_in_person(s: &Store, who: &str, device: &str) -> Result<()> {
    ensure!(
        db::is_admin(s, who)? && !is_agent(s, who)?,
        "forbidden: a server admin connects sandbox providers"
    );
    ensure!(
        device != "admin-key",
        "forbidden: providers are connected in the app, not with an admin key"
    );
    Ok(())
}

fn check_limits(l: &LimitsB) -> Result<()> {
    if let Some(Some(u)) = l.usd_month {
        micros(u)?;
    }
    if let Some(m) = l.minutes_per_run {
        ensure!(
            (MIN_MINUTES..=24 * 60).contains(&m),
            "invalid: minutes_per_run is {MIN_MINUTES} to 1440"
        );
    }
    if let Some(r) = l.running {
        ensure!((1..=100).contains(&r), "invalid: running is 1 to 100");
    }
    Ok(())
}

fn check_key(k: &str) -> Result<()> {
    ensure!(
        !k.trim().is_empty() && k.len() <= 500 && k.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: that doesn't look like an API key"
    );
    Ok(())
}

fn check_spaces(s: &Store, l: &Option<Vec<String>>) -> Result<()> {
    for sp in l.iter().flatten() {
        ensure!(
            s.space_e2ee(sp)?.is_some(),
            "not found: no space {sp} on this server"
        );
    }
    Ok(())
}

/// Asks the provider whether the key works, and what its plan allows.
fn probe(kind: &str, base: &str, key: &str) -> Result<Value, (String, String)> {
    match kind {
        "boat" => {
            let b = boat::Boat::new(base, key, "probe", false)
                .map_err(|e| ("error".to_string(), e.to_string()))?;
            b.check()
                .map_err(|e| match e.downcast_ref::<boat::Refusal>() {
                    Some(r) if matches!(r.status, 401 | 403) => ("sign_in".into(), r.to_string()),
                    _ => ("error".into(), format!("{e:#}")),
                })
        }
        k => Err(("error".into(), format!("no provider called {k}"))),
    }
}

/// `sandbox_connect`.
pub fn connect(srv: &Shared, who: &str, device: &str, b: ConnectB) -> Result<Value> {
    srv.with_store(|s| admin_in_person(s, who, device))?;
    let kind = b.provider.clone().unwrap_or_default();
    ensure!(
        kind == "boat",
        "invalid: provider is boat (local containers need no connection: start a worker with sandbox=docker)"
    );
    let key = b.api_key.clone().context("invalid: api_key is required")?;
    check_key(&key)?;
    let base = b.base.clone().unwrap_or_else(|| boat::BASE.into());
    boat::check_base(&base)?;
    let l = b.limits.unwrap_or_default();
    check_limits(&l)?;
    let usd_month = l
        .usd_month
        .context("invalid: limits.usd_month is required (null for no monthly limit)")?;
    let spaces = b.spaces.flatten();
    srv.with_store(|s| check_spaces(s, &spaces))?;
    let name = b.name.unwrap_or_else(|| "Boat".into());
    ensure!(
        !name.trim().is_empty() && name.len() <= 80,
        "invalid: a short name"
    );
    let (status, error, caps) = match probe(&kind, &base, &key) {
        Ok(c) => ("ready".to_string(), None, c),
        Err((st, e)) if st == "sign_in" => bail!("forbidden: Boat didn't take that key: {e}"),
        Err((st, e)) => (st, Some(e), json!({})),
    };
    let id = new_id("sbp");
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_sandbox_providers(id, kind, name, key, base, spaces, usd_month, minutes, running, agents,
                                               status, error, caps, created_by, created_at, ai_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                id, kind, name.trim(), key, base, spaces.as_ref().map(|x| json!(x).to_string()),
                usd_month.map(micros).transpose()?, l.minutes_per_run.unwrap_or(DEFAULT_MINUTES),
                l.running.unwrap_or(3), l.agents_may_start.unwrap_or(false), status, error,
                caps.to_string(), who, now_ms(), b.allow_ai_key.unwrap_or(false)
            ],
        )?;
        // Never the key: only that one was given.
        db::audit(s, who, "sandbox_connect", &format!(
            "{id} {kind} {} allow_ai_key={}", name.trim(), b.allow_ai_key.unwrap_or(false)))?;
        Ok(())
    })?;
    srv.notify_pub();
    srv.with_store(|s| prov_json(s, &prov(s, &id)?.context("not found")?, who, None, now_ms()))
}

/// `sandbox_update`.
pub fn update(srv: &Shared, who: &str, device: &str, b: ConnectB) -> Result<Value> {
    srv.with_store(|s| admin_in_person(s, who, device))?;
    let id = b.id.clone().context("invalid: id is required")?;
    let p = srv
        .with_store(|s| prov(s, &id))?
        .filter(|p| !p.removed)
        .context("not found: no such provider")?;
    let mut caps = None;
    let mut status = None;
    if let Some(k) = &b.api_key {
        check_key(k)?;
        match probe(&p.kind, &p.base, k) {
            Ok(c) => {
                caps = Some(c);
                status = Some(("ready".to_string(), None::<String>));
            }
            Err((st, e)) if st == "sign_in" => bail!("forbidden: Boat didn't take that key: {e}"),
            Err((st, e)) => status = Some((st, Some(e))),
        }
    }
    let l = b.limits.unwrap_or_default();
    check_limits(&l)?;
    srv.with_store(|s| {
        if let Some(sp) = &b.spaces {
            check_spaces(s, sp)?;
        }
        let c = s.conn();
        if let Some(n) = b.name.as_deref().map(str::trim) {
            ensure!(!n.is_empty() && n.len() <= 80, "invalid: a short name");
            c.execute(
                "UPDATE srv_sandbox_providers SET name = ?2 WHERE id = ?1",
                params![id, n],
            )?;
        }
        if let Some(k) = &b.api_key {
            c.execute(
                "UPDATE srv_sandbox_providers SET key = ?2 WHERE id = ?1",
                params![id, k],
            )?;
        }
        if let Some(cp) = caps {
            c.execute(
                "UPDATE srv_sandbox_providers SET caps = ?2 WHERE id = ?1",
                params![id, cp.to_string()],
            )?;
        }
        if let Some((st, e)) = status {
            c.execute(
                "UPDATE srv_sandbox_providers SET status = ?2, error = ?3 WHERE id = ?1",
                params![id, st, e],
            )?;
        }
        if let Some(sp) = &b.spaces {
            c.execute(
                "UPDATE srv_sandbox_providers SET spaces = ?2 WHERE id = ?1",
                params![id, sp.as_ref().map(|x| json!(x).to_string())],
            )?;
        }
        if let Some(u) = l.usd_month {
            c.execute(
                "UPDATE srv_sandbox_providers SET usd_month = ?2 WHERE id = ?1",
                params![id, u.map(micros).transpose()?],
            )?;
        }
        if let Some(m) = l.minutes_per_run {
            c.execute(
                "UPDATE srv_sandbox_providers SET minutes = ?2 WHERE id = ?1",
                params![id, m],
            )?;
        }
        if let Some(r) = l.running {
            c.execute(
                "UPDATE srv_sandbox_providers SET running = ?2 WHERE id = ?1",
                params![id, r],
            )?;
        }
        if let Some(a) = l.agents_may_start {
            c.execute(
                "UPDATE srv_sandbox_providers SET agents = ?2 WHERE id = ?1",
                params![id, a],
            )?;
        }
        if let Some(a) = b.allow_ai_key {
            c.execute(
                "UPDATE srv_sandbox_providers SET ai_key = ?2 WHERE id = ?1",
                params![id, a],
            )?;
        }
        db::audit(
            s,
            who,
            "sandbox_update",
            &format!(
                "{id}{}{}",
                if b.api_key.is_some() {
                    " (new key)"
                } else {
                    ""
                },
                b.allow_ai_key
                    .map(|a| format!(" allow_ai_key={a}"))
                    .unwrap_or_default()
            ),
        )?;
        Ok(())
    })?;
    srv.notify_pub();
    srv.with_store(|s| prov_json(s, &prov(s, &id)?.context("not found")?, who, None, now_ms()))
}

/// `sandbox_disconnect`: its running sandboxes are stopped and deleted;
/// the key is forgotten once the last one is gone and paid for.
pub fn disconnect(srv: &Shared, who: &str, device: &str, id: &str) -> Result<Value> {
    srv.with_store(|s| {
        admin_in_person(s, who, device)?;
        let p = prov(s, id)?
            .filter(|p| !p.removed)
            .context("not found: no such provider")?;
        s.conn().execute(
            "UPDATE srv_sandbox_providers SET removed = 1 WHERE id = ?1",
            [id],
        )?;
        let n = s.conn().execute(
            &format!("UPDATE srv_sandboxes SET stop = 'The provider was disconnected', next_at = 0 WHERE provider = ?1 AND phase IN {LIVE}"),
            [id],
        )?;
        db::audit(s, who, "sandbox_disconnect", &format!("{id} {}", p.kind))?;
        manager::forget_keys(s)?;
        Ok(json!({"id": id, "disconnected": true, "stopping": n}))
    })
}

// MARK: Starting

/// `sandbox` in `agent_start`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SandboxIn {
    /// A row id of `sandbox_providers`.
    pub provider: String,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub skills: Vec<String>,
    /// "none": no network at all.
    #[serde(default)]
    pub network: Option<String>,
    /// Asked by an agent through a person's connection (MCP).
    #[serde(default)]
    pub agent: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StartIn {
    pub space: String,
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub agents: Vec<String>,
    pub sandbox: SandboxIn,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commission: Option<String>,
}

/// What a start would do, and why it can't, if it can't.
pub(crate) struct Look {
    provider: String,
    kind: String,
    name: String,
    local: bool,
    node: String,
    size: Size,
    minutes: i64,
    offline: bool,
    agents: Vec<String>,
    repo: Option<Repo>,
    sends: Vec<Value>,
    estimate: Option<i64>,
    reason: Option<String>,
    started_by: String,
    asked_by: Option<String>,
    /// Skills the agent must have.
    need: Vec<String>,
    /// How far apart this keeps the run, and by what (feature
    /// `isolation`).
    level: Level,
    backend: String,
    inbound_closed: bool,
    /// Variables the agent gets, by name.
    credentials: Vec<String>,
}

/// Why a sandbox like this doesn't meet the agents' policies (feature
/// `isolation`): the start is refused, never run with less.
struct Fit<'a> {
    level: Level,
    offline: bool,
    minutes: i64,
    size: &'a Size,
    /// The names the server's AI key goes in under, for a cloud sandbox.
    ai: Vec<String>,
}

fn policy_refusal(s: &Store, agents: &[String], space: &str, f: &Fit) -> Result<Option<String>> {
    for a in agents {
        let p = crate::isolation::effective(s, a, Some(space))?;
        let min = p.isolation_min.unwrap_or(Level::Account);
        if min > f.level {
            return Ok(Some(format!(
                "this agent's runs need isolation at level {} or stronger; this sandbox gives {}",
                min.name(),
                f.level.name()
            )));
        }
        if p.network.as_ref().is_some_and(|n| n.is_none()) && !f.offline {
            return Ok(Some(
                "this agent's policy allows no network, and this sandbox would have it".into(),
            ));
        }
        for (what, have, most) in [
            ("minutes", f.minutes as f64, p.max_minutes),
            ("CPUs", f.size.cpus, p.cpus),
            ("GB of memory", f.size.memory_gb, p.memory_gb),
        ] {
            if let Some(m) = most.filter(|m| have > *m as f64) {
                return Ok(Some(format!(
                    "this agent's policy allows at most {m} {what}; this sandbox has {have}"
                )));
            }
        }
        if let Some(c) = &p.credentials {
            if !f.ai.is_empty() && !f.ai.iter().any(|k| c.contains(k)) {
                return Ok(Some(format!(
                    "this agent's policy doesn't name {}, which a cloud sandbox needs for its AI",
                    f.ai.join(" or ")
                )));
            }
        }
    }
    Ok(None)
}

/// The agent's account id from an id or handle.
fn agent_id(s: &Store, a: &str) -> Result<String> {
    let a = a.trim().trim_start_matches('@');
    let info = if a.starts_with("a_") {
        s.account(a)?
    } else {
        s.account_by_handle(a)?
    }
    .with_context(|| format!("not found: no one called @{a}"))?;
    ensure!(info.agent, "invalid: @{} isn't an agent", info.handle);
    Ok(info.id)
}

fn skill_names(s: &Store, agent: &str, space: &str) -> Result<Vec<String>> {
    Ok(crate::skills::list(s, agent, None, Some(space), true)?
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str().map(str::to_string))
        .collect())
}

/// Works out a start without doing anything.
pub(crate) fn look(s: &Store, viewer: &str, b: &StartIn, now: i64) -> Result<Look> {
    let role = s
        .role(&b.space, viewer)?
        .context("not found: no such space")?;
    ensure!(role != "guest", "forbidden: guests don't start agents");
    let by_agent = b.sandbox.agent || is_agent(s, viewer)?;
    let mut reason: Option<String> = None;
    let mut agents = vec![];
    for a in &b.agents {
        let id = agent_id(s, a)?;
        ensure!(
            s.role(&b.space, &id)?.is_some(),
            "invalid: that agent isn't in this space"
        );
        if !agents.contains(&id) {
            agents.push(id);
        }
    }
    // An agent starts one on behalf of the person whose run it's on.
    let asked_by: Option<String> = if by_agent {
        let who: Option<String> = s
            .conn()
            .query_row(
                "SELECT requested_by FROM runs WHERE agent = ?1 AND space = ?2 AND state IN ('running', 'needs_approval')
                 AND requested_by != agent ORDER BY updated_at DESC LIMIT 1",
                params![viewer, b.space],
                |r| r.get(0),
            )
            .optional()?;
        if who.is_none() {
            reason = Some(
                "An agent starts a sandbox only while it works on a run a person asked for".into(),
            );
        }
        who
    } else {
        None
    };
    let person = asked_by.clone().unwrap_or_else(|| viewer.to_string());
    let offline = match b.sandbox.network.as_deref() {
        None | Some("") | Some("default") => false,
        Some("none") => true,
        Some(o) => bail!("invalid: network is \"none\" or left out, not {o}"),
    };
    let e2ee = s.space_e2ee(&b.space)?.unwrap_or(false);
    let mut sends = vec![json!({"kind": "thread"})];
    // The code: the repository named, or the space's only one.
    let repo = match code::connection(s, &b.space, b.repo.as_deref())? {
        Some((hook, repo)) => {
            let r = Repo {
                hook,
                repo: repo.clone(),
                branch: b.branch.clone(),
                base: None,
            };
            if let Some(br) = &b.branch {
                ensure!(code::ok_branch(br), "invalid: {br:?} isn't a branch name");
            }
            match code::target(s, &person, &r) {
                Ok(_) => {
                    sends.insert(0, json!({"kind": "code", "name": repo}));
                    Some(r)
                }
                Err(e) if b.repo.is_some() => {
                    reason.get_or_insert(format!(
                        "The code can't be fetched: {}",
                        e.to_string().trim_start_matches("invalid: ")
                    ));
                    None
                }
                Err(_) => None,
            }
        }
        None => {
            if let Some(r) = &b.repo {
                bail!("invalid: no repository {r} is connected to this space");
            }
            None
        }
    };
    let want = b.sandbox.provider.as_str();
    let mut minutes = match b.sandbox.minutes {
        Some(m) => m,
        // Within the agents' policies when no time was asked for.
        None => {
            let mut m = DEFAULT_MINUTES;
            for a in &agents {
                if let Some(most) = crate::isolation::effective(s, a, Some(&b.space))?.max_minutes {
                    m = m.min(most);
                }
            }
            m.max(MIN_MINUTES)
        }
    };
    ensure!(
        minutes >= MIN_MINUTES,
        "invalid: a sandbox has at least {MIN_MINUTES} minutes"
    );
    let skills_of = |reason: &mut Option<String>| -> Result<Vec<String>> {
        let mut all = vec![];
        for a in &agents {
            let have = skill_names(s, a, &b.space)?;
            for need in &b.sandbox.skills {
                if !have.contains(need) {
                    reason.get_or_insert(format!(
                        "The skill {need} isn't approved and granted to @{}",
                        s.person(a).map(|p| p.handle).unwrap_or_default()
                    ));
                }
            }
            all.extend(have);
        }
        all.sort();
        all.dedup();
        Ok(all)
    };
    let local = want == "local" || want.starts_with("local:");
    if local {
        let ns = nodes(s, &b.space)?;
        let pick = ns
            .iter()
            .filter(|n| want == "local" || want[6..] == n.0)
            .filter(|n| !e2ee || n.2 == person)
            .filter(|n| !offline || n.3["offline"] == true)
            .min_by_key(|n| n.2 != person);
        let skills = skills_of(&mut reason)?;
        if !skills.is_empty() {
            sends.push(json!({"kind": "skills", "name": skills.join(", ")}));
        }
        if minutes > LOCAL_MINUTES {
            reason.get_or_insert(format!(
                "A run has at most {LOCAL_MINUTES} minutes on a node"
            ));
            minutes = LOCAL_MINUTES;
        }
        let size = local_sizes()
            .into_iter()
            .find(|z| z.id == b.sandbox.size.as_deref().unwrap_or("default"))
            .context("invalid: size is small, default or large")?;
        let (node, name) = match pick {
            Some(n) => (n.0.clone(), n.1.clone()),
            None => {
                reason.get_or_insert(if offline && !ns.is_empty() {
                    "No node here can run its agent with no network".into()
                } else if e2ee && !ns.is_empty() {
                    "In an encrypted space, only a node of your own".into()
                } else {
                    "No node in this space offers containers".into()
                });
                (String::new(), String::new())
            }
        };
        let level = match pick {
            // Apple's tool: a small VM for each container.
            Some(n) if n.3["engine"] == "container" => Level::Vm,
            _ => Level::Container,
        };
        let fit = Fit {
            level,
            offline,
            minutes,
            size: &size,
            ai: vec![],
        };
        if let Some(r) = policy_refusal(s, &agents, &b.space, &fit)? {
            reason.get_or_insert(r);
        }
        let names = |k: &str| -> Vec<String> {
            pick.and_then(|n| serde_json::from_value(n.3[k].clone()).ok())
                .unwrap_or_default()
        };
        return Ok(Look {
            level,
            backend: pick
                .and_then(|n| n.3["engine"].as_str())
                .unwrap_or("docker")
                .into(),
            inbound_closed: true,
            credentials: names("env"),
            provider: want.into(),
            kind: "local".into(),
            name,
            local: true,
            node,
            size,
            minutes,
            offline,
            agents,
            repo,
            sends,
            estimate: Some(0),
            reason,
            started_by: viewer.into(),
            asked_by,
            need: b.sandbox.skills.clone(),
        });
    }
    let p = prov(s, want)?
        .filter(|p| !p.removed)
        .context("not found: no such sandbox provider")?;
    let sizes = p.sizes();
    let size = match &b.sandbox.size {
        Some(z) => sizes.iter().find(|x| x.id == *z),
        None => sizes.iter().find(|x| x.id == "default"),
    }
    .cloned()
    .with_context(|| {
        format!(
            "invalid: size is one of {}",
            sizes
                .iter()
                .map(|z| z.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let mut ai = vec![];
    match harness(s) {
        Ok((_, env, name)) => {
            sends.push(json!({"kind": "ai_key", "name": name}));
            ai = env.into_iter().map(|(k, _)| k).collect();
            if !p.ai_key {
                reason.get_or_insert(NO_AI_KEY.into());
            }
        }
        Err(e) => {
            reason.get_or_insert(e);
        }
    }
    let skills = skills_of(&mut reason)?;
    if !skills.is_empty() {
        sends.push(json!({"kind": "skills", "name": skills.join(", ")}));
    }
    if let Some(r) = cloud_refusal(s, &p, &b.space, viewer)? {
        reason.get_or_insert(r);
    }
    if by_agent && !p.agents {
        reason.get_or_insert("Agents may not start sandboxes on this provider".into());
    }
    if offline {
        reason.get_or_insert("An agent in a cloud sandbox needs its AI over the network, so it can't run with no network".into());
    }
    let fit = Fit {
        level: Level::Cloud,
        offline,
        minutes,
        size: &size,
        ai: ai.clone(),
    };
    if let Some(r) = policy_refusal(s, &agents, &b.space, &fit)? {
        reason.get_or_insert(r);
    }
    match p.status.as_str() {
        "ready" => {}
        "sign_in" => {
            reason.get_or_insert(
                "The provider's key no longer works; a server admin can give a new one".into(),
            );
        }
        _ => {
            reason.get_or_insert(
                p.error
                    .clone()
                    .unwrap_or_else(|| "The provider can't be reached".into()),
            );
        }
    }
    if minutes > p.minutes {
        reason.get_or_insert(format!(
            "A run has at most {} minutes on this provider",
            p.minutes
        ));
    }
    let n = agents.len().max(1) as i64;
    let estimate = size
        .micros_per_hour
        .map(|r| cost_of(r, 0, minutes * 60_000) * n);
    // Money: what's committed this month (and next, for time past its
    // end), with this, against the limit.
    if let Some(limit) = p.usd_month {
        match size.micros_per_hour {
            None => {
                reason.get_or_insert(
                    "This size's price isn't known, and the provider has a monthly limit".into(),
                );
            }
            Some(rate) => {
                let end = now + RESERVE_MS + minutes * 60_000;
                let mut at = now;
                while at < end {
                    let (ms, me) = month(at);
                    let (have, _) = committed(s, &p.id, ms, me, now, true, None)?;
                    let add = cost_of(rate, at.max(ms), end.min(me)) * n;
                    if have + add > limit {
                        reason.get_or_insert(format!(
                            "That would go past this provider's limit of ${:.2} a month (${:.2} is used or reserved)",
                            usd(limit),
                            usd(have)
                        ));
                        break;
                    }
                    at = me;
                }
            }
        }
    }
    if live_count(s, &p.id)? + n > p.running {
        reason.get_or_insert(format!(
            "{} sandboxes may run at once on this provider",
            p.running
        ));
    }
    Ok(Look {
        level: Level::Cloud,
        backend: p.kind.clone(),
        inbound_closed: p.caps["inbound"] == true,
        credentials: ai,
        provider: p.id.clone(),
        kind: p.kind.clone(),
        name: p.name.clone(),
        local: false,
        node: String::new(),
        size,
        minutes,
        offline,
        agents,
        repo,
        sends,
        estimate,
        reason,
        started_by: viewer.into(),
        asked_by,
        need: b.sandbox.skills.clone(),
    })
}

/// `sandbox_check`.
pub fn check(s: &Store, viewer: &str, b: &StartIn) -> Result<Value> {
    let l = look(s, viewer, b, now_ms())?;
    Ok(json!({
        "sends": l.sends, "usd_estimate": l.estimate.map(usd),
        "can_start": l.reason.is_none(), "reason": l.reason,
        "provider_name": l.name, "local": l.local, "minutes": l.minutes,
    }))
}

/// Reserves one sandbox for each agent: the node to place the runs on,
/// and their run ids.
pub(crate) fn reserve(
    s: &Store,
    viewer: &str,
    b: &StartIn,
    bot_device: &str,
    now: i64,
) -> Result<(String, Vec<String>)> {
    let l = look(s, viewer, b, now)?;
    if let Some(r) = l.reason {
        bail!("forbidden: {r}");
    }
    ensure!(!l.agents.is_empty(), "invalid: name 1 to 10 agents");
    let node = if l.local {
        l.node.clone()
    } else {
        bot_device.to_string()
    };
    let mut runs = vec![];
    for a in &l.agents {
        let run = new_id("r");
        insert(s, &l, a, &run, &node, now)?;
        runs.push(run);
    }
    db::audit(
        s,
        viewer,
        "sandbox_reserve",
        &format!(
            "{} {} x{} {} min",
            l.provider,
            l.size.id,
            runs.len(),
            l.minutes
        ),
    )?;
    Ok((node, runs))
}

fn insert(s: &Store, l: &Look, agent: &str, run: &str, node: &str, now: i64) -> Result<String> {
    let id = new_id("sb");
    s.conn().execute(
        "INSERT INTO srv_sandboxes(id, provider, kind, name, local, node, run, post, space, agent, started_by, asked_by,
                                   size, cpus, memory_gb, rate, minutes, offline, skills, repo, state, phase,
                                   created_at, ends_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', '', ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, '[]', ?17,
                 'starting', 'reserved', ?18, ?19)",
        params![
            id, l.provider, l.kind, l.name, l.local, node, run, agent, l.started_by, l.asked_by, l.size.id,
            l.size.cpus, l.size.memory_gb, l.size.micros_per_hour, l.minutes, l.offline,
            l.repo.as_ref().map(|r| json!(r).to_string()), now, now + RESERVE_MS + l.minutes * 60_000
        ],
    )?;
    if !l.need.is_empty() {
        s.meta_set(&format!("sandbox_skills:{id}"), &json!(l.need).to_string())?;
    }
    Ok(id)
}

/// The run's space and post, filled in once it arrives; the skills its
/// agent had to have.
pub(crate) fn wanted_skills(s: &Store, x: &Sb) -> Vec<String> {
    s.meta_get(&format!("sandbox_skills:{}", x.id))
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

/// A run tried again, sent back or resumed: a new sandbox, if the same
/// start would still be allowed.
pub(crate) fn renew(s: &Store, old: &Sb, now: i64) -> Result<Result<String, String>> {
    let mut b = StartIn {
        space: old.space.clone(),
        agents: vec![old.agent.clone()],
        sandbox: SandboxIn {
            provider: if old.local {
                "local".into()
            } else {
                old.provider.clone()
            },
            size: Some(old.size.clone()),
            minutes: Some(old.minutes),
            skills: wanted_skills(s, old),
            network: old.offline.then(|| "none".into()),
            agent: old.asked_by.is_some(),
        },
        ..Default::default()
    };
    if let Some(r) = &old.repo {
        b.repo = Some(r.repo.clone());
        // Work left on a branch carries on from there.
        b.branch = match &old.left {
            Some(l) if l.pushed => l.branch.clone(),
            _ => r.branch.clone(),
        };
    }
    let viewer = old.started_by.clone();
    let l = match look(s, &viewer, &b, now) {
        Ok(l) => l,
        Err(e) => return Ok(Err(e.to_string())),
    };
    if let Some(r) = l.reason {
        return Ok(Err(r));
    }
    let node = if l.local {
        l.node.clone()
    } else {
        old.node.clone()
    };
    let id = insert(s, &l, &old.agent, &old.run, &node, now)?;
    s.conn().execute(
        "UPDATE srv_sandboxes SET post = ?2, space = ?3 WHERE id = ?1",
        params![id, old.post, old.space],
    )?;
    Ok(Ok(id))
}

// MARK: Listing

fn sb_json(s: &Store, x: &Sb, now: i64) -> Value {
    let usd_now = x.rate.map(|r| match (x.cost, x.ended_at) {
        (Some(c), _) => c,
        (None, Some(e)) => cost_of(r, x.started_at.unwrap_or(x.created_at), e),
        (None, None) => cost_of(r, x.started_at.unwrap_or(now), now),
    });
    let live = x.ended_at.is_none() && !matches!(x.state.as_str(), "gone");
    json!({
        "id": x.id, "provider": if x.local { json!("local") } else { json!(x.provider) },
        "provider_name": x.name, "local": x.local, "run": x.run, "post": x.post, "space": x.space,
        "agent": person(s, &x.agent),
        "started_by": person(s, &x.started_by),
        "asked_by": x.asked_by.as_deref().map(|a| person(s, a)),
        "state": x.state, "size": x.size, "minutes": x.minutes,
        "started_at": x.started_at.unwrap_or(x.created_at), "ends_at": x.ends_at,
        "ending_soon": live && x.state == "running" && x.ends_at - now <= SOON_MS,
        "usd_estimate": x.rate.map(|r| usd(cost_of(r, x.started_at.unwrap_or(x.created_at), x.ends_at))),
        "usd_at_end": x.rate.filter(|_| live).map(|r| usd(cost_of(r, x.started_at.unwrap_or(now), x.ends_at))),
        "usd": usd_now.map(usd), "estimated": x.estimated,
        "still_running": x.still, "error": x.error, "stopping_because": x.stop,
        "skills": x.skills, "left": x.left,
    })
}

/// `sandboxes`.
pub fn list(
    s: &Store,
    viewer: &str,
    space: Option<&str>,
    run: Option<&str>,
    now: i64,
) -> Result<Value> {
    let admin = db::is_admin(s, viewer)?;
    let rows = sbs(
        s,
        "WHERE post != '' AND (?1 IS NULL OR space = ?1) AND (?2 IS NULL OR run = ?2)
         ORDER BY created_at DESC LIMIT 500",
        params![space, run],
    )?;
    let mut out = vec![];
    for x in rows {
        if !admin && s.role(&x.space, viewer)?.is_none() {
            continue;
        }
        out.push(sb_json(s, &x, now));
    }
    Ok(json!(out))
}

/// Total cost (estimated, until known) of each commission's sandboxes.
pub fn estimates(s: &Store, viewer: &str, commissions: &[String]) -> Result<Value> {
    let now = now_ms();
    let mut out = serde_json::Map::new();
    for c in commissions.iter().take(200) {
        let runs: Vec<String> = s
            .commissions(viewer, None, Some(c), true, None)?
            .into_iter()
            .flat_map(|x| x.runs.into_iter().map(|r| r.id))
            .collect();
        let mut total = 0;
        let mut any = false;
        for r in runs {
            for x in sbs(s, "WHERE run = ?1 AND rate IS NOT NULL", [&r])? {
                any = true;
                total += x.cost.unwrap_or_else(|| {
                    let start = x.started_at.unwrap_or(x.created_at);
                    match x.ended_at {
                        Some(e) => cost_of(x.rate.unwrap_or(0), start, e),
                        None if x.phase == "reserved" => 0,
                        None => cost_of(x.rate.unwrap_or(0), start, x.ends_at.max(now)),
                    }
                });
            }
        }
        if any {
            out.insert(c.clone(), json!(usd(total)));
        }
    }
    Ok(Value::Object(out))
}

/// Who may stop or extend: who asked for the run, a space admin or a
/// server admin.
fn may_control(s: &Store, x: &Sb, who: &str) -> Result<bool> {
    let asked: Option<String> = s
        .conn()
        .query_row(
            "SELECT requested_by FROM runs WHERE id = ?1",
            [&x.run],
            |r| r.get(0),
        )
        .optional()?;
    Ok(asked.as_deref() == Some(who)
        || x.started_by == who
        || x.asked_by.as_deref() == Some(who)
        || space_admin(s, &x.space, who)?
        || db::is_admin(s, who)?)
}

/// `sandbox_stop`: the run's work is kept and the sandbox deleted.
pub fn stop(s: &Store, who: &str, id: &str) -> Result<Value> {
    let x = sb(s, id)?.context("not found: no such sandbox")?;
    ensure!(
        s.role(&x.space, who)?.is_some() || db::is_admin(s, who)?,
        "not found: no such sandbox"
    );
    ensure!(
        may_control(s, &x, who)?,
        "forbidden: who asked for the run, or an admin, stops its sandbox"
    );
    ensure!(
        x.ended_at.is_none() && x.phase != "deleting",
        "invalid: the sandbox is already ending"
    );
    let by = s.person(who).map(|p| p.handle).unwrap_or_default();
    s.conn().execute(
        "UPDATE srv_sandboxes SET stop = ?2, next_at = 0 WHERE id = ?1",
        params![id, format!("Stopped by @{by}")],
    )?;
    db::audit(s, who, "sandbox_stop", id)?;
    Ok(json!({"id": id, "stopping": true}))
}

/// `sandbox_extend`: more time, within the provider's limits.
pub(crate) fn extend(
    s: &Store,
    who: &str,
    id: &str,
    minutes: i64,
    now: i64,
) -> Result<(Value, Option<(Sb, Prov)>)> {
    let x = sb(s, id)?.context("not found: no such sandbox")?;
    ensure!(
        s.role(&x.space, who)?.is_some() || db::is_admin(s, who)?,
        "not found: no such sandbox"
    );
    ensure!(
        may_control(s, &x, who)?,
        "forbidden: who asked for the run, or an admin, gives its sandbox more time"
    );
    ensure!(
        (1..=24 * 60).contains(&minutes),
        "invalid: minutes is 1 to 1440"
    );
    ensure!(
        x.ended_at.is_none()
            && x.stop.is_none()
            && matches!(
                x.phase.as_str(),
                "reserved" | "creating" | "booting" | "working" | "claimed"
            ),
        "invalid: the sandbox is ending"
    );
    let total = x.minutes + minutes;
    if let Some(m) = crate::isolation::effective(s, &x.agent, Some(&x.space))?.max_minutes {
        ensure!(
            total <= m,
            "limit: this agent's policy allows at most {m} minutes"
        );
    }
    let p = if x.local {
        ensure!(
            total <= LOCAL_MINUTES,
            "limit: a run has at most {LOCAL_MINUTES} minutes on a node"
        );
        None
    } else {
        let p = prov(s, &x.provider)?.context("not found: the provider is gone")?;
        ensure!(!p.removed, "invalid: the provider was disconnected");
        ensure!(
            !is_agent(s, who)? || p.agents,
            "forbidden: agents may not change sandboxes on this provider"
        );
        ensure!(
            total <= p.minutes,
            "limit: a run has at most {} minutes on this provider",
            p.minutes
        );
        if let (Some(limit), Some(rate)) = (p.usd_month, x.rate) {
            let end = x.ends_at + minutes * 60_000;
            let mut at = x.ends_at;
            while at < end {
                let (ms, me) = month(at);
                let (have, _) = committed(s, &p.id, ms, me, now, true, None)?;
                let add = cost_of(rate, at.max(ms), end.min(me));
                ensure!(
                    have + add <= limit,
                    "limit: that would go past this provider's limit of ${:.2} a month",
                    usd(limit)
                );
                at = me;
            }
        }
        Some(p)
    };
    s.conn().execute(
        "UPDATE srv_sandboxes SET minutes = ?2, ends_at = ends_at + ?3 WHERE id = ?1",
        params![id, total, minutes * 60_000],
    )?;
    db::audit(s, who, "sandbox_extend", &format!("{id} +{minutes} min"))?;
    let x = sb(s, id)?.context("not found")?;
    manager::spend_line(s, &x)?;
    let v = sb_json(s, &x, now);
    Ok((v, p.map(|p| (x, p))))
}

// MARK: Nodes

#[derive(Debug, Deserialize)]
struct NodeB {
    engine: String,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    offline: bool,
}

#[derive(Debug, Deserialize)]
struct RunB {
    run: String,
    /// The caller does sandbox runs (`ai_borrow_check`).
    #[serde(default)]
    #[allow(dead_code)]
    sandbox: bool,
}

/// A node asks for the sandbox job of a run placed on it.
pub fn claim(s: &Store, account: &str, device: &str, run: &str, now: i64) -> Result<Value> {
    let r = s.run(run)?.context("not found: no such run")?;
    ensure!(
        r.node.as_deref() == Some(device),
        "forbidden: that run isn't placed on this device"
    );
    let Some(mut x) = of_run(s, run)? else {
        return Ok(json!({"sandbox": null}));
    };
    let _ = account;
    let refuse = |x: &Sb, why: &str| -> Result<Value> {
        Ok(json!({"sandbox": x.id, "space": x.space, "refused": why}))
    };
    if x.ended_at.is_some() || !matches!(x.phase.as_str(), "reserved") {
        // A run tried again: a new sandbox, when it's still allowed.
        match renew(s, &x, now)? {
            Ok(id) => x = sb(s, &id)?.context("not found")?,
            Err(why) => return refuse(&x, &why),
        }
    }
    if !x.local || x.node != device {
        return refuse(&x, "this run's sandbox is somewhere else");
    }
    let space = s
        .conn()
        .query_row("SELECT space FROM runs WHERE id = ?1", [run], |q| {
            q.get::<_, String>(0)
        })?;
    let ends = now + x.minutes * 60_000;
    s.conn().execute(
        "UPDATE srv_sandboxes SET phase = 'claimed', state = 'starting', started_at = ?2, ends_at = ?3, seen_at = ?2,
                                  post = ?4, space = ?5 WHERE id = ?1",
        params![x.id, now, ends, r.post, space],
    )?;
    Ok(json!({
        "sandbox": x.id, "space": space, "name": x.name, "size": x.size, "cpus": x.cpus, "memory_gb": x.memory_gb,
        "offline": x.offline, "ends_at": ends, "minutes": x.minutes, "code": x.repo.is_some(),
        "skills": wanted_skills(s, &x),
        "policy": crate::isolation::effective(s, &x.agent, Some(&space))?,
    }))
}

/// The node is still at it: answers its time and whether to stop.
pub fn alive(s: &Store, device: &str, id: &str, now: i64) -> Result<Value> {
    let x = sb(s, id)?.context("not found: no such sandbox")?;
    ensure!(
        x.local && x.node == device,
        "forbidden: not this node's sandbox"
    );
    s.conn().execute(
        "UPDATE srv_sandboxes SET seen_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    let held = s.run_held(&x.run).unwrap_or(false);
    Ok(json!({"ends_at": x.ends_at, "stop": x.stop.is_some() || held}))
}

fn node_sandbox(s: &Store, device: &str, id: &str) -> Result<Sb> {
    let x = sb(s, id)?.context("not found: no such sandbox")?;
    ensure!(
        x.local && x.node == device && x.phase == "claimed",
        "forbidden: not a sandbox this node is working in"
    );
    Ok(x)
}

/// What this server pushes, and to which branch.
pub(crate) fn branch_for(x: &Sb) -> String {
    format!(
        "blastfurnace/{}",
        x.id.trim_start_matches("sb_").to_ascii_lowercase()
    )
}

pub(crate) fn commit_message(s: &Store, x: &Sb) -> String {
    let title: String = s
        .conn()
        .query_row("SELECT title FROM posts WHERE id = ?1", [&x.post], |r| {
            r.get(0)
        })
        .unwrap_or_default();
    let agent = s.person(&x.agent).map(|p| p.handle).unwrap_or_default();
    let title: String = title.chars().take(70).collect();
    format!(
        "{title}\n\nWork of @{agent} in a sandbox, for run {}.",
        x.run
    )
}

// MARK: Routes

async fn get_providers(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let space = q["space"].as_str().map(str::to_string);
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| list_providers(s, &a.account, space.as_deref(), now_ms()))
        })
        .await?,
    ))
}

async fn post_connect(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ConnectB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || connect(&srv, &a.account, &a.device, b)).await?,
    ))
}

async fn post_update(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(mut b): Json<ConnectB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    b.id = Some(id);
    Ok(Json(
        blocking(move || update(&srv, &a.account, &a.device, b)).await?,
    ))
}

async fn delete_provider(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || disconnect(&srv, &a.account, &a.device, &id)).await?,
    ))
}

/// `sandbox_check`: for any agent start. With `sandbox`, what the sandbox
/// sends and costs; always, the isolation runs would get (feature
/// `isolation`).
async fn post_check(State(srv): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| check_any(s, &a.account, &v))).await?,
    ))
}

pub fn check_any(s: &Store, viewer: &str, v: &Value) -> Result<Value> {
    let space = v["space"].as_str().context("invalid: space")?.to_string();
    let agents: Vec<String> = v["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let mut out = if v.get("sandbox").is_some_and(|x| !x.is_null()) {
        let b: StartIn =
            serde_json::from_value(v.clone()).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
        let mut o = check(s, viewer, &b)?;
        let l = look(s, viewer, &b, now_ms())?;
        // The same words the run will be signed with.
        use blastfurnace_proto::policy::{Enforced, SandboxFacts};
        let base = Enforced::sandbox(
            l.level,
            &l.backend,
            &SandboxFacts {
                offline: l.offline,
                inbound_closed: l.inbound_closed,
                minutes: Some(l.minutes),
                cpus: l.size.cpus,
                memory_gb: l.size.memory_gb,
            },
        );
        let mut gaps = vec![];
        let mut credentials = l.credentials.clone();
        for id in &l.agents {
            let p = crate::isolation::effective(s, id, Some(&space))?;
            if let Some(c) = &p.credentials {
                credentials.retain(|k| c.contains(k));
            }
            let mut e = base.clone();
            e.note_unenforced(&p);
            for g in e.gaps {
                if !gaps.contains(&g) {
                    gaps.push(g);
                }
            }
        }
        if l.agents.is_empty() {
            gaps = base.gaps.clone();
        }
        o["isolation"] = json!(l.level);
        o["enforced_preview"] = json!({
            "isolation": base.isolation, "network": base.network, "files": base.files,
            "limits": base.limits, "credentials": credentials,
        });
        o["gaps"] = json!(gaps);
        o
    } else {
        let node = v["node"].as_str();
        let mut o = json!({"sends": [], "can_start": true, "isolation": null, "enforced_preview": null, "gaps": []});
        let mut weakest: Option<Level> = None;
        for a in &agents {
            let id = crate::isolation::resolve(s, a)?;
            let p = crate::isolation::preview(s, viewer, &id, &space, node)?;
            if p["can_start"] != true {
                o["can_start"] = json!(false);
                o["reason"] = p["reason"].clone();
                o["isolation"] = Value::Null;
                o["enforced_preview"] = Value::Null;
                break;
            }
            let lv: Level = serde_json::from_value(p["isolation"].clone())?;
            if weakest.is_none_or(|w| lv <= w) {
                weakest = Some(lv);
                o["isolation"] = p["isolation"].clone();
                o["enforced_preview"] = p["enforced_preview"].clone();
                o["gaps"] = p["gaps"].clone();
            }
        }
        o
    };
    if out.get("gaps").is_none() {
        out["gaps"] = json!([]);
    }
    Ok(out)
}

/// `POST /v1/sandboxes/reserve`: the node to place the runs on and their
/// ids, for a client that plans `agent_start` itself.
async fn post_reserve(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<StartIn>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || manager::offer(&s2)).await?;
    let bot = srv.bot.key.public().id();
    let out = blocking(move || {
        srv.with_store(|s| {
            let (node, runs) = reserve(s, &a.account, &b, &bot, now_ms())?;
            Ok(json!({"node": node, "runs": runs}))
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    commissions: Option<String>,
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| match &q.commissions {
                Some(c) => estimates(
                    s,
                    &a.account,
                    &c.split(',')
                        .filter(|x| !x.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>(),
                ),
                None => list(
                    s,
                    &a.account,
                    q.space.as_deref(),
                    q.run.as_deref(),
                    now_ms(),
                ),
            })
        })
        .await?,
    ))
}

async fn post_stop(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| stop(s, &a.account, &id))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct ExtendB {
    minutes: i64,
}

async fn post_extend(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ExtendB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            let (v, cloud) = s2.with_store(|s| extend(s, &a.account, &id, b.minutes, now_ms()))?;
            if let Some((x, p)) = cloud {
                if let Err(e) = manager::extend_remote(&s2, &x, &p) {
                    // Undo, so what's reserved is what's there.
                    s2.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET minutes = minutes - ?2, ends_at = ends_at - ?3 WHERE id = ?1",
                            params![x.id, b.minutes, b.minutes * 60_000],
                        )?;
                        Ok(())
                    })?;
                    bail!("the provider didn't take the new time: {e:#}");
                }
            }
            Ok(v)
        })
        .await?,
    ))
}

async fn post_node(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NodeB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            ensure!(
                matches!(b.engine.as_str(), "docker" | "container"),
                "invalid: engine is docker or container"
            );
            ensure!(b.env.len() <= 20, "invalid: at most 20 names");
            srv.with_store(|s| {
                s.conn().execute(
                    "INSERT INTO srv_sandbox_nodes(device, account, info, at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(device) DO UPDATE SET account = excluded.account, info = excluded.info, at = excluded.at",
                    params![a.device, a.account, json!({"engine": b.engine, "env": b.env, "offline": b.offline}).to_string(), now_ms()],
                )?;
                Ok(json!({"node": a.device}))
            })
        })
        .await?,
    ))
}

async fn post_claim(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<RunB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| claim(s, &a.account, &a.device, &b.run, now_ms())))
            .await?,
    ))
}

async fn post_alive(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| alive(s, &a.device, &id, now_ms()))).await?,
    ))
}

/// `GET /v1/sandboxes/{id}/code`: the run's code, for the node it's on.
async fn get_code(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let (x, t) = blocking(move || {
        s2.with_store(|s| {
            let x = node_sandbox(s, &a.device, &id)?;
            let r = x.repo.clone().context("invalid: this run has no code")?;
            let who = x.asked_by.clone().unwrap_or_else(|| x.started_by.clone());
            Ok((x, code::target(s, &who, &r)?))
        })
    })
    .await?;
    let mut r = x.repo.clone().unwrap_or_else(|| unreachable!());
    let bytes = code::fetch(&t, &mut r).await.map_err(ApiError::from)?;
    blocking(move || {
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_sandboxes SET repo = ?2 WHERE id = ?1",
                params![x.id, json!(r).to_string()],
            )?;
            Ok(())
        })
    })
    .await?;
    Ok((
        StatusCode::OK,
        [("content-type", "application/gzip")],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct PushB {
    changes: Vec<ChangeB>,
}

#[derive(Deserialize)]
struct ChangeB {
    path: String,
    #[serde(default)]
    old: String,
    #[serde(default)]
    executable: bool,
    #[serde(default)]
    was_executable: bool,
    #[serde(default)]
    content: Option<String>,
}

/// `POST /v1/sandboxes/{id}/push`: a node's work, to a new branch.
async fn post_push(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<PushB>,
) -> ApiResult {
    use base64::Engine as _;
    let a = auth(&srv, &h).await?;
    let changes = b
        .changes
        .into_iter()
        .map(|c| {
            Ok(blastfurnace_client::sandbox::job::Change {
                content: c
                    .content
                    .map(|x| base64::engine::general_purpose::STANDARD.decode(x))
                    .transpose()
                    .map_err(|_| anyhow!("invalid: content is base64"))?,
                path: c.path,
                old: c.old,
                executable: c.executable,
                was_executable: c.was_executable,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let s2 = srv.clone();
    let (x, t, msg) = blocking(move || {
        s2.with_store(|s| {
            let x = node_sandbox(s, &a.device, &id)?;
            let r = x.repo.clone().context("invalid: this run has no code")?;
            let who = x.asked_by.clone().unwrap_or_else(|| x.started_by.clone());
            let msg = commit_message(s, &x);
            Ok((x, code::target(s, &who, &r)?, msg))
        })
    })
    .await?;
    let r = x.repo.clone().unwrap_or_else(|| unreachable!());
    let branch = branch_for(&x);
    code::push(&t, &r, &branch, &msg, &changes)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(json!({"branch": branch})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/v1/sandboxes/providers",
            get(get_providers).post(post_connect),
        )
        .route(
            "/v1/sandboxes/providers/{id}",
            post(post_update).delete(delete_provider),
        )
        .route("/v1/sandboxes/check", post(post_check))
        .route("/v1/sandboxes/reserve", post(post_reserve))
        .route("/v1/sandboxes", get(get_list))
        .route("/v1/sandboxes/{id}/stop", post(post_stop))
        .route("/v1/sandboxes/{id}/extend", post(post_extend))
        .route("/v1/sandboxes/node", post(post_node))
        .route("/v1/sandboxes/claim", post(post_claim))
        .route("/v1/sandboxes/{id}/alive", post(post_alive))
        .route("/v1/sandboxes/{id}/code", get(get_code))
        .route("/v1/sandboxes/{id}/push", post(post_push))
}
