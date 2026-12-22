// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Other people's device logs, as this device has seen them (feature
//! `devices.log`): the copy kept here is the pin. A log may only grow from
//! it; anything else is a conflict and holds encrypted spaces shared with
//! that person. Only devices a log approves go into encrypted spaces, so a
//! device the server added on its own reads nothing sealed. See
//! docs/protocol/e2ee.md ("Approved devices only").

use crate::{Client, Session};
use anyhow::{ensure, Context, Result};
use blastfurnace_proto::devicelog::{self, Role, Signed, SignedVerification, Verification};
use blastfurnace_proto::PublicDeviceKey;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS key_logs(account TEXT NOT NULL, n INTEGER NOT NULL, json TEXT NOT NULL, PRIMARY KEY(account, n));
-- state: ok, changed (started again; not added until accepted), conflict
-- (the server showed a log that isn't an extension of ours).
CREATE TABLE IF NOT EXISTS key_state(account TEXT PRIMARY KEY, state TEXT NOT NULL, gen INTEGER NOT NULL, n INTEGER NOT NULL, head TEXT NOT NULL, accepted_gen INTEGER NOT NULL, note TEXT);
-- Whom this account verified (devices.verify): the newest statement.
CREATE TABLE IF NOT EXISTS key_verified(account TEXT PRIMARY KEY, gen INTEGER NOT NULL, n INTEGER NOT NULL, head TEXT NOT NULL, state TEXT NOT NULL, ts INTEGER NOT NULL, json TEXT NOT NULL);
-- Devices the pinned logs trust now.
CREATE TABLE IF NOT EXISTS key_trust(device TEXT PRIMARY KEY, account TEXT NOT NULL);
";

struct Pin {
    state: String,
    gen: u64,
    n: u64,
    head: String,
    accepted_gen: u64,
    note: Option<String>,
}

fn pin(c: &Client, account: &str) -> Result<Option<Pin>> {
    c.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT state, gen, n, head, accepted_gen, note FROM key_state WHERE account = ?1",
                [account],
                |r| {
                    Ok(Pin {
                        state: r.get(0)?,
                        gen: r.get::<_, i64>(1)? as u64,
                        n: r.get::<_, i64>(2)? as u64,
                        head: r.get(3)?,
                        accepted_gen: r.get::<_, i64>(4)? as u64,
                        note: r.get(5)?,
                    })
                },
            )
            .optional()?)
    })
}

fn stored(c: &Client, account: &str) -> Result<Vec<Signed>> {
    c.with_store(|s| {
        let mut q = s
            .conn()
            .prepare("SELECT json FROM key_logs WHERE account = ?1 ORDER BY n")?;
        let v = q
            .query_map([account], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v.iter().map(|j| Ok(serde_json::from_str(j)?)).collect()
    })
}

fn key_of(c: &Client) -> impl Fn(&str) -> Option<PublicDeviceKey> + '_ {
    move |id: &str| {
        c.with_store(|s| s.device(id))
            .ok()
            .flatten()
            .and_then(|d| PublicDeviceKey::from_b64(&d.public).ok())
    }
}

fn set_conflict(c: &Client, account: &str, why: &str) -> Result<()> {
    let first = pin(c, account)?.is_none_or(|p| p.state != "conflict");
    c.with_store(|s| {
        s.conn().execute(
            "INSERT INTO key_state(account, state, gen, n, head, accepted_gen, note) VALUES (?1, 'conflict', 0, 0, '', 0, ?2)
             ON CONFLICT(account) DO UPDATE SET state = 'conflict', note = excluded.note",
            params![account, why],
        )?;
        Ok(())
    })?;
    if first {
        let _ = c.security_warning(&format!(
            "the device log of {account} doesn't match the copy on this device: {why}"
        ));
    }
    Ok(())
}

