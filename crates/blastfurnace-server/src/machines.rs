// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Searching your other machines (feature `machines.search`): the relay.
//!
//! A machine that shares its search polls `POST /v1/machines/node` with a
//! signed offer; a device of the same account sends it sealed questions and
//! collects sealed answers. The server passes them on in memory and can read
//! neither. It keeps only each machine's offer and when it last asked, so a
//! sleeping machine can be named as asleep.
//!
//! The server is also one that asks, for runs its own AI answers
//! ([`for_run`]): only machines whose owner chose `jobs: server`, only for
//! runs that owner asked for, signed by the server's own device. Those
//! answers it does read.

use crate::{auth, blocking, ApiError, ApiResult, Server, Shared};
use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::machines::{open_answer, Ask, Jobs, Offer, Question, Sealed};
use blastfurnace_proto::{new_id, now_ms, PublicDeviceKey};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_machines(
    device TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    offer TEXT NOT NULL,
    seen_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_machines_account ON srv_machines(account);
"#;

/// A machine that hasn't asked for this long is taken to be asleep.
const GONE: Duration = Duration::from_secs(45);
/// How long a question and its answers are kept.
const KEEP: Duration = Duration::from_secs(120);
/// Questions an account may have open, and machines one may go to.
const PER_ACCOUNT: usize = 32;
const MAX_MACHINES: usize = 32;
/// Sealed sizes, base64: a question (its two signatures and keys are about
/// 8 KB) and an answer.
const MAX_ASK: usize = 64 * 1024;
const MAX_ANSWER: usize = 1024 * 1024;
/// How long the server's own AI waits for machines before it answers.
const RUN_WAIT: Duration = Duration::from_secs(12);

struct Open {
    account: String,
    from: String,
    created: Instant,
    /// Not taken by the machine yet.
    asks: HashMap<String, Sealed>,
    waiting: Vec<String>,
    answers: Vec<(String, Sealed)>,
    changed: Arc<Notify>,
}

#[derive(Default)]
struct Relay {
    open: HashMap<String, Open>,
    /// When each machine last asked, and how to wake its poll.
    nodes: HashMap<String, (Instant, Arc<Notify>)>,
}

static RELAY: LazyLock<Mutex<Relay>> = LazyLock::new(Default::default);

fn relay() -> std::sync::MutexGuard<'static, Relay> {
    let mut r = RELAY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    r.nodes.retain(|_, (t, _)| now.duration_since(*t) < GONE);
    r.open.retain(|_, o| now.duration_since(o.created) < KEEP);
    r
}

impl Relay {
    fn send(
        &mut self,
        id: String,
        account: &str,
        from: &str,
        asks: HashMap<String, Sealed>,
    ) -> Result<Arc<Notify>, ApiError> {
        if self.open.contains_key(&id) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "conflict: that question was already sent".into(),
            ));
        }
        if self.open.values().filter(|o| o.account == account).count() >= PER_ACCOUNT {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "too many: slow down; earlier searches are still open".into(),
            ));
        }
        let waiting: Vec<String> = asks.keys().cloned().collect();
        for w in &waiting {
            if let Some((_, n)) = self.nodes.get(w) {
                n.notify_one();
            }
        }
        let changed = Arc::new(Notify::new());
        self.open.insert(
            id,
            Open {
                account: account.into(),
                from: from.into(),
                created: Instant::now(),
                asks,
                waiting,
                answers: vec![],
                changed: changed.clone(),
            },
        );
        Ok(changed)
    }
}

fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, format!("invalid: {msg}"))
}

struct Machine {
    device: String,
    name: String,
    key: PublicDeviceKey,
    offer: Offer,
    seen_at: i64,
}

/// The account's machines that share their search (revoked ones left out).
fn machines(s: &Store, account: &str) -> Result<Vec<Machine>> {
    let mut st = s.conn().prepare(
        "SELECT m.device, m.offer, m.seen_at FROM srv_machines m WHERE m.account = ?1 ORDER BY m.device",
    )?;
    let rows = st
        .query_map([account], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for (device, offer, seen_at) in rows {
        let Some(d) = s.device(&device)? else {
            continue;
        };
        if d.revoked || d.account != account {
            continue;
        }
        if let (Ok(offer), Ok(key)) = (
            serde_json::from_str::<Offer>(&offer),
            PublicDeviceKey::from_b64(&d.public),
        ) {
            out.push(Machine {
                device,
                name: match offer.name.is_empty() {
                    true => d.name,
                    false => offer.name.clone(),
                },
                key,
                offer,
                seen_at,
            });
        }
    }
    Ok(out)
}

async fn person(srv: &Shared, h: &HeaderMap) -> Result<crate::Authed, ApiError> {
    let a = auth(srv, h).await?;
    let (s2, acct) = (srv.clone(), a.account.clone());
    let agent =
        blocking(move || s2.with_store(|s| Ok(s.account(&acct)?.is_some_and(|x| x.agent)))).await?;
    if agent {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: agent accounts have no machines to search".into(),
        ));
    }
    Ok(a)
}

