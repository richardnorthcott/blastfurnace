// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Versions (milestones) of a project and putting tasks off until one
//! (feature `tasks.versions`). The rules are the engine's (`versions.rs`
//! there); this reads them and signs the ops.

use crate::actions::{ms_of, os, s};
use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::VersionRow;
use blastfurnace_proto::{new_id, now_ms, Op, TaskStatus};
use serde_json::{json, Value};

/// Every version of the space, archived ones too.
fn rows(c: &Client, space: &str) -> Result<Vec<VersionRow>> {
    let sess = c.require_session()?;
    c.with_store(|st| st.project_versions(&sess.account, space, true, now_ms()))
}

fn row(c: &Client, id: &str) -> Result<VersionRow> {
    let space: String = c.with_store(|st| {
        st.conn()
            .query_row(
                "SELECT space FROM project_versions WHERE id = ?1",
                [id],
                |x| x.get(0),
            )
            .map_err(|_| anyhow!("not found: no such version"))
    })?;
    rows(c, &space)?
        .into_iter()
        .find(|v| v.id == id)
        .context("not found: no such version")
}

/// The version as it is, as an op to change.
fn op_of(v: &VersionRow) -> Op {
    Op::VersionSet {
        version: v.id.clone(),
        name: v.name.clone(),
        note: v.note.clone(),
        epic: v.epic.clone(),
        target: v.target,
        started: v.started,
        released: v.state == "released",
        move_open_to: None,
        unset_open: false,
        archived: v.archived,
    }
}

/// A version by its id or its name, for a task: its epic's own versions
/// come before the space's.
fn find(c: &Client, space: &str, epic: Option<&str>, want: &str) -> Result<VersionRow> {
    let all = rows(c, space)?;
    if let Some(v) = all.iter().find(|v| v.id == want) {
        return Ok(v.clone());
    }
    let named = |e: Option<&str>| {
        all.iter().find(|v| {
            !v.archived
                && v.epic.as_deref() == e
                && v.name.trim().to_lowercase() == want.trim().to_lowercase()
        })
    };
    epic.and_then(|e| named(Some(e)))
        .or_else(|| named(None))
        .cloned()
        .with_context(|| format!("not found: no version {want}"))
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "project_versions" => {
            let sess = c.require_session()?;
            let space = s(r, "space")?;
            let archived = r["archived"].as_bool().unwrap_or(false);
            let mut out =
                c.with_store(|st| st.project_versions(&sess.account, space, archived, now_ms()))?;
            // An epic's own only; null for the space's own.
            match r.get("epic") {
                None => {}
                Some(Value::Null) => out.retain(|v| v.epic.is_none()),
                Some(e) => out.retain(|v| v.epic.as_deref() == e.as_str()),
            }
            Ok(serde_json::to_value(out)?)
        }
        "version_save" => {
            let old = os(r, "id").map(|id| row(c, &id)).transpose()?;
            let (space, mut op) = match &old {
                Some(v) => (v.space.clone(), op_of(v)),
                None => (
                    s(r, "space")?.to_string(),
                    Op::VersionSet {
                        version: new_id("pv"),
                        name: s(r, "name")
                            .context("invalid: a new version needs a name")?
                            .to_string(),
                        note: String::new(),
                        epic: None,
                        target: None,
                        started: false,
                        released: false,
                        move_open_to: None,
                        unset_open: false,
                        archived: false,
                    },
                ),
            };
            let Op::VersionSet {
                version,
                name,
                note,
                epic,
                target,
                started,
                archived,
                ..
            } = &mut op
            else {
                unreachable!()
            };
            if let Some(n) = os(r, "name") {
                *name = n.trim().to_string();
            }
            if let Some(n) = r.get("note") {
                *note = n.as_str().unwrap_or("").trim().to_string();
            }
            if let Some(e) = r.get("epic") {
                *epic = e.as_str().filter(|x| !x.is_empty()).map(str::to_string);
            }
            match r.get("target") {
                None => {}
                Some(Value::Null) => *target = None,
                Some(t) => {
                    *target = Some(ms_of(t).context("invalid: target is ms since 1970, or null")?)
                }
            }
            if let Some(b) = r["started"].as_bool() {
                *started = b;
            }
            if let Some(b) = r["archived"].as_bool() {
                *archived = b;
            }
            let id = version.clone();
            // Two of one name in a project couldn't be told apart.
            let (n, e) = (name.to_lowercase(), epic.clone());
            let twin = rows(c, &space)?
                .iter()
                .any(|v| v.id != id && !v.archived && v.epic == e && v.name.to_lowercase() == n);
            ensure!(
                !twin || *archived,
                "invalid: there is already a version called {name}"
            );
            let mut out = c.submit_now(&space, op)?;
            out["version"] = json!(id);
            Ok(out)
        }
        "version_release" => {
            let v = row(c, s(r, "id")?)?;
            let reopen = r["reopen"].as_bool().unwrap_or(false);
            let mut op = op_of(&v);
            let Op::VersionSet {
                released,
                started,
                move_open_to,
                unset_open,
                ..
            } = &mut op
            else {
                unreachable!()
            };
            ensure!(
                reopen || !*released,
                "invalid: {} is already released",
                v.name
            );
            *released = !reopen;
            if !reopen {
                *started = false;
                match r["open_tasks"].as_str().unwrap_or("next") {
                    // With no version after it, they stay and still show.
                    "next" => {
                        *move_open_to = c.with_store(|st| st.next_version(&v.space, &v.id))?
                    }
                    "none" => *unset_open = true,
                    "keep" => {}
                    to => *move_open_to = Some(find(c, &v.space, v.epic.as_deref(), to)?.id),
                }
            }
            let to = move_open_to.clone();
            let mut out = c.submit_now(&v.space, op)?;
            let after = row(c, &v.id)?;
            out["version"] = json!(v.id);
            out["moved_on"] = json!(after.moved_on);
            out["moved_to"] = json!(to);
            Ok(out)
        }
        "task_put_off" => {
            let task = s(r, "task")?;
            let (space, mut op) = crate::actions::current_task(c, task)?;
            let epic: Option<String> = c.with_store(|st| {
                Ok(st
                    .conn()
                    .query_row("SELECT parent FROM tasks WHERE id = ?1", [task], |x| {
                        x.get(0)
                    })?)
            })?;
            let v = find(c, &space, epic.as_deref(), s(r, "version")?)?;
            ensure!(
                v.state != "released" && !v.archived,
                "invalid: {} is already {}",
                v.name,
                if v.archived { "archived" } else { "released" }
            );
            if let Op::TaskSet {
                work,
                clear,
                status,
                ..
            } = &mut op
            {
                ensure!(
                    matches!(status, TaskStatus::Todo | TaskStatus::Doing),
                    "invalid: the task is finished"
                );
                work.version = Some(v.id.clone());
                if v.state == "waiting" {
                    // Nobody works on it for now: out of its sprint, and
                    // back to to do if it was under way.
                    clear.push("sprint".into());
                    if *status == TaskStatus::Doing {
                        *status = TaskStatus::Todo;
                        clear.push("status_id".into());
                    }
                }
            }
            let mut out = c.submit_now(&space, op)?;
            out["task"] = json!(task);
            out["version"] = json!(v.id);
            out["later"] = json!(c.with_store(|st| Ok(st.later_tasks(&space)?.contains(task)))?);
            Ok(out)
        }
        other => bail!("unknown action {other:?}"),
    }
}
