// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Shared task views (feature `tasks.views`) and a task's history, read
//! from its signed events.

use crate::{Person, Store, TaskQuery, TaskRow};
use anyhow::{Context, Result};
use blastfurnace_proto::{ProofMode, ProofSection, TaskFilter};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// One shared view.
#[derive(Debug, Clone, Serialize)]
pub struct ViewRow {
    pub view: String,
    pub space: String,
    pub name: String,
    pub filter: TaskFilter,
    pub group_by: String,
    pub sort: String,
    pub by: Person,
    pub updated_at: i64,
    /// Whether the viewer follows it.
    pub followed: bool,
}

/// One group of a view's tasks, in the order they're shown.
#[derive(Debug, Clone, Serialize)]
pub struct ViewGroup {
    pub key: String,
    pub tasks: Vec<String>,
}

/// A view with the tasks it shows, sorted, and its groups.
#[derive(Debug, Clone, Serialize)]
pub struct ViewTasks {
    pub view: ViewRow,
    pub tasks: Vec<TaskRow>,
    pub groups: Vec<ViewGroup>,
}

const DAY_MS: i64 = 86_400_000;

/// Whether a task is one the filter shows to `viewer` at `now`.
pub fn view_matches(f: &TaskFilter, viewer: &str, t: &TaskRow, now: i64) -> bool {
    let closed = matches!(t.status.as_str(), "done" | "cancelled");
    if f.status.is_empty() {
        if closed && !f.include_closed {
            return false;
        }
    } else if !f
        .status
        .iter()
        .any(|s| *s == t.status || Some(s) == t.work.status_id.as_ref())
    {
        return false;
    }
    if !f.owners.is_empty() {
        let who = |id: &str| {
            f.owners
                .iter()
                .any(|o| o == id || (o == "me" && id == viewer))
        };
        let owned =
            t.owner.as_ref().is_some_and(|p| who(&p.id)) || t.assignees.iter().any(|p| who(&p.id));
        if !owned {
            return false;
        }
    }
    if !f.labels.is_empty() && !t.labels.iter().any(|l| f.labels.contains(l)) {
        return false;
    }
    if !f.priority.is_empty() && !f.priority.iter().any(|p| i64::from(*p) == t.priority) {
        return false;
    }
    if f.sprint.is_some() && f.sprint != t.work.sprint {
        return false;
    }
    if f.version.is_some() && f.version != t.work.version {
        return false;
    }
    // A task put off until a later version shows only in a view of that
    // version.
    if t.work.later && f.version.is_none() {
        return false;
    }
    if let Some(d) = f.due_within_days {
        if !t.due.is_some_and(|due| due <= now + i64::from(d) * DAY_MS) {
            return false;
        }
    }
    let title = t.title.to_lowercase();
    f.text
        .split_whitespace()
        .all(|w| title.contains(&w.to_lowercase()))
}

fn sort_tasks(rows: &mut [TaskRow], sort: &str) {
    // A task's priority is 0 none, 1 low, 2 high, 3 urgent: urgent first,
    // none last.
    let prio = |p: i64| if p == 0 { 9 } else { 4 - p };
    match sort {
        "priority" => rows.sort_by_key(|t| (prio(t.priority), t.work.number)),
        "due" => rows.sort_by_key(|t| (t.due.is_none(), t.due, t.work.number)),
        "updated" => rows.sort_by_key(|t| std::cmp::Reverse(t.updated_at)),
        "title" => rows.sort_by_key(|t| t.title.to_lowercase()),
        _ => rows.sort_by_key(|t| (t.work.number.is_none(), t.work.number)),
    }
}

fn group_keys(t: &TaskRow, by: &str) -> Vec<String> {
    match by {
        "status" => vec![t
            .work
            .status_name
            .clone()
            .unwrap_or_else(|| t.status.clone())],
        "owner" => vec![t
            .owner
            .as_ref()
            .map(|p| format!("@{}", p.handle))
            .unwrap_or_else(|| "no owner".into())],
        "priority" => vec![if t.priority == 0 {
            "no priority".into()
        } else {
            // P0 the most urgent, as trackers name them: 3 is P0, 1 is P2.
            format!("P{}", 3 - t.priority.clamp(1, 3))
        }],
        "label" if t.labels.is_empty() => vec!["no label".into()],
        "label" => t.labels.clone(),
        "sprint" => vec![t.work.sprint.clone().unwrap_or_else(|| "no sprint".into())],
        "version" => vec![t
            .work
            .version
            .clone()
            .unwrap_or_else(|| "no version".into())],
        _ => vec![],
    }
}

