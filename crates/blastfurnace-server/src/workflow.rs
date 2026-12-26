// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Workflows: when something happens, if it matches, do these steps.
//!
//! A workflow belongs to a space and runs on the server as @furnace, so it
//! works while everyone's away. Triggers: a post, a comment, a reaction, a
//! task done, a list item changed, a schedule, an incoming webhook, by
//! hand, a Bellows nudge, a reminder coming due, a Bellows level changing,
//! or an intake form's response. Conditions check the event (`post.title contains outage`). Steps
//! comment, react, resolve or reopen, start a post, add a list item, assign
//! a task, ask an Apprentice (an agent run), or call a web address.
//!
//! Safety: only space admins make workflows; steps act only in the
//! workflow's space (and a space the maker also runs, for posts); events
//! written by @furnace never trigger a workflow, so workflows can't loop;
//! each workflow runs at most 60 times an hour; text going out passes the
//! prompt firewall.

use crate::{db, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, CommentKind, Event, Op, PostState, PostType, RunState};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_workflows(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    json TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    last_run_at INTEGER,
    hook_secret TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_workflow_runs(
    id TEXT PRIMARY KEY,
    workflow TEXT NOT NULL,
    at INTEGER NOT NULL,
    trigger TEXT NOT NULL,
    ok INTEGER NOT NULL,
    log TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_workflow_runs_w ON srv_workflow_runs(workflow, at);
CREATE TABLE IF NOT EXISTS srv_workflow_queue(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    space TEXT NOT NULL,
    trigger TEXT NOT NULL,
    json TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_workflow_queue_s ON srv_workflow_queue(space, trigger, id);
"#;

pub const TRIGGERS: &[&str] = &[
    "post",
    "comment",
    "reaction",
    "task_done",
    "list_item",
    "schedule",
    "webhook",
    "manual",
    "bellows_nudge",
    "reminder_due",
    "bellows_level",
    "form_submitted",
];
/// Triggers fed by the server itself (the Bellows, forms) through
/// [`enqueue`] rather than by the event log.
pub const QUEUED: &[&str] = &[
    "bellows_nudge",
    "reminder_due",
    "bellows_level",
    "form_submitted",
];
pub const STEPS: &[&str] = &[
    "comment",
    "react",
    "resolve",
    "reopen",
    "create_post",
    "add_list_item",
    "assign_task",
    "ask_agent",
    "call_url",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Condition {
    /// A dotted path into the event, e.g. post.title, author.handle, emoji.
    pub field: String,
    /// equals, not_equals, contains, not_contains, starts_with, matches, is_empty, not_empty
    #[serde(default = "contains")]
    pub op: String,
    #[serde(default)]
    pub value: String,
}

fn contains() -> String {
    "contains".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Trigger {
    pub on: String,
    /// For schedule: minutes between runs (at least 5)…
    #[serde(default)]
    pub every_minutes: Option<u64>,
    /// …or a daily time, "HH:MM" UTC.
    #[serde(default)]
    pub at: Option<String>,
    /// For form_submitted: only this form's responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Step {
    #[serde(rename = "do")]
    pub kind: String,
    /// The step's settings; text fields take {{event.paths}}.
    #[serde(flatten)]
    pub with: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Workflow {
    pub trigger: Trigger,
    #[serde(default)]
    pub when: Vec<Condition>,
    pub steps: Vec<Step>,
}

impl Workflow {
    pub fn check(&self) -> Result<()> {
        ensure!(
            TRIGGERS.contains(&self.trigger.on.as_str()),
            "a trigger is one of {}",
            TRIGGERS.join(", ")
        );
        if self.trigger.on == "schedule" {
            match (&self.trigger.every_minutes, &self.trigger.at) {
                (Some(m), _) => ensure!(*m >= 5, "schedules run at most every 5 minutes"),
                (None, Some(t)) => ensure!(hhmm(t).is_some(), "at is HH:MM (UTC)"),
                _ => bail!("a schedule needs every_minutes or at"),
            }
        }
        ensure!(
            self.trigger.form.is_none() || self.trigger.on == "form_submitted",
            "only a form_submitted trigger names a form"
        );
        ensure!(
            !self.steps.is_empty() && self.steps.len() <= 20,
            "1 to 20 steps"
        );
        ensure!(self.when.len() <= 20, "at most 20 conditions");
        for c in &self.when {
            ensure!(
                matches!(
                    c.op.as_str(),
                    "equals"
                        | "not_equals"
                        | "contains"
                        | "not_contains"
                        | "starts_with"
                        | "matches"
                        | "is_empty"
                        | "not_empty"
                ),
                "unknown condition {}",
                c.op
            );
            if c.op == "matches" {
                regex::Regex::new(&c.value)
                    .context("that pattern isn't a valid regular expression")?;
            }
        }
        for s in &self.steps {
            ensure!(
                STEPS.contains(&s.kind.as_str()),
                "a step is one of {}",
                STEPS.join(", ")
            );
            let has = |k: &str| {
                s.with
                    .get(k)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty())
            };
            match s.kind.as_str() {
                "comment" => ensure!(has("body"), "comment needs body"),
                "react" => ensure!(has("emoji"), "react needs emoji"),
                "create_post" => ensure!(has("title"), "create_post needs title"),
                "add_list_item" => ensure!(has("list"), "add_list_item needs list"),
                "assign_task" => ensure!(has("title"), "assign_task needs title"),
                "ask_agent" => ensure!(
                    has("agent") && has("prompt"),
                    "ask_agent needs agent and prompt"
                ),
                "call_url" => ensure!(
                    s.with
                        .get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|u| u.starts_with("https://")),
                    "call_url needs an https url"
                ),
                _ => {}
            }
        }
        Ok(())
    }
}

/// Whether a schedule is due now. A daily one that hasn't run yet first
/// runs at its next time after it was saved, not at once when today's
/// time has already gone.
fn schedule_due(tr: &Trigger, last: Option<i64>, saved: i64, now: i64) -> bool {
    match (&tr.every_minutes, &tr.at) {
        (Some(m), _) => last.is_none_or(|l| now - l >= *m as i64 * 60_000),
        (None, Some(t)) => {
            let mins = hhmm(t).unwrap_or(0);
            let today = now - now.rem_euclid(86_400_000) + mins * 60_000;
            now >= today && last.unwrap_or(saved) < today
        }
        _ => false,
    }
}

fn hhmm(t: &str) -> Option<i64> {
    let (h, m) = t.split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// Why a workflow's owner may no longer have it act for them, if so.
fn owner_lapsed(s: &Store, space: &str, owner: &str) -> Result<Option<String>> {
    let who: String = s
        .conn()
        .query_row("SELECT handle FROM accounts WHERE id = ?1", [owner], |r| {
            r.get(0)
        })
        .optional()?
        .map(|h: String| format!("@{h}"))
        .unwrap_or_else(|| "Its owner".into());
    let off: bool = s
        .conn()
        .query_row(
            "SELECT disabled FROM srv_accounts WHERE id = ?1",
            [owner],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .is_none_or(|d| d != 0);
    if off {
        return Ok(Some(format!("{who}'s account is turned off or gone")));
    }
    if !can_manage(s, space, owner)? {
        return Ok(Some(format!(
            "{who}, who owns it, can no longer manage the space"
        )));
    }
    Ok(None)
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn save(
    srv: &Server,
    s: &Store,
    actor: &str,
    id: Option<&str>,
    space: &str,
    name: &str,
    w: &Workflow,
    enabled: bool,
) -> Result<Value> {
    ensure!(
        can_manage(s, space, actor)?,
        "forbidden: space admins make workflows"
    );
    ensure!(
        s.role(space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it carries out the steps"
    );
    ensure!(
        !name.trim().is_empty() && name.len() <= 120,
        "give the workflow a name"
    );
    w.check()?;
    if let Some(f) = &w.trigger.form {
        let fsp: Option<String> = s
            .conn()
            .query_row("SELECT space FROM srv_forms WHERE id = ?1", [f], |r| {
                r.get(0)
            })
            .optional()?;
        ensure!(
            fsp.as_deref() == Some(space),
            "the trigger's form must be in the workflow's space"
        );
    }
    let now = now_ms();
    let id = match id {
        Some(id) => {
            let sp: String = s
                .conn()
                .query_row("SELECT space FROM srv_workflows WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?
                .context("not found")?;
            ensure!(sp == space, "a workflow stays in its space");
            s.conn().execute(
                // Whoever saves it owns it from now on: it acts on their
                // say, and stops when they can no longer manage the space.
                "UPDATE srv_workflows SET name = ?2, json = ?3, enabled = ?4, updated_at = ?5, created_by = ?6, paused_reason = NULL, paused_at = NULL WHERE id = ?1",
                params![id, name, serde_json::to_string(w)?, enabled, now, actor],
            )?;
            id.to_string()
        }
        None => {
            let id = new_id("wf");
            s.conn().execute(
                "INSERT INTO srv_workflows(id, space, name, json, enabled, created_by, updated_at, hook_secret) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, space, name, serde_json::to_string(w)?, enabled, actor, now, db::random_token()],
            )?;
            id
        }
    };
    db::audit(s, actor, "workflow_saved", &format!("{id} {name}"))?;
    Ok(
        json!({ "id": id, "webhook": (w.trigger.on == "webhook").then(|| format!("{}/v1/workflow-hook/{id}", srv.config.public_url.trim_end_matches('/'))) }),
    )
}

pub fn list(s: &Store, viewer: &str, space: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT w.id, w.space, sp.name, w.name, w.json, w.enabled, w.updated_at, w.last_run_at, w.hook_secret,
                (SELECT count(*) FROM srv_workflow_runs r WHERE r.workflow = w.id AND r.ok = 0 AND r.at > ?3)
         FROM srv_workflows w JOIN spaces sp ON sp.id = w.space
         JOIN members m ON m.space = w.space AND m.account = ?1
         WHERE (?2 IS NULL OR w.space = ?2) ORDER BY sp.name, w.name",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        bool,
        i64,
        Option<i64>,
        String,
        i64,
    )> = q
        .query_map(params![viewer, space, now_ms() - 86_400_000], |r| {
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
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, sp, spn, name, j, en, up, last, secret, failed) in rows {
        let admin = can_manage(s, &sp, viewer)?;
        let (by, reason, paused_at): (String, Option<String>, Option<i64>) = s.conn().query_row(
            "SELECT created_by, paused_reason, paused_at FROM srv_workflows WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let author = s
            .conn()
            .query_row(
                "SELECT handle, name FROM accounts WHERE id = ?1",
                [&by],
                |r| Ok(json!({"id": by, "handle": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?})),
            )
            .optional()?
            .unwrap_or_else(|| json!({"id": by}));
        out.push(json!({
            "author": author, "paused_reason": reason, "paused_at": paused_at,
            "id": id, "space": sp, "space_name": spn, "name": name, "workflow": serde_json::from_str::<Value>(&j)?, "enabled": en,
            "updated_at": up, "last_run_at": last, "failed_today": failed, "can_edit": admin,
            "hook_secret": if admin { Some(secret) } else { None },
        }));
    }
    Ok(json!(out))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let sp: String = s
        .conn()
        .query_row("SELECT space FROM srv_workflows WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found")?;
    ensure!(
        can_manage(s, &sp, actor)?,
        "forbidden: space admins remove workflows"
    );
    s.conn()
        .execute("DELETE FROM srv_workflows WHERE id = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_workflow_runs WHERE workflow = ?1", [id])?;
    db::audit(s, actor, "workflow_removed", id)?;
    Ok(())
}

pub fn runs(s: &Store, viewer: &str, id: &str) -> Result<Value> {
    let sp: String = s
        .conn()
        .query_row("SELECT space FROM srv_workflows WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found")?;
    ensure!(s.role(&sp, viewer)?.is_some(), "not found");
    let mut q = s.conn().prepare("SELECT at, trigger, ok, log FROM srv_workflow_runs WHERE workflow = ?1 ORDER BY at DESC LIMIT 50")?;
    let v: Vec<Value> = q
        .query_map([id], |r| Ok(json!({ "at": r.get::<_, i64>(0)?, "trigger": r.get::<_, String>(1)?, "ok": r.get::<_, bool>(2)?, "log": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or_default() })))?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

// MARK: Matching

/// Reads a dotted path from the event.
fn at_path<'a>(ev: &'a Value, path: &str) -> Option<&'a Value> {
    let mut v = ev;
    for p in path.split('.') {
        v = v.get(p)?;
    }
    Some(v)
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    }
}

fn cond_matches(c: &Condition, ev: &Value) -> bool {
    let have = text(at_path(ev, &c.field));
    let (h, want) = (have.to_lowercase(), c.value.to_lowercase());
    match c.op.as_str() {
        "equals" => h == want,
        "not_equals" => h != want,
        "contains" => h.contains(&want),
        "not_contains" => !h.contains(&want),
        "starts_with" => h.starts_with(&want),
        "matches" => regex::Regex::new(&c.value).is_ok_and(|r| r.is_match(&have)),
        "is_empty" => have.trim().is_empty(),
        "not_empty" => !have.trim().is_empty(),
        _ => false,
    }
}

pub fn matches(w: &Workflow, ev: &Value) -> bool {
    w.when.iter().all(|c| cond_matches(c, ev))
}

/// A form_submitted workflow that names a form fires only for that form.
fn form_ok(w: &Workflow, ev: &Value) -> bool {
    w.trigger
        .form
        .as_deref()
        .is_none_or(|f| ev["form"]["id"].as_str() == Some(f))
}

/// Fills {{path}} from the event.
pub fn render(t: &str, ev: &Value) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find("}}") {
            Some(j) => {
                out.push_str(&text(at_path(ev, after[..j].trim())));
                rest = &after[j + 2..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn person(s: &Store, account: &str) -> Value {
    s.person(account)
        .map(|p| json!({ "id": p.id, "handle": p.handle, "name": p.name, "agent": p.agent }))
        .unwrap_or(json!({ "id": account }))
}

pub(crate) fn post_ctx(s: &Store, post: &str) -> Value {
    s.conn()
        .query_row("SELECT id, title, body, post_type, state, author FROM posts WHERE id = ?1", [post], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "body": r.get::<_, String>(2)?, "type": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "author_id": r.get::<_, String>(5)?, "link": format!("blastfurnace://post/{}", r.get::<_, String>(0)?) }))
        })
        .unwrap_or(json!({ "id": post }))
}

/// The trigger name and context for one event, if it can trigger anything.
fn context(s: &Store, space: &str, author: &str, op: &Op) -> Option<(&'static str, Value)> {
    let base = |extra: Value| {
        let mut v = json!({ "space": { "id": space, "name": s.conn().query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| r.get::<_, String>(0)).unwrap_or_default() }, "author": person(s, author), "at": now_ms() });
        if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            for (k, x) in e {
                o.insert(k.clone(), x.clone());
            }
        }
        v
    };
    match op {
        Op::PostCreate { post, .. } => Some(("post", base(json!({ "post": post_ctx(s, post) })))),
        Op::CommentCreate {
            comment,
            post,
            body,
            ..
        } => Some((
            "comment",
            base(json!({ "post": post_ctx(s, post), "comment": { "id": comment, "body": body } })),
        )),
        Op::React {
            target,
            emoji,
            on: true,
        } => {
            let post = if target.starts_with("p_") {
                target.clone()
            } else {
                s.conn()
                    .query_row("SELECT post FROM comments WHERE id = ?1", [target], |r| {
                        r.get(0)
                    })
                    .unwrap_or_default()
            };
            Some((
                "reaction",
                base(json!({ "emoji": emoji, "target": target, "post": post_ctx(s, &post) })),
            ))
        }
        Op::TaskSet {
            task,
            post,
            title,
            status: blastfurnace_proto::TaskStatus::Done,
            ..
        } => Some((
            "task_done",
            base(json!({ "task": { "id": task, "title": title }, "post": post_ctx(s, post) })),
        )),
        Op::ListItemSet {
            item,
            list,
            values,
            removed: false,
            ..
        } => {
            let name: String = s
                .conn()
                .query_row("SELECT name FROM lists WHERE id = ?1", [list], |r| r.get(0))
                .unwrap_or_default();
            Some((
                "list_item",
                base(
                    json!({ "list": { "id": list, "name": name }, "item": { "id": item, "values": values } }),
                ),
            ))
        }
        _ => None,
    }
}

pub(crate) fn space_name(s: &Store, space: &str) -> String {
    s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get::<_, String>(0)
        })
        .unwrap_or_default()
}

/// Queues an event the event log doesn't carry (a Bellows nudge, a
/// reminder coming due, a Bellows level changing, a form's response) for
/// the workflows of `space`. A `post_id` in `extra` becomes the `post`.
pub fn enqueue(s: &Store, space: &str, trigger: &str, extra: Value) -> Result<()> {
    if space.is_empty() {
        return Ok(());
    }
    let mut v = json!({ "space": { "id": space, "name": space_name(s, space) }, "at": now_ms() });
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in e {
            if k == "post_id" {
                if let Some(p) = x.as_str() {
                    o.insert("post".into(), post_ctx(s, p));
                }
            } else {
                o.insert(k.clone(), x.clone());
            }
        }
    }
    s.conn().execute(
        "INSERT INTO srv_workflow_queue(space, trigger, json, at) VALUES (?1, ?2, ?3, ?4)",
        params![space, trigger, serde_json::to_string(&v)?, now_ms()],
    )?;
    Ok(())
}

// MARK: Running

struct Row {
    id: String,
    space: String,
    name: String,
    created_by: String,
    w: Workflow,
}

fn enabled(s: &Store, space: Option<&str>, on: &str) -> Result<Vec<Row>> {
    let mut q = s.conn().prepare("SELECT id, space, name, created_by, json FROM srv_workflows WHERE enabled = 1 AND (?1 IS NULL OR space = ?1)")?;
    let rows: Vec<(String, String, String, String, String)> = q
        .query_map(params![space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, space, name, created_by, j)| {
            serde_json::from_str::<Workflow>(&j).ok().map(|w| Row {
                id,
                space,
                name,
                created_by,
                w,
            })
        })
        .filter(|r| r.w.trigger.on == on)
        .collect())
}

impl Server {
    pub(crate) fn wf_apply(&self, s: &mut Store, space: &str, op: Op) -> Result<()> {
        let ev = Event::new(space, &self.bot.account, &self.bot.key.public().id(), op)
            .sign(&self.bot.key);
        let a = s.host_apply(&ev)?;
        // Which workflow wrote it, if one runs (feature `noise`).
        crate::everyday::noise::note_output(s, a.seq, space)?;
        Ok(())
    }

    /// Runs a workflow's steps for one event; returns the step log.
    fn run_steps(self: &Shared, row: &Row, ev: &Value) -> (bool, Vec<Value>) {
        let mut log = vec![];
        let mut ok = true;
        let post_of = |ev: &Value| ev["post"]["id"].as_str().map(str::to_string);
        for (i, st) in row.w.steps.iter().enumerate() {
            let f = |k: &str| {
                st.with
                    .get(k)
                    .and_then(Value::as_str)
                    .map(|t| render(t, ev))
                    .unwrap_or_default()
            };
            let r: Result<String> = (|| match st.kind.as_str() {
                "comment" => {
                    let post = post_of(ev).context("no post to comment on")?;
                    let body = self.with_store(|s| Ok(crate::guard::outbound(s, &f("body"))))?;
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::CommentCreate {
                                comment: new_id("c"),
                                post,
                                parent: None,
                                body,
                                comment_kind: CommentKind::Comment,
                                anchor: None,
                                card: None,
                            },
                        )
                    })?;
                    Ok("commented".into())
                }
                "react" => {
                    let target = ev["comment"]["id"]
                        .as_str()
                        .map(str::to_string)
                        .or(post_of(ev))
                        .context("nothing to react to")?;
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::React {
                                target,
                                emoji: f("emoji"),
                                on: true,
                            },
                        )
                    })?;
                    Ok("reacted".into())
                }
                "resolve" | "reopen" => {
                    let post = post_of(ev).context("no post")?;
                    let state = if st.kind == "resolve" {
                        PostState::Resolved
                    } else {
                        PostState::Open
                    };
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::PostSetState {
                                post,
                                state,
                                answer: None,
                            },
                        )
                    })?;
                    Ok(st.kind.clone())
                }
                "create_post" => {
                    let space = st
                        .with
                        .get("space")
                        .and_then(Value::as_str)
                        .unwrap_or(&row.space)
                        .to_string();
                    self.with_store(|s| {
                        ensure!(
                            space == row.space || can_manage(s, &space, &row.created_by)?,
                            "the workflow's maker doesn't run that space"
                        );
                        ensure!(
                            s.role(&space, &self.bot.account)?.is_some(),
                            "@furnace isn't in that space"
                        );
                        Ok(())
                    })?;
                    let post_type: PostType =
                        serde_json::from_value(json!(f("type"))).unwrap_or_default();
                    let (title, body) = self.with_store(|s| {
                        Ok((
                            crate::guard::outbound(s, &f("title")),
                            crate::guard::outbound(s, &f("body")),
                        ))
                    })?;
                    let id = new_id("p");
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &space,
                            Op::PostCreate {
                                post: id.clone(),
                                title: title.chars().take(290).collect(),
                                body,
                                post_type,
                                no_bump: false,
                                card: None,
                            },
                        )
                    })?;
                    Ok(format!("posted {id}"))
                }
                "add_list_item" => {
                    let list = f("list");
                    let mut values = std::collections::BTreeMap::new();
                    let lsp: String = self.with_store(|s| {
                        s.conn()
                            .query_row("SELECT space FROM lists WHERE id = ?1", [&list], |r| {
                                r.get(0)
                            })
                            .optional()?
                            .context("no such list")
                    })?;
                    ensure!(lsp == row.space, "the list must be in the workflow's space");
                    if let Some(Value::Object(m)) = st.with.get("values") {
                        for (k, v) in m {
                            values.insert(k.clone(), render(v.as_str().unwrap_or(""), ev));
                        }
                    }
                    let item = new_id("li");
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::ListItemSet {
                                item: item.clone(),
                                list,
                                values,
                                position: None,
                                removed: false,
                            },
                        )
                    })?;
                    Ok(format!("added {item}"))
                }
                "assign_task" => {
                    let post = post_of(ev).context("no post for the task")?;
                    let owner = match f("owner").trim_start_matches('@') {
                        "" => None,
                        h => Some(self.with_store(|s| {
                            Ok(s.account_by_handle(h)?.context("no such person")?.id)
                        })?),
                    };
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::TaskSet {
                                task: new_id("t"),
                                post,
                                comment: None,
                                title: f("title"),
                                owner,
                                due: None,
                                status: Default::default(),
                                priority: 0,
                                labels: vec![],
                                start: None,
                                milestone: None,
                                depends_on: None,
                                clear: vec![],
                                work: Default::default(),
                                estimate_minutes: None,
                            },
                        )
                    })?;
                    Ok("task made".into())
                }
                "ask_agent" => {
                    let handle = f("agent").trim_start_matches('@').to_string();
                    let (agent, node) = self.with_store(|s| {
                            let a = s.account_by_handle(&handle)?.context("no such agent")?;
                            ensure!(a.agent, "@{handle} isn't an agent");
                            let node: Option<String> = s
                                .conn()
                                .query_row("SELECT device FROM nodes WHERE space = ?1 AND accepting = 1 ORDER BY account = ?2 DESC, updated_at DESC LIMIT 1", params![row.space, self.bot.account], |r| r.get(0))
                                .optional()?;
                            Ok((a.id, node))
                        })?;
                    let node = node.context("no node is taking work in this space")?;
                    let comment = new_id("c");
                    let prompt =
                        self.with_store(|s| Ok(crate::guard::outbound(s, &f("prompt"))))?;
                    // With no post in the event (a schedule, a webhook), the
                    // workflow starts one for the agent to work in.
                    let post = match post_of(ev) {
                        Some(p) => p,
                        None => {
                            let p = new_id("p");
                            let title = match f("title") {
                                t if t.trim().is_empty() => row.name.clone(),
                                t => t,
                            };
                            let title =
                                self.with_store(|s| Ok(crate::guard::outbound(s, &title)))?;
                            self.with_store(|s| {
                                self.wf_apply(
                                    s,
                                    &row.space,
                                    Op::PostCreate {
                                        post: p.clone(),
                                        title,
                                        body: String::new(),
                                        post_type: PostType::Request,
                                        no_bump: false,
                                        card: None,
                                    },
                                )
                            })?;
                            p
                        }
                    };
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::CommentCreate {
                                comment: comment.clone(),
                                post: post.clone(),
                                parent: None,
                                body: format!("@{handle} {prompt}"),
                                comment_kind: CommentKind::Comment,
                                anchor: None,
                                card: None,
                            },
                        )?;
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::RunSet {
                                run: new_id("r"),
                                post,
                                request_comment: Some(comment),
                                agent,
                                state: RunState::Queued,
                                steps: vec![],
                                summary: Some(format!("Asked by the workflow “{}”", row.name)),
                                result_comment: None,
                                node: Some(node),
                            },
                        )
                    })?;
                    Ok(format!("asked @{handle}"))
                }
                "call_url" => {
                    let url = f("url");
                    let body = self.with_store(|s| Ok(crate::guard::outbound(s, &f("body"))))?;
                    let payload = json!({ "workflow": row.name, "event": ev, "text": body });
                    let (payload, lan) = self.with_store(|s| {
                        Ok((
                            crate::guard::outbound(s, &payload.to_string()),
                            crate::outbound::Lan::of(s),
                        ))
                    })?;
                    if let Ok(h) = tokio::runtime::Handle::try_current() {
                        h.spawn(async move {
                            // Never into the server's own network.
                            let _ = crate::outbound::post(
                                &url,
                                &[("content-type", "application/json".into())],
                                payload.into_bytes(),
                                Duration::from_secs(10),
                                &lan,
                            )
                            .await;
                        });
                    }
                    Ok("called".into())
                }
                other => bail!("unknown step {other}"),
            })();
            match r {
                Ok(m) => log.push(json!({ "step": i + 1, "do": st.kind, "ok": true, "result": m })),
                Err(e) => {
                    ok = false;
                    log.push(json!({ "step": i + 1, "do": st.kind, "ok": false, "error": format!("{e:#}") }));
                    break;
                }
            }
        }
        (ok, log)
    }

    fn fire(self: &Shared, row: &Row, trigger: &str, ev: &Value) -> Result<Value> {
        // A workflow acts on its owner's say: when they can no longer
        // manage the space (demoted, removed, account turned off), it is
        // turned off before it does anything, and the space's admins hear.
        if let Some(why) = self.with_store(|s| owner_lapsed(s, &row.space, &row.created_by))? {
            self.stop_lapsed(row, trigger, &why)?;
            return Ok(json!({ "skipped": why, "turned_off": true }));
        }
        let recent: i64 = self.with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT count(*) FROM srv_workflow_runs WHERE workflow = ?1 AND at > ?2",
                params![row.id, now_ms() - 3_600_000],
                |r| r.get(0),
            )?)
        })?;
        if recent >= 60 {
            return Ok(json!({ "skipped": "ran 60 times this hour" }));
        }
        let (ok, log) = crate::everyday::noise::as_workflow(&row.id, || self.run_steps(row, ev));
        self.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_workflow_runs(id, workflow, at, trigger, ok, log) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![new_id("wr"), row.id, now_ms(), trigger, ok, serde_json::to_string(&log)?],
            )?;
            s.conn().execute("UPDATE srv_workflows SET last_run_at = ?2 WHERE id = ?1", params![row.id, now_ms()])?;
            Ok(())
        })?;
        self.notify_pub();
        Ok(json!({ "ok": ok, "log": log }))
    }

    fn stop_lapsed(self: &Shared, row: &Row, trigger: &str, why: &str) -> Result<()> {
        let log = json!([{ "step": "owner", "ok": false, "error": why }]);
        self.with_store(|s| {
            let changed = s.conn().execute(
                "UPDATE srv_workflows SET enabled = 0, updated_at = ?2, paused_reason = 'author_cannot_manage', paused_at = ?2 WHERE id = ?1 AND enabled = 1",
                params![row.id, now_ms()],
            )?;
            s.conn().execute(
                "INSERT INTO srv_workflow_runs(id, workflow, at, trigger, ok, log) VALUES (?1, ?2, ?3, ?4, 0, ?5)",
                params![new_id("wr"), row.id, now_ms(), trigger, serde_json::to_string(&log)?],
            )?;
            if changed == 0 {
                return Ok(());
            }
            db::audit(s, &row.created_by, "workflow_owner_lapsed", &format!("{} {}", row.id, row.name))?;
            let admins: Vec<String> = s
                .conn()
                .prepare("SELECT account FROM members WHERE space = ?1 AND role IN ('owner', 'admin')")?
                .query_map([&row.space], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let space: String = s
                .conn()
                .query_row("SELECT name FROM spaces WHERE id = ?1", [&row.space], |r| r.get(0))
                .unwrap_or_default();
            for a in admins.iter().filter(|a| **a != self.bot.account) {
                let dm = self.bot_dm(s, a)?;
                self.wf_apply(
                    s,
                    &dm,
                    blastfurnace_proto::Op::PostCreate {
                        post: new_id("p"),
                        title: format!("Workflow \"{}\" in {space} was turned off", row.name),
                        body: format!(
                            "{why}, so it no longer runs on their say. An admin of the space can look it over and save it again to run it as themselves."
                        ),
                        post_type: blastfurnace_proto::PostType::Discussion,
                        no_bump: false,
                        card: None,
                    },
                )?;
            }
            Ok(())
        })?;
        self.notify_pub();
        Ok(())
    }

    /// Looks at new events and fires matching workflows.
    fn wf_events(self: &Shared, from: i64) -> Result<i64> {
        let rows: Vec<(i64, String, String, String)> = self.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT seq, space, author, json FROM events WHERE seq > ?1 ORDER BY seq LIMIT 500",
            )?;
            let v = q
                .query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })?;
        let mut last = from;
        for (seq, space, author, j) in rows {
            last = seq;
            if author == self.bot.account {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&j) else {
                continue;
            };
            let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
                continue;
            };
            let Some((on, ev)) = self
                .with_store(|s| Ok(context(s, &space, &author, &op)))
                .ok()
                .flatten()
            else {
                continue;
            };
            let flows = self.with_store(|s| enabled(s, Some(&space), on))?;
            for row in flows.iter().filter(|r| matches(&r.w, &ev)) {
                if let Err(e) = self.fire(row, on, &ev) {
                    crate::report!("workflow {}: {e:#}", row.id);
                }
            }
        }
        Ok(last)
    }

    /// Fires workflows for queued events (see [`enqueue`]); keeps a week of
    /// them for simulating.
    fn wf_queue(self: &Shared) -> Result<()> {
        let rows: Vec<(i64, String, String, String)> = self.with_store(|s| {
            let from: i64 = s
                .meta_get("workflow_queue")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut q = s.conn().prepare(
                "SELECT id, space, trigger, json FROM srv_workflow_queue WHERE id > ?1 ORDER BY id LIMIT 500",
            )?;
            let v = q
                .query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })?;
        for (id, space, on, j) in rows {
            if let Ok(ev) = serde_json::from_str::<Value>(&j) {
                let flows = self.with_store(|s| enabled(s, Some(&space), &on))?;
                for row in flows
                    .iter()
                    .filter(|r| form_ok(&r.w, &ev) && matches(&r.w, &ev))
                {
                    if let Err(e) = self.fire(row, &on, &ev) {
                        crate::report!("workflow {}: {e:#}", row.id);
                    }
                }
            }
            self.with_store(|s| s.meta_set("workflow_queue", &id.to_string()))?;
        }
        self.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_workflow_queue WHERE at < ?1",
                [now_ms() - 7 * 86_400_000],
            )?;
            Ok(())
        })
    }

    fn wf_schedules(self: &Shared) -> Result<()> {
        let flows = self.with_store(|s| enabled(s, None, "schedule"))?;
        let now = now_ms();
        for row in flows {
            let (last, saved): (Option<i64>, i64) = self.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT last_run_at, updated_at FROM srv_workflows WHERE id = ?1",
                    [&row.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })?;
            let due = schedule_due(&row.w.trigger, last, saved, now);
            if due {
                let ev = self.with_store(|s| {
                    let name: String = s
                        .conn()
                        .query_row("SELECT name FROM spaces WHERE id = ?1", [&row.space], |r| {
                            r.get(0)
                        })
                        .unwrap_or_default();
                    Ok(json!({ "space": { "id": row.space, "name": name }, "at": now }))
                })?;
                if let Err(e) = self.fire(&row, "schedule", &ev) {
                    crate::report!("workflow {}: {e:#}", row.id);
                }
            }
        }
        Ok(())
    }
}

