// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Terminals (feature `terminals`): a shell on one of your own machines,
//! drawn by an app anywhere.
//!
//! The program runs on the machine, under its `blastfurnace worker` with
//! terminals turned on; the server only passes bytes between the two, in
//! memory. Nothing is written to disk and nothing is kept after a terminal
//! ends. Only the account that owns the machine may open one, and the first
//! terminal from each of its devices must be allowed at the machine itself
//! (the worker shows a code; `terminal_allow` there).
//!
//! The machine polls `GET /v1/terminals/node` for what to do (open,
//! input, resize, close) and answers with `POST …/{id}/answer` and
//! `POST …/{id}/output`. Apps call the rest.

use crate::{auth, blocking, ApiError, ApiResult, Shared};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The output kept for a terminal; older output is dropped (`truncated`).
const KEEP: usize = 1024 * 1024;
/// Input waiting for the machine, at most.
const MAX_INPUT: usize = 1024 * 1024;
/// One write, at most.
const MAX_WRITE: usize = 64 * 1024;
/// A machine that hasn't asked for this long isn't taking terminals.
const GONE: Duration = Duration::from_secs(60);
/// How long an ended terminal can still be read.
const LINGER: Duration = Duration::from_secs(600);
/// Open terminals per account.
const PER_ACCOUNT: usize = 16;

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    /// Waiting for the machine to answer.
    Opening,
    Approval(String),
    Refused(String),
    Open,
    Ended,
}

struct Term {
    account: String,
    node: String,
    from_device: String,
    from_name: String,
    run: Option<String>,
    title: String,
    cols: u16,
    rows: u16,
    phase: Phase,
    announced: bool,
    isolated: bool,
    can_write: bool,
    out: VecDeque<u8>,
    /// Bytes dropped from the front of `out`.
    base: u64,
    exit: Option<i32>,
    input: VecDeque<Vec<u8>>,
    input_bytes: usize,
    resize: Option<(u16, u16)>,
    close: bool,
    ended_at: Option<Instant>,
    created: Instant,
    /// Woken when output or the phase changes.
    changed: Arc<Notify>,
}

#[derive(Default)]
struct Relay {
    terms: HashMap<String, Term>,
    /// When each machine last asked, and how to wake its poll.
    nodes: HashMap<String, (Instant, Arc<Notify>)>,
}

static RELAY: LazyLock<Mutex<Relay>> = LazyLock::new(Default::default);

fn relay() -> std::sync::MutexGuard<'static, Relay> {
    RELAY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Relay {
    fn wake(&mut self, node: &str) {
        if let Some((_, n)) = self.nodes.get(node) {
            n.notify_one();
        }
    }

    fn tidy(&mut self) {
        let now = Instant::now();
        let gone: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, (t, _))| now.duration_since(*t) > GONE)
            .map(|(k, _)| k.clone())
            .collect();
        for t in self.terms.values_mut() {
            if gone.contains(&t.node) && t.phase != Phase::Ended {
                t.phase = Phase::Ended;
                t.ended_at = Some(now);
                t.changed.notify_waiters();
            }
        }
        for g in gone {
            self.nodes.remove(&g);
        }
        // Ended ones linger to be read; answers nobody collected go.
        self.terms.retain(|_, t| match t.phase {
            Phase::Ended => t.ended_at.is_none_or(|e| now.duration_since(e) < LINGER),
            Phase::Open => true,
            _ => now.duration_since(t.created) < Duration::from_secs(60),
        });
    }

    fn mine(&mut self, id: &str, account: &str) -> Result<&mut Term, ApiError> {
        match self.terms.get_mut(id) {
            Some(t) if t.account == account => Ok(t),
            _ => Err(ApiError(
                StatusCode::NOT_FOUND,
                "not found: no such terminal".into(),
            )),
        }
    }

    fn of_node(&mut self, id: &str, node: &str) -> Result<&mut Term, ApiError> {
        match self.terms.get_mut(id) {
            Some(t) if t.node == node => Ok(t),
            _ => Err(ApiError(
                StatusCode::NOT_FOUND,
                "not found: no such terminal".into(),
            )),
        }
    }
}

fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, format!("invalid: {msg}"))
}

fn row(id: &str, t: &Term) -> Value {
    json!({"id": id, "node": t.node, "title": t.title, "run": t.run,
           "running": t.phase == Phase::Open, "isolated": t.isolated, "can_write": t.can_write,
           "cols": t.cols, "rows": t.rows})
}

// MARK: apps

#[derive(Deserialize)]
struct OpenReq {
    node: String,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

/// `POST /v1/terminals {node, run?, cols?, rows?}` → `{id, state: "open",
/// isolated, can_write}` or `{state: "needs_approval", code}`.
async fn r_open(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<OpenReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (acct, node, me) = (a.account.clone(), b.node.clone(), a.device.clone());
    let (owned, name, is_agent) = blocking(move || {
        srv.with_store(|s| {
            let devs = s.devices_of(&acct)?;
            let owned = devs.iter().any(|d| d.id == node && !d.revoked);
            let name = devs
                .iter()
                .find(|d| d.id == me)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            let agent = s.account(&acct)?.is_some_and(|x| x.agent);
            Ok((owned, name, agent))
        })
    })
    .await?;
    if is_agent {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: agents can't open terminals".into(),
        ));
    }
    if !owned {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: terminals open only on your own machines".into(),
        ));
    }
    if b.node == a.device {
        return Err(bad("open a terminal on another machine than this one"));
    }
    let (cols, rows) = (
        b.cols.unwrap_or(80).clamp(10, 1000),
        b.rows.unwrap_or(25).clamp(4, 500),
    );
    let id = format!(
        "term_{}",
        crate::db::random_token().get(..24).unwrap_or("x")
    );
    let changed = Arc::new(Notify::new());
    {
        let mut r = relay();
        r.tidy();
        if !r.nodes.contains_key(&b.node) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "unavailable: that machine isn't taking terminals now; start `blastfurnace worker` there with terminals=on".into(),
            ));
        }
        let open = r
            .terms
            .values()
            .filter(|t| t.account == a.account && t.phase != Phase::Ended)
            .count();
        if open >= PER_ACCOUNT {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                format!("too many: at most {PER_ACCOUNT} open terminals; close one first"),
            ));
        }
        r.terms.insert(
            id.clone(),
            Term {
                account: a.account.clone(),
                node: b.node.clone(),
                from_device: a.device.clone(),
                from_name: name,
                run: b.run.clone(),
                title: String::new(),
                cols,
                rows,
                phase: Phase::Opening,
                announced: false,
                isolated: false,
                can_write: true,
                out: VecDeque::new(),
                base: 0,
                exit: None,
                input: VecDeque::new(),
                input_bytes: 0,
                resize: None,
                close: false,
                ended_at: None,
                created: Instant::now(),
                changed: changed.clone(),
            },
        );
        r.wake(&b.node);
    }
    // The machine answers within a poll.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let wait = changed.notified();
        {
            let mut r = relay();
            let t = r.terms.get(&id).map(|t| t.phase.clone());
            match t {
                Some(Phase::Open) => {
                    let t = &r.terms[&id];
                    return Ok(Json(
                        json!({"id": id, "state": "open", "isolated": t.isolated, "can_write": t.can_write, "title": t.title}),
                    ));
                }
                Some(Phase::Approval(code)) => {
                    r.terms.remove(&id);
                    return Ok(Json(json!({"state": "needs_approval", "code": code})));
                }
                Some(Phase::Refused(why)) => {
                    r.terms.remove(&id);
                    return Err(ApiError(StatusCode::FORBIDDEN, format!("forbidden: {why}")));
                }
                Some(Phase::Ended) | None => {
                    r.terms.remove(&id);
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "unavailable: that machine stopped taking terminals".into(),
                    ));
                }
                Some(Phase::Opening) if Instant::now() > deadline => {
                    r.terms.remove(&id);
                    return Err(ApiError(
                        StatusCode::GATEWAY_TIMEOUT,
                        "unavailable: that machine didn't answer; is its worker running?".into(),
                    ));
                }
                Some(Phase::Opening) => {}
            }
        }
        let _ = tokio::time::timeout(Duration::from_millis(500), wait).await;
    }
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    node: Option<String>,
}

