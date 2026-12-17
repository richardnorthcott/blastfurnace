// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Weld's HTTP routes: Slack's (events, the `/weld` command, installs),
//! the signed server-to-server ones between a gateway and a company, and
//! the signed-in apps' ones.

use super::{company, gateway};
use crate::{auth, blocking, ApiError, ApiResult, Shared};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/weld", get(status))
        .route("/v1/weld/invites", post(invite))
        .route("/v1/weld/links", get(links))
        .route("/v1/weld/links/{id}", post(link_action))
        .route("/v1/admin/weld/requests", get(requests))
        .route("/v1/admin/weld/requests/{id}/accept", post(accept))
        .route("/v1/admin/weld/requests/{id}/decline", post(decline))
        .route("/v1/admin/weld/gateway", get(gateway_get).put(gateway_put))
        .route("/v1/admin/weld/gateway/installs", post(gateway_install))
        .route("/v1/weld/slack/events", post(slack_events))
        .route("/v1/weld/slack/commands", post(slack_command))
        .route("/v1/weld/slack/install", get(slack_install))
        .route("/v1/weld/slack/oauth", get(slack_oauth))
        .route("/v1/weld/gateway/{op}", post(s2s_gateway))
        .route("/v1/weld/company/{op}", post(s2s_company))
}

/// Errors between servers: `unsigned` is 401, `offline` 502.
fn api(e: anyhow::Error) -> ApiError {
    let m = e.to_string();
    if m.starts_with("unsigned") {
        return ApiError(StatusCode::UNAUTHORIZED, m);
    }
    if m.starts_with("offline") {
        return ApiError(StatusCode::BAD_GATEWAY, m);
    }
    ApiError::from(e)
}

/// Checks a signed request from another server (spec §14.3). Only a
/// company's invite to a gateway may come from a server not yet pinned.
async fn signed(
    srv: &Shared,
    uri: &Uri,
    h: &HeaderMap,
    body: &[u8],
    first: bool,
) -> Result<String, ApiError> {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = crate::federation::verify(srv, "POST", pq, h, body, first)
        .await
        .map_err(api)?;
    Ok(from.domain)
}

fn parse(body: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))
}

async fn s2s_gateway(
    State(srv): State<Shared>,
    Path(op): Path<String>,
    uri: Uri,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, op == "invites").await?;
    let b = parse(&body)?;
    Ok(Json(
        gateway::handle(&srv, &from, &op, b).await.map_err(api)?,
    ))
}

async fn s2s_company(
    State(srv): State<Shared>,
    Path(op): Path<String>,
    uri: Uri,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, false).await?;
    let b = parse(&body)?;
    Ok(Json(
        company::handle(&srv, &from, &op, b).await.map_err(api)?,
    ))
}

// MARK: Slack

async fn slack_events(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    Ok(Json(gateway::events(&srv, &h, &body).await?))
}

async fn slack_command(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    Ok(Json(gateway::command(&srv, &h, &body).await?))
}

async fn slack_install(State(srv): State<Shared>) -> Response {
    let s2 = srv.clone();
    match blocking(move || s2.with_store(|s| gateway::install_start(&s2, s))).await {
        Ok(to) => Redirect::to(&to).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct OauthQ {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: Option<String>,
}

fn page(title: &str, text: &str) -> Html<String> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    Html(format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{}</title><body style=\"font-family:system-ui;max-width:36em;margin:3em auto;padding:0 1em\"><h1>{}</h1><p>{}</p>",
        esc(title),
        esc(title),
        esc(text)
    ))
}

async fn slack_oauth(State(srv): State<Shared>, Query(q): Query<OauthQ>) -> Response {
    if let Some(e) = q.error {
        return (
            StatusCode::BAD_REQUEST,
            page("Not installed", &format!("Slack said: {e}")),
        )
            .into_response();
    }
    match gateway::oauth(&srv, &q.code, &q.state).await {
        Ok(v) => page(
            "Installed",
            &format!(
                "The app is installed in {}. Add it to the channel you want to weld, then run /weld connect with the code the other company's admin gave you.",
                v["team_name"].as_str().unwrap_or("your workspace")
            ),
        )
        .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, page("Not installed", &format!("{e}"))).into_response(),
    }
}

// MARK: apps

async fn status(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| company::status(&s2, s, &a.account))).await?,
    ))
}

async fn invite(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<company::InviteReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(company::invite(&srv, &a.account, &b).await?))
}

#[derive(Deserialize)]
struct SpaceQ {
    #[serde(default)]
    space: Option<String>,
}

async fn links(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| company::links(s, &a.account, q.space.as_deref())))
            .await?,
    ))
}

#[derive(Deserialize)]
struct ActionB {
    #[serde(rename = "do")]
    what: String,
    #[serde(flatten)]
    settings: Value,
}

async fn link_action(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ActionB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    match b.what.as_str() {
        "disconnect" => Ok(Json(company::disconnect(&srv, &a.account, &id).await?)),
        "update" => {
            let st: company::Settings = serde_json::from_value(b.settings)
                .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?;
            let s2 = srv.clone();
            Ok(Json(
                blocking(move || company::update(&s2, &a.account, &id, &st)).await?,
            ))
        }
        _ => Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: do is disconnect or update".into(),
        )),
    }
}

async fn requests(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| company::requests(s, &a.account))).await?,
    ))
}

async fn accept(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<company::Settings>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(company::accept(&srv, &a.account, &id, &b).await?))
}

async fn decline(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(company::decline(&srv, &a.account, &id).await?))
}

async fn gateway_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| gateway::admin_view(&s2, s, &a.account))).await?,
    ))
}

async fn gateway_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<gateway::SettingsReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                gateway::set_settings(s, &a.account, &b)?;
                gateway::admin_view(&s2, s, &a.account)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct InstallB {
    bot_token: String,
}

async fn gateway_install(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<InstallB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = gateway::add_install(&srv, &a.account, &b.bot_token).await?;
    Ok(Json(json!(out)))
}
