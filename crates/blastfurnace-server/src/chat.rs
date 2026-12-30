// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Everyday chat conveniences kept by the server, outside the event log:
//! pins (`pins`), personal pins (`pins.mine`), saved items (`saved`), custom status, presence and do
//! not disturb (`status`), user groups for `@team` mentions
//! (`usergroups`), and keyword notifications (`keywords`).
//!
//! None of these change what a space says, so none is an event: pins are
//! per space and shown to its members, the rest are per person. Pins and
//! saved items name a post or comment the person can see; deleted ones drop
//! out of the lists. Do not disturb also silences the Bellows (it counts as
//! quiet hours until it ends).

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_pins(
    space TEXT NOT NULL,
    target TEXT NOT NULL,
    post TEXT NOT NULL,
    by_account TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(space, target)
);
CREATE TABLE IF NOT EXISTS srv_my_pins(
    account TEXT NOT NULL,
    target TEXT NOT NULL,
    post TEXT NOT NULL,
    space TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(account, target)
);
CREATE TABLE IF NOT EXISTS srv_saved(
    account TEXT NOT NULL,
    target TEXT NOT NULL,
    post TEXT NOT NULL,
    space TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    done INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL,
    PRIMARY KEY(account, target)
);
CREATE TABLE IF NOT EXISTS srv_saved_reminders(
    account TEXT NOT NULL,
    target TEXT NOT NULL,
    reminder TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(account, target)
);
CREATE TABLE IF NOT EXISTS srv_status(
    account TEXT PRIMARY KEY,
    emoji TEXT NOT NULL DEFAULT '',
    text TEXT NOT NULL DEFAULT '',
    until INTEGER,
    dnd_until INTEGER,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_usergroups(
    id TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_usergroup_members(
    usergroup TEXT NOT NULL,
    account TEXT NOT NULL,
    PRIMARY KEY(usergroup, account)
);
CREATE INDEX IF NOT EXISTS srv_usergroup_members_account ON srv_usergroup_members(account);
CREATE TABLE IF NOT EXISTS srv_keywords(
    account TEXT PRIMARY KEY,
    words TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL
);
"#;

/// Handles that mention everyone in a space; no account or group may take them.
pub const SPACE_WIDE: &[&str] = &["here", "channel", "everyone"];
/// Pins in one space, at most.
const MAX_PINS: i64 = 100;
/// Personal pins per person, at most.
const MAX_MY_PINS: i64 = 200;
/// Saved items per person, at most.
const MAX_SAVED: i64 = 2_000;
/// Keywords per person, at most.
const MAX_KEYWORDS: usize = 50;
/// Active: signed-in and used within this long.
const ACTIVE_MS: i64 = 10 * 60_000;

/// The space and post of a post or comment that isn't deleted.
pub fn target_of(s: &Store, target: &str) -> Result<Option<(String, String)>> {
    if let Some(r) = s
        .conn()
        .query_row(
            "SELECT space, id FROM posts WHERE id = ?1 AND deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    {
        return Ok(Some(r));
    }
    Ok(s.conn()
        .query_row(
            "SELECT p.space, p.id FROM comments c JOIN posts p ON p.id = c.post
             WHERE c.id = ?1 AND c.deleted = 0 AND p.deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// The target's space and post, if `account` may see it.
fn visible(s: &Store, account: &str, target: &str) -> Result<(String, String)> {
    let (space, post) = target_of(s, target)?.context("not found: no such post or comment")?;
    ensure!(
        s.role(&space, account)?.is_some(),
        "not found: no such post or comment"
    );
    Ok((space, post))
}

/// A short look at a post or comment for lists: title, a snippet, author.
fn glance(s: &Store, target: &str) -> Result<Value> {
    if let Some((title, body, author)) = s
        .conn()
        .query_row(
            "SELECT title, body, author FROM posts WHERE id = ?1",
            [target],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        return Ok(
            json!({"kind": "post", "title": title, "snippet": snippet(&body), "author": author}),
        );
    }
    let (body, author, post_title): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT c.body, c.author, p.title FROM comments c JOIN posts p ON p.id = c.post WHERE c.id = ?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .unwrap_or_default();
    Ok(json!({"kind": "comment", "title": post_title, "snippet": snippet(&body), "author": author}))
}

fn snippet(body: &str) -> String {
    let one = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= 160 {
        one
    } else {
        one.chars().take(159).collect::<String>() + "…"
    }
}

// MARK: pins

/// Pins or unpins a post or comment in its space. Members pin; guests and
/// agents may not.
pub fn pin(s: &Store, account: &str, target: &str, on: bool) -> Result<Value> {
    let (space, post) = target_of(s, target)?.context("not found: no such post or comment")?;
    let role = s
        .role(&space, account)?
        .context("not found: no such post or comment")?;
    ensure!(
        !matches!(role.as_str(), "guest" | "agent"),
        "forbidden: members pin; guests and agents can't"
    );
    if on {
        let n: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_pins WHERE space = ?1",
            [&space],
            |r| r.get(0),
        )?;
        ensure!(
            n < MAX_PINS,
            "invalid: a space has at most {MAX_PINS} pins; unpin one first"
        );
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_pins(space, target, post, by_account, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![space, target, post, account, now_ms()],
        )?;
    } else {
        s.conn().execute(
            "DELETE FROM srv_pins WHERE space = ?1 AND target = ?2",
            params![space, target],
        )?;
    }
    Ok(json!({"space": space, "target": target, "pinned": on}))
}

/// Pins a post as `by` without the member check (an import, signed by
/// @furnace).
pub fn pin_as(s: &Store, space: &str, post: &str, by: &str) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_pins(space, target, post, by_account, at) VALUES (?1, ?2, ?2, ?3, ?4)",
        params![space, post, by, now_ms()],
    )?;
    Ok(())
}

/// A space's pins, newest first.
pub fn pins(s: &Store, account: &str, space: &str) -> Result<Value> {
    ensure!(
        s.role(space, account)?.is_some(),
        "not found: no such space"
    );
    let rows: Vec<(String, String, String, i64)> = s
        .conn()
        .prepare(
            "SELECT target, post, by_account, at FROM srv_pins WHERE space = ?1 ORDER BY at DESC, target",
        )?
        .query_map([space], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (target, post, by, at) in rows {
        if target_of(s, &target)?.is_none() {
            continue;
        }
        let mut v = glance(s, &target)?;
        v["target"] = json!(target);
        v["post"] = json!(post);
        v["pinned_by"] = json!(by);
        v["pinned_at"] = json!(at);
        out.push(v);
    }
    Ok(json!(out))
}

// MARK: personal pins

/// Pins or unpins a post or comment for `account` alone (feature
/// `pins.mine`). Anyone who can read it may; nobody else sees the pin.
pub fn pin_mine(s: &Store, account: &str, target: &str, on: bool) -> Result<Value> {
    if !on {
        s.conn().execute(
            "DELETE FROM srv_my_pins WHERE account = ?1 AND target = ?2",
            params![account, target],
        )?;
        let space = target_of(s, target)?.map(|t| t.0);
        return Ok(json!({"space": space, "target": target, "pinned": false, "mine": true}));
    }
    let (space, post) = visible(s, account, target)?;
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_my_pins WHERE account = ?1",
        [account],
        |r| r.get(0),
    )?;
    let exists = s
        .conn()
        .prepare("SELECT 1 FROM srv_my_pins WHERE account = ?1 AND target = ?2")?
        .exists(params![account, target])?;
    ensure!(
        exists || n < MAX_MY_PINS,
        "invalid: you have {MAX_MY_PINS} pins of your own; unpin one first"
    );
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_my_pins(account, target, post, space, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![account, target, post, space, now_ms()],
    )?;
    Ok(json!({"space": space, "target": target, "pinned": true, "mine": true}))
}

/// `account`'s own pins, newest first, in one space or all of them. A pin
/// on something the person can no longer read (deleted, or they left or
/// were removed from its space) is left out, so its title and snippet
/// never show; it comes back if they can read it again.
pub fn my_pins(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let rows: Vec<(String, String, String, i64)> = s
        .conn()
        .prepare(
            "SELECT target, post, space, at FROM srv_my_pins WHERE account = ?1 AND (?2 IS NULL OR space = ?2)
             ORDER BY at DESC, target",
        )?
        .query_map(params![account, space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (target, post, _pinned_in, at) in rows {
        // Where it is now (a post can move), and whether they may read it.
        let Some((now_space, _)) = target_of(s, &target)? else {
            continue;
        };
        if s.role(&now_space, account)?.is_none() {
            continue;
        }
        let mut v = glance(s, &target)?;
        v["target"] = json!(target);
        v["post"] = json!(post);
        v["space"] = json!(now_space);
        v["pinned_at"] = json!(at);
        out.push(v);
    }
    Ok(json!(out))
}

// MARK: saved items

/// The Bellows reminder a saved item has, if any: (id, at).
fn saved_reminder(s: &Store, account: &str, target: &str) -> Result<Option<(String, i64)>> {
    Ok(s.conn()
        .query_row(
            "SELECT r.reminder, r.at FROM srv_saved_reminders r JOIN srv_reminders b ON b.id = r.reminder
             WHERE r.account = ?1 AND r.target = ?2 AND b.status = 'active'",
            params![account, target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn drop_saved_reminder(s: &Store, account: &str, target: &str) -> Result<()> {
    if let Some((id, _)) = saved_reminder(s, account, target)? {
        let _ = crate::bellows::cancel_reminder(s, account, &id);
    }
    s.conn().execute(
        "DELETE FROM srv_saved_reminders WHERE account = ?1 AND target = ?2",
        params![account, target],
    )?;
    Ok(())
}

/// Saves (or unsaves) a post or comment. `remind_at`: `Some(Some(ms))`
/// sets a Bellows reminder about it then (replacing one it had),
/// `Some(None)` takes the reminder away.
pub fn save(
    s: &Store,
    account: &str,
    target: &str,
    on: bool,
    note: Option<&str>,
    done: Option<bool>,
    remind_at: Option<Option<i64>>,
) -> Result<Value> {
    if !on {
        drop_saved_reminder(s, account, target)?;
        s.conn().execute(
            "DELETE FROM srv_saved WHERE account = ?1 AND target = ?2",
            params![account, target],
        )?;
        return Ok(json!({"target": target, "saved": false}));
    }
    let (space, post) = visible(s, account, target)?;
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_saved WHERE account = ?1",
        [account],
        |r| r.get(0),
    )?;
    let exists: bool = s
        .conn()
        .prepare("SELECT 1 FROM srv_saved WHERE account = ?1 AND target = ?2")?
        .exists(params![account, target])?;
    ensure!(
        exists || n < MAX_SAVED,
        "invalid: you have {MAX_SAVED} saved items; remove some first"
    );
    let note: String = note.unwrap_or("").trim().chars().take(500).collect();
    s.conn().execute(
        "INSERT INTO srv_saved(account, target, post, space, note, done, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(account, target) DO UPDATE SET note = CASE WHEN ?8 THEN excluded.note ELSE note END,
           done = CASE WHEN ?9 THEN excluded.done ELSE done END",
        params![account, target, post, space, note, done.unwrap_or(false), now_ms(), !note.is_empty(), done.is_some()],
    )?;
    let mut out = json!({"target": target, "saved": true});
    match remind_at {
        Some(Some(at)) => {
            ensure!(at > now_ms(), "invalid: remind_at is a time to come");
            drop_saved_reminder(s, account, target)?;
            let note: String = s.conn().query_row(
                "SELECT note FROM srv_saved WHERE account = ?1 AND target = ?2",
                params![account, target],
                |r| r.get(0),
            )?;
            let g = glance(s, target)?;
            let what = if note.is_empty() {
                format!("Saved: {}", g["title"].as_str().unwrap_or(""))
            } else {
                format!("Saved: {note}")
            };
            let comment = (target != post).then_some(target);
            let r = crate::bellows::remind(
                s,
                account,
                Some(&post),
                comment,
                None,
                "at",
                at,
                None,
                &what.chars().take(400).collect::<String>(),
                None,
                None,
            )?;
            let id = r["id"].as_str().unwrap_or("").to_string();
            s.conn().execute(
                "INSERT OR REPLACE INTO srv_saved_reminders(account, target, reminder, at) VALUES (?1, ?2, ?3, ?4)",
                params![account, target, id, at],
            )?;
            out["reminder"] = json!(id);
            out["remind_at"] = json!(at);
        }
        Some(None) => drop_saved_reminder(s, account, target)?,
        None => {}
    }
    Ok(out)
}

/// Saved items, newest first; `done` ones only when asked.
pub fn saved(s: &Store, account: &str, include_done: bool) -> Result<Value> {
    let rows: Vec<(String, String, String, String, bool, i64)> = s
        .conn()
        .prepare(
            "SELECT target, post, space, note, done, at FROM srv_saved WHERE account = ?1 AND (?2 OR done = 0)
             ORDER BY at DESC, target",
        )?
        .query_map(params![account, include_done], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (target, post, space, note, done, at) in rows {
        // Gone, or no longer yours to see.
        if target_of(s, &target)?.is_none() || s.role(&space, account)?.is_none() {
            continue;
        }
        let mut v = glance(s, &target)?;
        v["target"] = json!(target);
        v["post"] = json!(post);
        v["space"] = json!(space);
        v["note"] = json!(note);
        v["done"] = json!(done);
        v["saved_at"] = json!(at);
        let r = saved_reminder(s, account, &target)?;
        v["remind_at"] = json!(r.as_ref().map(|r| r.1));
        v["reminder"] = json!(r.map(|r| r.0));
        out.push(v);
    }
    Ok(json!(out))
}

// MARK: status, presence and do not disturb

#[derive(Debug, Default, Deserialize)]
pub struct StatusReq {
    #[serde(default)]
    pub emoji: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// When the status clears itself (ms); null keeps it until changed.
    #[serde(default)]
    pub until: Option<i64>,
    /// Clear emoji, text and until.
    #[serde(default)]
    pub clear: bool,
    /// Do not disturb for this many minutes (0 ends it).
    #[serde(default)]
    pub dnd_minutes: Option<i64>,
    /// Do not disturb until this time (ms).
    #[serde(default)]
    pub dnd_until: Option<i64>,
}

pub fn set_status(s: &Store, account: &str, r: &StatusReq) -> Result<Value> {
    let now = now_ms();
    let cur: Option<(String, String, Option<i64>, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT emoji, text, until, dnd_until FROM srv_status WHERE account = ?1",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (mut emoji, mut text, mut until, mut dnd) = cur.unwrap_or_default();
    if r.clear {
        emoji.clear();
        text.clear();
        until = None;
    }
    if let Some(e) = &r.emoji {
        let e = e.trim();
        ensure!(e.chars().count() <= 16, "invalid: an emoji, or a :name:");
        emoji = e.to_string();
    }
    if let Some(t) = &r.text {
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        ensure!(
            t.chars().count() <= 100,
            "invalid: a status is up to 100 characters"
        );
        text = t;
    }
    if r.until.is_some() || r.emoji.is_some() || r.text.is_some() {
        until = r.until.filter(|u| *u > now);
    }
    if let Some(m) = r.dnd_minutes {
        ensure!(
            (0..=60 * 24 * 14).contains(&m),
            "invalid: dnd_minutes is 0 to two weeks"
        );
        dnd = (m > 0).then_some(now + m * 60_000);
    }
    if let Some(u) = r.dnd_until {
        dnd = (u > now).then_some(u);
    }
    s.conn().execute(
        "INSERT INTO srv_status(account, emoji, text, until, dnd_until, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account) DO UPDATE SET emoji = excluded.emoji, text = excluded.text, until = excluded.until,
           dnd_until = excluded.dnd_until, updated_at = excluded.updated_at",
        params![account, emoji, text, until, dnd, now],
    )?;
    let h = s.account(account)?.map(|a| a.handle).unwrap_or_default();
    status_of(s, account, &h)
}

/// Whether the person turned on do not disturb and it hasn't ended.
pub fn dnd(s: &Store, account: &str) -> bool {
    s.conn()
        .query_row(
            "SELECT dnd_until FROM srv_status WHERE account = ?1",
            [account],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()
        .is_some_and(|u| u > now_ms())
}

fn status_of(s: &Store, account: &str, handle: &str) -> Result<Value> {
    let now = now_ms();
    let row: Option<(String, String, Option<i64>, Option<i64>)> = s
        .conn()
        .query_row(
            "SELECT emoji, text, until, dnd_until FROM srv_status WHERE account = ?1",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (mut emoji, mut text, until, dnd) = row.unwrap_or_default();
    if until.is_some_and(|u| u <= now) {
        emoji.clear();
        text.clear();
    }
    let dnd = dnd.filter(|u| *u > now);
    let last: Option<i64> = s.conn().query_row(
        "SELECT max(last_used) FROM srv_tokens WHERE account = ?1",
        [account],
        |r| r.get(0),
    )?;
    let presence = if dnd.is_some() {
        "dnd"
    } else if last.is_some_and(|l| now - l < ACTIVE_MS) {
        "active"
    } else {
        "away"
    };
    Ok(json!({
        "account": account, "handle": handle, "emoji": emoji, "text": text,
        "until": until.filter(|u| *u > now), "dnd_until": dnd, "presence": presence,
        "last_active": last,
    }))
}

/// Status and presence of the people named by handle, or of everyone.
pub fn statuses(s: &Store, viewer: &str, handles: Option<&str>) -> Result<Value> {
    let mut out = vec![];
    let unlisted = crate::hidden::unlisted_for(s, viewer)?;
    // You find yourself by the handle you sign in with, also while hidden.
    let own = crate::hidden::own(s, viewer)?.map(|a| a.handle);
    for a in s.accounts()? {
        if a.handle == db::BOT_HANDLE || unlisted.contains(&a.id) {
            continue;
        }
        if let Some(hs) = handles {
            if !hs.split(',').any(|h| {
                let h = h.trim().trim_start_matches('@');
                h.eq_ignore_ascii_case(&a.handle)
                    || a.id == viewer && own.as_ref().is_some_and(|o| h.eq_ignore_ascii_case(o))
            }) {
                continue;
            }
        }
        out.push(status_of(s, &a.id, &a.handle)?);
    }
    Ok(json!(out))
}

// MARK: user groups

#[derive(Debug, Default, Deserialize)]
pub struct GroupReq {
    pub handle: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Handles of the members, all of them (replaces the list).
    #[serde(default)]
    pub members: Option<Vec<String>>,
    /// Handles to add or take away.
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

/// Whether a handle is a user group's (or a space-wide mention).
pub fn group_handle_taken(s: &Store, handle: &str) -> Result<bool> {
    let h = handle.trim().trim_start_matches('@').to_lowercase();
    if SPACE_WIDE.contains(&h.as_str()) {
        return Ok(true);
    }
    if crate::hidden::reserved(s, &h)? {
        return Ok(true);
    }
    Ok(s.conn()
        .prepare("SELECT 1 FROM srv_usergroups WHERE handle = ?1")?
        .exists([h])?)
}

fn account_of_handle(s: &Store, h: &str) -> Result<String> {
    Ok(s.account_by_handle(h)?
        .with_context(|| format!("invalid: no one has the handle {h}"))?
        .id)
}

/// Makes or changes a user group. Anyone (not a guest or agent anywhere
/// only) makes one; its maker and server admins change it.
pub fn set_group(s: &Store, account: &str, r: &GroupReq) -> Result<Value> {
    let handle = r.handle.trim().trim_start_matches('@').to_lowercase();
    ensure!(
        blastfurnace_engine::valid_handle(&handle),
        "invalid: a group handle is 2–40 letters, digits, '.', '_' or '-'"
    );
    ensure!(
        !SPACE_WIDE.contains(&handle.as_str()),
        "invalid: @{handle} already means everyone in a space"
    );
    let me = s.account(account)?.context("unauthorized: sign in")?;
    ensure!(!me.agent, "forbidden: agents don't make user groups");
    let now = now_ms();
    let existing: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT id, created_by FROM srv_usergroups WHERE handle = ?1",
            [&handle],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let id = match existing {
        Some((id, by)) => {
            ensure!(
                by == account || db::is_admin(s, account)?,
                "forbidden: the group's maker and server admins change it"
            );
            if let Some(n) = &r.name {
                s.conn().execute(
                    "UPDATE srv_usergroups SET name = ?2 WHERE id = ?1",
                    params![id, n.trim().chars().take(80).collect::<String>()],
                )?;
            }
            if let Some(d) = &r.description {
                s.conn().execute(
                    "UPDATE srv_usergroups SET description = ?2 WHERE id = ?1",
                    params![id, d.trim().chars().take(300).collect::<String>()],
                )?;
            }
            id
        }
        None => {
            ensure!(
                s.account_by_handle(&handle)?.is_none() && !crate::hidden::reserved(s, &handle)?,
                "invalid: @{handle} is someone's handle"
            );
            let id = new_id("ug");
            let name = r
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(&handle);
            s.conn().execute(
                "INSERT INTO srv_usergroups(id, handle, name, description, created_by, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    id,
                    handle,
                    name.chars().take(80).collect::<String>(),
                    r.description.as_deref().unwrap_or("").trim(),
                    account,
                    now
                ],
            )?;
            id
        }
    };
    if let Some(all) = &r.members {
        let ids = all
            .iter()
            .map(|h| account_of_handle(s, h))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            ids.len() <= 1_000,
            "invalid: a group has at most 1000 people"
        );
        s.conn().execute(
            "DELETE FROM srv_usergroup_members WHERE usergroup = ?1",
            [&id],
        )?;
        for a in ids {
            s.conn().execute(
                "INSERT OR IGNORE INTO srv_usergroup_members(usergroup, account) VALUES (?1, ?2)",
                params![id, a],
            )?;
        }
    }
    for h in &r.add {
        let a = account_of_handle(s, h)?;
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_usergroup_members(usergroup, account) VALUES (?1, ?2)",
            params![id, a],
        )?;
    }
    for h in &r.remove {
        let a = account_of_handle(s, h)?;
        s.conn().execute(
            "DELETE FROM srv_usergroup_members WHERE usergroup = ?1 AND account = ?2",
            params![id, a],
        )?;
    }
    s.conn().execute(
        "UPDATE srv_usergroups SET updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    db::audit(s, account, "usergroup_set", &handle)?;
    group_json(s, account, &id)
}

pub fn delete_group(s: &Store, account: &str, handle: &str) -> Result<Value> {
    let handle = handle.trim().trim_start_matches('@').to_lowercase();
    let (id, by): (String, String) = s
        .conn()
        .query_row(
            "SELECT id, created_by FROM srv_usergroups WHERE handle = ?1",
            [&handle],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such group")?;
    ensure!(
        by == account || db::is_admin(s, account)?,
        "forbidden: the group's maker and server admins delete it"
    );
    s.conn().execute(
        "DELETE FROM srv_usergroup_members WHERE usergroup = ?1",
        [&id],
    )?;
    s.conn()
        .execute("DELETE FROM srv_usergroups WHERE id = ?1", [&id])?;
    db::audit(s, account, "usergroup_delete", &handle)?;
    Ok(json!({"deleted": handle}))
}

fn group_json(s: &Store, viewer: &str, id: &str) -> Result<Value> {
    let (handle, name, description, by): (String, String, String, String) = s.conn().query_row(
        "SELECT handle, name, description, created_by FROM srv_usergroups WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let members: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT m.account, coalesce(a.handle, '') FROM srv_usergroup_members m
             LEFT JOIN accounts a ON a.id = m.account WHERE m.usergroup = ?1 ORDER BY a.handle",
        )?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mine = members.iter().any(|(a, _)| a == viewer);
    Ok(json!({
        "id": id, "handle": handle, "name": name, "description": description, "created_by": by,
        "members": members.into_iter().map(|m| m.1).collect::<Vec<_>>(), "mine": mine,
    }))
}

pub fn groups(s: &Store, viewer: &str) -> Result<Value> {
    let ids: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_usergroups ORDER BY handle")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let out = ids
        .iter()
        .map(|id| group_json(s, viewer, id))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!(out))
}

/// The people a mention of `handle` reaches in `space`: a group's members
/// who are in the space, or every member for `@here`, `@channel` and
/// `@everyone`. Empty for anything else.
pub fn mention_reach(s: &Store, space: &str, handle: &str) -> Result<Vec<String>> {
    let h = handle.to_lowercase();
    let sql = if SPACE_WIDE.contains(&h.as_str()) {
        "SELECT account FROM members WHERE space = ?1 AND role != 'agent' AND ?2 = ?2"
    } else {
        "SELECT g.account FROM srv_usergroup_members g JOIN srv_usergroups u ON u.id = g.usergroup
         JOIN members m ON m.account = g.account AND m.space = ?1 WHERE u.handle = ?2"
    };
    Ok(s.conn()
        .prepare(sql)?
        .query_map(params![space, h], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

// MARK: keywords

pub fn keywords(s: &Store, account: &str) -> Result<Vec<String>> {
    let w: Option<String> = s
        .conn()
        .query_row(
            "SELECT words FROM srv_keywords WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?;
    Ok(w.and_then(|w| serde_json::from_str(&w).ok())
        .unwrap_or_default())
}

pub fn set_keywords(s: &Store, account: &str, words: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for w in words {
        let w = w
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if w.is_empty() || out.contains(&w) {
            continue;
        }
        ensure!(
            w.chars().count() >= 2 && w.chars().count() <= 60,
            "invalid: a keyword is 2 to 60 characters"
        );
        out.push(w);
    }
    ensure!(
        out.len() <= MAX_KEYWORDS,
        "invalid: at most {MAX_KEYWORDS} keywords"
    );
    s.conn().execute(
        "INSERT INTO srv_keywords(account, words, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(account) DO UPDATE SET words = excluded.words, updated_at = excluded.updated_at",
        params![account, serde_json::to_string(&out)?, now_ms()],
    )?;
    Ok(out)
}

/// What a client keeps in its replica so its lanes count group mentions
/// and keywords (meta `mention_groups` and `keywords`).
pub fn mine(s: &Store, account: &str) -> Result<Value> {
    let groups: Vec<String> = s
        .conn()
        .prepare(
            "SELECT u.handle FROM srv_usergroups u JOIN srv_usergroup_members m ON m.usergroup = u.id
             WHERE m.account = ?1 ORDER BY u.handle",
        )?
        .query_map([account], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(json!({"mention_groups": groups, "keywords": keywords(s, account)?}))
}

// MARK: routes

#[derive(Deserialize)]
struct PinReq {
    target: String,
    #[serde(default = "yes")]
    on: bool,
    /// A pin only this person sees (feature `pins.mine`).
    #[serde(default)]
    mine: bool,
}

#[derive(Deserialize)]
struct MyPinsQ {
    #[serde(default)]
    space: Option<String>,
}

#[derive(Deserialize)]
struct SaveReq {
    target: String,
    #[serde(default = "yes")]
    on: bool,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    done: Option<bool>,
    /// A time (ms) to be reminded, or null to take the reminder away.
    #[serde(default, deserialize_with = "some")]
    remind_at: Option<Option<i64>>,
}

/// Tells a field given as null (`Some(None)`) from one left out (`None`).
fn some<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    Ok(Some(Option::<i64>::deserialize(d)?))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct SavedQ {
    #[serde(default)]
    done: bool,
}

#[derive(Deserialize)]
struct StatusQ {
    #[serde(default)]
    handles: Option<String>,
}

#[derive(Deserialize)]
struct KeywordsReq {
    keywords: Vec<String>,
}

async fn pin_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PinReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                if b.mine {
                    pin_mine(s, &a.account, &b.target, b.on)
                } else {
                    pin(s, &a.account, &b.target, b.on)
                }
            })
        })
        .await?,
    ))
}

async fn my_pins_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<MyPinsQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| my_pins(s, &a.account, q.space.as_deref().filter(|x| !x.is_empty())))
        })
        .await?,
    ))
}

async fn pins_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| pins(s, &a.account, &space))).await?,
    ))
}