/// Runs a workflow now, by hand or from its webhook, with an event you give.
pub fn run_now(
    srv: &Shared,
    id: &str,
    actor: Option<&str>,
    trigger: &str,
    input: Value,
) -> Result<Value> {
    let row = srv.with_store(|s| {
        let (space, name, created_by, j): (String, String, String, String) = s
            .conn()
            .query_row(
                "SELECT space, name, created_by, json FROM srv_workflows WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .context("not found")?;
        if let Some(a) = actor {
            ensure!(
                can_manage(s, &space, a)?,
                "forbidden: space admins run workflows by hand"
            );
        }
        Ok(Row {
            id: id.into(),
            space,
            name,
            created_by,
            w: serde_json::from_str(&j)?,
        })
    })?;
    let mut ev = srv.with_store(|s| {
        let name: String = s
            .conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [&row.space], |r| {
                r.get(0)
            })
            .unwrap_or_default();
        Ok(json!({ "space": { "id": row.space, "name": name }, "at": now_ms(), "input": input }))
    })?;
    if let Some(p) = ev["input"]["post"].as_str().map(str::to_string) {
        ev["post"] = srv.with_store(|s| Ok(post_ctx(s, &p)))?;
    }
    if !matches(&row.w, &ev) {
        return Ok(json!({ "skipped": "the conditions didn't match" }));
    }
    srv.fire(&row, trigger, &ev)
}

