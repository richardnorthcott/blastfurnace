// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Versions (milestones) of a project (feature `tasks.versions`): what
//! tasks are meant for, and put off until.
//!
//! A version belongs to a space, or to one epic in it; those are its
//! *project*. The project's versions have an order
//! ([`blastfurnace_proto::projects::version_order`]). The first one not
//! released is **current**, and so is any other marked `started`; the rest
//! wait. A task still to do whose version waits is **later**: lists leave
//! it out until the version's turn comes. Nothing is written when that
//! happens: every replica works it out from the same rows.

use crate::{Person, Store};
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::projects::{version_order, VersionOrder};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A `version_set`, as the engine applies it.
pub(crate) struct VersionSet<'a> {
    pub version: &'a str,
    pub name: &'a str,
    pub note: &'a str,
    pub epic: Option<&'a str>,
    pub target: Option<i64>,
    pub started: bool,
    pub released: bool,
    pub move_open_to: Option<&'a str>,
    pub unset_open: bool,
    pub archived: bool,
    /// This store is the host, which holds everything it checks against.
    pub host: bool,
}

pub(crate) fn apply_version(
    c: &Connection,
    seq: i64,
    me: &str,
    space: &str,
    ts: i64,
    v: &VersionSet,
) -> Result<()> {
    let old: Option<(String, bool)> = c
        .query_row(
            "SELECT space, released FROM project_versions WHERE id = ?1",
            [v.version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((s, _)) = &old {
        ensure!(s == space, "the version belongs to another space");
    }
    if let Some(e) = v.epic {
        let row: Option<(String, String)> = c
            .query_row("SELECT space, kind FROM tasks WHERE id = ?1", [e], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        match row {
            Some((es, kind)) => {
                ensure!(es == space, "invalid: the epic is in another space");
                ensure!(
                    kind == "epic" || old.is_some(),
                    "invalid: a version belongs to the space or to an epic"
                );
            }
            // A partner linked from a later day may not hold the epic.
            None => ensure!(!v.host, "invalid: no such epic"),
        }
    }
    if let Some(to) = v.move_open_to {
        let row: Option<(String, bool, bool)> = c
            .query_row(
                "SELECT space, released, archived FROM project_versions WHERE id = ?1",
                [to],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (s, released, archived) = row.ok_or_else(|| anyhow!("no such version to move to"))?;
        ensure!(s == space, "the version to move to is in another space");
        ensure!(
            !released && !archived,
            "the version to move to is released or archived"
        );
    }
    c.execute(
        "INSERT INTO project_versions(id, space, epic, name, note, target, started, released, archived,
                                      created_by, created_at, updated_at, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET epic = excluded.epic, name = excluded.name, note = excluded.note,
           target = excluded.target, started = excluded.started, released = excluded.released,
           archived = excluded.archived, updated_at = excluded.updated_at, seq = excluded.seq",
        params![
            v.version, space, v.epic, v.name, v.note, v.target, v.started, v.released, v.archived, me,
            ts, seq
        ],
    )?;
    let was_released = old.is_some_and(|o| o.1);
    if v.released && !was_released {
        let mut moved = 0;
        if v.unset_open || v.move_open_to.is_some() {
            moved = c.execute(
                "UPDATE tasks SET version = ?2 WHERE version = ?1 AND status IN ('todo', 'doing')",
                params![v.version, v.move_open_to],
            )?;
        }
        c.execute(
            "UPDATE project_versions SET released_at = ?2, moved_on = ?3 WHERE id = ?1",
            params![v.version, ts, moved as i64],
        )?;
    } else if !v.released && was_released {
        c.execute(
            "UPDATE project_versions SET released_at = NULL, moved_on = 0 WHERE id = ?1",
            [v.version],
        )?;
    }
    Ok(())
}

/// Applies the `version` of a `task_set`.
pub(crate) fn apply_task_version(
    c: &Connection,
    task: &str,
    space: &str,
    version: Option<&str>,
    cleared: bool,
) -> Result<()> {
    if let Some(v) = version {
        let row: Option<(String, bool)> = c
            .query_row(
                "SELECT space, archived FROM project_versions WHERE id = ?1",
                [v],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (vs, archived) = row.ok_or_else(|| anyhow!("no such version"))?;
        ensure!(vs == space, "the version is in another space");
        // An app that sends a task back as it was may still name it.
        let same: bool = c.query_row(
            "SELECT version IS ?2 FROM tasks WHERE id = ?1",
            [task, v],
            |r| r.get(0),
        )?;
        ensure!(!archived || same, "the version is archived");
        c.execute(
            "UPDATE tasks SET version = ?2 WHERE id = ?1",
            params![task, v],
        )?;
    } else if cleared {
        c.execute("UPDATE tasks SET version = NULL WHERE id = ?1", [task])?;
    }
    Ok(())
}

/// The tasks of one version, those that only inherit it counted in;
/// cancelled ones left out.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct VersionTasks {
    pub total: i64,
    pub done: i64,
    /// Under way.
    pub doing: i64,
    pub open: i64,
    pub estimate_minutes: i64,
    pub done_minutes: i64,
}

/// A version as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct VersionRow {
    pub id: String,
    pub space: String,
    /// The epic it's a version of; null for the whole space.
    pub epic: Option<String>,
    pub name: String,
    pub note: String,
    pub target: Option<i64>,
    /// `waiting` (tasks are put off until it), `current` or `released`.
    pub state: &'static str,
    /// Marked as being worked on ahead of its turn.
    pub started: bool,
    pub released_at: Option<i64>,
    /// Not released, and past its target.
    pub late: bool,
    pub archived: bool,
    /// Done over total, 0 to 100, rounded down.
    pub progress: u8,
    pub tasks: VersionTasks,
    /// Open tasks its release handed on to another version, or to none.
    pub moved_on: i64,
    /// The goals it's linked to.
    pub goals: Vec<String>,
    pub created_by: Person,
    pub updated_at: i64,
}

/// One version, for working out the order.
struct Slot {
    id: String,
    epic: Option<String>,
    order: VersionOrder,
    started: bool,
    released: bool,
    archived: bool,
}

/// A task, for working out its version.
struct Placed {
    parent: Option<String>,
    version: Option<String>,
    status: String,
    /// In a sprint that isn't closed.
    in_sprint: bool,
    estimate: i64,
}

impl Placed {
    fn open(&self) -> bool {
        self.status == "todo" || self.status == "doing"
    }
}

/// The version each task of a space is for: its own, else its parent's,
/// and so on up. Tasks with none are left out.
fn effective(tasks: &HashMap<String, Placed>) -> HashMap<&str, &str> {
    let mut out: HashMap<&str, &str> = HashMap::new();
    for id in tasks.keys() {
        let mut at = Some(id.as_str());
        // Parents make no loops; the bound is only for safety.
        for _ in 0..1000 {
            let Some(p) = at.and_then(|a| tasks.get(a)) else {
                break;
            };
            if let Some(v) = &p.version {
                out.insert(id, v);
                break;
            }
            at = p.parent.as_deref();
        }
    }
    out
}

impl Store {
    fn version_slots(&self, space: &str) -> Result<Vec<Slot>> {
        let mut q = self.conn().prepare_cached(
            "SELECT id, epic, name, target, started, released, archived FROM project_versions WHERE space = ?1",
        )?;
        let mut out: Vec<Slot> = q
            .query_map([space], |r| {
                let id: String = r.get(0)?;
                let name: String = r.get(2)?;
                Ok(Slot {
                    order: version_order(&name, r.get(3)?, &id),
                    id,
                    epic: r.get(1)?,
                    started: r.get(4)?,
                    released: r.get(5)?,
                    archived: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by(|a, b| (&a.epic, &a.order).cmp(&(&b.epic, &b.order)));
        Ok(out)
    }

    /// The versions of a space whose turn hasn't come.
    fn waiting(slots: &[Slot]) -> HashSet<&str> {
        let mut seen: HashSet<Option<&str>> = HashSet::new();
        slots
            .iter()
            .filter(|s| !s.released && !s.archived)
            // The first of its project is current; `insert` says if this is.
            .filter(|s| !seen.insert(s.epic.as_deref()) && !s.started)
            .map(|s| s.id.as_str())
            .collect()
    }

    fn placed_tasks(&self, space: &str) -> Result<HashMap<String, Placed>> {
        let mut q = self.conn().prepare_cached(
            "SELECT t.id, t.parent, t.version, t.status, s.id IS NOT NULL, coalesce(t.estimate_minutes, 0)
             FROM tasks t LEFT JOIN sprints s ON s.id = t.sprint AND s.closed = 0 AND s.archived = 0
             WHERE t.space = ?1",
        )?;
        let rows = q
            .query_map([space], |r| {
                Ok((
                    r.get(0)?,
                    Placed {
                        parent: r.get(1)?,
                        version: r.get(2)?,
                        status: r.get(3)?,
                        in_sprint: r.get(4)?,
                        estimate: r.get(5)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// The tasks of a space put off until a later version: still to do, in
    /// no running or planned sprint, and meant (they, or what they're part
    /// of) for a version whose turn hasn't come.
    pub fn later_tasks(&self, space: &str) -> Result<HashSet<String>> {
        let slots = self.version_slots(space)?;
        let waiting = Self::waiting(&slots);
        if waiting.is_empty() {
            return Ok(HashSet::new());
        }
        let tasks = self.placed_tasks(space)?;
        Ok(effective(&tasks)
            .into_iter()
            .filter(|(t, v)| {
                let p = &tasks[*t];
                p.status == "todo" && !p.in_sprint && waiting.contains(v)
            })
            .map(|(t, _)| t.to_string())
            .collect())
    }

    /// Whether a version's turn hasn't come.
    pub fn version_waits(&self, space: &str, version: &str) -> Result<bool> {
        Ok(Self::waiting(&self.version_slots(space)?).contains(version))
    }

    /// The tasks meant for a version, those that inherit it too, with
    /// whether each is done; cancelled ones left out.
    pub(crate) fn version_members(
        &self,
        space: &str,
        version: &str,
    ) -> Result<BTreeMap<String, bool>> {
        let tasks = self.placed_tasks(space)?;
        Ok(effective(&tasks)
            .into_iter()
            .filter(|(t, v)| *v == version && tasks[*t].status != "cancelled")
            .map(|(t, _)| (t.to_string(), tasks[t].status == "done"))
            .collect())
    }

    /// A space's versions in order: the space's own first, then each
    /// epic's (archived ones only when asked).
    pub fn project_versions(
        &self,
        viewer: &str,
        space: &str,
        archived: bool,
        now: i64,
    ) -> Result<Vec<VersionRow>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let slots = self.version_slots(space)?;
        if slots.is_empty() {
            return Ok(vec![]);
        }
        let waiting = Self::waiting(&slots);
        let tasks = self.placed_tasks(space)?;
        let mut counts: HashMap<&str, VersionTasks> = HashMap::new();
        for (t, v) in effective(&tasks) {
            let p = &tasks[t];
            if p.status == "cancelled" {
                continue;
            }
            let n = counts.entry(v).or_default();
            n.total += 1;
            n.estimate_minutes += p.estimate;
            n.open += i64::from(p.open());
            n.doing += i64::from(p.status == "doing");
            if p.status == "done" {
                n.done += 1;
                n.done_minutes += p.estimate;
            }
        }
        let mut goals = self.conn().prepare_cached(
            "SELECT goal FROM goal_links WHERE target = ?1 AND kind = 'version' ORDER BY goal",
        )?;
        let mut row = self.conn().prepare_cached(
            "SELECT name, note, target, released_at, moved_on, created_by, updated_at
             FROM project_versions WHERE id = ?1",
        )?;
        type R = (String, String, Option<i64>, Option<i64>, i64, String, i64);
        let mut out = vec![];
        for s in slots.iter().filter(|s| archived || !s.archived) {
            let (name, note, target, released_at, moved_on, by, updated_at): R =
                row.query_row([&s.id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?;
            let n = counts.get(s.id.as_str()).cloned().unwrap_or_default();
            out.push(VersionRow {
                id: s.id.clone(),
                space: space.to_string(),
                epic: s.epic.clone(),
                name,
                note,
                target,
                state: if s.released {
                    "released"
                } else if waiting.contains(s.id.as_str()) {
                    "waiting"
                } else {
                    "current"
                },
                started: s.started,
                released_at,
                late: !s.released && !s.archived && target.is_some_and(|t| t < now),
                archived: s.archived,
                progress: if n.total > 0 {
                    (n.done * 100 / n.total) as u8
                } else {
                    0
                },
                tasks: n,
                moved_on,
                goals: goals
                    .query_map([&s.id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?,
                created_by: self.person(&by)?,
                updated_at,
            });
        }
        Ok(out)
    }

    /// The version after this one in its project that isn't released.
    pub fn next_version(&self, space: &str, version: &str) -> Result<Option<String>> {
        let slots = self.version_slots(space)?;
        let Some(at) = slots.iter().position(|s| s.id == version) else {
            return Ok(None);
        };
        Ok(slots[at + 1..]
            .iter()
            .take_while(|s| s.epic == slots[at].epic)
            .find(|s| !s.released && !s.archived)
            .map(|s| s.id.clone()))
    }
}
