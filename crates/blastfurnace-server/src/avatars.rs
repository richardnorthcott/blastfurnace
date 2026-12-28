// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Profile pictures (feature `avatars`): people's, agents', and Counter
//! customers'.
//!
//! **Pictures.** Every picture is cleaned first
//! ([`blastfurnace_proto::avatar::clean`]: PNG, JPEG, GIF or WebP, at most
//! 2 MiB and 1024×1024, metadata, later frames and anything after the
//! image dropped, polyglots and markup refused) and kept once per content
//! in the attachment store (encrypted, `srv_avatars` maps its SHA-256 to
//! the file). It is served at `/v1/avatars/<sha256>` to anyone who knows
//! the name, as an image with `nosniff`, a sandbox and immutable caching;
//! a name nothing uses any more stops being served and is swept.
//!
//! **Accounts.** The picture's name is the account's `avatar` in the
//! directory (the engine's `accounts` table), so every device learns it
//! with the directory, and every view that shows a person (`Person`) shows
//! it. A person sets their own; an agent's is set by the agent, by whoever
//! manages the app it belongs to, or by a server admin; a server admin may
//! also take anyone's picture down.
//!
//! **Federation.** Partners learn the name with the rest of the directory
//! (in the signed server-to-server batches); the first time someone there
//! shows it, their server fetches the bytes from a server it shares a
//! space with (`GET /v1/federation/avatars/<sha256>`), checks the hash and
//! that the picture is already clean, and keeps them.
//!
//! **Counter customers** pick none (the default), an upload, or Gravatar.
//! For Gravatar this server fetches the picture itself (only the SHA-256
//! of the address goes to Gravatar), caches it for 7 days (a missing one
//! for a day) and serves it from its own address, so customers' and
//! readers' browsers never contact Gravatar. The admin setting
//! `counter_gravatar_default` makes Gravatar the choice for customers who
//! haven't made one.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::avatar::{self, Picture};
use blastfurnace_proto::{b64, now_ms, unb64};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Mutex;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_avatars(
    sha256 TEXT PRIMARY KEY,
    file TEXT NOT NULL,
    mime TEXT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_avatars_file ON srv_avatars(file);
CREATE TABLE IF NOT EXISTS srv_avatar_customers(
    space TEXT NOT NULL,
    email TEXT NOT NULL,
    choice TEXT NOT NULL,
    sha256 TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY(space, email)
);
CREATE TABLE IF NOT EXISTS srv_gravatars(
    email_hash TEXT PRIMARY KEY,
    sha256 TEXT,
    status TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    retry_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_gravatar_wanted(
    email_hash TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_avatar_misses(
    sha256 TEXT PRIMARY KEY,
    retry_at INTEGER NOT NULL
);
"#;

const DAY: i64 = 86_400_000;
/// How long a Gravatar picture is kept before it is fetched again.
pub const GRAVATAR_FRESH: i64 = 7 * DAY;
/// How long "Gravatar has none" is believed.
pub const GRAVATAR_MISSING: i64 = DAY;
/// After a failed fetch (Gravatar or a partner), when to try again.
const RETRY: i64 = 10 * 60_000;

// MARK: storing pictures

fn ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        _ => "webp",
    }
}

/// Keeps a cleaned picture (once per content); answers its name.
pub fn store(srv: &crate::Server, s: &Store, p: &Picture) -> Result<String> {
    let hash = p.hash();
    let have: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_avatars WHERE sha256 = ?1)",
        [&hash],
        |r| r.get(0),
    )?;
    if !have {
        let f = crate::attachments::keep_bytes(
            srv,
            s,
            "avatars",
            &format!("picture.{}", ext(p.mime)),
            Some(p.mime),
            &p.bytes,
        )?;
        ensure!(f.sha256 == hash, "the stored picture is damaged");
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_avatars(sha256, file, mime, width, height, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![hash, f.id, p.mime, p.width, p.height, now_ms()],
        )?;
    } else {
        // Stored again: [`sweep`] leaves it be until it is put to use.
        s.conn().execute(
            "UPDATE srv_avatars SET created_at = ?2 WHERE sha256 = ?1",
            params![hash, now_ms()],
        )?;
    }
    Ok(hash)
}

