// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Log entries a replica can't apply yet (spec §4.7): made by a newer
//! version of Blastfurnace, or about something that was. They are kept as
//! the host sent them, and never applied on trust: an entry is applied only
//! once this code reads all of it and its signature holds.
//!
//! Most ops depend on the order they come in (comment paths, who is a
//! member when, the last change winning), so an entry put in late could
//! leave a replica that differs from everyone else's. So once kept entries
//! can be read, their whole space is made again from the log
//! ([`Store::begin_replay`]): its events go back into the same queue as the
//! kept ones, and all of them are applied in the host's order. So are the
//! spaces it shares a branch with, since a branch copies another thread as
//! it stood at that point of the log. Marks in `meta` say it is under way,
//! so one that is cut short is taken up again.

use crate::apply::{fts_set, set_mentions};
use crate::{LogEntry, Store};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::{canonical, e2ee::UNREADABLE, newer, Op, PublicDeviceKey, Signed};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Where an entry sits in the log, as far as it says so itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Head {
    pub seq: i64,
    pub id: String,
    pub space: String,
    pub kind: String,
}

/// What this version makes of a log entry as the host sent it.
#[derive(Debug)]
pub enum Reading {
    /// It knows every part of it. Not yet verified: applying it does that.
    Known(Box<LogEntry>),
    /// Its author's device signed it, but it has an op kind or members this
    /// version doesn't know.
    Newer(Head),
    /// An op kind this version doesn't know, and nothing vouches for it:
    /// a newer version wouldn't take it as it is either, so the host may
    /// have altered it.
    Unchecked(Head, String),
    /// A kind this version knows, which doesn't verify; or no entry at all.
    Refused(Head, String),
}

/// Why an entry is in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// See [`Reading::Newer`].
    Newer,
    /// See [`Reading::Unchecked`].
    Unchecked,
    /// Verified and known, but it didn't apply, and an earlier entry of its
    /// space is kept: it may be about that one.
    Waiting,
    /// One of the replica's own events, put back to be applied again.
    Replay,
    /// Fetched from the host to be applied with those; nothing is known
    /// about it yet.
    Fetched,
}

impl Why {
    /// Whether its signature held when it came.
    pub fn verified(self) -> bool {
        matches!(self, Why::Newer | Why::Waiting | Why::Replay)
    }

    fn name(self) -> &'static str {
        match self {
            Why::Newer => "newer",
            Why::Unchecked => "unchecked",
            Why::Waiting => "waiting",
            Why::Replay => "replay",
            Why::Fetched => "fetched",
        }
    }

    fn from_name(s: &str) -> Why {
        match s {
            "newer" => Why::Newer,
            "waiting" => Why::Waiting,
            "replay" => Why::Replay,
            "fetched" => Why::Fetched,
            _ => Why::Unchecked,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Kept {
    pub head: Head,
    /// The entry as the host sent it. None once its words had to go, after
    /// a delete of what it is about: the host has what is left of it.
    pub entry: Option<Value>,
    /// A sealed one's op, as decrypted when it came: keys don't last.
    pub opened: Option<Value>,
    pub why: Why,
}

/// How many entries a replica keeps without showing them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeptCount {
    pub total: i64,
    /// Of those: known, but about something that needs a newer version.
    pub waiting: i64,
    /// Of those: nothing vouches for them.
    pub unchecked: i64,
}

/// How a replayed space gets its log back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// From what this device holds.
    Log,
    /// From the host: this device never had all of it.
    Host,
}

const REPLAY: &str = "replay:";

/// Tables that hold what a space's events made, by their `space` column.
const OF_A_SPACE: &[&str] = &[
    "agent_policies",
    "anchoring_switches",
    "boosts",
    "commission_runs",
    "commissions",
    "emoji",
    "doc_versions",
    "docs",
    "events",
    "field_defs",
    "gauge_updates",
    "gauges",
    "hill_items",
    "hill_updates",
    "fts",
    "fts_rows",
    "goals",
    "lists",
    "members",
    "mls_roster",
    "mod_bans",
    "mod_log",
    "mod_timeouts",
    "nodes",
    "polls",
    "posts",
    "project_versions",
    "role_members",
    "roles",
    "run_check_files",
    "run_checks",
    "run_sandboxes",
    "runs",
    "signoff_policies",
    "signoffs",
    "sprints",
    "status_defs",
    "task_lists",
    "tasks",
    "time_entries",
];

