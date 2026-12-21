// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Library: the team's specs, manuals, past jobs and logs.
//!
//! Anyone on the server may add to the shelves of specs and manuals and fix
//! what's there, like a wiki. The Scribe (the server's own account) writes up
//! every finished job and keeps a daily log for each space; those shelves are
//! read by the space's members only. A Maester looks after the Library: they
//! may tidy, move and remove anything, and see every shelf. Server admins are
//! always Maesters.

use crate::{db, Server};
use anyhow::{ensure, Result};
use blastfurnace_engine::memory::{Notebook, LIBRARY};
use blastfurnace_engine::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

/// The shelves the Scribe keeps (jobs, logs, file-store cards). The second
/// path segment is a space id.
const KEPT: [&str; 3] = ["Jobs/", "Logs/", "Files/"];

pub fn book<'a>(srv: &Server, s: &'a Store) -> Notebook<'a> {
    match &srv.config.library_vault {
        Some(dir) => Notebook::Folder(dir.clone()),
        None => Notebook::Encrypted(s, LIBRARY),
    }
}

pub fn maesters(s: &Store) -> Result<Vec<String>> {
    Ok(s.meta_get("maesters")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

pub fn set_maester(s: &Store, account: &str, on: bool) -> Result<()> {
    let mut m = maesters(s)?;
    m.retain(|a| a != account);
    if on {
        m.push(account.into());
    }
    s.meta_set("maesters", &serde_json::to_string(&m)?)
}

pub fn is_maester(s: &Store, account: &str) -> Result<bool> {
    Ok(db::is_admin(s, account)? || maesters(s)?.iter().any(|a| a == account))
}

/// The space a kept shelf's note belongs to, for reading and for search.
pub(crate) fn kept_space(path: &str) -> Option<&str> {
    KEPT.iter()
        .find(|k| path.starts_with(*k))
        .map(|k| path[k.len()..].split('/').next().unwrap_or(""))
}

pub(crate) fn member(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM members WHERE space = ?1 AND account = ?2",
            params![space, account],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub fn can_read(s: &Store, account: &str, path: &str) -> Result<bool> {
    match kept_space(path) {
        None => Ok(true),
        Some(space) => Ok(is_maester(s, account)? || member(s, space, account)?),
    }
}

pub fn can_write(srv: &Server, s: &Store, account: &str, path: &str) -> Result<bool> {
    if account == srv.bot.account || is_maester(s, account)? {
        return Ok(true);
    }
    // Installed tools change only through review.
    if path.starts_with("Tools/") {
        return Ok(false);
    }
    Ok(kept_space(path).is_none())
}

/// The space names, for showing kept shelves by name.
fn space_names(s: &Store) -> Result<Value> {
    let mut q = s.conn().prepare("SELECT id, name FROM spaces")?;
    let m: serde_json::Map<String, Value> = q
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, json!(r.get::<_, String>(1)?)))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Value::Object(m))
}

pub fn list(srv: &Server, s: &Store, account: &str) -> Result<Value> {
    let mut notes = Vec::new();
    for n in book(srv, s).list()? {
        if can_read(s, account, &n.path)? {
            notes.push(n);
        }
    }
    Ok(json!({
        "notes": notes,
        "maester": is_maester(s, account)?,
        "vault": srv.config.library_vault.is_some(),
        "spaces": space_names(s)?,
    }))
}

pub fn read(srv: &Server, s: &Store, account: &str, path: &str) -> Result<Value> {
    ensure!(can_read(s, account, path)?, "not found: no document {path}");
    Ok(json!(book(srv, s).read(path)?))
}

pub fn write(srv: &Server, s: &Store, account: &str, path: &str, body: &str) -> Result<()> {
    ensure!(
        can_write(srv, s, account, path)?,
        "forbidden: the Scribe keeps the jobs and logs; ask a Maester to change them"
    );
    let body = crate::guard::clean(s, body)?;
    book(srv, s).write(path, &body, account)?;
    db::audit(s, account, "library_written", path)
}

pub fn delete(srv: &Server, s: &Store, account: &str, path: &str) -> Result<()> {
    ensure!(
        is_maester(s, account)?,
        "forbidden: only a Maester can take a document out of the Library"
    );
    book(srv, s).delete(path)?;
    db::audit(s, account, "library_deleted", path)
}

/// Year, month, day (UTC) from a day count since 1970 (Howard Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn day(ms: i64) -> String {
    let (y, m, d) = civil(ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

fn clock(ms: i64) -> String {
    let secs = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}", secs / 3600, secs / 60 % 60)
}