/// A kept picture's type and bytes, checked against its name.
pub fn read(srv: &crate::Server, s: &Store, hash: &str) -> Result<Option<(String, Vec<u8>)>> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT file, mime FROM srv_avatars WHERE sha256 = ?1",
            [hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((file, mime)) = row else {
        return Ok(None);
    };
    let Some(bytes) = crate::attachments::read_bytes(srv, s, &file, avatar::MAX_BYTES as u64)?
    else {
        return Ok(None);
    };
    ensure!(
        hex::encode(Sha256::digest(&bytes)) == hash,
        "a stored picture is damaged"
    );
    Ok(Some((mime, bytes)))
}

/// Whether a picture's file is still a picture (the attachment sweep
/// leaves it alone).
pub fn holds_file(s: &Store, file: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_avatars WHERE file = ?1)",
        [file],
        |r| r.get(0),
    )?)
}

/// Whether anything still uses the picture: an account, a customer's
/// upload, or a fresh Gravatar.
fn in_use(s: &Store, hash: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE avatar = ?1)
             OR EXISTS(SELECT 1 FROM srv_hidden_accounts WHERE avatar = ?1)
             OR EXISTS(SELECT 1 FROM srv_avatar_customers WHERE sha256 = ?1 AND choice = 'upload')
             OR EXISTS(SELECT 1 FROM srv_gravatars WHERE sha256 = ?1 AND status = 'ok')",
        [hash],
        |r| r.get(0),
    )?)
}

