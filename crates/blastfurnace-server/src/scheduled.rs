// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Timed messages (feature `scheduled`) and repeating ones
//! (`scheduled.repeat`).
//!
//! The author's device signs the post or comment now, dated the time it is
//! to go out, and gives it to the server, which keeps it unpublished until
//! then and applies it like any other event: the same rules, the secret
//! firewall and the author's role in the space at that moment. The server
//! never writes for the author; it only holds what they signed. Encrypted
//! spaces and spaces another server hosts are refused (their events can't
//! wait here).
//!
//! A repeating message is a [`Series`] (what to write and when, signed by
//! the author's device) and the messages signed for it, up to two years ahead.
//! `wants` tells the author's devices which times still need signing; each
//! device checks the signed series itself before it signs more.
//!
//! What happens when something is in the way:
//! - **The server was off:** a message sent once goes out late. Of a
//!   repeating one only the newest missed time goes out, and only within
//!   [`TOO_LATE`]; the others are skipped.
//! - **The author may no longer write there**, or the post is gone: it
//!   fails, and @furnace tells the author in a direct message. A series goes
//!   on with its next time, and tells once until one goes through.
//! - **The device that signed was signed out:** what it signed no longer
//!   counts. A series it started stops until its author starts it again.
//! - **Nobody heard from the author for three months:** see `still_here`.

