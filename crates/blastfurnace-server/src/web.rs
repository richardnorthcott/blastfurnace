// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The web client: a browser is one more device.
//!
//! The page at `/web` makes its own device key in the browser (with the
//! signing code compiled to WebAssembly, `blastfurnace-wasm`), signs in with
//! the public half and signs every event it sends, so posts from the web are
//! as provably the author's as posts from the apps. The server never sees
//! the secret half.
//!
//! A browser keeps no replica, so this also offers the views an app builds
//! from its own: spaces, a feed and a post with its comments
//! (`/v1/view/...`, feature `view`). They show what the server holds for
//! you, with the same access rules as the event log.
//!
//! The dashboard page (`/dashboard`, see `dashboard.rs`) is served here
//! too, with the same headers and the same device key.
//!
//! The page's files are built in; the WebAssembly module is built with
//! `scripts/build-web.sh` and read from `BLASTFURNACE_WEB_DIR`, the data
//! folder's `web/`, `web/` or `../share/blastfurnace/web` next to the
//! program (release archives and Homebrew), or `web/` in the working folder.

use crate::{auth, blocking, ApiError, ApiResult, Shared};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::FeedQuery;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; \
                   img-src 'self' data:; connect-src 'self'; form-action 'none'; base-uri 'none'; \
                   frame-ancestors 'none'";

/// The dashboard's: the same, and the browser refuses any script that would
/// turn text into HTML (Trusted Types, with no policy allowed).
const DASHBOARD_CSP: &str =
    "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; \
     connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'; \
     require-trusted-types-for 'script'; trusted-types 'none'";

fn file(kind: &'static str, body: impl IntoResponse) -> Response {
    (
        [
            ("content-type", kind),
            ("content-security-policy", CSP),
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "DENY"),
            ("referrer-policy", "no-referrer"),
            ("cache-control", "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn index() -> Response {
    file(
        "text/html; charset=utf-8",
        include_str!("../../../web/index.html"),
    )
}
async fn app_js() -> Response {
    file(
        "text/javascript; charset=utf-8",
        include_str!("../../../web/app.js"),
    )
}
async fn bf_js() -> Response {
    file(
        "text/javascript; charset=utf-8",
        include_str!("../../../web/bf.js"),
    )
}
async fn style() -> Response {
    file(
        "text/css; charset=utf-8",
        include_str!("../../../web/style.css"),
    )
}

/// A file of the dashboard page (`dashboard.rs`), unless an admin turned
/// the page off.
async fn dashboard_file(srv: Shared, kind: &'static str, body: &'static str) -> Response {
    let on = blocking(move || srv.with_store(|s| Ok(crate::dashboard::page_on(s)))).await;
    if !matches!(on, Ok(true)) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let mut r = file(kind, body);
    r.headers_mut().insert(
        "content-security-policy",
        HeaderValue::from_static(DASHBOARD_CSP),
    );
    r
}

async fn dashboard(State(srv): State<Shared>) -> Response {
    dashboard_file(
        srv,
        "text/html; charset=utf-8",
        include_str!("../../../web/dashboard.html"),
    )
    .await
}
async fn dashboard_js(State(srv): State<Shared>) -> Response {
    dashboard_file(
        srv,
        "text/javascript; charset=utf-8",
        include_str!("../../../web/dashboard.js"),
    )
    .await
}
async fn dashboard_css(State(srv): State<Shared>) -> Response {
    dashboard_file(
        srv,
        "text/css; charset=utf-8",
        include_str!("../../../web/dashboard.css"),
    )
    .await
}

/// Where to look for blastfurnace.wasm, in order.
fn wasm_places(srv: &Shared) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("BLASTFURNACE_WEB_DIR") {
        v.push(PathBuf::from(d));
    }
    if let Some(d) = &srv.config.data_dir {
        v.push(d.join("web"));
    }
    if let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.to_path_buf()))
    {
        v.push(exe.join("web"));
        v.push(exe.join("../share/blastfurnace/web"));
    }
    v.push(PathBuf::from("web"));
    v.into_iter().map(|d| d.join("blastfurnace.wasm")).collect()
}

async fn wasm(State(srv): State<Shared>) -> Response {
    for p in wasm_places(&srv) {
        if let Ok(b) = tokio::fs::read(&p).await {
            return file("application/wasm", b);
        }
    }
    (
        StatusCode::NOT_FOUND,
        "The web client's WebAssembly isn't installed on this server: run scripts/build-web.sh",
    )
        .into_response()
}

async fn spaces(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                // Who is in which voice room (`voice`), for the sidebar.
                let voice = crate::voice::presence(&srv, s, &a.account, None)?;
                Ok(json!({ "spaces": s.spaces(&a.account)?, "me": s.person(&a.account)?, "voice": voice }))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct FeedQ {
    space: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}

async fn feed(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<FeedQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let fq = FeedQuery {
        space: q.space,
        before: q.before,
        limit: Some(q.limit.unwrap_or(50).clamp(1, 200)),
        unread_only: false,
    };
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                crate::integrations::sync_via(s)?;
                let voice = match &fq.space {
                    Some(sp) => crate::voice::presence(&srv, s, &a.account, Some(sp))?,
                    None => json!([]),
                };
                Ok(json!({ "posts": s.feed(&a.account, &fq)?, "voice": voice }))
            })
        })
        .await?,
    ))
}

async fn tree(State(srv): State<Shared>, h: HeaderMap, Path(post): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            // Posts and comments a connector, integration or hook wrote carry `via`.
            crate::integrations::sync_via(s)?;
            let mut v = serde_json::to_value(s.tree(&a.account, &post, None, None)?)?;
            // Files on the post and its comments (`files.attachments`).
            v["attachments"] = serde_json::to_value(s.attachments(None, Some(&post), None)?)?;
            Ok(v)
        })
    })
    .await
    .map_err(|e| {
        if e.1.contains("not found") || e.1.contains("not a member") {
            ApiError(StatusCode::NOT_FOUND, "not found".into())
        } else {
            e
        }
    })?;
    Ok(Json(out))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/web", get(index))
        .route("/web/", get(index))
        .route("/dashboard", get(dashboard))
        .route("/dashboard/", get(dashboard))
        .route("/web/dashboard.js", get(dashboard_js))
        .route("/web/dashboard.css", get(dashboard_css))
        .route("/web/app.js", get(app_js))
        .route("/web/bf.js", get(bf_js))
        .route("/web/style.css", get(style))
        .route("/web/blastfurnace.wasm", get(wasm))
        .route("/v1/view/spaces", get(spaces))
        .route("/v1/view/feed", get(feed))
        .route("/v1/view/post/{post}", get(tree))
}