/// `GET /v1/machines`: your machines that share their search.
async fn r_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = person(&srv, &h).await?;
    let acct = a.account.clone();
    let list = blocking(move || srv.with_store(|s| machines(s, &acct))).await?;
    let r = relay();
    Ok(Json(json!(list
        .iter()
        .map(|m| json!({
            "device": m.device, "name": m.name, "offer": m.offer, "seen_at": m.seen_at,
            "online": r.nodes.contains_key(&m.device),
        }))
        .collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct NodeB {
    offer: Offer,
    #[serde(default)]
    wait: Option<u64>,
}

/// `POST /v1/machines/node {offer, wait?}` (the machine): shares its search
/// and answers the questions waiting for it, `{asks: [{id, from, enc,
/// ct}]}`; waits up to `wait` seconds (20 at most).
async fn r_node(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NodeB>) -> ApiResult {
    let a = person(&srv, &h).await?;
    let (acct, me) = (a.account.clone(), a.device.clone());
    blocking(move || {
        srv.with_store(|s| {
            let d = s
                .device(&me)?
                .ok_or_else(|| anyhow::anyhow!("not found: no such device"))?;
            b.offer
                .verify(&PublicDeviceKey::from_b64(&d.public)?, now_ms())?;
            s.conn().execute(
                "INSERT INTO srv_machines(device, account, offer, seen_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(device) DO UPDATE SET account = excluded.account,
                    offer = excluded.offer, seen_at = excluded.seen_at",
                params![me, acct, serde_json::to_string(&b.offer)?, now_ms()],
            )?;
            Ok(())
        })
    })
    .await?;
    let deadline = Instant::now() + Duration::from_secs(b.wait.unwrap_or(20).min(20));
    loop {
        let wake = {
            let mut r = relay();
            let n = r
                .nodes
                .entry(a.device.clone())
                .or_insert_with(|| (Instant::now(), Arc::new(Notify::new())));
            n.0 = Instant::now();
            let wake = n.1.clone();
            let asks: Vec<Value> = r
                .open
                .iter_mut()
                .filter_map(|(id, o)| {
                    let s = o.asks.remove(&a.device)?;
                    Some(json!({"id": id, "from": o.from, "enc": s.enc, "ct": s.ct}))
                })
                .collect();
            if !asks.is_empty() || Instant::now() >= deadline {
                return Ok(Json(json!({"asks": asks})));
            }
            wake
        };
        let _ = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            wake.notified(),
        )
        .await;
    }
}

/// `DELETE /v1/machines/node` (the machine): stops sharing its search.
async fn r_off(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = person(&srv, &h).await?;
    let me = a.device.clone();
    blocking(move || {
        srv.with_store(|s| {
            s.conn()
                .execute("DELETE FROM srv_machines WHERE device = ?1", [me])?;
            Ok(())
        })
    })
    .await?;
    let mut r = relay();
    r.nodes.remove(&a.device);
    // Questions it hasn't taken get no answer.
    for o in r.open.values_mut() {
        if o.asks.remove(&a.device).is_some() {
            o.waiting.retain(|w| *w != a.device);
            o.changed.notify_waiters();
        }
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct To {
    device: String,
    #[serde(flatten)]
    sealed: Sealed,
}

#[derive(Deserialize)]
struct AskB {
    id: String,
    to: Vec<To>,
}

/// `POST /v1/machines/search {id, to: [{device, enc, ct}]}`: sends a sealed
/// question to machines of yours that are awake.
async fn r_ask(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AskB>) -> ApiResult {
    let a = person(&srv, &h).await?;
    if !b.id.starts_with("ms_") || b.id.len() != 27 {
        return Err(bad("id is ms_ and 24 hex digits"));
    }
    if b.to.is_empty() || b.to.len() > MAX_MACHINES {
        return Err(bad("to names 1 to 32 machines"));
    }
    if b.to
        .iter()
        .any(|t| t.sealed.ct.len() + t.sealed.enc.len() > MAX_ASK)
    {
        return Err(bad("that question is too long"));
    }
    let (s2, acct) = (srv.clone(), a.account.clone());
    let mine: Vec<String> = blocking(move || {
        s2.with_store(|s| Ok(machines(s, &acct)?.into_iter().map(|m| m.device).collect()))
    })
    .await?;
    if b.to.iter().any(|t| !mine.contains(&t.device)) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: only your own machines that share their search can be searched".into(),
        ));
    }
    let mut r = relay();
    let asks: HashMap<String, Sealed> =
        b.to.into_iter()
            .filter(|t| r.nodes.contains_key(&t.device))
            .map(|t| (t.device, t.sealed))
            .collect();
    let sent: Vec<String> = asks.keys().cloned().collect();
    r.send(b.id, &a.account, &a.device, asks)?;
    Ok(Json(json!({"sent": sent})))
}

#[derive(Deserialize)]
struct WaitQ {
    #[serde(default)]
    wait: Option<u64>,
}

/// `GET /v1/machines/search/{id}?wait=` → `{answers: [{device, enc, ct}],
/// waiting: [device]}`; waits up to `wait` seconds (20 at most) for more.
/// Each answer comes once.
async fn r_answers(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<WaitQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let deadline = Instant::now() + Duration::from_secs(q.wait.unwrap_or(10).min(20));
    loop {
        let changed = {
            let mut r = relay();
            let o = r
                .open
                .get_mut(&id)
                .filter(|o| o.from == a.device)
                .ok_or_else(|| {
                    ApiError(StatusCode::NOT_FOUND, "not found: no such search".into())
                })?;
            if !o.answers.is_empty() || o.waiting.is_empty() || Instant::now() >= deadline {
                let answers: Vec<Value> = std::mem::take(&mut o.answers)
                    .into_iter()
                    .map(|(d, s)| json!({"device": d, "enc": s.enc, "ct": s.ct}))
                    .collect();
                let waiting = o.waiting.clone();
                if waiting.is_empty() {
                    r.open.remove(&id);
                }
                return Ok(Json(json!({"answers": answers, "waiting": waiting})));
            }
            o.changed.clone()
        };
        // Woken early when an answer comes; looked at twice a second besides,
        // for one that came between the look and the wait.
        let _ = tokio::time::timeout(Duration::from_millis(500), changed.notified()).await;
    }
}

/// `POST /v1/machines/search/{id}/answer {enc, ct}` (the machine).
async fn r_answer(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Sealed>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if b.ct.len() + b.enc.len() > MAX_ANSWER {
        return Err(bad("an answer is 1 MB at most"));
    }
    let mut r = relay();
    let o = r
        .open
        .get_mut(&id)
        .filter(|o| o.waiting.contains(&a.device) && !o.asks.contains_key(&a.device))
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "not found: no such search".into()))?;
    o.waiting.retain(|w| *w != a.device);
    o.answers.push((a.device, b));
    o.changed.notify_waiters();
    Ok(Json(json!({"ok": true})))
}

