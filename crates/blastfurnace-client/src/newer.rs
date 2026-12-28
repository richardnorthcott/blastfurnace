// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Log entries made by a newer version of Blastfurnace (spec §4.7). This
//! app keeps them, says how many there are, goes on with everything else,
//! and makes their spaces again from the log once it has been updated. What
//! is kept and how is in `blastfurnace_engine::kept`.

use crate::{Client, Session};
use anyhow::Result;
use blastfurnace_engine::kept::{From, Head, Kept, Reading, Why};
use blastfurnace_engine::LogEntry;
use blastfurnace_proto::{Op, Signed};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// `meta`: the version that last tried to read the kept entries.
const READER: &str = "reader";

/// What became of an entry.
pub(crate) enum Took {
    Applied,
    /// It was here already.
    Already,
    /// Not for this version, or not yet; with its words, when it was sealed.
    Keep(Why, Option<Value>),
    Refused(String),
}

/// Whether an event has the shape this version expects of its op: a newer
/// one may allow more.
pub(crate) fn well_formed(s: &Signed) -> bool {
    match &s.event.e2ee {
        Some(_) => s.event.op.validate_sealed().is_ok(),
        None => s.event.op.validate().is_ok(),
    }
}

impl Client {
    /// Counts something the person should know about: a log their own copy
    /// doesn't agree with.
    pub(crate) fn security_warning(&self, what: &str) -> Result<()> {
        self.with_store(|s| {
            let n: i64 = s
                .meta_get("security_warnings")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            s.meta_set("security_warnings", &(n + 1).to_string())?;
            s.meta_set("last_security_warning", what)
        })
    }

    /// Makes out an entry as the host sent it, after looking up devices the
    /// directory here doesn't have yet.
    pub(crate) fn read_entry(&self, sess: &Session, raw: &Value) -> Result<Reading> {
        for p in ["/event/event/device", "/redaction/event/device"] {
            let Some(d) = raw.pointer(p).and_then(Value::as_str) else {
                continue;
            };
            if self.with_store(|s| s.device(d))?.is_none() {
                match self.refresh_directory(sess) {
                    // Not an entry to refuse: it is read again next time.
                    Err(e) if e.to_string().starts_with("offline") => return Err(e),
                    _ => {}
                }
            }
        }
        #[cfg(test)]
        if let Some(older) = *self.older.lock().unwrap() {
            if let Some(known) = older(&raw["event"]["event"]["op"]) {
                return self.with_store(|s| Ok(s.read_unknown(raw, known)));
            }
        }
        self.with_store(|s| Ok(s.read_entry(raw)))
    }

    /// Takes one entry of the log: applies it, or keeps it, or counts it as
    /// refused. `row` is its place in the queue, when it comes from there.
    /// Returns whether it was applied.
    pub(crate) fn take(
        &self,
        sess: &Session,
        raw: &Value,
        reading: Reading,
        row: Option<&Kept>,
        live: bool,
        notes: &mut Vec<Value>,
    ) -> Result<bool> {
        let (head, took) = match reading {
            Reading::Known(e) => {
                let head = Head {
                    seq: e.seq,
                    id: e.event.id.clone(),
                    space: e.event.event.space.clone(),
                    kind: e.event.event.op.name().into(),
                };
                let took = match self.apply_one(sess, raw, &e, row, live, notes) {
                    Err(err) if err.to_string().starts_with("offline") => return Err(err),
                    Err(err) => Took::Refused(err.to_string()),
                    Ok(t) => t,
                };
                if let (Op::Delete { target }, Took::Applied | Took::Keep(..)) =
                    (&e.event.event.op, &took)
                {
                    self.with_store(|s| s.erase_kept(&head.space, target, head.seq))?;
                }
                (head, took)
            }
            Reading::Newer(head) => {
                // Sealed words are opened now: their key is gone by the
                // time there is a version that can show them.
                let words = match row.and_then(|r| r.opened.clone()) {
                    Some(w) => Some(w),
                    None => self.e2ee_open_raw(raw),
                };
                (head, Took::Keep(Why::Newer, words))
            }
            Reading::Unchecked(head, why) => {
                if !self.with_store(|s| s.is_kept(head.seq))? {
                    self.security_warning(&format!(
                        "event {} (seq {}) is of a kind this version doesn't know ({:?}), and can't be checked: {why}",
                        head.id, head.seq, head.kind
                    ))?;
                }
                (head, Took::Keep(Why::Unchecked, None))
            }
            Reading::Refused(head, why) => (head, Took::Refused(why)),
        };
        let applied = matches!(took, Took::Applied);
        match took {
            Took::Applied | Took::Already => {
                self.with_store(|s| s.unkeep(head.seq))?;
            }
            Took::Keep(why, words) => {
                self.with_store(|s| s.keep(&head, Some(raw), words.as_ref(), why))?;
            }
            // A space this person left, and was added to again later in the
            // log: its history comes when the addition does.
            Took::Refused(err)
                if err == "no such space"
                    && self
                        .with_store(|s| s.meta_get(&format!("left:{}", head.space)))?
                        .is_some() =>
            {
                self.with_store(|s| s.unkeep(head.seq))?;
            }
            Took::Refused(err) => {
                // Keep going, but remember: a replica that can't verify an
                // event is something the person should know about.
                self.security_warning(&format!("event {} (seq {}): {err}", head.id, head.seq))?;
                self.with_store(|s| s.unkeep(head.seq))?;
            }
        }
        Ok(applied)
    }

