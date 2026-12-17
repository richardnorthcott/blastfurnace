// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Files attached in shared spaces (spec §14.9).
//!
//! The host keeps every file attached in a space it shares, so there is
//! one place each copy fetches from:
//!
//! - **A partner's member attaches.** The partner checks the file against
//!   its own upload, as for any space, then sends the bytes to the host
//!   over the link (`POST /v1/federation/files`) before it forwards the
//!   `attach` event. The host checks the size, the SHA-256 and the type,
//!   keeps the file under the same id with the author as uploader, and so
//!   orders the event as it would its own member's.
//! - **Anyone reads.** A partner that doesn't keep a file one of its
//!   members may read (the `attach` is in its copy) fetches it once from
//!   the host (`GET /v1/federation/files/{id}?link=&account=`). The host
//!   answers only for a file live in that link's space, for an account
//!   homed at the asking server and a member of the space. The partner
//!   checks the bytes against the reference in the signed event, keeps
//!   them encrypted like its own uploads, and serves them from then on.
//!
//! Files are at most [`MAX_FILE`]; bigger ones can't be attached in a
//! shared space. Both directions carry the bytes as base64 in JSON, so a
//! relayed request (spec §16.5) carries them the same way.

use super::*;
use crate::{blocking, ApiError, ApiResult};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_proto::FileRef;
use sha2::{Digest, Sha256};

/// The largest file attached in a space shared with other companies.
pub const MAX_FILE: u64 = 20 * 1024 * 1024;
/// The largest request or answer carrying a file (base64 and JSON).
pub const MAX_BODY: usize = (MAX_FILE as usize / 3 + 1) * 4 + 64 * 1024;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/federation/files", post(s2s_put))
        .route("/v1/federation/files/{id}", get(s2s_get))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

// MARK: partner side

/// Sends the file of a partner member's `attach` to the host, once per
/// link. Answers whether it went (or had gone before).
pub async fn push(srv: &Shared, l: &Link, author: &str, file: &FileRef) -> Result<()> {
    let (sent, here) = srv.with_store(|s| {
        let sent: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM fed_files_sent WHERE link = ?1 AND file = ?2)",
            params![l.id, file.id],
            |r| r.get(0),
        )?;
        Ok((sent, crate::attachments::have(s, &file.id)?))
    })?;
    if sent || !here {
        // Not ours to send: the host checks the event and says so.
        return Ok(());
    }
    let s2 = srv.clone();
    let id = file.id.clone();
    let (have, bytes) = tokio::task::spawn_blocking(move || crate::attachments::read_all(&s2, &id))
        .await
        .map_err(|_| anyhow!("internal error"))??;
    ensure!(
        have.sha256 == file.sha256,
        "invalid: that isn't the file that was uploaded"
    );
    let url = srv
        .with_store(|s| Ok(pinned(s, &l.peer)?.map(|p| p.url)))?
        .context("no peer")?;
    let body = json!({"link": l.id, "account": author, "file": have, "data": b64(&bytes)});
    send(srv, &url, "POST", "/v1/federation/files", Some(&body)).await?;
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT OR IGNORE INTO fed_files_sent(link, file, at) VALUES (?1, ?2, ?3)",
            params![l.id, file.id, now_ms()],
        )?;
        Ok(())
    })
}

