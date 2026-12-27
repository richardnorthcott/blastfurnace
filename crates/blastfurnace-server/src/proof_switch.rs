// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which threads get blockchain proofs (feature `anchoring.switches`,
//! spec §11.9).
//!
//! The nearest setting wins: a desk's section (The Counter, The
//! Forecourt), then its space, then the server's default (`marked`: the
//! threads someone marks, as before the switches). A space's changes are
//! signed events (`anchoring_set`); the server's are kept here and in the
//! audit log. None is ever forgotten, so an answer and an export can say
//! why a stretch has no proofs.
//!
//! With `all`, [`auto_mark`] snapshots each thread that changed, just
//! before a destination publishes.

use crate::anchor::Db;
use crate::db;
use anyhow::{ensure, Result};
use blastfurnace_engine::{AnchoringSwitch, Store};
use blastfurnace_proto::{anchor, now_ms, ProofMode, ProofSection};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_anchor_defaults(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    mode TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL
);
-- Which events make up each thread, as `Store::thread_events` finds them
-- by reading the whole log: filled in the log's order, only while some
-- space asks for every thread.
CREATE TABLE IF NOT EXISTS srv_thread_events(
    post TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY(post, seq)
) WITHOUT ROWID;
"#;

/// How far `srv_thread_events` has read the log.
const CURSOR: &str = "thread_events_upto";
/// Events read, and threads snapshotted, before the store is let go.
const CHUNK: i64 = 5_000;
const CHUNK_THREADS: usize = 200;

/// What holds for a thread, and who set it where.
#[derive(Debug, Clone, PartialEq)]
pub struct Effective {
    pub mode: ProofMode,
    /// `server`, `space`, `counter` or `forecourt`.
    pub set_on: &'static str,
    /// `None`: nobody ever changed the server's default.
    pub by: Option<String>,
    pub at: Option<i64>,
    pub note: String,
    /// The signed event that set it (not for the server's default).
    pub event: Option<String>,
}

/// A change of the server's default.
struct ServerSwitch {
    mode: ProofMode,
    by: String,
    at: i64,
}

