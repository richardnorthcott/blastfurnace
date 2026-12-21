// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Heat and activity: how lively a post is, and a feel for what is moving
//! across the spaces someone is in.
//!
//! Times here are the authors' clocks (`ts` in the signed event), which is
//! what people mean by "just now"; the host's order is not needed for a feel.

use crate::{Person, Store};
use anyhow::Result;
use rusqlite::params;
use serde::Serialize;
use serde_json::Value;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

/// How lively a post is right now.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Heat {
    pub score: i64,
    /// Posts: none, warm, hot, on_fire. Ideas: spark, flame, wildfire.
    pub level: &'static str,
    /// "Warm", "Hot", "On fire!"; for ideas "Spark", "Flame", "Wildfire"; or empty
    pub label: &'static str,
}

impl Heat {
    pub fn from_score(score: i64) -> Self {
        let (level, label) = match score {
            s if s >= 15 => ("on_fire", "On fire!"),
            s if s >= 8 => ("hot", "Hot"),
            s if s >= 4 => ("warm", "Warm"),
            _ => ("none", ""),
        };
        Heat {
            score,
            level,
            label,
        }
    }

    /// An idea starts as a spark, becomes a flame as it catches on, and a
    /// wildfire when it is hot and has spread to several people.
    pub fn for_idea(score: i64, people: i64) -> Self {
        let (level, label) = match score {
            s if s >= 15 && people >= 3 => ("wildfire", "Wildfire"),
            s if s >= 6 => ("flame", "Flame"),
            _ => ("spark", "Spark"),
        };
        Heat {
            score,
            level,
            label,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveRun {
    pub run: String,
    pub post: String,
    pub post_title: String,
    pub space_name: String,
    pub agent: Person,
    pub state: String,
    pub summary: Option<String>,
    pub steps_done: i64,
    pub steps_total: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActivePerson {
    pub person: Person,
    pub last_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HotPost {
    pub post: String,
    pub title: String,
    pub space_name: String,
    pub heat: Heat,
}

#[derive(Debug, Clone, Serialize)]
pub struct Happening {
    pub seq: i64,
    pub at: i64,
    pub who: Person,
    /// posted, replied, reacted, task, run, joined, edited, resolved, branched, space, other
    pub kind: &'static str,
    pub text: String,
    pub post: Option<String>,
    pub space_name: String,
    /// `{fold: reaction}` (or `{hide: true}`) under the viewer's noise
    /// settings (feature `noise`); absent when it shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise: Option<blastfurnace_proto::noise::Mark>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeatRow {
    pub id: String,
    pub name: String,
    /// Events per bucket, oldest first.
    pub cells: Vec<i64>,
    pub total: i64,
    /// The hottest posts in this space right now (spaces only).
    pub hot: Vec<HotPost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<Person>,
}

/// Where the heat is: spaces and people against time.
#[derive(Debug, Clone, Serialize)]
pub struct HeatMap {
    pub now: i64,
    /// Start of the first bucket and each bucket's length, in ms.
    pub start: i64,
    pub bucket_ms: i64,
    pub spaces: Vec<HeatRow>,
    pub people: Vec<HeatRow>,
    /// The largest cell, for scaling colours.
    pub max: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Activity {
    pub now: i64,
    /// Events per minute for the last 30 minutes, oldest first.
    pub pulse: Vec<i64>,
    pub events_last_hour: i64,
    pub messages_last_hour: i64,
    /// People (not agents) who did something in the last 15 minutes.
    pub active_people: Vec<ActivePerson>,
    pub running: Vec<ActiveRun>,
    pub hot: Vec<HotPost>,
    pub happenings: Vec<Happening>,
}

impl Store {
    /// Replies in the last day, weighted toward the last hour, plus how many
    /// people are talking and whether an agent is at work on it.
    pub fn heat(&self, post: &str, now: i64) -> Result<Heat> {
        let (weighted, people): (i64, i64) = self.conn.query_row(
            "SELECT coalesce(sum(CASE WHEN ?2 - created_at < ?3 THEN 3 WHEN ?2 - created_at < ?4 THEN 2 ELSE 1 END), 0),
                    count(DISTINCT author)
             FROM comments WHERE post = ?1 AND deleted = 0 AND created_at > ?2 - ?5 AND kind != 'system'",
            params![post, now, HOUR, 6 * HOUR, 24 * HOUR],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (created, runs, post_type, reactions): (i64, i64, String, i64) = self.conn.query_row(
            "SELECT p.created_at,
                    (SELECT count(*) FROM runs WHERE post = p.id AND state IN ('queued', 'running', 'needs_approval')),
                    p.post_type,
                    (SELECT count(*) FROM reactions WHERE target = p.id)
             FROM posts p WHERE p.id = ?1",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let fresh = if now - created < HOUR { 2 } else { 0 };
        let crowd = if people > 1 { 2 * (people - 1) } else { 0 };
        let score = weighted + crowd + fresh + runs * 2;
        if post_type == "idea" {
            // Backing an idea with a reaction helps it catch.
            // The person who threw the idea out counts among those it has reached.
            let author_talking: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM comments c JOIN posts p ON p.id = c.post
                               WHERE c.post = ?1 AND c.author = p.author AND c.created_at > ?2 - ?3 AND c.deleted = 0)",
                params![post, now, 24 * HOUR],
                |r| r.get(0),
            )?;
            let reached = people + if author_talking { 0 } else { 1 } + reactions.min(3);
            return Ok(Heat::for_idea(score + reactions, reached));
        }
        Ok(Heat::from_score(score))
    }

    /// What is moving in the viewer's spaces.
    pub fn activity(&self, viewer: &str, now: i64) -> Result<Activity> {
        let ts = "CAST(json_extract(e.json, '$.event.ts') AS INTEGER)";
        let mine = "e.space IN (SELECT space FROM members WHERE account = ?1)";

        let mut pulse = vec![0i64; 30];
        {
            let mut st = self.conn.prepare(&format!(
                "SELECT ({ts} - (?2 - 30 * {MIN})) / {MIN} AS b, count(*) FROM events e
                 WHERE {mine} AND {ts} > ?2 - 30 * {MIN} AND {ts} <= ?2 GROUP BY b"
            ))?;
            let rows = st.query_map(params![viewer, now], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (b, n) = row?;
                if (0..30).contains(&b) {
                    pulse[b as usize] = n;
                }
            }
        }

        let (events_last_hour, messages_last_hour): (i64, i64) = self.conn.query_row(
            &format!(
                "SELECT count(*), coalesce(sum(e.kind IN ('comment_create', 'post_create')), 0) FROM events e
                 WHERE {mine} AND {ts} > ?2 - {HOUR}"
            ),
            params![viewer, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let mut active_people = Vec::new();
        {
            let mut st = self.conn.prepare(&format!(
                "SELECT e.author, max({ts}) AS last FROM events e JOIN accounts a ON a.id = e.author
                 WHERE {mine} AND {ts} > ?2 - 15 * {MIN} AND a.agent = 0 AND e.author != ?1
                 GROUP BY e.author ORDER BY last DESC LIMIT 12"
            ))?;
            let rows = st.query_map(params![viewer, now], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (who, last_at) = row?;
                active_people.push(ActivePerson {
                    person: self.person(&who)?,
                    last_at,
                });
            }
        }

        let mut running = Vec::new();
        {
            let mut st = self.conn.prepare(
                "SELECT r.id, r.post, p.title, s.name, r.agent, r.state, r.summary, r.steps, r.updated_at
                 FROM runs r JOIN posts p ON p.id = r.post AND p.deleted = 0 JOIN spaces s ON s.id = p.space
                 JOIN members m ON m.space = p.space AND m.account = ?1
                 WHERE r.state IN ('queued', 'running', 'needs_approval')
                 ORDER BY r.updated_at DESC LIMIT 20",
            )?;
            let rows = st.query_map([viewer], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })?;
            for row in rows {
                let (run, post, post_title, space_name, agent, state, summary, steps, updated_at) =
                    row?;
                let steps: Vec<Value> = serde_json::from_str(&steps).unwrap_or_default();
                let steps_done = steps.iter().filter(|s| s["state"] == "done").count() as i64;
                running.push(ActiveRun {
                    run,
                    post,
                    post_title,
                    space_name,
                    agent: self.person(&agent)?,
                    state,
                    summary,
                    steps_done,
                    steps_total: steps.len() as i64,
                    updated_at,
                });
            }
        }

        let mut hot = Vec::new();
        {
            let mut st = self.conn.prepare(
                "SELECT DISTINCT p.id, p.title, s.name FROM posts p JOIN spaces s ON s.id = p.space
                 JOIN members m ON m.space = p.space AND m.account = ?1
                 WHERE p.deleted = 0 AND (p.created_at > ?2 - ?3
                    OR p.id IN (SELECT post FROM comments WHERE created_at > ?2 - ?3)
                    OR p.id IN (SELECT post FROM runs WHERE state IN ('queued', 'running', 'needs_approval')))
                 LIMIT 200",
            )?;
            let rows = st.query_map(params![viewer, now, 24 * HOUR], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (post, title, space_name) = row?;
                let heat = self.heat(&post, now)?;
                if heat.level != "none" {
                    hot.push(HotPost {
                        post,
                        title,
                        space_name,
                        heat,
                    });
                }
            }
            hot.sort_by_key(|h| std::cmp::Reverse(h.heat.score));
            hot.truncate(8);
        }

        let happenings = self.happenings(viewer, 40)?;

        Ok(Activity {
            now,
            pulse,
            events_last_hour,
            messages_last_hour,
            active_people,
            running,
            hot,
            happenings,
        })
    }

    /// Events per space and per person over the last `range` ("day": 24
    /// hourly buckets, "week": 7 x 4 six-hour buckets, "month": 30 daily).
    pub fn heat_map(&self, viewer: &str, now: i64, range: &str) -> Result<HeatMap> {
        let (n, bucket_ms) = match range {
            "week" => (28i64, 6 * HOUR),
            "month" => (30, 24 * HOUR),
            _ => (24, HOUR),
        };
        let start = now - n * bucket_ms;
        let ts = "CAST(json_extract(e.json, '$.event.ts') AS INTEGER)";
        let mut by_space: Vec<HeatRow> = Vec::new();
        let mut by_person: Vec<HeatRow> = Vec::new();
        let mut max = 0;
        {
            let mut st = self.conn.prepare(&format!(
                "SELECT e.space, e.author, ({ts} - ?2) / ?3 AS b, count(*) FROM events e
                 WHERE e.space IN (SELECT space FROM members WHERE account = ?1) AND {ts} >= ?2 AND {ts} <= ?4
                 GROUP BY e.space, e.author, b"
            ))?;
            let rows = st.query_map(params![viewer, start, bucket_ms, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (space, author, b, count) = row?;
                if !(0..n).contains(&b) {
                    continue;
                }
                for (list, id) in [(&mut by_space, &space), (&mut by_person, &author)] {
                    let i = match list.iter().position(|r| &r.id == id) {
                        Some(i) => i,
                        None => {
                            list.push(HeatRow {
                                id: id.clone(),
                                name: String::new(),
                                cells: vec![0; n as usize],
                                total: 0,
                                hot: vec![],
                                person: None,
                            });
                            list.len() - 1
                        }
                    };
                    list[i].cells[b as usize] += count;
                    list[i].total += count;
                }
            }
        }
        for r in &mut by_space {
            r.name = self
                .conn
                .query_row("SELECT name FROM spaces WHERE id = ?1", [&r.id], |x| {
                    x.get(0)
                })
                .unwrap_or_default();
        }
        for r in &mut by_person {
            let p = self.person(&r.id)?;
            r.name = p.name.clone();
            r.person = Some(p);
        }
        // The hottest posts per space, from the activity view's list.
        let hot = self.activity(viewer, now)?.hot;
        for h in hot {
            let space: Option<String> = self
                .conn
                .query_row("SELECT space FROM posts WHERE id = ?1", [&h.post], |r| {
                    r.get(0)
                })
                .ok();
            if let Some(row) = by_space.iter_mut().find(|r| Some(&r.id) == space.as_ref()) {
                if row.hot.len() < 3 {
                    row.hot.push(h);
                }
            }
        }
        for r in by_space.iter().chain(by_person.iter()) {
            max = max.max(r.cells.iter().copied().max().unwrap_or(0));
        }
        by_space.sort_by_key(|r| std::cmp::Reverse(r.total));
        by_person.sort_by_key(|r| std::cmp::Reverse(r.total));
        Ok(HeatMap {
            now,
            start,
            bucket_ms,
            spaces: by_space,
            people: by_person,
            max,
        })
    }

    /// The latest things that happened, in words.
    pub fn happenings(&self, viewer: &str, limit: i64) -> Result<Vec<Happening>> {
        let mut st = self.conn.prepare(
            "SELECT e.seq, e.author, e.kind, e.json, e.redacted, s.name FROM events e JOIN spaces s ON s.id = e.space
             WHERE e.space IN (SELECT space FROM members WHERE account = ?1)
             ORDER BY e.seq DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![viewer, limit], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        let noise = self.noise()?;
        for row in rows {
            let (seq, author, kind, json, redacted, space_name) = row?;
            let v: Value = serde_json::from_str(&json).unwrap_or(Value::Null);
            let ev = &v["event"];
            let op = &ev["op"];
            let at = ev["ts"].as_i64().unwrap_or(0);
            let who = self.person(&author)?;
            let post_id = match kind.as_str() {
                "comment_create" | "post_create" | "post_edit" | "post_set_state" | "task_set"
                | "run_set" => op["post"].as_str().map(str::to_string),
                "run_review" | "run_artifacts" | "run_check" | "run_sandbox" => self
                    .conn
                    .query_row(
                        "SELECT post FROM runs WHERE id = ?1",
                        [op["run"].as_str().unwrap_or("")],
                        |r| r.get(0),
                    )
                    .ok(),
                "branch" => op["new_post"].as_str().map(str::to_string),
                "comment_edit" => self.post_of_comment(op["comment"].as_str().unwrap_or(""))?,
                "react" => {
                    let t = op["target"].as_str().unwrap_or("");
                    if t.starts_with("p_") {
                        Some(t.to_string())
                    } else {
                        self.post_of_comment(t)?
                    }
                }
                _ => None,
            };
            let title = match &post_id {
                Some(p) => self
                    .conn
                    .query_row(
                        "SELECT title FROM posts WHERE id = ?1 AND deleted = 0",
                        [p],
                        |r| r.get::<_, String>(0),
                    )
                    .unwrap_or_else(|_| "a deleted post".into()),
                None => String::new(),
            };
            let (k, text) = match kind.as_str() {
                "post_create" => ("posted", format!("posted “{title}”")),
                "comment_create" if op["comment_kind"] == "system" => {
                    ("other", format!("“{title}” was updated from the forge"))
                }
                "comment_create" => ("replied", format!("replied in “{title}”")),
                "comment_edit" | "post_edit" => ("edited", format!("edited “{title}”")),
                "react" if redacted => ("reacted", format!("reacted in “{title}”")),
                "react" => (
                    "reacted",
                    format!(
                        "reacted {} in “{title}”",
                        op["emoji"].as_str().unwrap_or("")
                    ),
                ),
                "task_set" => ("task", format!("updated a task in “{title}”")),
                "run_set" => (
                    "run",
                    match op["state"].as_str().unwrap_or("") {
                        "done" => format!("finished work on “{title}”"),
                        "failed" => format!("hit a problem on “{title}”"),
                        "needs_approval" => format!("needs approval on “{title}”"),
                        "paused" => format!("paused work on “{title}”"),
                        "stopped" => format!("stopped work on “{title}”"),
                        "queued" => format!("queued work on “{title}”"),
                        _ => format!("is working on “{title}”"),
                    },
                ),
                "run_review" => (
                    "run",
                    match op["verdict"].as_str().unwrap_or("") {
                        "accepted" => format!("accepted the work on “{title}”"),
                        _ => format!("sent back the work on “{title}”"),
                    },
                ),
                "commission_set" | "commission_run" | "commission_review" => {
                    let name: Option<String> = self
                        .conn
                        .query_row(
                            "SELECT title FROM commissions WHERE id = ?1 AND seq > 0",
                            [op["commission"].as_str().unwrap_or("")],
                            |r| r.get(0),
                        )
                        .ok();
                    let name = match name {
                        Some(n) => format!("the commission “{n}”"),
                        None => "a commission".into(),
                    };
                    (
                        "run",
                        match (kind.as_str(), op["stopped"].as_bool(), &op["verdict"]) {
                            ("commission_run", ..) if op["on"] == true => {
                                format!("put a run in {name}")
                            }
                            ("commission_run", ..) => format!("took a run out of {name}"),
                            ("commission_review", _, v) if v == "accepted" => {
                                format!("accepted {name}")
                            }
                            ("commission_review", ..) => format!("sent back {name}"),
                            (_, Some(true), _) => format!("stopped {name}"),
                            (_, Some(false), _) => format!("resumed {name}"),
                            _ => format!("set up {name}"),
                        },
                    )
                }
                "run_artifacts" => ("run", format!("shared what it made on “{title}”")),
                "run_sandbox" => (
                    "run",
                    match op["state"].as_str().unwrap_or("") {
                        "stopping" | "gone" => format!("closed the sandbox of “{title}”"),
                        "failed" => format!("couldn’t close the sandbox of “{title}”"),
                        _ => format!("worked in a sandbox on “{title}”"),
                    },
                ),
                "run_check" => (
                    "run",
                    match op["status"].as_str().unwrap_or("") {
                        "running" => format!("is checking the work on “{title}”"),
                        "pass" => format!("checked the work on “{title}”: passed"),
                        "fail" | "error" => format!("checked the work on “{title}”: failed"),
                        _ => format!("checked the work on “{title}”"),
                    },
                ),
                "post_set_state" => (
                    "resolved",
                    match op["state"].as_str().unwrap_or("") {
                        "open" => format!("reopened “{title}”"),
                        _ => format!("resolved “{title}”"),
                    },
                ),
                "branch" => ("branched", format!("branched “{title}”")),
                "member_set" => ("joined", format!("added someone to {space_name}")),
                "member_remove" => ("joined", format!("removed someone from {space_name}")),
                "space_create" | "space_update" => ("space", format!("set up {space_name}")),
                "delete" => ("edited", "deleted something".to_string()),
                _ => ("other", kind.replace('_', " ")),
            };
            let mark = if noise.is_off() || author == viewer {
                None
            } else {
                let source = noise.source(self, &author);
                let signal = match (k, source) {
                    ("reacted", _) => blastfurnace_proto::noise::Signal::Reaction,
                    (_, blastfurnace_proto::noise::Source::Bot) => {
                        blastfurnace_proto::noise::Signal::BotPost
                    }
                    (_, blastfurnace_proto::noise::Source::Agent) => {
                        blastfurnace_proto::noise::Signal::AgentProgress
                    }
                    _ => blastfurnace_proto::noise::Signal::Activity,
                };
                noise
                    .verdict(&blastfurnace_proto::noise::Item {
                        signal,
                        source,
                        author: Some(author.as_str()),
                        workflow: None,
                        followed: true,
                    })
                    .mark()
            };
            out.push(Happening {
                seq,
                at,
                who,
                kind: k,
                text,
                post: post_id,
                space_name,
                noise: mark,
            });
        }
        Ok(out)
    }

    fn post_of_comment(&self, comment: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row("SELECT post FROM comments WHERE id = ?1", [comment], |r| {
                r.get(0)
            })
            .optional()?)
    }
}