/// `GET /v1/terminals?node=`: your terminals.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mut r = relay();
    r.tidy();
    let mut v: Vec<Value> = r
        .terms
        .iter()
        .filter(|(_, t)| {
            t.account == a.account
                && matches!(t.phase, Phase::Open | Phase::Ended)
                && q.node.as_ref().is_none_or(|n| *n == t.node)
        })
        .map(|(id, t)| row(id, t))
        .collect();
    v.sort_by(|x, y| x["id"].as_str().cmp(&y["id"].as_str()));
    Ok(Json(json!(v)))
}

#[derive(Deserialize)]
struct ReadQ {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    wait: Option<u64>,
}

/// `GET /v1/terminals/{id}/output?after=&wait=` → `{data, next, truncated,
/// running, exit}`; waits up to `wait` seconds (20 at most) for output.
async fn r_read(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ReadQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let deadline = Instant::now() + Duration::from_secs(q.wait.unwrap_or(15).min(20));
    loop {
        let changed = {
            let mut r = relay();
            let t = r.mine(&id, &a.account)?;
            let end = t.base + t.out.len() as u64;
            let running = t.phase == Phase::Open;
            if end > q.after || !running || Instant::now() >= deadline {
                let from = q.after.max(t.base).min(end);
                let skip = (from - t.base) as usize;
                let data: Vec<u8> = t.out.iter().skip(skip).copied().collect();
                return Ok(Json(json!({
                    "data": b64().encode(&data), "next": end,
                    "truncated": q.after < t.base, "running": running, "exit": t.exit,
                })));
            }
            t.changed.clone()
        };
        let _ = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            changed.notified(),
        )
        .await;
    }
}

/// `POST /v1/terminals/{id}/input {data}`: bytes for the program (base64).
async fn r_write(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let data = b64()
        .decode(b["data"].as_str().unwrap_or(""))
        .map_err(|_| bad("data is base64"))?;
    if data.len() > MAX_WRITE {
        return Err(bad("at most 64 KB at a time"));
    }
    let mut r = relay();
    let t = r.mine(&id, &a.account)?;
    if t.phase != Phase::Open {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "conflict: this terminal has ended".into(),
        ));
    }
    if !t.can_write {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: this terminal only shows output".into(),
        ));
    }
    if t.input_bytes + data.len() > MAX_INPUT {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "busy: the machine hasn't taken the earlier input yet".into(),
        ));
    }
    t.input_bytes += data.len();
    t.input.push_back(data);
    let node = t.node.clone();
    r.wake(&node);
    Ok(Json(json!({"ok": true})))
}

/// `POST /v1/terminals/{id}/resize {cols, rows}`.
async fn r_resize(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let cols = b["cols"]
        .as_u64()
        .ok_or_else(|| bad("cols"))?
        .clamp(10, 1000) as u16;
    let rows = b["rows"].as_u64().ok_or_else(|| bad("rows"))?.clamp(4, 500) as u16;
    let mut r = relay();
    let t = r.mine(&id, &a.account)?;
    t.cols = cols;
    t.rows = rows;
    t.resize = Some((cols, rows));
    let node = t.node.clone();
    r.wake(&node);
    Ok(Json(json!({"ok": true})))
}

/// `DELETE /v1/terminals/{id}`: ends the program.
async fn r_close(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mut r = relay();
    let t = r.mine(&id, &a.account)?;
    t.close = true;
    let node = t.node.clone();
    r.wake(&node);
    Ok(Json(json!({"ok": true})))
}

// MARK: the machine

#[derive(Deserialize)]
struct PollQ {
    #[serde(default)]
    wait: Option<u64>,
}

