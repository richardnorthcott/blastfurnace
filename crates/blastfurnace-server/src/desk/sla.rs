// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter's SLAs (feature `counter.sla`).
//!
//! Each desk has targets by priority: hours to a first response
//! (`sla_hours`) and hours to resolution (`resolution_hours`). Only
//! business hours count when the desk sets them (days of the week, a start
//! and end time, and a fixed offset from UTC), and the clock stops while a
//! ticket waits on the customer, and while it is solved or closed. When a
//! share of a target has passed (`sla_warn_percent`, 80 by default), and
//! again when a target is missed, @furnace posts a card in the ticket's
//! thread that @mentions the ticket's owner, and nudges them through the
//! Bellows (and their messaging apps, outside their quiet hours).
//!
//! Everything here takes the time as an argument; [`now`] is the desk's
//! clock, which tests can freeze with [`set_clock`].

use super::{bot_apply, desk_of, DeskConfig};
use crate::Server;
use anyhow::{ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardField, CommentKind, Op};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const WEEK: i64 = 7 * DAY;

// MARK: The clock

/// The desk's clock: the real time, unless a test froze it.
pub fn now(s: &Store) -> i64 {
    s.meta_get("desk_clock")
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(now_ms)
}

/// Freezes the desk's clock at `at` (or lets it run again with `None`).
/// For tests: no route reaches it.
#[doc(hidden)]
pub fn set_clock(srv: &Server, at: Option<i64>) -> Result<()> {
    srv.with_store(|s| {
        match at {
            Some(t) => s.meta_set("desk_clock", &t.to_string())?,
            None => s.meta_delete("desk_clock")?,
        }
        Ok(())
    })
}

// MARK: Business hours

/// The hours that count toward SLA targets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusinessHours {
    /// Days of the week that count: 1 is Monday, 7 is Sunday.
    #[serde(default = "weekdays")]
    pub days: Vec<u8>,
    /// Local start of the working day, `HH:MM`.
    pub start: String,
    /// Local end of the working day, `HH:MM`, after the start.
    pub end: String,
    /// The desk's time zone as minutes east of UTC (540 for Tokyo); fixed,
    /// with no daylight saving, as for the Bellows.
    #[serde(default)]
    pub tz_offset_minutes: i64,
}

fn weekdays() -> Vec<u8> {
    vec![1, 2, 3, 4, 5]
}

fn hhmm(t: &str) -> Option<i64> {
    let (h, m) = t.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..=24).contains(&h) && (0..60).contains(&m) && h * 60 + m <= 1440).then_some(h * 60 + m)
}

impl BusinessHours {
    pub fn check(&self) -> Result<()> {
        let (a, b) = (hhmm(&self.start), hhmm(&self.end));
        ensure!(
            a.is_some() && b.is_some(),
            "business hours are HH:MM, such as 09:00"
        );
        ensure!(a < b, "business hours end after they start");
        ensure!(
            !self.days.is_empty() && self.days.iter().all(|d| (1..=7).contains(d)),
            "business days are 1 (Monday) to 7 (Sunday)"
        );
        ensure!(
            (-14 * 60..=14 * 60).contains(&self.tz_offset_minutes),
            "tz_offset_minutes is -840 to 840"
        );
        Ok(())
    }

    fn window(&self) -> (i64, i64) {
        (
            hhmm(&self.start).unwrap_or(0) * MIN,
            hhmm(&self.end).unwrap_or(1440) * MIN,
        )
    }

    fn open_on(&self, local_day: i64) -> bool {
        // Day 0 (1970-01-01) was a Thursday, day 4 of the week.
        let wd = ((local_day + 3).rem_euclid(7) + 1) as u8;
        self.days.contains(&wd)
    }

    fn per_week(&self) -> i64 {
        let (a, b) = self.window();
        (1..=7u8).filter(|d| self.days.contains(d)).count() as i64 * (b - a)
    }
}

