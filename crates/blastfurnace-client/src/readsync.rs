// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Keeps read, follow and snooze the same on all your devices.
//!
//! Each change made here is queued (one row per post, newest change per
//! field) and sent on the next sync; then changes made on other devices are
//! fetched and applied. The server keeps the latest change per field (see
//! `blastfurnace_server::readstate`). Servers without the `readstate`
//! feature are left alone.

use crate::{Client, Session};
use anyhow::Result;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS readmarks_out(
    post TEXT PRIMARY KEY,
    seen_seq INTEGER,
    seen_at INTEGER,
    followed INTEGER,
    followed_at INTEGER,
    snoozed_until INTEGER,
    snoozed_at INTEGER
);";

/// One local change to queue.
pub(crate) enum Change {
    Seen(i64),
    Followed(bool),
    Snoozed(Option<i64>),
}

impl Client {
    /// Queues a read-state change for the next sync.
    pub(crate) fn queue_mark(&self, post: &str, change: Change) -> Result<()> {
        let at = now_ms();
        self.with_store(|s| {
            let c = s.conn();
            c.execute(
                "INSERT OR IGNORE INTO readmarks_out(post) VALUES (?1)",
                [post],
            )?;
            match change {
                Change::Seen(seq) => {
                    // Never past what the server has sent us: a local event
                    // still waiting to go out has no server number yet.
                    let cursor: i64 = s
                        .meta_get("cursor")?
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    c.execute(
                        "UPDATE readmarks_out SET seen_seq = ?2, seen_at = ?3 WHERE post = ?1",
                        params![post, seq.min(cursor), at],
                    )?
                }
                Change::Followed(on) => c.execute(
                    "UPDATE readmarks_out SET followed = ?2, followed_at = ?3 WHERE post = ?1",
                    params![post, on, at],
                )?,
                Change::Snoozed(until) => c.execute(
                    "UPDATE readmarks_out SET snoozed_until = ?2, snoozed_at = ?3 WHERE post = ?1",
                    params![post, until, at],
                )?,
            };
            Ok(())
        })
    }

    /// Queues the current read mark of every post in a space.
    pub(crate) fn queue_space_seen(&self, account: &str, space: &str) -> Result<()> {
        let rows: Vec<(String, i64)> = self.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT r.post, r.seen_seq FROM readstate r JOIN posts p ON p.id = r.post
                 WHERE r.account = ?1 AND p.space = ?2",
            )?;
            let v = q
                .query_map(params![account, space], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })?;
        for (post, seq) in rows {
            self.queue_mark(&post, Change::Seen(seq))?;
        }
        Ok(())
    }

    fn server_has_readstate(&self) -> Result<bool> {
        let caps = self.with_store(|s| s.meta_get("server_capabilities"))?;
        Ok(caps
            .and_then(|c| serde_json::from_str::<Value>(&c).ok())
            .is_some_and(|c| c["features"]["readstate"].as_u64().unwrap_or(0) >= 1))
    }

    /// Sends queued changes, then applies changes from other devices.
    /// Returns how many posts changed here.
    pub(crate) fn sync_readstate(&self, sess: &Session) -> Result<usize> {
        if !self.server_has_readstate()? {
            return Ok(0);
        }
        // Send.
        loop {
            let batch: Vec<Value> = self.with_store(|s| {
                let mut q = s.conn().prepare(
                    "SELECT post, seen_seq, seen_at, followed, followed_at, snoozed_until, snoozed_at
                     FROM readmarks_out LIMIT 1000",
                )?;
                let v = q
                    .query_map([], |r| {
                        let mut m = json!({ "post": r.get::<_, String>(0)? });
                        if let Some(at) = r.get::<_, Option<i64>>(2)? {
                            m["seen"] = json!({ "value": r.get::<_, Option<i64>>(1)?.unwrap_or(0), "at": at });
                        }
                        if let Some(at) = r.get::<_, Option<i64>>(4)? {
                            m["followed"] = json!({ "value": r.get::<_, Option<bool>>(3)?.unwrap_or(false), "at": at });
                        }
                        if let Some(at) = r.get::<_, Option<i64>>(6)? {
                            m["snoozed"] = json!({ "value": r.get::<_, Option<i64>>(5)?, "at": at });
                        }
                        Ok(m)
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(v)
            })?;
            if batch.is_empty() {
                break;
            }
            self.put(sess, "/v1/readstate", &json!({ "marks": batch }))?;
            self.with_store(|s| {
                for m in &batch {
                    s.conn().execute(
                        "DELETE FROM readmarks_out WHERE post = ?1",
                        [m["post"].as_str().unwrap_or("")],
                    )?;
                }
                Ok(())
            })?;
        }
        // Fetch.
        let mut changed = 0;
        loop {
            let rev: i64 = self.with_store(|s| {
                Ok(s.meta_get("readstate_rev")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0))
            })?;
            let r = self.get(
                sess,
                &format!("/v1/readstate?since={rev}&limit=1000"),
                Duration::from_secs(30),
            )?;
            let marks = r["marks"].as_array().cloned().unwrap_or_default();
            self.with_store(|s| {
                let c = s.conn();
                for m in &marks {
                    let Some(post) = m["post"].as_str() else { continue };
                    // Not here yet (a space this device hasn't fetched): skip.
                    let known: Option<i64> = c
                        .query_row("SELECT 1 FROM posts WHERE id = ?1", [post], |r| r.get(0))
                        .optional()?;
                    if known.is_none() {
                        continue;
                    }
                    c.execute(
                        "INSERT OR IGNORE INTO readstate(account, post) VALUES (?1, ?2)",
                        params![sess.account, post],
                    )?;
                    if let Some(seq) = m.get("seen_seq").and_then(Value::as_i64) {
                        c.execute(
                            "UPDATE readstate SET seen_seq = ?3 WHERE account = ?1 AND post = ?2",
                            params![sess.account, post, seq],
                        )?;
                    }
                    if let Some(f) = m.get("followed") {
                        c.execute(
                            "UPDATE readstate SET followed = ?3 WHERE account = ?1 AND post = ?2",
                            params![sess.account, post, f.as_bool()],
                        )?;
                    }
                    if let Some(u) = m.get("snoozed_until") {
                        c.execute(
                            "UPDATE readstate SET snoozed_until = ?3 WHERE account = ?1 AND post = ?2",
                            params![sess.account, post, u.as_i64()],
                        )?;
                    }
                    changed += 1;
                }
                s.meta_set("readstate_rev", &r["rev"].as_i64().unwrap_or(rev).to_string())
            })?;
            if !r["more"].as_bool().unwrap_or(false) {
                break;
            }
        }
        Ok(changed)
    }
}