    /// Why a known entry that didn't apply may still be good: what it is
    /// about may be among the kept ones, or its shape be a newer version's.
    pub(crate) fn may_wait(
        &self,
        raw: &Value,
        e: &LogEntry,
        row: Option<&Kept>,
    ) -> Result<Option<Why>> {
        self.with_store(|s| {
            let signed = row.is_some_and(|r| r.why.verified())
                || matches!(s.read_unknown(raw, true), Reading::Newer(_));
            Ok(if !signed {
                None
            } else if !e.redacted && !well_formed(&e.event) {
                Some(Why::Newer)
            } else if s.kept_before(&e.event.event.space, e.seq)? {
                Some(Why::Waiting)
            } else {
                None
            })
        })
    }

    /// After an update: tries the kept entries again, and makes the spaces
    /// of those that can now be read again from the log, in its order, so
    /// they come out as on a device that had this version all along.
    /// Returns whether anything changed.
    pub(crate) fn catch_up(&self, sess: &Session) -> Result<bool> {
        let mut changed = false;
        // Cut short last time.
        if !self.with_store(|s| s.replays())?.is_empty() {
            self.replay(sess)?;
            changed = true;
        }
        let caps = crate::client_capabilities();
        #[allow(unused_mut)]
        let mut me = format!("{} {}", env!("CARGO_PKG_VERSION"), caps.digest);
        #[cfg(test)]
        if self.older.lock().unwrap().is_some() {
            me.push_str(" older");
        }
        if self.with_store(|s| s.meta_get(READER))?.as_deref() == Some(me.as_str()) {
            return Ok(changed);
        }
        let mut todo: BTreeMap<String, From> = BTreeMap::new();
        let mut after = 0;
        while let Some(k) = self.with_store(|s| s.next_kept(None, after))? {
            after = k.head.seq;
            let raw = match k.entry {
                Some(v) => v,
                // Its words went with a delete: what is left is the host's.
                None => match self.fetch_again(sess, &k.head)? {
                    Some(v) => {
                        self.with_store(|s| s.keep(&k.head, Some(&v), None, k.why))?;
                        v
                    }
                    None => continue,
                },
            };
            // That one goes with what it waits for.
            if k.why == Why::Waiting {
                continue;
            }
            let Reading::Known(e) = self.read_entry(sess, &raw)? else {
                continue;
            };
            if !e.redacted && !well_formed(&e.event) {
                continue;
            }
            // When this device joined the space (or left it) without
            // knowing, it doesn't hold all of the log.
            let about_me = matches!(&e.event.event.op,
                Op::MemberSet { account, .. } | Op::MemberRemove { account } if *account == sess.account);
            let space = e.event.event.space.clone();
            let here = self.with_store(|s| Ok(s.role(&space, &sess.account)?.is_some()))?;
            let from = todo.entry(space).or_insert(From::Log);
            if about_me || !here {
                *from = From::Host;
            }
        }
        if !todo.is_empty() {
            self.with_store(|s| {
                for space in s.linked_spaces(&todo.keys().cloned().collect())? {
                    todo.entry(space).or_insert(From::Log);
                }
                s.begin_replay(&todo)
            })?;
            self.replay(sess)?;
            changed = true;
        }
        self.with_store(|s| s.meta_set(READER, &me))?;
        Ok(changed)
    }