async fn save_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SaveReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                save(
                    s,
                    &a.account,
                    &b.target,
                    b.on,
                    b.note.as_deref(),
                    b.done,
                    b.remind_at,
                )
            })
        })
        .await?,
    ))
}

async fn saved_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SavedQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| saved(s, &a.account, q.done))).await?,
    ))
}

async fn status_get(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<StatusQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| statuses(s, &a.account, q.handles.as_deref()))).await?,
    ))
}

async fn status_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<StatusReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_status(s, &a.account, &b))).await?,
    ))
}

async fn groups_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| groups(s, &a.account))).await?,
    ))
}

async fn groups_post(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<GroupReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_group(s, &a.account, &b))).await?,
    ))
}

async fn group_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(handle): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| delete_group(s, &a.account, &handle))).await?,
    ))
}

async fn keywords_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(json!({"keywords": keywords(s, &a.account)?}))))
            .await?,
    ))
}

async fn keywords_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<KeywordsReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| Ok(json!({"keywords": set_keywords(s, &a.account, &b.keywords)?})))
        })
        .await?,
    ))
}

async fn mine_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| mine(s, &a.account))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/pins", post(pin_route))
        .route("/v1/pins/mine", get(my_pins_route))
        .route("/v1/spaces/{id}/pins", get(pins_route))
        .route("/v1/saved", get(saved_route).post(save_route))
        .route("/v1/status", get(status_get).put(status_put))
        .route("/v1/usergroups", get(groups_get).post(groups_post))
        .route(
            "/v1/usergroups/{handle}",
            axum::routing::delete(group_delete),
        )
        .route("/v1/keywords", get(keywords_get).put(keywords_put))
        .route("/v1/chat/mine", get(mine_route))
}