/// Business time between two instants.
pub fn business_ms(bh: Option<&BusinessHours>, a: i64, b: i64) -> i64 {
    if b <= a {
        return 0;
    }
    let Some(bh) = bh else { return b - a };
    let off = bh.tz_offset_minutes * MIN;
    let (mut la, lb) = (a + off, b + off);
    let mut total = 0;
    let weeks = (lb - la) / WEEK;
    if weeks > 1 {
        // Any seven days hold each weekday's hours once.
        total += (weeks - 1) * bh.per_week();
        la += (weeks - 1) * WEEK;
    }
    let (ws, we) = bh.window();
    let mut day = la.div_euclid(DAY);
    while day * DAY < lb {
        if bh.open_on(day) {
            let (s, e) = ((day * DAY + ws).max(la), (day * DAY + we).min(lb));
            if e > s {
                total += e - s;
            }
        }
        day += 1;
    }
    total
}

/// The instant `ms` of business time after `a`.
pub fn add_business(bh: Option<&BusinessHours>, a: i64, ms: i64) -> i64 {
    let Some(bh) = bh else { return a + ms };
    let per_week = bh.per_week();
    if per_week <= 0 {
        return i64::MAX;
    }
    let off = bh.tz_offset_minutes * MIN;
    let mut la = a + off;
    let mut left = ms.max(0);
    if left > per_week {
        let k = (left - 1) / per_week;
        la += k * WEEK;
        left -= k * per_week;
    }
    let (ws, we) = bh.window();
    for day in (la.div_euclid(DAY)..).take(30) {
        if bh.open_on(day) {
            let s = (day * DAY + ws).max(la);
            let e = day * DAY + we;
            if e > s {
                if left <= e - s {
                    return s + left - off;
                }
                left -= e - s;
            }
        }
    }
    i64::MAX
}

// MARK: A ticket's timers

/// What the SLA needs to know about a ticket.
#[derive(Debug, Clone, Default)]
pub struct Times {
    pub created: i64,
    pub first_reply: Option<i64>,
    pub resolved: Option<i64>,
    pub status: String,
    pub priority: String,
    /// When the clock stopped, and started again (open: still stopped).
    pub pauses: Vec<(i64, Option<i64>)>,
}

/// One ticket's SLA at a moment.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sla {
    pub first_response_due: Option<i64>,
    pub resolution_due: Option<i64>,
    /// ok, warning, breached, paused or met.
    pub state: &'static str,
    pub first_response: &'static str,
    pub resolution: &'static str,
    pub first_response_target_ms: i64,
    pub resolution_target_ms: i64,
    pub first_response_ms: i64,
    pub resolution_ms: i64,
}

pub fn running(status: &str) -> bool {
    matches!(status, "new" | "open")
}

fn finished(status: &str) -> bool {
    matches!(status, "solved" | "closed")
}

/// Hours for a priority, from a table (normal's when the priority is missing).
fn target(table: &std::collections::HashMap<String, i64>, p: &str, dflt: i64) -> i64 {
    table
        .get(p)
        .or_else(|| table.get("normal"))
        .copied()
        .unwrap_or(dflt)
        * HOUR
}

/// The SLA clock between the ticket's start and `end`: business time,
/// less the time it stood still.
fn clock(bh: Option<&BusinessHours>, t: &Times, end: i64) -> i64 {
    let mut ms = business_ms(bh, t.created, end);
    for (a, b) in &t.pauses {
        let (a, b) = ((*a).max(t.created), b.unwrap_or(end).min(end));
        ms -= business_ms(bh, a, b);
    }
    ms.max(0)
}

/// When the clock reaches `goal`, if it will without the ticket moving again.
fn due(bh: Option<&BusinessHours>, t: &Times, goal: i64) -> Option<i64> {
    let mut left = goal;
    let mut at = t.created;
    let mut pauses = t.pauses.clone();
    pauses.sort_by_key(|p| p.0);
    for (a, b) in pauses {
        let a = a.max(at);
        let run = business_ms(bh, at, a);
        if run >= left {
            return Some(add_business(bh, at, left));
        }
        left -= run;
        at = b?.max(a);
    }
    Some(add_business(bh, at, left))
}