    /// Applies the log of the spaces [`Store::begin_replay`] took apart
    /// again. Notifications for what comes late aren't shown: it is there,
    /// and unread where it wasn't read.
    ///
    /// [`Store::begin_replay`]: blastfurnace_engine::Store::begin_replay
    fn replay(&self, sess: &Session) -> Result<()> {
        for (space, from) in self.with_store(|s| s.replays())? {
            if from == From::Host {
                self.fetch_space(sess, &space)?;
            }
        }
        let mut after = 0;
        while let Some(k) = self.with_store(|s| s.next_replay(after))? {
            after = k.head.seq;
            let Some(raw) = k.entry.clone() else { continue };
            let reading = self.read_entry(sess, &raw)?;
            self.take(sess, &raw, reading, Some(&k), false, &mut vec![])?;
        }
        self.with_store(|s| {
            s.finish_replay()?;
            // The search index goes by sequence number: it starts again.
            s.meta_delete("index_seq")
        })
    }

    /// Puts a space's log, as far as this device has got, into the queue.
    fn fetch_space(&self, sess: &Session, space: &str) -> Result<()> {
        let cursor: i64 = self
            .with_store(|s| s.meta_get("cursor"))?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut since = 0;
        loop {
            let r = match self.get(
                sess,
                &format!("/v1/spaces/{space}/events?since={since}&limit=2000"),
                Duration::from_secs(60),
            ) {
                // Not a member any more.
                Err(e) if e.to_string().starts_with("not found") => {
                    self.with_store(|s| s.forget_space(space))?;
                    self.forget_kept_of(space)?;
                    let _ = self.e2ee_forget(space);
                    return Ok(());
                }
                r => r?,
            };
            let entries = r["entries"].as_array().cloned().unwrap_or_default();
            let seq = |e: &Value| e["seq"].as_i64().unwrap_or(0);
            let page: Vec<Value> = entries
                .iter()
                .filter(|e| (1..=cursor).contains(&seq(e)))
                .cloned()
                .collect();
            self.with_store(|s| s.fetched(&page))?;
            let last = entries.last().map_or(0, seq);
            if r["more"] != true || last <= since || last >= cursor {
                break;
            }
            since = last;
        }
        self.with_store(|s| s.all_fetched(space))
    }

    /// An entry from the host, as it is there now.
    fn fetch_again(&self, sess: &Session, head: &Head) -> Result<Option<Value>> {
        let r = self.get(
            sess,
            &format!(
                "/v1/spaces/{}/events?since={}&limit=1",
                head.space,
                head.seq - 1
            ),
            Duration::from_secs(30),
        );
        match r {
            Err(e) if e.to_string().starts_with("not found") => Ok(None),
            Err(e) => Err(e),
            Ok(r) => Ok(r["entries"]
                .get(0)
                .filter(|e| e["seq"] == head.seq && e["event"]["id"] == head.id.as_str())
                .cloned()),
        }
    }

    /// Adds what this version can't show to a `sync` or `status` answer.
    pub(crate) fn tell_newer(&self, out: &mut Value) -> Result<()> {
        let (n, spaces) = self.with_store(|s| {
            let mut spaces = vec![];
            for (id, n) in s.kept_spaces()? {
                let name: Option<String> = s
                    .conn()
                    .query_row("SELECT name FROM spaces WHERE id = ?1", [&id], |r| r.get(0))
                    .optional()?;
                spaces.push(json!({"space": id, "name": name, "count": n}));
            }
            Ok((s.kept_count()?, spaces))
        })?;
        out["needs_newer"] = json!(n.total);
        if n.total > 0 {
            let mut text = format!(
                "{} item{} need{} a newer version of Blastfurnace.",
                n.total,
                if n.total == 1 { "" } else { "s" },
                if n.total == 1 { "s" } else { "" },
            );
            if n.unchecked > 0 {
                text.push_str(&format!(
                    " {} of them can't be checked: the server may have altered {}.",
                    n.unchecked,
                    if n.unchecked == 1 { "it" } else { "them" }
                ));
            }
            out["needs_newer_about"] = json!({"text": text, "waiting": n.waiting,
                "unchecked": n.unchecked, "spaces": spaces});
        }
        Ok(())
    }
}
