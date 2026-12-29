// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management on tasks: sprints (`sprints`), custom fields and
//! statuses (`fields`), epics (`epics`), repeating tasks (`recurring`).
//! Applying the ops
//! (every replica runs the same rules) and the queries apps draw from.

use crate::{Person, Store};
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::projects::{FieldType, TaskWork, BUILTIN_STATUSES};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// A task's estimate (feature `workload`) in sums: none counts as 0.
const EST: &str = "coalesce(estimate_minutes, 0)";

/// Applies a `task_set`'s project members to a task already saved.
pub(crate) fn apply_task_work(
    c: &Connection,
    task: &str,
    space: &str,
    work: &TaskWork,
    clear: &[String],
    e2ee: bool,
) -> Result<()> {
    let cleared = |f: &str| clear.iter().any(|c| c == f);
    // Custom statuses: the task's status follows the status's category.
    if let Some(sid) = &work.status_id {
        let d: Option<(String, String)> = c
            .query_row(
                "SELECT space, category FROM status_defs WHERE id = ?1",
                [sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (ds, cat) = d.ok_or_else(|| anyhow!("no such status"))?;
        ensure!(ds == space, "the status is in another space");
        c.execute(
            "UPDATE tasks SET status_id = ?2, status = ?3 WHERE id = ?1",
            params![task, sid, cat],
        )?;
    } else if cleared("status_id") {
        c.execute("UPDATE tasks SET status_id = NULL WHERE id = ?1", [task])?;
    } else {
        // Kept only while it agrees with the status (an app that knows
        // only the built-in statuses moved the task).
        c.execute(
            "UPDATE tasks SET status_id = NULL WHERE id = ?1 AND status_id IS NOT NULL
               AND status IS NOT (SELECT category FROM status_defs WHERE id = tasks.status_id)",
            [task],
        )?;
    }
    if let Some(k) = work.kind {
        c.execute(
            "UPDATE tasks SET kind = ?2 WHERE id = ?1",
            params![task, k.name()],
        )?;
    }
    if let Some(p) = &work.parent {
        let ps: Option<String> = c
            .query_row("SELECT space FROM tasks WHERE id = ?1", [p], |r| r.get(0))
            .optional()?;
        let ps = ps.ok_or_else(|| anyhow!("invalid: no such parent task"))?;
        ensure!(ps == space, "invalid: the parent is in another space");
        // Walk up from the parent: reaching this task would make a loop.
        let loops: bool = c.query_row(
            "WITH RECURSIVE up(t, n) AS (
                 SELECT ?1, 0
                 UNION SELECT x.parent, up.n + 1 FROM tasks x JOIN up ON x.id = up.t
                 WHERE x.parent IS NOT NULL AND up.t != ?2 AND up.n < 1000
             )
             SELECT EXISTS(SELECT 1 FROM up WHERE t = ?2)",
            params![p, task],
            |r| r.get(0),
        )?;
        ensure!(!loops, "invalid: that parent would make a loop");
        c.execute(
            "UPDATE tasks SET parent = ?2 WHERE id = ?1",
            params![task, p],
        )?;
    } else if cleared("parent") {
        c.execute("UPDATE tasks SET parent = NULL WHERE id = ?1", [task])?;
    }
    if let Some(rp) = &work.repeat {
        c.execute(
            "UPDATE tasks SET repeat = ?2 WHERE id = ?1",
            params![task, serde_json::to_string(rp)?],
        )?;
    } else if cleared("repeat") {
        c.execute("UPDATE tasks SET repeat = NULL WHERE id = ?1", [task])?;
    }
    if let (Some(of), Some(n)) = (&work.repeat_of, work.occurrence) {
        c.execute(
            "UPDATE tasks SET repeat_of = ?2, occurrence = ?3 WHERE id = ?1",
            params![task, of, n],
        )?;
    }
    if let Some(values) = &work.fields {
        ensure!(
            values.is_empty() || !e2ee,
            "e2ee: custom fields aren't available in end-to-end encrypted spaces yet"
        );
        for (k, v) in values {
            let d: Option<(String, String, String)> = c
                .query_row(
                    "SELECT space, type, options FROM field_defs WHERE id = ?1",
                    [k],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (ds, ty, opts) = d.ok_or_else(|| anyhow!("invalid: no such field {k}"))?;
            ensure!(ds == space, "invalid: the field {k} is in another space");
            let ty: FieldType = serde_json::from_value(serde_json::Value::String(ty))?;
            let opts: Vec<String> = serde_json::from_str(&opts).unwrap_or_default();
            ty.check(v, &opts)?;
            if ty == FieldType::Person {
                let member: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM members WHERE space = ?1 AND account = ?2)",
                    params![space, v.as_str()],
                    |r| r.get(0),
                )?;
                ensure!(
                    member,
                    "invalid: a person field names a member of the space"
                );
            }
        }
        c.execute(
            "UPDATE tasks SET fields = ?2 WHERE id = ?1",
            params![task, serde_json::to_string(values)?],
        )?;
    }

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
    crate::versions::apply_task_version(
        c,
        task,
        space,
        work.version.as_deref(),
        cleared("version"),
    )?;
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
        let est = EST;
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

/// Applies a `field_def_set`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_field_def(
    c: &Connection,
    seq: i64,
    space: &str,
    ts: i64,
    field: &str,
    name: &str,
    ty: FieldType,
    options: &[String],
    archived: bool,
    removed: bool,
) -> Result<()> {
    let old: Option<(String, String)> = c
        .query_row(
            "SELECT space, type FROM field_defs WHERE id = ?1",
            [field],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((s, t)) = &old {
        ensure!(s == space, "the field belongs to another space");
        ensure!(
            t == ty.name() || removed,
            "invalid: a field's type can't change; make a new field"
        );
    }
    if removed {
        c.execute("DELETE FROM field_defs WHERE id = ?1", [field])?;
        c.execute(
            "UPDATE tasks SET fields = json_remove(fields, '$.\"' || ?2 || '\"')
             WHERE space = ?1 AND fields != '{}'",
            params![space, field],
        )?;
        return Ok(());
    }
    c.execute(
        "INSERT INTO field_defs(id, space, name, type, options, archived, created_at, updated_at, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, options = excluded.options,
           archived = excluded.archived, updated_at = excluded.updated_at, seq = excluded.seq",
        params![
            field,
            space,
            name,
            ty.name(),
            serde_json::to_string(options)?,
            archived,
            ts,
            seq
        ],
    )?;
    Ok(())
}

/// Applies a `status_def_set`; tasks in the status take its category.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_status_def(
    c: &Connection,
    seq: i64,
    space: &str,
    ts: i64,
    status: &str,
    name: &str,
    category: &str,
    color: &str,
    position: i64,
    archived: bool,
) -> Result<()> {
    let old: Option<String> = c
        .query_row(
            "SELECT space FROM status_defs WHERE id = ?1",
            [status],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(s) = &old {
        ensure!(s == space, "the status belongs to another space");
    }
    c.execute(
        "INSERT INTO status_defs(id, space, name, category, color, position, archived, updated_at, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, category = excluded.category,
           color = excluded.color, position = excluded.position, archived = excluded.archived,
           updated_at = excluded.updated_at, seq = excluded.seq",
        params![status, space, name, category, color, position, archived, ts, seq],
    )?;
    c.execute(
        "UPDATE tasks SET status = ?2 WHERE status_id = ?1 AND status != ?2",
        params![status, category],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldDefRow {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub options: Vec<String>,
    pub archived: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusDefRow {
    pub id: String,
    pub name: String,
    /// todo, doing, done or cancelled: what done-ness goes by.
    pub category: String,
    pub color: String,
    pub position: i64,
    pub archived: bool,
    /// One of the four built-in statuses (its id is its category).
    pub builtin: bool,
}

fn builtin_status(cat: &str) -> StatusDefRow {
    let (name, color) = match cat {
        "todo" => ("To do", "#8E8E93"),
        "doing" => ("In progress", "#0A84FF"),
        "done" => ("Done", "#30D158"),
        _ => ("Cancelled", "#636366"),
    };
    StatusDefRow {
        id: cat.into(),
        name: name.into(),
        category: cat.into(),
        color: color.into(),
        position: 0,
        archived: false,
        builtin: true,
    }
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
        let est = EST;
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

    /// A space's custom fields (archived ones only when asked).
    pub fn field_defs(
        &self,
        viewer: &str,
        space: &str,
        archived: bool,
    ) -> Result<Vec<FieldDefRow>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let rows = self
            .conn()
            .prepare(
                "SELECT id, name, type, options, archived, updated_at FROM field_defs
                 WHERE space = ?1 AND (?2 OR archived = 0) ORDER BY created_at, id",
            )?
            .query_map(params![space, archived], |r| {
                Ok(FieldDefRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    field_type: r.get(2)?,
                    options: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    archived: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A space's statuses: for each category (todo, doing, done,
    /// cancelled) its custom statuses by position, or the built-in one when
    /// it has none.
    pub fn status_defs(
        &self,
        viewer: &str,
        space: &str,
        archived: bool,
    ) -> Result<Vec<StatusDefRow>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let custom: Vec<StatusDefRow> = self
            .conn()
            .prepare(
                "SELECT id, name, category, color, position, archived FROM status_defs
                 WHERE space = ?1 AND (?2 OR archived = 0) ORDER BY position, name",
            )?
            .query_map(params![space, archived], |r| {
                Ok(StatusDefRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    category: r.get(2)?,
                    color: r.get(3)?,
                    position: r.get(4)?,
                    archived: r.get(5)?,
                    builtin: false,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for cat in BUILTIN_STATUSES {
            let mine: Vec<&StatusDefRow> = custom.iter().filter(|s| s.category == cat).collect();
            if mine.iter().all(|s| s.archived) {
                out.push(builtin_status(cat));
            }
            out.extend(mine.into_iter().cloned());
        }
        Ok(out)
    }

    /// The project half of a task, for its row.
    pub fn task_work(&self, task: &str) -> Result<TaskWorkRow> {
        type R = (
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
        );
        let (sprint, status_id, status_name, fields, kind, parent): R = self.conn().query_row(
            "SELECT t.sprint, t.status_id, d.name, t.fields, t.kind, t.parent FROM tasks t
             LEFT JOIN status_defs d ON d.id = t.status_id WHERE t.id = ?1",
            [task],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;
        let rollup = if kind == "epic" {
            Some(self.rollup(task)?)
        } else {
            None
        };
        let (repeat, repeat_of, occurrence): (Option<String>, Option<String>, u32) =
            self.conn().query_row(
                "SELECT repeat, repeat_of, occurrence FROM tasks WHERE id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        let (triage, triage_until): (bool, Option<i64>) = self.conn().query_row(
            "SELECT triage, triage_until FROM tasks WHERE id = ?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (version, version_name): (Option<String>, Option<String>) = self.conn().query_row(
            "SELECT t.version, v.name FROM tasks t LEFT JOIN project_versions v ON v.id = t.version WHERE t.id = ?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let place: Option<(String, i64)> = self
            .conn()
            .query_row(
                "SELECT list, position FROM task_places WHERE task = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (list, list_position) = place.map_or((None, 0), |(l, p)| (Some(l), p));
        Ok(TaskWorkRow {
            list,
            list_position,
            sprint,
            status_id,
            status_name,
            fields: serde_json::from_str(&fields).unwrap_or_default(),
            kind,
            parent,
            rollup,
            repeat: repeat.and_then(|r| serde_json::from_str(&r).ok()),
            repeat_of,
            occurrence,
            number: self.task_number(task)?.map(|(n, _)| n),
            key: self.task_number(task)?.map(|(_, k)| k),
            links: self.task_links(task)?,
            triage,
            triage_until,
            version,
            version_name,
            // `Store::tasks` works this out, a space at a time.
            later: false,
        })
    }

    /// A task's number and key (`WEB-12`), once it has one.
    pub fn task_number(&self, task: &str) -> Result<Option<(i64, String)>> {
        let row: Option<(Option<i64>, Option<String>, String)> = self
            .conn()
            .query_row(
                "SELECT t.number, s.task_prefix, s.name FROM tasks t JOIN spaces s ON s.id = t.space WHERE t.id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(n, prefix, name)| {
            let n = n?;
            let p = prefix.unwrap_or_else(|| blastfurnace_proto::default_task_prefix(&name));
            Some((n, format!("{p}-{n}")))
        }))
    }

    /// The tasks linked to one, each with how.
    pub fn task_links(&self, task: &str) -> Result<Vec<TaskLinkRow>> {
        let mut q = self.conn().prepare(
            "SELECT other, kind FROM task_links WHERE task = ?1
             UNION ALL
             SELECT task, CASE kind WHEN 'duplicate' THEN 'duplicated_by' ELSE kind END FROM task_links WHERE other = ?1",
        )?;
        let rows: Vec<(String, String)> = q
            .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = vec![];
        for (other, link) in rows {
            let (title, status): (String, String) = self.conn().query_row(
                "SELECT title, status FROM tasks WHERE id = ?1",
                [&other],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            out.push(TaskLinkRow {
                key: self.task_number(&other)?.map(|(_, k)| k),
                task: other,
                title,
                status,
                link,
            });
        }
        Ok(out)
    }

    /// The task a key such as `WEB-12` (or `web-12`, or `#12` within
    /// `space`) names, among the spaces `viewer` is in.
    pub fn task_by_key(
        &self,
        viewer: &str,
        key: &str,
        space: Option<&str>,
    ) -> Result<Option<String>> {
        let key = key.trim().trim_start_matches('#');
        let (prefix, n) = match key.rsplit_once('-') {
            Some((p, n)) => (Some(p.to_ascii_uppercase()), n),
            None => (None, key),
        };
        let Ok(n) = n.parse::<i64>() else {
            return Ok(None);
        };
        let mut q = self.conn().prepare(
            "SELECT t.id, s.task_prefix, s.name FROM tasks t JOIN spaces s ON s.id = t.space
             JOIN members m ON m.space = t.space AND m.account = ?1
             WHERE t.number = ?2 AND (?3 IS NULL OR t.space = ?3)",
        )?;
        let rows: Vec<(String, Option<String>, String)> = q
            .query_map(rusqlite::params![viewer, n, space], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let hits: Vec<String> = rows
            .into_iter()
            .filter(|(_, p, name)| match &prefix {
                None => true,
                Some(want) => {
                    *want
                        == p.clone()
                            .unwrap_or_else(|| blastfurnace_proto::default_task_prefix(name))
                }
            })
            .map(|(id, _, _)| id)
            .collect();
        // Without a prefix the number has to pick one task.
        Ok(if hits.len() == 1 {
            hits.into_iter().next()
        } else {
            None
        })
    }

    /// An epic's progress: every task under it (children, their children
    /// and so on), cancelled ones left out.
    pub fn rollup(&self, task: &str) -> Result<Rollup> {
        let c = self.conn();
        let est = EST;
        let (total, done, minutes, done_minutes): (i64, i64, i64, i64) = c.query_row(
            &format!(
                "WITH RECURSIVE down(t, n) AS (
                     SELECT id, 1 FROM tasks WHERE parent = ?1
                     UNION SELECT x.id, down.n + 1 FROM tasks x JOIN down ON x.parent = down.t
                     WHERE down.n < 1000
                 )
                 SELECT count(*), coalesce(sum(status = 'done'), 0), coalesce(sum({est}), 0),
                        coalesce(sum(CASE WHEN status = 'done' THEN {est} ELSE 0 END), 0)
                 FROM tasks WHERE id IN (SELECT t FROM down) AND status != 'cancelled'"
            ),
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        Ok(Rollup {
            total,
            done,
            estimate_minutes: minutes,
            done_minutes,
            progress: if total > 0 {
                (done * 100 / total) as u8
            } else {
                0
            },
        })
    }
}

/// The project members of a task row (flattened into it).
#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskWorkRow {
    /// The sprint it's planned in, if any (`sprints`).
    pub sprint: Option<String>,
    /// Its custom status, if any (`fields`); `status` is its category.
    pub status_id: Option<String>,
    pub status_name: Option<String>,
    /// Custom field values by field id (`fields`).
    pub fields: serde_json::Map<String, serde_json::Value>,
    /// `task` or `epic` (`epics`).
    pub kind: String,
    /// The task it belongs to (`epics`).
    pub parent: Option<String>,
    /// On epics: how the work under it is going.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup: Option<Rollup>,
    /// How it comes back once done (`recurring`).
    pub repeat: Option<blastfurnace_proto::projects::Repeat>,
    /// The series' first task, on an occurrence; and its number (0 on the
    /// first task, 1 on the next, …).
    pub repeat_of: Option<String>,
    pub occurrence: u32,
    /// Its number in the space, and with the space's prefix (`WEB-12`)
    /// (`tasks.numbers`).
    pub number: Option<i64>,
    pub key: Option<String>,
    /// Tasks linked to it: `related`, `duplicate` (this one repeats the
    /// other) or `duplicated_by`.
    pub links: Vec<TaskLinkRow>,
    /// Waiting in triage (feature `tasks.triage`), and snoozed until.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub triage: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub triage_until: Option<i64>,
    /// The version it's meant for, if it names one itself
    /// (`tasks.versions`).
    pub version: Option<String>,
    pub version_name: Option<String>,
    /// The task list it is in, and its place there (`tasks.lists`).
    pub list: Option<String>,
    pub list_position: i64,
    /// Put off: it, or what it's part of, waits for a later version.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub later: bool,
}

/// One task linked to another (`tasks.numbers`).
#[derive(Debug, Clone, Serialize)]
pub struct TaskLinkRow {
    pub task: String,
    pub key: Option<String>,
    pub title: String,
    pub status: String,
    pub link: String,
}

/// The work under an epic.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Rollup {
    pub total: i64,
    pub done: i64,
    pub estimate_minutes: i64,
    pub done_minutes: i64,
    /// Done over total, 0 to 100, rounded down.
    pub progress: u8,
}
