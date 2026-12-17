// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Search everything: an encrypted Tantivy index on this device for posts,
//! comments, code, tasks, agent runs and my memory, merged with the server's
//! search over the Library, the team's memory and the calendar.

use crate::Client;
use anyhow::{anyhow, Result};
use blastfurnace_search::{Doc, SearchIndex};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Fenced code out of Markdown, and the prose without it.
pub fn split_code(body: &str) -> (String, String) {
    let (mut prose, mut code) = (String::new(), String::new());
    let mut inside = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
            continue;
        }
        let out = if inside { &mut code } else { &mut prose };
        out.push_str(line);
        out.push('\n');
    }
    (prose, code)
}

impl Client {
    fn index_key(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"blastfurnace-search-index-v1");
        h.update(self.key.as_slice());
        h.finalize().into()
    }

    fn with_index<T>(&self, f: impl FnOnce(&SearchIndex) -> Result<T>) -> Result<T> {
        let mut g = self
            .index
            .lock()
            .map_err(|_| anyhow!("index lock poisoned"))?;
        if g.is_none() {
            let ix = SearchIndex::open(&self.dir.join("index"), &self.index_key())?;
            if ix.needs_rebuild() {
                self.with_store(|s| s.meta_delete("index_seq"))?;
            }
            *g = Some(ix);
        }
        f(g.as_ref().unwrap())
    }

    /// Everything filed under one post, ready for the index.
    fn post_docs(&self, post: &str) -> Result<Vec<Doc>> {
        self.with_store(|s| {
            let c = s.conn();
            let mut out = Vec::new();
            let author = |id: &str| -> String {
                c.query_row("SELECT handle, name FROM accounts WHERE id = ?1", [id], |r| {
                    Ok(format!("@{} {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .unwrap_or_default()
            };
            let p: Option<(String, String, String, String, i64, String)> = c
                .query_row(
                    "SELECT space, title, body, author, created_at, post_type FROM posts WHERE id = ?1",
                    [post],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .ok();
            let Some((space, title, body, by, at, _ty)) = p else { return Ok(out) };
            let (prose, code) = split_code(&body);
            out.push(Doc { key: format!("post:{post}"), kind: "post".into(), space: space.clone(), post: post.into(), title,
                           body: prose, code, author: author(&by), at });
            let mut q = c.prepare("SELECT id, body, author, created_at FROM comments WHERE post = ?1")?;
            let rows: Vec<(String, String, String, i64)> =
                q.query_map([post], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
            for (id, body, by, at) in rows {
                let (prose, code) = split_code(&body);
                out.push(Doc { key: format!("comment:{id}"), kind: "comment".into(), space: space.clone(), post: post.into(),
                               title: String::new(), body: prose, code, author: author(&by), at });
            }
            let mut q = c.prepare("SELECT id, title, coalesce(owner, created_by), created_at FROM tasks WHERE post = ?1")?;
            let rows: Vec<(String, String, String, i64)> =
                q.query_map([post], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
            for (id, title, by, at) in rows {
                out.push(Doc { key: format!("task:{id}"), kind: "task".into(), space: space.clone(), post: post.into(),
                               title, body: String::new(), code: String::new(), author: author(&by), at });
            }
            let mut q = c.prepare("SELECT id, agent, coalesce(summary, ''), steps, updated_at FROM runs WHERE post = ?1")?;
            let rows: Vec<(String, String, String, String, i64)> =
                q.query_map([post], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<Result<_, _>>()?;
            for (id, agent, summary, steps, at) in rows {
                let steps: Vec<Value> = serde_json::from_str(&steps).unwrap_or_default();
                let body = steps.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n");
                out.push(Doc { key: format!("run:{id}"), kind: "run".into(), space: space.clone(), post: post.into(),
                               title: summary, body, code: String::new(), author: author(&agent), at });
            }
            Ok(out)
        })
    }

    /// The posts touched by events after `seq`.
    fn touched_posts(&self, after: i64) -> Result<(BTreeSet<String>, BTreeSet<String>, i64)> {
        self.with_store(|s| {
            let c = s.conn();
            let mut q =
                c.prepare("SELECT seq, json FROM events WHERE seq > ?1 ORDER BY seq LIMIT 20000")?;
            let rows: Vec<(i64, String)> = q
                .query_map([after], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let mut posts = BTreeSet::new();
            let mut lists = BTreeSet::new();
            let mut last = after;
            for (seq, j) in rows {
                last = seq;
                let v: Value = serde_json::from_str(&j).unwrap_or_default();
                let mut ids = Vec::new();
                collect_ids(&v["event"]["op"], &mut ids);
                for id in ids {
                    if id.starts_with("l_") {
                        lists.insert(id);
                        continue;
                    }
                    if id.starts_with("li_") {
                        continue;
                    }
                    if id.starts_with("p_") {
                        posts.insert(id);
                        continue;
                    }
                    for sql in [
                        "SELECT post FROM comments WHERE id = ?1",
                        "SELECT post FROM tasks WHERE id = ?1",
                        "SELECT post FROM runs WHERE id = ?1",
                    ] {
                        if let Ok(p) = c.query_row(sql, [&id], |r| r.get::<_, String>(0)) {
                            posts.insert(p);
                        }
                    }
                }
            }
            Ok((posts, lists, last))
        })
    }

    /// A list and its items as one document.
    fn list_doc(&self, id: &str) -> Result<Option<Doc>> {
        self.with_store(|s| {
            let c = s.conn();
            let row: Option<(String, String, i64, i64)> = c
                .query_row(
                    "SELECT space, name, archived, updated_at FROM lists WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .ok();
            let Some((space, name, _archived, at)) = row else {
                return Ok(None);
            };
            let mut q = c.prepare(
                "SELECT vals FROM list_items WHERE list = ?1 AND removed = 0 ORDER BY position",
            )?;
            let vals: Vec<String> = q.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
            let body = vals
                .iter()
                .map(|v| {
                    serde_json::from_str::<std::collections::BTreeMap<String, String>>(v)
                        .unwrap_or_default()
                        .into_values()
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Some(Doc {
                key: format!("list:{id}"),
                kind: "list".into(),
                space,
                post: String::new(),
                title: name,
                body,
                code: String::new(),
                author: String::new(),
                at,
            }))
        })
    }

    fn memory_docs(&self) -> Result<Vec<Doc>> {
        let notes = crate::actions::dispatch(self, &json!({"action": "memory"}))?;
        let mut out = Vec::new();
        for n in notes["notes"].as_array().into_iter().flatten() {
            let path = n["path"].as_str().unwrap_or("");
            let body =
                crate::actions::dispatch(self, &json!({"action": "memory_read", "path": path}))
                    .ok()
                    .and_then(|v| v["body"].as_str().map(str::to_string))
                    .unwrap_or_default();
            let (prose, code) = split_code(&body);
            out.push(Doc {
                key: format!("memory:{path}"),
                kind: "memory".into(),
                space: String::new(),
                post: String::new(),
                title: path.trim_end_matches(".md").into(),
                body: prose,
                code,
                author: String::new(),
                at: n["updated_at"].as_i64().unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// Brings the index up to date with the library. Cheap when nothing changed.
    pub fn refresh_index(&self) -> Result<()> {
        let since: Option<i64> =
            self.with_store(|s| Ok(s.meta_get("index_seq")?.and_then(|v| v.parse().ok())))?;
        let full = since.is_none();
        let (posts, lists, last) = if full {
            let all: BTreeSet<String> = self.with_store(|s| {
                let mut q = s.conn().prepare("SELECT id FROM posts")?;
                let v = q
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<_, _>>()?;
                Ok(v)
            })?;
            let lists: BTreeSet<String> = self.with_store(|s| {
                let mut q = s.conn().prepare("SELECT id FROM lists")?;
                let v = q
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<_, _>>()?;
                Ok(v)
            })?;
            let last = self.with_store(|s| s.last_seq())?;
            (all, lists, last)
        } else {
            self.touched_posts(since.unwrap_or(0))?
        };
        if !full && posts.is_empty() && lists.is_empty() && Some(last) == since {
            return Ok(());
        }
        let mut docs = Vec::new();
        for p in &posts {
            docs.push((p.clone(), self.post_docs(p)?));
        }
        let mut list_docs = Vec::new();
        for l in &lists {
            list_docs.push((l.clone(), self.list_doc(l)?));
        }
        let memory = if full
            || self
                .with_store(|s| s.meta_get("index_memory_dirty"))?
                .is_some()
        {
            Some(self.memory_docs()?)
        } else {
            None
        };
        self.with_index(|ix| {
            if full {
                ix.clear()?;
            }
            for (p, ds) in &docs {
                ix.delete_post(p)?;
                for d in ds {
                    ix.put(d)?;
                }
            }
            for (id, d) in &list_docs {
                ix.delete(&format!("list:{id}"))?;
                if let Some(d) = d {
                    ix.put(d)?;
                }
            }
            if let Some(m) = &memory {
                ix.delete_kind("memory")?;
                for d in m {
                    ix.put(d)?;
                }
            }
            ix.commit()
        })?;
        self.with_store(|s| {
            s.meta_set("index_seq", &last.to_string())?;
            s.meta_delete("index_memory_dirty")
        })
    }

    /// Search everything the person can see.
    pub fn search_all(
        &self,
        query: &str,
        space: Option<&str>,
        limit: usize,
        team: bool,
    ) -> Result<Value> {
        let sess = self.require_session()?;
        self.refresh_index()?;
        let mine: Vec<String> = self.with_store(|s| {
            let mut q = s
                .conn()
                .prepare("SELECT space FROM members WHERE account = ?1")?;
            let v = q
                .query_map([&sess.account], |r| r.get::<_, String>(0))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })?;
        // Filters the index can't answer: this device's replica (and, for
        // pins and saved items, the server's lists) answers them, so they
        // work in encrypted spaces too.
        let (rest, filters) = blastfurnace_search::split_filters(query);
        let mut allowed = mine.clone();
        allowed.push(String::new()); // my memory
        if !filters.in_names.is_empty() || !filters.in_dms.is_empty() {
            allowed = self.spaces_named(&sess.account, &filters)?;
        }
        let q = match space {
            Some(sp) => format!("in:{sp} {rest}"),
            None => rest.clone(),
        };
        let want = if filters.is_empty() {
            limit
        } else {
            (limit * 20).clamp(200, 2_000)
        };
        let (mut hits, mut total) = if allowed.is_empty() {
            (vec![], 0)
        } else {
            self.with_index(|ix| ix.search(&q, Some(&allowed), want))?
        };
        if !filters.is_empty() {
            let mut cx = FilterCx::default();
            let mut kept = vec![];
            for h in hits {
                if self.passes(&sess, &h, &filters, &mut cx)? {
                    kept.push(h);
                }
            }
            total = kept.len();
            hits = kept;
        }
        let plain_q = rest
            .split_whitespace()
            .filter(|w| !w.contains(':') && !w.starts_with('-'))
            .collect::<Vec<_>>()
            .join(" ");
        let mut out: Vec<Value> = Vec::new();
        let via = self.with_store(|s| s.via())?;
        for h in hits {
            if let Some(v) = self.describe_hit(&sess.account, &h, &plain_q, &via)? {
                out.push(v);
            }
        }
        // The server's side: the Library, the team's memory and the calendar.
        let mut remote_total = 0;
        if team && space.is_none() && filters.is_empty() {
            let path = format!(
                "/v1/search?q={}&limit={limit}",
                crate::actions::pct_pub(&rest)
            );
            if let Ok(v) = self.get(&sess, &path, std::time::Duration::from_secs(15)) {
                remote_total = v["total"].as_u64().unwrap_or(0) as usize;
                for h in v["hits"].as_array().into_iter().flatten() {
                    out.push(h.clone());
                }
            }
        }
        out.sort_by(|a, b| {
            b["score"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&a["score"].as_f64().unwrap_or(0.0))
        });
        out.truncate(limit);
        Ok(json!({ "hits": out, "total": total + remote_total }))
    }

    /// The viewer's spaces an `in:#name` or `in:@handle` names.
    fn spaces_named(&self, viewer: &str, f: &blastfurnace_search::Filters) -> Result<Vec<String>> {
        self.with_store(|s| {
            let mut out: Option<BTreeSet<String>> = None;
            let mut narrow = |ids: BTreeSet<String>| {
                out = Some(match out.take() {
                    None => ids,
                    Some(o) => o.intersection(&ids).cloned().collect(),
                });
            };
            for n in &f.in_names {
                let ids: BTreeSet<String> = s
                    .conn()
                    .prepare(
                        "SELECT s.id FROM spaces s JOIN members m ON m.space = s.id AND m.account = ?1
                         WHERE lower(s.name) = lower(?2) OR lower(replace(s.name, ' ', '-')) = lower(?2)",
                    )?
                    .query_map(rusqlite::params![viewer, n], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                narrow(ids);
            }
            for h in &f.in_dms {
                let ids: BTreeSet<String> = s
                    .conn()
                    .prepare(
                        "SELECT s.id FROM spaces s JOIN members m ON m.space = s.id AND m.account = ?1
                         JOIN members o ON o.space = s.id JOIN accounts a ON a.id = o.account
                         WHERE s.kind = 'dm' AND lower(a.handle) = lower(?2) AND o.account != ?1",
                    )?
                    .query_map(rusqlite::params![viewer, h.trim_start_matches('@')], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                narrow(ids);
            }
            Ok(out.unwrap_or_default().into_iter().collect())
        })
    }

    /// Whether a hit passes every `has:`, `is:` and `mentions:` filter.
    fn passes(
        &self,
        sess: &crate::Session,
        h: &blastfurnace_search::Hit,
        f: &blastfurnace_search::Filters,
        cx: &mut FilterCx,
    ) -> Result<bool> {
        let (kind, id) = h.key.split_once(':').unwrap_or(("", ""));
        // Tasks and runs stand for their post; lists, the Library and memory
        // have none of these things.
        let target = match kind {
            "post" | "comment" => id.to_string(),
            "task" | "run" if !h.post.is_empty() => h.post.clone(),
            _ => return Ok(false),
        };
        let is_post = target == h.post;
        let row: Option<(String, String, i64)> = self.with_store(|s| {
            let sql = if is_post {
                "SELECT title || ' ' || body, author, seq FROM posts WHERE id = ?1"
            } else {
                "SELECT body, author, seq FROM comments WHERE id = ?1"
            };
            Ok(s.conn()
                .query_row(sql, [&target], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .ok())
        })?;
        let Some((body, author, seq)) = row else {
            return Ok(false);
        };
        for want in &f.has {
            let ok = match want.as_str() {
                "link" => body.contains("http://") || body.contains("https://"),
                "file" | "image" => {
                    let files = cx.files(self, &h.space)?;
                    files.iter().any(|(t, mime)| {
                        *t == target && (want == "file" || mime.starts_with("image/"))
                    })
                }
                "poll" => self.with_store(|s| {
                    Ok(s.conn()
                        .prepare("SELECT 1 FROM polls WHERE post = ?1")?
                        .exists([&h.post])?)
                })?,
                "task" => self.with_store(|s| {
                    Ok(s.conn()
                        .prepare("SELECT 1 FROM tasks WHERE post = ?1")?
                        .exists([&h.post])?)
                })?,
                "pin" => cx.pinned(self, sess, &h.space)?.contains(&target),
                _ => true,
            };
            if !ok {
                return Ok(false);
            }
        }
        for want in &f.is {
            let ok = match want.as_str() {
                "mine" => author == sess.account,
                "pinned" => cx.pinned(self, sess, &h.space)?.contains(&target),
                "saved" => cx.saved(self, sess)?.contains(&target),
                "thread" => {
                    !is_post
                        || self.with_store(|s| {
                            Ok(s.conn()
                                .prepare("SELECT 1 FROM comments WHERE post = ?1 AND deleted = 0")?
                                .exists([&target])?)
                        })?
                }
                "unread" => {
                    author != sess.account
                        && self.with_store(|s| {
                            let seen: i64 = s.conn().query_row(
                                "SELECT coalesce((SELECT seen_seq FROM readstate WHERE account = ?1 AND post = ?2), 0)",
                                rusqlite::params![sess.account, h.post],
                                |r| r.get(0),
                            )?;
                            Ok(seq > seen)
                        })?
                }
                _ => true,
            };
            if !ok {
                return Ok(false);
            }
        }
        for who in &f.mentions {
            let handle = if who.eq_ignore_ascii_case("me") {
                self.with_store(|s| Ok(s.account(&sess.account)?.map(|a| a.handle)))?
                    .unwrap_or_default()
            } else {
                who.to_lowercase()
            };
            let ok = self.with_store(|s| {
                Ok(s.conn()
                    .prepare("SELECT 1 FROM mentions WHERE source = ?1 AND lower(handle) = ?2")?
                    .exists(rusqlite::params![target, handle])?)
            })?;
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn describe_hit(
        &self,
        viewer: &str,
        h: &blastfurnace_search::Hit,
        q: &str,
        via: &blastfurnace_engine::Via,
    ) -> Result<Option<Value>> {
        let (kind, id) = h.key.split_once(':').unwrap_or(("", ""));
        self.with_store(|s| {
            let c = s.conn();
            let post_info = |post: &str| -> Option<(String, String)> {
                c.query_row(
                    "SELECT p.title, sp.name FROM posts p JOIN spaces sp ON sp.id = p.space WHERE p.id = ?1",
                    [post],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok()
            };
            let person = |id: &str| s.person(id).ok().map(|p| json!(p)).unwrap_or(json!({"id": id, "handle": "", "name": "", "agent": false}));
            let base = |target: &str, body: &str, author: Value, at: i64, title: Option<String>| -> Option<Value> {
                let (pt, sn) = post_info(&h.post)?;
                Some(json!({
                    "post": h.post, "post_title": title.unwrap_or(pt), "space": h.space, "space_name": sn, "target": target,
                    "kind": kind, "snippet": blastfurnace_engine::snippet(body, q, 160), "author": author, "at": at, "score": h.score,
                    "has_code": !split_code(body).1.trim().is_empty(),
                }))
            };
            // Posts and comments a connector, integration or hook wrote are marked `via`.
            let marked = |hit: Option<Value>, a: &str, seq: i64| -> Option<Value> {
                let mut hit = hit?;
                if let Some(v) = s.via_at(via, a, seq).ok().flatten() {
                    hit["via"] = v;
                }
                Some(hit)
            };
            let v = match kind {
                "post" => c
                    .query_row("SELECT body, author, created_at, seq FROM posts WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)))
                    .ok()
                    .and_then(|(b, a, t, q)| marked(base(id, &b, person(&a), t, None), &a, q)),
                "comment" => c
                    .query_row("SELECT body, author, created_at, seq FROM comments WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)))
                    .ok()
                    .and_then(|(b, a, t, q)| marked(base(id, &b, person(&a), t, None), &a, q)),
                "task" => c
                    .query_row("SELECT title, created_by, created_at FROM tasks WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
                    .ok()
                    .and_then(|(b, a, t)| base(id, &format!("Task: {b}"), person(&a), t, None)),
                "run" => c
                    .query_row("SELECT coalesce(summary, ''), agent, updated_at FROM runs WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
                    .ok()
                    .and_then(|(b, a, t)| base(id, &format!("Apprentice run: {b}"), person(&a), t, None)),
                "list" => c
                    .query_row("SELECT l.name, sp.name FROM lists l JOIN spaces sp ON sp.id = l.space WHERE l.id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .ok()
                    .map(|(n, sn)| json!({
                        "post": "", "post_title": n, "space": h.space, "space_name": sn, "target": id, "kind": "list",
                        "snippet": "", "author": person(viewer), "at": 0, "score": h.score, "path": id,
                    })),
                "memory" => Some(json!({
                    "post": "", "post_title": id.trim_end_matches(".md"), "space": "", "space_name": "My memory", "target": id,
                    "kind": "memory", "snippet": "", "author": person(viewer), "at": 0, "score": h.score, "path": id,
                })),
                _ => None,
            };
            Ok(v)
        })
    }
}

/// What filtering a search fetched once: pins per space, saved items,
/// files per space.
#[derive(Default)]
struct FilterCx {
    pins: std::collections::HashMap<String, BTreeSet<String>>,
    saved: Option<BTreeSet<String>>,
    files: std::collections::HashMap<String, Vec<(String, String)>>,
}

impl FilterCx {
    fn pinned(
        &mut self,
        c: &Client,
        sess: &crate::Session,
        space: &str,
    ) -> Result<&BTreeSet<String>> {
        if !self.pins.contains_key(space) {
            let v = c
                .get(
                    sess,
                    &format!("/v1/spaces/{}/pins", crate::actions::pct_pub(space)),
                    std::time::Duration::from_secs(15),
                )
                .unwrap_or(json!([]));
            let set = v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["target"].as_str().map(str::to_string))
                .collect();
            self.pins.insert(space.to_string(), set);
        }
        Ok(&self.pins[space])
    }

    fn saved(&mut self, c: &Client, sess: &crate::Session) -> Result<&BTreeSet<String>> {
        if self.saved.is_none() {
            let v = c.get(
                sess,
                "/v1/saved?done=true",
                std::time::Duration::from_secs(15),
            )?;
            self.saved = Some(
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["target"].as_str().map(str::to_string))
                    .collect(),
            );
        }
        Ok(self.saved.as_ref().expect("just set"))
    }

    fn files(&mut self, c: &Client, space: &str) -> Result<&Vec<(String, String)>> {
        if !self.files.contains_key(space) {
            let v = c.with_store(|s| {
                Ok(s.attachments(Some(space), None, None)?
                    .into_iter()
                    .map(|a| (a.target, a.file.mime))
                    .collect::<Vec<_>>())
            })?;
            self.files.insert(space.to_string(), v);
        }
        Ok(&self.files[space])
    }
}

fn collect_ids(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.len() < 80 && s.contains('_') && !s.contains(' ') => {
            out.push(s.clone())
        }
        Value::Array(a) => a.iter().for_each(|x| collect_ids(x, out)),
        Value::Object(o) => o.values().for_each(|x| collect_ids(x, out)),
        _ => {}
    }
}
