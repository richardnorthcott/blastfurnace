// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fork links between a community and its fork (spec §14.11).
//!
//! A community imported from another server's bundle
//! (`community_import`) is a fork: its own space, ordered by its own
//! server, marked `forked_from`. A **fork link** lets the two keep in
//! touch without either giving up its independence, so people can follow
//! both:
//!
//! 1. The fork's owner asks (`POST /v1/community/{space}/forks`): the fork's
//!    server finds the original's (from `forked_from`, or a domain given),
//!    pins its federation key and sends `POST /v1/federation/forks`.
//! 2. The original's owner accepts or declines
//!    (`POST /v1/community/forks/{link} {do}`), and may mark the original
//!    `moved_to` the fork at the same time; the fork's server is told
//!    (`POST /v1/federation/forks/answer`). Nothing flows before both
//!    owners said yes.
//! 3. While active, new top-level posts by people (not @furnace, not posts
//!    that are themselves mirrored) are mirrored: `both` ways, `to_fork`
//!    (the original's posts appear in the fork) or `to_original`. The
//!    receiving server writes each as @furnace with an attribution line,
//!    as an import does, and never sends a mirrored post back. Edits,
//!    comments, reactions and deletions stay where they happened.
//! 4. Either owner stops it (`{do: "stop"}`; `POST /v1/federation/forks/stop`).
//!
//! A fork link is a [`super::Link`]-like record of kind `fork`, kept in
//! `fed_forks`: on the fork's server its role is `fork`, on the
//! original's `original`. States: `requested` (the fork asked), `pending`
//! (waiting for the original's owner), `active`, `declined`, `stopped`,
//! `failed`.

use super::*;
use crate::{auth, blocking, ApiError, ApiResult};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};

/// Which way new posts flow.
pub const MIRRORS: &[&str] = &["both", "to_fork", "to_original"];
/// Posts in one mirror request.
const BATCH: usize = 50;
/// The longest mirrored post body.
const BODY_MAX: usize = 50_000;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/federation/forks", post(s2s_request))
        .route("/v1/federation/forks/answer", post(s2s_answer))
        .route("/v1/federation/forks/stop", post(s2s_stop))
        .route("/v1/federation/forks/posts", post(s2s_posts))
        .route("/v1/community/{space}/forks", get(r_list).post(r_request))
        .route("/v1/community/forks/{link}", post(r_action))
}

