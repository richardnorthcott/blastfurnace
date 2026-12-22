// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sprints on a schedule (feature `sprints.schedule`).
//!
//! Each minute, for every space whose schedule is on, the server (as
//! `@furnace`, which the client adds to the space as an agent when the
//! schedule is set) makes the current sprint and the next `ahead` ones,
//! named "Sprint 1", "Sprint 2", … by their place in the schedule, and
//! closes each sprint it made once it has ended, moving the open tasks to
//! the next one. A sprint someone archived or closed early is left alone.

use crate::Shared;
use anyhow::Result;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, sprint_at, sprint_window, Op};
use rusqlite::{params, OptionalExtension};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_auto_sprints(
    space TEXT NOT NULL,
    k INTEGER NOT NULL,
    sprint TEXT NOT NULL,
    PRIMARY KEY(space, k)
);
"#;

type Sched = (String, u32, u32, String, String, u8);

/// One pass over every schedule that is on.
pub fn tick(srv: &Shared, now: i64) {
    let on: Vec<Sched> = srv
        .with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT space, length_days, cooldown_days, anchor, time_zone, ahead FROM sprint_schedules WHERE on_ = 1",
            )?;
            let rows = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    for sched in on {
        let space = sched.0.clone();
        if let Err(e) = srv.with_store(|s| one(&srv.bot, s, &sched, now)) {
            eprintln!("sprint schedule of {space}: {e:#}");
        }
    }
}

fn apply(bot: &crate::db::Bot, s: &mut Store, space: &str, op: Op) -> Result<()> {
    let ev = blastfurnace_proto::Event::new(space, &bot.account, &bot.key.public().id(), op)
        .sign(&bot.key);
    s.host_apply(&ev)?;
    Ok(())
}

fn one(bot: &crate::db::Bot, s: &mut Store, sched: &Sched, now: i64) -> Result<()> {
    let (space, len, cool, anchor, tz, ahead) = sched;
    let k = sprint_at(anchor, tz, *len, *cool, now)?;
    let made = |s: &Store, i: i64| -> Result<Option<String>> {
        Ok(s.conn()
            .query_row(
                "SELECT sprint FROM srv_auto_sprints WHERE space = ?1 AND k = ?2",
                params![space, i],
                |r| r.get(0),
            )
            .optional()?)
    };
    for i in k.max(0)..=k + i64::from(*ahead) {
        if made(s, i)?.is_some() {
            continue;
        }
        let (start, end) = sprint_window(anchor, tz, *len, *cool, i)?;
        let sprint = new_id("sp");
        apply(
            bot,
            s,
            space,
            Op::SprintSet {
                sprint: sprint.clone(),
                name: format!("Sprint {}", i + 1),
                start,
                end,
                goal: String::new(),
                closed: false,
                move_open_to: None,
                archived: false,
            },
        )?;
        s.conn().execute(
            "INSERT INTO srv_auto_sprints(space, k, sprint) VALUES (?1, ?2, ?3)",
            params![space, i, sprint],
        )?;
    }
    // Close what has ended, handing its open tasks on.
    let mut q = s.conn().prepare(
        "SELECT a.k, a.sprint, sp.name, sp.start, sp.end_at, sp.goal FROM srv_auto_sprints a
         JOIN sprints sp ON sp.id = a.sprint
         WHERE a.space = ?1 AND sp.closed = 0 AND sp.archived = 0 AND sp.end_at <= ?2 ORDER BY a.k",
    )?;
    type Ended = (i64, String, String, i64, i64, String);
    let ended: Vec<Ended> = q
        .query_map(params![space, now], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    drop(q);
    for (i, sprint, name, start, end, goal) in ended {
        // The next one, unless someone closed or archived it.
        let next = match made(s, i + 1)? {
            Some(n) => s
                .conn()
                .query_row(
                    "SELECT id FROM sprints WHERE id = ?1 AND closed = 0 AND archived = 0",
                    [&n],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        apply(
            bot,
            s,
            space,
            Op::SprintSet {
                sprint,
                name,
                start,
                end,
                goal,
                closed: true,
                move_open_to: next,
                archived: false,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_closes_and_rolls_sprints_over() {
        let mut s = Store::memory().unwrap();
        crate::db::migrate(&s).unwrap();
        let bot = crate::db::bot(&s).unwrap();
        let space = new_id("s");
        let go = |s: &mut Store, op: Op| apply(&bot, s, &space, op).unwrap();
        go(
            &mut s,
            Op::SpaceCreate {
                name: "Launch".into(),
                topic: String::new(),
                space_kind: Default::default(),
                project: true,
                e2ee: false,
            },
        );
        go(
            &mut s,
            Op::SprintScheduleSet {
                on: true,
                length_days: 14,
                cooldown_days: Some(1),
                anchor: "2026-01-05".into(),
                time_zone: "Asia/Tokyo".into(),
                ahead: Some(1),
            },
        );
        let sched: Sched = (
            space.clone(),
            14,
            1,
            "2026-01-05".into(),
            "Asia/Tokyo".into(),
            1,
        );
        let (s0, e0) = sprint_window("2026-01-05", "Asia/Tokyo", 14, 1, 0).unwrap();
        // Midnight in Tokyo is 15:00 UTC the day before.
        assert_eq!(s0, 1_767_538_800_000);
        assert_eq!(e0 - s0, 14 * 86_400_000);
        one(&bot, &mut s, &sched, s0 + 1000).unwrap();
        let sprints = |s: &Store| -> Vec<(String, bool)> {
            let mut q = s
                .conn()
                .prepare("SELECT name, closed FROM sprints WHERE space = ?1 ORDER BY start")
                .unwrap();
            q.query_map([&space], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            sprints(&s),
            vec![("Sprint 1".into(), false), ("Sprint 2".into(), false)]
        );
        // Again in the same minute: nothing new.
        one(&bot, &mut s, &sched, s0 + 60_000).unwrap();
        assert_eq!(sprints(&s).len(), 2);
        // In the cooldown after sprint 1: it closes; still sprint 1's turn.
        one(&bot, &mut s, &sched, e0 + 1000).unwrap();
        assert_eq!(
            sprints(&s),
            vec![("Sprint 1".into(), true), ("Sprint 2".into(), false)]
        );
        // Sprint 2 begins a day later; sprint 3 is made ahead.
        let (s1, _) = sprint_window("2026-01-05", "Asia/Tokyo", 14, 1, 1).unwrap();
        assert_eq!(s1 - e0, 86_400_000);
        one(&bot, &mut s, &sched, s1 + 1000).unwrap();
        assert_eq!(sprints(&s).len(), 3);
        assert_eq!(sprints(&s)[2].0, "Sprint 3");
    }

    #[test]
    fn windows_follow_clock_changes() {
        // New York moves its clocks on 2026-03-08: a day-long sprint that
        // spans it is 23 hours.
        let (a, b) = sprint_window("2026-03-08", "America/New_York", 1, 0, 0).unwrap();
        assert_eq!(b - a, 23 * 3_600_000);
        let k = sprint_at("2026-03-01", "America/New_York", 7, 0, b + 7 * 86_400_000).unwrap();
        assert_eq!(k, 2);
        assert_eq!(sprint_at("2026-03-01", "UTC", 7, 0, 0).unwrap(), -1);
        // An unknown zone counts as UTC.
        let (u, _) = sprint_window("2026-03-01", "Nowhere/Else", 7, 0, 0).unwrap();
        assert_eq!(u, 1_772_323_200_000);
    }
}
