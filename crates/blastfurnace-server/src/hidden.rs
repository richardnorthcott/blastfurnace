// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hidden admins (feature `accounts.hidden`): a server admin may take their
//! own account out of what the rest of the team sees.
//!
//! While an account is hidden, its row in `accounts` holds a stand-in
//! ("Server admin", `@server-admin`, no picture) and the real handle, name
//! and picture wait in `srv_hidden_accounts`. Everything that names people
//! reads `accounts`, so notifications, bridges, exports, mail and other
//! servers all get the stand-in without a rule of their own, and a feature
//! that forgets about hiding still can't give the name away. What needs the
//! real one asks here: signing in, the directory for other server admins,
//! provisioning, and the command line.
//!
//! What hiding doesn't do, on purpose:
//!
//! - **It isn't secret that there is such an admin.** Everyone can ask how
//!   many there are, and whether one is in a space they're in, so nobody is
//!   misled about who can read what they write.
//! - **Direct messages and encrypted spaces list everyone.** There the
//!   stand-in stays in the list of members.
//! - **The signed log and the audit log are as they were.** Events keep the
//!   account's id; the audit log records hiding and showing.

use crate::{auth, blocking, db, onboarding, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, AccountInfo, DeviceInfo};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_hidden_accounts(
    account TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    avatar TEXT,
    since INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_stand_ins(
    account TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE
);
"#;

const STAND_IN_HANDLE: &str = "server-admin";
const STAND_IN_NAME: &str = blastfurnace_engine::HIDDEN_NAME;

/// The accounts that are hidden, oldest first.
pub fn ids(s: &Store) -> Result<Vec<String>> {
    let mut q = s
        .conn()
        .prepare("SELECT account FROM srv_hidden_accounts ORDER BY since, account")?;
    let v = q
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

/// Who a hidden account really is; `None` for one that isn't hidden.
fn real(s: &Store, account: &str) -> Result<Option<AccountInfo>> {
    Ok(s.conn()
        .query_row(
            "SELECT account, handle, name, avatar FROM srv_hidden_accounts WHERE account = ?1",
            [account],
            |r| {
                Ok(AccountInfo {
                    id: r.get(0)?,
                    handle: r.get(1)?,
                    name: r.get(2)?,
                    agent: false,
                    avatar: r.get(3)?,
                })
            },
        )
        .optional()?)
}

/// An account as its owner knows it: the handle it signs in with, its own
/// name and picture. For its owner and the server's operator only.
pub fn own(s: &Store, account: &str) -> Result<Option<AccountInfo>> {
    match real(s, account)? {
        Some(a) => Ok(Some(a)),
        None => s.account(account),
    }
}

/// The account that signs in with `handle`. A stand-in's handle is nobody's
/// to sign in with.
pub fn by_own_handle(s: &Store, handle: &str) -> Result<Option<AccountInfo>> {
    let h = handle.trim().trim_start_matches('@').to_lowercase();
    let id: Option<String> = s
        .conn()
        .query_row(
            "SELECT account FROM srv_hidden_accounts WHERE handle = ?1",
            [&h],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        return real(s, &id);
    }
    match s.account_by_handle(&h)? {
        Some(a) if real(s, &a.id)?.is_some() => Ok(None),
        a => Ok(a),
    }
}

/// Whether a handle is kept for an account that is, or was, hidden.
pub fn reserved(s: &Store, handle: &str) -> Result<bool> {
    Ok(s.conn()
        .prepare(
            "SELECT 1 FROM srv_hidden_accounts WHERE handle = ?1
             UNION ALL SELECT 1 FROM srv_stand_ins WHERE handle = ?1",
        )?
        .exists([handle])?)
}

/// Whether `viewer` is told who hidden accounts are: server admins are.
fn sees(s: &Store, viewer: &str) -> Result<bool> {
    Ok(db::is_admin(s, viewer)? && s.account(viewer)?.is_some_and(|a| !a.agent))
}

/// Finishes the directory for `viewer`: which accounts are hidden, their
/// real names for server admins, and for others nothing in the names of
/// their devices. The handle stays the stand-in's for everyone, so a
/// mention means the same person on every device.
pub fn directory(
    s: &Store,
    viewer: &str,
    accounts: &mut [AccountInfo],
    devices: &mut [DeviceInfo],
) -> Result<Value> {
    let ids = ids(s)?;
    let sees = sees(s, viewer)?;
    if sees {
        for a in accounts.iter_mut().filter(|a| ids.contains(&a.id)) {
            if let Some(r) = real(s, &a.id)? {
                a.name = r.name;
                a.avatar = r.avatar;
            }
        }
    } else {
        for d in devices.iter_mut().filter(|d| ids.contains(&d.account)) {
            d.name = "Device".into();
        }
    }
    Ok(json!({"accounts": ids, "named": sees}))
}

/// The devices of an account, as other servers may see them.
pub fn devices_for_others(s: &Store, account: &str) -> Result<Vec<DeviceInfo>> {
    let mut v = s.devices_of(account)?;
    if real(s, account)?.is_some() {
        for d in &mut v {
            d.name = "Device".into();
        }
    }
    Ok(v)
}

/// The hidden accounts to leave out of a list for `viewer`.
pub fn unlisted_for(s: &Store, viewer: &str) -> Result<Vec<String>> {
    if sees(s, viewer)? {
        return Ok(vec![]);
    }
    let mut v = ids(s)?;
    v.retain(|a| a != viewer);
    Ok(v)
}

/// Changes the name of an account, hidden or not.
pub fn set_name(s: &Store, account: &str, name: &str) -> Result<()> {
    let n = s.conn().execute(
        "UPDATE srv_hidden_accounts SET name = ?2 WHERE account = ?1",
        params![account, name],
    )?;
    if n == 0 {
        s.conn().execute(
            "UPDATE accounts SET name = ?2 WHERE id = ?1",
            params![account, name],
        )?;
    }
    Ok(())
}

/// Changes the picture of an account, hidden or not.
pub fn set_avatar(s: &Store, account: &str, hash: Option<&str>) -> Result<()> {
    let n = s.conn().execute(
        "UPDATE srv_hidden_accounts SET avatar = ?2 WHERE account = ?1",
        params![account, hash],
    )?;
    if n == 0 {
        s.conn().execute(
            "UPDATE accounts SET avatar = ?2 WHERE id = ?1",
            params![account, hash],
        )?;
    }
    Ok(())
}

/// The stand-in's handle for an account: the same one each time it hides,
/// and never another account's, so a device that was away can't find one
/// handle on two accounts.
fn stand_in(s: &Store, account: &str) -> Result<String> {
    let had: Option<String> = s
        .conn()
        .query_row(
            "SELECT handle FROM srv_stand_ins WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(h) = had {
        return Ok(h);
    }
    for i in 1..1000 {
        let h = if i == 1 {
            STAND_IN_HANDLE.to_string()
        } else {
            format!("{STAND_IN_HANDLE}-{i}")
        };
        if s.account_by_handle(&h)?.is_none() && !crate::chat::group_handle_taken(s, &h)? {
            s.conn().execute(
                "INSERT INTO srv_stand_ins(account, handle) VALUES (?1, ?2)",
                [account, &h],
            )?;
            return Ok(h);
        }
    }
    anyhow::bail!("no free handle for a hidden admin")
}

/// Hides or shows `account`, at its owner's word.
pub fn set(s: &Store, account: &str, hide: bool) -> Result<()> {
    let hidden = real(s, account)?;
    if hide == hidden.is_some() {
        return Ok(());
    }
    let tx = s.conn().unchecked_transaction()?;
    if let Some(a) = hidden {
        s.conn().execute(
            "DELETE FROM srv_hidden_accounts WHERE account = ?1",
            [account],
        )?;
        s.upsert_account(&a)?;
    } else {
        ensure!(
            sees(s, account)?,
            "forbidden: only a server admin can hide their account"
        );
        let a = s.account(account)?.context("no such account")?;
        let handle = stand_in(s, account)?;
        s.conn().execute(
            "INSERT INTO srv_hidden_accounts(account, handle, name, avatar, since) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![a.id, a.handle, a.name, a.avatar, now_ms()],
        )?;
        s.upsert_account(&AccountInfo {
            id: a.id,
            handle,
            name: STAND_IN_NAME.into(),
            agent: false,
            avatar: None,
        })?;
    }
    // The names of direct messages with them, for the web app and mail.
    s.rename_direct_messages(&ids(s)?)?;
    db::bump_directory(s)?;
    db::audit(
        s,
        account,
        if hide {
            "account_hidden"
        } else {
            "account_shown"
        },
        "",
    )?;
    tx.commit()?;
    Ok(())
}

/// Shows accounts that are hidden but no longer a server admin's.
pub fn settle(s: &Store) -> Result<()> {
    for a in ids(s)? {
        if !db::is_admin(s, &a)? {
            set(s, &a, false)?;
        }
    }
    Ok(())
}

/// What `account` may know: whether it is hidden or could be, and for
/// everyone how many admins aren't listed.
fn view(s: &Store, account: &str) -> Result<Value> {
    let me = real(s, account)?;
    let mut v = json!({
        "hidden": me.is_some(),
        "can_hide": sees(s, account)?,
        "unlisted_admins": ids(s)?.len(),
    });
    if let Some(a) = me {
        let shown = s.account(account)?.context("no such account")?;
        v["signs_in_as"] = json!(a.handle);
        v["shown_as"] = json!({"handle": shown.handle, "name": shown.name});
    }
    Ok(v)
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/account/hidden", get(r_get).put(r_put))
}

/// Whether your account is hidden, and how many admins aren't listed.
async fn r_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| view(s, &a.account))).await?,
    ))
}

#[derive(Deserialize)]
struct Hide {
    hidden: bool,
}

/// Hides your own account from the rest of the team, or shows it again
/// (server admins, in person).
async fn r_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Hide>) -> ApiResult {
    let a = onboarding::in_person(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || {
        s2.with_store(|s| {
            set(s, &a.account, b.hidden)?;
            view(s, &a.account)
        })
    })
    .await?;
    srv.wake_all();
    Ok(Json(v))
}