#[derive(Debug, Clone, Serialize)]
pub struct Fork {
    pub id: String,
    pub kind: &'static str,
    pub space: String,
    pub role: String,
    pub peer: String,
    pub remote_space: String,
    pub remote_name: String,
    pub remote_url: String,
    pub mirror: String,
    pub state: String,
    pub cursor: i64,
    pub error: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLS: &str = "id, space, role, peer, remote_space, remote_name, remote_url, mirror, state, cursor, error, created_by, created_at, updated_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Fork> {
    Ok(Fork {
        id: r.get(0)?,
        kind: "fork",
        space: r.get(1)?,
        role: r.get(2)?,
        peer: r.get(3)?,
        remote_space: r.get(4)?,
        remote_name: r.get(5)?,
        remote_url: r.get(6)?,
        mirror: r.get(7)?,
        state: r.get(8)?,
        cursor: r.get(9)?,
        error: r.get(10)?,
        created_by: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

pub fn fork(s: &Store, id: &str) -> Result<Option<Fork>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM fed_forks WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

pub fn forks_where(s: &Store, cond: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Fork>> {
    let mut st = s.conn().prepare(&format!(
        "SELECT {COLS} FROM fed_forks WHERE {cond} ORDER BY created_at"
    ))?;
    let rows = st.query_map(p, row)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn set(s: &Store, id: &str, sets: &str, p: &[&dyn rusqlite::ToSql]) -> Result<()> {
    let mut all: Vec<&dyn rusqlite::ToSql> = vec![&id];
    all.extend_from_slice(p);
    let now = now_ms();
    all.push(&now);
    let n = all.len();
    s.conn().execute(
        &format!("UPDATE fed_forks SET {sets}, updated_at = ?{n} WHERE id = ?1"),
        all.as_slice(),
    )?;
    Ok(())
}

/// Whether this side sends its new posts on a link.
pub fn sends(role: &str, mirror: &str) -> bool {
    mirror == "both"
        || (role == "original" && mirror == "to_fork")
        || (role == "fork" && mirror == "to_original")
}

/// The active fork links of a community, as anyone may see them on its
/// public page: the other side, which way posts flow.
pub fn public_links(s: &Store, space: &str) -> Result<Vec<Value>> {
    Ok(
        forks_where(s, "space = ?1 AND state = 'active'", &[&space])?
            .into_iter()
            .map(|f| {
                json!({"link": f.id, "kind": "fork", "role": f.role, "server": f.remote_url,
                   "domain": f.peer, "space": f.remote_space, "name": f.remote_name,
                   "mirror": f.mirror, "since": f.updated_at})
            })
            .collect(),
    )
}

fn owner(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(s.role(space, account)?.as_deref() == Some("owner") || db::is_admin(s, account)?)
}

// MARK: local routes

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

/// `GET /v1/community/{space}/forks`: the community's fork links, its
/// `forked_from` and `moved_to` (members).
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Path(space): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            ensure!(s.role(&space, &a.account)?.is_some(), "not found");
            let (_, from, moved) = crate::community::fork_record(s, &space)?
                .context("not found: that space isn't a community")?;
            let links = forks_where(s, "space = ?1", &[&space])?;
            Ok(json!({"space": space, "forked_from": from, "moved_to": moved, "links": links}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `POST /v1/community/{space}/forks {mirror?, domain?}`: the fork's owner
/// asks the original's server for a link.
async fn r_request(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mirror = b["mirror"].as_str().unwrap_or("both").to_string();
    if !MIRRORS.contains(&mirror.as_str()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("invalid: mirror is one of {}", MIRRORS.join(", ")),
        ));
    }
    let (sp, acct) = (space.clone(), a.account.clone());
    let s2 = srv.clone();
    let (from, name) = blocking(move || {
        s2.with_store(|s| {
            ensure!(
                settings(s).enabled,
                "forbidden: this server's admin hasn't turned on federation"
            );
            let (_, from, _) = crate::community::fork_record(s, &sp)?
                .context("not found: that space isn't a community")?;
            ensure!(
                owner(s, &sp, &acct)?,
                "forbidden: the community's owners link it with the original"
            );
            let from = from.context("invalid: this community isn't a fork")?;
            ensure!(
                forks_where(
                    s,
                    "space = ?1 AND state IN ('requested', 'pending', 'active')",
                    &[&sp]
                )?
                .is_empty(),
                "invalid: this community already has a fork link"
            );
            let name: String =
                s.conn()
                    .query_row("SELECT name FROM spaces WHERE id = ?1", [&sp], |r| r.get(0))?;
            Ok((from, name))
        })
    })
    .await?;
    // The original's server: the domain given, or the address it exported from.
    let peer = match b["domain"].as_str().filter(|d| !d.is_empty()) {
        Some(d) => discover(&srv, d).await.map_err(api)?,
        None => {
            let url = from["server"].as_str().unwrap_or("").to_string();
            let (_, f) = probe(&srv, &url).await.map_err(|e| {
                // Never the connection's own error (security review item 8).
                api(if e.to_string().starts_with("forbidden:") {
                    anyhow!("forbidden: the original's server at {url} is on a private network; give its domain, or a server admin can list it in federation hosts")
                } else {
                    anyhow!("not found: the original's server at {url} doesn't offer federation; give its domain")
                })
            })?;
            let d = normalize_domain(f["domain"].as_str().unwrap_or(""));
            let p = peer_from(&d, &url, &f).map_err(api)?;
            reachable(&srv, &p.url).await.map_err(api)?;
            p
        }
    };
    let remote_space = from["space"].as_str().unwrap_or("").to_string();
    let id = new_id("fl");
    let (p2, id2, sp, acct, rs, m2) = (
        peer.clone(),
        id.clone(),
        space.clone(),
        a.account.clone(),
        remote_space.clone(),
        mirror.clone(),
    );
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            ensure!(p2.domain != settings(s).domain, "invalid: that's this server");
            ensure!(
                !blocked(s, "domain", &p2.domain)? && !blocked(s, "key", &p2.key_id)?,
                "forbidden: {} is blocked",
                p2.domain
            );
            pin(s, &p2)?;
            let now = now_ms();
            s.conn().execute(
                &format!("INSERT INTO fed_forks({COLS}) VALUES (?1, ?2, 'fork', ?3, ?4, '', ?5, ?6, 'requested', 0, NULL, ?7, ?8, ?8)"),
                params![id2, sp, p2.domain, rs, p2.url, m2, acct, now],
            )?;
            db::audit(s, &acct, "federation_fork_request", &format!("{id2} {sp} to {}", p2.domain))
        })
    })
    .await?;
    let me_url = srv.config.public_url.trim_end_matches('/').to_string();
    let body = json!({"link": id, "original_space": remote_space, "fork_space": space,
                      "fork_name": name, "fork_url": me_url, "mirror": mirror,
                      "digest": from["digest"]});
    match send(&srv, &peer.url, "POST", "/v1/federation/forks", Some(&body)).await {
        Ok(r) => {
            let (id2, rn) = (
                id.clone(),
                r["original_name"].as_str().unwrap_or("").to_string(),
            );
            let out = blocking({
                let s2 = srv.clone();
                move || {
                    s2.with_store(|s| {
                        set(s, &id2, "remote_name = ?2", &[&rn])?;
                        Ok(serde_json::to_value(fork(s, &id2)?.context("lost")?)?)
                    })
                }
            })
            .await?;
            Ok(Json(out))
        }
        Err(e) => {
            let (id2, msg) = (id.clone(), e.to_string());
            let s2 = srv.clone();
            blocking(move || {
                s2.with_store(|s| set(s, &id2, "state = 'failed', error = ?2", &[&msg]))
            })
            .await?;
            let mut ae = api(e);
            ae.1 = format!("{} didn't take the request: {}", peer.domain, ae.1);
            Err(ae)
        }
    }
}

/// `POST /v1/community/forks/{link} {do: accept|decline|stop, mirror?, moved?}`:
/// the original's owner answers a request; either owner stops a link.
async fn r_action(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let what = b["do"].as_str().unwrap_or("").to_string();
    let (id2, acct) = (id.clone(), a.account.clone());
    let s2 = srv.clone();
    let (f, url) = blocking(move || {
        s2.with_store(|s| {
            let f = fork(s, &id2)?.context("not found")?;
            ensure!(
                owner(s, &f.space, &acct)?,
                "forbidden: the community's owners answer fork links"
            );
            let url = pinned(s, &f.peer)?.map(|p| p.url);
            Ok((f, url))
        })
    })
    .await?;
    let mirror = b["mirror"].as_str().unwrap_or(&f.mirror).to_string();
    let (state, tell): (&str, Option<(&str, Value)>) =
        match (what.as_str(), f.role.as_str(), f.state.as_str()) {
            ("accept", "original", "pending") => {
                if !MIRRORS.contains(&mirror.as_str()) {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        format!("invalid: mirror is one of {}", MIRRORS.join(", ")),
                    ));
                }
                (
                    "active",
                    Some((
                        "/v1/federation/forks/answer",
                        json!({"link": f.id, "accept": true, "mirror": mirror}),
                    )),
                )
            }
            ("decline", "original", "pending") => (
                "declined",
                Some((
                    "/v1/federation/forks/answer",
                    json!({"link": f.id, "accept": false}),
                )),
            ),
            ("stop", _, "requested" | "pending" | "active") => (
                "stopped",
                Some(("/v1/federation/forks/stop", json!({"link": f.id}))),
            ),
            _ => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "invalid: can't {what} a {} fork link that is {}",
                        f.role, f.state
                    ),
                ))
            }
        };
    if let (Some((path, body)), Some(u)) = (tell, url) {
        let r = send(&srv, &u, "POST", path, Some(&body)).await;
        // An answer needs the fork's server; a stop holds here regardless.
        if let Err(e) = r {
            if state != "stopped" {
                return Err(api(e));
            }
            crate::admin::log(
                "warning",
                format!("federation: telling {u} a fork link stopped: {e}"),
            );
        }
    }
    let moved = state == "active" && b["moved"].as_bool().unwrap_or(false);
    let (f2, acct) = (f.clone(), a.account.clone());
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let cursor = s.last_seq()?;
            set(
                s,
                &f2.id,
                "state = ?2, mirror = ?3, cursor = ?4, error = NULL",
                &[&state, &mirror, &cursor],
            )?;
            if moved {
                let m = json!({"server": f2.remote_url, "space": f2.remote_space,
                               "note": "forked", "link": f2.id, "at": now_ms()});
                s.conn().execute(
                    "UPDATE srv_communities SET moved_to = ?2 WHERE space = ?1",
                    params![f2.space, m.to_string()],
                )?;
            }
            db::audit(
                s,
                &acct,
                "federation_fork_link",
                &format!("{} {state}", f2.id),
            )?;
            Ok(serde_json::to_value(fork(s, &f2.id)?.context("lost")?)?)
        })
    })
    .await?;
    Ok(Json(out))
}