/// Brings the pinned logs up to the directory's `logs: {account: {n,
/// head}}`. Errors for one account are kept as its state, not returned.
pub(crate) fn sync(c: &Client, sess: &Session, logs: &Value) -> Result<()> {
    let Some(logs) = logs.as_object() else {
        return Ok(());
    };
    for (account, l) in logs {
        let (Some(n), Some(head)) = (l["n"].as_u64(), l["head"].as_str()) else {
            continue;
        };
        if let Err(e) = sync_one(c, sess, account, n, head) {
            let _ = c.security_warning(&format!("device log of {account}: {e}"));
        }
    }
    Ok(())
}

fn sync_one(c: &Client, sess: &Session, account: &str, n: u64, head: &str) -> Result<()> {
    let p = pin(c, account)?;
    let (have, our_head) = p
        .as_ref()
        .map_or((0, String::new()), |p| (p.n, p.head.clone()));
    if have == n && our_head == head {
        return Ok(());
    }
    if p.as_ref().is_some_and(|p| p.state == "conflict") {
        return Ok(());
    }
    if n < have {
        // Kept: the server may have lost entries, or hides a revocation.
        let note = format!("the server shows {n} entries; this device has {have}");
        if p.as_ref().and_then(|p| p.note.as_deref()) != Some(note.as_str()) {
            c.with_store(|s| {
                s.conn().execute(
                    "UPDATE key_state SET note = ?2 WHERE account = ?1",
                    params![account, note],
                )?;
                Ok(())
            })?;
            let _ = c.security_warning(&format!("device log of {account}: {note}"));
        }
        return Ok(());
    }
    if n == have {
        return set_conflict(c, account, "the same length with another head");
    }
    // Fetch what we don't have.
    let mut new: Vec<Signed> = vec![];
    loop {
        let from = have + new.len() as u64;
        let v = c.post(
            sess,
            "/v1/device_logs/get",
            &json!({"want": {account: from}}),
        )?;
        let page: Vec<Signed> =
            serde_json::from_value(v["logs"][account].clone()).unwrap_or_default();
        let more = v["more"].as_bool().unwrap_or(false) && !page.is_empty();
        new.extend(page);
        if !more || have + new.len() as u64 >= n {
            break;
        }
    }
    let mut all = stored(c, account)?;
    let old_len = all.len();
    all.extend(new.iter().cloned());
    let st = match devicelog::replay(account, &all, &key_of(c)) {
        Ok(st) => st,
        Err(e) => return set_conflict(c, account, &e.to_string()),
    };
    if st.len < n {
        let _ = c.security_warning(&format!(
            "device log of {account}: the server named {n} entries but sent {}",
            st.len
        ));
    }
    let own = account == sess.account;
    let (state, accepted) = match &p {
        // First sight: trusted as it is.
        None => ("ok", st.gen),
        Some(_) if own => ("ok", st.gen),
        Some(p) if st.gen > p.accepted_gen => ("changed", p.accepted_gen),
        Some(p) => (p.state.as_str(), p.accepted_gen),
    };
    let state = state.to_string();
    if p.as_ref().is_some_and(|p| p.state != "changed") && state == "changed" {
        let _ = c.security_warning(&format!(
            "{account} started their device log again: their new devices aren't added until you accept it"
        ));
    }
    c.with_store(|s| {
        let tx = s.conn().unchecked_transaction()?;
        for e in &all[old_len..] {
            s.conn().execute(
                "INSERT OR REPLACE INTO key_logs(account, n, json) VALUES (?1, ?2, ?3)",
                params![account, e.entry.n as i64, serde_json::to_string(e)?],
            )?;
        }
        s.conn()
            .execute("DELETE FROM key_trust WHERE account = ?1", [account])?;
        for (id, t) in &st.keys {
            if t.role == Role::Device && !t.revoked && t.gen == st.gen {
                s.conn().execute(
                    "INSERT OR REPLACE INTO key_trust(device, account) VALUES (?1, ?2)",
                    params![id, account],
                )?;
            }
        }
        s.conn().execute(
            "INSERT INTO key_state(account, state, gen, n, head, accepted_gen, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)
             ON CONFLICT(account) DO UPDATE SET state = excluded.state, gen = excluded.gen, n = excluded.n,
               head = excluded.head, accepted_gen = excluded.accepted_gen, note = NULL",
            params![account, state, st.gen as i64, st.len as i64, st.head, accepted as i64],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Why `device` of `account` must stay out of encrypted groups, if it
/// must: its account has a log and it isn't approved there, or the log is
/// in conflict or started again and not yet accepted. `None` for an
/// account without a log (as before `devices.log`).
pub(crate) fn excluded(c: &Client, account: &str, device: &str) -> Option<String> {
    let p = pin(c, account).ok()??;
    match p.state.as_str() {
        "conflict" => Some(format!(
            "the device log of {account} is in conflict: {}",
            p.note.unwrap_or_default()
        )),
        "changed" => Some(format!(
            "{account} started their device log again; accept it first (keys_accept)"
        )),
        _ if p.n == 0 => None,
        _ => {
            let ok = c
                .with_store(|s| {
                    Ok(s.conn()
                        .query_row(
                            "SELECT 1 FROM key_trust WHERE device = ?1 AND account = ?2",
                            params![device, account],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some())
                })
                .unwrap_or(false);
            (!ok).then(|| format!("device {device} isn't approved in its owner's device log"))
        }
    }
}

/// Whether a space is high-security (`e2ee.high_security`).
pub(crate) fn high_security(c: &Client, space: &str) -> bool {
    c.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT high_security FROM spaces WHERE id = ?1",
                [space],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    })
    .unwrap_or(false)
}

/// Why `account`'s log doesn't qualify in high-security `space`: an admin
/// must have vouched (`member_verify`) for the log's current generation
/// with a head that is in our own copy (the creator needs no one's).
fn vouch_problem(c: &Client, space: &str, account: &str) -> Option<String> {
    let p = match pin(c, account) {
        Ok(Some(p)) if p.n > 0 => p,
        _ => {
            return Some(format!(
                "{account} has no device log; a high-security space needs one"
            ))
        }
    };
    let row: Option<(String, i64, i64, String)> = c
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT (SELECT created_by FROM spaces WHERE id = ?1),
                            k.gen, k.n, k.head FROM member_keys k WHERE k.space = ?1 AND k.account = ?2",
                    params![space, account],
                    |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?)
        })
        .ok()?;
    let creator: Option<String> = c
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT created_by FROM spaces WHERE id = ?1",
                    [space],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .ok()?;
    if creator.as_deref() == Some(account) {
        return None;
    }
    let Some((_, gen, n, head)) = row else {
        return Some(format!(
            "no space admin has vouched for {account} yet (member_verify)"
        ));
    };
    if gen as u64 != p.gen {
        return Some(format!(
            "{account} started their device log again; an admin must vouch for them again"
        ));
    }
    let ours = stored(c, account)
        .ok()?
        .into_iter()
        .find(|e| e.entry.n + 1 == n as u64)
        .and_then(|e| e.entry.head().ok());
    if ours.as_deref() != Some(head.as_str()) {
        return Some(format!(
            "the log an admin vouched for isn't {account}'s log as this device has it"
        ));
    }
    None
}

