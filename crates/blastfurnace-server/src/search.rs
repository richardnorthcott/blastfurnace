// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's search: the Library, the team's memory and the calendar.
//! Posts and comments are searched on each device, which has them all.
//!
//! The index lives in memory and is rebuilt when any of those change, so
//! nothing new is written to disk.

use crate::{calendar, library, Server};
use anyhow::Result;
use blastfurnace_engine::Store;
use blastfurnace_search::{Doc, SearchIndex};
use serde_json::{json, Value};
use std::sync::Mutex;

pub struct Cache {
    stamp: String,
    index: SearchIndex,
}

pub static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Changes whenever anything searchable here changes.
fn stamp(srv: &Server, s: &Store) -> Result<String> {
    let lib = library::book(srv, s).list()?;
    let mem = crate::notebook(srv, s).list()?;
    let ev: (i64, i64) = s.conn().query_row(
        "SELECT count(*), coalesce(max(updated_at), 0) FROM srv_cal_events",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let feeds: (i64, i64) = s.conn().query_row(
        "SELECT count(*), coalesce(max(last_fetch), 0) FROM srv_cal_feeds",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let sum = |v: &[blastfurnace_engine::memory::Note]| {
        v.iter().map(|n| n.updated_at + n.size as i64).sum::<i64>()
    };
    Ok(format!(
        "{}:{}:{}:{}:{ev:?}:{feeds:?}",
        lib.len(),
        sum(&lib),
        mem.len(),
        sum(&mem)
    ))
}

fn build(srv: &Server, s: &Store) -> Result<SearchIndex> {
    let ix = SearchIndex::in_memory()?;
    let split = |b: &str| {
        let (mut prose, mut code, mut inside) = (String::new(), String::new(), false);
        for l in b.lines() {
            if l.trim_start().starts_with("```") {
                inside = !inside;
                continue;
            }
            let o = if inside { &mut code } else { &mut prose };
            o.push_str(l);
            o.push('\n');
        }
        (prose, code)
    };
    let lib = library::book(srv, s);
    for n in lib.list()? {
        let body = lib
            .read(&n.path)
            .ok()
            .and_then(|x| x.body)
            .unwrap_or_default();
        let (prose, code) = split(&body);
        // Kept shelves belong to a space; the rest to everyone ("").
        let space = ["Jobs/", "Logs/"]
            .iter()
            .find_map(|k| n.path.strip_prefix(k))
            .and_then(|r| r.split('/').next())
            .unwrap_or("")
            .to_string();
        ix.put(&Doc {
            key: format!("library:{}", n.path),
            kind: "library".into(),
            space,
            post: String::new(),
            title: n
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&n.path)
                .trim_end_matches(".md")
                .to_string(),
            body: prose,
            code,
            author: String::new(),
            at: n.updated_at,
        })?;
    }
    let mem = crate::notebook(srv, s);
    for n in mem.list()? {
        let body = mem
            .read(&n.path)
            .ok()
            .and_then(|x| x.body)
            .unwrap_or_default();
        let (prose, code) = split(&body);
        ix.put(&Doc {
            key: format!("team-memory:{}", n.path),
            kind: "memory".into(),
            space: String::new(),
            post: String::new(),
            title: n.path.trim_end_matches(".md").into(),
            body: prose,
            code,
            author: String::new(),
            at: n.updated_at,
        })?;
    }
    let mut q = s.conn().prepare(
        "SELECT id, space, kind, title, location, notes, start, updated_at FROM srv_cal_events",
    )?;
    type EventRow = (String, String, String, String, String, String, String, i64);
    let rows: Vec<EventRow> = q
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    for (id, space, kind, title, loc, notes, start, at) in rows {
        ix.put(&Doc {
            key: format!("event:{id}"),
            kind: "event".into(),
            space,
            post: String::new(),
            title,
            body: format!("{kind} {start} {loc}\n{notes}"),
            code: String::new(),
            author: String::new(),
            at,
        })?;
    }
    // Brought-in calendars: one document per event, not per occurrence.
    let mut q = s.conn().prepare(
        "SELECT c.feed, c.uid, f.space, f.name, c.title, c.location, min(c.start) FROM srv_cal_cache c
         JOIN srv_cal_feeds f ON f.id = c.feed GROUP BY c.feed, c.uid",
    )?;
    let rows: Vec<(String, String, String, String, String, String, String)> = q
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    for (feed, uid, space, name, title, loc, start) in rows {
        ix.put(&Doc {
            key: format!("event:{feed}:{uid}"),
            kind: "event".into(),
            space,
            post: String::new(),
            title,
            body: format!("{name} {start} {loc}"),
            code: String::new(),
            author: String::new(),
            at: 0,
        })?;
    }
    ix.commit()?;
    let _ = calendar::KINDS; // the calendar's own kinds are indexed as words in the body
    Ok(ix)
}

pub fn search(srv: &Server, s: &Store, account: &str, query: &str, limit: usize) -> Result<Value> {
    let st = stamp(srv, s)?;
    let mut g = CACHE
        .lock()
        .map_err(|_| anyhow::anyhow!("search cache poisoned"))?;
    if g.as_ref().map(|c| c.stamp != st).unwrap_or(true) {
        *g = Some(Cache {
            stamp: st,
            index: build(srv, s)?,
        });
    }
    let ix = &g.as_ref().unwrap().index;
    // The spaces this account may see, and "" for what's everyone's.
    let mut allowed: Vec<String> = {
        let mut q = s
            .conn()
            .prepare("SELECT space FROM members WHERE account = ?1")?;
        let v = q
            .query_map([account], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        v
    };
    if library::is_maester(s, account)? {
        let mut q = s.conn().prepare("SELECT id FROM spaces")?;
        allowed = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
    }
    allowed.push(String::new());
    let (hits, total) = ix.search(query, Some(&allowed), limit)?;
    let words = query
        .split_whitespace()
        .filter(|w| !w.contains(':'))
        .collect::<Vec<_>>()
        .join(" ");
    let names: std::collections::HashMap<String, String> = {
        let mut q = s.conn().prepare("SELECT id, name FROM spaces")?;
        let v = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<_, _>>()?;
        v
    };
    let mut out = Vec::new();
    for h in hits {
        let (kind, rest) = h.key.split_once(':').unwrap_or(("", ""));
        let (title, body, path) = match kind {
            "library" => {
                let n = library::book(srv, s).read(rest).ok();
                let name = if rest.starts_with("Jobs/") || rest.starts_with("Logs/") {
                    rest.rsplit('/').next().unwrap_or(rest)
                } else {
                    rest
                };
                (
                    name.trim_end_matches(".md").to_string(),
                    n.and_then(|x| x.body).unwrap_or_default(),
                    rest.to_string(),
                )
            }
            "team-memory" => {
                let n = crate::notebook(srv, s).read(rest).ok();
                (
                    rest.trim_end_matches(".md").to_string(),
                    n.and_then(|x| x.body).unwrap_or_default(),
                    rest.to_string(),
                )
            }
            _ => {
                let t: Option<(String, String, String)> = s
                    .conn()
                    .query_row(
                        "SELECT title, start, notes FROM srv_cal_events WHERE id = ?1",
                        [rest],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .ok();
                match t {
                    Some((t, st, n)) => (t, format!("{st} {n}"), rest.to_string()),
                    None => {
                        let (feed, uid) = rest.split_once(':').unwrap_or(("", ""));
                        let t: Option<(String, String)> = s
                            .conn()
                            .query_row("SELECT title, min(start) FROM srv_cal_cache WHERE feed = ?1 AND uid = ?2", [feed, uid], |r| Ok((r.get(0)?, r.get(1)?)))
                            .ok();
                        let (t, st) = t.unwrap_or_default();
                        (t, st, rest.to_string())
                    }
                }
            }
        };
        let kind_out = if kind == "team-memory" {
            "memory"
        } else {
            kind
        };
        out.push(json!({
            "post": "", "post_title": title, "space": h.space,
            "space_name": if h.space.is_empty() { match kind { "library" => "The Library", "team-memory" => "The team's memory", _ => "Calendar" }.to_string() } else { names.get(&h.space).cloned().unwrap_or_default() },
            "target": h.key, "kind": kind_out, "path": path, "team": true,
            "snippet": blastfurnace_engine::snippet(&body, &words, 160),
            "author": {"id": "", "handle": "", "name": "", "agent": false}, "at": 0, "score": h.score,
        }));
    }
    Ok(json!({ "hits": out, "total": total }))
}