// MARK: Simulating

#[derive(Deserialize, Default)]
pub struct Simulate {
    /// A saved workflow…
    pub id: Option<String>,
    /// …or a draft one, in a space (with `id`, the draft replaces the
    /// saved one for this simulation).
    pub space: Option<String>,
    pub workflow: Option<Workflow>,
    /// The event to try; without one, the space's most recent event that
    /// fits the trigger.
    pub event: Option<Value>,
    /// A post to put in the event as `post`.
    pub post: Option<String>,
}

/// The space's most recent event that would reach this trigger.
fn recent(s: &Store, space: &str, w: &Workflow, bot: &str) -> Result<Option<Value>> {
    let on = w.trigger.on.as_str();
    if QUEUED.contains(&on) {
        let mut q = s.conn().prepare(
            "SELECT json FROM srv_workflow_queue WHERE space = ?1 AND trigger = ?2 ORDER BY id DESC LIMIT 200",
        )?;
        let rows: Vec<String> = q
            .query_map(params![space, on], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        return Ok(rows
            .iter()
            .filter_map(|j| serde_json::from_str::<Value>(j).ok())
            .find(|ev| form_ok(w, ev)));
    }
    if !matches!(
        on,
        "post" | "comment" | "reaction" | "task_done" | "list_item"
    ) {
        return Ok(None);
    }
    let mut q = s.conn().prepare(
        "SELECT author, json FROM events WHERE space = ?1 AND author != ?2 ORDER BY seq DESC LIMIT 500",
    )?;
    let rows: Vec<(String, String)> = q
        .query_map(params![space, bot], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (author, j) in rows {
        let Ok(v) = serde_json::from_str::<Value>(&j) else {
            continue;
        };
        let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
            continue;
        };
        if let Some((name, ev)) = context(s, space, &author, &op) {
            if name == on {
                return Ok(Some(ev));
            }
        }
    }
    Ok(None)
}

/// A step's settings with the event filled in, as they would be sent.
fn resolve(s: &Store, st: &Step, ev: &Value) -> Map<String, Value> {
    st.with
        .iter()
        .map(|(k, v)| {
            let r = match v {
                Value::String(t) => {
                    let t = render(t, ev);
                    json!(if matches!(k.as_str(), "body" | "title" | "prompt") {
                        crate::guard::outbound(s, &t)
                    } else {
                        t
                    })
                }
                Value::Object(m) => Value::Object(
                    m.iter()
                        .map(|(a, b)| (a.clone(), json!(render(b.as_str().unwrap_or(""), ev))))
                        .collect(),
                ),
                x => x.clone(),
            };
            (k.clone(), r)
        })
        .collect()
}

/// What a step would do with this event, or why it would fail.
fn preview(
    srv: &Server,
    s: &Store,
    space: &str,
    created_by: &str,
    st: &Step,
    with: &Map<String, Value>,
    ev: &Value,
) -> Result<String> {
    let f = |k: &str| {
        with.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let post = || -> Result<String> {
        ev["post"]["id"]
            .as_str()
            .map(str::to_string)
            .context("the event has no post")
    };
    Ok(match st.kind.as_str() {
        "comment" => format!("comment on {}", post()?),
        "react" => {
            let target = ev["comment"]["id"]
                .as_str()
                .map(str::to_string)
                .map_or_else(post, Ok)
                .context("nothing to react to")?;
            format!("react {} to {target}", f("emoji"))
        }
        "resolve" | "reopen" => format!("{} {}", st.kind, post()?),
        "create_post" => {
            let sp = st
                .with
                .get("space")
                .and_then(Value::as_str)
                .unwrap_or(space)
                .to_string();
            ensure!(
                sp == space || can_manage(s, &sp, created_by)?,
                "the workflow's maker doesn't run that space"
            );
            ensure!(
                s.role(&sp, &srv.bot.account)?.is_some(),
                "@furnace isn't in that space"
            );
            format!("post “{}” in {}", f("title"), space_name(s, &sp))
        }
        "add_list_item" => {
            let list = f("list");
            let lsp: String = s
                .conn()
                .query_row("SELECT space FROM lists WHERE id = ?1", [&list], |r| {
                    r.get(0)
                })
                .optional()?
                .context("no such list")?;
            ensure!(lsp == space, "the list must be in the workflow's space");
            format!("add an item to the list {list}")
        }
        "assign_task" => {
            let p = post()?;
            match f("owner").trim_start_matches('@') {
                "" => format!("add the task “{}” on {p}", f("title")),
                h => {
                    s.account_by_handle(h)?.context("no such person")?;
                    format!("add the task “{}” on {p} for @{h}", f("title"))
                }
            }
        }
        "ask_agent" => {
            let p = post().unwrap_or_else(|_| "a new post".into());
            let handle = f("agent").trim_start_matches('@').to_string();
            let a = s.account_by_handle(&handle)?.context("no such agent")?;
            ensure!(a.agent, "@{handle} isn't an agent");
            let node: Option<String> = s
                .conn()
                .query_row(
                    "SELECT device FROM nodes WHERE space = ?1 AND accepting = 1 LIMIT 1",
                    [space],
                    |r| r.get(0),
                )
                .optional()?;
            node.context("no node is taking work in this space")?;
            format!("ask @{handle} on {p}")
        }
        "call_url" => format!("POST the event to {}", f("url")),
        other => bail!("unknown step {other}"),
    })
}

/// Runs a workflow against an event without acting: which conditions
/// match, and which steps would run with what text.
pub fn simulate(srv: &Server, s: &Store, actor: &str, b: &Simulate) -> Result<Value> {
    let (id, space, name, created_by, saved, enabled) = match &b.id {
        Some(id) => {
            let (space, name, created_by, j, en): (String, String, String, String, bool) = s
                .conn()
                .query_row(
                    "SELECT space, name, created_by, json, enabled FROM srv_workflows WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?
                .context("not found")?;
            ensure!(s.role(&space, actor)?.is_some(), "not found");
            let w: Workflow = serde_json::from_str(&j)?;
            (Some(id.clone()), space, name, created_by, Some(w), en)
        }
        None => (
            None,
            b.space
                .clone()
                .context("give a workflow id, or a space and a workflow")?,
            "(draft)".to_string(),
            actor.to_string(),
            None,
            true,
        ),
    };
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins simulate workflows"
    );
    let w = b
        .workflow
        .clone()
        .or(saved)
        .context("give a workflow id, or a space and a workflow")?;
    w.check()?;
    let mut ev = json!({ "space": { "id": space, "name": space_name(s, &space) }, "at": now_ms() });
    let source = if let Some(e) = &b.event {
        let e = e.as_object().context("the event is an object")?;
        for (k, x) in e {
            ev[k] = x.clone();
        }
        "given"
    } else if b.post.is_some() {
        "post"
    } else {
        match recent(s, &space, &w, &srv.bot.account)? {
            Some(r) => {
                ev = r;
                "recent"
            }
            None => "none",
        }
    };
    let post = b
        .post
        .clone()
        .or_else(|| ev["post"].as_str().map(str::to_string))
        .or_else(|| ev["input"]["post"].as_str().map(str::to_string));
    if let Some(p) = post {
        let sp: Option<String> = s
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))
            .optional()?;
        ensure!(
            sp.as_deref() == Some(space.as_str()),
            "that post isn't in the workflow's space"
        );
        ev["post"] = post_ctx(s, &p);
    }
    let mut notes = vec![];
    match source {
        "none" => notes.push(format!(
            "no recent {} event in this space; tried an empty one",
            w.trigger.on
        )),
        "recent" => notes.push(format!("tried the most recent {} event", w.trigger.on)),
        _ => {}
    }
    if !enabled {
        notes.push("the workflow is switched off, so it wouldn't run on its own".into());
    }
    if let Some(id) = &id {
        let recent: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_workflow_runs WHERE workflow = ?1 AND at > ?2",
            params![id, now_ms() - 3_600_000],
            |r| r.get(0),
        )?;
        if recent >= 60 {
            notes.push("it ran 60 times this hour, so it would be skipped".into());
        }
    }
    if s.role(&space, &srv.bot.account)?.is_none() {
        notes.push("@furnace isn't in the space, so no step could act".into());
    }
    let conditions: Vec<Value> = w
        .when
        .iter()
        .map(|c| {
            json!({ "field": c.field, "op": c.op, "value": c.value, "have": text(at_path(&ev, &c.field)), "matched": cond_matches(c, &ev) })
        })
        .collect();
    let form_matched = form_ok(&w, &ev);
    if !form_matched {
        notes.push("the event is from another form".into());
    }
    let matched = form_matched && matches(&w, &ev);
    let mut failed = false;
    let mut steps = vec![];
    for (i, st) in w.steps.iter().enumerate() {
        let with = resolve(s, st, &ev);
        let mut v = json!({ "step": i + 1, "do": st.kind, "resolved": with });
        if !matched {
            v["would_run"] = json!(false);
            v["note"] = json!("the conditions don't match");
        } else if failed {
            v["would_run"] = json!(false);
            v["note"] = json!("an earlier step would fail, so this one wouldn't run");
        } else {
            match preview(srv, s, &space, &created_by, st, &with, &ev) {
                Ok(m) => {
                    v["would_run"] = json!(true);
                    v["would"] = json!(m);
                }
                Err(e) => {
                    failed = true;
                    v["would_run"] = json!(false);
                    v["error"] = json!(format!("{e:#}"));
                }
            }
        }
        steps.push(v);
    }
    Ok(json!({
        "id": id, "name": name, "space": space, "trigger": w.trigger.on, "source": source, "event": ev,
        "matched": matched, "conditions": conditions, "steps": steps,
        "would_act": matched && !failed && enabled, "notes": notes,
    }))
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.stir.subscribe();
        let start = srv.with_store(|s| s.last_seq()).unwrap_or(0);
        let mut from = srv
            .with_store(|s| {
                Ok(s.meta_get("workflow_seq")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(start))
            })
            .unwrap_or(start);
        loop {
            let s2 = srv.clone();
            if let Ok(Ok(last)) = tokio::task::spawn_blocking(move || {
                let last = s2.wf_events(from)?;
                s2.wf_queue()?;
                s2.wf_schedules()?;
                s2.with_store(|s| s.meta_set("workflow_seq", &last.to_string()))?;
                Ok::<_, anyhow::Error>(last)
            })
            .await
            {
                from = last;
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/workflows", get(get_list).put(put_wf))
        .route(
            "/v1/workflows/{id}",
            get(get_runs).delete(del_wf).post(post_run),
        )
        .route("/v1/workflows/simulate", post(post_simulate))
        .route("/v1/workflow-hook/{id}", post(hook))
}

async fn post_simulate(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Simulate>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| simulate(&s2, s, &a.account, &b))).await?,
    ))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.space.as_deref()))).await?,
    ))
}