/// A ticket's SLA at `now`.
pub fn compute(cfg: &DeskConfig, t: &Times, now: i64) -> Sla {
    let bh = cfg.business_hours.as_ref();
    let fr_target = target(&cfg.sla_hours, &t.priority, 72);
    let res_target = target(&cfg.resolution_hours, &t.priority, 168);
    let warn = cfg.sla_warn_percent.clamp(1, 100) as i64;
    let done = finished(&t.status);
    let paused = !running(&t.status);
    let fr_end = t
        .first_reply
        .or(if done { t.resolved } else { None })
        .unwrap_or(now)
        .min(now);
    let fr_ms = clock(bh, t, fr_end);
    let res_end = if done { t.resolved.unwrap_or(now) } else { now }.min(now);
    let res_ms = clock(bh, t, res_end);
    let judge = |ms: i64, goal: i64, closed: bool| -> &'static str {
        if ms > goal {
            "breached"
        } else if closed {
            "met"
        } else if paused {
            "paused"
        } else if ms * 100 >= goal * warn {
            "warning"
        } else {
            "ok"
        }
    };
    let fr_closed = t.first_reply.is_some() || done;
    let first_response = judge(fr_ms, fr_target, fr_closed);
    let resolution = judge(res_ms, res_target, done);
    let state = if first_response == "breached" || resolution == "breached" {
        "breached"
    } else if done {
        "met"
    } else if paused {
        "paused"
    } else if first_response == "warning" || resolution == "warning" {
        "warning"
    } else {
        "ok"
    };
    let unpaused = |x: Option<i64>| if paused && !done { None } else { x };
    Sla {
        first_response_due: unpaused(due(bh, t, fr_target)),
        resolution_due: unpaused(due(bh, t, res_target)),
        state,
        first_response,
        resolution,
        first_response_target_ms: fr_target,
        resolution_target_ms: res_target,
        first_response_ms: fr_ms,
        resolution_ms: res_ms,
    }
}

impl Sla {
    pub fn json(&self) -> Value {
        json!({
            "first_response_due": self.first_response_due, "resolution_due": self.resolution_due,
            "state": self.state, "first_response": self.first_response, "resolution": self.resolution,
            "first_response_target_ms": self.first_response_target_ms, "resolution_target_ms": self.resolution_target_ms,
            "first_response_ms": self.first_response_ms, "resolution_ms": self.resolution_ms,
        })
    }
}

// MARK: Stored state

