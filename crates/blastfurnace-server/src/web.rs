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
//! from its own: spaces and who is in them, a feed, a post with its
//! comments, and what needs you (`/v1/view/...`, feature `view`). They show what the server holds for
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
use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::{FeedQuery, Store};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; \
                   img-src 'self' blob: data:; connect-src 'self'; form-action 'none'; base-uri 'none'; \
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
async fn text_js() -> Response {
    file(
        "text/javascript; charset=utf-8",
        include_str!("../../../web/text.js"),
    )
}
async fn agents_js() -> Response {
    file(
        "text/javascript; charset=utf-8",
        include_str!("../../../web/agents.js"),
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

/// Reads with `account`'s own mutes, noise settings, keywords and user
/// groups in place. An app keeps these in its replica, where the engine
/// looks for them; the host has everyone's, so they are put there for this
/// one read and taken back.
fn as_viewer<T>(s: &Store, account: &str, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
    let mine = crate::chat::mine(s, account)?;
    let mutes = crate::everyday::personal::mutes(s, account)?;
    let noise = serde_json::to_value(crate::everyday::noise::settings(s, account)?)?;
    s.conn().execute_batch("SAVEPOINT as_viewer")?;
    let out = (|| {
        s.meta_set("mention_groups", &mine["mention_groups"].to_string())?;
        s.meta_set("keywords", &mine["keywords"].to_string())?;
        s.meta_set("mutes", &mutes.to_string())?;
        s.meta_set(blastfurnace_engine::NOISE_KEY, &noise.to_string())?;
        f(s)
    })();
    s.conn()
        .execute_batch("ROLLBACK TO as_viewer; RELEASE as_viewer")?;
    out
}

/// `GET /v1/view/lanes`: what needs you, agents' reports, what you follow
/// and your tasks, as an app's home shows them.
async fn lanes(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                crate::integrations::sync_via(s)?;
                as_viewer(s, &a.account, |s| {
                    Ok(serde_json::to_value(s.lanes(&a.account)?)?)
                })
            })
        })
        .await?,
    ))
}

/// `GET /v1/view/space/{space}/members`: who is in a space, and their role.
async fn members(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let hidden = crate::hidden::unlisted_for(s, &a.account)?;
            let (members, unlisted) = s.listed_members(&a.account, &space, &hidden)?;
            Ok(json!({ "members": members, "unlisted_admins": unlisted }))
        })
    })
    .await
    .map_err(hidden)?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SearchQ {
    q: String,
    space: Option<String>,
    limit: Option<usize>,
}

/// `GET /v1/view/search?q=&space=&limit=`: posts and comments in your
/// spaces, best first, for a client with no index of its own. `from:handle`
/// and `in:#name` narrow it. Nothing from an encrypted space: the host
/// holds only sealed words.
async fn search(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SearchQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if q.q.chars().count() > 200 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: a search is at most 200 characters".into(),
        ));
    }
    let (mut from, mut within, mut words) = (vec![], vec![], vec![]);
    for w in q.q.split_whitespace() {
        let after = |p: &str| {
            w.get(..p.len())
                .filter(|s| s.eq_ignore_ascii_case(p))
                .map(|_| w[p.len()..].trim_start_matches(['@', '#']).to_lowercase())
                .filter(|v| !v.is_empty())
        };
        match (after("from:"), after("in:")) {
            (Some(v), _) => from.push(v),
            (_, Some(v)) => within.push(v),
            _ => words.push(w),
        }
    }
    let words = words.join(" ");
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let mut hits = blocking(move || {
        srv.with_store(|s| {
            crate::integrations::sync_via(s)?;
            s.search(&a.account, &words, q.space.as_deref(), 200)
        })
    })
    .await?;
    hits.retain(|x| {
        (from.is_empty() || from.contains(&x.author.handle.to_lowercase()))
            && (within.is_empty()
                || within.contains(&x.space_name.to_lowercase())
                || within.contains(&x.space.to_lowercase()))
    });
    hits.truncate(limit);
    Ok(Json(json!({ "hits": hits })))
}

/// Something you can't see isn't there.
fn hidden(e: ApiError) -> ApiError {
    if e.1.contains("not found") || e.1.contains("not a member") {
        ApiError(StatusCode::NOT_FOUND, "not found".into())
    } else {
        e
    }
}

async fn spaces(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                // Who is in which voice room (`voice`), for the sidebar.
                let voice = crate::voice::presence(&srv, s, &a.account, None)?;
                let mut spaces = as_viewer(s, &a.account, |s| {
                    Ok(serde_json::to_value(s.spaces(&a.account)?)?)
                })?;
                // Who a direct message is with, so a page can find the one
                // it has before it makes another.
                for sp in spaces.as_array_mut().into_iter().flatten() {
                    if sp["kind"] == "dm" {
                        let id = sp["id"].as_str().unwrap_or("").to_string();
                        sp["people"] = json!(s
                            .members(&a.account, &id)?
                            .into_iter()
                            .map(|m| m.person)
                            .collect::<Vec<_>>());
                    }
                }
                Ok(json!({
                    "spaces": spaces, "me": s.person(&a.account)?, "voice": voice,
                    // Where to wait for news from (`GET /v1/events?since=`).
                    "seq": s.last_seq()?,
                }))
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
    /// Each post with all its words and files, as a chat shows them.
    #[serde(default)]
    whole: bool,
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
                let mut posts = serde_json::to_value(s.feed(&a.account, &fq)?)?;
                if q.whole {
                    for p in posts.as_array_mut().into_iter().flatten() {
                        let id = p["id"].as_str().unwrap_or("").to_string();
                        let body: String = s.conn().query_row(
                            "SELECT body FROM posts WHERE id = ?1 AND deleted = 0
                             UNION ALL SELECT '' LIMIT 1",
                            [&id],
                            |r| r.get(0),
                        )?;
                        p["body"] = json!(body);
                        p["files"] = json!(s
                            .attachments(None, Some(&id), None)?
                            .into_iter()
                            .filter(|f| f.target == id)
                            .map(|f| f.file)
                            .collect::<Vec<_>>());
                    }
                }
                Ok(json!({ "posts": posts, "voice": voice }))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct TreeQ {
    /// Only this comment and what answers it.
    focus: Option<String>,
    /// How many levels of replies to give (4); deeper ones are counted in
    /// `hidden_replies`.
    depth: Option<i64>,
}

async fn tree(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(post): Path<String>,
    Query(q): Query<TreeQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            // Posts and comments a connector, integration or hook wrote carry `via`.
            crate::integrations::sync_via(s)?;
            let mut v =
                serde_json::to_value(s.tree(&a.account, &post, q.focus.as_deref(), q.depth)?)?;
            // Files on the post and its comments (`files.attachments`).
            v["attachments"] = serde_json::to_value(s.attachments(None, Some(&post), None)?)?;
            Ok(v)
        })
    })
    .await
    .map_err(hidden)?;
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
        .route("/web/text.js", get(text_js))
        .route("/web/agents.js", get(agents_js))
        .route("/web/style.css", get(style))
        .route("/web/blastfurnace.wasm", get(wasm))
        .route("/v1/view/lanes", get(lanes))
        .route("/v1/view/search", get(search))
        .route("/v1/view/space/{space}/members", get(members))
        .route("/v1/view/spaces", get(spaces))
        .route("/v1/view/feed", get(feed))
        .route("/v1/view/post/{post}", get(tree))
}