use crate::{auth, blocking, ApiResult, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::series::{Series, HORIZON, MAX_AHEAD, MAX_RUN};
use blastfurnace_proto::{new_id, now_ms, Op, PublicDeviceKey, Signed};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_scheduled(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    at INTEGER NOT NULL,
    json TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    error TEXT,
    seq INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_scheduled_due ON srv_scheduled(state, at);
CREATE INDEX IF NOT EXISTS srv_scheduled_account ON srv_scheduled(account, at);
CREATE TABLE IF NOT EXISTS srv_scheduled_series(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    device TEXT NOT NULL,
    space TEXT NOT NULL,
    json TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'active',
    error TEXT,
    paused_by TEXT,
    renew_told INTEGER,
    last_at INTEGER,
    last_message TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_scheduled_series_account ON srv_scheduled_series(account);
"#;

/// The columns added with `scheduled` 3 and `scheduled.repeat`.
pub fn upgrade(s: &Store) -> Result<()> {
    for (col, ty) in [
        ("series", "TEXT"),
        ("device", "TEXT"),
        ("sent_at", "INTEGER"),
        // What its author answered to "Send this even if I can't be
        // reached?"; NULL for one so near that nobody asked.
        ("unreachable", "INTEGER"),
    ] {
        let has = s
            .conn()
            .prepare("SELECT 1 FROM pragma_table_info('srv_scheduled') WHERE name = ?1")?
            .exists([col])?;
        if !has {
            s.conn()
                .execute_batch(&format!("ALTER TABLE srv_scheduled ADD COLUMN {col} {ty}"))?;
        }
    }
    s.conn().execute_batch(
        "UPDATE srv_scheduled SET device = json_extract(json, '$.event.device') WHERE device IS NULL AND state = 'pending';
         CREATE UNIQUE INDEX IF NOT EXISTS srv_scheduled_series_at ON srv_scheduled(series, at) WHERE series IS NOT NULL;",
    )?;
    Ok(())
}

/// The furthest ahead a message may be scheduled: as long as a series runs.
const MAX_AWAY: i64 = MAX_RUN;
/// Messages one person may have waiting, those of a series aside.
const MAX_PENDING: i64 = 200;
/// Repeating messages one person may have.
const MAX_SERIES: i64 = 50;
/// What the waiting messages of one series may take, in bytes.
const MAX_SERIES_BYTES: i64 = 4 * 1024 * 1024;
/// A repeating message later than this is skipped: this morning's "good
/// morning" is no use tomorrow.
pub const TOO_LATE: i64 = 12 * 3_600_000;
/// Later than this, the author is told that it went out late.
const LATE: i64 = 10 * 60_000;

fn summary(op: &Op) -> Value {
    match op {
        Op::PostCreate {
            post,
            title,
            body,
            post_type,
            ..
        } => json!({"kind": "post", "post": post, "title": title, "body": body, "type": post_type}),
        Op::CommentCreate {
            comment,
            post,
            parent,
            body,
            ..
        } => {
            json!({"kind": "comment", "comment": comment, "post": post, "parent": parent, "body": body})
        }
        _ => json!({"kind": "other"}),
    }
}

pub(crate) fn is_dm(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT kind = 'dm' FROM spaces WHERE id = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(true))
}

/// Whether `account` may have something wait for `space`, and the post of
/// `op` is there.
fn check_place(s: &Store, account: &str, space: &str, op: &Op) -> Result<()> {
    ensure!(
        s.role(space, account)?.is_some(),
        "not found: no such space"
    );
    let e2ee: bool = s
        .conn()
        .query_row("SELECT e2ee FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false);
    ensure!(
        !e2ee,
        "invalid: an end-to-end encrypted space can't schedule; its server can't hold your words"
    );
    ensure!(
        crate::federation::replica_link(s, space)?.is_none(),
        "invalid: another server hosts this space; schedule there"
    );
    if let Op::CommentCreate { post, .. } = op {
        let sp: Option<String> = s
            .conn()
            .query_row(
                "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                [post],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(sp.as_deref() == Some(space), "not found: no such post");
    }
    Ok(())
}

/// The checks of one message that is to go out once.
fn check_once(s: &Store, account: &str, device: &str, ev: &Signed) -> Result<()> {
    let e = &ev.event;
    ensure!(
        e.author == account && e.device == device,
        "forbidden: a device can only schedule its own account's events"
    );
    ensure!(
        matches!(e.op, Op::PostCreate { .. } | Op::CommentCreate { .. }),
        "invalid: only posts and comments can be scheduled"
    );
    let now = now_ms();
    ensure!(
        e.ts > now + 10_000,
        "invalid: a scheduled message is dated at least a few seconds ahead"
    );
    ensure!(
        e.ts <= now + MAX_AWAY,
        "invalid: schedule at most ten years ahead"
    );
    ensure!(e.e2ee.is_none(), "invalid: encrypted spaces can't schedule");
    s.verify(ev).map_err(|x| anyhow!("invalid: {x}"))?;
    check_place(s, account, &e.space, &e.op)?;
    // The secret firewall now, so it isn't a surprise later.
    crate::guard::check_event(s, ev)
}

fn keep(s: &Store, ev: &Signed, series: Option<&str>, unreachable: Option<bool>) -> Result<()> {
    let e = &ev.event;
    s.conn().execute(
        "INSERT INTO srv_scheduled(id, account, device, space, at, json, series, unreachable, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT DO NOTHING",
        params![ev.id, e.author, e.device, e.space, e.ts, serde_json::to_string(ev)?, series, unreachable, now_ms()],
    )?;
    Ok(())
}

fn waiting(ev: &Signed) -> Value {
    let mut v = summary(&ev.event.op);
    v["id"] = json!(ev.id);
    v["space"] = json!(ev.event.space);
    v["at"] = json!(ev.event.ts);
    v["state"] = json!("pending");
    v
}

/// Takes a signed post or comment to publish at its own time. With
/// `unreachable` false it goes out only if its author was heard from in the
/// three months before (see `still_here`).
pub fn schedule(
    s: &Store,
    account: &str,
    device: &str,
    ev: &Signed,
    unreachable: Option<bool>,
) -> Result<Value> {
    check_once(s, account, device, ev)?;
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_scheduled WHERE account = ?1 AND state = 'pending' AND series IS NULL",
        [account],
        |r| r.get(0),
    )?;
    ensure!(
        n < MAX_PENDING,
        "invalid: you have {MAX_PENDING} scheduled messages waiting"
    );
    keep(s, ev, None, unreachable)?;
    Ok(waiting(ev))
}

/// Puts `ev` in the place of the waiting or failed message `id`, in one
/// step, so that a change never sends both or neither.
pub fn change(
    s: &Store,
    account: &str,
    device: &str,
    id: &str,
    ev: &Signed,
    unreachable: Option<bool>,
) -> Result<Value> {
    check_once(s, account, device, ev)?;
    // An answer given before holds until there is another.
    let old: Option<Option<bool>> = s
        .conn()
        .query_row(
            "SELECT unreachable FROM srv_scheduled WHERE id = ?1 AND account = ?2",
            params![id, account],
            |r| r.get(0),
        )
        .optional()?;
    let unreachable = unreachable.or(old.flatten());
    let tx = s.conn().unchecked_transaction()?;
    let n = tx.execute(
        "DELETE FROM srv_scheduled WHERE id = ?1 AND account = ?2 AND state IN ('pending', 'failed') AND series IS NULL",
        params![id, account],
    )?;
    ensure!(n == 1, "not found: no such scheduled message waiting");
    keep(s, ev, None, unreachable)?;
    tx.commit()?;
    Ok(waiting(ev))
}

/// Your scheduled messages: waiting ones, and ones sent or failed in the
/// last week. Those of a series are in [`series_list`].
pub fn list(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT json, state, error, seq, sent_at, unreachable FROM srv_scheduled
         WHERE account = ?1 AND series IS NULL AND (state = 'pending' OR at > ?2) ORDER BY at, id",
    )?;
    let out: Vec<Value> = q
        .query_map(params![account, now_ms() - 7 * 24 * 3_600_000], |r| {
            Ok((
                r.get::<_, String>(0)?,
                json!({"state": r.get::<_, String>(1)?, "error": r.get::<_, Option<String>>(2)?,
                       "seq": r.get::<_, Option<i64>>(3)?, "sent_at": r.get::<_, Option<i64>>(4)?,
                       "even_if_unreachable": r.get::<_, Option<bool>>(5)?}),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter_map(|(j, more)| {
            let ev: Signed = serde_json::from_str(&j).ok()?;
            let mut v = waiting(&ev);
            for (k, x) in more.as_object()? {
                v[k] = x.clone();
            }
            // For a device that changes it: what was signed.
            if v["state"] != "sent" {
                v["event"] = json!(ev);
            }
            Some(v)
        })
        .collect();
    Ok(json!(out))
}

pub fn cancel(s: &Store, account: &str, id: &str) -> Result<Value> {
    let n = s.conn().execute(
        "DELETE FROM srv_scheduled WHERE id = ?1 AND account = ?2 AND state = 'pending' AND series IS NULL",
        params![id, account],
    )?;
    ensure!(n == 1, "not found: no such scheduled message waiting");
    Ok(json!({"id": id, "cancelled": true}))
}

// MARK: repeating messages

fn series_of(s: &Store, account: &str, id: &str) -> Result<(Series, String)> {
    let (j, state): (String, String) = s
        .conn()
        .query_row(
            "SELECT json, state FROM srv_scheduled_series WHERE id = ?1 AND account = ?2",
            params![id, account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such repeating message")?;
    Ok((serde_json::from_str(&j)?, state))
}

/// The times (ms) of a series that still need a signed message, soonest
/// first.
fn wants(s: &Store, x: &Series) -> Result<Vec<i64>> {
    let now = now_ms();
    let have: std::collections::HashSet<i64> = s
        .conn()
        .prepare("SELECT at FROM srv_scheduled WHERE series = ?1 AND at > ?2")?
        .query_map(params![x.id, now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(x.times(now + 10_000, now + HORIZON, MAX_AHEAD)?
        .into_iter()
        .filter(|t| !have.contains(t))
        .collect())
}

/// Keeps the messages signed for a series: each its author's, at one of
/// its times after `since`, and with its words. A time that passed while a
/// slow device signed or sent them is due at once; those in `sent` went out
/// before and are left out.
fn keep_events(
    s: &Store,
    x: &Series,
    device: &str,
    events: &[Signed],
    since: i64,
    sent: &[i64],
) -> Result<()> {
    ensure!(
        events.len() <= MAX_AHEAD,
        "invalid: at most {MAX_AHEAD} messages at once"
    );
    let now = now_ms();
    let times: std::collections::HashSet<i64> = x
        .times(since.min(now), now + HORIZON + 60_000, MAX_AHEAD + 2)?
        .into_iter()
        .collect();
    for (i, ev) in events.iter().enumerate() {
        let e = &ev.event;
        ensure!(
            e.author == x.account && e.device == device && e.space == x.space,
            "forbidden: a device can only schedule its own account's events"
        );
        ensure!(
            times.contains(&e.ts),
            "invalid: the series has no message at that time"
        );
        ensure!(
            e.e2ee.is_none() && e.op == x.op_at(e.ts),
            "invalid: a message differs from its series"
        );
        s.verify(ev).map_err(|x| anyhow!("invalid: {x}"))?;
        // Their words are all the same.
        if i == 0 {
            crate::guard::check_event(s, ev)?;
        }
        if !sent.contains(&e.ts) {
            keep(s, ev, Some(&x.id), None)?;
        }
    }
    let bytes: i64 = s.conn().query_row(
        "SELECT coalesce(sum(length(json)), 0) FROM srv_scheduled WHERE series = ?1 AND state = 'pending'",
        [&x.id],
        |r| r.get(0),
    )?;
    ensure!(
        bytes <= MAX_SERIES_BYTES,
        "invalid: that is too much to keep; sign fewer messages ahead"
    );
    Ok(())
}

/// Starts a series, or changes one (the same id, signed later): what
/// waited for it is replaced by `events`.
pub fn series_set(
    s: &Store,
    account: &str,
    device: &str,
    x: &Series,
    events: &[Signed],
    replaces: Option<&str>,
) -> Result<Value> {
    ensure!(
        x.account == account && x.device == device,
        "forbidden: a device can only schedule its own account's messages"
    );
    let now = now_ms();
    ensure!(
        (x.at - now).abs() < 10 * 60_000,
        "invalid: signed too long ago, or this device's clock is wrong"
    );
    let d = s.device(device)?.context("forbidden: unknown device")?;
    ensure!(!d.revoked, "forbidden: device has been revoked");
    x.verify(&PublicDeviceKey::from_b64(&d.public)?)?;
    check_place(s, account, &x.space, &x.op_at(x.at))?;
    ensure!(
        x.next(x.at.min(now))?.is_some(),
        "invalid: it has no time to come"
    );
    let old: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT account, json FROM srv_scheduled_series WHERE id = ?1",
            [&x.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match &old {
        Some((a, j)) => {
            ensure!(a == account, "forbidden: someone else's repeating message");
            let o: Series = serde_json::from_str(j)?;
            ensure!(
                x.at > o.at,
                "conflict: it was changed on another device; look at it again"
            );
        }
        None => {
            let n: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_scheduled_series WHERE account = ?1 AND state != 'ended'",
                [account],
                |r| r.get(0),
            )?;
            ensure!(
                n < MAX_SERIES,
                "invalid: you have {MAX_SERIES} repeating messages"
            );
        }
    }
    let taken = replaces.map(|id| to_take(s, account, x, id)).transpose()?;
    let tx = s.conn().unchecked_transaction()?;
    let mut sent = vec![];
    if let Some(old) = &taken {
        sent = tx
            .prepare("SELECT at FROM srv_scheduled WHERE series = ?1 AND state != 'pending'")?
            .query_map([&old.id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        tx.execute("DELETE FROM srv_scheduled WHERE series = ?1", [&old.id])?;
        tx.execute(
            "UPDATE srv_scheduled_series SET state = 'ended', error = ?2, updated_at = ?3 WHERE id = ?1",
            params![old.id, "someone took it over", now],
        )?;
    }
    if !s.person(account)?.agent {
        crate::still_here::mark(s, account)?;
    }
    tx.execute(
        "INSERT INTO srv_scheduled_series(id, account, device, space, json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT(id) DO UPDATE SET device = excluded.device, space = excluded.space, json = excluded.json,
             state = 'active', error = NULL, paused_by = NULL, renew_told = NULL, updated_at = excluded.updated_at",
        params![x.id, account, device, x.space, serde_json::to_string(x)?, now],
    )?;
    tx.execute(
        "DELETE FROM srv_scheduled WHERE series = ?1 AND (state = 'pending' OR at > ?2)",
        params![x.id, now],
    )?;
    keep_events(s, x, device, events, x.at, &sent)?;
    let out = series_json(s, x, "active")?;
    tx.commit()?;
    Ok(out)
}

/// Another's series that an admin of its space goes on with: `x` is their
/// own, signed by their own device.
fn to_take(s: &Store, admin: &str, x: &Series, id: &str) -> Result<Series> {
    let old = managed(s, admin, id)?;
    ensure!(
        old.space == x.space && old.account != admin,
        "invalid: take over another's message in the same space"
    );
    Ok(old)
}

/// The series `id`, for an admin of the space it writes in.
fn managed(s: &Store, admin: &str, id: &str) -> Result<Series> {
    let j: Option<String> = s
        .conn()
        .query_row(
            "SELECT json FROM srv_scheduled_series WHERE id = ?1 AND state != 'ended'",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let x: Series = serde_json::from_str(&j.context("not found: no such repeating message")?)?;
    ensure!(
        manages(s, &x.space, admin)?,
        "not found: no such repeating message"
    );
    Ok(x)
}

/// Whether `account` runs `space`; nobody runs a direct message.
fn manages(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(matches!(s.role(space, account)?.as_deref(), Some("admin" | "owner")) && !is_dm(s, space)?)
}

/// What repeats in a space, for its admins. The words show once a message
/// went out, or when it paused because its author wasn't heard from: until
/// then they are their author's alone.
pub fn space_series(s: &Store, admin: &str, space: &str) -> Result<Value> {
    ensure!(
        manages(s, space, admin)?,
        "forbidden: only admins of a space see what repeats in it"
    );
    let rows: Vec<(String, String, bool)> = s
        .conn()
        .prepare(
            "SELECT json, state, last_at IS NOT NULL OR coalesce(paused_by, '') = 'quiet' FROM srv_scheduled_series
             WHERE space = ?1 AND state != 'ended' ORDER BY created_at, id",
        )?
        .query_map([space], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (j, state, words) in rows {
        let x: Series = serde_json::from_str(&j)?;
        let mut v = series_json(s, &x, &state)?;
        if let Some(o) = v.as_object_mut() {
            for k in ["series", "wants", "signed_until", "error"] {
                o.remove(k);
            }
            if !words {
                for k in ["title", "body", "post", "parent", "fill"] {
                    o.remove(k);
                }
            }
            o.insert("words_hidden".into(), json!(!words));
        }
        v["account"] = json!(s.person(&x.account)?);
        out.push(v);
    }
    Ok(json!(out))
}

/// Pauses a series, for its author or an admin of its space, or lets it go
/// on: its author always, an admin what an admin paused.
pub fn series_pause(s: &Store, who: &str, id: &str, pause: bool) -> Result<(Value, Option<Note>)> {
    let (state, by, author): (String, Option<String>, String) = s
        .conn()
        .query_row(
            "SELECT state, paused_by, account FROM srv_scheduled_series WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found: no such repeating message")?;
    let mine = author == who;
    let x = if mine {
        series_of(s, who, id)?.0
    } else {
        managed(s, who, id)?
    };
    let (from, to) = if pause {
        ("active", "paused")
    } else {
        ("paused", "active")
    };
    ensure!(
        state == from,
        "invalid: that repeating message is {state}, not {from}"
    );
    ensure!(
        pause || mine || !matches!(by.as_deref(), Some("author" | "quiet")),
        "forbidden: only its author can start it again; you can take it over"
    );
    let now = now_ms();
    if !pause {
        s.conn().execute(
            "UPDATE srv_scheduled SET state = 'missed' WHERE series = ?1 AND state = 'pending' AND at <= ?2",
            params![id, now],
        )?;
    }
    s.conn().execute(
        "UPDATE srv_scheduled_series SET state = ?2, paused_by = ?3, error = NULL, updated_at = ?4 WHERE id = ?1",
        params![id, to, pause.then_some(if mine { "author" } else { who }), now],
    )?;
    if mine && !s.person(who)?.agent {
        crate::still_here::mark(s, who)?;
    }
    let mut v = series_json(s, &x, to)?;
    let note = if mine {
        None
    } else {
        // The author's alone.
        if let Some(o) = v.as_object_mut() {
            o.clear();
        }
        v["id"] = json!(id);
        v["state"] = json!(to);
        let p = s.person(who)?;
        Some(Note {
            account: author,
            title: format!(
                "{}: {}",
                if pause { "Paused" } else { "Going on again" },
                name_of(&x.op_at(now))
            ),
            text: format!(
                "{} {} your repeating message.",
                p.name,
                if pause { "paused" } else { "started" }
            ),
        })
    };
    Ok((v, note))
}

/// A server admin pauses everything that repeats of one person, wherever it
/// goes. Messages to be sent once stay.
pub fn pause_person(s: &Store, admin: &str, account: &str) -> Result<Value> {
    let n = s.conn().execute(
        "UPDATE srv_scheduled_series SET state = 'paused', paused_by = ?2, updated_at = ?3 WHERE account = ?1 AND state = 'active'",
        params![account, admin, now_ms()],
    )?;
    Ok(json!({"account": account, "paused": n}))
}

/// More signed messages for a series, from any of its author's devices.
pub fn series_more(
    s: &Store,
    account: &str,
    device: &str,
    id: &str,
    events: &[Signed],
) -> Result<Value> {
    let (x, state) = series_of(s, account, id)?;
    ensure!(
        state == "active",
        "invalid: that repeating message is {state}"
    );
    let tx = s.conn().unchecked_transaction()?;
    let since = x.at.max(now_ms() - LATE);
    keep_events(s, &x, device, events, since, &[])?;
    let out = series_json(s, &x, &state)?;
    tx.commit()?;
    Ok(out)
}

/// A series for its author: `series` as signed, `next` its next three
/// times, `signed_until` the last one signed for, and `wants`.
fn series_json(s: &Store, x: &Series, state: &str) -> Result<Value> {
    let now = now_ms();
    // As written, its fill-in words unfilled.
    let mut v = summary(&x.message.op(String::new()));
    if let Some(o) = v.as_object_mut() {
        // Those of one message.
        o.remove("comment");
        if matches!(x.message, blastfurnace_proto::series::Message::Post { .. }) {
            o.remove("post");
        }
    }
    type Row = (Option<String>, Option<i64>, Option<String>, Option<String>);
    let (error, last_at, last, paused_by): Row = s.conn().query_row(
        "SELECT error, last_at, last_message, paused_by FROM srv_scheduled_series WHERE id = ?1",
        [&x.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let next: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT at, state FROM srv_scheduled WHERE series = ?1 AND at > ?2 AND state IN ('pending', 'skipped') ORDER BY at LIMIT 3",
        )?
        .query_map(params![x.id, now], |r| {
            Ok(json!({"at": r.get::<_, i64>(0)?, "skipped": r.get::<_, String>(1)? == "skipped"}))
        })?
        .collect::<Result<_, _>>()?;
    let until: Option<i64> = s.conn().query_row(
        "SELECT max(at) FROM srv_scheduled WHERE series = ?1 AND state = 'pending'",
        [&x.id],
        |r| r.get(0),
    )?;
    v["id"] = json!(x.id);
    v["space"] = json!(x.space);
    v["repeat"] = json!(x.repeat);
    v["state"] = json!(state);
    v["error"] = json!(error);
    if let Some(f) = &x.fill {
        v["fill"] = json!(f);
    }
    if state == "paused" {
        v["paused_by"] = match paused_by.as_deref() {
            Some(b @ ("author" | "quiet")) => json!(b),
            _ => json!("admin"),
        };
    }
    v["runs_until"] = json!(x.runs_until());
    v["at"] = next
        .iter()
        .find(|n| n["skipped"] == false)
        .map_or(Value::Null, |n| n["at"].clone());
    v["next"] = json!(next);
    v["signed_until"] = json!(until);
    v["wants"] = json!(if state == "active" {
        wants(s, x)?
    } else {
        vec![]
    });
    v["last_at"] = json!(last_at);
    v["last_message"] = json!(last);
    v["series"] = json!(x);
    Ok(v)
}

/// Your repeating messages, those that ended in the last week too.
pub fn series_list(s: &Store, account: &str) -> Result<Value> {
    let rows: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT json, state FROM srv_scheduled_series WHERE account = ?1 AND (state != 'ended' OR updated_at > ?2)
             ORDER BY created_at, id",
        )?
        .query_map(params![account, now_ms() - 7 * 24 * 3_600_000], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (j, state) in rows {
        out.push(series_json(s, &serde_json::from_str(&j)?, &state)?);
    }
    Ok(json!(out))
}

/// Ends a series: nothing more of it goes out. With `at`, only that one
/// time is skipped, or with `skip` false, not skipped after all.
pub fn series_cancel(
    s: &Store,
    account: &str,
    id: &str,
    at: Option<i64>,
    skip: bool,
) -> Result<Value> {
    let (x, state) = series_of(s, account, id)?;
    if let Some(at) = at {
        let (from, to) = if skip {
            ("pending", "skipped")
        } else {
            ("skipped", "pending")
        };
        let n = s.conn().execute(
            "UPDATE srv_scheduled SET state = ?1 WHERE series = ?2 AND at = ?3 AND state = ?4 AND at > ?5",
            params![to, id, at, from, now_ms()],
        )?;
        ensure!(n == 1, "not found: nothing of it waits for that time");
        return series_json(s, &x, &state);
    }
    s.conn()
        .execute("DELETE FROM srv_scheduled WHERE series = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_scheduled_series WHERE id = ?1", [id])?;
    Ok(json!({"id": id, "cancelled": true}))
}

// MARK: sending

struct Due {
    id: String,
    json: String,
    account: String,
    at: i64,
    series: Option<String>,
    unreachable: Option<bool>,
}

/// Something its author should know: what they wrote, and what happened.
pub struct Note {
    pub account: String,
    pub title: String,
    pub text: String,
}

/// What a note calls a message: its title, or its first words.
pub(crate) fn name_of(op: &Op) -> String {
    let t = match op {
        Op::PostCreate { title, .. } => title,
        Op::CommentCreate { body, .. } => body,
        _ => "",
    };
    let line = t
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut out: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        out.push('…');
    }
    out
}

/// Why, as a person reads it: without the code in front.
fn why(e: &str) -> &str {
    for code in ["forbidden: ", "invalid: ", "not found: ", "secret: "] {
        if let Some(rest) = e.strip_prefix(code) {
            return rest;
        }
    }
    e
}

const SIGNED_OUT: &str = "the device it was written on was signed out";

/// Ends what waits for a device that was signed out: what it signed no
/// longer counts, so its owner hears now and not at the time.
fn drop_revoked(s: &Store) -> Result<Vec<Note>> {
    let gone = "device IN (SELECT id FROM devices WHERE revoked = 1)";
    let rows: Vec<(String, String, String)> = s
        .conn()
        .prepare(&format!(
            "SELECT id, account, json FROM srv_scheduled WHERE state = 'pending' AND series IS NULL AND {gone}"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut notes = vec![];
    for (id, account, j) in rows {
        s.conn().execute(
            "UPDATE srv_scheduled SET state = 'failed', error = ?2 WHERE id = ?1",
            params![id, SIGNED_OUT],
        )?;
        if let Ok(ev) = serde_json::from_str::<Signed>(&j) {
            notes.push(Note {
                account,
                title: format!("Won't be sent: {}", name_of(&ev.event.op)),
                text: format!("Your scheduled message won't go out, because {SIGNED_OUT}. Open Scheduled to send it from this one."),
            });
        }
    }
    // Messages another device signed for a series stay; of a series the
    // gone device signed itself, nothing does: no device signs more for it.
    s.conn().execute(
        &format!(
            "DELETE FROM srv_scheduled WHERE state = 'pending' AND series IS NOT NULL AND {gone}"
        ),
        [],
    )?;
    let rows: Vec<String> = s
        .conn()
        .prepare(&format!(
            "SELECT json FROM srv_scheduled_series WHERE state = 'active' AND {gone}"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for j in rows {
        notes.push(stop(s, &serde_json::from_str(&j)?, SIGNED_OUT)?);
    }
    Ok(notes)
}

/// Stops a series. It stays in its author's list, to start again.
fn stop(s: &Store, x: &Series, error: &str) -> Result<Note> {
    s.conn().execute(
        "UPDATE srv_scheduled_series SET state = 'stopped', error = ?2, updated_at = ?3 WHERE id = ?1",
        params![x.id, error, now_ms()],
    )?;
    s.conn().execute(
        "DELETE FROM srv_scheduled WHERE series = ?1 AND state = 'pending'",
        [&x.id],
    )?;
    Ok(Note {
        account: x.account.clone(),
        title: format!("Stopped repeating: {}", name_of(&x.op_at(now_ms()))),
        text: format!(
            "Your repeating message stopped: {}. Open Scheduled to change it or start it again.",
            why(error).trim_end_matches('.')
        ),
    })
}

/// Series with nothing left to come end. One whose signed messages ran out
/// (no device of its author was online to sign more) misses times: its
/// author hears once, and it goes on when a device signs again.
fn end_series(s: &Store) -> Result<Vec<Note>> {
    let now = now_ms();
    type Row = (String, i64, Option<i64>, bool, bool);
    let rows: Vec<Row> = s
        .conn()
        .prepare("SELECT json, updated_at, last_at, error IS NOT NULL, renew_told IS NOT NULL FROM srv_scheduled_series WHERE state = 'active'")?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut notes = vec![];
    for (j, updated, last, told, renew) in rows {
        let x: Series = serde_json::from_str(&j)?;
        // Rows are kept a week, so look back less than that.
        let since = (updated.max(last.unwrap_or(0)) + 10_000).max(now - 6 * 86_400_000);
        let mut unsigned = false;
        for t in x.times(since, now - 60_000, 400)? {
            unsigned |= !s
                .conn()
                .prepare_cached("SELECT 1 FROM srv_scheduled WHERE series = ?1 AND at = ?2")?
                .exists(params![x.id, t])?;
        }
        if unsigned && !told {
            let error = "none of your devices was online to sign it";
            s.conn().execute(
                "UPDATE srv_scheduled_series SET error = ?2 WHERE id = ?1",
                params![x.id, error],
            )?;
            notes.push(Note {
                account: x.account.clone(),
                title: format!("Not sent: {}", name_of(&x.op_at(now))),
                text: format!(
                    "Your repeating message didn't go out, because {error}. It goes on by itself once you open the app."
                ),
            });
        }
        if x.next(now - 60_000)?.is_none() {
            let n = s.conn().execute(
                "UPDATE srv_scheduled_series SET state = 'ended', updated_at = ?2 WHERE id = ?1
                 AND NOT EXISTS(SELECT 1 FROM srv_scheduled WHERE series = ?1 AND state = 'pending')",
                params![x.id, now],
            )?;
            if n == 1 && x.repeat.next(now)?.is_some() {
                notes.push(Note {
                    account: x.account.clone(),
                    title: format!("Ended: {}", name_of(&x.op_at(now))),
                    text: "Your repeating message ran for ten years and wasn't renewed. Open Scheduled to start it again.".into(),
                });
            }
        } else if !renew
            && x.runs_until() - now < crate::still_here::RENEW_AT
            && x.repeat.next(x.runs_until())?.is_some()
        {
            s.conn().execute(
                "UPDATE srv_scheduled_series SET renew_told = ?2 WHERE id = ?1",
                params![x.id, now],
            )?;
            notes.push(Note {
                account: x.account.clone(),
                title: format!("Renew this? {}", name_of(&x.op_at(now))),
                text: "Your repeating message has run for almost ten years and ends within a month. Open Scheduled and renew it to go on.".into(),
            });
        }
    }
    Ok(notes)
}

/// Applies what is due. Answers how many went out.
pub fn send_due(srv: &Shared) -> Result<usize> {
    let bot = srv.bot.account.clone();
    let (sent, told) = srv.with_store(|s| {
        let now = now_ms();
        let due: Vec<Due> = s
            .conn()
            .prepare(
                "SELECT id, json, account, at, series, unreachable FROM srv_scheduled WHERE state = 'pending' AND at <= ?1 ORDER BY at, id LIMIT 200",
            )?
            .query_map([now], |r| {
                Ok(Due {
                    id: r.get(0)?,
                    json: r.get(1)?,
                    account: r.get(2)?,
                    at: r.get(3)?,
                    series: r.get(4)?,
                    unreachable: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut sent = 0;
        let mut notes = vec![];
        let down = s.tools_down()?.on;
        for d in due {
            if let Some(series) = &d.series {
                // After a time off, only the newest missed one.
                let newer: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM srv_scheduled WHERE series = ?1 AND state = 'pending' AND at > ?2 AND at <= ?3)",
                    params![series, d.at, now],
                    |r| r.get(0),
                )?;
                let active: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM srv_scheduled_series WHERE id = ?1 AND state = 'active')",
                    [series],
                    |r| r.get(0),
                )?;
                if !active || newer || now - d.at > TOO_LATE {
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'missed' WHERE id = ?1",
                        [&d.id],
                    )?;
                    continue;
                }
            }
            // Only if its author was heard from (`still_here`).
            if (d.series.is_some() || d.unreachable == Some(false))
                && d.at > crate::still_here::good_until(s, &d.account)?
                && !s.person(&d.account)?.agent
            {
                if d.series.is_some() {
                    notes.extend(crate::still_here::pause_quiet(s, &d.account)?);
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'missed' WHERE id = ?1",
                        [&d.id],
                    )?;
                } else {
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'failed', error = ?2 WHERE id = ?1",
                        params![d.id, "there was no sign of you for three months"],
                    )?;
                }
                continue;
            }
            // An agent's waits until tools are up again; a person's goes.
            if down
                && serde_json::from_str::<Signed>(&d.json)
                    .is_ok_and(|ev| crate::tools_down::check_event(s, &ev).is_err())
            {
                continue;
            }
            let ev = serde_json::from_str::<Signed>(&d.json).context("unreadable");
            let name = ev.as_ref().map(|e| name_of(&e.event.op)).unwrap_or_default();
            let message = ev.as_ref().ok().and_then(|e| match &e.event.op {
                Op::PostCreate { post, .. } => Some(post.clone()),
                Op::CommentCreate { comment, .. } => Some(comment.clone()),
                _ => None,
            });
            let r: Result<i64> = ev.and_then(|ev| {
                let closed: bool = s
                    .conn()
                    .query_row(
                        "SELECT disabled FROM srv_accounts WHERE id = ?1",
                        [&d.account],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(true);
                ensure!(!closed, "forbidden: the account is closed");
                crate::guard::check_event(s, &ev)?;
                crate::e2ee::guard(s, &ev, &bot)?;
                match s.host_apply(&ev) {
                    Ok(a) => Ok(a.seq),
                    Err(e) => {
                        let msg = e.to_string();
                        match msg.strip_prefix("duplicate:").and_then(|n| n.parse().ok()) {
                            Some(seq) => Ok(seq),
                            None => Err(e),
                        }
                    }
                }
            });
            match r {
                Ok(seq) => {
                    sent += 1;
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'sent', seq = ?2, sent_at = ?3 WHERE id = ?1",
                        params![d.id, seq, now],
                    )?;
                    if let Some(series) = &d.series {
                        s.conn().execute(
                            "UPDATE srv_scheduled_series SET last_at = ?2, last_message = ?3, error = NULL WHERE id = ?1",
                            params![series, now, message],
                        )?;
                    }
                    if now - d.at > LATE {
                        notes.push(Note {
                            account: d.account,
                            title: format!("Sent late: {name}"),
                            text: format!(
                                "Your scheduled message went out {} late, because the server couldn't send it at its time.",
                                span(now - d.at)
                            ),
                        });
                    }
                }
                Err(e) => {
                    let e = e.to_string();
                    s.conn().execute(
                        "UPDATE srv_scheduled SET state = 'failed', error = ?2 WHERE id = ?1",
                        params![d.id, e],
                    )?;
                    notes.push(match &d.series {
                        // The next one may go through, so the series goes
                        // on; its author hears once until one does.
                        Some(id) => {
                            let n = s.conn().execute(
                                "UPDATE srv_scheduled_series SET error = ?2 WHERE id = ?1 AND error IS NULL",
                                params![id, why(&e)],
                            )?;
                            if n == 0 {
                                continue;
                            }
                            Note {
                                account: d.account,
                                title: format!("Not sent: {name}"),
                                text: format!(
                                    "Your repeating message couldn't be sent: {}. The next one is still planned; open Scheduled to change or end it.",
                                    why(&e).trim_end_matches('.')
                                ),
                            }
                        }
                        None => Note {
                            account: d.account,
                            title: format!("Not sent: {name}"),
                            text: format!(
                                "Your scheduled message couldn't be sent: {}. Open Scheduled to change it and send it again.",
                                why(&e).trim_end_matches('.')
                            ),
                        },
                    });
                }
            }
        }
        let told = !notes.is_empty();
        tell(srv, s, notes);
        Ok((sent, told))
    })?;
    if sent > 0 || told {
        srv.notify_pub();
    }
    Ok(sent)
}

fn span(ms: i64) -> String {
    let m = ms / 60_000;
    let (n, unit) = match m {
        ..120 => (m, "minutes"),
        120..2880 => (m / 60, "hours"),
        _ => (m / 1440, "days"),
    };
    format!("{n} {unit}")
}

/// Tells people, each in their direct message with @furnace. Agents look
/// at their list instead.
fn tell(srv: &Shared, s: &mut Store, notes: Vec<Note>) {
    for n in notes {
        if let Err(e) = tell_one(srv, s, &n) {
            crate::report!("scheduled: telling {}: {e:#}", n.account);
        }
    }
}

fn tell_one(srv: &Shared, s: &mut Store, n: &Note) -> Result<()> {
    let who = s.person(&n.account)?;
    if who.agent {
        return Ok(());
    }
    let dm = srv.bot_dm(s, &n.account)?;
    let title = crate::guard::outbound(s, &n.title);
    let body = crate::guard::outbound(s, &format!("@{} {}", who.handle, n.text));
    srv.wf_apply(
        s,
        &dm,
        Op::PostCreate {
            post: new_id("p"),
            title,
            body,
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )
}

/// The slower round: devices signed out, series that ended, old rows.
pub fn tidy(srv: &Shared) -> Result<()> {
    let told = srv.with_store(|s| {
        let mut notes = drop_revoked(s)?;
        notes.extend(end_series(s)?);
        notes.extend(crate::still_here::ask(s)?);
        s.conn().execute(
            "DELETE FROM srv_scheduled WHERE series IS NOT NULL AND state != 'pending' AND at < ?1",
            [now_ms() - 7 * 24 * 3_600_000],
        )?;
        let told = !notes.is_empty();
        tell(srv, s, notes);
        Ok(told)
    })?;
    if told {
        srv.notify_pub();
    }
    Ok(())
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut round = 0u64;
        loop {
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = send_due(&s2) {
                    crate::report!("scheduled: {e:#}");
                }
                // Reminders keep their minute too; the Bellows' own round is
                // every five.
                match s2.with_store(|s| s2.fire_due_reminders(s)) {
                    Ok(v) if v["in_thread"].is_number() => s2.notify_pub(),
                    Ok(_) => {}
                    Err(e) => crate::report!("reminders: {e:#}"),
                }
                // An hour after a start, then four times a day.
                if round % 10_800 == 1800 {
                    if let Err(e) = crate::apps::sign_ahead(&s2) {
                        crate::report!("scheduled: {e:#}");
                    }
                }
                if round.is_multiple_of(30) {
                    if let Err(e) = tidy(&s2) {
                        crate::report!("scheduled: {e:#}");
                    }
                }
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            round += 1;
        }
    });
}

// MARK: HTTP

#[derive(Deserialize)]
struct ScheduleReq {
    event: Signed,
    /// The answer to "Send this even if I can't be reached?".
    even_if_unreachable: Option<bool>,
}

#[derive(Deserialize)]
struct SeriesReq {
    series: Series,
    #[serde(default)]
    events: Vec<Signed>,
    /// The series of someone else that this one takes over.
    replaces: Option<String>,
}

#[derive(Deserialize)]
struct PauseReq {
    paused: bool,
}

#[derive(Deserialize)]
struct EventsReq {
    events: Vec<Signed>,
}

#[derive(Deserialize)]
struct SkipQ {
    at: Option<i64>,
    skip: Option<bool>,
}

async fn post_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ScheduleReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| schedule(s, &a.account, &a.device, &b.event, b.even_if_unreachable))
        })
        .await?,
    ))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn change_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ScheduleReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                change(
                    s,
                    &a.account,
                    &a.device,
                    &id,
                    &b.event,
                    b.even_if_unreachable,
                )
            })
        })
        .await?,
    ))
}

async fn cancel_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| cancel(s, &a.account, &id))).await?,
    ))
}

