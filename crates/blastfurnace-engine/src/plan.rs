// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Plans: when tasks start and what they wait for, the goals a space works
//! toward, and the roll-up of a project that portfolios show. This is the
//! data an app draws a Gantt chart or a portfolio from; the drawing is the
//! app's.

use crate::{Person, Store};
use anyhow::{ensure, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeMap;

const DAY: i64 = 86_400_000;

/// A task another one waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DepRow {
    pub task: String,
    pub lag_days: i64,
}

/// The scheduling half of a task.
#[derive(Debug, Clone, Default)]
pub struct TaskPlan {
    pub start: Option<i64>,
    pub milestone: bool,
    pub depends_on: Vec<DepRow>,
    pub goals: Vec<String>,
    /// How long the work should take (feature `workload`).
    pub estimate_minutes: Option<i64>,
}

/// One bar (or diamond) of a Gantt chart.
#[derive(Debug, Clone, Serialize)]
pub struct GanttTask {
    pub id: String,
    pub title: String,
    pub post: String,
    pub post_title: String,
    pub start: Option<i64>,
    pub due: Option<i64>,
    pub milestone: bool,
    pub depends_on: Vec<DepRow>,
    pub owner: Option<Person>,
    pub status: String,
    pub priority: i64,
    pub labels: Vec<String>,
    pub goals: Vec<String>,
    /// Open and past its due date, unless it's put off.
    pub late: bool,
    /// Open and waiting for a task that isn't done.
    pub waiting: bool,
    /// The version it's meant for (`tasks.versions`).
    pub version: Option<String>,
    /// Put off until that version's turn.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub later: bool,
}