/// Why `device` of `account` may not be a leaf of `space`'s group, if it
/// may not: as [`excluded`], and in a high-security space also when its
/// account has no log or no admin vouched for it.
pub(crate) fn out_of(c: &Client, space: &str, account: &str, device: &str) -> Option<String> {
    if let Some(w) = excluded(c, account, device) {
        return Some(w);
    }
    if !high_security(c, space) {
        return None;
    }
    if let Some(w) = vouch_problem(c, space, account) {
        return Some(w);
    }
    // With a log, every device must be approved in it.
    let ok = c
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT 1 FROM key_trust WHERE device = ?1 AND account = ?2",
                    params![device, account],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
        .unwrap_or(false);
    (!ok).then(|| format!("device {device} isn't approved in its owner's device log"))
}

fn person(c: &Client, account: &str) -> Result<Value> {
    let handle = c
        .with_store(|s| s.account(account))?
        .map(|a| a.handle)
        .unwrap_or_default();
    let p = pin(c, account)?;
    let devices = c.with_store(|s| s.devices_of(account))?;
    let unapproved: Vec<String> = devices
        .iter()
        .filter(|d| !d.revoked && excluded(c, account, &d.id).is_some())
        .map(|d| d.id.clone())
        .collect();
    Ok(match p {
        None => {
            json!({"account": account, "handle": handle, "state": "none", "verified": false, "unapproved": []})
        }
        Some(p) => {
            let verified = p.state != "conflict" && verified_gen(c, account)? == Some(p.gen);
            json!({"account": account, "handle": handle, "state": p.state, "verified": verified,
                "log": {"gen": p.gen, "n": p.n, "head": p.head}, "unapproved": unapproved, "note": p.note})
        }
    })
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "people_keys" => {
            let _ = c.refresh_directory(&sess);
            let _ = pull_verifications(c, &sess);
            let accounts: Vec<String> = if let Some(sp) = r["space"].as_str() {
                c.with_store(|s| {
                    let mut q = s
                        .conn()
                        .prepare("SELECT account FROM members WHERE space = ?1 ORDER BY account")?;
                    let v = q
                        .query_map([sp], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(v)
                })?
            } else if let Some(a) = r["account"].as_str() {
                vec![c.account_id(a)?]
            } else {
                c.with_store(|s| {
                    let mut q = s
                        .conn()
                        .prepare("SELECT account FROM key_state ORDER BY account")?;
                    let v = q
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(v)
                })?
            };
            Ok(json!(accounts
                .iter()
                .map(|a| person(c, a))
                .collect::<Result<Vec<_>>>()?))
        }
        "keys_accept" => {
            let account = c.account_id(
                r["account"]
                    .as_str()
                    .context("invalid: account is required")?,
            )?;
            let head = r["head"]
                .as_str()
                .context("invalid: head is required (the one shown)")?;
            let p = pin(c, &account)?.context("not found: no device log of theirs here")?;
            ensure!(
                p.state != "conflict",
                "conflict: a log in conflict can't be accepted; compare it with them in person"
            );
            ensure!(
                p.head == head,
                "conflict: their log moved on; look at it again"
            );
            c.with_store(|s| {
                s.conn().execute(
                    "UPDATE key_state SET state = 'ok', accepted_gen = gen WHERE account = ?1",
                    [&account],
                )?;
                Ok(())
            })?;
            person(c, &account)
        }
        "member_verify" => {
            let space = r["space"].as_str().context("invalid: space is required")?;
            let account = c.account_id(
                r["account"]
                    .as_str()
                    .context("invalid: account is required")?,
            )?;
            vouch(c, &sess, space, &account)?;
            Ok(json!({"space": space, "account": account, "vouched": true}))
        }
        "space_security" => {
            let space = r["space"].as_str().context("invalid: space is required")?;
            ensure!(
                r["high_security"].as_bool() == Some(true),
                "invalid: high_security: true (it can't be turned off)"
            );
            let _ = c.refresh_directory(&sess);
            let _ = pull_verifications(c, &sess);
            let members: Vec<String> = c.with_store(|s| {
                let mut q = s
                    .conn()
                    .prepare("SELECT account FROM members WHERE space = ?1 ORDER BY account")?;
                let v = q
                    .query_map([space], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(v)
            })?;
            let creator: Option<String> = c.with_store(|s| {
                Ok(s.conn()
                    .query_row(
                        "SELECT created_by FROM spaces WHERE id = ?1",
                        [space],
                        |r| r.get(0),
                    )
                    .optional()?)
            })?;
            let mut missing = vec![];
            let mut to_vouch = vec![];
            for a in &members {
                let p = person(c, a)?;
                if p["state"] == "none" {
                    missing
                        .push(json!({"account": a, "handle": p["handle"], "why": "no device log"}));
                } else if creator.as_deref() == Some(a.as_str()) || *a == sess.account {
                    to_vouch.push(a.clone());
                } else if p["verified"] != true {
                    missing.push(json!({"account": a, "handle": p["handle"], "why": "you haven't verified them"}));
                } else {
                    to_vouch.push(a.clone());
                }
            }
            if !missing.is_empty() || r["check"].as_bool() == Some(true) {
                return Ok(json!({"ready": missing.is_empty(), "missing": missing}));
            }
            for a in &to_vouch {
                if creator.as_deref() != Some(a.as_str()) {
                    vouch(c, &sess, space, a)?;
                }
            }
            c.submit_now(space, blastfurnace_proto::Op::SpaceHighSecurity {})?;
            Ok(json!({"ready": true, "missing": [], "high_security": true}))
        }
        "verify_show" => {
            let _ = c.refresh_directory(&sess);
            let account = c.account_id(
                r["account"]
                    .as_str()
                    .context("invalid: account is required")?,
            )?;
            let mine = pin(c, &sess.account)?
                .filter(|p| p.n > 0)
                .context("invalid: your device log hasn't started (device_log_start)")?;
            let url =
                devicelog::verify_url(&sess.server, &sess.account, mine.gen, mine.n, &mine.head);
            let number = number_with(c, &sess, &account)?;
            let _ = pull_verifications(c, &sess);
            Ok(json!({"url": url, "number": number, "person": person(c, &account)?}))
        }
        "verify_scan" => {
            let l = devicelog::parse_verify_url(
                r["url"].as_str().context("invalid: url is required")?,
            )?;
            ensure!(
                l.server.trim_end_matches('/') == sess.server.trim_end_matches('/'),
                "invalid: that person is on another server ({})",
                l.server
            );
            ensure!(l.account != sess.account, "invalid: that's your own code");
            let _ = c.refresh_directory(&sess);
            let p = pin(c, &l.account)?.context("not found: no device log of theirs here")?;
            let state = if p.state == "conflict" {
                "mismatch"
            } else if p.n < l.n {
                // Their device shows entries the server hasn't given us.
                "withheld"
            } else {
                let log = stored(c, &l.account)?;
                let e = log.iter().find(|e| e.entry.n + 1 == l.n);
                match e {
                    Some(e) if e.entry.head()? == l.head && e.entry.gen == l.gen => "verified",
                    _ => "mismatch",
                }
            };
            match state {
                "verified" => {
                    record(c, &sess, &l.account, "verified")?;
                }
                "mismatch" => {
                    set_conflict(c, &l.account, "their own device showed another log")?;
                }
                _ => {
                    let _ = c.security_warning(&format!(
                        "{}'s device shows a longer device log than the server gave this device",
                        l.account
                    ));
                }
            }
            let mut v = person(c, &l.account)?;
            v["scan"] = json!(state);
            Ok(v)
        }
        "verify_confirm" => {
            let account = c.account_id(
                r["account"]
                    .as_str()
                    .context("invalid: account is required")?,
            )?;
            let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
            let number = number_with(c, &sess, &account)?;
            ensure!(
                digits(r["number"].as_str().context("invalid: number is required")?) == digits(&number),
                "forbidden: that isn't the safety number this device shows; if the two differ, don't confirm"
            );
            record(c, &sess, &account, "verified")?;
            person(c, &account)
        }
        "verify_clear" => {
            let account = c.account_id(
                r["account"]
                    .as_str()
                    .context("invalid: account is required")?,
            )?;
            record(c, &sess, &account, "cleared")?;
            person(c, &account)
        }
        a => anyhow::bail!("unknown action {a}"),
    }
}

/// Signs `account`'s log into `space` as this device pinned it: only a
/// person this account verified (or itself).
fn vouch(c: &Client, sess: &Session, space: &str, account: &str) -> Result<()> {
    let _ = c.refresh_directory(sess);
    let _ = pull_verifications(c, sess);
    let p = pin(c, account)?
        .filter(|p| p.n > 0)
        .context("invalid: they have no device log")?;
    ensure!(
        p.state != "conflict",
        "conflict: their device log is in conflict"
    );
    ensure!(
        account == sess.account || verified_gen(c, account)? == Some(p.gen),
        "forbidden: verify them first (verify_show, verify_scan or verify_confirm)"
    );
    c.submit_now(
        space,
        blastfurnace_proto::Op::MemberVerify {
            account: account.to_string(),
            gen: p.gen,
            n: p.n,
            head: p.head,
        },
    )?;
    Ok(())
}

/// The safety number of this account and `account`.
fn number_with(c: &Client, sess: &Session, account: &str) -> Result<String> {
    let mine = devicelog::start_head(&stored(c, &sess.account)?)
        .context("invalid: your device log hasn't started (device_log_start)")?;
    let p = pin(c, account)?.context("not found: they have no device log")?;
    ensure!(
        p.state != "conflict",
        "conflict: their device log is in conflict"
    );
    let theirs = devicelog::start_head(&stored(c, account)?)
        .context("not found: they have no device log")?;
    Ok(devicelog::safety_number(
        (&sess.account, &mine),
        (account, &theirs),
    ))
}

/// The generation of `account`'s log this account verified, if it did.
fn verified_gen(c: &Client, account: &str) -> Result<Option<u64>> {
    c.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT gen FROM key_verified WHERE account = ?1 AND state = 'verified'",
                [account],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|g| g as u64))
    })
}

