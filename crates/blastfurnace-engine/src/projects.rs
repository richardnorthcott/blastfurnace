// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management on tasks: sprints (`sprints`). Applying the ops
//! (every replica runs the same rules) and the queries apps draw from.

use crate::{Person, Store};
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::projects::TaskWork;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// The SQL for a task's estimate in minutes: the `estimate_minutes`
/// column when this database has it (feature `workload`), else 0.
pub(crate) fn estimate_sql(c: &Connection) -> Result<&'static str> {
    let has: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'estimate_minutes')",
        [],
        |r| r.get(0),
    )?;
    Ok(if has {
        "coalesce(estimate_minutes, 0)"
    } else {
        "0"
    })
}

/// Applies a `task_set`'s project members to a task already saved.
pub(crate) fn apply_task_work(
    c: &Connection,
    task: &str,
    space: &str,
    work: &TaskWork,
    clear: &[String],
) -> Result<()> {
    let cleared = |f: &str| clear.iter().any(|c| c == f);
    if let Some(sp) = &work.sprint {
        let ss: Option<(String, bool)> = c
            .query_row(
                "SELECT space, archived FROM sprints WHERE id = ?1",
                [sp],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (ss, archived) = ss.ok_or_else(|| anyhow!("no such sprint"))?;
        ensure!(ss == space, "the sprint is in another space");
        ensure!(!archived, "the sprint is archived");
        c.execute(
            "UPDATE tasks SET sprint = ?2 WHERE id = ?1",
            params![task, sp],
        )?;
    } else if cleared("sprint") {
        c.execute("UPDATE tasks SET sprint = NULL WHERE id = ?1", [task])?;
    }
    Ok(())
}

/// Applies a `sprint_set`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_sprint(
    c: &Connection,
    seq: i64,
    me: &str,
    space: &str,
    ts: i64,
    sprint: &str,
    name: &str,
    start: i64,
    end: i64,
    goal: &str,
    closed: bool,
    move_open_to: Option<&str>,
    archived: bool,
) -> Result<()> {
    let old: Option<(String, bool)> = c
        .query_row(
            "SELECT space, closed FROM sprints WHERE id = ?1",
            [sprint],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((s, _)) = &old {
        ensure!(s == space, "the sprint belongs to another space");
    }
    let was_closed = old.as_ref().is_some_and(|o| o.1);
    if let Some(to) = move_open_to {
        let ts: Option<(String, bool, bool)> = c
            .query_row(
                "SELECT space, closed, archived FROM sprints WHERE id = ?1",
                [to],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (ts, to_closed, to_archived) =
            ts.ok_or_else(|| anyhow!("no such sprint to move to"))?;
        ensure!(ts == space, "the sprint to move to is in another space");
        ensure!(
            !to_closed && !to_archived,
            "the sprint to move to is closed"
        );
    }
    c.execute(
        "INSERT INTO sprints(id, space, name, start, end_at, goal, closed, archived, created_by, created_at, updated_at, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, start = excluded.start, end_at = excluded.end_at,
           goal = excluded.goal, closed = excluded.closed, archived = excluded.archived,
           updated_at = excluded.updated_at, seq = excluded.seq",
        params![sprint, space, name, start, end, goal, closed, archived, me, ts, seq],
    )?;
    if closed && !was_closed {
        // What's still open goes on: to the next sprint, or the backlog.
        let est = estimate_sql(c)?;
        let (n, mins): (i64, i64) = c.query_row(
            &format!(
                "SELECT count(*), coalesce(sum({est}), 0) FROM tasks
                 WHERE sprint = ?1 AND status IN ('todo', 'doing')"
            ),
            [sprint],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        c.execute(
            "UPDATE tasks SET sprint = ?2 WHERE sprint = ?1 AND status IN ('todo', 'doing')",
            params![sprint, move_open_to],
        )?;
        c.execute(
            "UPDATE sprints SET closed_at = ?2, carried = ?3, carried_minutes = ?4 WHERE id = ?1",
            params![sprint, ts, n, mins],
        )?;
    } else if !closed && was_closed {
        c.execute(
            "UPDATE sprints SET closed_at = NULL, carried = 0, carried_minutes = 0 WHERE id = ?1",
            [sprint],
        )?;
    }
    Ok(())
}

/// What a sprint got through: tasks planned (cancelled ones left out,
/// those a close handed on counted in) and done, and their estimates.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Velocity {
    pub planned: i64,
    pub done: i64,
    pub planned_minutes: i64,
    pub done_minutes: i64,
    /// Open tasks the close handed on to the next sprint or the backlog.
    pub carried: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SprintRow {
    pub id: String,
    pub space: String,
    pub name: String,
    pub start: i64,
    pub end: i64,
    pub goal: String,
    /// planned (not started yet), active or closed.
    pub state: String,
    pub closed_at: Option<i64>,
    pub archived: bool,
    pub velocity: Velocity,
    pub created_by: Person,
    pub updated_at: i64,
}

impl Store {
    /// A space's sprints, earliest first (archived ones only when asked).
    pub fn sprints(
        &self,
        viewer: &str,
        space: &str,
        archived: bool,
        now: i64,
    ) -> Result<Vec<SprintRow>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let c = self.conn();
        let est = estimate_sql(c)?;
        type R = (
            String,
            String,
            i64,
            i64,
            String,
            bool,
            Option<i64>,
            i64,
            i64,
            bool,
            String,
            i64,
        );
        let rows: Vec<R> = c
            .prepare(
                "SELECT id, name, start, end_at, goal, closed, closed_at, carried, carried_minutes, archived,
                        created_by, updated_at
                 FROM sprints WHERE space = ?1 AND (?2 OR archived = 0) ORDER BY start, created_at",
            )?
            .query_map(params![space, archived], |r| {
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
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for (id, name, start, end, goal, closed, closed_at, carried, carried_min, arch, by, upd) in
            rows
        {
            let (n, d, nm, dm): (i64, i64, i64, i64) = c.query_row(
                &format!(
                    "SELECT count(*), coalesce(sum(status = 'done'), 0), coalesce(sum({est}), 0),
                            coalesce(sum(CASE WHEN status = 'done' THEN {est} ELSE 0 END), 0)
                     FROM tasks WHERE sprint = ?1 AND status != 'cancelled'"
                ),
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let state = if closed {
                "closed"
            } else if now < start {
                "planned"
            } else {
                "active"
            };
            out.push(SprintRow {
                velocity: Velocity {
                    planned: n + carried,
                    done: d,
                    planned_minutes: nm + carried_min,
                    done_minutes: dm,
                    carried,
                },
                space: space.to_string(),
                id,
                name,
                start,
                end,
                goal,
                state: state.into(),
                closed_at,
                archived: arch,
                created_by: self.person(&by)?,
                updated_at: upd,
            });
        }
        Ok(out)
    }

    /// The project half of a task, for its row.
    pub fn task_work(&self, task: &str) -> Result<TaskWorkRow> {
        let sprint: Option<String> =
            self.conn()
                .query_row("SELECT sprint FROM tasks WHERE id = ?1", [task], |r| {
                    r.get(0)
                })?;
        Ok(TaskWorkRow { sprint })
    }
}

/// The project members of a task row (flattened into it).
#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskWorkRow {
    /// The sprint it's planned in, if any (`sprints`).
    pub sprint: Option<String>,
}