// MARK: server to server

async fn signed(
    srv: &Shared,
    uri: &Uri,
    h: &HeaderMap,
    body: &[u8],
    first: bool,
) -> Result<Sender, ApiError> {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    verify(srv, "POST", pq, h, body, first).await.map_err(api)
}

fn parse(body: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))
}

/// A fork's server asks for a link with one of our communities: kept as a
/// `pending` request for the community's owners.
async fn s2s_request(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, true).await?;
    let b = parse(&body)?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let id = b["link"].as_str().unwrap_or("").to_string();
            ensure!(
                id.starts_with("fl_") && id.len() <= 40 && blastfurnace_proto::check_id(&id).is_ok(),
                "invalid: link"
            );
            ensure!(fork(s, &id)?.is_none(), "forbidden: this request was already made");
            let space = b["original_space"].as_str().unwrap_or("").to_string();
            let (state, _, _) = crate::community::fork_record(s, &space)?
                .context("not found: no such community here")?;
            ensure!(state == "active", "not found: no such community here");
            let mirror = b["mirror"].as_str().unwrap_or("both");
            ensure!(MIRRORS.contains(&mirror), "invalid: mirror");
            let url = b["fork_url"].as_str().unwrap_or("").trim_end_matches('/').to_string();
            ensure!(url_ok(&url), "invalid: fork_url must be https");
            let fs: String = b["fork_space"].as_str().unwrap_or("").chars().take(40).collect();
            blastfurnace_proto::check_id(&fs)?;
            let name: String = b["fork_name"].as_str().unwrap_or("").chars().take(80).collect();
            let now = now_ms();
            s.conn().execute(
                &format!("INSERT INTO fed_forks({COLS}) VALUES (?1, ?2, 'original', ?3, ?4, ?5, ?6, ?7, 'pending', 0, NULL, '', ?8, ?8)"),
                params![id, space, from.domain, fs, name, url, mirror, now],
            )?;
            db::audit(s, "-", "federation_fork_requested", &format!("{id} for {space} by {}", from.domain))?;
            let original: String =
                s.conn()
                    .query_row("SELECT name FROM spaces WHERE id = ?1", [&space], |r| r.get(0))?;
            Ok(json!({"link": id, "state": "pending", "original_name": original}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// The original's owner answered our request.
async fn s2s_answer(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, false).await?;
    let b = parse(&body)?;
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            let f = fork(s, b["link"].as_str().unwrap_or(""))?.context("not found")?;
            ensure!(f.role == "fork" && f.peer == from.domain, "not found");
            ensure!(
                f.state == "requested",
                "forbidden: this request was already answered"
            );
            if b["accept"].as_bool().unwrap_or(false) {
                let mirror = b["mirror"].as_str().unwrap_or(&f.mirror).to_string();
                ensure!(MIRRORS.contains(&mirror.as_str()), "invalid: mirror");
                let cursor = s.last_seq()?;
                set(
                    s,
                    &f.id,
                    "state = 'active', mirror = ?2, cursor = ?3, error = NULL",
                    &[&mirror, &cursor],
                )?;
            } else {
                set(s, &f.id, "state = 'declined'", &[])?;
            }
            db::audit(
                s,
                "-",
                "federation_fork_answered",
                &format!("{} by {}", f.id, from.domain),
            )
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

/// The other side stopped the link.
async fn s2s_stop(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, false).await?;
    let b = parse(&body)?;
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            let f = fork(s, b["link"].as_str().unwrap_or(""))?.context("not found")?;
            ensure!(f.peer == from.domain, "not found");
            set(s, &f.id, "state = 'stopped'", &[])?;
            db::audit(
                s,
                "-",
                "federation_fork_stopped",
                &format!("{} by {}", f.id, from.domain),
            )
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

/// The other side's new posts, to mirror here.
async fn s2s_posts(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let from = signed(&srv, &uri, &h, &body, false).await?;
    let b = parse(&body)?;
    let posts = b["posts"].as_array().cloned().unwrap_or_default();
    if posts.len() > BATCH {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("invalid: send at most {BATCH} posts at a time"),
        ));
    }
    let s2 = srv.clone();
    let n = blocking(move || {
        s2.with_store(|s| {
            let f = fork(s, b["link"].as_str().unwrap_or(""))?.context("not found")?;
            ensure!(
                f.peer == from.domain,
                "forbidden: no such link with {}",
                from.domain
            );
            ensure!(f.state == "active", "forbidden: the link is {}", f.state);
            ensure!(
                sends(
                    if f.role == "fork" { "original" } else { "fork" },
                    &f.mirror
                ),
                "forbidden: posts don't flow this way on this link"
            );
            let server = if f.remote_name.is_empty() {
                f.peer.clone()
            } else {
                format!("{} ({})", f.remote_name, f.peer)
            };
            let mut n = 0;
            for p in &posts {
                let remote = p["id"].as_str().unwrap_or("");
                if blastfurnace_proto::check_id(remote).is_err() {
                    continue;
                }
                let seen: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM fed_fork_posts WHERE link = ?1 AND remote = ?2)",
                    params![f.id, remote],
                    |r| r.get(0),
                )?;
                if seen {
                    continue;
                }
                let handle: String = p["author"]["handle"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(64)
                    .collect();
                let name: String = p["author"]["name"]
                    .as_str()
                    .unwrap_or(&handle)
                    .chars()
                    .take(80)
                    .collect();
                let when = crate::community::chrono_like(p["ts"].as_i64().unwrap_or_else(now_ms));
                let mut text: String = p["body"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(BODY_MAX)
                    .collect();
                text.push_str(&format!("\n\n*— {name} (@{handle}) in {server}, {when}*"));
                let title: String = p["title"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect();
                let id = new_id("p");
                crate::desk::bot_apply(
                    &s2,
                    s,
                    &f.space,
                    Op::PostCreate {
                        post: id.clone(),
                        title,
                        body: text,
                        post_type: blastfurnace_proto::PostType::Discussion,
                        no_bump: false,
                        card: None,
                    },
                )?;
                s.conn().execute(
                    "INSERT INTO fed_fork_posts(link, remote, local, at) VALUES (?1, ?2, ?3, ?4)",
                    params![f.id, remote, id, now_ms()],
                )?;
                n += 1;
            }
            Ok(n)
        })
    })
    .await?;
    if n > 0 {
        srv.notify_pub();
    }
    Ok(Json(json!({"mirrored": n})))
}

// MARK: mirroring

/// New posts of one link's community since its cursor that go to the
/// other side: `(posts, next)`.
fn outgoing(s: &Store, f: &Fork) -> Result<(Vec<Value>, i64)> {
    let entries = s.space_events(&f.space, f.cursor, 500)?;
    let next = entries.last().map(|e| e.seq).unwrap_or(f.cursor);
    let mut out = vec![];
    let mut upto = f.cursor;
    for e in &entries {
        if out.len() >= BATCH {
            break;
        }
        upto = e.seq;
        if e.redacted {
            continue;
        }
        let ev = &e.event.event;
        let Op::PostCreate {
            post, title, body, ..
        } = &ev.op
        else {
            continue;
        };
        if ev.author == "a_furnace" {
            continue;
        }
        let mirrored: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM fed_fork_posts WHERE local = ?1)",
            [post],
            |r| r.get(0),
        )?;
        if mirrored {
            continue;
        }
        let a = s.person(&ev.author)?;
        out.push(json!({"id": post, "title": title,
                        "body": body.chars().take(BODY_MAX).collect::<String>(),
                        "author": {"handle": a.handle, "name": a.name}, "ts": ev.ts}));
    }
    let next = if out.len() >= BATCH { upto } else { next };
    Ok((out, next))
}

