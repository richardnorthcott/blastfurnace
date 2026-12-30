// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Files attached to posts and comments (feature `files.attachments`),
//! read straight from the log: a file is on a target while the latest
//! `attach` event for that pair says `on` and hasn't been redacted (a
//! delete redacts the attach events of everything it erases).

use crate::Store;
use anyhow::Result;
use blastfurnace_proto::{FileRef, Signed};
use rusqlite::params;
use serde::Serialize;

/// A file on a post or comment.
#[derive(Debug, Clone, Serialize)]
pub struct Attached {
    pub space: String,
    /// The post or comment it is on.
    pub target: String,
    /// The post (the target itself, or the post the comment is on).
    pub post: String,
    pub file: FileRef,
    /// Who attached it, and when (their clock).
    pub by: String,
    pub at: i64,
    pub seq: i64,
}

/// The live attach events, newest state per (target, file), of a space, of
/// a post and its comments, or of a file. Each is its own condition, so
/// each finds its entries by an index (schema 21).
pub(crate) fn live(space: bool, post: bool, file: bool) -> String {
    let mut only = String::new();
    let mut from = "events e";
    if space {
        only += " AND e.space = ?1";
    }
    if post {
        // The post and its comments first, then their entries by the index.
        from = "(SELECT ?2 AS id UNION ALL SELECT id FROM comments WHERE post = ?2) t
     CROSS JOIN events e";
        only += " AND json_extract(e.json, '$.event.op.target') = t.id";
    }
    if file {
        only += " AND json_extract(e.json, '$.event.op.file.id') = ?3";
    }
    format!(
        "SELECT e.seq, e.json, e.space,
       coalesce((SELECT c.post FROM comments c
                 WHERE c.id = json_extract(e.json, '$.event.op.target')),
                json_extract(e.json, '$.event.op.target')) AS post
FROM {from}
WHERE e.kind = 'attach' AND e.redacted = 0
  AND json_extract(e.json, '$.event.op.on') = 1
  AND (?1 IS NULL OR 1) AND (?2 IS NULL OR 1) AND (?3 IS NULL OR 1){only}
  AND NOT EXISTS (
      SELECT 1 FROM events l
      WHERE l.kind = 'attach' AND +l.space = e.space AND +l.seq > e.seq
        AND json_extract(l.json, '$.event.op.file.id') = json_extract(e.json, '$.event.op.file.id')
        AND json_extract(l.json, '$.event.op.target') = json_extract(e.json, '$.event.op.target'))
ORDER BY e.seq"
    )
}

/// The SHA-256 of `file` as it is attached to `target`, when it is.
pub(crate) fn sha_on(
    c: &rusqlite::Connection,
    space: &str,
    target: &str,
    file: &str,
) -> Result<Option<String>> {
    let mut st = c.prepare(&live(true, false, true))?;
    let rows = st
        .query_map(params![space, None::<&str>, file], |r| {
            r.get::<_, String>(1)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .iter()
        .filter_map(|j| serde_json::from_str::<Signed>(j).ok())
        .find_map(|s| match s.event.op {
            blastfurnace_proto::Op::Attach {
                target: t, file: f, ..
            } if t == target => Some(f.sha256),
            _ => None,
        }))
}

/// The files on a post itself (not its comments), as (id, SHA-256).
pub(crate) fn files_of(c: &rusqlite::Connection, post: &str) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare(&live(false, true, false))?;
    let rows = st
        .query_map(params![None::<&str>, post, None::<&str>], |r| {
            r.get::<_, String>(1)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .iter()
        .filter_map(|j| serde_json::from_str::<Signed>(j).ok())
        .filter_map(|s| match s.event.op {
            blastfurnace_proto::Op::Attach { target, file, .. } if target == post => {
                Some((file.id, file.sha256))
            }
            _ => None,
        })
        .collect())
}

impl Store {
    /// Files on a space's posts and comments, oldest first; only those on
    /// `post` (and its comments) when given, only `file` when given (then
    /// also where Docs & Files holds it).
    pub fn attachments(
        &self,
        space: Option<&str>,
        post: Option<&str>,
        file: Option<&str>,
    ) -> Result<Vec<Attached>> {
        let mut st = self
            .conn
            .prepare(&live(space.is_some(), post.is_some(), file.is_some()))?;
        let rows = st.query_map(params![space, post, file], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, json, space, p) = row?;
            if post.is_some_and(|want| want != p) {
                continue;
            }
            let Ok(s) = serde_json::from_str::<Signed>(&json) else {
                continue;
            };
            if let blastfurnace_proto::Op::Attach { target, file, .. } = s.event.op {
                out.push(Attached {
                    space,
                    target,
                    post: p,
                    file,
                    by: s.event.author,
                    at: s.event.ts,
                    seq,
                });
            }
        }
        // Asked about one file: Docs & Files holds files too. There
        // `target` and `post` are the doc's id.
        if let (None, Some(f)) = (post, file) {
            out.extend(self.docs_holding(space, f)?);
        }
        Ok(out)
    }

    /// Whether `account` may read the file: it is on a post or comment, or
    /// a version of a file on Docs & Files, in a space they belong to.
    /// Evidence on a run's checks counts too (feature `run.checks`).
    pub fn file_readable(&self, account: &str, file: &str) -> Result<bool> {
        if self.check_file_readable(account, file)? {
            return Ok(true);
        }
        Ok(self.attachments(None, None, Some(file))?.iter().any(|a| {
            self.conn
                .query_row(
                    "SELECT 1 FROM members WHERE space = ?1 AND account = ?2",
                    params![a.space, account],
                    |_| Ok(()),
                )
                .is_ok()
        }))
    }

    /// Whether any attach event, or version of a file on Docs & Files,
    /// ever named the file (live or not).
    pub fn file_ever_attached(&self, file: &str) -> Result<bool> {
        if self.check_ever_named_file(file)? || self.doc_ever_held(file)? {
            return Ok(true);
        }
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'attach'
                 AND json_extract(json, '$.event.op.file.id') = ?1)",
            [file],
            |r| r.get(0),
        )?)
    }
}