fn keep(c: &Client, sv: &SignedVerification) -> Result<bool> {
    let st = &sv.statement;
    c.with_store(|s| {
        let n = s.conn().execute(
            "INSERT INTO key_verified(account, gen, n, head, state, ts, json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(account) DO UPDATE SET gen = excluded.gen, n = excluded.n, head = excluded.head,
               state = excluded.state, ts = excluded.ts, json = excluded.json
             WHERE excluded.ts > key_verified.ts",
            params![st.account, st.gen as i64, st.n as i64, st.head, st.state, st.ts, serde_json::to_string(sv)?],
        )?;
        Ok(n > 0)
    })
}

/// Signs a statement about `account`'s log as pinned here, keeps it and
/// hands it to the server for this account's other devices.
fn record(c: &Client, sess: &Session, account: &str, state: &str) -> Result<()> {
    let p = pin(c, account)?.context("not found: no device log of theirs here")?;
    let sv = Verification {
        v: 1,
        owner: sess.account.clone(),
        by: sess.device.clone(),
        account: account.to_string(),
        gen: p.gen,
        n: p.n,
        head: p.head,
        state: state.into(),
        ts: blastfurnace_proto::now_ms(),
    }
    .sign(&c.device_key()?)?;
    keep(c, &sv)?;
    c.put(sess, "/v1/verifications", &json!(sv))?;
    Ok(())
}

/// Takes statements from this account's other devices: only those signed
/// by a device this account's own log trusts.
fn pull_verifications(c: &Client, sess: &Session) -> Result<()> {
    let v = c.get(
        sess,
        "/v1/verifications",
        std::time::Duration::from_secs(20),
    )?;
    for s in v["verifications"].as_array().into_iter().flatten() {
        let Ok(sv) = serde_json::from_value::<SignedVerification>(s.clone()) else {
            continue;
        };
        let st = &sv.statement;
        if st.owner != sess.account {
            continue;
        }
        let trusted = c.with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT 1 FROM key_trust WHERE device = ?1 AND account = ?2",
                    params![st.by, sess.account],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })?;
        let key = key_of(c)(&st.by);
        match key {
            Some(k) if trusted && sv.check(&k).is_ok() => {
                keep(c, &sv)?;
            }
            _ => {
                let _ = c.security_warning(&format!(
                    "a verification statement about {} wasn't signed by one of your approved devices",
                    st.account
                ));
            }
        }
    }
    Ok(())
}