/// What the asker's own machines know about a run the server's AI is about
/// to answer, as text for its prompt; empty when none shares with the
/// server, none is awake or nothing was found. Never fails the run.
pub(crate) async fn for_run(srv: &Server, account: &str, run: &str, ask: &str) -> String {
    let now = now_ms();
    let list: Vec<Machine> = srv
        .with_store(|s| {
            if s.account(account)?.is_none_or(|a| a.agent) {
                return Ok(vec![]);
            }
            machines(s, account)
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.offer.jobs == Jobs::Server && m.offer.verify(&m.key, now).is_ok())
        .collect();
    let id = new_id("ms");
    let me = srv.bot.key.public().id();
    let mut asks = HashMap::new();
    let mut seeds: HashMap<String, Vec<u8>> = HashMap::new();
    for m in &list {
        let q = Question {
            query: ask.chars().take(4000).collect(),
            any: true,
            kinds: vec![],
            limit: 5,
            name: None,
            agent: true,
            run: Some(run.into()),
        };
        if let Ok((sealed, seed)) = Ask::seal(&srv.bot.key, &m.offer, &id, q, now) {
            asks.insert(m.device.clone(), sealed);
            seeds.insert(m.device.clone(), seed);
        }
    }
    let changed = {
        let mut r = relay();
        asks.retain(|d, _| r.nodes.contains_key(d));
        if asks.is_empty() {
            return String::new();
        }
        match r.send(id.clone(), account, &me, asks) {
            Ok(c) => c,
            Err(_) => return String::new(),
        }
    };
    let deadline = Instant::now() + RUN_WAIT;
    loop {
        let done = relay().open.get(&id).is_none_or(|o| o.waiting.is_empty());
        if done || Instant::now() >= deadline {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(500), changed.notified()).await;
    }
    let answers = relay()
        .open
        .remove(&id)
        .map(|o| o.answers)
        .unwrap_or_default();
    let mut found = vec![];
    for (device, sealed) in answers {
        let Some(m) = list.iter().find(|m| m.device == device) else {
            continue;
        };
        match open_answer(&sealed, &seeds[&device], &id, &m.key, &me) {
            Ok(body) => found.push((m.name.clone(), body)),
            Err(e) => crate::report!("machines: an answer for run {run} didn't open: {e:#}"),
        }
    }
    blastfurnace_proto::machines::for_prompt(&found)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/machines", get(r_list))
        .route("/v1/machines/node", post(r_node).delete(r_off))
        .route("/v1/machines/search", post(r_ask))
        .route("/v1/machines/search/{id}", get(r_answers))
        .route("/v1/machines/search/{id}/answer", post(r_answer))
}
