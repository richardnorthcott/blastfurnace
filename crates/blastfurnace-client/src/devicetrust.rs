// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Your devices' log (feature `devices.log`): which devices you trust,
//! signed by your own devices, so a device the server adds on its own is
//! seen as unapproved. See `blastfurnace_proto::devicelog` and
//! docs/protocol/onboarding.md.
//!
//! A new account starts its log at registration. An account made before
//! starts it with `device_log_start`, naming its other devices that are
//! really its own. Pairing from a trusted device adds the new one;
//! revoking a device revokes it in the log; a recovery code adds a device
//! when every trusted one is lost; `device_recover` without a code starts
//! the log again (everyone sees "keys changed"), after 72 hours when the
//! account was in use.

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::devicelog::{self, Basis, Entry, Kind, Role, Signed};
use blastfurnace_proto::{now_ms, PublicDeviceKey};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

const T: Duration = Duration::from_secs(30);

/// Your account's devices: `(id, name, public, revoked)`.
fn devices(c: &Client, sess: &Session) -> Result<Vec<(String, String, String, bool)>> {
    let me = c.get(sess, "/v1/me", T)?;
    Ok(me["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            (
                d["id"].as_str().unwrap_or("").to_string(),
                d["name"].as_str().unwrap_or("").to_string(),
                d["public"].as_str().unwrap_or("").to_string(),
                d["revoked"].as_bool().unwrap_or(false),
            )
        })
        .collect())
}

/// Your log from the server, checked; and a recovery waiting, if any.
fn mine(c: &Client, sess: &Session) -> Result<(devicelog::State, Vec<Signed>, Option<i64>)> {
    let v = c.post(sess, "/v1/device_logs/mine", &json!({}))?;
    let log: Vec<Signed> = serde_json::from_value(v["log"].clone()).context("bad log")?;
    let devs = devices(c, sess)?;
    let key_of = |id: &str| {
        devs.iter()
            .find(|d| d.0 == id)
            .and_then(|d| PublicDeviceKey::from_b64(&d.2).ok())
    };
    let st = devicelog::replay(&sess.account, &log, &key_of)
        .context("conflict: the server's copy of your device log doesn't check out")?;
    Ok((st, log, v["waiting_until"].as_i64()))
}

fn entry(
    st: &devicelog::State,
    kind: Kind,
    device: &PublicDeviceKey,
    by: &str,
    basis: Basis,
) -> Entry {
    Entry {
        v: 1,
        account: st.account.clone(),
        n: st.len,
        gen: if kind == Kind::Recover {
            st.gen + 1
        } else {
            st.gen
        },
        prev: st.head.clone(),
        kind,
        role: Role::Device,
        device: device.id(),
        key: devicelog::key_hash(device),
        public: None,
        by: by.into(),
        basis,
        ts: now_ms(),
    }
}