/// A ticket's times, from the database.
pub fn times(s: &Store, ticket: &str) -> Result<Times> {
    super::ensure_meta(s, ticket)?;
    let (created, first_reply, status, priority, resolved, pauses): (
        i64,
        Option<i64>,
        String,
        String,
        Option<i64>,
        String,
    ) = s.conn().query_row(
        "SELECT t.created_at, t.first_reply_at, t.status, t.priority, m.resolved_at, m.pauses
         FROM srv_tickets t JOIN srv_ticket_meta m ON m.ticket = t.id WHERE t.id = ?1",
        [ticket],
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
    let raw: Vec<(i64, Option<i64>)> = serde_json::from_str(&pauses).unwrap_or_default();
    Ok(Times {
        created,
        first_reply,
        resolved,
        status,
        priority,
        pauses: raw,
    })
}

/// A ticket's SLA now, as JSON.
pub fn of(s: &Store, cfg: &DeskConfig, ticket: &str, now: i64) -> Result<Value> {
    Ok(compute(cfg, &times(s, ticket)?, now).json())
}

/// Stops or starts the clock when a ticket's status changes.
pub fn on_status(s: &Store, ticket: &str, old: &str, new: &str, at: i64) -> Result<()> {
    if old == new {
        return Ok(());
    }
    let t = times(s, ticket)?;
    let mut pauses = t.pauses;
    if running(old) && !running(new) {
        pauses.push((at, None));
    } else if !running(old) && running(new) {
        if let Some(p) = pauses.iter_mut().rev().find(|p| p.1.is_none()) {
            p.1 = Some(at.max(p.0));
        }
    }
    // Keep the list short: a ticket that bounces a lot keeps its last 200 stops.
    if pauses.len() > 200 {
        pauses.drain(..pauses.len() - 200);
    }
    let resolved = if finished(new) {
        if finished(old) {
            t.resolved.or(Some(at))
        } else {
            Some(at)
        }
    } else {
        None
    };
    s.conn().execute(
        "UPDATE srv_ticket_meta SET pauses = ?2, resolved_at = ?3 WHERE ticket = ?1",
        params![ticket, serde_json::to_string(&pauses)?, resolved],
    )?;
    Ok(())
}

// MARK: Warnings and breaches

fn span(ms: i64) -> String {
    let ms = ms.max(0);
    if ms >= DAY {
        format!("{}d {}h", ms / DAY, (ms % DAY) / HOUR)
    } else if ms >= HOUR {
        format!("{}h {}m", ms / HOUR, (ms % HOUR) / MIN)
    } else {
        format!("{}m", ms / MIN)
    }
}

fn when(ms: Option<i64>) -> String {
    ms.and_then(blastfurnace_proto::time::minute_utc)
        .unwrap_or_else(|| "—".into())
}

/// One pass over every desk: posts a card (and nudges the owner) for each
/// target that newly passed its warning point or was missed. Answers what
/// it posted.
pub fn tick(srv: &Server, s: &mut Store, now: i64) -> Result<Value> {
    let tickets: Vec<(String, String)> = {
        let mut q = s.conn().prepare(
            "SELECT t.id, t.space FROM srv_tickets t JOIN srv_desks d ON d.space = t.space WHERE t.status IN ('new', 'open')",
        )?;
        let v = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        v
    };
    let mut posted = vec![];
    for (id, space) in tickets {
        let Some((_slug, cfg)) = desk_of(s, &space)? else {
            continue;
        };
        if !cfg.sla_alerts || s.role(&space, &srv.bot.account)?.is_none() {
            continue;
        }
        let sla = compute(&cfg, &times(s, &id)?, now);
        let alerts: String = s.conn().query_row(
            "SELECT alerts FROM srv_ticket_meta WHERE ticket = ?1",
            [&id],
            |r| r.get(0),
        )?;
        let mut have: Vec<String> = alerts
            .split(',')
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect();
        for (which, state, due, goal) in [
            (
                "first_response",
                sla.first_response,
                sla.first_response_due,
                sla.first_response_target_ms,
            ),
            (
                "resolution",
                sla.resolution,
                sla.resolution_due,
                sla.resolution_target_ms,
            ),
        ] {
            let level = match state {
                "warning" => "warning",
                "breached" => "breach",
                _ => continue,
            };
            let key = format!("{which}_{level}");
            if have.contains(&key) {
                continue;
            }
            // A breach covers its warning.
            have.push(format!("{which}_warning"));
            have.push(key);
            alert(srv, s, &cfg, &id, which, level, due, goal, now)?;
            posted.push(json!({ "ticket": id, "target": which, "level": level }));
        }
        have.sort();
        have.dedup();
        s.conn().execute(
            "UPDATE srv_ticket_meta SET alerts = ?2 WHERE ticket = ?1",
            params![id, have.join(",")],
        )?;
    }
    Ok(json!({ "alerts": posted }))
}

#[allow(clippy::too_many_arguments)]
fn alert(
    srv: &Server,
    s: &mut Store,
    cfg: &DeskConfig,
    ticket: &str,
    which: &str,
    level: &str,
    due: Option<i64>,
    goal: i64,
    now: i64,
) -> Result<()> {
    let (space, number, post, priority, subject, owner): (
        String,
        i64,
        String,
        String,
        String,
        Option<String>,
    ) = s.conn().query_row(
        "SELECT space, number, post, priority, subject, assignee FROM srv_tickets WHERE id = ?1",
        [ticket],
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
    let what = if which == "first_response" {
        "first response"
    } else {
        "resolution"
    };
    let owner = owner.and_then(|o| s.person(&o).ok());
    let why = match (level, due) {
        ("breach", _) => format!(
            "SLA missed: the {what} on #{number} “{subject}” was due {} ({priority}, {} target)",
            when(due),
            span(goal)
        ),
        (_, Some(d)) => format!(
            "SLA warning: the {what} on #{number} “{subject}” is due in {} ({priority}, {} target)",
            span(d - now),
            span(goal)
        ),
        _ => format!("SLA warning: the {what} on #{number} “{subject}” is due soon"),
    };
    let mention = match &owner {
        Some(p) => format!("@{} ", p.handle),
        None => String::new(),
    };
    let tail = if owner.is_none() {
        " Nobody owns this ticket yet."
    } else {
        ""
    };
    let mark = if level == "breach" { "🚨" } else { "⏱" };
    let body = crate::guard::outbound(s, &format!("{mention}{mark} {why}.{tail}"));
    let card = Card {
        kind: "sla".into(),
        title: format!(
            "{} {what} · #{number}",
            if level == "breach" {
                "SLA missed:"
            } else {
                "SLA warning:"
            }
        ),
        fields: vec![
            CardField {
                label: "Ticket".into(),
                value: format!("#{number} {subject}").chars().take(300).collect(),
            },
            CardField {
                label: "Target".into(),
                value: format!("{what}, {}", span(goal)),
            },
            CardField {
                label: "Priority".into(),
                value: priority.clone(),
            },
            CardField {
                label: "Due".into(),
                value: when(due),
            },
            CardField {
                label: "State".into(),
                value: if level == "breach" {
                    "breached".into()
                } else {
                    "warning".into()
                },
            },
            CardField {
                label: "Owner".into(),
                value: owner
                    .as_ref()
                    .map(|p| format!("@{}", p.handle))
                    .unwrap_or_else(|| "nobody".into()),
            },
        ],
        actions: vec![],
    };
    let cid = new_id("c");
    bot_apply(
        srv,
        s,
        &space,
        Op::CommentCreate {
            comment: cid.clone(),
            post: post.clone(),
            parent: None,
            body,
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: Some(card),
        },
    )?;
    let _ = cfg;
    if let Some(p) = owner {
        // In the owner's Bellows, and out on their messaging apps outside quiet hours.
        let id = new_id("ng");
        s.conn().execute(
            "INSERT INTO srv_nudges(id, account, space, post, task, reminder, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, 3, 'thread', ?6)",
            params![id, p.id, space, post, why, now_ms()],
        )?;
        let me = crate::bellows::person(s, &p.id)?;
        if !crate::bellows::quiet(&me, now_ms()) {
            if let Err(e) =
                crate::tuyeres::nudge_as(
                    s,
                    &p.id,
                    &id,
                    &why,
                    &space,
                    Some(&post),
                    Some(&cid),
                    false,
                    if level == "breach" {
                        blastfurnace_proto::noise::Signal::SlaBreach
                    } else {
                        blastfurnace_proto::noise::Signal::BotPost
                    },
                )
            {
                crate::report!("counter sla: {e:#}");
            }
        }
    }
    Ok(())
}

/// Runs a pass at the desk's clock.
pub fn run(srv: &Server) -> Result<Value> {
    let v = srv.with_store(|s| {
        let t = now(s);
        tick(srv, s, t)
    })?;
    srv.notify_pub();
    crate::tuyeres::wake();
    Ok(v)
}

/// Checks the SLAs every five minutes.
pub fn spawn(srv: crate::Shared) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5 * 60)).await;
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = run(&s2) {
                    crate::report!("counter sla: {e:#}");
                }
            })
            .await;
        }
    });
}