/// Before a file is read here: when this server doesn't keep it, and one
/// of the spaces it is attached in is a replica `account` belongs to,
/// fetch it from that space's host. Answers whether it fetched.
pub async fn ensure_local(srv: &Shared, account: &str, id: &str) -> Result<bool> {
    let (acct, fid) = (account.to_string(), id.to_string());
    let s2 = srv.clone();
    let found = blocking(move || {
        s2.with_store(|s| {
            if crate::attachments::have(s, &fid)? {
                return Ok(None);
            }
            for a in s.attachments(None, None, Some(&fid))? {
                let Some(l) = replica_link(s, &a.space)? else {
                    continue;
                };
                if l.state != "active" || s.role(&a.space, &acct)?.is_none() {
                    continue;
                }
                let url = pinned(s, &l.peer)?.map(|p| p.url);
                if let Some(u) = url {
                    return Ok(Some((l, u, a.file, a.by)));
                }
            }
            Ok(None)
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    let Some((l, url, want, by)) = found else {
        return Ok(false);
    };
    let r = send(
        srv,
        &url,
        "GET",
        &format!(
            "/v1/federation/files/{}?link={}&account={}",
            want.id, l.id, account
        ),
        None,
    )
    .await?;
    let bytes = unb64(r["data"].as_str().unwrap_or(""))?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "invalid: the host sent too large a file"
    );
    // The reference comes from the signed event, not from the answer.
    let s2 = srv.clone();
    tokio::task::spawn_blocking(move || crate::attachments::store_remote(&s2, &want, &bytes, &by))
        .await
        .map_err(|_| anyhow!("internal error"))??;
    Ok(true)
}

// MARK: host side

fn api(e: anyhow::Error) -> ApiError {
    let m = e.to_string();
    if m.starts_with("unsigned") {
        return ApiError(StatusCode::UNAUTHORIZED, m);
    }
    if m.starts_with("offline") {
        return ApiError(StatusCode::BAD_GATEWAY, m);
    }
    if m.starts_with("too large") {
        return ApiError(StatusCode::PAYLOAD_TOO_LARGE, m);
    }
    ApiError::from(e)
}

/// The host's link with `from` for a shared space, and that `account` is
/// one of `from`'s people in it.
fn linked(s: &Store, link_id: &str, from: &str, account: &str) -> Result<Link> {
    let l = link(s, link_id)?.context("not found")?;
    ensure!(
        l.role == "host" && l.peer == from,
        "forbidden: no such link with {from}"
    );
    ensure!(l.state == "active", "forbidden: the link is {}", l.state);
    ensure!(
        home_of(s, account)?.as_deref() == Some(from),
        "forbidden: {from} can only speak for its own people"
    );
    ensure!(
        s.role(&l.space, account)?.is_some(),
        "forbidden: {account} isn't in the space"
    );
    Ok(l)
}

/// A partner sends the file of its member's coming `attach`.
async fn s2s_put(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = verify_max(&srv, "POST", pq, &h, &body, false, MAX_BODY)
        .await
        .map_err(api)?;
    let b: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?;
    let file: FileRef = serde_json::from_value(b["file"].clone())
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: file: {e}")))?;
    if file.size > MAX_FILE {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "too large: files shared with other companies are at most {} MiB",
                MAX_FILE >> 20
            ),
        ));
    }
    let bytes = unb64(b["data"].as_str().unwrap_or(""))
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid: data".into()))?;
    let (lid, account) = (
        b["link"].as_str().unwrap_or("").to_string(),
        b["account"].as_str().unwrap_or("").to_string(),
    );
    let s2 = srv.clone();
    let f2 = file.clone();
    blocking(move || {
        let l = s2.with_store(|s| linked(s, &lid, &from.domain, &account))?;
        ensure!(
            !l.muted,
            "forbidden: {} is muted in this space",
            from.domain
        );
        crate::attachments::store_remote(&s2, &f2, &bytes, &account)?;
        s2.with_store(|s| {
            db::audit(
                s,
                "-",
                "federation_file_received",
                &format!("{} from {} for {}", f2.id, from.domain, l.space),
            )
        })
    })
    .await
    .map_err(|e| api(anyhow!(e.1)))?;
    Ok(Json(json!({"file": file.id, "stored": true})))
}

#[derive(Deserialize)]
struct GetQ {
    link: String,
    account: String,
}

/// A partner fetches a file attached in the space it shares, for one of
/// its members.
async fn s2s_get(
    State(srv): State<Shared>,
    uri: Uri,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<GetQ>,
) -> ApiResult {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = verify(&srv, "GET", pq, &h, &[], false).await.map_err(api)?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let l = linked(s, &q.link, &from.domain, &q.account)?;
            ensure!(
                !s.attachments(Some(&l.space), None, Some(&id))?.is_empty(),
                "not found: no such file in this space"
            );
            Ok(())
        })?;
        let (file, bytes) = crate::attachments::read_all(&s2, &id)?;
        ensure!(
            file.size <= MAX_FILE,
            "too large: files shared with other companies are at most {} MiB",
            MAX_FILE >> 20
        );
        let sha = hex::encode(Sha256::digest(&bytes));
        ensure!(sha == file.sha256, "a stored file is damaged");
        Ok(json!({"file": file, "data": b64(&bytes)}))
    })
    .await
    .map_err(|e| api(anyhow!(e.1)))?;
    Ok(Json(out))
}
