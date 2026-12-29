// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Time tracking and workload (features `time`, `workload`).
//!
//! Time entries are signed `time_set` / `time_delete` events in the space
//! of the task or post they are on, so they sync to every member and work
//! offline; reads come from the replica. Weekly capacities are about a
//! person rather than a space, so the server keeps them
//! (`/v1/workload/capacity`); `workload` adds them when the server answers.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_engine::{stopped_minutes, TimeFilter, WEEK};
use blastfurnace_proto::{new_id, now_ms, Op, MAX_TIME_MINUTES};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

/// A time in ms, as a number or a string of digits.
fn ms(r: &Value, k: &str) -> Result<Option<i64>> {
    match r.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_str().and_then(|x| x.trim().parse().ok()))
            .map(Some)
            .ok_or_else(|| anyhow!("invalid: {k} is a time in ms since 1970")),
    }
}

fn need_ms(r: &Value, k: &str) -> Result<i64> {
    ms(r, k)?.ok_or_else(|| anyhow!("invalid: give {k} (ms since 1970)"))
}

fn text(r: &Value, k: &str) -> Option<String> {
    r[k].as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

fn minutes_of(r: &Value) -> Result<Option<u32>> {
    match r.get("minutes") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|m| (1..=MAX_TIME_MINUTES as u64).contains(m))
            .map(|m| Some(m as u32))
            .with_context(|| format!("invalid: minutes is 1 to {MAX_TIME_MINUTES}")),
    }
}

/// When time began: as given, else around noon UTC of its day, else so that
/// it ends now.
fn began(at: Option<i64>, day: Option<&str>, minutes: u32) -> Result<i64> {
    let now = now_ms();
    match (at, day) {
        (Some(t), _) => Ok(t),
        (None, Some(d)) => {
            let noon = blastfurnace_proto::progress::day_ms(d)
                .context("invalid: day is YYYY-MM-DD")?
                + 43_200_000;
            // Today's noon may still be to come.
            Ok(if noon - now < 86_400_000 {
                noon.min(now)
            } else {
                noon
            })
        }
        (None, None) => Ok(now - minutes as i64 * 60_000),
    }
}

/// The space, task and post a time entry goes on.
fn target(c: &Client, r: &Value) -> Result<(String, Option<String>, Option<String>)> {
    if let Some(task) = text(r, "task") {
        let space: String = c.with_store(|st| {
            st.conn()
                .query_row("SELECT space FROM tasks WHERE id = ?1", [&task], |x| {
                    x.get(0)
                })
                .map_err(|_| anyhow!("not found: no such task"))
        })?;
        return Ok((space, Some(task), None));
    }
    let post = text(r, "post").context("invalid: give a task or a post")?;
    Ok((c.space_of_post(&post)?, None, Some(post)))
}

/// Stops the person's running timer, if there is one.
fn stop(c: &Client, account: &str) -> Result<Option<Value>> {
    let Some(run) = c.with_store(|st| st.running_timer(account))? else {
        return Ok(None);
    };
    let minutes = stopped_minutes(run.started_at, now_ms());
    let op = Op::TimeSet {
        entry: run.entry.clone(),
        task: run.task,
        post: Some(run.post),
        started_at: run.started_at,
        minutes: Some(minutes),
        note: run.note,
    };
    let mut out = c.submit_now(&run.space, op)?;
    out["entry"] = json!(run.entry);
    out["minutes"] = json!(minutes);
    Ok(Some(out))
}