/// The stored alert flags, for tests and reports.
pub fn alerts(s: &Store, ticket: &str) -> Result<Vec<String>> {
    let a: Option<String> = s
        .conn()
        .query_row(
            "SELECT alerts FROM srv_ticket_meta WHERE ticket = ?1",
            [ticket],
            |r| r.get(0),
        )
        .optional()?;
    Ok(a.unwrap_or_default()
        .split(',')
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bh() -> BusinessHours {
        BusinessHours {
            days: weekdays(),
            start: "09:00".into(),
            end: "17:00".into(),
            tz_offset_minutes: 0,
        }
    }

    // Monday 2026-12-14 00:00 UTC.
    const MON: i64 = 1_797_206_400_000;

    #[test]
    fn monday_is_monday() {
        assert_eq!(
            blastfurnace_proto::time::format_ms(MON, "%a %F %R").unwrap(),
            "Mon 2026-12-14 00:00"
        );
    }

    #[test]
    fn business_time() {
        let b = bh();
        assert!(b.check().is_ok());
        // Monday 08:00 to 10:00 is one business hour.
        assert_eq!(business_ms(Some(&b), MON + 8 * HOUR, MON + 10 * HOUR), HOUR);
        // A whole week is five eight-hour days; so is any seven days.
        assert_eq!(business_ms(Some(&b), MON, MON + WEEK), 40 * HOUR);
        assert_eq!(
            business_ms(Some(&b), MON + 13 * HOUR, MON + WEEK + 13 * HOUR),
            40 * HOUR
        );
        assert_eq!(business_ms(Some(&b), MON, MON + 3 * WEEK), 120 * HOUR);
        // Friday 16:00 plus two business hours is Monday 10:00.
        let fri = MON + 4 * DAY + 16 * HOUR;
        assert_eq!(
            add_business(Some(&b), fri, 2 * HOUR),
            MON + WEEK + 10 * HOUR
        );
        assert_eq!(
            add_business(Some(&b), MON, 80 * HOUR),
            MON + 11 * DAY + 17 * HOUR
        );
        // Round trips.
        for start in [MON, MON + 5 * HOUR, fri, MON + 5 * DAY + 3 * HOUR] {
            for ms in [MIN, 3 * HOUR, 8 * HOUR, 41 * HOUR, 300 * HOUR] {
                let end = add_business(Some(&b), start, ms);
                assert_eq!(business_ms(Some(&b), start, end), ms, "{start} {ms}");
            }
        }
        // Tokyo: 09:00 JST is 00:00 UTC.
        let jst = BusinessHours {
            tz_offset_minutes: 540,
            ..bh()
        };
        assert_eq!(business_ms(Some(&jst), MON, MON + HOUR), HOUR);
        assert!(BusinessHours {
            end: "08:00".into(),
            ..bh()
        }
        .check()
        .is_err());
    }

    fn cfg() -> DeskConfig {
        serde_json::from_value(json!({"name": "Help"})).unwrap()
    }

    #[test]
    fn timers() {
        let c = cfg();
        let mut t = Times {
            created: MON,
            status: "new".into(),
            priority: "urgent".into(),
            ..Default::default()
        };
        // Urgent: 4 hours to a first response, 24 to resolution; warn at 80%.
        let s = compute(&c, &t, MON + HOUR);
        assert_eq!(s.state, "ok");
        assert_eq!(s.first_response_due, Some(MON + 4 * HOUR));
        assert_eq!(s.resolution_due, Some(MON + 24 * HOUR));
        assert_eq!(compute(&c, &t, MON + 3 * HOUR + 12 * MIN).state, "warning");
        assert_eq!(compute(&c, &t, MON + 5 * HOUR).state, "breached");
        // Waiting on the customer for two hours stops the clock.
        t.status = "waiting".into();
        t.pauses = vec![(MON + HOUR, None)];
        let s = compute(&c, &t, MON + 10 * HOUR);
        assert_eq!((s.state, s.first_response_due), ("paused", None));
        t.status = "open".into();
        t.pauses = vec![(MON + HOUR, Some(MON + 3 * HOUR))];
        let s = compute(&c, &t, MON + 4 * HOUR);
        assert_eq!(s.state, "ok");
        assert_eq!(s.first_response_due, Some(MON + 6 * HOUR));
        // Answered in time, then solved in time: met.
        t.first_reply = Some(MON + 4 * HOUR);
        t.status = "solved".into();
        t.resolved = Some(MON + 10 * HOUR);
        t.pauses.push((MON + 10 * HOUR, None));
        let s = compute(&c, &t, MON + 100 * HOUR);
        assert_eq!(
            (s.state, s.first_response, s.resolution),
            ("met", "met", "met")
        );
        assert_eq!(s.resolution_ms, 8 * HOUR);
        // A late first answer stays breached even once solved.
        t.first_reply = Some(MON + 7 * HOUR);
        assert_eq!(compute(&c, &t, MON + 100 * HOUR).state, "breached");
    }
}
