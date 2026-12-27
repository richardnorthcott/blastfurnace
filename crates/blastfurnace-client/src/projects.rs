// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management actions: sprints (`sprints`), custom fields and
//! statuses (`fields`), epics (`epics`) and repeating tasks
//! (`recurring`). Everything here is a
//! signed op the engine checks on every replica; see
//! `docs/protocol/projects.md`.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_proto::projects::{occurrence_id, FieldType, Repeat, TaskWork, BUILTIN_STATUSES};
use blastfurnace_proto::{new_id, now_ms, Op, TaskStatus};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| anyhow!("{k} is required"))
}

fn os(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().filter(|x| !x.is_empty()).map(str::to_string)
}

/// A time in ms, as a number or a string of digits.
fn ms(v: &Value, k: &str) -> Result<Option<i64>> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => Ok(Some(
            x.as_i64()
                .or_else(|| x.as_str().and_then(|t| t.trim().parse().ok()))
                .with_context(|| format!("invalid: {k} is ms since 1970"))?,
        )),
    }
}

/// The project members of a `task` or `task_update` request: each left
/// out keeps the task's value; null clears it (added to `clear`).
pub(crate) fn work_of(r: &Value, clear: &mut Vec<String>) -> Result<TaskWork> {
    let mut w = TaskWork::default();
    match r.get("sprint") {
        None => {}
        Some(Value::Null) => clear.push("sprint".into()),
        Some(Value::String(x)) if x.is_empty() => clear.push("sprint".into()),
        Some(Value::String(x)) => w.sprint = Some(x.clone()),
        Some(x) => bail!("invalid: sprint is a sprint id or null, not {x}"),
    }
    match r.get("version") {
        None => {}
        Some(Value::Null) => clear.push("version".into()),
        Some(Value::String(x)) if x.is_empty() => clear.push("version".into()),
        Some(Value::String(x)) => w.version = Some(x.clone()),
        Some(x) => bail!("invalid: version is a version id or null, not {x}"),
    }
    match r.get("kind") {
        None | Some(Value::Null) => {}
        Some(k) => {
            w.kind = Some(
                serde_json::from_value(k.clone())
                    .map_err(|_| anyhow!("invalid: kind is task or epic"))?,
            )
        }
    }
    match r.get("parent") {
        None => {}
        Some(Value::Null) => clear.push("parent".into()),
        Some(Value::String(x)) if x.is_empty() => clear.push("parent".into()),
        Some(Value::String(x)) => w.parent = Some(x.clone()),
        Some(x) => bail!("invalid: parent is a task id or null, not {x}"),
    }
    match r.get("repeat") {
        None => {}
        Some(Value::Null) => clear.push("repeat".into()),
        Some(x) => {
            let rp: Repeat = serde_json::from_value(x.clone()).map_err(|_| {
                anyhow!("invalid: repeat is {{every: day|week|month|weekday, interval?, until?}}")
            })?;
            rp.validate().map_err(|e| anyhow!("invalid: {e}"))?;
            w.repeat = Some(rp);
        }
    }
    match r.get("fields") {
        None => {}
        Some(Value::Null) => w.fields = Some(BTreeMap::new()),
        Some(Value::Object(m)) => {
            w.fields = Some(
                m.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        }
        Some(x) => bail!("invalid: fields is an object of field id to value, not {x}"),
    }
    Ok(w)
}

/// A status as an app gives it: a built-in one (todo, doing, done,
/// cancelled) or a custom status's id, which brings its category.
pub(crate) fn status_of(c: &Client, st: &str) -> Result<(TaskStatus, Option<String>)> {
    if BUILTIN_STATUSES.contains(&st) {
        return Ok((serde_json::from_value(json!(st))?, None));
    }
    let cat: String = c.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT category FROM status_defs WHERE id = ?1",
                [st],
                |r| r.get(0),
            )
            .map_err(|_| anyhow!("invalid: no such status {st:?}"))
    })?;
    Ok((serde_json::from_value(json!(cat))?, Some(st.to_string())))
}

/// Sets a task op's status: built-in clears the custom one.
pub(crate) fn set_status(c: &Client, op: &mut Op, st: &str) -> Result<()> {
    let (cat, sid) = status_of(c, st)?;
    if let Op::TaskSet {
        status,
        work,
        clear,
        ..
    } = op
    {
        *status = cat;
        if sid.is_none() {
            clear.push("status_id".into());
        }
        work.status_id = sid;
    }
    Ok(())
}