/// What the machine is asked to do now, emptying the queues.
fn work_for(r: &mut Relay, node: &str) -> Value {
    let (mut open, mut input, mut resize, mut close) = (vec![], vec![], vec![], vec![]);
    for (id, t) in r.terms.iter_mut().filter(|(_, t)| t.node == node) {
        if !t.announced && t.phase == Phase::Opening {
            t.announced = true;
            open.push(
                json!({"id": id, "from_device": t.from_device, "from_name": t.from_name,
                             "run": t.run, "cols": t.cols, "rows": t.rows}),
            );
        }
        if t.phase == Phase::Open {
            while let Some(d) = t.input.pop_front() {
                t.input_bytes -= d.len();
                input.push(json!({"id": id, "data": b64().encode(&d)}));
            }
            if let Some((c, rw)) = t.resize.take() {
                resize.push(json!({"id": id, "cols": c, "rows": rw}));
            }
        }
        if t.close {
            t.close = false;
            close.push(json!(id));
        }
    }
    json!({"open": open, "input": input, "resize": resize, "close": close})
}

fn empty(v: &Value) -> bool {
    ["open", "input", "resize", "close"]
        .iter()
        .all(|k| v[k].as_array().is_none_or(|a| a.is_empty()))
}

/// `GET /v1/terminals/node?wait=`: what this machine (the session's device)
/// should do; waits up to `wait` seconds (25 at most).
async fn r_node(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<PollQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let deadline = Instant::now() + Duration::from_secs(q.wait.unwrap_or(25).min(25));
    loop {
        let wake = {
            let mut r = relay();
            let n = r
                .nodes
                .entry(a.device.clone())
                .or_insert_with(|| (Instant::now(), Arc::new(Notify::new())));
            n.0 = Instant::now();
            let wake = n.1.clone();
            let v = work_for(&mut r, &a.device);
            if !empty(&v) || Instant::now() >= deadline {
                return Ok(Json(v));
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

/// `POST /v1/terminals/{id}/answer {state: open|needs_approval|refused,
/// code?, reason?, isolated?, can_write?, title?}` (the machine).
async fn r_answer(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mut r = relay();
    let t = r.of_node(&id, &a.device)?;
    if t.phase != Phase::Opening {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "conflict: already answered".into(),
        ));
    }
    let short = |k: &str| -> String { b[k].as_str().unwrap_or("").chars().take(200).collect() };
    t.phase = match b["state"].as_str() {
        Some("open") => {
            t.isolated = b["isolated"].as_bool().unwrap_or(false);
            t.can_write = b["can_write"].as_bool().unwrap_or(true);
            t.title = short("title");
            Phase::Open
        }
        Some("needs_approval") => {
            let code = short("code");
            if code.len() < 6 {
                return Err(bad("a code of at least 6 characters"));
            }
            Phase::Approval(code)
        }
        Some("refused") => Phase::Refused(short("reason")),
        _ => return Err(bad("state is open, needs_approval or refused")),
    };
    t.changed.notify_waiters();
    Ok(Json(json!({"ok": true})))
}

/// `POST /v1/terminals/{id}/output {data, running?, exit?}` (the machine).
async fn r_output(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let data = b64()
        .decode(b["data"].as_str().unwrap_or(""))
        .map_err(|_| bad("data is base64"))?;
    if data.len() > 4 * MAX_WRITE {
        return Err(bad("at most 256 KB at a time"));
    }
    let mut r = relay();
    let t = r.of_node(&id, &a.device)?;
    t.out.extend(data);
    while t.out.len() > KEEP {
        let drop = t.out.len() - KEEP;
        t.out.drain(..drop);
        t.base += drop as u64;
    }
    if b["running"] == false && t.phase != Phase::Ended {
        t.phase = Phase::Ended;
        t.exit = b["exit"].as_i64().map(|x| x as i32);
        t.ended_at = Some(Instant::now());
    }
    t.changed.notify_waiters();
    Ok(Json(json!({"ok": true})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/terminals", get(r_list).post(r_open))
        .route("/v1/terminals/node", get(r_node))
        .route("/v1/terminals/{id}", axum::routing::delete(r_close))
        .route("/v1/terminals/{id}/output", get(r_read).post(r_output))
        .route("/v1/terminals/{id}/input", post(r_write))
        .route("/v1/terminals/{id}/resize", post(r_resize))
        .route("/v1/terminals/{id}/answer", post(r_answer))
}
