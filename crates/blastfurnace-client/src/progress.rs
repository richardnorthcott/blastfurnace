// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Task lists (feature `tasks.lists`), hill charts (`hills`), gauges
//! (`gauges`) and boosts (`boosts`).
//!
//! An update of a hill or gauge has no comments of its own: it is talked
//! about on a post, made when someone is told of it or first wants to say
//! something, so replies, unread marks and search work as everywhere.

use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::{GaugeUpdate, HillUpdate, TaskListRow};
use blastfurnace_proto::progress::{clean_boost, Health};
use blastfurnace_proto::{new_id, now_ms, Op};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Room between two neighbours, so most moves change one row.
const STEP: i64 = 1024;

fn text(r: &Value, k: &str) -> Option<String> {
    r[k].as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

fn need(r: &Value, k: &str) -> Result<String> {
    text(r, k).with_context(|| format!("invalid: give {k}"))
}

fn percent(v: &Value) -> Result<u8> {
    v.as_f64()
        .filter(|n| (0.0..=100.0).contains(n))
        .map(|n| n.round() as u8)
        .context("invalid: a position is 0 to 100")
}

fn limit(r: &Value) -> usize {
    r["limit"].as_u64().unwrap_or(50).clamp(1, 500) as usize
}

/// The position after the last of `at`.
fn last(at: impl Iterator<Item = i64>) -> i64 {
    at.max().map_or(STEP, |p| p + STEP)
}

/// Where something goes so that it comes right before `before`: its
/// position, or `None` when there is no room left between two.
fn between(rows: &[(String, i64)], before: &str) -> Result<Option<i64>> {
    let i = rows
        .iter()
        .position(|(id, _)| id == before)
        .context("invalid: before isn't in that list")?;
    let hi = rows[i].1;
    let lo = if i == 0 { hi - 2 * STEP } else { rows[i - 1].1 };
    let mid = lo + (hi - lo) / 2;
    Ok((mid > lo && mid < hi).then_some(mid))
}

fn list_row(c: &Client, me: &str, id: &str) -> Result<TaskListRow> {
    c.with_store(|st| st.task_lists(me, None, true))?
        .into_iter()
        .find(|l| l.id == id)
        .context("not found: no such task list")
}

fn list_op(l: &TaskListRow) -> Op {
    Op::TaskListSet {
        list: l.id.clone(),
        name: l.name.clone(),
        note: l.note.clone(),
        color: l.color.clone(),
        parent: l.parent.clone(),
        position: l.position,
        post: l.post.clone(),
        archived: l.archived,
        removed: false,
    }
}

/// The post an update is talked about on: made here, with the note, and
/// those to be told mentioned.
fn thread(c: &Client, space: &str, r: &Value, title: &str, note: &str) -> Result<Option<String>> {
    let tell: Vec<String> = r["tell"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|h| h.trim().trim_start_matches('@').to_string())
        .filter(|h| !h.is_empty())
        .collect();
    if tell.is_empty() && r["discuss"] != true {
        return Ok(None);
    }
    let mut body = note.to_string();
    if !tell.is_empty() {
        let names: Vec<String> = tell.iter().map(|h| format!("@{h}")).collect();
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&names.join(" "));
    }
    let post = new_id("p");
    c.submit_now(
        space,
        Op::PostCreate {
            post: post.clone(),
            title: text(r, "title").unwrap_or_else(|| title.to_string()),
            body,
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )?;
    Ok(Some(post))
}

/// `2027-01-04T23:30:00` as people write it: Mon 4 Jan 2027, 23:30 (Asia/Tokyo).
fn when(start: &str, tz: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (date, time) = start.split_once('T').unwrap_or((start, ""));
    let n: Vec<u32> = date.split('-').filter_map(|x| x.parse().ok()).collect();
    let [y, m, d] = n[..] else {
        return start.to_string();
    };
    let Some(month) = MONTHS.get(m.wrapping_sub(1) as usize) else {
        return start.to_string();
    };
    let day = blastfurnace_engine::ical::weekday(blastfurnace_engine::ical::days_from_civil(
        y.into(),
        m,
        d,
    ));
    let mut s = format!("{} {d} {month} {y}", DAYS[day as usize]);
    if let Some(t) = time.get(..5) {
        s.push_str(&format!(", {t}"));
        if !tz.is_empty() {
            s.push_str(&format!(" ({tz})"));
        }
    }
    s
}

/// The post an event on the calendar is talked about on.
pub(crate) fn event_thread(c: &Client, space: &str, r: &Value) -> Result<String> {
    let title = r["title"].as_str().unwrap_or_default();
    let mut note = when(
        r["start"].as_str().unwrap_or_default(),
        r["tz"].as_str().unwrap_or_default(),
    );
    if let Some(every) = r["repeat"]["every"].as_str() {
        match r["repeat"]["interval"].as_u64() {
            Some(n) if n > 1 => note.push_str(&format!("\nRepeats every {n} {every}s")),
            _ => note.push_str(&format!("\nRepeats every {every}")),
        }
    }
    for k in ["location", "notes"] {
        if let Some(t) = r[k].as_str().filter(|t| !t.trim().is_empty()) {
            note.push_str(&format!("\n\n{t}"));
        }
    }
    let tell = if r["tell"] == false {
        json!([])
    } else {
        r["people"].clone()
    };
    thread(
        c,
        space,
        &json!({"tell": tell, "discuss": true}),
        title,
        &note,
    )?
    .context("no post was made")
}

fn space_of(c: &Client, me: &str, table: &str, update: &str) -> Result<String> {
    let space: Option<String> = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row(
                &format!("SELECT space FROM {table} WHERE id = ?1"),
                [update],
                |x| x.get(0),
            )
            .ok())
    })?;
    let space = space.context("not found: no such update")?;
    ensure!(
        c.with_store(|st| st.role(&space, me))?.is_some(),
        "not found: no such update"
    );
    Ok(space)
}

