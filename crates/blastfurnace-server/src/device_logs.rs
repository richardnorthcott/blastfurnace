// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Accounts' device logs (feature `devices.log`): the server keeps each
//! account's signed log and hands it out, but can't extend it. Every entry
//! is checked with [`blastfurnace_proto::devicelog::State::apply`] before it
//! is kept, the same check every client makes, so a server that lets a bad
//! entry through is caught by the clients anyway.
//!
//! A recovery without a code (`recover`, a new generation) waits 72 hours
//! when one of the account's trusted devices was used in the last 30 days,
//! and that device can cancel it. This stops someone who only has the
//! password, not a server that lies.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::devicelog::{self, Kind, Signed};
use blastfurnace_proto::{now_ms, PublicDeviceKey};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_device_logs(
    account TEXT NOT NULL,
    n INTEGER NOT NULL,
    gen INTEGER NOT NULL,
    head TEXT NOT NULL,
    json TEXT NOT NULL,
    PRIMARY KEY(account, n)
);
CREATE TABLE IF NOT EXISTS srv_verifications(
    owner TEXT NOT NULL,
    account TEXT NOT NULL,
    json TEXT NOT NULL,
    ts INTEGER NOT NULL,
    PRIMARY KEY(owner, account)
);
CREATE TABLE IF NOT EXISTS srv_log_recoveries(
    account TEXT PRIMARY KEY,
    json TEXT NOT NULL,
    ready_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// How long a recovery without a code waits when the account was in use.
const RECOVERY_WAIT: i64 = 72 * 3_600_000;
/// "In use": a trusted device signed in within this long.
const IN_USE: i64 = 30 * 86_400_000;
/// Entries per answer.
const PAGE: i64 = 200;

/// An account's log, oldest first.
pub fn log_of(s: &Store, account: &str, from: i64) -> Result<Vec<Signed>> {
    let mut q = s.conn().prepare(
        "SELECT json FROM srv_device_logs WHERE account = ?1 AND n >= ?2 ORDER BY n LIMIT ?3",
    )?;
    let v = q
        .query_map(params![account, from, PAGE], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    v.iter().map(|j| Ok(serde_json::from_str(j)?)).collect()
}

fn all_of(s: &Store, account: &str) -> Result<Vec<Signed>> {
    let mut q = s
        .conn()
        .prepare("SELECT json FROM srv_device_logs WHERE account = ?1 ORDER BY n")?;
    let v = q
        .query_map([account], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    v.iter().map(|j| Ok(serde_json::from_str(j)?)).collect()
}

/// `{n, head}` of every account's log, for the directory.
pub fn heads(s: &Store) -> Result<HashMap<String, Value>> {
    let mut q = s.conn().prepare(
        "SELECT account, n, head FROM srv_device_logs d
         WHERE n = (SELECT max(n) FROM srv_device_logs WHERE account = d.account)",
    )?;
    let v = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                json!({"n": r.get::<_, i64>(1)? + 1, "head": r.get::<_, String>(2)?}),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn key_in_directory(s: &Store, account: &str, device: &str) -> Result<Option<PublicDeviceKey>> {
    Ok(s.devices_of(account)?
        .into_iter()
        .find(|d| d.id == device)
        .and_then(|d| PublicDeviceKey::from_b64(&d.public).ok()))
}

/// The log's state now, checked from the start.
pub fn state(s: &Store, account: &str) -> Result<devicelog::State> {
    let devs = s.devices_of(account)?;
    let key_of = |id: &str| {
        devs.iter()
            .find(|d| d.id == id)
            .and_then(|d| PublicDeviceKey::from_b64(&d.public).ok())
    };
    devicelog::replay(account, &all_of(s, account)?, &key_of)
}

/// Mirrors which devices `account`'s log approves into the engine's
/// `device_trust`, where the host's rules for high-security spaces look.
fn mirror(s: &Store, account: &str) -> Result<()> {
    let st = state(s, account)?;
    s.conn()
        .execute("DELETE FROM device_trust WHERE account = ?1", [account])?;
    for (id, t) in &st.keys {
        if t.role == devicelog::Role::Device && !t.revoked && t.gen == st.gen {
            s.conn().execute(
                "INSERT OR REPLACE INTO device_trust(device, account, gen) VALUES (?1, ?2, ?3)",
                params![id, account, st.gen as i64],
            )?;
        }
    }
    Ok(())
}

/// Keeps entries after checking each; answers the new `{n, head}`.
/// `publics` gives keys of devices not yet in the directory (one being
/// paired).
fn append(
    s: &Store,
    account: &str,
    device: &str,
    entries: &[Signed],
    publics: &HashMap<String, String>,
) -> Result<Value> {
    ensure!(
        !entries.is_empty() && entries.len() <= 50,
        "invalid: 1 to 50 entries"
    );
    let mut st = state(s, account)?;
    let tx = s.conn().unchecked_transaction()?;
    for e in entries {
        let key = |id: &str| -> Result<Option<PublicDeviceKey>> {
            if let Some(k) = key_in_directory(s, account, id)? {
                return Ok(Some(k));
            }
            match publics.get(id) {
                Some(p) => Ok(Some(PublicDeviceKey::from_b64(p)?)),
                None => Ok(None),
            }
        };
        let signer = key(&e.entry.by)?;
        let subject = match e.entry.role {
            devicelog::Role::Device => key(&e.entry.device)?,
            devicelog::Role::Recovery => None,
        };
        // Signed by this device, or by the recovery code for this device.
        let by_code = st
            .keys
            .get(&e.entry.by)
            .is_some_and(|k| k.role == devicelog::Role::Recovery);
        ensure!(
            e.entry.by == device || (by_code && e.entry.device == device),
            "forbidden: entries are signed by this device, or by the recovery code for it"
        );
        if e.entry.kind == Kind::Recover {
            bail!("invalid: send a recovery on its own (POST /v1/device_logs/recover)");
        }
        let head = st.apply(e, signer.as_ref(), subject.as_ref())?;
        s.conn().execute(
            "INSERT INTO srv_device_logs(account, n, gen, head, json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                account,
                e.entry.n as i64,
                e.entry.gen as i64,
                head,
                serde_json::to_string(e)?
            ],
        )?;
        // A revocation in the log revokes in the directory too.
        if e.entry.kind == Kind::Revoke && e.entry.role == devicelog::Role::Device {
            s.conn().execute(
                "UPDATE devices SET revoked = 1 WHERE id = ?1 AND account = ?2",
                params![e.entry.device, account],
            )?;
        }
    }
    mirror(s, account)?;
    db::bump_directory(s)?;
    db::audit(
        s,
        account,
        "device_log",
        &format!("{} entries, now {}", entries.len(), st.len),
    )?;
    tx.commit()?;
    Ok(json!({"n": st.len, "head": st.head, "gen": st.gen}))
}

/// Applies a recovery whose wait is over.
fn settle(s: &Store, account: &str) -> Result<()> {
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT json, ready_at FROM srv_log_recoveries WHERE account = ?1",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((j, ready)) = row else { return Ok(()) };
    if ready > now_ms() {
        return Ok(());
    }
    let e: Signed = serde_json::from_str(&j)?;
    s.conn().execute(
        "DELETE FROM srv_log_recoveries WHERE account = ?1",
        [account],
    )?;
    let mut st = state(s, account)?;
    let k = key_in_directory(s, account, &e.entry.device)?;
    if let Ok(head) = st.apply(&e, k.as_ref(), k.as_ref()) {
        s.conn().execute(
            "INSERT INTO srv_device_logs(account, n, gen, head, json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![account, e.entry.n as i64, e.entry.gen as i64, head, j],
        )?;
        mirror(s, account)?;
        db::bump_directory(s)?;
        db::audit(s, account, "device_log_recovered", &e.entry.device)?;
    }
    Ok(())
}

/// Whether a device the log trusts signed in lately.
fn in_use(s: &Store, account: &str, st: &devicelog::State) -> Result<bool> {
    let mut q = s.conn().prepare(
        "SELECT device, max(last_used) FROM srv_tokens WHERE account = ?1 GROUP BY device",
    )?;
    let rows: Vec<(String, i64)> = q
        .query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let since = now_ms() - IN_USE;
    Ok(rows.iter().any(|(d, t)| st.trusts(d) && *t > since))
}

// MARK: HTTP

/// `POST /v1/device_logs {entries, publics?}`: extend your own log.
async fn r_append(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let entries: Vec<Signed> = serde_json::from_value(b["entries"].clone())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid: entries".into()))?;
    let publics: HashMap<String, String> =
        serde_json::from_value(b["publics"].clone()).unwrap_or_default();
    let out = blocking(move || {
        srv.with_store(|s| {
            ensure!(
                entries.iter().all(|e| e.entry.account == a.account),
                "forbidden: only your own log"
            );
            settle(s, &a.account)?;
            append(s, &a.account, &a.device, &entries, &publics)
        })
    })
    .await?;
    Ok(Json(out))
}

/// `POST /v1/device_logs/get {want: {"a_…": next_n}}` → `{logs: {"a_…":
/// [{entry, sig}]}}`.
async fn r_get(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    auth(&srv, &h).await?;
    let want: HashMap<String, i64> = serde_json::from_value(b["want"].clone())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid: want".into()))?;
    if want.len() > 500 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: at most 500 accounts".into(),
        ));
    }
    let out = blocking(move || {
        srv.with_store(|s| {
            let mut logs = serde_json::Map::new();
            let mut more = false;
            for (acct, from) in want {
                settle(s, &acct)?;
                let l = log_of(s, &acct, from.max(0))?;
                more |= l.len() as i64 == PAGE;
                logs.insert(acct, json!(l));
            }
            Ok(json!({"logs": logs, "more": more}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `POST /v1/device_logs/recover {entry}`: start again without a code.
/// Waits 72 hours when a trusted device was in use lately → `{waiting_until}`,
/// else applies it → `{n, head, gen}`.
async fn r_recover(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let e: Signed = serde_json::from_value(b["entry"].clone())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid: entry".into()))?;
    let out = blocking(move || {
        srv.with_store(|s| {
            ensure!(e.entry.account == a.account && e.entry.kind == Kind::Recover, "invalid: a recover entry for your account");
            ensure!(e.entry.device == a.device, "forbidden: a recovery names this device");
            settle(s, &a.account)?;
            let mut st = state(s, &a.account)?;
            let k = key_in_directory(s, &a.account, &a.device)?.context("this device isn't in the directory")?;
            // Checked now, applied now or later.
            st.clone().apply(&e, Some(&k), Some(&k))?;
            if in_use(s, &a.account, &st)? {
                let ready = now_ms() + RECOVERY_WAIT;
                s.conn().execute(
                    "INSERT INTO srv_log_recoveries(account, json, ready_at, created_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(account) DO UPDATE SET json = excluded.json, ready_at = excluded.ready_at, created_at = excluded.created_at",
                    params![a.account, serde_json::to_string(&e)?, ready, now_ms()],
                )?;
                db::audit(s, &a.account, "device_log_recovery_waiting", &a.device)?;
                return Ok(json!({"waiting_until": ready}));
            }
            let head = st.apply(&e, Some(&k), Some(&k))?;
            s.conn().execute(
                "INSERT INTO srv_device_logs(account, n, gen, head, json) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![a.account, e.entry.n as i64, e.entry.gen as i64, head, serde_json::to_string(&e)?],
            )?;
            mirror(s, &a.account)?;
            db::bump_directory(s)?;
            db::audit(s, &a.account, "device_log_recovered", &a.device)?;
            Ok(json!({"n": st.len, "head": st.head, "gen": st.gen}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `POST /v1/device_logs/recover/cancel`: from a trusted device.
async fn r_cancel(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let st = state(s, &a.account)?;
            ensure!(
                st.trusts(&a.device),
                "forbidden: only a device your log trusts can cancel a recovery"
            );
            let n = s.conn().execute(
                "DELETE FROM srv_log_recoveries WHERE account = ?1",
                [&a.account],
            )?;
            ensure!(n > 0, "not found: no recovery is waiting");
            db::audit(s, &a.account, "device_log_recovery_cancelled", &a.device)?;
            Ok(json!({"cancelled": true}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `GET`-like: your own log's state and any waiting recovery.
async fn r_mine(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            settle(s, &a.account)?;
            let waiting: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT ready_at FROM srv_log_recoveries WHERE account = ?1",
                    [&a.account],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(json!({"log": all_of(s, &a.account)?, "waiting_until": waiting}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `GET /v1/verifications`: your own signed statements about who you
/// verified (feature `devices.verify`), for your other devices.
async fn r_verifications(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let mut q = s
                .conn()
                .prepare("SELECT json FROM srv_verifications WHERE owner = ?1 ORDER BY account")?;
            let v = q
                .query_map([&a.account], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let v: Vec<Value> = v
                .iter()
                .filter_map(|j| serde_json::from_str(j).ok())
                .collect();
            Ok(json!({"verifications": v}))
        })
    })
    .await?;
    Ok(Json(out))
}

/// `PUT /v1/verifications {statement, sig}`: keep one, signed by this
/// device; a newer one for the same person replaces it.
async fn r_put_verification(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let sv: devicelog::SignedVerification = serde_json::from_value(b)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid: {statement, sig}".into()))?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let st = &sv.statement;
            ensure!(
                st.owner == a.account && st.by == a.device,
                "forbidden: only your own statements, signed by this device"
            );
            let k = key_in_directory(s, &a.account, &a.device)?
                .context("this device isn't in the directory")?;
            sv.check(&k).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
            let n = s.conn().execute(
                "INSERT INTO srv_verifications(owner, account, json, ts) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(owner, account) DO UPDATE SET json = excluded.json, ts = excluded.ts
                 WHERE excluded.ts > srv_verifications.ts",
                params![a.account, st.account, serde_json::to_string(&sv)?, st.ts],
            )?;
            Ok(json!({"kept": n > 0}))
        })
    })
    .await?;
    Ok(Json(out))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/device_logs", post(r_append))
        .route("/v1/device_logs/get", post(r_get))
        .route("/v1/device_logs/mine", post(r_mine))
        .route("/v1/device_logs/recover", post(r_recover))
        .route("/v1/device_logs/recover/cancel", post(r_cancel))
        .route(
            "/v1/verifications",
            axum::routing::get(r_verifications).put(r_put_verification),
        )
}