const POSTS: &str = "SELECT id FROM posts WHERE space = ?1";
const ITEMS: &str = "SELECT id FROM posts WHERE space = ?1
    UNION ALL SELECT c.id FROM comments c JOIN posts p ON p.id = c.post WHERE p.space = ?1";

/// Tables that hang off those, with the column and the rows it names.
/// They go first, while those rows are there.
const OF_ITS_ROWS: &[(&str, &str, &str)] = &[
    ("reactions", "target", ITEMS),
    ("versions", "target", ITEMS),
    ("mentions", "source", ITEMS),
    ("participants", "post", POSTS),
    ("readstate", "post", POSTS),
    ("branches", "new_post", POSTS),
    ("branches", "from_post", POSTS),
    ("comments", "post", POSTS),
    (
        "task_places",
        "task",
        "SELECT id FROM tasks WHERE space = ?1",
    ),
    ("task_deps", "task", "SELECT id FROM tasks WHERE space = ?1"),
    ("list_pins", "list", "SELECT id FROM lists WHERE space = ?1"),
    (
        "list_items",
        "list",
        "SELECT id FROM lists WHERE space = ?1",
    ),
    (
        "goal_links",
        "goal",
        "SELECT id FROM goals WHERE space = ?1",
    ),
    (
        "poll_votes",
        "poll",
        "SELECT id FROM polls WHERE space = ?1",
    ),
    (
        "signoff_answers",
        "signoff",
        "SELECT id FROM signoffs WHERE space = ?1",
    ),
    (
        "signoff_rounds",
        "signoff",
        "SELECT id FROM signoffs WHERE space = ?1",
    ),
];

/// This module's own tables, by `space`.
const OWN: &[&str] = &["kept", "opened", "kept_marks", "kept_words"];

/// Where the words of sealed events end up: table, whether its rows can be
/// marked deleted (those stay empty), columns. Only for libraries from before `opened`: see [`Store::begin_replay`].
const WORDS: &[(&str, bool, &[&str])] = &[
    ("posts", true, &["title", "body", "card"]),
    ("comments", true, &["body", "card", "anchor"]),
    ("tasks", false, &["title", "labels", "fields"]),
    ("goals", false, &["title", "description"]),
    (
        "runs",
        false,
        &["steps", "summary", "review_note", "artifacts"],
    ),
    ("run_checks", false, &["name", "record"]),
    ("commissions", false, &["title", "brief", "review_note"]),
    ("lists", false, &["name", "columns"]),
    ("list_items", false, &["vals"]),
    ("time_entries", true, &["note"]),
];

/// Whether `v` has one of `ids` as a value anywhere in it.
fn names_one(v: &Value, ids: &BTreeSet<String>) -> bool {
    match v {
        Value::String(s) => ids.contains(s),
        Value::Array(a) => a.iter().any(|x| names_one(x, ids)),
        Value::Object(o) => o.values().any(|x| names_one(x, ids)),
        _ => false,
    }
}

