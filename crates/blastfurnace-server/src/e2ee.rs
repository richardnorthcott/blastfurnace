// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end encrypted spaces on the server (feature `e2ee`, spec §16).
//!
//! The server never holds an MLS key. It keeps each device's key packages
//! (one-time ones and a last-resort one) and hands them out to members of
//! a space that the device's account is in; it orders the space's sealed
//! events and MLS commits like any others (the engine takes one commit per
//! epoch); and it refuses what would need the words: its AI, forge hooks,
//! bridges and its own bot. Key packages of another company's people come
//! from their own server, over a signed federation request.

use crate::federation::{self, home_of};
use crate::{auth, blocking, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Result};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{e2ee as pe, now_ms, unb64, DeviceInfo, Op, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_e2ee_key_packages(
    device TEXT NOT NULL,
    kp TEXT NOT NULL,
    last_resort INTEGER NOT NULL DEFAULT 0,
    uploaded_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_e2ee_kp_device ON srv_e2ee_key_packages(device, last_resort);
"#;

/// One-time key packages kept per device.
const MAX_STORED: i64 = 100;
/// Key packages one upload may carry.
const MAX_UPLOAD: usize = 100;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/v1/e2ee/key_packages",
            get(get_key_packages).put(put_key_packages),
        )
        .route("/v1/e2ee/claim", post(claim))
        .route("/v1/federation/e2ee/claim", post(s2s_claim))
}

/// Refuses a server feature that needs the words of an encrypted space.
pub fn refuse(s: &Store, space: &str, what: &str) -> Result<()> {
    if s.space_e2ee(space)?.unwrap_or(false) {
        bail!(
            "forbidden: this space is end-to-end encrypted, so the server can't read it: {what} isn't available here. Search and AI run on members' devices, or through an agent that is a member"
        );
    }
    Ok(())
}

/// Rules the server adds for encrypted spaces on top of the engine's: its
/// own bot (which signs forge, bridge and connector posts) stays out.
pub fn guard(s: &Store, ev: &Signed, bot: &str) -> Result<()> {
    if let Op::MemberSet { account, .. } = &ev.event.op {
        if account == bot {
            refuse(
                s,
                &ev.event.space,
                "the server's bot (forges, bridges, connectors)",
            )?;
        }
    }
    Ok(())
}

fn check_package(kp: &str) -> Result<()> {
    let raw = unb64(kp)?;
    ensure!(
        !raw.is_empty() && raw.len() <= pe::MAX_KEY_PACKAGE,
        "invalid: a key package is 1 byte to 16 KiB"
    );
    Ok(())
}

async fn get_key_packages(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let count: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 0",
                [&a.device],
                |r| r.get(0),
            )?;
            let lr: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT max(uploaded_at) FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 1",
                    [&a.device],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            Ok(json!({"device": a.device, "count": count, "last_resort_at": lr}))
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Upload {
    #[serde(default)]
    packages: Vec<String>,
    #[serde(default)]
    last_resort: Option<String>,
}

