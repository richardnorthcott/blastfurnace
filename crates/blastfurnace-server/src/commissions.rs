// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Commissions (feature `commissions`) over HTTP, for clients that keep no
//! replica. As in [`crate::floor`], the routes that change something answer
//! `sign`: the ops to sign with the caller's own device, in order, and send
//! to `POST /v1/events`. Who may do what is decided in the engine.
//!
//! Stopping (and resuming a stopped commission) takes two steps, so that no
//! run slips in between: the first answer's `sign` holds only the
//! commission's own event and `again: true`; send it and ask again for the
//! runs' events.

use crate::floor::signable;
use crate::{auth, blocking, ApiResult, Shared};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    commission: Option<String>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    status: Option<String>,
}

async fn list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let v = s.commissions(
                    &a.account,
                    q.space.as_deref(),
                    q.commission.as_deref(),
                    q.archived,
                    q.status.as_deref(),
                )?;
                Ok(json!({ "commissions": v }))
            })
        })
        .await?,
    ))
}

/// The `commission_set` to sign, to make a commission or change one.
async fn set(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| s.plan_commission(&a.account, &b).map(signable)))
            .await?,
    ))
}

#[derive(Deserialize)]
struct RunsB {
    runs: Vec<String>,
    #[serde(default)]
    on: Option<bool>,
}

async fn runs(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<RunsB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_commission_run(&a.account, &id, &b.runs, b.on.unwrap_or(true))
                    .map(signable)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct ControlB {
    #[serde(rename = "do")]
    what: String,
}

async fn control(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ControlB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let flag = s.plan_commission_flag(&a.account, &id, &b.what)?;
                if !flag.ops.is_empty() {
                    let mut out = signable(flag);
                    out["again"] = json!(true);
                    return Ok(out);
                }
                s.plan_commission_control(&a.account, &id, &b.what)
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
    runs: Option<Vec<String>>,
}

async fn review(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ReviewB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                s.plan_commission_review(
                    &a.account,
                    &id,
                    &b.verdict,
                    b.note.as_deref(),
                    b.runs.as_deref(),
                )
                .map(signable)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/commissions", get(list).post(set))
        .route("/v1/commissions/{id}/runs", post(runs))
        .route("/v1/commissions/{id}/control", post(control))
        .route("/v1/commissions/{id}/review", post(review))
}
