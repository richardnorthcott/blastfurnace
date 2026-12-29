// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Time tracking and workload (features `time`, `workload`): the reads.
//!
//! Time entries are signed `time_set` events in the space of the task or
//! post they are on, so they reach every member's replica, work offline and
//! follow the same rules everywhere (`apply.rs`). Whoever is in a space sees
//! its entries; nobody else does. A running timer has no minutes yet: reads
//! count the time since it started (at most a day).
//!
//! Workload spreads each open task's estimate evenly over its window (start
//! to due) and counts the part inside the range asked for; see
//! [`planned_minutes`].

use crate::{Person, Store};
use anyhow::{bail, ensure, Result};
use blastfurnace_proto::MAX_TIME_MINUTES;
use rusqlite::params;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

const MINUTE: i64 = 60_000;
const DAY: i64 = 86_400_000;
/// A week in ms, for scaling capacity to a range.
pub const WEEK: i64 = 7 * DAY;

/// One time entry as the apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct TimeEntry {
    pub id: String,
    pub person: Person,
    pub task: Option<String>,
    pub task_title: Option<String>,
    /// Empty, as its title, for time on the space itself.
    pub post: String,
    pub post_title: String,
    pub space: String,
    pub space_name: String,
    pub started_at: i64,
    /// For a running timer, the minutes so far.
    pub minutes: i64,
    /// The day it counts for (`YYYY-MM-DD`), when only that is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<String>,
    pub note: String,
    pub running: bool,
    /// Who logged it, when that is someone else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logged_by: Option<Person>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<crate::Brought>,
}

/// Which entries: all of them in the spaces the viewer is in, narrowed by
/// each field given. `since` and `until` bound `started_at` (ms; `until`
/// not included).
#[derive(Debug, Clone, Default)]
pub struct TimeFilter {
    pub space: Option<String>,
    pub person: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub task: Option<String>,
    pub post: Option<String>,
}

/// One line of a time report.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportRow {
    pub key: String,
    pub label: String,
    pub minutes: i64,
}

/// A task in someone's workload.
#[derive(Debug, Clone, Serialize)]
pub struct WorkloadTask {
    pub task: String,
    pub title: String,
    pub space: String,
    pub status: String,
    pub due: Option<i64>,
    pub start: Option<i64>,
    pub estimate_minutes: Option<i64>,
    /// The part of the estimate that falls in the range.
    pub planned_minutes: i64,
    /// Time logged on the task by this person in the range.
    pub logged_minutes: i64,
}

/// One person's workload over a range.
#[derive(Debug, Clone, Serialize)]
pub struct WorkloadRow {
    pub person: Person,
    pub tasks: Vec<WorkloadTask>,
    pub planned_minutes: i64,
    pub logged_minutes: i64,
    /// Their weekly capacity scaled to the range; the server keeps
    /// capacities, so the client fills this in.
    pub capacity_minutes: Option<i64>,
}

/// A running timer of the person's (client side, for `time_stop`).
#[derive(Debug, Clone)]
pub struct Running {
    pub entry: String,
    pub space: String,
    pub task: Option<String>,
    pub post: String,
    pub started_at: i64,
    pub note: String,
}

/// The minutes a stored entry counts for at `now`.
fn counted(minutes: Option<i64>, started_at: i64, now: i64) -> i64 {
    minutes.unwrap_or_else(|| ((now - started_at) / MINUTE).clamp(0, MAX_TIME_MINUTES as i64))
}

/// The minutes a timer started at `started_at` and stopped at `now` logs:
/// rounded to the nearest minute, at least 1 and at most a day.
pub fn stopped_minutes(started_at: i64, now: i64) -> u32 {
    (((now - started_at) + MINUTE / 2) / MINUTE).clamp(1, MAX_TIME_MINUTES as i64) as u32
}

/// The part of an estimate that falls in `[since, until)`.
///
/// The estimate is spread evenly over the task's window, from `start` to
/// `due`. A task with only a due date (or a milestone) puts all of it on
/// the due date, one with only a start on the start; one with neither is
/// unscheduled and plans nothing (`None`). A window of no length counts in
/// full when it lies in the range. Rounded to the nearest minute.
pub fn planned_minutes(
    estimate: i64,
    start: Option<i64>,
    due: Option<i64>,
    since: i64,
    until: i64,
) -> Option<i64> {
    let (a, b) = match (start, due) {
        (Some(s), Some(d)) => (s, d.max(s)),
        (None, Some(d)) => (d, d),
        (Some(s), None) => (s, s),
        (None, None) => return None,
    };
    if b == a {
        return Some(if since <= a && a < until { estimate } else { 0 });
    }
    let overlap = (b.min(until) - a.max(since)).max(0) as i128;
    let len = (b - a) as i128;
    Some(((estimate as i128 * overlap * 2 + len) / (len * 2)) as i64)
}