fn server_switches(s: &Store) -> Result<Vec<ServerSwitch>> {
    let mut st = s
        .conn()
        .prepare_cached("SELECT mode, by, at FROM srv_anchor_defaults ORDER BY id")?;
    let v = st
        .query_map([], |r| {
            Ok(ServerSwitch {
                mode: ProofMode::parse(&r.get::<_, String>(0)?).unwrap_or_default(),
                by: r.get(1)?,
                at: r.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// The server's default.
pub fn default_mode(s: &Store) -> Result<ProofMode> {
    Ok(server_switches(s)?
        .last()
        .map(|d| d.mode)
        .unwrap_or_default())
}

/// Changes the server's default (the caller checked for a server admin,
/// and writes the audit line).
pub fn set_default(s: &Store, actor: &str, mode: ProofMode) -> Result<()> {
    if default_mode(s)? != mode {
        s.conn().execute(
            "INSERT INTO srv_anchor_defaults(mode, by, at) VALUES (?1, ?2, ?3)",
            params![mode.as_str(), actor, now_ms()],
        )?;
    }
    Ok(())
}

/// The part of its space a thread is in: a desk's ticket is on The
/// Counter until it is made public on The Forecourt.
pub fn section_of(s: &Store, post: &str) -> Result<Option<ProofSection>> {
    let public: Option<bool> = s
        .conn()
        .query_row(
            "SELECT public FROM srv_tickets WHERE post = ?1 LIMIT 1",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    Ok(public.map(|p| {
        if p {
            ProofSection::Forecourt
        } else {
            ProofSection::Counter
        }
    }))
}

fn resolve(
    server: &[ServerSwitch],
    space: &[AnchoringSwitch],
    section: Option<ProofSection>,
) -> Effective {
    let last = |sec: Option<ProofSection>| {
        space
            .iter()
            .rev()
            .find(|x| x.section == sec)
            .and_then(|x| x.mode.map(|m| (x, m)))
    };
    if let Some((x, mode)) = section.and_then(|_| last(section)).or_else(|| last(None)) {
        return Effective {
            mode,
            set_on: x.section.map_or("space", ProofSection::as_str),
            by: Some(x.by.clone()),
            at: Some(x.at),
            note: x.note.clone(),
            event: Some(x.event.clone()),
        };
    }
    let d = server.last();
    Effective {
        mode: d.map(|d| d.mode).unwrap_or_default(),
        set_on: "server",
        by: d.map(|d| d.by.clone()),
        at: d.map(|d| d.at),
        note: String::new(),
        event: None,
    }
}

/// What holds in a space, or in one section of it.
pub fn of_space(s: &Store, space: &str, section: Option<ProofSection>) -> Result<Effective> {
    Ok(resolve(
        &server_switches(s)?,
        &s.anchoring_switches(space)?,
        section,
    ))
}

/// What holds for a thread.
pub fn of_post(s: &Store, space: &str, post: &str) -> Result<Effective> {
    of_space(s, space, section_of(s, post)?)
}

fn who(s: &Store, account: &str) -> Value {
    s.person(account)
        .ok()
        .and_then(|p| serde_json::to_value(p).ok())
        .unwrap_or_else(|| json!({ "id": account }))
}

impl Effective {
    pub fn json(&self, s: &Store) -> Value {
        json!({
            "mode": self.mode.as_str(), "set_on": self.set_on,
            "by": self.by.as_deref().map(|b| who(s, b)), "at": self.at,
            "note": self.note, "event": self.event,
        })
    }

    /// Why a thread has no proof, in words.
    pub fn why_off(&self, s: &Store) -> String {
        let place = match self.set_on {
            "counter" => "for The Counter",
            "forecourt" => "for The Forecourt",
            "space" => "for this space",
            _ => "on this server unless a space turns them on",
        };
        let by = self
            .by
            .as_deref()
            .and_then(|b| s.person(b).ok())
            .map(|p| format!(", set by @{}", p.handle))
            .unwrap_or_default();
        let on = self
            .at
            .and_then(|t| jiff::Timestamp::from_millisecond(t).ok())
            .map(|t| format!(" on {}", t.strftime("%Y-%m-%d")))
            .unwrap_or_default();
        format!("blockchain proofs are off {place}{by}{on}")
    }
}

/// Refuses a new snapshot where proofs are off.
pub fn ensure_on(s: &Store, space: &str, post: &str) -> Result<()> {
    let e = of_post(s, space, post)?;
    ensure!(e.mode != ProofMode::Off, "conflict: {}", e.why_off(s));
    Ok(())
}

/// Every change that ever held for a thread's section, its space or the
/// server, newest first.
fn history(s: &Store, space: &str, only: Option<Option<ProofSection>>) -> Result<Vec<Value>> {
    let mut v: Vec<(i64, Value)> = vec![];
    for d in server_switches(s)? {
        v.push((
            d.at,
            json!({"on": "server", "mode": d.mode.as_str(), "by": who(s, &d.by), "at": d.at, "note": "", "event": null}),
        ));
    }
    for x in s.anchoring_switches(space)? {
        if x.section.is_some() && only.is_some_and(|o| o != x.section) {
            continue;
        }
        v.push((
            x.at,
            json!({"on": x.section.map_or("space", ProofSection::as_str), "mode": x.mode.map_or("default", ProofMode::as_str),
                   "by": who(s, &x.by), "at": x.at, "note": x.note, "event": x.event}),
        ));
    }
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    Ok(v.into_iter().map(|x| x.1).collect())
}

/// What `GET /v1/anchor` adds for a thread: what holds now, and every
/// change that bears on it.
pub fn for_post(s: &Store, space: &str, post: &str) -> Result<(Value, Vec<Value>)> {
    let section = section_of(s, post)?;
    let mut now = of_space(s, space, section)?.json(s);
    now["section"] = json!(section.map(ProofSection::as_str));
    Ok((now, history(s, space, Some(section))?))
}

/// What a `.bfproof` carries about the switches: the space's signed
/// changes with the keys that signed them, and the server's own record.
pub fn for_export(s: &Store, space: &str, post: &str) -> Result<Value> {
    let section = section_of(s, post)?;
    let mut signed = vec![];
    let mut keys = serde_json::Map::new();
    for x in s.anchoring_switches(space)? {
        if x.section.is_some() && x.section != section {
            continue;
        }
        let j: Option<String> = s
            .conn()
            .query_row("SELECT json FROM events WHERE id = ?1", [&x.event], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(j) = j else { continue };
        let v: Value = serde_json::from_str(&j)?;
        if let Some(dev) = v["event"]["device"].as_str() {
            if let Some(d) = s.device(dev)? {
                keys.insert(
                    dev.to_string(),
                    json!({"account": d.account, "public": d.public, "revoked": d.revoked}),
                );
            }
        }
        signed.push(v);
    }
    let server: Vec<Value> = server_switches(s)?
        .iter()
        .map(|d| json!({"mode": d.mode.as_str(), "by": d.by, "at": d.at}))
        .collect();
    let e = of_space(s, space, section)?;
    Ok(json!({
        "space": space, "section": section.map(ProofSection::as_str),
        "now": {"mode": e.mode.as_str(), "set_on": e.set_on},
        "signed": signed, "keys": keys, "server": server,
    }))
}

/// A space's switches, for its members: `GET /v1/anchor/settings`.
pub fn settings(s: &Store, account: &str, space: &str) -> Result<Value> {
    ensure!(
        s.role(space, account)?.is_some() || db::is_admin(s, account)?,
        "not found"
    );
    let changes = s.anchoring_switches(space)?;
    let own = |sec: Option<ProofSection>| {
        changes
            .iter()
            .rev()
            .find(|x| x.section == sec)
            .and_then(|x| x.mode)
            .map(ProofMode::as_str)
    };
    let mut space_now = of_space(s, space, None)?.json(s);
    space_now["own"] = json!(own(None));
    let desk: Option<String> = s
        .conn()
        .query_row(
            "SELECT config FROM srv_desks WHERE space = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?;
    let mut sections = serde_json::Map::new();
    if desk.is_some() {
        for sec in [ProofSection::Counter, ProofSection::Forecourt] {
            let mut v = of_space(s, space, Some(sec))?.json(s);
            v["own"] = json!(own(Some(sec)));
            sections.insert(sec.as_str().into(), v);
        }
    }
    let one = |sql: &str| -> Result<i64> { Ok(s.conn().query_row(sql, [space], |r| r.get(0))?) };
    let cfg = crate::anchor::config(s)?;
    Ok(json!({
        "space": space,
        "can_set": s.can(account, space, "manage.space")?,
        "server_default": default_mode(s)?.as_str(),
        "settings": space_now,
        "sections": sections,
        "history": history(s, space, None)?,
        "threads": {
            "all": one("SELECT COUNT(*) FROM posts WHERE space = ?1 AND deleted = 0")?,
            "with_proof": one("SELECT COUNT(DISTINCT l.post) FROM srv_anchor_leaves l
                JOIN srv_anchor_receipts r ON r.batch = l.batch
                JOIN srv_anchor_publications p ON p.request_id = r.request_id
                WHERE l.space = ?1 AND p.state IN ('submitted', 'confirmed', 'finalized')")?,
            "waiting": one("SELECT COUNT(DISTINCT l.post) FROM srv_anchor_leaves l WHERE l.space = ?1 AND l.error IS NULL
                AND NOT EXISTS (SELECT 1 FROM srv_anchor_receipts r JOIN srv_anchor_publications p ON p.request_id = r.request_id
                    WHERE r.batch = l.batch AND p.state IN ('submitted', 'confirmed', 'finalized'))")?,
        },
        // Without a provider nothing reaches a chain, whatever the switch.
        "chains": cfg.chains().iter().map(|c| json!({
            "network_id": format!("{}:{}", c.chain, c.network), "ready": c.ready(),
        })).collect::<Vec<_>>(),
    }))
}

// MARK: every thread

/// Looks up what holds for many threads, reading each space's switches
/// once.
pub struct Lookup {
    server: Vec<ServerSwitch>,
    spaces: HashMap<String, Vec<AnchoringSwitch>>,
}

impl Lookup {
    pub fn new(s: &Store) -> Result<Self> {
        Ok(Lookup {
            server: server_switches(s)?,
            spaces: HashMap::new(),
        })
    }
    pub fn mode(&mut self, s: &Store, space: &str, post: &str) -> Result<ProofMode> {
        if !self.spaces.contains_key(space) {
            self.spaces
                .insert(space.into(), s.anchoring_switches(space)?);
        }
        let x = &self.spaces[space];
        // Only a space with a section of its own needs to know the thread's.
        let section = if x.iter().any(|c| c.section.is_some()) {
            section_of(s, post)?
        } else {
            None
        };
        Ok(resolve(&self.server, x, section).mode)
    }
    fn any_all(&self, space: &[AnchoringSwitch]) -> bool {
        [
            None,
            Some(ProofSection::Counter),
            Some(ProofSection::Forecourt),
        ]
        .into_iter()
        .any(|sec| resolve(&self.server, space, sec).mode == ProofMode::All)
    }
}

/// The spaces with `all` somewhere in them. A space another company hosts
/// is left to its host.
fn spaces_with_all(s: &Store) -> Result<Vec<String>> {
    let look = Lookup::new(s)?;
    let mut st = s.conn().prepare("SELECT id FROM spaces")?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = vec![];
    for id in ids {
        if look.any_all(&s.anchoring_switches(&id)?)
            && crate::federation::replica_link(s, &id)?.is_none()
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// Reads the next events into `srv_thread_events`; the seq it got to, and
/// whether that is the end of the log. The same rule as
/// `Store::thread_events`: a comment never changes its post, so what is
/// read once stays right.
fn read_on(s: &Store, end: i64) -> Result<bool> {
    let from: i64 = s
        .meta_get(CURSOR)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if from >= end {
        return Ok(true);
    }
    let to = (from + CHUNK).min(end);
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "WITH e AS MATERIALIZED (
            SELECT seq, json_extract(json, '$.event.op.post') AS post,
                   json_extract(json, '$.event.op.from_post') AS from_post,
                   json_extract(json, '$.event.op.new_post') AS new_post,
                   json_extract(json, '$.event.op.target') AS target,
                   json_extract(json, '$.event.op.comment') AS comment
            FROM events WHERE seq > ?1 AND seq <= ?2)
         INSERT OR IGNORE INTO srv_thread_events(post, seq)
            SELECT p.id, e.seq FROM e JOIN posts p ON p.id IN (e.post, e.from_post, e.new_post, e.target)
            UNION SELECT c.post, e.seq FROM e JOIN comments c ON c.id IN (e.comment, e.target)",
        params![from, to],
    )?;
    s.meta_set(CURSOR, &to.to_string())?;
    tx.commit()?;
    Ok(to >= end)
}

/// Snapshots every thread that changed since its last snapshot, where the
/// switch says `all`. The store is let go between steps, so posting
/// doesn't wait. Returns how many.
pub fn auto_mark(srv: &impl Db) -> Result<usize> {
    let (spaces, upto) = srv.with(|s| Ok((spaces_with_all(s)?, s.last_seq()?)))?;
    if spaces.is_empty() {
        return Ok(0);
    }
    while !srv.with(|s| read_on(s, upto))? {}
    let mut made = 0;
    for space in &spaces {
        let todo: Vec<String> = srv.with(|s| {
            let mut st = s.conn().prepare(
                "SELECT id FROM posts p WHERE space = ?1 AND deleted = 0
                 AND (SELECT max(seq) FROM srv_thread_events WHERE post = p.id)
                     > coalesce((SELECT max(upto_seq) FROM srv_anchor_leaves WHERE post = p.id), 0)",
            )?;
            let v = st
                .query_map([space], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })?;
        for some in todo.chunks(CHUNK_THREADS) {
            made += srv.with(|s| snapshot(s, space, some, upto))?;
        }
    }
    if made > 0 {
        srv.with(|s| {
            db::audit(
                s,
                "server",
                "anchor_marked",
                &format!("{made} threads at {upto} (proofs on for every thread)"),
            )
        })?;
    }
    Ok(made)
}

fn snapshot(s: &Store, space: &str, posts: &[String], upto: i64) -> Result<usize> {
    // Looked up again: a switch may have changed since the round began.
    let mut look = Lookup::new(s)?;
    let tx = s.conn().unchecked_transaction()?;
    let mut n = 0;
    {
        let mut ids = tx.prepare(
            "SELECT e.id FROM srv_thread_events t JOIN events e ON e.seq = t.seq
             WHERE t.post = ?1 AND t.seq <= ?2 ORDER BY t.seq",
        )?;
        let mut add = tx.prepare(
            "INSERT OR IGNORE INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'server', ?6)",
        )?;
        for post in posts {
            if look.mode(s, space, post)? != ProofMode::All {
                continue;
            }
            let ids: Vec<String> = ids
                .query_map(params![post, upto], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let th = anchor::thread_hash(&ids);
            let lf = anchor::leaf(post, upto, &th);
            n += add.execute(params![
                post,
                upto,
                space,
                hex::encode(th),
                hex::encode(lf),
                now_ms()
            ])?;
        }
    }
    tx.commit()?;
    Ok(n)
}