/// Sends every active link's new posts to the other side. Answers how
/// many went.
pub async fn mirror_all(srv: &Shared, _all: bool) -> usize {
    let links = match srv.with_store(|s| forks_where(s, "state = 'active'", &[])) {
        Ok(l) => l,
        Err(_) => return 0,
    };
    let mut sent = 0;
    for f in links.into_iter().filter(|f| sends(&f.role, &f.mirror)) {
        let f2 = f.clone();
        let Ok((posts, next, url)) = srv.with_store(move |s| {
            let (p, n) = outgoing(s, &f2)?;
            Ok((p, n, pinned(s, &f2.peer)?.map(|p| p.url)))
        }) else {
            continue;
        };
        if next <= f.cursor {
            continue;
        }
        let Some(url) = url else { continue };
        let r = if posts.is_empty() {
            Ok(json!({"mirrored": 0}))
        } else {
            send(
                srv,
                &url,
                "POST",
                "/v1/federation/forks/posts",
                Some(&json!({"link": f.id, "posts": posts})),
            )
            .await
        };
        let id = f.id.clone();
        match r {
            Ok(_) => {
                sent += posts.len();
                let _ = srv.with_store(move |s| set(s, &id, "cursor = ?2, error = NULL", &[&next]));
            }
            Err(e) => {
                let msg = e.to_string();
                let _ = srv.with_store(move |s| set(s, &id, "error = ?2", &[&msg]));
            }
        }
    }
    sent
}