/// Weekly capacities from the server, by account; empty when it can't be
/// reached.
fn capacities(c: &Client) -> HashMap<String, i64> {
    let Ok(sess) = c.require_session() else {
        return HashMap::new();
    };
    c.get(&sess, "/v1/workload/capacity", Duration::from_secs(15))
        .ok()
        .and_then(|v| v["capacity"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|x| {
            Some((
                x["person"].as_str()?.to_string(),
                x["minutes_per_week"].as_i64()?,
            ))
        })
        .collect()
}

pub(crate) fn act(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let me = sess.account.as_str();
    match action {
        "time_start" => {
            let (space, task, post) = target(c, r)?;
            let stopped = stop(c, me)?;
            let entry = new_id("te");
            let op = Op::TimeSet {
                entry: entry.clone(),
                task,
                post,
                started_at: now_ms(),
                minutes: None,
                note: text(r, "note").unwrap_or_default(),
            };
            let mut out = c.submit_now(&space, op)?;
            out["entry"] = json!(entry);
            out["stopped"] = stopped.unwrap_or(Value::Null);
            Ok(out)
        }
        "time_stop" => stop(c, me)?.ok_or_else(|| anyhow!("not found: no timer is running")),
        "time_log" => {
            let minutes = minutes_of(r)?.context("invalid: give minutes")?;
            let day = text(r, "day");
            let person = text(r, "person")
                .map(|p| c.account_id(&p))
                .transpose()?
                .filter(|p| p != me);
            let whole = text(r, "task").is_none() && text(r, "post").is_none();
            let (space, task, post) = if whole {
                let space = text(r, "space").context("invalid: give a task, a post or a space")?;
                (space, None, None)
            } else {
                target(c, r)?
            };
            let started_at = began(ms(r, "at")?, day.as_deref(), minutes)?;
            let note = text(r, "note").unwrap_or_default();
            let entry = new_id("te");
            // What every server can take goes as it always did.
            let op = if whole || day.is_some() || person.is_some() {
                crate::needs::feature(c, "time", 2)?;
                Op::TimeAdd {
                    entry: entry.clone(),
                    person,
                    task,
                    post,
                    started_at,
                    minutes,
                    day,
                    note,
                    from: None,
                }
            } else {
                Op::TimeSet {
                    entry: entry.clone(),
                    task,
                    post,
                    started_at,
                    minutes: Some(minutes),
                    note,
                }
            };
            let mut out = c.submit_now(&space, op)?;
            out["entry"] = json!(entry);
            Ok(out)
        }
        "time_edit" => {
            let id = text(r, "id")
                .or_else(|| text(r, "entry"))
                .context("invalid: give id")?;
            let e = c
                .with_store(|st| st.time_entry(me, &id, now_ms()))?
                .ok_or_else(|| anyhow!("not found: no such time entry"))?;
            if e.running {
                bail!("invalid: stop the timer first");
            }
            let minutes = minutes_of(r)?.unwrap_or(e.minutes as u32);
            let day = match r.get("day") {
                None if ms(r, "at")?.is_some() => None,
                None => e.day.clone(),
                Some(_) => text(r, "day"),
            };
            let started_at = match (ms(r, "at")?, &day) {
                (None, d) if *d == e.day => e.started_at,
                (at, d) => began(at, d.as_deref(), minutes)?,
            };
            let (task, post) = if ["task", "post", "space"].iter().any(|k| r.get(k).is_some()) {
                if text(r, "task").is_none() && text(r, "post").is_none() {
                    (None, None)
                } else {
                    let (space, task, post) = target(c, r)?;
                    if space != e.space {
                        bail!("invalid: time stays in its space; log it anew in the other one");
                    }
                    (task, post)
                }
            } else if e.task.is_some() {
                (e.task.clone(), None)
            } else {
                (None, Some(e.post.clone()).filter(|p| !p.is_empty()))
            };
            let op = Op::TimeAdd {
                entry: id.clone(),
                person: Some(match text(r, "person") {
                    Some(p) => c.account_id(&p)?,
                    None => e.person.id.clone(),
                }),
                task,
                post,
                started_at,
                minutes,
                day,
                note: match r.get("note") {
                    None => e.note.clone(),
                    Some(_) => text(r, "note").unwrap_or_default(),
                },
                from: None,
            };
            let mut out = c.submit_now(&e.space, op)?;
            out["entry"] = json!(id);
            Ok(out)
        }
        "time_entries" => {
            let f = TimeFilter {
                space: text(r, "space"),
                person: text(r, "person").map(|p| c.account_id(&p)).transpose()?,
                since: ms(r, "since")?,
                until: ms(r, "until")?,
                task: text(r, "task"),
                post: text(r, "post"),
            };
            c.with_store(|st| Ok(serde_json::to_value(st.time_entries(me, &f, now_ms())?)?))
        }
        "time_delete" => {
            let id = text(r, "id")
                .or_else(|| text(r, "entry"))
                .context("invalid: give id")?;
            let (space, _) = c
                .with_store(|st| st.time_entry_owner(me, &id))?
                .ok_or_else(|| anyhow!("not found: no such time entry"))?;
            c.submit_now(&space, Op::TimeDelete { entry: id })
        }
        "time_report" => {
            let by = text(r, "by").context("invalid: by is person, task, space or day")?;
            let (since, until) = (need_ms(r, "since")?, need_ms(r, "until")?);
            let offset = r["utc_offset"].as_i64().unwrap_or(0);
            if offset.abs() > 14 * 60 {
                bail!("invalid: utc_offset is -840 to 840 minutes");
            }
            let space = text(r, "space");
            let person = text(r, "person").map(|p| c.account_id(&p)).transpose()?;
            c.with_store(|st| {
                Ok(serde_json::to_value(st.time_report(
                    me,
                    space.as_deref(),
                    person.as_deref(),
                    &by,
                    since,
                    until,
                    offset,
                    now_ms(),
                )?)?)
            })
        }
        "workload" => {
            let (since, until) = (need_ms(r, "since")?, need_ms(r, "until")?);
            let space = text(r, "space");
            let mut rows =
                c.with_store(|st| st.workload(me, space.as_deref(), since, until, now_ms()))?;
            let caps = capacities(c);
            for row in &mut rows {
                if let Some(w) = caps.get(&row.person.id) {
                    let scaled =
                        (*w as i128 * (until - since) as i128 + WEEK as i128 / 2) / WEEK as i128;
                    row.capacity_minutes = Some(scaled as i64);
                }
            }
            Ok(serde_json::to_value(rows)?)
        }
        "workload_capacity_set" => {
            let person = match text(r, "person") {
                Some(p) => c.account_id(&p)?,
                None => me.to_string(),
            };
            let minutes = match r.get("minutes_per_week") {
                None => bail!("invalid: give minutes_per_week (0 to 10080, null clears)"),
                Some(Value::Null) => Value::Null,
                Some(v) => json!(v
                    .as_u64()
                    .filter(|m| *m <= 10_080)
                    .context("invalid: minutes_per_week is 0 to 10080")?),
            };
            c.put(
                &sess,
                "/v1/workload/capacity",
                &json!({"person": person, "minutes_per_week": minutes}),
            )
        }
        _ => bail!("unknown action {action}"),
    }
}