/// Whether the replica has the task done (missing: no).
pub(crate) fn is_done(c: &Client, task: &str) -> Result<bool> {
    c.with_store(|st| {
        Ok(st
            .conn()
            .query_row("SELECT status FROM tasks WHERE id = ?1", [task], |r| {
                r.get::<_, String>(0)
            })
            .map(|s| s == "done")
            .unwrap_or(false))
    })
}

/// The device that marks a repeating task done makes its next occurrence,
/// with the id every device would give it ([`occurrence_id`]), so two
/// devices marking it done offline make one task between them: the engine
/// turns the second one into nothing. Answers the new task's id.
pub(crate) fn next_occurrence(c: &Client, task: &str, was_done: bool) -> Result<Option<String>> {
    if was_done || !is_done(c, task)? {
        return Ok(None);
    }
    type R = (
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        i64,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        u32,
    );
    let row: R = c.with_store(|st| {
        Ok(st.conn().query_row(
            "SELECT space, post, title, owner, due, start, priority, labels, kind, parent, fields,
                    repeat, repeat_of, occurrence FROM tasks WHERE id = ?1",
            [task],
            |r| {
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
                    r.get(12)?,
                    r.get(13)?,
                ))
            },
        )?)
    })?;
    let (
        space,
        post,
        title,
        owner,
        due,
        start,
        priority,
        labels,
        kind,
        parent,
        fields,
        repeat,
        of,
        n,
    ) = row;
    let Some(rp) = repeat.and_then(|r| serde_json::from_str::<Repeat>(&r).ok()) else {
        return Ok(None);
    };
    let first = of.unwrap_or_else(|| task.to_string());
    let next = n + 1;
    let id = occurrence_id(&first, next);
    let base = due.unwrap_or_else(now_ms);
    let next_due = rp.next(base);
    if rp.until.is_some_and(|u| next_due > u) {
        return Ok(None);
    }
    let exists = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row("SELECT 1 FROM tasks WHERE id = ?1", [&id], |_| Ok(()))
            .is_ok())
    })?;
    if exists {
        return Ok(Some(id));
    }
    let op = Op::TaskSet {
        task: id.clone(),
        post,
        comment: None,
        title,
        owner,
        due: Some(next_due),
        status: TaskStatus::Todo,
        priority: priority.clamp(0, 3) as u8,
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        start: match (start, due) {
            (Some(s), Some(d)) => Some(s + (next_due - d)),
            _ => None,
        },
        milestone: None,
        depends_on: None,
        clear: vec![],
        estimate_minutes: None,
        work: TaskWork {
            fields: serde_json::from_str::<BTreeMap<String, Value>>(&fields)
                .ok()
                .filter(|f| !f.is_empty()),
            kind: (kind == "epic").then_some(blastfurnace_proto::projects::TaskKind::Epic),
            parent,
            repeat: Some(rp),
            repeat_of: Some(first),
            occurrence: Some(next),
            ..Default::default()
        },
    };
    c.submit_now(&space, op)?;
    Ok(Some(id))
}

fn field_row(c: &Client, id: &str) -> Result<(String, Value)> {
    c.with_store(|st| {
        st.conn()
            .query_row(
                "SELECT space, name, type, options, archived FROM field_defs WHERE id = ?1",
                [id],
                |x| {
                    Ok((
                        x.get::<_, String>(0)?,
                        json!({"name": x.get::<_, String>(1)?, "type": x.get::<_, String>(2)?,
                               "options": serde_json::from_str::<Value>(&x.get::<_, String>(3)?).unwrap_or(json!([])),
                               "archived": x.get::<_, bool>(4)?}),
                    ))
                },
            )
            .map_err(|_| anyhow!("not found: no such field"))
    })
}

fn strings(v: &Value, k: &str) -> Result<Option<Vec<String>>> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => Ok(Some(
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(|t| t.trim().to_string())
                        .with_context(|| format!("invalid: {k} is a list of strings"))
                })
                .collect::<Result<_>>()?,
        )),
        Some(x) => bail!("invalid: {k} is a list of strings, not {x}"),
    }
}