/// What a Gantt chart of one space needs.
#[derive(Debug, Clone, Serialize)]
pub struct Gantt {
    pub space: String,
    pub space_name: String,
    pub now: i64,
    /// Every task but cancelled ones, earliest first; unscheduled ones last.
    pub tasks: Vec<GanttTask>,
    /// The space's goals that aren't archived, with their target dates.
    pub goals: Vec<GoalRow>,
    /// The space's versions, in order, with their targets.
    pub versions: Vec<crate::VersionRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GoalLinkRow {
    pub target: String,
    /// task, post or version
    pub kind: String,
    pub title: String,
    /// A task's status, a post's state, or a version's `released` or `open`.
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GoalRow {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub title: String,
    pub description: String,
    pub target: Option<i64>,
    pub owner: Option<Person>,
    /// on_track, at_risk, off_track or done
    pub status: String,
    /// 0 to 100: set by hand, or done tasks over all linked tasks
    /// (cancelled ones left out; a linked post or version brings its tasks).
    pub progress: u8,
    /// Whether progress was set by hand.
    pub progress_set: bool,
    pub tasks_total: i64,
    pub tasks_done: i64,
    pub archived: bool,
    pub links: Vec<GoalLinkRow>,
    pub created_by: Person,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MilestoneRow {
    pub task: String,
    pub title: String,
    pub due: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GoalCounts {
    pub on_track: i64,
    pub at_risk: i64,
    pub off_track: i64,
    pub done: i64,
}

/// One project in a portfolio.
#[derive(Debug, Clone, Serialize)]
pub struct SpaceRollup {
    pub space: String,
    pub name: String,
    pub project: bool,
    pub archived: bool,
    /// Tasks to do or under way.
    pub open: i64,
    pub done: i64,
    /// Open tasks past their due date.
    pub overdue: i64,
    /// Open milestones due in the next 30 days, soonest first (up to 5).
    pub milestones: Vec<MilestoneRow>,
    pub goals: GoalCounts,
    /// hot, warm, cooling or cold, from the time since the last activity.
    pub heat: &'static str,
    pub last_activity: Option<i64>,
    /// Events in the last seven days.
    pub events_week: i64,
    /// on_track, at_risk or off_track.
    pub risk: &'static str,
    /// Why, in words, worst first.
    pub reasons: Vec<String>,
}

/// hot, warm, cooling or cold (the Bellows' scale).
fn heat_of(last: Option<i64>, now: i64) -> &'static str {
    match last.map(|l| now - l) {
        Some(d) if d < DAY => "hot",
        Some(d) if d < 3 * DAY => "warm",
        Some(d) if d < 7 * DAY => "cooling",
        _ => "cold",
    }
}

impl Store {
    /// A task's start, milestone flag, dependencies and goals.
    pub fn task_plan(&self, task: &str) -> Result<TaskPlan> {
        let Some((start, milestone, post, estimate_minutes)) = self
            .conn
            .query_row(
                "SELECT start, milestone, post, estimate_minutes FROM tasks WHERE id = ?1",
                [task],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(TaskPlan::default());
        };
        let mut q = self.conn.prepare_cached(
            "SELECT depends_on, lag_days FROM task_deps WHERE task = ?1 ORDER BY depends_on",
        )?;
        let depends_on = q
            .query_map([task], |r| {
                Ok(DepRow {
                    task: r.get(0)?,
                    lag_days: r.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut q = self.conn.prepare_cached(
            "SELECT DISTINCT goal FROM goal_links
             WHERE target IN (?1, ?2, (SELECT version FROM tasks WHERE id = ?1)) ORDER BY goal",
        )?;
        let goals = q
            .query_map(params![task, post], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(TaskPlan {
            start,
            milestone,
            depends_on,
            goals,
            estimate_minutes,
        })
    }

    /// Done and total tasks counting toward a goal.
    fn goal_tasks(&self, goal: &str) -> Result<(i64, i64)> {
        // Each task counts once, however many links bring it.
        let mut all: BTreeMap<String, bool> = {
            let mut q = self.conn.prepare_cached(
                "SELECT id, status = 'done' FROM tasks
                 WHERE status != 'cancelled'
                   AND (id IN (SELECT target FROM goal_links WHERE goal = ?1 AND kind = 'task')
                        OR post IN (SELECT target FROM goal_links WHERE goal = ?1 AND kind = 'post'))",
            )?;
            let rows = q
                .query_map([goal], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            rows
        };
        let versions: Vec<(String, String)> = {
            let mut q = self.conn.prepare_cached(
                "SELECT v.space, v.id FROM goal_links l JOIN project_versions v ON v.id = l.target
                 WHERE l.goal = ?1 AND l.kind = 'version'",
            )?;
            let rows = q
                .query_map([goal], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            rows
        };
        for (space, v) in versions {
            all.extend(self.version_members(&space, &v)?);
        }
        let done = all.values().filter(|d| **d).count();
        Ok((all.len() as i64, done as i64))
    }

    /// Goals the viewer can see: in one space, or one goal, or all of them.
    pub fn goals(
        &self,
        viewer: &str,
        space: Option<&str>,
        goal: Option<&str>,
        include_archived: bool,
    ) -> Result<Vec<GoalRow>> {
        type R = (
            String,
            String,
            String,
            String,
            String,
            Option<i64>,
            Option<String>,
            String,
            Option<i64>,
            bool,
            String,
            i64,
        );
        let rows: Vec<R> = {
            let mut q = self.conn.prepare(
                "SELECT g.id, g.space, s.name, g.title, g.description, g.target, g.owner, g.status,
                        g.progress, g.archived, g.created_by, g.updated_at
                 FROM goals g JOIN spaces s ON s.id = g.space
                 JOIN members m ON m.space = g.space AND m.account = ?1
                 WHERE (?2 IS NULL OR g.space = ?2) AND (?3 IS NULL OR g.id = ?3)
                   AND (?4 = 1 OR ?3 IS NOT NULL OR g.archived = 0)
                 ORDER BY g.archived, g.target IS NULL, g.target, g.title",
            )?;
            let rows = q
                .query_map(params![viewer, space, goal, include_archived], |r| {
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
            rows
        };
        let mut out = Vec::with_capacity(rows.len());
        for (
            id,
            space,
            space_name,
            title,
            description,
            target,
            owner,
            status,
            progress,
            archived,
            by,
            updated_at,
        ) in rows
        {
            let (total, done) = self.goal_tasks(&id)?;
            let computed = if total > 0 {
                (done * 100 / total) as u8
            } else if status == "done" {
                100
            } else {
                0
            };
            let links = {
                let mut q = self.conn.prepare_cached(
                    "SELECT l.target, l.kind, coalesce(t.title, p.title, v.name, ''),
                            coalesce(t.status, p.state, CASE v.released WHEN 1 THEN 'released' WHEN 0 THEN 'open' END, '')
                     FROM goal_links l
                     LEFT JOIN tasks t ON l.kind = 'task' AND t.id = l.target
                     LEFT JOIN posts p ON l.kind = 'post' AND p.id = l.target
                     LEFT JOIN project_versions v ON l.kind = 'version' AND v.id = l.target
                     WHERE l.goal = ?1 AND (p.id IS NULL OR p.deleted = 0)
                     ORDER BY l.seq",
                )?;
                let links = q
                    .query_map([&id], |r| {
                        Ok(GoalLinkRow {
                            target: r.get(0)?,
                            kind: r.get(1)?,
                            title: r.get(2)?,
                            status: r.get(3)?,
                        })
                    })?
                    .collect::<Result<_, _>>()?;
                links
            };
            out.push(GoalRow {
                progress: progress.map_or(computed, |p| p.clamp(0, 100) as u8),
                progress_set: progress.is_some(),
                tasks_total: total,
                tasks_done: done,
                owner: owner.map(|o| self.person(&o)).transpose()?,
                created_by: self.person(&by)?,
                id,
                space,
                space_name,
                title,
                description,
                target,
                status,
                archived,
                links,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Everything a Gantt chart of a space needs.
    pub fn gantt(&self, viewer: &str, space: &str, now: i64) -> Result<Gantt> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let space_name: String =
            self.conn
                .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
                    r.get(0)
                })?;
        type R = (
            String,
            String,
            String,
            String,
            Option<i64>,
            Option<String>,
            String,
            i64,
            String,
        );
        let rows: Vec<R> = {
            let mut q = self.conn.prepare(
                "SELECT t.id, t.title, t.post, p.title, t.due, t.owner, t.status, t.priority, t.labels
                 FROM tasks t JOIN posts p ON p.id = t.post
                 WHERE t.space = ?1 AND t.status != 'cancelled'
                 ORDER BY coalesce(t.start, t.due) IS NULL, coalesce(t.start, t.due), t.due, t.title",
            )?;
            let rows = q
                .query_map([space], |r| {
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
                .collect::<Result<_, _>>()?;
            rows
        };
        let put_off = self.later_tasks(space)?;
        let mut tasks = Vec::with_capacity(rows.len());
        for (id, title, post, post_title, due, owner, status, priority, labels) in rows {
            let plan = self.task_plan(&id)?;
            let open = status == "todo" || status == "doing";
            let mut waiting = false;
            for d in &plan.depends_on {
                let st: Option<String> = self
                    .conn
                    .query_row("SELECT status FROM tasks WHERE id = ?1", [&d.task], |r| {
                        r.get(0)
                    })
                    .optional()?;
                waiting |= !matches!(st.as_deref(), Some("done") | Some("cancelled"));
            }
            let later = put_off.contains(&id);
            let version =
                self.conn
                    .query_row("SELECT version FROM tasks WHERE id = ?1", [&id], |r| {
                        r.get(0)
                    })?;
            tasks.push(GanttTask {
                version,
                later,
                late: open && !later && due.is_some_and(|d| d < now),
                waiting: open && waiting,
                owner: owner.map(|o| self.person(&o)).transpose()?,
                labels: serde_json::from_str(&labels).unwrap_or_default(),
                start: plan.start,
                milestone: plan.milestone,
                depends_on: plan.depends_on,
                goals: plan.goals,
                id,
                title,
                post,
                post_title,
                due,
                status,
                priority,
            });
        }
        Ok(Gantt {
            space: space.to_string(),
            space_name,
            now,
            tasks,
            goals: self.goals(viewer, Some(space), None, false)?,
            versions: self.project_versions(viewer, space, false, now)?,
        })
    }

    /// A project at a glance, for a portfolio. None if the viewer isn't in
    /// the space.
    pub fn space_rollup(&self, viewer: &str, space: &str, now: i64) -> Result<Option<SpaceRollup>> {
        if self.role(space, viewer)?.is_none() {
            return Ok(None);
        }
        let (name, project, archived): (String, bool, bool) = self.conn.query_row(
            "SELECT name, project, archived FROM spaces WHERE id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        // Tasks put off until a later version aren't late (`tasks.versions`).
        let put_off = serde_json::to_string(&self.later_tasks(space)?)?;
        let (open, done, overdue, late_milestones): (i64, i64, i64, i64) = self.conn.query_row(
            "SELECT coalesce(sum(status IN ('todo', 'doing')), 0),
                    coalesce(sum(status = 'done'), 0),
                    coalesce(sum(status IN ('todo', 'doing') AND due < ?2
                                 AND id NOT IN (SELECT value FROM json_each(?3))), 0),
                    coalesce(sum(status IN ('todo', 'doing') AND due < ?2 AND milestone = 1
                                 AND id NOT IN (SELECT value FROM json_each(?3))), 0)
             FROM tasks WHERE space = ?1",
            params![space, now, put_off],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let milestones = {
            let mut q = self.conn.prepare_cached(
                "SELECT id, title, due FROM tasks
                 WHERE space = ?1 AND milestone = 1 AND status IN ('todo', 'doing')
                   AND due >= ?2 AND due < ?3 AND id NOT IN (SELECT value FROM json_each(?4))
                 ORDER BY due LIMIT 5",
            )?;
            let m = q
                .query_map(params![space, now, now + 30 * DAY, put_off], |r| {
                    Ok(MilestoneRow {
                        task: r.get(0)?,
                        title: r.get(1)?,
                        due: r.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            m
        };
        let mut goals = GoalCounts::default();
        {
            let mut q = self.conn.prepare_cached(
                "SELECT status, count(*) FROM goals WHERE space = ?1 AND archived = 0 GROUP BY status",
            )?;
            for row in q.query_map([space], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })? {
                let (st, n) = row?;
                match st.as_str() {
                    "at_risk" => goals.at_risk = n,
                    "off_track" => goals.off_track = n,
                    "done" => goals.done = n,
                    _ => goals.on_track += n,
                }
            }
        }
        let last_activity: Option<i64> = self.conn.query_row(
            "SELECT max(activity_at) FROM posts WHERE space = ?1 AND deleted = 0",
            [space],
            |r| r.get(0),
        )?;
        let events_week: i64 = self.conn.query_row(
            "SELECT count(*) FROM events
             WHERE space = ?1 AND CAST(json_extract(json, '$.event.ts') AS INTEGER) > ?2",
            params![space, now - 7 * DAY],
            |r| r.get(0),
        )?;
        // Open tasks due within a week that still wait for unfinished work.
        let blocked: i64 = self.conn.query_row(
            "SELECT count(DISTINCT t.id) FROM tasks t
             JOIN task_deps d ON d.task = t.id JOIN tasks u ON u.id = d.depends_on
             WHERE t.space = ?1 AND t.status IN ('todo', 'doing') AND t.due < ?2
               AND u.status IN ('todo', 'doing') AND t.id NOT IN (SELECT value FROM json_each(?3))",
            params![space, now + 7 * DAY, put_off],
            |r| r.get(0),
        )?;
        let heat = heat_of(last_activity, now);

        let mut off = Vec::new();
        let mut risk = Vec::new();
        if goals.off_track > 0 {
            off.push(format!("{} off-track goal(s)", goals.off_track));
        }
        if late_milestones > 0 {
            off.push(format!("{late_milestones} overdue milestone(s)"));
        }
        if overdue >= 3 && overdue * 4 >= open {
            off.push(format!("{overdue} of {open} open tasks overdue"));
        } else if overdue > 0 {
            risk.push(format!("{overdue} overdue task(s)"));
        }
        if goals.at_risk > 0 {
            risk.push(format!("{} at-risk goal(s)", goals.at_risk));
        }
        if blocked > 0 {
            risk.push(format!(
                "{blocked} task(s) due within a week still wait for unfinished work"
            ));
        }
        if heat == "cold" && open > 0 {
            risk.push("no activity for a week".into());
        }
        let level = if !off.is_empty() {
            "off_track"
        } else if !risk.is_empty() {
            "at_risk"
        } else {
            "on_track"
        };
        off.extend(risk);
        Ok(Some(SpaceRollup {
            space: space.to_string(),
            name,
            project,
            archived,
            open,
            done,
            overdue,
            milestones,
            goals,
            heat,
            last_activity,
            events_week,
            risk: level,
            reasons: off,
        }))
    }

    /// Roll-ups of the spaces the viewer can see, in the order given;
    /// spaces the viewer isn't in are left out.
    pub fn portfolio_rollup(
        &self,
        viewer: &str,
        spaces: &[String],
        now: i64,
    ) -> Result<Vec<SpaceRollup>> {
        let mut out = Vec::new();
        for s in spaces {
            if let Some(r) = self.space_rollup(viewer, s, now)? {
                out.push(r);
            }
        }
        Ok(out)
    }
}