async fn series_list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| series_list(s, &a.account))).await?,
    ))
}

async fn series_set_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<SeriesReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            let v = srv.with_store(|s| {
                let old = match &b.replaces {
                    Some(id) => Some(managed(s, &a.account, id)?),
                    None => None,
                };
                let v = series_set(
                    s,
                    &a.account,
                    &a.device,
                    &b.series,
                    &b.events,
                    b.replaces.as_deref(),
                )?;
                if let Some(old) = old {
                    let by = s.person(&a.account)?.name;
                    let note = Note {
                        title: format!("{by} took over: {}", name_of(&old.op_at(now_ms()))),
                        text: format!(
                            "{by} goes on with your repeating message in their own name."
                        ),
                        account: old.account,
                    };
                    tell(&srv, s, vec![note]);
                }
                Ok::<_, anyhow::Error>(v)
            })?;
            srv.notify_pub();
            Ok::<_, anyhow::Error>(v)
        })
        .await?,
    ))
}

async fn series_more_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<EventsReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| series_more(s, &a.account, &a.device, &id, &b.events)))
            .await?,
    ))
}

async fn series_cancel_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<SkipQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| series_cancel(s, &a.account, &id, q.at, q.skip.unwrap_or(true)))
        })
        .await?,
    ))
}

