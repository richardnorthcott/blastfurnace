// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A followed item's place in the project (Jira today): its sprint, epic,
//! custom fields and status become the space's sprints, field and status
//! definitions, and a task on the item's post (features `sprints`,
//! `epics`, `fields`). Each tool's id is linked to ours, so later syncs
//! change the same sprint, field, status and task.

use super::{Item, Pm, PmSprint};
use crate::forge::{clip, Ctx};
use anyhow::Result;
use blastfurnace_proto::projects::{FieldType, TaskKind, TaskWork};
use blastfurnace_proto::{new_id, now_ms, Op, TaskStatus};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::collections::BTreeMap;

const DAY: i64 = 86_400_000;

/// Our id for a tool's id, without asking for a post behind it.
fn linked(cx: &Ctx, kind: &str, key: &str) -> Result<Option<String>> {
    Ok(cx
        .store
        .conn()
        .query_row(
            "SELECT post FROM srv_forge_links WHERE hook = ?1 AND kind = ?2 AND key = ?3",
            params![cx.hook, kind, key],
            |r| r.get(0),
        )
        .optional()?)
}

fn status_def(cx: &mut Ctx, pm: &Pm) -> Result<Option<String>> {
    if pm.status_id.is_empty() || pm.status_name.trim().is_empty() {
        return Ok(None);
    }
    let category: TaskStatus =
        serde_json::from_value(Value::String(pm.category.clone())).unwrap_or_default();
    let name = clip(pm.status_name.trim(), 40);
    let ours = linked(cx, "tg_status", &pm.status_id)?;
    let current: Option<(String, String)> = match &ours {
        Some(id) => cx
            .store
            .conn()
            .query_row(
                "SELECT name, category FROM status_defs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        None => None,
    };
    let id = ours.unwrap_or_else(|| new_id("st"));
    if current.as_ref() != Some(&(name.clone(), pm.category.clone())) {
        cx.apply(Op::StatusDefSet {
            status: id.clone(),
            name,
            category,
            color: String::new(),
            position: 0,
            archived: false,
        })?;
        cx.set_link("tg_status", &pm.status_id, &id, None)?;
    }
    Ok(Some(id))
}

fn sprint(cx: &mut Ctx, sp: &PmSprint) -> Result<String> {
    let ours = linked(cx, "tg_sprint", &sp.id)?;
    let start = sp.start.unwrap_or_else(now_ms);
    let end = sp.end.filter(|e| *e > start).unwrap_or(start + 14 * DAY);
    let name = clip(
        if sp.name.trim().is_empty() {
            "Sprint"
        } else {
            sp.name.trim()
        },
        120,
    );
    let goal = clip(sp.goal.trim(), 2000);
    let closed = sp.state == "closed";
    let current: Option<(String, i64, i64, String, bool)> = match &ours {
        Some(id) => cx
            .store
            .conn()
            .query_row(
                "SELECT name, start, end_at, goal, closed FROM sprints WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?,
        None => None,
    };
    let id = ours.unwrap_or_else(|| new_id("sp"));
    // A sprint first seen without dates keeps the ones we gave it.
    let (start, end) = match (&current, sp.start) {
        (Some((_, s, e, _, _)), None) => (*s, *e),
        _ => (start, end),
    };
    if current.as_ref() != Some(&(name.clone(), start, end, goal.clone(), closed)) {
        cx.apply(Op::SprintSet {
            sprint: id.clone(),
            name,
            start,
            end,
            goal,
            closed,
            move_open_to: None,
            archived: false,
        })?;
        cx.set_link("tg_sprint", &sp.id, &id, None)?;
    }
    Ok(id)
}

/// Our field for each of the tool's, made or given new options as needed;
/// answers the values by our field ids.
fn fields(cx: &mut Ctx, pm: &Pm) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for f in pm
        .fields
        .iter()
        .take(blastfurnace_proto::projects::MAX_TASK_FIELDS)
    {
        let ours = linked(cx, "tg_field", &f.id)?;
        let current: Option<(String, String, String)> = match &ours {
            Some(id) => cx
                .store
                .conn()
                .query_row(
                    "SELECT name, type, options FROM field_defs WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?,
            None => None,
        };
        if current.as_ref().is_some_and(|c| c.1 != f.ty.name()) {
            continue;
        }
        let mut options: Vec<String> = current
            .as_ref()
            .and_then(|c| serde_json::from_str(&c.2).ok())
            .unwrap_or_default();
        let before = options.len();
        if matches!(f.ty, FieldType::Select | FieldType::Multi) {
            let vals: Vec<&str> = match &f.value {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                _ => vec![],
            };
            for v in vals {
                if !options.iter().any(|o| o == v) && options.len() < 100 {
                    options.push(v.to_string());
                }
            }
        }
        let name = clip(f.name.trim(), 60);
        let id = ours.unwrap_or_else(|| new_id("fd"));
        if current.is_none() || options.len() != before {
            cx.apply(Op::FieldDefSet {
                field: id.clone(),
                name: if name.is_empty() {
                    "Field".into()
                } else {
                    name
                },
                field_type: f.ty,
                options,
                archived: false,
                removed: false,
            })?;
            cx.set_link("tg_field", &f.id, &id, None)?;
        }
        out.insert(id, f.value.clone());
    }
    Ok(out)
}

/// Brings the item's task up to date.
pub(super) fn apply(cx: &mut Ctx, post: &str, it: &Item, pm: &Pm) -> Result<()> {
    let status_id = status_def(cx, pm)?;
    let sprint = pm.sprint.as_ref().map(|s| sprint(cx, s)).transpose()?;
    let values = fields(cx, pm)?;
    let parent = match &pm.parent {
        Some(p) => linked(cx, "tg_task", p)?,
        None => None,
    };
    // The task we made before; or one the post already has (imported by
    // the Smelter, say); or a new one.
    let task = match linked(cx, "tg_task", &it.id)? {
        Some(t) => t,
        None => cx
            .store
            .conn()
            .query_row(
                "SELECT id FROM tasks WHERE post = ?1 ORDER BY created_at LIMIT 1",
                [post],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| new_id("t")),
    };
    // Who it's for and how urgent stay as people here set them.
    let (owner, priority, due): (Option<String>, u8, Option<i64>) = cx
        .store
        .conn()
        .query_row(
            "SELECT owner, priority, due FROM tasks WHERE id = ?1",
            [&task],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.clamp(0, 3) as u8, r.get(2)?)),
        )
        .optional()?
        .unwrap_or((None, 0, None));
    let status: TaskStatus =
        serde_json::from_value(Value::String(pm.category.clone())).unwrap_or_default();
    let mut clear = vec![];
    if sprint.is_none() {
        clear.push("sprint".to_string());
    }
    if parent.is_none() {
        clear.push("parent".to_string());
    }
    if status_id.is_none() {
        clear.push("status_id".to_string());
    }
    let labels: Vec<String> = it.labels.iter().take(20).map(|l| clip(l, 40)).collect();
    cx.apply(Op::TaskSet {
        task: task.clone(),
        post: post.to_string(),
        comment: None,
        title: clip(&it.title, 290),
        owner,
        due: it
            .due
            .as_deref()
            .and_then(|d| super::noon_ms(d).ok())
            .or(due),
        status,
        priority,
        labels,
        start: None,
        milestone: None,
        depends_on: None,
        clear,
        estimate_minutes: None,
        work: TaskWork {
            sprint,
            status_id,
            fields: Some(values),
            kind: Some(if pm.epic {
                TaskKind::Epic
            } else {
                TaskKind::Task
            }),
            parent,
            ..Default::default()
        },
    })?;
    cx.set_link("tg_task", &it.id, &task, None)?;
    if let Some(k) = &it.key {
        // For children that name their epic by key (Jira's Epic Link).
        cx.set_link("tg_task", &format!("key:{k}"), &task, None)?;
    }
    Ok(())
}
