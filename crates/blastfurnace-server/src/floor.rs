// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forge Floor (feature `floor`) over HTTP, for clients that keep no
//! replica (the web client): every agent run the caller can see, the runs
//! waiting for their review, and the ops that start, control and review
//! runs.
//!
//! Runs are signed events, and the server never signs for a person. So the
//! routes that change something answer `sign`: the ops to sign with the
//! caller's own device, in order, and send to `POST /v1/events`. Apps with a
//! replica use the client actions (`runs`, `run_control`, `agent_start`,
//! `run_review`, `review_inbox`), which do the same and sign themselves.

use crate::{auth, blocking, ApiResult, Shared};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::{CheckInput, FloorPlan, FloorQuery};
use serde::Deserialize;
use serde_json::{json, Value};

/// The answer for a plan: what it says, and the ops to sign.
pub(crate) fn signable(plan: FloorPlan) -> Value {
    let mut out = plan.out;
    out["sign"] = json!(plan
        .ops
        .iter()
        .map(|op| json!({ "space": plan.space, "op": op }))
        .collect::<Vec<_>>());
    out
}

/// "here" is the caller's own device.
fn here(node: Option<String>, device: &str) -> Option<String> {
    match node.as_deref() {
        Some("here") => Some(device.to_string()),
        _ => node,
    }
}

async fn list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<FloorQuery>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mut q = q;
    q.node = here(q.node, &a.device);
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let runs = s.floor_runs(&a.account, &q)?;
                let next = (runs.len() as i64 == q.limit.unwrap_or(50).clamp(1, 200))
                    .then(|| runs.last().map(|r| r.seq))
                    .flatten();
                Ok(json!({ "runs": runs, "next_before": next }))
            })
        })
        .await?,
    ))
}

async fn inbox(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(json!({ "runs": s.review_inbox(&a.account)? }))))
            .await?,
    ))
}

#[derive(Deserialize)]
struct ControlB {
    #[serde(rename = "do")]
    what: String,
    #[serde(default)]
    node: Option<String>,
}

async fn control(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(run): Path<String>,
    Json(b): Json<ControlB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let node = here(b.node, &a.device);
    if let Some(sb) = b.sandbox {
        let s2 = srv.clone();
        blocking(move || crate::sandboxes::manager::offer(&s2)).await?;
        let bot = srv.bot.key.public().id();
        return Ok(Json(
            blocking(move || {
                srv.with_store(|s| {
                    let want = crate::sandboxes::StartIn {
                        space: b.space.clone(),
                        ask: Some(b.ask.clone()),
                        agents: b.agents.clone(),
                        sandbox: sb,
                        repo: b.repo,
                        branch: b.branch,
                        commission: b.commission.clone(),
                    };
                    // Checked first: a reservation is only made for a start
                    // that can happen.
                    s.plan_agent_start(&a.account, &b.space, &b.ask, &b.agents, Some(&bot), b.title.as_deref(),
                                       b.post.as_deref(), b.commission.as_deref())?;
                    let (node, runs) = crate::sandboxes::reserve(s, &a.account, &want, &bot, blastfurnace_proto::now_ms())?;
                    s.plan_agent_start(&a.account, &b.space, &b.ask, &b.agents, Some(&node), b.title.as_deref(),
                                       b.post.as_deref(), b.commission.as_deref())?
                        .with_runs(&runs)
                        .map(signable)
                })
            })
            .await?,
        ));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_run_control(&a.account, &run, &b.what, node.as_deref())
                    .map(signable)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct ReviewB {
    verdict: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    at: Option<blastfurnace_proto::ReviewAt>,
}

async fn review(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(run): Path<String>,
    Json(b): Json<ReviewB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_run_review(&a.account, &run, &b.verdict, b.note.as_deref(), b.at)
                    .map(signable)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct StartB {
    space: String,
    ask: String,
    agents: Vec<String>,
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    post: Option<String>,
    /// The commission the runs join (feature `commissions`).
    #[serde(default)]
    commission: Option<String>,
    /// A sandbox of its own for each run (feature `sandboxes`), in place
    /// of `node`.
    #[serde(default)]
    sandbox: Option<crate::sandboxes::SandboxIn>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

async fn start(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<StartB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let node = here(b.node, &a.device);
    if let Some(sb) = b.sandbox {
        let s2 = srv.clone();
        blocking(move || crate::sandboxes::manager::offer(&s2)).await?;
        let bot = srv.bot.key.public().id();
        return Ok(Json(
            blocking(move || {
                srv.with_store(|s| {
                    let want = crate::sandboxes::StartIn {
                        space: b.space.clone(),
                        ask: Some(b.ask.clone()),
                        agents: b.agents.clone(),
                        sandbox: sb,
                        repo: b.repo,
                        branch: b.branch,
                        commission: b.commission.clone(),
                    };
                    // Checked first: a reservation is only made for a start
                    // that can happen.
                    s.plan_agent_start(&a.account, &b.space, &b.ask, &b.agents, Some(&bot), b.title.as_deref(),
                                       b.post.as_deref(), b.commission.as_deref())?;
                    let (node, runs) = crate::sandboxes::reserve(s, &a.account, &want, &bot, blastfurnace_proto::now_ms())?;
                    s.plan_agent_start(&a.account, &b.space, &b.ask, &b.agents, Some(&node), b.title.as_deref(),
                                       b.post.as_deref(), b.commission.as_deref())?
                        .with_runs(&runs)
                        .map(signable)
                })
            })
            .await?,
        ));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_agent_start(
                    &a.account,
                    &b.space,
                    &b.ask,
                    &b.agents,
                    node.as_deref(),
                    b.title.as_deref(),
                    b.post.as_deref(),
                    b.commission.as_deref(),
                )
                .map(signable)
            })
        })
        .await?,
    ))
}

/// `GET /v1/runs/{id}/checks`: the run's checks, each verified against
/// its signed event, and the verdict (feature `run.checks`).
async fn checks(State(srv): State<Shared>, h: HeaderMap, Path(run): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(json!(s.run_checks(&a.account, &run)?)))).await?,
    ))
}

/// `POST /v1/runs/{id}/checks`: the `run_check` op to sign with the
/// caller's device (the run's agent, its node, or who asked).
async fn record_check(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(run): Path<String>,
    Json(b): Json<CheckInput>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_run_check(&a.account, &a.device, &run, b)
                    .map(signable)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/runs", get(list))
        .route("/v1/runs/{id}/control", post(control))
        .route("/v1/runs/{id}/review", post(review))
        .route("/v1/runs/{id}/checks", get(checks).post(record_check))
        .route("/v1/agents/start", post(start))
        .route("/v1/reviews/inbox", get(inbox))
}