fn health(r: &Value) -> Result<Health> {
    match r.get("status") {
        None | Some(Value::Null) => Ok(Health::OnTrack),
        Some(v) => serde_json::from_value(v.clone())
            .ok()
            .context("invalid: status is on_track, at_risk or off_track"),
    }
}

fn gauge_title(position: u8, h: Health) -> String {
    let how = match h {
        Health::OnTrack => "on track",
        Health::AtRisk => "at risk",
        Health::OffTrack => "off track",
    };
    format!("Gauge: {position}%, {how}")
}

/// Renumbers `ids` a step apart, in order.
fn spread(
    c: &Client,
    space: &str,
    ids: &[String],
    op: impl Fn(&str, i64) -> Result<Op>,
) -> Result<()> {
    for (i, id) in ids.iter().enumerate() {
        c.submit(space, op(id, (i as i64 + 1) * STEP)?)?;
    }
    Ok(())
}

pub(crate) fn act(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let me = sess.account.as_str();
    match action {
        "task_lists" => {
            let space = text(r, "space");
            let archived = r["archived"].as_bool().unwrap_or(false);
            c.with_store(|st| {
                Ok(serde_json::to_value(st.task_lists(
                    me,
                    space.as_deref(),
                    archived,
                )?)?)
            })
        }
        "task_list_save" => {
            let old = text(r, "list").map(|id| list_row(c, me, &id)).transpose()?;
            let space = match &old {
                Some(l) => l.space.clone(),
                None => need(r, "space")?,
            };
            let parent = match r.get("parent") {
                None => old.as_ref().and_then(|l| l.parent.clone()),
                Some(_) => text(r, "parent"),
            };
            // Its neighbours: the space's lists, or a list's groups.
            let mut by: Vec<TaskListRow> =
                c.with_store(|st| st.task_lists(me, Some(&space), true))?;
            by.retain(|l| l.parent == parent && old.as_ref().is_none_or(|o| o.id != l.id));
            by.sort_by(|a, b| (a.position, &a.id).cmp(&(b.position, &b.id)));
            let id = old.as_ref().map_or_else(|| new_id("tl"), |l| l.id.clone());
            let mut position = match (&old, text(r, "before")) {
                (_, Some(b)) => {
                    let rows: Vec<_> = by.iter().map(|l| (l.id.clone(), l.position)).collect();
                    match between(&rows, &b)? {
                        Some(p) => p,
                        None => {
                            let ids: Vec<String> = rows.into_iter().map(|x| x.0).collect();
                            spread(c, &space, &ids, |id, at| {
                                let mut l =
                                    by.iter().find(|l| l.id == id).context("not found")?.clone();
                                l.position = at;
                                Ok(list_op(&l))
                            })?;
                            let i = ids.iter().position(|x| *x == b).unwrap_or(0) as i64;
                            i * STEP + STEP / 2
                        }
                    }
                }
                (Some(l), None) if l.parent == parent && r["last"] != true => l.position,
                _ => last(by.iter().map(|l| l.position)),
            };
            // 0 is left out on the wire and reads as "no place".
            if position == 0 {
                position = 1;
            }
            let keep = |k: &str, was: Option<&String>| match r.get(k) {
                None => was.cloned().unwrap_or_default(),
                Some(_) => text(r, k).unwrap_or_default(),
            };
            let name = keep("name", old.as_ref().map(|l| &l.name));
            ensure!(!name.is_empty(), "invalid: a task list needs a name");
            let note = keep("note", old.as_ref().map(|l| &l.note));
            let mut post = old.as_ref().and_then(|l| l.post.clone());
            if post.is_none() {
                post = thread(c, &space, r, &name, &note)?;
            }
            let op = Op::TaskListSet {
                list: id.clone(),
                color: keep("color", old.as_ref().map(|l| &l.color)),
                name,
                note,
                parent,
                position,
                post: post.clone(),
                archived: r["archived"]
                    .as_bool()
                    .unwrap_or_else(|| old.as_ref().is_some_and(|l| l.archived)),
                removed: false,
            };
            op.validate().map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
            let mut out = c.submit_now(&space, op)?;
            out["list"] = json!(id);
            out["post"] = json!(post);
            Ok(out)
        }
        "task_list_remove" => {
            let l = list_row(c, me, &need(r, "list")?)?;
            let mut op = list_op(&l);
            if let Op::TaskListSet { removed, .. } = &mut op {
                *removed = true;
            }
            c.submit_now(&l.space, op)
        }
        "task_place" => {
            let task = need(r, "task")?;
            let space: String = c.with_store(|st| {
                st.conn()
                    .query_row("SELECT space FROM tasks WHERE id = ?1", [&task], |x| {
                        x.get(0)
                    })
                    .context("not found: no such task")
            })?;
            let Some(list) = text(r, "list") else {
                return c.submit_now(
                    &space,
                    Op::TaskPlace {
                        task,
                        list: None,
                        position: 0,
                    },
                );
            };
            let rows: Vec<(String, i64)> = c.with_store(|st| {
                let mut q = st.conn().prepare(
                    "SELECT task, position FROM task_places WHERE list = ?1 AND task != ?2 ORDER BY position, task",
                )?;
                let rows = q
                    .query_map([&list, &task], |x| Ok((x.get(0)?, x.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })?;
            let position = match text(r, "before") {
                None => last(rows.iter().map(|x| x.1)),
                Some(b) => match between(&rows, &b)? {
                    Some(p) => p,
                    None => {
                        let ids: Vec<String> = rows.into_iter().map(|x| x.0).collect();
                        spread(c, &space, &ids, |id, at| {
                            Ok(Op::TaskPlace {
                                task: id.into(),
                                list: Some(list.clone()),
                                position: at,
                            })
                        })?;
                        let i = ids.iter().position(|x| *x == b).unwrap_or(0) as i64;
                        i * STEP + STEP / 2
                    }
                },
            };
            c.submit_now(
                &space,
                Op::TaskPlace {
                    task,
                    list: Some(list),
                    position,
                },
            )
        }
        "hill" => {
            let space = need(r, "space")?;
            c.with_store(|st| Ok(serde_json::to_value(st.hill(me, &space, now_ms())?)?))
        }
        "hills" => c.with_store(|st| Ok(serde_json::to_value(st.hills(me, now_ms())?)?)),
        "hill_history" => {
            let space = need(r, "space")?;
            c.with_store(|st| {
                Ok(serde_json::to_value(st.hill_history(
                    me,
                    &space,
                    r["before"].as_i64(),
                    limit(r),
                )?)?)
            })
        }
        "hill_track" => {
            let space = need(r, "space")?;
            let off = r["off"] == true;
            let (task, list, version) = (text(r, "task"), text(r, "list"), text(r, "version"));
            let (kind, id) = match (&task, &list, &version) {
                (Some(x), None, None) => ("task", x),
                (None, Some(x), None) => ("list", x),
                (None, None, Some(x)) => ("version", x),
                _ => bail!("invalid: give one of task, list or version"),
            };
            // One that was there before goes back to where it was.
            let old: Option<(String, bool)> = c.with_store(|st| {
                Ok(st
                    .conn()
                    .query_row(
                        "SELECT id, removed FROM hill_items WHERE space = ?1 AND kind = ?2 AND ref = ?3
                         ORDER BY removed, seq DESC LIMIT 1",
                        [space.as_str(), kind, id],
                        |x| Ok((x.get(0)?, x.get(1)?)),
                    )
                    .ok())
            })?;
            let item = match old {
                Some((item, removed)) => {
                    if removed == off {
                        return Ok(json!({"item": item, "on": !off}));
                    }
                    item
                }
                None if off => bail!("not found: that isn't on the hill"),
                None => new_id("hi"),
            };
            let mut out = c.submit_now(
                &space,
                Op::HillSet {
                    item: item.clone(),
                    task,
                    list,
                    version,
                    removed: off,
                },
            )?;
            out["item"] = json!(item);
            out["on"] = json!(!off);
            Ok(out)
        }
        "hill_move" => {
            let space = need(r, "space")?;
            let positions: BTreeMap<String, u8> = r["positions"]
                .as_object()
                .filter(|o| !o.is_empty())
                .context("invalid: positions is {item: 0 to 100}")?
                .iter()
                .map(|(k, v)| Ok((k.clone(), percent(v)?)))
                .collect::<Result<_>>()?;
            let hill = c.with_store(|st| st.hill(me, &space, now_ms()))?;
            let names: Vec<&str> = hill
                .items
                .iter()
                .filter(|i| positions.contains_key(&i.id))
                .map(|i| i.name.as_str())
                .collect();
            ensure!(
                names.len() == positions.len(),
                "invalid: positions names something that isn't on the hill"
            );
            let note = text(r, "note").unwrap_or_default();
            let title = blastfurnace_proto::text::preview(
                &format!("Hill chart: {}", names.join(", ")),
                120,
            );
            let post = thread(c, &space, r, &title, &note)?;
            let update = new_id("hu");
            let mut out = c.submit_now(
                &space,
                Op::HillMove {
                    update: update.clone(),
                    positions,
                    note,
                    post: post.clone(),
                    from: None,
                },
            )?;
            out["update"] = json!(update);
            out["post"] = json!(post);
            Ok(out)
        }
        "hill_note" => {
            let update = need(r, "update")?;
            let space = space_of(c, me, "hill_updates", &update)?;
            let u: HillUpdate = c
                .with_store(|st| st.hill_history(me, &space, None, 500))?
                .into_iter()
                .find(|u| u.id == update)
                .context("not found: no such update")?;
            let note = match r.get("note") {
                Some(_) => text(r, "note").unwrap_or_default(),
                None => u.note.clone(),
            };
            let post = match &u.post {
                Some(p) => Some(p.clone()),
                None => thread(c, &space, r, "Hill chart", &note)?,
            };
            let mut out = c.submit_now(
                &space,
                Op::HillMove {
                    update,
                    positions: BTreeMap::new(),
                    note,
                    post: post.clone(),
                    from: None,
                },
            )?;
            out["post"] = json!(post);
            Ok(out)
        }
        "gauge" => {
            let space = need(r, "space")?;
            c.with_store(|st| Ok(serde_json::to_value(st.gauge(me, &space)?)?))
        }
        "gauges" => c.with_store(|st| Ok(serde_json::to_value(st.gauges(me)?)?)),
        "gauge_history" => {
            let space = need(r, "space")?;
            c.with_store(|st| {
                Ok(serde_json::to_value(st.gauge_history(
                    me,
                    &space,
                    r["before"].as_i64(),
                    limit(r),
                )?)?)
            })
        }
        "gauge_set" => {
            let on = r["on"].as_bool().context("invalid: on is true or false")?;
            c.submit_now(&need(r, "space")?, Op::GaugeSet { on })
        }
        "gauge_move" => {
            let space = need(r, "space")?;
            let position = percent(&r["position"])?;
            let status = health(r)?;
            let note = text(r, "note").unwrap_or_default();
            let post = thread(c, &space, r, &gauge_title(position, status), &note)?;
            let update = new_id("gu");
            let mut out = c.submit_now(
                &space,
                Op::GaugeMove {
                    update: update.clone(),
                    position,
                    status,
                    note,
                    post: post.clone(),
                    from: None,
                },
            )?;
            out["update"] = json!(update);
            out["post"] = json!(post);
            Ok(out)
        }
        "gauge_note" => {
            let update = need(r, "update")?;
            let space = space_of(c, me, "gauge_updates", &update)?;
            let u: GaugeUpdate = c
                .with_store(|st| st.gauge_history(me, &space, None, 500))?
                .into_iter()
                .find(|u| u.id == update)
                .context("not found: no such update")?;
            let status: Health = serde_json::from_value(json!(u.status))?;
            let note = match r.get("note") {
                Some(_) => text(r, "note").unwrap_or_default(),
                None => u.note.clone(),
            };
            let post = match &u.post {
                Some(p) => Some(p.clone()),
                None => thread(c, &space, r, &gauge_title(u.position, status), &note)?,
            };
            let mut out = c.submit_now(
                &space,
                Op::GaugeMove {
                    update,
                    position: u.position,
                    status,
                    note,
                    post: post.clone(),
                    from: None,
                },
            )?;
            out["post"] = json!(post);
            Ok(out)
        }
        "gauge_remove" => {
            let update = need(r, "update")?;
            let space = space_of(c, me, "gauge_updates", &update)?;
            // The post made for it goes along while nobody else has a word on it.
            let post: Option<String> = c.with_store(|st| {
                Ok(st
                    .conn()
                    .query_row(
                        "SELECT p.id FROM gauge_updates u JOIN posts p ON p.id = u.post
                         WHERE u.id = ?1 AND u.origin IS NULL AND p.author = ?2 AND p.deleted = 0
                           AND p.title LIKE 'Gauge: %'
                           AND NOT EXISTS(SELECT 1 FROM comments c WHERE c.post = p.id AND c.deleted = 0)
                           AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.post = p.id)",
                        params![&update, me],
                        |x| x.get(0),
                    )
                    .optional()?)
            })?;
            let mut out = c.submit_now(&space, Op::GaugeRemove { update })?;
            if let Some(p) = post {
                c.submit_now(&space, Op::Delete { target: p.clone() })?;
                out["post_removed"] = json!(p);
            }
            Ok(out)
        }
        "boost" => {
            let target = need(r, "target")?;
            let boost = new_id("bo");
            let mut out = c.submit_now(
                &c.space_of_target(&target)?,
                Op::BoostAdd {
                    boost: boost.clone(),
                    target,
                    text: clean_boost(r["text"].as_str().unwrap_or(""))?,
                    from: None,
                },
            )?;
            out["boost"] = json!(boost);
            Ok(out)
        }
        "boost_remove" => {
            let boost = need(r, "boost")?;
            let space = c
                .with_store(|st| st.boost_space(me, &boost))?
                .context("not found: no such boost")?;
            c.submit_now(&space, Op::BoostRemove { boost })
        }
        "boosts_received" => c.with_store(|st| {
            Ok(serde_json::to_value(st.boosts_received(
                me,
                r["before"].as_i64(),
                limit(r),
            )?)?)
        }),
        other => bail!("unknown action {other:?}"),
    }
}