/// Forgets pictures nothing uses (their files go at the attachment sweep).
pub fn sweep(s: &Store) -> Result<usize> {
    // A picture stored in the last hour may not be in use yet (a Gravatar
    // is kept, then recorded), so only older ones go.
    let all: Vec<String> = s
        .conn()
        .prepare("SELECT sha256 FROM srv_avatars WHERE created_at < ?1")?
        .query_map([now_ms() - 3_600_000], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut gone = 0;
    for h in all {
        if !in_use(s, &h)? {
            s.conn()
                .execute("DELETE FROM srv_avatars WHERE sha256 = ?1", [&h])?;
            gone += 1;
        }
    }
    s.conn().execute(
        "DELETE FROM srv_avatar_misses WHERE retry_at < ?1",
        [now_ms()],
    )?;
    Ok(gone)
}

/// What a picture's owner sees of it.
fn info(s: &Store, hash: &str) -> Result<Value> {
    let (mime, w, h): (String, u32, u32) = s.conn().query_row(
        "SELECT mime, width, height FROM srv_avatars WHERE sha256 = ?1",
        [hash],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut v = avatar::json(hash);
    v["mime"] = json!(mime);
    v["width"] = json!(w);
    v["height"] = json!(h);
    Ok(v)
}

// MARK: accounts

/// Whether `actor` may change `target`'s picture: their own; an agent's,
/// as the app's manager or a server admin; anyone's taken down, by a
/// server admin. Pictures of other servers' people are theirs to set.
fn may_set(s: &Store, actor: &str, target: &str, clearing: bool) -> Result<()> {
    let a = s.account(target)?.context("not found: no such account")?;
    ensure!(
        crate::federation::home_of(s, target)?.is_none(),
        "forbidden: @{} is set up on another server; their picture is set there",
        a.handle
    );
    if actor == target {
        return Ok(());
    }
    let admin = db::is_admin(s, actor)?;
    if a.agent && (admin || crate::apps::manages_bot(s, actor, target)?) {
        return Ok(());
    }
    if clearing && admin {
        return Ok(());
    }
    bail!(
        "forbidden: you can set your own picture, and an agent's you manage; not @{}'s",
        a.handle
    )
}

/// Sets (or with `None` takes down) an account's picture; answers
/// `{account, avatar}`.
pub fn set_account(
    srv: &crate::Server,
    s: &Store,
    actor: &str,
    target: &str,
    pic: Option<&Picture>,
) -> Result<Value> {
    may_set(s, actor, target, pic.is_none())?;
    let hash = pic.map(|p| store(srv, s, p)).transpose()?;
    crate::hidden::set_avatar(s, target, hash.as_deref())?;
    db::bump_directory(s)?;
    db::audit(
        s,
        actor,
        if hash.is_some() {
            "avatar_set"
        } else {
            "avatar_cleared"
        },
        &format!("{target} {}", hash.as_deref().unwrap_or("-")),
    )?;
    Ok(json!({
        "account": target,
        "avatar": hash.as_deref().map(|h| info(s, h)).transpose()?,
    }))
}

// MARK: Counter customers

/// Whether customers who haven't chosen get their Gravatar (admin setting
/// `counter_gravatar_default`, off unless set).
pub fn gravatar_default(s: &Store) -> bool {
    crate::admin::saved(s)
        .get("counter_gravatar_default")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Gravatar's name for an address: SHA-256 of it trimmed and in lower case.
pub fn email_hash(email: &str) -> String {
    hex::encode(Sha256::digest(email.trim().to_lowercase().as_bytes()))
}

/// Wakes [`spawn`]'s task when a Gravatar is wanted.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Queues an address's Gravatar (by its hash) for [`spawn`]'s task. The
/// queue is in this server's database, so a fetch already waiting or
/// under way isn't asked for twice.
fn want_gravatar(s: &Store, email: &str) {
    let _ = s.conn().execute(
        "INSERT OR IGNORE INTO srv_gravatar_wanted(email_hash, at)
         SELECT ?1, ?2 WHERE (SELECT COUNT(*) FROM srv_gravatar_wanted) < 10000",
        params![email_hash(email), now_ms()],
    );
    WAKE.notify_waiters();
}

/// A customer's choice at a desk: `none`, `upload` or `gravatar`, and
/// whether they made it (or it is the default).
fn customer_choice(s: &Store, space: &str, email: &str) -> Result<(String, Option<String>, bool)> {
    let row: Option<(String, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT choice, sha256 FROM srv_avatar_customers WHERE space = ?1 AND email = ?2",
            params![space, email.trim().to_lowercase()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((c, h)) => (c, h, true),
        None if gravatar_default(s) => ("gravatar".into(), None, false),
        None => ("none".into(), None, false),
    })
}

/// The picture to show for a customer at a desk (`{url, hash}` or null).
/// A Gravatar not fetched yet, or gone stale, is asked for in the
/// background; the cached one (if any) shows meanwhile.
pub fn customer(s: &Store, space: &str, email: &str) -> Value {
    let Ok((choice, hash, _)) = customer_choice(s, space, email) else {
        return Value::Null;
    };
    match choice.as_str() {
        "upload" => hash
            .filter(|h| avatar::valid_hash(h))
            .map(|h| avatar::json(&h))
            .unwrap_or(Value::Null),
        "gravatar" => {
            let row: Option<(Option<String>, String, i64)> = s
                .conn()
                .query_row(
                    "SELECT sha256, status, retry_at FROM srv_gravatars WHERE email_hash = ?1",
                    [email_hash(email)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten();
            match row {
                None => {
                    want_gravatar(s, email);
                    Value::Null
                }
                Some((hash, status, retry_at)) => {
                    if retry_at <= now_ms() {
                        want_gravatar(s, email);
                    }
                    match (status.as_str(), hash) {
                        ("ok", Some(h)) => avatar::json(&h),
                        _ => Value::Null,
                    }
                }
            }
        }
        _ => Value::Null,
    }
}

/// Gravatar's address. Debug builds (tests) may point it at a stand-in.
fn gravatar_base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(g) = GRAVATAR_BASE.lock() {
        if let Some(b) = g.as_ref() {
            return b.clone();
        }
    }
    "https://gravatar.com/avatar/".to_string()
}

#[cfg(debug_assertions)]
static GRAVATAR_BASE: Mutex<Option<String>> = Mutex::new(None);

/// Tests only (debug builds): fetch Gravatar pictures from `base` (which
/// ends with `/`) instead of gravatar.com.
#[cfg(debug_assertions)]
pub fn set_gravatar_base(base: Option<&str>) {
    if let Ok(mut g) = GRAVATAR_BASE.lock() {
        *g = base.map(str::to_string);
    }
}

/// Fetches an address's Gravatar now (from this server, never the
/// browser) and caches it. Answers the picture's name, if there is one.
pub async fn fetch_gravatar(srv: &Shared, email: &str) -> Result<Option<String>> {
    fetch_gravatar_by_hash(srv, email_hash(email)).await
}

async fn fetch_gravatar_by_hash(srv: &Shared, key: String) -> Result<Option<String>> {
    ensure!(avatar::valid_hash(&key), "invalid: not an address's hash");
    crate::desk::limit("gravatar", 600, 3_600_000)?;
    let url = format!("{}{key}?d=404&s=256", gravatar_base());
    let got =
        crate::outbound::get(&url, std::time::Duration::from_secs(8), avatar::MAX_BYTES).await;
    let now = now_ms();
    let (status, hash, retry) = match got {
        Ok((200, bytes)) => match avatar::clean(&bytes) {
            Ok(p) => {
                let s2 = srv.clone();
                let h = blocking(move || s2.with_store(|s| store(&s2, s, &p)))
                    .await
                    .map_err(|e| anyhow!(e.1))?;
                ("ok", Some(h), now + GRAVATAR_FRESH)
            }
            Err(_) => ("none", None, now + GRAVATAR_MISSING),
        },
        Ok((404, _)) => ("none", None, now + GRAVATAR_MISSING),
        _ => ("error", None, now + RETRY),
    };
    let h2 = hash.clone();
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            if status == "error" {
                // Keep what we had; try again later.
                s.conn().execute(
                    "INSERT INTO srv_gravatars(email_hash, sha256, status, fetched_at, retry_at)
                     VALUES (?1, NULL, 'error', ?2, ?3)
                     ON CONFLICT(email_hash) DO UPDATE SET retry_at = excluded.retry_at",
                    params![key, now, retry],
                )?;
            } else {
                s.conn().execute(
                    "INSERT INTO srv_gravatars(email_hash, sha256, status, fetched_at, retry_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(email_hash) DO UPDATE SET sha256 = excluded.sha256,
                       status = excluded.status, fetched_at = excluded.fetched_at, retry_at = excluded.retry_at",
                    params![key, h2, status, now, retry],
                )?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    Ok(hash)
}

/// Sets a customer's choice at a desk; answers `{use, avatar}`.
async fn set_customer(
    srv: &Shared,
    space: &str,
    email: &str,
    choice: &str,
    data: Option<&str>,
) -> Result<Value> {
    let email = email.trim().to_lowercase();
    let pic = match choice {
        "upload" => {
            let raw = unb64(data.context("invalid: an upload needs data (base64)")?)
                .map_err(|_| anyhow!("invalid: data is base64"))?;
            Some(avatar::clean(&raw)?)
        }
        "none" | "gravatar" => None,
        _ => bail!("invalid: use is none, upload or gravatar"),
    };
    if choice == "gravatar" {
        // Fetched now (unless cached), so the customer sees what they chose.
        let (s2, key) = (srv.clone(), email_hash(&email));
        let fresh: bool = blocking(move || {
            s2.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM srv_gravatars WHERE email_hash = ?1 AND retry_at > ?2)",
                    params![key, now_ms()],
                    |r| r.get(0),
                )?)
            })
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
        if !fresh {
            let _ = fetch_gravatar(srv, &email).await;
        }
    }
    let (s2, sp, em, ch) = (
        srv.clone(),
        space.to_string(),
        email.clone(),
        choice.to_string(),
    );
    blocking(move || {
        s2.with_store(|s| {
            let hash = pic.as_ref().map(|p| store(&s2, s, p)).transpose()?;
            s.conn().execute(
                "INSERT INTO srv_avatar_customers(space, email, choice, sha256, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(space, email) DO UPDATE SET choice = excluded.choice, sha256 = excluded.sha256,
                   updated_at = excluded.updated_at",
                params![sp, em, ch, hash, now_ms()],
            )?;
            db::audit(s, "public", "customer_picture", &format!("{sp} {ch}"))?;
            Ok(json!({ "use": ch, "avatar": customer(s, &sp, &em) }))
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))
}

// MARK: federation

/// Fetches a picture a partner's person uses from a server this one
/// shares a space with, checks it, and keeps it. Answers whether it is
/// here now.
async fn fetch_remote(srv: &Shared, hash: &str) -> Result<bool> {
    let h = hash.to_string();
    let s2 = srv.clone();
    let peers: Vec<String> = blocking(move || {
        s2.with_store(|s| {
            let retry: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT retry_at FROM srv_avatar_misses WHERE sha256 = ?1",
                    [&h],
                    |r| r.get(0),
                )
                .optional()?;
            if retry.is_some_and(|t| t > now_ms()) {
                return Ok(vec![]);
            }
            // The person's home first, then hosts and partners of spaces
            // they are in.
            let mut urls = Vec::new();
            let mut q = s.conn().prepare(
                "SELECT a.id, f.home FROM accounts a JOIN fed_accounts f ON f.account = a.id WHERE a.avatar = ?1",
            )?;
            let who: Vec<(String, String)> = q
                .query_map([&h], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            for (account, home) in who {
                if let Some(p) = crate::federation::pinned(s, &home)? {
                    urls.push(p.url);
                }
                for l in crate::federation::links_where(s, "state = 'active'", &[])? {
                    if s.role(&l.space, &account)?.is_some() {
                        if let Some(p) = crate::federation::pinned(s, &l.peer)? {
                            urls.push(p.url);
                        }
                    }
                }
            }
            let mut seen = BTreeSet::new();
            urls.retain(|u| seen.insert(u.clone()));
            Ok(urls)
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    for url in peers.iter().take(4) {
        let r = crate::federation::send(
            srv,
            url,
            "GET",
            &format!("/v1/federation/avatars/{hash}"),
            None,
        )
        .await;
        let Ok(v) = r else { continue };
        let Ok(bytes) = unb64(v["data"].as_str().unwrap_or("")) else {
            continue;
        };
        // The name pins the bytes; a partner's picture must already be
        // clean, so nothing is changed on the way.
        if hex::encode(Sha256::digest(&bytes)) != hash {
            continue;
        }
        let Ok(p) = avatar::clean(&bytes) else {
            continue;
        };
        if p.bytes != bytes {
            continue;
        }
        let s2 = srv.clone();
        blocking(move || s2.with_store(|s| store(&s2, s, &p)))
            .await
            .map_err(|e| anyhow!(e.1))?;
        return Ok(true);
    }
    if !peers.is_empty() {
        let (s2, h) = (srv.clone(), hash.to_string());
        let _ = blocking(move || {
            s2.with_store(|s| {
                s.conn().execute(
                    "INSERT OR REPLACE INTO srv_avatar_misses(sha256, retry_at) VALUES (?1, ?2)",
                    params![h, now_ms() + RETRY],
                )?;
                Ok(())
            })
        })
        .await;
    }
    Ok(false)
}

/// A partner asks for a picture of someone in a space it shares with this
/// server.
async fn s2s_get(
    State(srv): State<Shared>,
    uri: Uri,
    h: HeaderMap,
    Path(hash): Path<String>,
) -> ApiResult {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = crate::federation::verify(&srv, "GET", pq, &h, &[], false)
        .await
        .map_err(|e| {
            let m = e.to_string();
            if m.starts_with("unsigned") {
                ApiError(StatusCode::UNAUTHORIZED, m)
            } else {
                ApiError::from(e)
            }
        })?;
    if !avatar::valid_hash(&hash) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let links = crate::federation::links_where(
                s,
                "peer = ?1 AND state = 'active'",
                &[&from.domain],
            )?;
            ensure!(!links.is_empty(), "forbidden: no link with {}", from.domain);
            let mut q = s
                .conn()
                .prepare("SELECT id FROM accounts WHERE avatar = ?1")?;
            let who: Vec<String> = q
                .query_map([&hash], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let shared = who.iter().any(|a| {
                links
                    .iter()
                    .any(|l| s.role(&l.space, a).ok().flatten().is_some())
            });
            ensure!(shared, "not found: no such picture");
            let (mime, bytes) = read(&s2, s, &hash)?.context("not found: no such picture")?;
            Ok(json!({ "sha256": hash, "mime": mime, "data": b64(&bytes) }))
        })
    })
    .await?;
    Ok(Json(out))
}

// MARK: serving

fn picture_response(
    h: &HeaderMap,
    hash: &str,
    mime: &str,
    bytes: Vec<u8>,
    public: bool,
) -> Response {
    let etag = format!("\"{hash}\"");
    let cache = if public {
        "public, max-age=31536000, immutable"
    } else {
        "private, max-age=60"
    };
    let matches = h
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    let mut r = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Response::new(Body::from(bytes))
    };
    let hs = r.headers_mut();
    let hv = |s: &str| HeaderValue::from_str(s).unwrap_or(HeaderValue::from_static(""));
    // Only the four picture types are ever stored.
    hs.insert(header::CONTENT_TYPE, hv(mime));
    hs.insert(header::ETAG, hv(&etag));
    hs.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    hs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    hs.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    hs.insert(
        header::CONTENT_DISPOSITION,
        hv(&format!("inline; filename=\"picture.{}\"", ext(mime))),
    );
    hs.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    hs.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}

#[derive(Deserialize)]
struct SizeQ {
    /// The size the app will draw it at (64, 128, 256…): a hint. The
    /// picture sent may be larger; apps scale it.
    #[serde(default)]
    #[allow(dead_code)]
    s: Option<u32>,
}

/// `GET /v1/avatars/{sha256}` (anyone who knows the name) or
/// `GET /v1/avatars/{account}` (signed in).
async fn get_avatar(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(_q): Query<SizeQ>,
) -> Result<Response, ApiError> {
    let nf = || ApiError(StatusCode::NOT_FOUND, "not found".into());
    let (hash, public) = if avatar::valid_hash(&key) {
        (key, true)
    } else if key.starts_with("a_") {
        let a = auth(&srv, &h).await?;
        let s2 = srv.clone();
        let hash = blocking(move || {
            s2.with_store(|s| {
                ensure!(s.account(&a.account)?.is_some(), "not found");
                Ok(s.account(&key)?.and_then(|x| x.avatar))
            })
        })
        .await?;
        (hash.ok_or_else(nf)?, false)
    } else {
        return Err(nf());
    };
    let (s2, h2) = (srv.clone(), hash.clone());
    let here = blocking(move || {
        s2.with_store(|s| {
            if !in_use(s, &h2)? {
                return Ok(None);
            }
            read(&s2, s, &h2)
        })
    })
    .await?;
    let found = match here {
        Some(x) => Some(x),
        None => {
            // A partner's person: fetch it from a server we share a space with.
            let (s2, h2) = (srv.clone(), hash.clone());
            let remote: bool = blocking(move || {
                s2.with_store(|s| {
                    Ok(s.conn().query_row(
                        "SELECT EXISTS(SELECT 1 FROM accounts a JOIN fed_accounts f ON f.account = a.id WHERE a.avatar = ?1)",
                        [&h2],
                        |r| r.get(0),
                    )?)
                })
            })
            .await?;
            if remote && fetch_remote(&srv, &hash).await.unwrap_or(false) {
                let (s2, h2) = (srv.clone(), hash.clone());
                blocking(move || s2.with_store(|s| read(&s2, s, &h2))).await?
            } else {
                None
            }
        }
    };
    let (mime, bytes) = found.ok_or_else(nf)?;
    Ok(picture_response(&h, &hash, &mime, bytes, public))
}

#[derive(Deserialize)]
struct AccountQ {
    #[serde(default)]
    account: Option<String>,
}

/// The account to change: `account` (an id or @handle), else yourself.
fn target(s: &Store, me: &str, given: Option<&str>) -> Result<String> {
    match given.map(str::trim).filter(|x| !x.is_empty()) {
        None => Ok(me.to_string()),
        Some(x) if x.starts_with("a_") => Ok(x.to_string()),
        Some(x) => Ok(s
            .account_by_handle(x)?
            .context("not found: no such account")?
            .id),
    }
}

/// How many times one person may change pictures in an hour.
const CHANGES_PER_HOUR: u32 = 30;

/// `PUT /v1/avatar[?account=]` with the picture as the body.
async fn put_avatar(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<AccountQ>,
    body: Bytes,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    crate::desk::limit(
        &format!("avatar:{}", a.account),
        CHANGES_PER_HOUR,
        3_600_000,
    )?;
    let pic = avatar::clean(&body)?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let t = target(s, &a.account, q.account.as_deref())?;
            set_account(&s2, s, &a.account, &t, Some(&pic))
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SetReq {
    #[serde(default)]
    account: Option<String>,
    /// A file you uploaded (`f_…`, `files.attachments`).
    #[serde(default)]
    file: Option<String>,
    /// Take the picture down.
    #[serde(default)]
    clear: bool,
}

/// `POST /v1/avatar {account?, file | clear}`.
async fn post_avatar(State(srv): State<Shared>, h: HeaderMap, Json(r): Json<SetReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    crate::desk::limit(
        &format!("avatar:{}", a.account),
        CHANGES_PER_HOUR,
        3_600_000,
    )?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let t = target(s, &a.account, r.account.as_deref())?;
            if r.clear {
                return set_account(&s2, s, &a.account, &t, None);
            }
            let f = r
                .file
                .as_deref()
                .context("invalid: give file (an f_ id) or clear")?;
            ensure!(
                crate::attachments::uploader_of(s, f)?.as_deref() == Some(a.account.as_str())
                    && !s.file_ever_attached(f)?,
                "not found: no such upload of yours"
            );
            let bytes = crate::attachments::read_bytes(&s2, s, f, avatar::MAX_BYTES as u64)?
                .context("too big: a picture is at most 2 MiB")?;
            let pic = avatar::clean(&bytes)?;
            let out = set_account(&s2, s, &a.account, &t, Some(&pic))?;
            // The upload did its job.
            crate::attachments::forget_unattached(s, f)?;
            Ok(out)
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

/// `DELETE /v1/avatar[?account=]`.
async fn delete_avatar(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<AccountQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let t = target(s, &a.account, q.account.as_deref())?;
            set_account(&s2, s, &a.account, &t, None)
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

// MARK: Counter customers, over HTTP

/// The desk and customer address a ticket token or customer token proves.
fn customer_of(s: &Store, slug: &str, h: &HeaderMap) -> Result<(String, String)> {
    let (space, _) = crate::desk::desk_by_slug(s, slug)?;
    let hv = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    let ticket = hv("x-counter-token");
    if !ticket.is_empty() {
        let email: Option<String> = match crate::desk::ticket_by_token(s, &ticket, Some(&space))? {
            Some(id) => s
                .conn()
                .query_row("SELECT email FROM srv_tickets WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?,
            None => None,
        };
        return Ok((space, email.context("not found")?));
    }
    let email = crate::desk::sdk::check_customer(s, &space, &hv("x-counter-customer"))?
        .context("unauthorized: send your ticket's token (X-Counter-Token) or your link's (X-Counter-Customer)")?;
    Ok((space, email))
}

/// `GET /v1/public/desk/{slug}/picture`: the customer's choice and picture.
pub async fn pub_get_picture(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult {
    crate::desk::limit(
        &format!("r:{}", crate::desk::ip_key(&addr, &h)),
        120,
        60_000,
    )?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let (space, email) = customer_of(s, &slug, &h)?;
            let (choice, _, chosen) = customer_choice(s, &space, &email)?;
            Ok(
                json!({ "use": choice, "chosen": chosen, "avatar": customer(s, &space, &email),
                        "gravatar_default": gravatar_default(s) }),
            )
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct PictureReq {
    /// `none`, `upload` or `gravatar`.
    #[serde(rename = "use")]
    pub choice: String,
    /// The picture, base64 (`upload`).
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub stamp: String,
    #[serde(default)]
    pub nonce: String,
}

/// `POST /v1/public/desk/{slug}/picture {use, data?, stamp, nonce}`.
pub async fn pub_set_picture(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(b): Json<PictureReq>,
) -> ApiResult {
    let ip = crate::desk::ip_key(&addr, &h);
    crate::desk::limit(&format!("pic:{ip}"), 10, 3_600_000)?;
    let (s2, sl, h2, st, no) = (
        srv.clone(),
        slug.clone(),
        h.clone(),
        b.stamp.clone(),
        b.nonce.clone(),
    );
    let (space, email) = blocking(move || {
        s2.with_store(|s| {
            let (space, email) = customer_of(s, &sl, &h2)?;
            let (_, c) = crate::desk::desk_by_slug(s, &sl)?;
            crate::desk::check_pow(s, &sl, &st, &no, c.pow_bits)?;
            Ok((space, email))
        })
    })
    .await?;
    crate::desk::limit(&format!("pic:{email}"), 20, DAY)?;
    let out = set_customer(&srv, &space, &email, b.choice.trim(), b.data.as_deref())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(out))
}

// MARK: background

/// Fetches wanted Gravatars, and sweeps pictures nothing uses every hour.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut last_sweep = 0i64;
        loop {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), WAKE.notified()).await;
            let s2 = srv.clone();
            let batch: Vec<String> = blocking(move || {
                s2.with_store(|s| {
                    let mut q = s.conn().prepare(
                        "SELECT email_hash FROM srv_gravatar_wanted ORDER BY at LIMIT 50",
                    )?;
                    let rows = q
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?;
                    Ok(rows)
                })
            })
            .await
            .unwrap_or_default();
            for key in batch {
                let _ = fetch_gravatar_by_hash(&srv, key.clone()).await;
                let s2 = srv.clone();
                let _ = blocking(move || {
                    s2.with_store(|s| {
                        s.conn().execute(
                            "DELETE FROM srv_gravatar_wanted WHERE email_hash = ?1",
                            [key],
                        )?;
                        Ok(())
                    })
                })
                .await;
            }
            if now_ms() - last_sweep > 3_600_000 {
                last_sweep = now_ms();
                let s2 = srv.clone();
                let _ = tokio::task::spawn_blocking(move || s2.with_store(|s| sweep(s))).await;
            }
        }
    });
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/avatars/{key}", get(get_avatar))
        .route(
            "/v1/avatar",
            axum::routing::put(put_avatar)
                .post(post_avatar)
                .delete(delete_avatar),
        )
        .route("/v1/federation/avatars/{hash}", get(s2s_get))
}