/// A sprint as the replica has it.
fn sprint_row(c: &Client, id: &str) -> Result<(String, Value)> {
    c.with_store(|st| {
        st.conn()
            .query_row(
                "SELECT space, name, start, end_at, goal, closed, archived FROM sprints WHERE id = ?1",
                [id],
                |x| {
                    Ok((
                        x.get::<_, String>(0)?,
                        json!({"name": x.get::<_, String>(1)?, "start": x.get::<_, i64>(2)?,
                               "end": x.get::<_, i64>(3)?, "goal": x.get::<_, String>(4)?,
                               "closed": x.get::<_, bool>(5)?, "archived": x.get::<_, bool>(6)?}),
                    ))
                },
            )
            .map_err(|_| anyhow!("not found: no such sprint"))
    })
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "sprints" => {
            let sess = c.require_session()?;
            let space = s(r, "space")?;
            let archived = r["archived"].as_bool().unwrap_or(false);
            c.with_store(|st| {
                Ok(serde_json::to_value(st.sprints(
                    &sess.account,
                    space,
                    archived,
                    now_ms(),
                )?)?)
            })
        }
        "sprint_save" => {
            let old = match os(r, "id") {
                Some(id) => Some((id.clone(), sprint_row(c, &id)?)),
                None => None,
            };
            let (id, space) = match &old {
                Some((id, (sp, _))) => (id.clone(), sp.clone()),
                None => (new_id("sp"), s(r, "space")?.to_string()),
            };
            let prev = old.as_ref().map(|o| o.1 .1.clone()).unwrap_or(Value::Null);
            let pick_ms = |k: &str, pk: &str| -> Result<i64> {
                match ms(r, k)? {
                    Some(v) => Ok(v),
                    None => prev[pk]
                        .as_i64()
                        .with_context(|| format!("invalid: a new sprint needs {k}")),
                }
            };
            let op = Op::SprintSet {
                sprint: id.clone(),
                name: match os(r, "name") {
                    Some(n) => n.trim().to_string(),
                    None => prev["name"]
                        .as_str()
                        .map(str::to_string)
                        .context("invalid: a new sprint needs a name")?,
                },
                start: pick_ms("start", "start")?,
                end: pick_ms("end", "end")?,
                goal: match r.get("goal") {
                    None => prev["goal"].as_str().unwrap_or("").to_string(),
                    Some(g) => g.as_str().unwrap_or("").trim().to_string(),
                },
                closed: prev["closed"].as_bool().unwrap_or(false),
                move_open_to: None,
                archived: r["archived"]
                    .as_bool()
                    .or(prev["archived"].as_bool())
                    .unwrap_or(false),
            };
            let mut out = c.submit_now(&space, op)?;
            out["sprint"] = json!(id);
            Ok(out)
        }
        "sprint_close" => {
            let id = s(r, "id")?;
            let (space, prev) = sprint_row(c, id)?;
            let reopen = r["reopen"].as_bool().unwrap_or(false);
            let op = Op::SprintSet {
                sprint: id.into(),
                name: prev["name"].as_str().unwrap_or("").into(),
                start: prev["start"].as_i64().unwrap_or(0),
                end: prev["end"].as_i64().unwrap_or(0),
                goal: prev["goal"].as_str().unwrap_or("").into(),
                closed: !reopen,
                move_open_to: if reopen { None } else { os(r, "move_open_to") },
                archived: prev["archived"].as_bool().unwrap_or(false),
            };
            let mut out = c.submit_now(&space, op)?;
            out["sprint"] = json!(id);
            Ok(out)
        }
        "field_defs" => {
            let sess = c.require_session()?;
            let space = s(r, "space")?;
            let archived = r["archived"].as_bool().unwrap_or(false);
            c.with_store(|st| {
                Ok(serde_json::to_value(st.field_defs(
                    &sess.account,
                    space,
                    archived,
                )?)?)
            })
        }
        "field_def_save" | "field_def_delete" => {
            let delete = action == "field_def_delete";
            let old = match os(r, "id") {
                Some(id) => Some((id.clone(), field_row(c, &id)?)),
                None if delete => bail!("id is required"),
                None => None,
            };
            let (id, space) = match &old {
                Some((id, (sp, _))) => (id.clone(), sp.clone()),
                None => (new_id("fd"), s(r, "space")?.to_string()),
            };
            let prev = old.as_ref().map(|o| o.1 .1.clone()).unwrap_or(Value::Null);
            let ty = match os(r, "type") {
                Some(t) => t,
                None => prev["type"].as_str().map(str::to_string).context(
                    "invalid: a new field needs a type: text|number|date|select|multi|person|url",
                )?,
            };
            let field_type: FieldType = serde_json::from_value(json!(ty)).map_err(|_| {
                anyhow!("invalid: type is text, number, date, select, multi, person or url")
            })?;
            let op = Op::FieldDefSet {
                field: id.clone(),
                name: match os(r, "name") {
                    Some(n) => n.trim().to_string(),
                    None => prev["name"]
                        .as_str()
                        .map(str::to_string)
                        .context("invalid: a new field needs a name")?,
                },
                field_type,
                options: match strings(r, "options")? {
                    Some(o) => o,
                    None => serde_json::from_value(prev["options"].clone()).unwrap_or_default(),
                },
                archived: r["archived"]
                    .as_bool()
                    .or(prev["archived"].as_bool())
                    .unwrap_or(false),
                removed: delete,
            };
            let mut out = c.submit_now(&space, op)?;
            out["field"] = json!(id);
            Ok(out)
        }
        "task_fields_set" => {
            let task = s(r, "task")?;
            let Some(Value::Object(values)) = r.get("values") else {
                bail!("invalid: values is an object of field id to value (null removes one)");
            };
            let (space, mut op) = crate::actions::current_task(c, task)?;
            let current: String = c.with_store(|st| {
                Ok(st
                    .conn()
                    .query_row("SELECT fields FROM tasks WHERE id = ?1", [task], |x| {
                        x.get(0)
                    })?)
            })?;
            let mut all: BTreeMap<String, Value> =
                serde_json::from_str(&current).unwrap_or_default();
            for (k, v) in values {
                if v.is_null() {
                    all.remove(k);
                } else {
                    all.insert(k.clone(), v.clone());
                }
            }
            if let Op::TaskSet { work, .. } = &mut op {
                work.fields = Some(all);
            }
            let mut out = c.submit_now(&space, op)?;
            out["task"] = json!(task);
            Ok(out)
        }
        "status_defs" => {
            let sess = c.require_session()?;
            let space = s(r, "space")?;
            let archived = r["archived"].as_bool().unwrap_or(false);
            c.with_store(|st| {
                Ok(serde_json::to_value(st.status_defs(
                    &sess.account,
                    space,
                    archived,
                )?)?)
            })
        }
        "status_def_save" => {
            let old: Option<(String, String, Value)> = match os(r, "id") {
                Some(id) => {
                    let row = c.with_store(|st| {
                        st.conn()
                            .query_row(
                                "SELECT space, name, category, color, position, archived FROM status_defs WHERE id = ?1",
                                [&id],
                                |x| {
                                    Ok((
                                        x.get::<_, String>(0)?,
                                        json!({"name": x.get::<_, String>(1)?, "category": x.get::<_, String>(2)?,
                                               "color": x.get::<_, String>(3)?, "position": x.get::<_, i64>(4)?,
                                               "archived": x.get::<_, bool>(5)?}),
                                    ))
                                },
                            )
                            .map_err(|_| anyhow!("not found: no such status"))
                    })?;
                    Some((id, row.0, row.1))
                }
                None => None,
            };
            let (id, space, prev) = match old {
                Some((id, sp, p)) => (id, sp, p),
                None => (new_id("st"), s(r, "space")?.to_string(), Value::Null),
            };
            let cat = os(r, "category")
                .or_else(|| prev["category"].as_str().map(str::to_string))
                .context("invalid: a new status needs a category: todo|doing|done|cancelled")?;
            let op = Op::StatusDefSet {
                status: id.clone(),
                name: match os(r, "name") {
                    Some(n) => n.trim().to_string(),
                    None => prev["name"]
                        .as_str()
                        .map(str::to_string)
                        .context("invalid: a new status needs a name")?,
                },
                category: serde_json::from_value(json!(cat))
                    .map_err(|_| anyhow!("invalid: category is todo, doing, done or cancelled"))?,
                color: match r.get("color") {
                    None => prev["color"].as_str().unwrap_or("").to_string(),
                    Some(v) => v.as_str().unwrap_or("").trim().to_string(),
                },
                position: r["position"]
                    .as_i64()
                    .or(prev["position"].as_i64())
                    .unwrap_or(0),
                archived: r["archived"]
                    .as_bool()
                    .or(prev["archived"].as_bool())
                    .unwrap_or(false),
            };
            let mut out = c.submit_now(&space, op)?;
            out["status"] = json!(id);
            Ok(out)
        }
        "task_update" => {
            let task = s(r, "task")?;
            let (space, mut op) = crate::actions::current_task(c, task)?;
            if let Op::TaskSet { work, clear, .. } = &mut op {
                *work = work_of(r, clear)?;
            }
            if let Some(st) = os(r, "status") {
                set_status(c, &mut op, &st)?;
            }
            let was = is_done(c, task)?;
            let mut out = c.submit_now(&space, op)?;
            out["task"] = json!(task);
            if let Some(n) = next_occurrence(c, task, was)? {
                out["next"] = json!(n);
            }
            Ok(out)
        }
        other => bail!("unknown action {other:?}"),
    }
}