fn head_of(raw: &Value) -> Head {
    let s = |p: &str| {
        raw.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Head {
        seq: raw["seq"].as_i64().unwrap_or(0),
        id: s("/event/id"),
        space: s("/event/event/space"),
        kind: s("/event/event/op/kind"),
    }
}

impl Store {
    /// Makes out a log entry as the host sent it. The directory should hold
    /// its device already; nothing is applied.
    pub fn read_entry(&self, raw: &Value) -> Reading {
        let head = head_of(raw);
        if head.seq < 1 {
            return Reading::Refused(head, "a log entry without a sequence number".into());
        }
        let known = newer::known_kind(&head.kind);
        match serde_json::from_value::<LogEntry>(raw.clone()) {
            // Nothing got lost in reading it: what was signed (or, for a
            // redacted entry, what was sent) is what this code holds.
            Ok(e) if whole(&e, raw) => Reading::Known(Box::new(e)),
            Ok(e) => match self.check_raw(raw) {
                Ok(()) => Reading::Newer(head),
                // It doesn't verify either way, and says why when applied.
                Err(_) => Reading::Known(Box::new(e)),
            },
            Err(_) => self.read_unknown(raw, known),
        }
    }

    /// [`Store::read_entry`] for an entry this version can't read.
    /// `known`: it knows the op's kind, so an entry that doesn't verify is
    /// refused, as any event with a bad signature is.
    pub fn read_unknown(&self, raw: &Value, known: bool) -> Reading {
        let head = head_of(raw);
        match self.check_raw(raw) {
            Ok(()) => Reading::Newer(head),
            Err(e) if known => Reading::Refused(head, e.to_string()),
            Err(e) => Reading::Unchecked(head, e.to_string()),
        }
    }

    /// The key of the device a raw event names, when it belongs to the
    /// author it names and isn't revoked.
    fn raw_signer(&self, signed: &Value) -> Result<PublicDeviceKey> {
        let ev = &signed["event"];
        let device = ev["device"].as_str().unwrap_or("");
        let d = self
            .device(device)?
            .with_context(|| format!("unknown device {device}"))?;
        ensure!(
            Some(d.account.as_str()) == ev["author"].as_str(),
            "device does not belong to the author"
        );
        ensure!(!d.revoked, "device has been revoked");
        PublicDeviceKey::from_b64(&d.public)
    }

    /// Checks an entry's signature from its raw JSON; for a redacted one,
    /// that of the delete it rests on (what may be left in it only a
    /// version that knows its kind can say).
    fn check_raw(&self, raw: &Value) -> Result<()> {
        let key = self.raw_signer(&raw["event"])?;
        if raw["redacted"] != true {
            return newer::verify_raw(&raw["event"], &key);
        }
        let d = &raw["redaction"];
        newer::verify_raw(d, &self.raw_signer(d)?)?;
        ensure!(
            d["event"]["op"]["kind"] == "delete"
                && d["event"]["space"] == raw["event"]["event"]["space"]
                && d["id"] != raw["event"]["id"],
            "the redaction isn't a delete in its space"
        );
        Ok(())
    }

    // ---- The queue ----

    pub fn is_kept(&self, seq: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM kept WHERE seq = ?1", [seq], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Keeps an entry without applying it.
    pub fn keep(
        &self,
        head: &Head,
        entry: Option<&Value>,
        opened: Option<&Value>,
        why: Why,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO kept(seq, id, space, kind, entry, opened, why)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                head.seq,
                head.id,
                head.space,
                head.kind,
                entry.map(Value::to_string),
                opened.map(Value::to_string),
                why.name()
            ],
        )?;
        Ok(())
    }

    pub fn unkeep(&self, seq: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM kept WHERE seq = ?1", [seq])?;
        Ok(())
    }

    /// The next entry in the queue after `after`, of one space or any.
    pub fn next_kept(&self, space: Option<&str>, after: i64) -> Result<Option<Kept>> {
        self.next_in("?2 IS NULL OR space = ?2", params![after, space])
    }

    /// The next entry after `after` of the spaces being made again.
    pub fn next_replay(&self, after: i64) -> Result<Option<Kept>> {
        self.next_in(
            "space IN (SELECT substr(k, 8) FROM meta WHERE k LIKE 'replay:%')",
            params![after],
        )
    }

    fn next_in(&self, which: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Option<Kept>> {
        let row: Option<(Head, Option<String>, Option<String>, String)> = self
            .conn
            .query_row(
                &format!(
                    "SELECT seq, id, space, kind, entry, opened, why FROM kept
                     WHERE seq > ?1 AND ({which}) ORDER BY seq LIMIT 1"
                ),
                args,
                |r| {
                    Ok((
                        Head {
                            seq: r.get(0)?,
                            id: r.get(1)?,
                            space: r.get(2)?,
                            kind: r.get(3)?,
                        },
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((head, entry, opened, why)) = row else {
            return Ok(None);
        };
        let parse = |j: Option<String>| j.map(|j| serde_json::from_str(&j)).transpose();
        Ok(Some(Kept {
            head,
            entry: parse(entry)?,
            opened: parse(opened)?,
            why: Why::from_name(&why),
        }))
    }

    /// Whether an entry of the space before `seq` is kept: then a later one
    /// that doesn't apply may be about it.
    pub fn kept_before(&self, space: &str, seq: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM kept WHERE space = ?1 AND seq < ?2 AND why NOT IN ('replay', 'fetched'))",
            params![space, seq],
            |r| r.get(0),
        )?)
    }

    /// Whether the space's members or its encrypted group changed in a way
    /// this version can't read.
    pub fn kept_members(&self, space: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM kept WHERE space = ?1
                 AND kind IN ('member_set', 'member_remove', 'mls_commit'))",
            [space],
            |r| r.get(0),
        )?)
    }

    pub fn kept_count(&self) -> Result<KeptCount> {
        Ok(self.conn.query_row(
            "SELECT count(*), count(*) FILTER (WHERE why = 'waiting'),
                    count(*) FILTER (WHERE why = 'unchecked')
             FROM kept WHERE why NOT IN ('replay', 'fetched')",
            [],
            |r| {
                Ok(KeptCount {
                    total: r.get(0)?,
                    waiting: r.get(1)?,
                    unchecked: r.get(2)?,
                })
            },
        )?)
    }

    /// Spaces with kept entries, and how many each has.
    pub fn kept_spaces(&self) -> Result<Vec<(String, i64)>> {
        let mut st = self.conn.prepare(
            "SELECT space, count(*) FROM kept WHERE why NOT IN ('replay', 'fetched') GROUP BY space ORDER BY space",
        )?;
        let v = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// A `delete` of `target` came at `seq`: the words of earlier kept
    /// entries about it go too. This version can't tell words from the rest
    /// in those, so the whole entry goes and only its place in the log
    /// stays; a newer version asks the host for what is left of it.
    pub fn erase_kept(&self, space: &str, target: &str, seq: i64) -> Result<()> {
        if !self.kept_before(space, seq)? {
            return Ok(());
        }
        let mut ids: BTreeSet<String> = self
            .conn
            .prepare("SELECT id FROM comments WHERE post = ?1")?
            .query_map([target], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        ids.insert(target.to_string());
        let mut after = 0;
        while let Some(k) = self.next_kept(Some(space), after)? {
            if k.head.seq >= seq {
                break;
            }
            after = k.head.seq;
            let Some(entry) = &k.entry else { continue };
            let op = &entry["event"]["event"]["op"];
            if k.head.kind == "delete" || !names_one(op, &ids) {
                continue;
            }
            // A kept comment on a deleted post: what is about it goes too.
            if let Some(c) = op["comment"].as_str() {
                if op["post"].as_str().is_some_and(|p| ids.contains(p)) {
                    ids.insert(c.to_string());
                }
            }
            self.conn.execute(
                "UPDATE kept SET entry = NULL, opened = NULL WHERE seq = ?1",
                [k.head.seq],
            )?;
        }
        Ok(())
    }

    /// A sealed event's op with its words, when this device opened it.
    pub fn opened(&self, id: &str) -> Result<Option<Op>> {
        let j: Option<String> = self
            .conn
            .query_row("SELECT op FROM opened WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(j.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    // ---- Making a space again from the log ----

    /// Spaces whose replay was begun and not finished.
    pub fn replays(&self) -> Result<Vec<(String, From)>> {
        let mut st = self
            .conn
            .prepare("SELECT substr(k, 8), v FROM meta WHERE k LIKE 'replay:%' ORDER BY k")?;
        let v = st
            .query_map([], |r| {
                let how: String = r.get(1)?;
                Ok((
                    r.get(0)?,
                    if how == "host" { From::Host } else { From::Log },
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// The spaces to make again along with `spaces`: those that share a
    /// branch with one of them, and so on.
    pub fn linked_spaces(&self, spaces: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        // A branch's space, and the one it copied from when that is known.
        let links: Vec<(String, Option<String>)> = self
            .conn
            .prepare(
                "SELECT DISTINCT b.space, p.space FROM (
                     SELECT space, json_extract(json, '$.event.op.from_post') AS src
                         FROM events WHERE kind = 'branch'
                     UNION ALL SELECT space, json_extract(entry, '$.event.event.op.from_post')
                         FROM kept WHERE kind = 'branch' AND entry IS NOT NULL) b
                 LEFT JOIN posts p ON p.id = b.src",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = spaces.clone();
        loop {
            let n = out.len();
            for (to, from) in &links {
                match from {
                    // It may be of something kept in one of them.
                    None => {
                        out.insert(to.clone());
                    }
                    Some(f) if out.contains(to) || out.contains(f) => {
                        out.insert(to.clone());
                        out.insert(f.clone());
                    }
                    _ => {}
                }
            }
            if out.len() == n {
                return Ok(out);
            }
        }
    }

    /// Takes spaces apart to make them again: what their events made goes,
    /// and the events go into the queue with the kept ones ([`From::Log`])
    /// or go as well, to be fetched again ([`From::Host`]). What only this
    /// device knows (what was read and followed, and the words it opened)
    /// stays aside until [`Store::finish_replay`].
    pub fn begin_replay(&self, spaces: &BTreeMap<String, From>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (space, from) in spaces {
            set_aside(&tx, space, *from)?;
            take_out(&tx, space)?;
            mark(&tx, space, *from)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Puts a page of a space's log from the host into the queue.
    pub fn fetched(&self, entries: &[Value]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for raw in entries {
            self.keep(&head_of(raw), Some(raw), None, Why::Fetched)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// All of a space's log is in the queue.
    pub fn all_fetched(&self, space: &str) -> Result<()> {
        mark(&self.conn, space, From::Log)
    }

    /// The log is applied again: puts back what was set aside.
    pub fn finish_replay(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (space, _) in self.replays()? {
            put_back(&tx, &space)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Drop everything a replica holds about a space (after you leave it or
    /// are removed), so its content doesn't linger on this device.
    pub fn forget_space(&self, space: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        take_out(&tx, space)?;
        for t in OWN {
            tx.execute(&format!("DELETE FROM {t} WHERE space = ?1"), [space])?;
        }
        tx.execute(
            "DELETE FROM meta WHERE k = ?1",
            [format!("{REPLAY}{space}")],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every table of a replica that holds something of its spaces.
    pub fn space_tables() -> Vec<&'static str> {
        let mut v: Vec<&str> = OF_ITS_ROWS.iter().map(|(t, _, _)| *t).collect();
        v.extend(OF_A_SPACE);
        v.extend(OWN);
        v.push("spaces");
        v.sort_unstable();
        v.dedup();
        v
    }
}

fn mark(c: &Connection, space: &str, from: From) -> Result<()> {
    c.execute(
        "INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![
            format!("{REPLAY}{space}"),
            if from == From::Host { "host" } else { "log" }
        ],
    )?;
    Ok(())
}

/// See [`Store::begin_replay`].
fn set_aside(tx: &Connection, space: &str, from: From) -> Result<()> {
    tx.execute(
        "INSERT INTO kept_marks(space, account, post, seen_seq, followed, snoozed_until)
         SELECT p.space, r.account, r.post, r.seen_seq, r.followed, r.snoozed_until
         FROM readstate r JOIN posts p ON p.id = r.post WHERE p.space = ?1
         ON CONFLICT(account, post) DO UPDATE SET seen_seq = max(seen_seq, excluded.seen_seq),
             followed = excluded.followed, snoozed_until = excluded.snoozed_until",
        [space],
    )?;
    // Sealed events opened before this version kept what it opened:
    // their words are only in the rows they made.
    let old_words: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM events e WHERE e.space = ?1 AND e.redacted = 0
             AND json_extract(e.json, '$.event.e2ee') IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM opened o WHERE o.id = e.id))",
        [space],
        |r| r.get(0),
    )?;
    if old_words {
        for (table, deletes, cols) in WORDS {
            let of = match *table {
                "comments" => "post IN (SELECT id FROM posts WHERE space = ?1)",
                "list_items" => "list IN (SELECT id FROM lists WHERE space = ?1)",
                _ => "space = ?1",
            };
            let live = if *deletes { "AND deleted = 0" } else { "" };
            for col in *cols {
                tx.execute(
                    &format!(
                        "INSERT OR IGNORE INTO kept_words(space, tbl, id, col, val)
                         SELECT ?1, '{table}', id, '{col}', {col} FROM {table}
                         WHERE {of} {live} AND {col} IS NOT NULL
                           AND instr({col}, ?2) = 0"
                    ),
                    params![space, UNREADABLE],
                )?;
            }
        }
    }
    match from {
        From::Log => {
            tx.execute(
                "INSERT OR REPLACE INTO kept(seq, id, space, kind, entry, opened, why)
                 SELECT e.seq, e.id, e.space, e.kind,
                        CASE WHEN e.redacted THEN
                            json_object('seq', e.seq, 'event', json(e.json),
                                'redacted', json('true'),
                                'redaction', (SELECT json(d.json) FROM events d WHERE d.id = e.redacted_by))
                        ELSE json_object('seq', e.seq, 'event', json(e.json)) END,
                        NULL, 'replay'
                 FROM events e WHERE e.space = ?1",
                [space],
            )?;
        }
        From::Host => {
            tx.execute("DELETE FROM kept WHERE space = ?1", [space])?;
        }
    }
    Ok(())
}

/// See [`Store::finish_replay`].
fn put_back(tx: &Connection, space: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO readstate(account, post, seen_seq, followed, snoozed_until)
         SELECT account, post, seen_seq, followed, snoozed_until FROM kept_marks k
         WHERE k.space = ?1 AND EXISTS (SELECT 1 FROM posts p WHERE p.id = k.post)
         ON CONFLICT(account, post) DO UPDATE SET seen_seq = max(seen_seq, excluded.seen_seq),
             followed = coalesce(followed, excluded.followed),
             snoozed_until = coalesce(snoozed_until, excluded.snoozed_until)",
        [space],
    )?;
    let mut words = BTreeSet::new();
    for (table, deletes, cols) in WORDS {
        let live = if *deletes {
            format!("AND {table}.deleted = 0")
        } else {
            String::new()
        };
        for col in *cols {
            let n = tx.execute(
                &format!(
                    "UPDATE {table} SET {col} = k.val FROM kept_words k
                     WHERE k.space = ?1 AND k.tbl = '{table}' AND k.col = '{col}'
                       AND k.id = {table}.id {live}
                       AND ({table}.{col} IS NULL OR instr({table}.{col}, ?2) > 0)"
                ),
                params![space, UNREADABLE],
            )?;
            if n > 0 {
                words.insert(*table);
            }
        }
    }
    // Search and mentions follow the words.
    type Row = (String, String, String, String, String, i64);
    for (table, sql) in [
        (
            "posts",
            "SELECT id, id, title, body, author, seq FROM posts WHERE space = ?1 AND deleted = 0",
        ),
        (
            "comments",
            "SELECT c.id, c.post, '', c.body, c.author, c.seq FROM comments c
             JOIN posts p ON p.id = c.post WHERE p.space = ?1 AND c.deleted = 0",
        ),
    ] {
        if !words.contains(table) {
            continue;
        }
        let found: Vec<Row> = tx
            .prepare(sql)?
            .query_map([space], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        for (id, post, title, body, author, seq) in found {
            fts_set(tx, &id, &post, space, &title, &body)?;
            // A post's mentions are in its title too; a comment has none.
            let words = if title.is_empty() {
                body.clone()
            } else {
                format!("{title}\n{body}")
            };
            set_mentions(tx, &id, &post, &author, seq, &words)?;
        }
    }
    for t in ["kept_marks", "kept_words"] {
        tx.execute(&format!("DELETE FROM {t} WHERE space = ?1"), [space])?;
    }
    tx.execute(
        "DELETE FROM meta WHERE k = ?1",
        [format!("{REPLAY}{space}")],
    )?;
    Ok(())
}

/// Takes out what a space's events made, and the events.
fn take_out(tx: &Connection, space: &str) -> Result<()> {
    for (t, col, rows) in OF_ITS_ROWS {
        tx.execute(&format!("DELETE FROM {t} WHERE {col} IN ({rows})"), [space])?;
    }
    for t in OF_A_SPACE {
        tx.execute(&format!("DELETE FROM {t} WHERE space = ?1"), [space])?;
    }
    tx.execute("DELETE FROM spaces WHERE id = ?1", [space])?;
    Ok(())
}

/// Whether reading the entry lost none of what it was signed (or redacted)
/// with.
fn whole(e: &LogEntry, raw: &Value) -> bool {
    let same = |s: &Signed| s.event.id() == s.id;
    if !e.redacted {
        return same(&e.event);
    }
    let held = json!(e.event.event);
    canonical::to_vec(&held) == canonical::to_vec(&raw["event"]["event"])
        && e.redaction.as_ref().is_none_or(same)
}

/// For a partner server (spec §14.6), which stops at an entry it can't
/// read: an entry as sent, or why it isn't one.
pub fn entry_for_partner(s: &Store, raw: &Value) -> Result<LogEntry> {
    match s.read_entry(raw) {
        Reading::Known(e) => Ok(*e),
        Reading::Newer(h) => bail!(
            "unsupported: entry {} (host seq {}) was made by a newer version of Blastfurnace: update this server to go on",
            h.id, h.seq
        ),
        Reading::Unchecked(h, why) => bail!(
            "unsupported: entry {} (host seq {}) is of a kind this server doesn't know ({:?}), and can't be checked: {why}",
            h.id, h.seq, h.kind
        ),
        Reading::Refused(h, why) => {
            bail!("entry {} (host seq {}) can't be read: {why}", h.id, h.seq)
        }
    }
}