/// Whether a task's window touches `[since, until)`.
fn in_range(start: Option<i64>, due: Option<i64>, since: i64, until: i64) -> bool {
    match (start, due) {
        (None, None) => false,
        (Some(s), Some(d)) if d > s => s < until && d > since,
        (Some(p), _) | (None, Some(p)) => since <= p && p < until,
    }
}

/// `YYYY-MM-DD` of a time in ms, shifted by `offset_minutes` from UTC.
pub fn day_key(ms: i64, offset_minutes: i64) -> String {
    let days = (ms + offset_minutes * MINUTE).div_euclid(DAY);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A person's (planned, logged) minutes by task, and their logged total.
type PersonSums = (BTreeMap<String, (i64, i64)>, i64);

/// A time entry as it is stored.
struct Raw {
    id: String,
    person: String,
    space: String,
    task: Option<String>,
    task_title: Option<String>,
    /// Empty for time on the space itself.
    post: String,
    post_title: String,
    space_name: String,
    started_at: i64,
    minutes: Option<i64>,
    note: String,
    sent_by: Option<String>,
    day: Option<String>,
    origin: Option<String>,
}

impl Store {
    /// Guests see only their own time: hours aren't for clients.
    fn time_rows(&self, viewer: &str, f: &TimeFilter) -> Result<Vec<Raw>> {
        let mut q = self.conn.prepare(
            "SELECT e.id, e.person, e.space, e.task, t.title, e.post, coalesce(p.title, ''), s.name,
                    e.started_at, e.minutes, e.note, e.sent_by, e.day, e.origin
             FROM time_entries e
             JOIN members m ON m.space = e.space AND m.account = ?1
             JOIN spaces s ON s.id = e.space
             LEFT JOIN posts p ON p.id = e.post
             LEFT JOIN tasks t ON t.id = e.task
             WHERE e.deleted = 0 AND (?2 IS NULL OR e.space = ?2) AND (?3 IS NULL OR e.person = ?3)
               AND (?4 IS NULL OR e.started_at >= ?4) AND (?5 IS NULL OR e.started_at < ?5)
               AND (?6 IS NULL OR e.task = ?6) AND (?7 IS NULL OR e.post = ?7)
               AND (m.role != 'guest' OR e.person = ?1) AND (p.id IS NOT NULL OR e.post = '')
             ORDER BY e.started_at DESC, e.id",
        )?;
        let rows = q
            .query_map(
                params![viewer, f.space, f.person, f.since, f.until, f.task, f.post],
                |r| {
                    Ok(Raw {
                        id: r.get(0)?,
                        person: r.get(1)?,
                        space: r.get(2)?,
                        task: r.get(3)?,
                        task_title: r.get(4)?,
                        post: r.get(5)?,
                        post_title: r.get(6)?,
                        space_name: r.get(7)?,
                        started_at: r.get(8)?,
                        minutes: r.get(9)?,
                        note: r.get(10)?,
                        sent_by: r.get(11)?,
                        day: r.get(12)?,
                        origin: r.get(13)?,
                    })
                },
            )?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn check_space(&self, viewer: &str, space: Option<&str>) -> Result<()> {
        if let Some(s) = space {
            ensure!(self.role(s, viewer)?.is_some(), "not found: no such space");
        }
        Ok(())
    }

    /// Time entries in the spaces the viewer is in, newest first.
    pub fn time_entries(&self, viewer: &str, f: &TimeFilter, now: i64) -> Result<Vec<TimeEntry>> {
        self.check_space(viewer, f.space.as_deref())?;
        let mut people: HashMap<String, Person> = HashMap::new();
        let mut out = Vec::new();
        for e in self.time_rows(viewer, f)? {
            let mut who = |id: &str| -> Result<Person> {
                if let Some(p) = people.get(id) {
                    return Ok(p.clone());
                }
                let p = self.person(id)?;
                people.insert(id.to_string(), p.clone());
                Ok(p)
            };
            out.push(TimeEntry {
                person: who(&e.person)?,
                logged_by: match e.sent_by {
                    Some(b) if b != e.person => Some(who(&b)?),
                    _ => None,
                },
                minutes: counted(e.minutes, e.started_at, now),
                running: e.minutes.is_none(),
                brought: crate::origin::brought(e.origin),
                id: e.id,
                task: e.task,
                task_title: e.task_title,
                post: e.post,
                post_title: e.post_title,
                space: e.space,
                space_name: e.space_name,
                started_at: e.started_at,
                day: e.day,
                note: e.note,
            });
        }
        Ok(out)
    }

    /// The person's running timer, if any, in a space they're still in.
    pub fn running_timer(&self, person: &str) -> Result<Option<Running>> {
        let mut q = self.conn.prepare(
            "SELECT e.id, e.space, e.task, e.post, e.started_at, e.note FROM time_entries e
             JOIN members m ON m.space = e.space AND m.account = e.person
             WHERE e.person = ?1 AND e.minutes IS NULL AND e.deleted = 0 ORDER BY e.started_at DESC LIMIT 1",
        )?;
        let mut rows = q.query_map([person], |r| {
            Ok(Running {
                entry: r.get(0)?,
                space: r.get(1)?,
                task: r.get(2)?,
                post: r.get(3)?,
                started_at: r.get(4)?,
                note: r.get(5)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    /// One entry, if the viewer can see it.
    pub fn time_entry(&self, viewer: &str, entry: &str, now: i64) -> Result<Option<TimeEntry>> {
        let Some((space, person)) = self.time_entry_owner(viewer, entry)? else {
            return Ok(None);
        };
        let f = TimeFilter {
            space: Some(space),
            person: Some(person),
            ..Default::default()
        };
        Ok(self
            .time_entries(viewer, &f, now)?
            .into_iter()
            .find(|e| e.id == entry))
    }

    /// An entry's space and author, if the viewer can see it.
    pub fn time_entry_owner(&self, viewer: &str, entry: &str) -> Result<Option<(String, String)>> {
        let mut q = self.conn.prepare(
            "SELECT e.space, e.person FROM time_entries e
             JOIN members m ON m.space = e.space AND m.account = ?1
             WHERE e.id = ?2 AND e.deleted = 0",
        )?;
        let mut rows = q.query_map(params![viewer, entry], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.next().transpose()?)
    }

    /// Minutes logged in `[since, until)` grouped `by` person, task, space
    /// or day (`YYYY-MM-DD`, `offset_minutes` from UTC). Grouped by task,
    /// time on a post without a task is a line keyed by the post's id.
    /// Days come in order; the rest most minutes first.
    #[allow(clippy::too_many_arguments)]
    pub fn time_report(
        &self,
        viewer: &str,
        space: Option<&str>,
        person: Option<&str>,
        by: &str,
        since: i64,
        until: i64,
        offset_minutes: i64,
        now: i64,
    ) -> Result<Vec<ReportRow>> {
        if !matches!(by, "person" | "task" | "space" | "day") {
            bail!("by is person, task, space or day");
        }
        ensure!(since < until, "since must be before until");
        let f = TimeFilter {
            space: space.map(str::to_string),
            person: person.map(str::to_string),
            since: Some(since),
            until: Some(until),
            ..Default::default()
        };
        self.check_space(viewer, space)?;
        let mut sums: BTreeMap<String, (String, i64)> = BTreeMap::new();
        let mut names: HashMap<String, String> = HashMap::new();
        for e in self.time_rows(viewer, &f)? {
            let (key, label) = match by {
                "person" => {
                    let name = match names.get(&e.person) {
                        Some(n) => n.clone(),
                        None => {
                            let n = self.person(&e.person)?.name;
                            names.insert(e.person.clone(), n.clone());
                            n
                        }
                    };
                    (e.person, name)
                }
                "task" => match e.task {
                    Some(t) => (t, e.task_title.unwrap_or_default()),
                    // Time on the space itself is a line of its own.
                    None if e.post.is_empty() => (e.space, e.space_name),
                    None => (e.post, e.post_title),
                },
                "space" => (e.space, e.space_name),
                _ => {
                    let d = e
                        .day
                        .unwrap_or_else(|| day_key(e.started_at, offset_minutes));
                    (d.clone(), d)
                }
            };
            sums.entry(key).or_insert((label, 0)).1 += counted(e.minutes, e.started_at, now);
        }
        let mut rows: Vec<ReportRow> = sums
            .into_iter()
            .map(|(key, (label, minutes))| ReportRow {
                key,
                label,
                minutes,
            })
            .collect();
        if by != "day" {
            rows.sort_by(|a, b| b.minutes.cmp(&a.minutes).then(a.key.cmp(&b.key)));
        }
        Ok(rows)
    }

    /// Each person's planned and logged minutes in `[since, until)`: the
    /// open tasks they own whose window touches the range (see
    /// [`planned_minutes`]) and every task they logged time on in it.
    /// Unscheduled tasks are left out. Only spaces the viewer is in.
    pub fn workload(
        &self,
        viewer: &str,
        space: Option<&str>,
        since: i64,
        until: i64,
        now: i64,
    ) -> Result<Vec<WorkloadRow>> {
        ensure!(since < until, "since must be before until");
        self.check_space(viewer, space)?;
        type T = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
        );
        let tasks: Vec<T> = {
            let mut q = self.conn.prepare(
                "SELECT t.id, t.title, t.space, t.status, t.owner, t.due, t.start, t.estimate_minutes
                 FROM tasks t JOIN members m ON m.space = t.space AND m.account = ?1
                 WHERE (?2 IS NULL OR t.space = ?2)",
            )?;
            let rows = q
                .query_map(params![viewer, space], |r| {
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
            rows
        };
        let by_id: HashMap<&str, &T> = tasks.iter().map(|t| (t.0.as_str(), t)).collect();
        // person -> task -> (planned, logged)
        let mut people: BTreeMap<String, PersonSums> = BTreeMap::new();
        for (id, _, _, status, owner, due, start, est) in &tasks {
            let (Some(owner), true) = (owner, status == "todo" || status == "doing") else {
                continue;
            };
            if !in_range(*start, *due, since, until) {
                continue;
            }
            let planned = est
                .and_then(|e| planned_minutes(e, *start, *due, since, until))
                .unwrap_or(0);
            people
                .entry(owner.clone())
                .or_default()
                .0
                .insert(id.clone(), (planned, 0));
        }
        let f = TimeFilter {
            space: space.map(str::to_string),
            since: Some(since),
            until: Some(until),
            ..Default::default()
        };
        for e in self.time_rows(viewer, &f)? {
            let m = counted(e.minutes, e.started_at, now);
            let p = people.entry(e.person).or_default();
            p.1 += m;
            if let Some(t) = e.task.filter(|t| by_id.contains_key(t.as_str())) {
                p.0.entry(t).or_insert((0, 0)).1 += m;
            }
        }
        let mut out = Vec::with_capacity(people.len());
        for (person, (ts, logged)) in people {
            let mut list = Vec::with_capacity(ts.len());
            let mut planned_sum = 0;
            for (task, (planned, logged)) in ts {
                let (_, title, space, status, _, due, start, est) = by_id[task.as_str()];
                planned_sum += planned;
                list.push(WorkloadTask {
                    task,
                    title: title.clone(),
                    space: space.clone(),
                    status: status.clone(),
                    due: *due,
                    start: *start,
                    estimate_minutes: *est,
                    planned_minutes: planned,
                    logged_minutes: logged,
                });
            }
            list.sort_by(|a, b| {
                (a.due.is_none(), a.due, &a.title).cmp(&(b.due.is_none(), b.due, &b.title))
            });
            out.push(WorkloadRow {
                person: self.person(&person)?,
                tasks: list,
                planned_minutes: planned_sum,
                logged_minutes: logged,
                capacity_minutes: None,
            });
        }
        out.sort_by(|a, b| {
            a.person
                .name
                .cmp(&b.person.name)
                .then(a.person.id.cmp(&b.person.id))
        });
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        assert_eq!(day_key(0, 0), "1970-01-01");
        assert_eq!(day_key(951_782_400_000, 0), "2000-02-29");
        assert_eq!(day_key(1_798_761_600_000 - 1, 0), "2026-12-31");
        // 2026-12-31 23:30 UTC is already 2027 in Tokyo.
        assert_eq!(
            day_key(1_798_761_600_000 - 30 * MINUTE, 9 * 60),
            "2027-01-01"
        );
        assert_eq!(day_key(-1, 0), "1969-12-31");
    }

    #[test]
    fn planned() {
        let d = DAY;
        // Ten days, 600 minutes: 60 a day.
        assert_eq!(
            planned_minutes(600, Some(0), Some(10 * d), 0, 5 * d),
            Some(300)
        );
        assert_eq!(
            planned_minutes(600, Some(0), Some(10 * d), 8 * d, 20 * d),
            Some(120)
        );
        assert_eq!(
            planned_minutes(600, Some(0), Some(10 * d), 20 * d, 30 * d),
            Some(0)
        );
        // Due only: all on the due date.
        assert_eq!(planned_minutes(90, None, Some(3 * d), 0, 7 * d), Some(90));
        assert_eq!(planned_minutes(90, None, Some(7 * d), 0, 7 * d), Some(0));
        assert_eq!(planned_minutes(90, Some(2 * d), None, 0, 7 * d), Some(90));
        assert_eq!(planned_minutes(90, None, None, 0, 7 * d), None);
        // Rounded to the nearest minute.
        assert_eq!(planned_minutes(100, Some(0), Some(3 * d), 0, d), Some(33));
        assert_eq!(
            planned_minutes(100, Some(0), Some(3 * d), 0, 2 * d),
            Some(67)
        );
    }

    #[test]
    fn stopping() {
        assert_eq!(stopped_minutes(0, 10_000), 1);
        assert_eq!(stopped_minutes(0, 90 * MINUTE + 29_000), 90);
        assert_eq!(stopped_minutes(0, 90 * MINUTE + 31_000), 91);
        assert_eq!(stopped_minutes(0, 3 * DAY), 1440);
    }
}