/// Sends entries, applying them to `st` first so the next one follows.
fn send(c: &Client, sess: &Session, entries: Vec<Signed>, publics: Value) -> Result<Value> {
    c.post(
        sess,
        "/v1/device_logs",
        &json!({"entries": entries, "publics": publics}),
    )
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "device_trust" => trust(c, &sess),
        "device_log_start" => {
            let (mut st, _, _) = mine(c, &sess)?;
            ensure!(st.len == 0, "conflict: your device log has already started");
            let key = c.device_key()?;
            let me = key.public();
            let devs = devices(c, &sess)?;
            let want: Vec<String> = r["approve"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            let first = devs.iter().filter(|d| !d.3).count() <= 1;
            let root = entry(
                &st,
                Kind::Root,
                &me,
                &me.id(),
                if first { Basis::First } else { Basis::Existing },
            )
            .sign(&key)?;
            st.apply(&root, Some(&me), Some(&me))?;
            let mut out = vec![root];
            for id in &want {
                let d = devs
                    .iter()
                    .find(|d| d.0 == *id && !d.3)
                    .with_context(|| format!("not found: {id} isn't one of your devices"))?;
                let pk = PublicDeviceKey::from_b64(&d.2)?;
                let e = entry(&st, Kind::Add, &pk, &me.id(), Basis::Existing).sign(&key)?;
                st.apply(&e, Some(&me), Some(&pk))?;
                out.push(e);
            }
            send(c, &sess, out, json!({}))?;
            trust(c, &sess)
        }
        "device_recovery_code" => {
            let (mut st, _, _) = mine(c, &sess)?;
            let key = c.device_key()?;
            let me = key.public();
            ensure!(
                st.trusts(&me.id()),
                "forbidden: only a device your log trusts can make a recovery code"
            );
            let mut out = vec![];
            // A new code replaces the old ones.
            let old: Vec<(String, String)> = st
                .keys
                .iter()
                .filter(|(_, t)| t.role == Role::Recovery && !t.revoked && t.gen == st.gen)
                .map(|(id, _)| (id.clone(), st.recovery.get(id).cloned().unwrap_or_default()))
                .collect();
            for (id, public) in old {
                let pk = PublicDeviceKey::from_b64(&public)?;
                let mut e = entry(&st, Kind::Revoke, &pk, &me.id(), Basis::None);
                e.role = Role::Recovery;
                e.public = Some(public);
                let e = e.sign(&key)?;
                st.apply(&e, Some(&me), None)?;
                let _ = id;
                out.push(e);
            }
            let code = devicelog::new_recovery_code();
            let rk = devicelog::recovery_key(&code)?.public();
            let mut e = entry(&st, Kind::Add, &rk, &me.id(), Basis::First);
            e.role = Role::Recovery;
            e.public = Some(rk.to_b64());
            let e = e.sign(&key)?;
            st.apply(&e, Some(&me), None)?;
            out.push(e);
            send(c, &sess, out, json!({}))?;
            Ok(json!({"code": code}))
        }
        "device_recover" => {
            let (mut st, _, _) = mine(c, &sess)?;
            let key = c.device_key()?;
            let me = key.public();
            ensure!(
                !st.trusts(&me.id()),
                "invalid: this device is already trusted"
            );
            match r["code"].as_str().filter(|x| !x.is_empty()) {
                Some(code) => {
                    let rk = devicelog::recovery_key(code)?;
                    let rpk = rk.public();
                    ensure!(
                        st.keys
                            .get(&rpk.id())
                            .is_some_and(|t| t.role == Role::Recovery
                                && !t.revoked
                                && t.gen == st.gen),
                        "forbidden: that isn't your current recovery code"
                    );
                    let e = entry(&st, Kind::Add, &me, &rpk.id(), Basis::RecoveryCode).sign(&rk)?;
                    st.apply(&e, None, Some(&me))?;
                    send(c, &sess, vec![e], json!({}))?;
                    trust(c, &sess)
                }
                None => {
                    ensure!(
                        st.len > 0,
                        "invalid: your log hasn't started; use device_log_start"
                    );
                    let e = entry(&st, Kind::Recover, &me, &me.id(), Basis::None).sign(&key)?;
                    let v = c.post(&sess, "/v1/device_logs/recover", &json!({"entry": e}))?;
                    let mut t = trust(c, &sess)?;
                    if let Some(w) = v["waiting_until"].as_i64() {
                        t["waiting_until"] = json!(w);
                    }
                    Ok(t)
                }
            }
        }
        "device_recover_cancel" => c.post(&sess, "/v1/device_logs/recover/cancel", &json!({})),
        "device_history" => {
            let account = match r["account"].as_str() {
                Some(a) => c.account_id(a)?,
                None => sess.account.clone(),
            };
            let v = c.post(
                &sess,
                "/v1/device_logs/get",
                &json!({"want": {account.clone(): 0}}),
            )?;
            let log: Vec<Signed> =
                serde_json::from_value(v["logs"][&account].clone()).unwrap_or_default();
            // Keys and names from the server's directory (the local copy
            // may not have a device that was just added).
            let dir = c.get(&sess, "/v1/directory", T)?;
            let keys: Vec<(String, String, String)> = dir["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["account"] == account.as_str())
                .map(|d| {
                    (
                        d["id"].as_str().unwrap_or("").to_string(),
                        d["name"].as_str().unwrap_or("").to_string(),
                        d["public"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            let names: HashMap<String, String> =
                keys.iter().map(|k| (k.0.clone(), k.1.clone())).collect();
            let key_of = |id: &str| {
                keys.iter()
                    .find(|k| k.0 == id)
                    .and_then(|k| PublicDeviceKey::from_b64(&k.2).ok())
            };
            let valid = devicelog::replay(&account, &log, &key_of).is_ok();
            let entries: Vec<Value> = log
                .iter()
                .map(|e| {
                    json!({"n": e.entry.n, "gen": e.entry.gen, "kind": e.entry.kind, "role": e.entry.role,
                           "device": e.entry.device, "name": names.get(&e.entry.device),
                           "by": e.entry.by, "basis": e.entry.basis, "ts": e.entry.ts,
                           "head": e.entry.head().unwrap_or_default()})
                })
                .collect();
            Ok(json!({"account": account, "valid": valid, "entries": entries}))
        }
        a => bail!("unknown action {a}"),
    }
}

/// `device_trust`: your log's state and each device's.
fn trust(c: &Client, sess: &Session) -> Result<Value> {
    let (st, _, waiting) = mine(c, sess)?;
    let devs = devices(c, sess)?;
    let this = c.device_key()?.public().id();
    let state = if waiting.is_some() {
        "recovering"
    } else if st.len == 0 {
        "none"
    } else if st.trusts(&this) {
        "ok"
    } else {
        "unapproved"
    };
    let list: Vec<Value> = devs
        .iter()
        .map(|(id, name, public, revoked)| {
            let fp = PublicDeviceKey::from_b64(public)
                .map(|k| k.fingerprint())
                .unwrap_or_default();
            let s = if *revoked || st.revoked(id) {
                "revoked"
            } else if st.trusts(id) {
                "approved"
            } else {
                "unapproved"
            };
            json!({"device": id, "name": name, "fingerprint": fp, "state": s, "this": *id == this})
        })
        .collect();
    let recovery_code = st
        .keys
        .values()
        .any(|t| t.role == Role::Recovery && !t.revoked && t.gen == st.gen);
    Ok(
        json!({"state": state, "log": {"gen": st.gen, "n": st.len, "head": st.head},
              "recovery_code": recovery_code, "waiting_until": waiting, "devices": list}),
    )
}

/// Devices of yours that your log doesn't approve, when you keep one; `None`
/// when there's no log (or the server has no device logs), so nothing can be
/// told apart. A device the server added on its own is in this list.
pub(crate) fn unapproved(c: &Client, sess: &Session) -> Result<Option<Vec<String>>> {
    let Ok((st, _, _)) = mine(c, sess) else {
        return Ok(None);
    };
    if st.len == 0 {
        return Ok(None);
    }
    Ok(Some(
        devices(c, sess)?
            .into_iter()
            .filter(|d| !st.trusts(&d.0) || st.revoked(&d.0))
            .map(|d| d.0)
            .collect(),
    ))
}

/// After registering: the log starts with this device. Quietly does
/// nothing on a server without the feature.
pub(crate) fn start_after_register(c: &Client) {
    let _ = action(c, "device_log_start", &json!({}));
}

/// After pairing from this device: adds the new one, when this device is
/// trusted. Answers whether it was approved in the log.
pub(crate) fn add_paired(c: &Client, sess: &Session, new_public: &str) -> bool {
    let go = || -> Result<()> {
        let (mut st, _, _) = mine(c, sess)?;
        let key = c.device_key()?;
        let me = key.public();
        if !st.trusts(&me.id()) {
            bail!("not trusted");
        }
        let pk = PublicDeviceKey::from_b64(new_public)?;
        let e = entry(&st, Kind::Add, &pk, &me.id(), Basis::Paired).sign(&key)?;
        st.apply(&e, Some(&me), Some(&pk))?;
        send(c, sess, vec![e], json!({pk.id(): new_public}))?;
        Ok(())
    };
    go().is_ok()
}

/// Before revoking a device in the directory: revokes it in the log, when
/// this device is trusted and the log names it.
pub(crate) fn revoke_in_log(c: &Client, sess: &Session, device: &str) -> Result<bool> {
    let (mut st, _, _) = match mine(c, sess) {
        Ok(x) => x,
        Err(_) => return Ok(false),
    };
    let key = c.device_key()?;
    let me = key.public();
    if !st.trusts(&me.id()) || !st.keys.get(device).is_some_and(|t| !t.revoked) {
        return Ok(false);
    }
    let devs = devices(c, sess)?;
    let d = devs
        .iter()
        .find(|d| d.0 == device)
        .context("not found: no such device")?;
    let pk = PublicDeviceKey::from_b64(&d.2)?;
    let e = entry(&st, Kind::Revoke, &pk, &me.id(), Basis::None).sign(&key)?;
    st.apply(&e, Some(&me), Some(&pk))?;
    send(c, sess, vec![e], json!({}))?;
    Ok(true)
}