#[cfg(test)]
#[test]
fn dates() {
    assert_eq!(day(0), "1970-01-01");
    assert_eq!(day(1_797_254_003_163), "2026-12-14");
    assert_eq!(day(951_782_400_000), "2000-02-29");
}

/// A title as a file name.
fn slug(t: &str) -> String {
    let s: String = t
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let s: String = s.chars().take(60).collect();
    if s.is_empty() {
        "Untitled".into()
    } else {
        s
    }
}

/// The Scribe's round: write up every job that finished since the last round,
/// and add it to the day's log. Returns how many it wrote up.
pub fn scribe(srv: &Server, s: &Store) -> Result<usize> {
    let since: i64 = s
        .meta_get("scribe_at")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut q = s.conn().prepare(
        "SELECT r.id, r.space, r.post, r.agent, r.state, r.summary, r.result_comment, r.requested_by,
                r.created_at, r.updated_at, coalesce(nd.name, r.node, ''), p.title, sp.name,
                coalesce(ag.handle, r.agent), coalesce(rq.handle, r.requested_by)
         FROM runs r JOIN posts p ON p.id = r.post JOIN spaces sp ON sp.id = r.space
         LEFT JOIN accounts ag ON ag.id = r.agent LEFT JOIN accounts rq ON rq.id = r.requested_by
         LEFT JOIN nodes nd ON nd.space = r.space AND nd.device = r.node
         WHERE r.state IN ('done', 'failed', 'stopped') AND r.updated_at > ?1
           -- not runs that only follow a T3 Code thread
           AND NOT (r.agent = r.requested_by AND coalesce(json_extract(p.card, '$.kind'), '') = 't3_thread')
         ORDER BY r.updated_at LIMIT 100",
    )?;
    type Row = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        i64,
        i64,
        String,
        String,
        String,
        String,
        String,
    );
    let rows: Vec<Row> = q
        .query_map([since], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(q);
    if rows.is_empty() {
        return Ok(0);
    }
    let nb = book(srv, s);
    let mut last = since;
    for (
        id,
        space,
        post,
        _agent,
        state,
        summary,
        result,
        _req,
        created,
        updated,
        node,
        title,
        space_name,
        agent_h,
        req_h,
    ) in &rows
    {
        let result_body: Option<String> = match result {
            Some(c) => s
                .conn()
                .query_row("SELECT body FROM comments WHERE id = ?1", [c], |r| r.get(0))
                .optional()?,
            None => None,
        };
        let short = &id[id.len().saturating_sub(6)..];
        let path = format!("Jobs/{space}/{} {} {short}.md", day(*updated), slug(title));
        let mut doc = format!(
            "# {title}\n\n| | |\n|---|---|\n| Space | {space_name} |\n| Apprentice | @{agent_h} |\n| Asked by | @{req_h} |\n\
             | Outcome | {state} |\n| Started | {} {} UTC |\n| Finished | {} {} UTC |\n| Took | {} s |\n",
            day(*created), clock(*created), day(*updated), clock(*updated), (updated - created).max(0) / 1000
        );
        if !node.is_empty() {
            doc.push_str(&format!("| Ran on | {node} |\n"));
        }
        doc.push_str(&format!("\nThread: blastfurnace://post/{post}\n"));
        if let Some(sm) = summary.as_deref().filter(|x| !x.is_empty()) {
            doc.push_str(&format!("\n## Summary\n\n{sm}\n"));
        }
        if let Some(b) = result_body {
            let b: String = b.chars().take(20_000).collect();
            doc.push_str(&format!("\n## What it said\n\n{b}\n"));
        }
        doc.push_str("\n*Written up by the Scribe.*\n");
        nb.write(&path, &crate::guard::outbound(s, &doc), &srv.bot.account)?;

        let log = format!("Logs/{space}/{}.md", day(*updated));
        let mut body = nb
            .read(&log)
            .ok()
            .and_then(|n| n.body)
            .unwrap_or_else(|| format!("# {space_name}, {}\n\n", day(*updated)));
        let mark = match state.as_str() {
            "done" => "✅",
            "failed" => "❌",
            _ => "⏹",
        };
        body.push_str(&format!(
            "- {} {mark} @{agent_h} {state} [[{}|{title}]] for @{req_h}\n",
            clock(*updated),
            path.trim_end_matches(".md")
        ));
        nb.write(&log, &body, &srv.bot.account)?;
        last = last.max(*updated);
    }
    s.meta_set("scribe_at", &last.to_string())?;
    Ok(rows.len())
}
