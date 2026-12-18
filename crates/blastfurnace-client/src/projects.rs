// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management actions: sprints (`sprints`). Everything here is a
//! signed op the engine checks on every replica; see
//! `docs/protocol/projects.md`.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_proto::projects::TaskWork;
use blastfurnace_proto::{new_id, now_ms, Op};
use serde_json::{json, Value};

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
    Ok(w)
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
        "task_update" => {
            let task = s(r, "task")?;
            let (space, mut op) = crate::actions::current_task(c, task)?;
            if let Op::TaskSet { work, clear, .. } = &mut op {
                *work = work_of(r, clear)?;
            }
            let mut out = c.submit_now(&space, op)?;
            out["task"] = json!(task);
            Ok(out)
        }
        other => bail!("unknown action {other:?}"),
    }
}