#[derive(Deserialize)]
struct PutWf {
    id: Option<String>,
    space: String,
    name: String,
    workflow: Workflow,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

async fn put_wf(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PutWf>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                save(
                    &s2,
                    s,
                    &a.account,
                    b.id.as_deref(),
                    &b.space,
                    &b.name,
                    &b.workflow,
                    b.enabled,
                )
            })
        })
        .await?,
    ))
}

async fn get_runs(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| runs(s, &a.account, &id))).await?,
    ))
}

async fn del_wf(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| remove(s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn post_run(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || run_now(&srv, &id, Some(&a.account), "manual", input)).await?,
    ))
}

/// An outside system starts a webhook workflow, signed as a space hook's
/// delivery is: the time in X-Blastfurnace-Timestamp, and the HMAC-SHA256 of
/// time, "." and body with the workflow's secret in X-Blastfurnace-Signature.
/// Each delivery starts it once.
async fn hook(
    State(srv): State<Shared>,
    Path(id): Path<String>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    let hv = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let (ts, sig) = (
        hv("x-blastfurnace-timestamp"),
        hv("x-blastfurnace-signature"),
    );
    let out = blocking(move || {
        ensure!(body.len() <= 256 * 1024, "too big");
        let taken = srv.with_store(|s| {
            let (sec, j): (String, String) = s
                .conn()
                .query_row(
                    "SELECT hook_secret, json FROM srv_workflows WHERE id = ?1 AND enabled = 1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .context("not found")?;
            let on = serde_json::from_str::<Workflow>(&j)?.trigger.on;
            ensure!(on == "webhook", "not found");
            crate::integrations::signed_once(s, &id, &sec, &ts, &sig, &body)
        })?;
        if let Err(e) = taken {
            return Ok(Err(e));
        }
        let input: Value = serde_json::from_slice(&body)
            .unwrap_or_else(|_| json!({ "text": String::from_utf8_lossy(&body) }));
        run_now(&srv, &id, None, "webhook", input).map(Ok)
    })
    .await??;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_daily_schedule_waits_for_its_next_time() {
        let tr: Trigger = serde_json::from_value(json!({"on": "schedule", "at": "00:00"})).unwrap();
        let day = 86_400_000;
        let midnight = 20_000 * day;
        // Saved at 09:00 UTC, after today's 00:00: not today.
        let saved = midnight + 9 * 3_600_000;
        assert!(!schedule_due(&tr, None, saved, saved + 60_000));
        // Tomorrow's 00:00 comes: due, then not again that day.
        assert!(schedule_due(&tr, None, saved, midnight + day + 1));
        assert!(!schedule_due(
            &tr,
            Some(midnight + day + 1),
            saved,
            midnight + day + 3_600_000
        ));
        // Saved before today's time: due today.
        let tr9: Trigger =
            serde_json::from_value(json!({"on": "schedule", "at": "09:00"})).unwrap();
        assert!(schedule_due(
            &tr9,
            None,
            midnight + 3_600_000,
            midnight + 9 * 3_600_000 + 1
        ));
        // Every N minutes is unchanged: the first run is at once.
        let every: Trigger =
            serde_json::from_value(json!({"on": "schedule", "every_minutes": 30})).unwrap();
        assert!(schedule_due(&every, None, saved, saved));
        assert!(!schedule_due(
            &every,
            Some(saved),
            saved,
            saved + 29 * 60_000
        ));
    }

    #[test]
    fn conditions_and_templates() {
        let w: Workflow = serde_json::from_value(json!({
            "trigger": {"on": "post"},
            "when": [{"field": "post.title", "op": "contains", "value": "OUTAGE"}, {"field": "author.agent", "op": "equals", "value": "false"}],
            "steps": [{"do": "comment", "body": "Paging on-call for {{post.title}} by {{author.name}}"}]
        }))
        .unwrap();
        w.check().unwrap();
        let ev = json!({"post": {"title": "Mail outage in Tokyo"}, "author": {"name": "Ken", "agent": false}});
        assert!(matches(&w, &ev));
        assert!(!matches(
            &w,
            &json!({"post": {"title": "Lunch"}, "author": {"agent": false}})
        ));
        assert_eq!(
            render(w.steps[0].with["body"].as_str().unwrap(), &ev),
            "Paging on-call for Mail outage in Tokyo by Ken"
        );
        let bad: Workflow = serde_json::from_value(json!({"trigger": {"on": "schedule", "every_minutes": 1}, "steps": [{"do": "react", "emoji": "x"}]})).unwrap();
        assert!(bad.check().is_err());
    }
}
