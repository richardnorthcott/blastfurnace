// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A followed item's place in the project (Jira and Linear): its sprint,
//! epic or parent, custom fields and status become the space's sprints,
//! field and status definitions, and a task on the item's post (features
//! `sprints`, `epics`, `fields`), and its version or milestone one of the
//! space's (`tasks.versions`). Each tool's id is linked to ours, so
//! later syncs change the same sprint, field, status and task. The Smelter
//! places what it imports through here too.

use super::{Item, Pm, PmField, PmSprint, PmVersion, Tool};
use crate::forge::{clip, Ctx};
use anyhow::Result;
use blastfurnace_engine::Store;
use blastfurnace_proto::projects::{FieldType, TaskKind, TaskWork, MAX_TASK_FIELDS};
use blastfurnace_proto::{new_id, now_ms, Op, TaskStatus};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

const DAY: i64 = 86_400_000;

/// Whether @furnace may make sprints, fields and statuses in a space: it's
/// an agent there (or an admin), and the space isn't end-to-end encrypted.
pub(crate) fn can_define(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(s.space_e2ee(space)? != Some(true)
        && (s.role(space, account)?.as_deref() == Some("agent")
            || s.can(account, space, "manage.space")?))
}

/// Where a tool's ids are linked to ours, and what may be made.
pub(crate) struct Scope {
    /// This connection (or import) first, then the others that bring the
    /// same tool into the same space: a connection made after an import, or
    /// one for another team, goes on with the sprints, fields, statuses and
    /// tasks that are there.
    hooks: Vec<String>,
    /// Sprints, fields and statuses may be made ([`can_define`]). Without
    /// that, tasks keep what they would hold as labels.
    pub full: bool,
}

/// The link space an import uses (connections use their own id). Jira's ids
/// are only unique within a site; Linear's are unique everywhere.
pub(crate) fn import_hook(tool: Tool, base: &str, space: &str) -> String {
    let site = if tool == Tool::Jira { base } else { "" };
    format!("import:{}:{site}:{space}", tool.id())
}