impl Store {
    /// A space's triage settings (`tasks.triage`), with who is on duty
    /// at `now`: `{space, on, rota, rota_days, rules, on_duty}`.
    pub fn triage_settings(&self, viewer: &str, space: &str, now: i64) -> Result<Value> {
        self.conn()
            .query_row(
                "SELECT 1 FROM members WHERE space = ?1 AND account = ?2",
                params![space, viewer],
                |_| Ok(()),
            )
            .optional()?
            .context("not found: no such space")?;
        let row: Option<(bool, String, i64, String)> = self
            .conn()
            .query_row(
                "SELECT on_, rota, rota_days, rules FROM triage_settings WHERE space = ?1",
                [space],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (on, rota, days, rules) = row.unwrap_or((false, "[]".into(), 7, "[]".into()));
        let rota: Vec<String> = serde_json::from_str(&rota).unwrap_or_default();
        let people: Vec<Person> = rota.iter().filter_map(|a| self.person(a).ok()).collect();
        let on_duty = if people.is_empty() {
            Value::Null
        } else {
            let turn = now.div_euclid(days.max(1) * DAY_MS) as usize % people.len();
            json!(people[turn])
        };
        Ok(
            json!({"space": space, "on": on, "rota": people, "rota_days": days,
            "rules": serde_json::from_str::<Value>(&rules).unwrap_or(json!([])), "on_duty": on_duty}),
        )
    }

    /// A space's sprint schedule (`sprints.schedule`) and subtask rules
    /// (`tasks.subtask_rules`), with the current and next sprints' times
    /// at `now`: `{space, schedule?: {on, length_days, cooldown_days,
    /// anchor, time_zone, ahead, current, windows: [{k, start, end}]},
    /// close_parent, close_subtasks}`.
    pub fn plan_settings(&self, viewer: &str, space: &str, now: i64) -> Result<Value> {
        self.conn()
            .query_row(
                "SELECT 1 FROM members WHERE space = ?1 AND account = ?2",
                params![space, viewer],
                |_| Ok(()),
            )
            .optional()?
            .context("not found: no such space")?;
        let sched: Option<(bool, u32, u32, String, String, u8)> = self
            .conn()
            .query_row(
                "SELECT on_, length_days, cooldown_days, anchor, time_zone, ahead FROM sprint_schedules WHERE space = ?1",
                [space],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let schedule = match sched {
            None => Value::Null,
            Some((on, len, cool, anchor, tz, ahead)) => {
                let k = blastfurnace_proto::sprint_at(&anchor, &tz, len, cool, now)?;
                let mut windows = vec![];
                for i in k.max(0)..=k + i64::from(ahead) {
                    let (s, e) = blastfurnace_proto::sprint_window(&anchor, &tz, len, cool, i)?;
                    windows.push(json!({"k": i, "start": s, "end": e}));
                }
                json!({"on": on, "length_days": len, "cooldown_days": cool, "anchor": anchor,
                    "time_zone": tz, "ahead": ahead, "current": k, "windows": windows})
            }
        };
        let (cp, cs): (bool, bool) = self
            .conn()
            .query_row(
                "SELECT close_parent, close_subtasks FROM task_rules WHERE space = ?1",
                [space],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        Ok(json!({"space": space, "schedule": schedule, "close_parent": cp, "close_subtasks": cs}))
    }

    fn view_rows(
        &self,
        viewer: &str,
        space: Option<&str>,
        view: Option<&str>,
    ) -> Result<Vec<ViewRow>> {
        let mut q = self.conn().prepare(
            "SELECT v.id, v.space, v.name, v.filter, v.group_by, v.sort, v.by, v.at,
                    EXISTS(SELECT 1 FROM task_view_follows f WHERE f.view = v.id AND f.account = ?1)
             FROM task_views v JOIN members m ON m.space = v.space AND m.account = ?1
             WHERE v.removed = 0 AND (?2 IS NULL OR v.space = ?2) AND (?3 IS NULL OR v.id = ?3)
             ORDER BY v.name COLLATE NOCASE, v.id",
        )?;
        type Row = (
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            i64,
            bool,
        );
        let rows: Vec<Row> = q
            .query_map(params![viewer, space, view], |r| {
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
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(
                |(view, space, name, filter, group_by, sort, by, at, followed)| {
                    Ok(ViewRow {
                        view,
                        space,
                        name,
                        filter: serde_json::from_str(&filter).unwrap_or_default(),
                        group_by,
                        sort,
                        by: self.person(&by)?,
                        updated_at: at,
                        followed,
                    })
                },
            )
            .collect()
    }

    /// The shared views of the spaces `viewer` is in (or of one space).
    pub fn views(&self, viewer: &str, space: Option<&str>) -> Result<Vec<ViewRow>> {
        self.view_rows(viewer, space, None)
    }

    /// A view's tasks as `viewer` sees them at `now`.
    pub fn view_tasks(&self, viewer: &str, view: &str, now: i64) -> Result<ViewTasks> {
        let v = self
            .view_rows(viewer, None, Some(view))?
            .pop()
            .context("not found: no such view")?;
        let q = TaskQuery {
            space: Some(v.space.clone()),
            owner: None,
            status: None,
            include_closed: true,
        };
        let mut tasks: Vec<TaskRow> = self
            .tasks(viewer, &q, None)?
            .into_iter()
            .filter(|t| !t.work.triage && view_matches(&v.filter, viewer, t, now))
            .collect();
        sort_tasks(&mut tasks, &v.sort);
        let mut groups: Vec<ViewGroup> = vec![];
        for t in &tasks {
            for k in group_keys(t, &v.group_by) {
                match groups.iter_mut().find(|g| g.key == k) {
                    Some(g) => g.tasks.push(t.id.clone()),
                    None => groups.push(ViewGroup {
                        key: k,
                        tasks: vec![t.id.clone()],
                    }),
                }
            }
        }
        Ok(ViewTasks {
            view: v,
            tasks,
            groups,
        })
    }

    /// What happened to a task, from its signed events, oldest first:
    /// `{task, entries: [{seq, at, by, kind: created|changed|link,
    /// changes?: [{field, from, to}], link?, other?, remove?}],
    /// time_in_status: {status: ms}}`, the last status counted up to `now`.
    pub fn task_history(&self, viewer: &str, task: &str, now: i64) -> Result<Value> {
        let space: String = self
            .conn()
            .query_row(
                "SELECT t.space FROM tasks t JOIN members m ON m.space = t.space AND m.account = ?2
                 WHERE t.id = ?1",
                params![task, viewer],
                |r| r.get(0),
            )
            .optional()?
            .context("not found: no such task")?;
        let mut q = self.conn().prepare(
            "SELECT seq, author, kind, json FROM events
             WHERE space = ?1 AND redacted = 0 AND kind IN ('task_set', 'task_link')
               AND (json_extract(json, '$.event.op.task') = ?2 OR json_extract(json, '$.event.op.other') = ?2)
             ORDER BY seq",
        )?;
        let rows: Vec<(i64, String, String, String)> = q
            .query_map(params![space, task], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        // Members every task_set carries whole, and those it keeps when absent.
        const WHOLE: [&str; 6] = ["title", "owner", "due", "status", "priority", "labels"];
        const KEPT: [&str; 5] = ["start", "estimate_minutes", "sprint", "parent", "version"];
        let default_of = |k: &str| match k {
            "status" => json!("todo"),
            "priority" => json!(0),
            "labels" => json!([]),
            _ => Value::Null,
        };
        let mut state: BTreeMap<String, Value> = BTreeMap::new();
        let mut entries = vec![];
        let mut statuses: Vec<(String, i64)> = vec![];
        let mut people: BTreeMap<String, Value> = BTreeMap::new();
        for (seq, author, kind, js) in rows {
            let v: Value = serde_json::from_str(&js).unwrap_or_default();
            let op = &v["event"]["op"];
            let at = v["event"]["ts"].as_i64().unwrap_or(0);
            if !people.contains_key(&author) {
                let p = self
                    .person(&author)
                    .map(|p| json!(p))
                    .unwrap_or(Value::Null);
                people.insert(author.clone(), p);
            }
            let by = people[&author].clone();
            let mut changes = vec![];
            if kind == "task_set" {
                let first = state.is_empty();
                for k in WHOLE {
                    let new = match op.get(k) {
                        Some(x) if !x.is_null() => x.clone(),
                        _ => default_of(k),
                    };
                    let old = state.get(k).cloned().unwrap_or(Value::Null);
                    if first || old != new {
                        if !first {
                            changes.push(json!({"field": k, "from": old, "to": new}));
                        }
                        state.insert(k.to_string(), new);
                    }
                }
                for k in KEPT {
                    if let Some(new) = op.get(k).filter(|x| !x.is_null()) {
                        let old = state.get(k).cloned().unwrap_or(Value::Null);
                        if old != *new {
                            if !first {
                                changes.push(json!({"field": k, "from": old, "to": new}));
                            }
                            state.insert(k.to_string(), new.clone());
                        }
                    }
                }
                if let Some(cleared) = op["clear"].as_array() {
                    for c in cleared.iter().filter_map(Value::as_str) {
                        if let Some(old) = state.remove(c).filter(|o| !o.is_null()) {
                            changes.push(json!({"field": c, "from": old, "to": Value::Null}));
                        }
                    }
                }
                let status = state["status"].as_str().unwrap_or("todo").to_string();
                if statuses.last().is_none_or(|(s, _)| *s != status) {
                    statuses.push((status, at));
                }
                if first {
                    entries.push(json!({"seq": seq, "at": at, "by": by, "kind": "created",
                        "title": state["title"], "status": state["status"]}));
                } else if !changes.is_empty() {
                    entries.push(json!({"seq": seq, "at": at, "by": by, "kind": "changed", "changes": changes}));
                }
            } else {
                let mine = op["task"] == task;
                let link = op["link"].as_str().unwrap_or("related");
                let remove = op["remove"].as_bool().unwrap_or(false);
                let other = if mine { &op["other"] } else { &op["task"] };
                let shown = if !mine && link == "duplicate" {
                    "duplicated_by"
                } else {
                    link
                };
                let mut e = json!({"seq": seq, "at": at, "by": by, "kind": "link",
                    "link": shown, "other": other, "remove": remove});
                // Marking it a duplicate closes it.
                let open = matches!(
                    state.get("status").and_then(Value::as_str),
                    Some("todo" | "doing")
                );
                if mine && link == "duplicate" && !remove && open {
                    let old = state["status"].clone();
                    e["changes"] = json!([{"field": "status", "from": old, "to": "cancelled"}]);
                    state.insert("status".into(), json!("cancelled"));
                    statuses.push(("cancelled".into(), at));
                }
                entries.push(e);
            }
        }
        let mut time: BTreeMap<String, i64> = BTreeMap::new();
        for (i, (s, since)) in statuses.iter().enumerate() {
            let until = statuses.get(i + 1).map(|x| x.1).unwrap_or(now);
            *time.entry(s.clone()).or_default() += (until - since).max(0);
        }
        Ok(json!({"task": task, "entries": entries, "time_in_status": time}))
    }
}

/// One change of a proofs switch (`anchoring.switches`).
#[derive(Debug, Clone)]
pub struct AnchoringSwitch {
    pub seq: i64,
    /// `None`: the space itself.
    pub section: Option<ProofSection>,
    /// `None`: follow the level above again.
    pub mode: Option<ProofMode>,
    pub note: String,
    pub by: String,
    pub at: i64,
    pub event: String,
}

impl Store {
    /// Every change of a space's proofs switches, oldest first; the last
    /// one of a section holds.
    pub fn anchoring_switches(&self, space: &str) -> Result<Vec<AnchoringSwitch>> {
        let mut st = self.conn().prepare_cached(
            "SELECT seq, section, mode, note, by, at, event FROM anchoring_switches WHERE space = ?1 ORDER BY seq",
        )?;
        let v = st
            .query_map([space], |r| {
                Ok(AnchoringSwitch {
                    seq: r.get(0)?,
                    section: match r.get::<_, String>(1)?.as_str() {
                        "counter" => Some(ProofSection::Counter),
                        "forecourt" => Some(ProofSection::Forecourt),
                        _ => None,
                    },
                    mode: ProofMode::parse(&r.get::<_, String>(2)?),
                    note: r.get(3)?,
                    by: r.get(4)?,
                    at: r.get(5)?,
                    event: r.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }
}