/// A device stocks its own key packages. The server can't check them; the
/// devices that claim them do (spec §16.3).
async fn put_key_packages(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(u): Json<Upload>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if !a.device.starts_with("d_") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: key packages come from a device".into(),
        ));
    }
    let out = blocking(move || {
        ensure!(
            u.packages.len() <= MAX_UPLOAD,
            "invalid: at most {MAX_UPLOAD} key packages at a time"
        );
        for p in u.packages.iter().chain(u.last_resort.iter()) {
            check_package(p)?;
        }
        srv.with_store(|s| {
            let now = now_ms();
            let tx = s.conn().unchecked_transaction()?;
            for p in &u.packages {
                tx.execute(
                    "INSERT INTO srv_e2ee_key_packages(device, kp, last_resort, uploaded_at) VALUES (?1, ?2, 0, ?3)",
                    params![a.device, p, now],
                )?;
            }
            // Keep the newest; a device that uploads too many loses the oldest.
            tx.execute(
                "DELETE FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 0 AND rowid NOT IN
                   (SELECT rowid FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 0
                    ORDER BY rowid DESC LIMIT ?2)",
                params![a.device, MAX_STORED],
            )?;
            if let Some(lr) = &u.last_resort {
                tx.execute(
                    "DELETE FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 1",
                    [&a.device],
                )?;
                tx.execute(
                    "INSERT INTO srv_e2ee_key_packages(device, kp, last_resort, uploaded_at) VALUES (?1, ?2, 1, ?3)",
                    params![a.device, lr, now],
                )?;
            }
            tx.commit()?;
            let count: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 0",
                [&a.device],
                |r| r.get(0),
            )?;
            Ok(json!({"count": count}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// One key package for each of `account`'s devices not in `have`: a
/// one-time one (deleted as it is handed out) or, when they've run out,
/// the last-resort one.
fn take(s: &Store, account: &str, have: &[String]) -> Result<Vec<Value>> {
    let mut out = vec![];
    for d in s.devices_of(account)? {
        if d.revoked || have.contains(&d.id) {
            continue;
        }
        let one: Option<(i64, String)> = s
            .conn()
            .query_row(
                "SELECT rowid, kp FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 0
                 ORDER BY rowid LIMIT 1",
                [&d.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let kp = match one {
            Some((rowid, kp)) => {
                s.conn().execute(
                    "DELETE FROM srv_e2ee_key_packages WHERE rowid = ?1",
                    [rowid],
                )?;
                Some(kp)
            }
            None => s
                .conn()
                .query_row(
                    "SELECT kp FROM srv_e2ee_key_packages WHERE device = ?1 AND last_resort = 1
                     ORDER BY rowid DESC LIMIT 1",
                    [&d.id],
                    |r| r.get(0),
                )
                .optional()?,
        };
        if let Some(kp) = kp {
            out.push(json!({"device": d, "key_package": kp}));
        }
    }
    Ok(out)
}

#[derive(Deserialize, Clone)]
struct ClaimReq {
    space: String,
    #[serde(default)]
    accounts: Vec<String>,
    /// Devices already in the group: none of theirs is taken.
    #[serde(default)]
    have: Vec<String>,
}

/// A member's device claims key packages to add the devices of members of
/// an encrypted space to its group. Packages of another company's people
/// come from their server.
async fn claim(State(srv): State<Shared>, h: HeaderMap, Json(c): Json<ClaimReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let c2 = c.clone();
    let (mut packages, remote, me) = blocking(move || {
        ensure!(
            c2.accounts.len() <= 1000 && c2.have.len() <= 5000,
            "invalid: too many accounts"
        );
        s2.with_store(|s| {
            ensure!(s.role(&c2.space, &a.account)?.is_some(), "not found");
            ensure!(
                s.space_e2ee(&c2.space)? == Some(true),
                "invalid: this space isn't end-to-end encrypted"
            );
            let mut local = vec![];
            let mut remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for acct in &c2.accounts {
                if s.role(&c2.space, acct)?.is_none() {
                    continue;
                }
                match home_of(s, acct)? {
                    Some(home) => remote.entry(home).or_default().push(acct.clone()),
                    None => local.extend(take(s, acct, &c2.have)?),
                }
            }
            Ok((local, remote, federation::settings(s).domain))
        })
    })
    .await?;
    let mut unreachable = vec![];
    for (home, accounts) in remote {
        let url = srv.with_store(|s| Ok(federation::pinned(s, &home)?.map(|p| p.url)))?;
        let Some(url) = url else {
            unreachable.push(home);
            continue;
        };
        let body = json!({"space": c.space, "accounts": accounts, "have": c.have});
        let v = match federation::send(&srv, &url, "POST", "/v1/federation/e2ee/claim", Some(&body))
            .await
        {
            Ok(v) => v,
            Err(_) => {
                unreachable.push(home);
                continue;
            }
        };
        let (h2, me2, s2) = (home.clone(), me.clone(), srv.clone());
        let got = blocking(move || {
            let dir: Vec<Value> = v["accounts"].as_array().cloned().unwrap_or_default();
            let mut devices = vec![];
            let mut out = vec![];
            for p in v["packages"].as_array().cloned().unwrap_or_default() {
                let Ok(d) = serde_json::from_value::<DeviceInfo>(p["device"].clone()) else {
                    continue;
                };
                if !accounts.contains(&d.account)
                    || check_package(p["key_package"].as_str().unwrap_or("")).is_err()
                {
                    continue;
                }
                devices.push(d);
                out.push(p);
            }
            // Their devices join our directory, vouched for by their server
            // alone (it can only speak for its own people).
            s2.with_store(|s| federation::import_directory(s, &me2, &h2, true, &dir, &devices))?;
            Ok(out)
        })
        .await;
        match got {
            Ok(p) => packages.extend(p),
            Err(_) => unreachable.push(home),
        }
    }
    Ok(Json(
        json!({"packages": packages, "unreachable": unreachable}),
    ))
}

/// Another company's server claims our people's key packages for a space
/// we share with it.
async fn s2s_claim(State(srv): State<Shared>, uri: Uri, h: HeaderMap, body: Bytes) -> ApiResult {
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let from = federation::verify(&srv, "POST", pq, &h, &body, false)
        .await
        .map_err(|e| {
            let m = e.to_string();
            if m.starts_with("unsigned") {
                ApiError(StatusCode::UNAUTHORIZED, m)
            } else {
                ApiError::from(e)
            }
        })?;
    let c: ClaimReq = serde_json::from_slice(&body)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?;
    let out = blocking(move || {
        ensure!(c.accounts.len() <= 1000, "invalid: too many accounts");
        srv.with_store(|s| {
            let linked = federation::links_where(
                s,
                "space = ?1 AND peer = ?2 AND state = 'active'",
                &[&c.space, &from.domain],
            )?;
            ensure!(
                !linked.is_empty(),
                "forbidden: no link with you for that space"
            );
            ensure!(
                s.space_e2ee(&c.space)? == Some(true),
                "invalid: that space isn't end-to-end encrypted"
            );
            let me = federation::settings(s).domain;
            let mut packages = vec![];
            let mut accounts = vec![];
            for acct in &c.accounts {
                if home_of(s, acct)?.is_some() || s.role(&c.space, acct)?.is_none() {
                    continue;
                }
                let Some(info) = s.account(acct)? else {
                    continue;
                };
                accounts.push(
                    json!({"id": info.id, "handle": info.handle, "name": info.name,
                                     "agent": info.agent, "home": me}),
                );
                packages.extend(take(s, acct, &c.have)?);
            }
            Ok(json!({"accounts": accounts, "packages": packages}))
        })
    })
    .await?;
    Ok(Json(out))
}