impl Scope {
    pub(crate) fn of(cx: &Ctx, tool: Tool, base: &str) -> Result<Scope> {
        let mut hooks = vec![cx.hook.to_string()];
        let others: Vec<String> = cx
            .store
            .conn()
            .prepare(
                "SELECT id FROM srv_tongs WHERE tool = ?1 AND space = ?2
                   AND (?1 != 'jira' OR json_extract(config, '$.base') = ?3) ORDER BY created_at",
            )?
            .query_map(params![tool.id(), cx.space, base], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for h in others
            .into_iter()
            .chain([import_hook(tool, base, cx.space)])
        {
            if !hooks.contains(&h) {
                hooks.push(h);
            }
        }
        Ok(Scope {
            hooks,
            full: can_define(cx.store, cx.space, &cx.bot.account)?,
        })
    }

    /// Our id for a tool's id, without asking for a post behind it.
    pub(super) fn linked(&self, cx: &Ctx, kind: &str, key: &str) -> Result<Option<String>> {
        for h in &self.hooks {
            let id: Option<String> = cx
                .store
                .conn()
                .query_row(
                    "SELECT post FROM srv_forge_links WHERE hook = ?1 AND kind = ?2 AND key = ?3",
                    params![h, kind, key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = id {
                if h != cx.hook {
                    // Ours too, so it stays when the other connection goes.
                    cx.set_link(kind, key, &id, None)?;
                }
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// A sprint of ours, by the tool's id or the name an export file had.
    fn sprint(&self, cx: &Ctx, sp: &PmSprint) -> Result<Option<String>> {
        if let Some(id) = self.linked(cx, "tg_sprint", &sp.id)? {
            return Ok(Some(id));
        }
        match &sp.alias {
            Some(a) => self.linked(cx, "tg_sprint", a),
            None => Ok(None),
        }
    }
}

fn status_def(cx: &mut Ctx, scope: &Scope, pm: &Pm) -> Result<Option<String>> {
    if pm.status_id.is_empty() || pm.status_name.trim().is_empty() {
        return Ok(None);
    }
    let category: TaskStatus =
        serde_json::from_value(Value::String(pm.category.clone())).unwrap_or_default();
    let name = clip(pm.status_name.trim(), 40);
    let ours = scope.linked(cx, "tg_status", &pm.status_id)?;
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

/// Our sprint for the tool's, made or changed as needed; none when
/// someone here archived it.
fn sprint(cx: &mut Ctx, scope: &Scope, sp: &PmSprint) -> Result<Option<String>> {
    let ours = scope.sprint(cx, sp)?;
    let start = sp.start.unwrap_or_else(now_ms);
    let end = sp.end.filter(|e| *e > start).unwrap_or(start + 14 * DAY);
    // Sprints here last a year at most.
    let end = end.min(start + 365 * DAY);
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
        Some(id) => {
            let row: Option<(_, bool)> = cx
                .store
                .conn()
                .query_row(
                    "SELECT name, start, end_at, goal, closed, archived FROM sprints WHERE id = ?1",
                    [id],
                    |r| {
                        Ok((
                            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
                            r.get(5)?,
                        ))
                    },
                )
                .optional()?;
            if row.as_ref().is_some_and(|r| r.1) {
                return Ok(None);
            }
            row.map(|r| r.0)
        }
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
    }
    for key in [Some(&sp.id), sp.alias.as_ref()].into_iter().flatten() {
        if scope.linked(cx, "tg_sprint", key)?.is_none() {
            cx.set_link("tg_sprint", key, &id, None)?;
        }
    }
    Ok(Some(id))
}

/// Our version for the tool's, made or changed as needed; none when
/// someone here archived it.
///
/// It arrives `started`, so following a tool never takes tasks off
/// anyone's list by itself: an admin who wants a version's tasks put off
/// turns that off here, and it stays off. A release here stays too, until
/// the tool's own state changes.
fn version(cx: &mut Ctx, scope: &Scope, v: &PmVersion) -> Result<Option<String>> {
    let ours = scope.linked(cx, "tg_version", &v.id)?;
    type Row = (
        String,
        String,
        Option<i64>,
        Option<String>,
        bool,
        bool,
        bool,
    );
    let current: Option<Row> = match &ours {
        Some(id) => cx
            .store
            .conn()
            .query_row(
                "SELECT name, note, target, epic, started, released, archived
                 FROM project_versions WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?,
        None => None,
    };
    if current.as_ref().is_some_and(|c| c.6) || (current.is_none() && v.archived) {
        return Ok(None);
    }
    let epic = match &v.epic {
        Some(e) => scope.linked(cx, "tg_task", e)?,
        None => None,
    };
    let state = if v.released { "released" } else { "open" };
    let told = scope.linked(cx, "tg_version_state", &v.id)?;
    let released = match &current {
        Some(c) if told.as_deref() == Some(state) => c.5,
        _ => v.released,
    };
    let want: Row = (
        clip(v.name.trim(), 120),
        clip(v.note.trim(), 2000),
        v.target,
        // The project may not have been read yet: keep what we have.
        epic.or_else(|| current.as_ref().and_then(|c| c.3.clone())),
        current.as_ref().is_none_or(|c| c.4) && !released,
        released,
        v.archived,
    );
    let id = ours.unwrap_or_else(|| new_id("pv"));
    if current.as_ref() != Some(&want) {
        let (name, note, target, epic, started, released, archived) = want;
        cx.apply(Op::VersionSet {
            version: id.clone(),
            name,
            note,
            epic,
            target,
            started,
            released,
            // Open items stay in it until the tool says otherwise.
            move_open_to: None,
            unset_open: false,
            archived,
        })?;
    }
    cx.set_link("tg_version", &v.id, &id, None)?;
    if told.as_deref() != Some(state) {
        cx.set_link("tg_version_state", &v.id, state, None)?;
    }
    Ok((!v.archived).then_some(id))
}

/// Brings versions the tool has up to date; ones no item here has been
/// in are left out.
pub(super) fn versions(cx: &mut Ctx, scope: &Scope, all: &[PmVersion]) -> Result<()> {
    if scope.full {
        for v in all {
            if scope.linked(cx, "tg_version", &v.id)?.is_some() {
                version(cx, scope, v)?;
            }
        }
    }
    Ok(())
}

/// The version a synced task goes in: the tool's, unless someone here put
/// it in one of our own, which stays.
fn version_for(
    cx: &mut Ctx,
    scope: &Scope,
    task: &str,
    v: Option<&PmVersion>,
) -> Result<Option<String>> {
    let theirs = match v {
        Some(v) => version(cx, scope, v)?,
        None => None,
    };
    let now: Option<String> = cx
        .store
        .conn()
        .query_row("SELECT version FROM tasks WHERE id = ?1", [task], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    if let Some(id) = &now {
        let mut brought = false;
        for h in &scope.hooks {
            brought |= cx
                .store
                .conn()
                .prepare_cached(
                    "SELECT 1 FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_version' AND post = ?2",
                )?
                .exists([h, id])?;
        }
        if !brought {
            return Ok(now);
        }
    }
    Ok(theirs)
}

/// Brings sprints the tool changed up to date; ones no item here has been
/// in are left out.
pub(super) fn sprints(cx: &mut Ctx, scope: &Scope, changed: &[PmSprint]) -> Result<()> {
    if scope.full {
        for sp in changed {
            if scope.sprint(cx, sp)?.is_some() {
                sprint(cx, scope, sp)?;
            }
        }
    }
    Ok(())
}

/// The tool's ids of items still open in sprints the tool has closed and
/// we haven't yet. Closing ours sends its open tasks to the backlog, and
/// the tool may have moved them on without calling the items changed, so
/// the caller reads these again.
pub(super) fn left_open(cx: &Ctx, scope: &Scope, seen: &[PmSprint]) -> Result<Vec<String>> {
    let mut out = vec![];
    for sp in seen.iter().filter(|s| s.state == "closed") {
        let Some(id) = scope.sprint(cx, sp)? else {
            continue;
        };
        let keys: Vec<String> = cx
            .store
            .conn()
            .prepare(
                "SELECT l.key FROM srv_forge_links l JOIN tasks t ON t.id = l.post
                 JOIN sprints s ON s.id = t.sprint AND s.closed = 0
                 WHERE l.hook = ?1 AND l.kind = 'tg_task' AND l.key NOT LIKE 'key:%'
                   AND t.sprint = ?2 AND t.status IN ('todo', 'doing')",
            )?
            .query_map([cx.hook, &id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for k in keys {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    Ok(out)
}

/// Our field for each of the tool's, made or given new options as needed;
/// answers the values by our field ids.
fn fields(cx: &mut Ctx, scope: &Scope, list: &[PmField]) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for f in list.iter().take(MAX_TASK_FIELDS) {
        let ours = scope.linked(cx, "tg_field", &f.id)?;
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

/// Values of the space's own fields on a task, which a sync keeps: those
/// in no field the tool brought, and that still fit.
fn own_values(cx: &Ctx, scope: &Scope, task: &str) -> Result<BTreeMap<String, Value>> {
    let c = cx.store.conn();
    let raw: Option<String> = c
        .query_row("SELECT fields FROM tasks WHERE id = ?1", [task], |r| {
            r.get(0)
        })
        .optional()?;
    let mut values: BTreeMap<String, Value> = raw
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default();
    let ids: Vec<String> = values.keys().cloned().collect();
    for id in ids {
        let mut brought = false;
        for h in &scope.hooks {
            brought |= c
                .prepare_cached(
                    "SELECT 1 FROM srv_forge_links WHERE hook = ?1 AND kind = 'tg_field' AND post = ?2",
                )?
                .exists([h, &id])?;
        }
        let def: Option<(String, String)> = c
            .query_row(
                "SELECT type, options FROM field_defs WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let fits = def.is_some_and(|(ty, options)| {
            let Ok(ty) = serde_json::from_value::<FieldType>(Value::String(ty)) else {
                return false;
            };
            let options: Vec<String> = serde_json::from_str(&options).unwrap_or_default();
            ty.check(&values[&id], &options).is_ok()
                && (ty != FieldType::Person
                    || values[&id]
                        .as_str()
                        .is_some_and(|a| matches!(cx.store.role(cx.space, a), Ok(Some(_)))))
        });
        if brought || !fits {
            values.remove(&id);
        }
    }
    Ok(values)
}

/// Whether `task` may go under `parent`: a task of this space, with no
/// loop (the tool may have turned two items around and told us of one).
fn can_hold(cx: &Ctx, parent: &str, task: &str) -> Result<bool> {
    let mut at = Some(parent.to_string());
    for n in 0..1000 {
        let Some(id) = at else { return Ok(true) };
        if id == task {
            return Ok(false);
        }
        let row: Option<(String, Option<String>)> = cx
            .store
            .conn()
            .query_row(
                "SELECT space, parent FROM tasks WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((space, up)) if space == cx.space => at = up,
            _ => return Ok(n > 0),
        }
    }
    Ok(false)
}

fn short(l: &str) -> String {
    clip(&l.split_whitespace().collect::<Vec<_>>().join(" "), 40)
}

/// What a space that can't have sprints and fields keeps as labels.
fn as_labels(
    tool: Tool,
    sprint: Option<&PmSprint>,
    version: Option<&PmVersion>,
    fields: &[PmField],
) -> Vec<String> {
    let mut out = vec![];
    if let Some(v) = version {
        let kind = if tool == Tool::Linear {
            "milestone"
        } else {
            "version"
        };
        out.push(short(&format!("{kind}:{}", v.name)));
    }
    if let Some(sp) = sprint {
        let kind = if tool == Tool::Linear {
            "cycle"
        } else {
            "sprint"
        };
        out.push(short(&format!("{kind}:{}", sp.name)));
    }
    for f in fields {
        let v = match &f.value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        out.push(short(&format!("{}:{v}", f.name.to_lowercase())));
    }
    out
}

/// What [`apply`] needs to know of an item beside its [`Pm`].
pub(crate) struct Placed<'a> {
    pub tool: Tool,
    /// The tool's id for it.
    pub id: &'a str,
    /// Its short name there (`ENG-12`).
    pub key: Option<&'a str>,
    pub title: &'a str,
    pub due: Option<&'a str>,
    pub labels: &'a [String],
}

/// Brings the item's task up to date.
pub(crate) fn apply(cx: &mut Ctx, scope: &Scope, post: &str, it: &Placed, pm: &Pm) -> Result<()> {
    // The task we made before; or one the post already has (imported by
    // the Smelter, say); or a new one.
    let task = match scope.linked(cx, "tg_task", it.id)? {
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
    // One parent: the first that is here. The others are kept as fields.
    let mut parent = None;
    let mut list = pm.fields.clone();
    for p in &pm.parents {
        if parent.is_none() {
            if let Some(t) = scope.linked(cx, "tg_task", &p.id)? {
                if can_hold(cx, &t, &task)? {
                    parent = Some(t);
                    continue;
                }
            }
        }
        list.extend(p.field.clone());
    }
    let mut labels: Vec<String> = it.labels.iter().map(|l| clip(l, 40)).collect();
    let (mut status_id, mut sp, mut values, mut ver) = (None, None, None, None);
    if scope.full {
        status_id = status_def(cx, scope, pm)?;
        if let Some(s) = &pm.sprint {
            sp = sprint(cx, scope, s)?;
        }
        ver = version_for(cx, scope, &task, pm.version.as_ref())?;
        let mut all = own_values(cx, scope, &task)?;
        for (k, v) in fields(cx, scope, &list)? {
            if all.len() < MAX_TASK_FIELDS || all.contains_key(&k) {
                all.insert(k, v);
            }
        }
        values = Some(all);
    } else {
        let more = as_labels(it.tool, pm.sprint.as_ref(), pm.version.as_ref(), &list);
        // Room for what the task would otherwise lose.
        labels.truncate(20usize.saturating_sub(more.len()));
        for l in more {
            if !labels.contains(&l) {
                labels.push(l);
            }
        }
    }
    labels.truncate(20);
    type Row = (
        (Option<String>, u8, Option<i64>),
        (String, String, String, String),
        (Option<String>, Option<String>, Option<String>),
        (String, String),
    );
    let old: Option<Row> = cx
        .store
        .conn()
        .query_row(
            "SELECT owner, priority, due, post, title, status, labels, sprint, status_id, parent, kind, fields
             FROM tasks WHERE id = ?1",
            [&task],
            |r| {
                Ok((
                    (r.get(0)?, r.get::<_, i64>(1)?.clamp(0, 3) as u8, r.get(2)?),
                    (r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?),
                    (r.get(7)?, r.get(8)?, r.get(9)?),
                    (r.get(10)?, r.get(11)?),
                ))
            },
        )
        .optional()?;
    let old_version: Option<String> = cx
        .store
        .conn()
        .query_row("SELECT version FROM tasks WHERE id = ?1", [&task], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    // Who it's for and how urgent stay as people here set them.
    let (owner, priority, old_due) = old.as_ref().map(|o| o.0.clone()).unwrap_or_default();
    let due = it.due.and_then(|d| super::noon_ms(d).ok());
    let due = if pm.due { due } else { due.or(old_due) };
    let status: TaskStatus =
        serde_json::from_value(Value::String(pm.category.clone())).unwrap_or_default();
    let kind = if pm.epic {
        TaskKind::Epic
    } else {
        TaskKind::Task
    };
    let title = clip(it.title, 290);
    // Nothing changed: no event.
    let same = old.as_ref().is_some_and(|(o, a, b, c)| {
        o.2 == due
            && a.0 == post
            && a.1 == title
            && Value::String(a.2.clone()) == serde_json::json!(status)
            && serde_json::from_str::<Vec<String>>(&a.3).is_ok_and(|l| l == labels)
            && (!scope.full || (b.0 == sp && b.1 == status_id && old_version == ver))
            && b.2 == parent
            && c.0 == kind.name()
            && values.as_ref().is_none_or(|v| {
                serde_json::from_str::<BTreeMap<String, Value>>(&c.1).is_ok_and(|x| x == *v)
            })
    });
    if !same {
        let mut clear = vec![];
        if sp.is_none() && scope.full {
            clear.push("sprint".to_string());
        }
        if ver.is_none() && scope.full {
            clear.push("version".to_string());
        }
        if parent.is_none() {
            clear.push("parent".to_string());
        }
        if status_id.is_none() && scope.full {
            clear.push("status_id".to_string());
        }
        cx.apply(Op::TaskSet {
            task: task.clone(),
            post: post.to_string(),
            comment: None,
            title,
            owner,
            due,
            status,
            priority,
            labels,
            start: None,
            milestone: None,
            depends_on: None,
            clear,
            estimate_minutes: None,
            work: TaskWork {
                sprint: sp,
                version: ver,
                status_id,
                fields: values,
                kind: Some(kind),
                parent,
                ..Default::default()
            },
        })?;
    }
    cx.set_link("tg_task", it.id, &task, None)?;
    if let Some(k) = it.key {
        // For children that name their parent by key (Jira's Epic Link, a
        // file's Parent issue).
        cx.set_link("tg_task", &format!("key:{k}"), &task, None)?;
    }
    Ok(())
}

/// Orders a batch so every item comes after the ones it belongs to.
/// `name` answers an item's id, key and [`Pm`].
pub(crate) fn parents_first<T>(
    items: &mut [T],
    name: impl Fn(&T) -> (String, Option<String>, Option<Pm>),
) {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut ups: Vec<Vec<String>> = vec![];
    for (i, it) in items.iter().enumerate() {
        let (id, key, pm) = name(it);
        if let Some(k) = key {
            at.insert(format!("key:{k}"), i);
        }
        at.insert(id, i);
        ups.push(
            pm.map(|p| p.parents.into_iter().map(|x| x.id).collect())
                .unwrap_or_default(),
        );
    }
    fn depth(
        i: usize,
        at: &HashMap<String, usize>,
        ups: &[Vec<String>],
        known: &mut HashMap<usize, usize>,
        on: &mut HashSet<usize>,
    ) -> usize {
        if let Some(d) = known.get(&i) {
            return *d;
        }
        // A loop, or a chain deeper than any tool allows: stop here.
        if on.len() > 200 || !on.insert(i) {
            return 0;
        }
        let d = ups[i]
            .iter()
            .filter_map(|p| at.get(p))
            .map(|p| depth(*p, at, ups, known, on) + 1)
            .max()
            .unwrap_or(0);
        on.remove(&i);
        known.insert(i, d);
        d
    }
    let mut known = HashMap::new();
    for i in 0..ups.len() {
        depth(i, &at, &ups, &mut known, &mut HashSet::new());
    }
    items.sort_by_cached_key(|it| at.get(&name(it).0).and_then(|i| known.get(i)).copied());
}

/// [`parents_first`] for the tools' items.
pub(super) fn sort(items: &mut [Item]) {
    parents_first(items, |i| {
        (i.id.clone(), i.key.clone(), i.pm.as_deref().cloned())
    });
}