async fn series_pause_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<PauseReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            let v = srv.with_store(|s| {
                let (v, note) = series_pause(s, &a.account, &id, b.paused)?;
                tell(&srv, s, note.into_iter().collect());
                Ok::<_, anyhow::Error>(v)
            })?;
            srv.notify_pub();
            Ok::<_, anyhow::Error>(v)
        })
        .await?,
    ))
}

async fn space_series_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| space_series(s, &a.account, &space))).await?,
    ))
}

async fn pause_person_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(who): Path<String>,
) -> ApiResult {
    let admin = crate::admin::admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let account = match who.strip_prefix('@') {
                    Some(h) => {
                        s.account_by_handle(h)?
                            .context("not found: no such person")?
                            .id
                    }
                    None => who,
                };
                pause_person(s, &admin, &account)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/scheduled", get(list_route).post(post_route))
        .route(
            "/v1/scheduled/series",
            get(series_list_route).post(series_set_route),
        )
        .route("/v1/scheduled/series/{id}", delete(series_cancel_route))
        .route("/v1/scheduled/series/{id}/events", post(series_more_route))
        .route(
            "/v1/scheduled/series/{id}/paused",
            axum::routing::put(series_pause_route),
        )
        .route("/v1/scheduled/spaces/{space}", get(space_series_route))
        .route(
            "/v1/admin/scheduled/{account}/pause",
            post(pause_person_route),
        )
        .route("/v1/scheduled/{id}", delete(cancel_route).put(change_route))
}
