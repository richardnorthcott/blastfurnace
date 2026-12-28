// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Workflows: when something happens, if it matches, do these steps.
//!
//! A workflow belongs to a space and runs on the server as @furnace, so it
//! works while everyone's away. Triggers: a post, a comment, a reaction, a
//! task done, a list item changed, a schedule, an incoming webhook, by
//! hand, a Bellows nudge, a reminder coming due, a Bellows level changing,
//! an intake form's response, a new task, or a pull request that needs
//! something. Conditions check the event (`post.title contains outage`). Steps
//! comment, react, resolve or reopen, start a post, add a list item, assign
//! a task, ask an Apprentice (an agent run), call a web address, or merge
//! the pull request. Some steps wait for a person's yes ([`standing`]).
//!
//! Safety: only space admins make workflows; steps act only in the
//! workflow's space (and a space the maker also runs, for posts); events
//! written by @furnace never trigger a workflow, so workflows can't loop;
//! each workflow runs at most 60 times an hour; text going out passes the
//! prompt firewall.

use crate::{db, standing, Server, Shared};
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
    "task_new",
    "pull_request",
];
/// Triggers fed by the server itself (the Bellows, forms, forges) through
/// [`enqueue`] rather than by the event log.
pub const QUEUED: &[&str] = &[
    "bellows_nudge",
    "reminder_due",
    "bellows_level",
    "form_submitted",
    "pull_request",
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
    "merge",
];
const DAYS: &[&str] = &["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Trigger {
    pub on: String,
    /// For schedule: minutes between runs (at least 5)…
    #[serde(default)]
    pub every_minutes: Option<u64>,
    /// …or a time, "HH:MM", every day unless `days` or `month_day` says
    /// otherwise.
    #[serde(default)]
    pub at: Option<String>,
    /// The time zone of `at`, an IANA name such as `Asia/Tokyo` (UTC if
    /// absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Only on these days: mon, tue, wed, thu, fri, sat, sun.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<String>,
    /// Only on this day of the month (1 to 31; the last day in a shorter
    /// month).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month_day: Option<u32>,
    /// For pull_request: only these needs ([`standing::NEEDS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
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
    /// Standing work: the space's level says which steps wait for a yes
    /// ([`standing`]). Absent when saving keeps what it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<bool>,
    /// The most runs in 24 hours. Absent when saving keeps what it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_day: Option<u32>,
    /// The track it belongs to; the server's to set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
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
                (None, Some(t)) => ensure!(hhmm(t).is_some(), "at is HH:MM"),
                _ => bail!("a schedule needs every_minutes or at"),
            }
        }
        let tr = &self.trigger;
        if tr.by_calendar() {
            ensure!(
                tr.on == "schedule" && tr.at.is_some() && tr.every_minutes.is_none(),
                "days, month_day and time_zone go with a schedule's at"
            );
            ensure!(
                tr.days.is_empty() || tr.month_day.is_none(),
                "a schedule has days or month_day, not both"
            );
            ensure!(
                tr.days.iter().all(|d| DAYS.contains(&d.as_str())),
                "days are {}",
                DAYS.join(", ")
            );
            ensure!(
                tr.month_day.is_none_or(|d| (1..=31).contains(&d)),
                "month_day is 1 to 31"
            );
            if let Some(z) = &tr.time_zone {
                ensure!(
                    jiff::tz::TimeZone::get(z).is_ok(),
                    "time_zone is a name such as Asia/Tokyo"
                );
            }
        }
        ensure!(
            tr.needs.is_empty()
                || tr.on == "pull_request"
                    && tr
                        .needs
                        .iter()
                        .all(|n| standing::NEEDS.contains(&n.as_str())),
            "needs go with a pull_request trigger and are {}",
            standing::NEEDS.join(", ")
        );
        ensure!(
            self.max_per_day.is_none_or(|n| (1..=1440).contains(&n)),
            "max_per_day is 1 to 1440"
        );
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

impl Trigger {
    /// Whether it says more than "every day at this time, UTC".
    fn by_calendar(&self) -> bool {
        self.time_zone.is_some() || !self.days.is_empty() || self.month_day.is_some()
    }

    /// The last time before `now` a calendar schedule named, looking back a
    /// day: a server that was off longer than that doesn't catch up.
    fn last_time(&self, now: i64) -> Option<i64> {
        let mins = hhmm(self.at.as_deref()?)?;
        let tz = match &self.time_zone {
            Some(z) => jiff::tz::TimeZone::get(z).ok()?,
            None => jiff::tz::TimeZone::UTC,
        };
        let today = tz
            .to_datetime(jiff::Timestamp::from_millisecond(now).ok()?)
            .date();
        let time = jiff::civil::time((mins / 60) as i8, (mins % 60) as i8, 0, 0);
        for back in 0..2 {
            let d = today.checked_sub(jiff::Span::new().days(back)).ok()?;
            let day = DAYS[d.weekday().to_monday_zero_offset() as usize];
            let fits = (self.days.is_empty() || self.days.iter().any(|x| x == day))
                && self
                    .month_day
                    .is_none_or(|m| d.day() as u32 == m.min(d.days_in_month() as u32));
            if !fits {
                continue;
            }
            // A time the clocks skip becomes the one after the gap.
            let t = tz
                .to_ambiguous_timestamp(d.to_datetime(time))
                .compatible()
                .ok()?
                .as_millisecond();
            if t <= now {
                return (now - t < 86_400_000).then_some(t);
            }
        }
        None
    }
}

/// Whether a schedule is due now. A daily one that hasn't run yet first
/// runs at its next time after it was saved, not at once when today's
/// time has already gone.
fn schedule_due(tr: &Trigger, last: Option<i64>, saved: i64, now: i64) -> bool {
    match (&tr.every_minutes, &tr.at) {
        (Some(m), _) => last.is_none_or(|l| now - l >= *m as i64 * 60_000),
        (None, Some(_)) if tr.by_calendar() => tr
            .last_time(now)
            .is_some_and(|t| last.unwrap_or(saved).max(saved) < t),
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
pub(crate) fn owner_lapsed(s: &Store, space: &str, owner: &str) -> Result<Option<String>> {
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
    if crate::areas::limited(s, owner)? {
        return Ok(Some(format!(
            "{who}, who owns it, is limited to certain areas"
        )));
    }
    if !can_manage(s, space, owner)? {
        return Ok(Some(format!(
            "{who}, who owns it, can no longer manage the space"
        )));
    }
    Ok(None)
}

pub(crate) fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

/// Saves what a person sent. An app that doesn't know the newer settings
/// sends a workflow back without them: those keep what they were, so that
/// editing standing work there doesn't turn it loose.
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
    let mut w = w.clone();
    w.track = None;
    let old: Option<String> = match id {
        Some(id) => s
            .conn()
            .query_row(
                "SELECT json FROM srv_workflows WHERE id = ?1 AND space = ?2",
                [id, space],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    if let Some(o) = old.and_then(|j| serde_json::from_str::<Workflow>(&j).ok()) {
        w.track = o.track;
        w.standing = w.standing.or(o.standing);
        w.max_per_day = w.max_per_day.or(o.max_per_day);
        let (t, was) = (&mut w.trigger, o.trigger);
        if t.on == was.on && t.needs.is_empty() {
            t.needs = was.needs.clone();
        }
        if t.on == "schedule" && t.every_minutes.is_none() && !t.by_calendar() && was.by_calendar()
        {
            t.time_zone = was.time_zone;
            t.days = was.days;
            t.month_day = was.month_day;
        }
    }
    store(srv, s, actor, id, space, name, &w, enabled)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store(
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
    for t in ["srv_workflow_approvals", "srv_workflow_tries"] {
        s.conn()
            .execute(&format!("DELETE FROM {t} WHERE workflow = ?1"), [id])?;
    }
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

/// A form_submitted workflow that names a form fires only for that form, a
/// pull_request one that names needs only for those.
fn form_ok(w: &Workflow, ev: &Value) -> bool {
    let needs = &w.trigger.needs;
    if !needs.is_empty()
        && !needs
            .iter()
            .any(|n| ev["pull_request"]["need"].as_str() == Some(n))
    {
        return false;
    }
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

/// The trigger name and context for one event, made at `ts`, if it can
/// trigger anything.
fn context(
    s: &Store,
    space: &str,
    author: &str,
    ts: i64,
    op: &Op,
) -> Option<(&'static str, Value)> {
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
        Op::TaskSet { task, post, .. } => {
            // Only the event that made the task, not a change to it.
            let t = s
                .conn()
                .query_row(
                    "SELECT title, priority, labels, status, triage, owner FROM tasks WHERE id = ?1 AND created_at = ?2 AND created_by = ?3",
                    params![task, ts, author],
                    |r| {
                        let labels: String = r.get(2)?;
                        Ok(json!({
                            "id": task, "title": r.get::<_, String>(0)?, "priority": r.get::<_, i64>(1)?,
                            "labels": serde_json::from_str::<Value>(&labels).unwrap_or_default(),
                            "status": r.get::<_, String>(3)?, "triage": r.get::<_, bool>(4)?,
                            "owner": r.get::<_, Option<String>>(5)?.map(|o| person(s, &o)),
                        }))
                    },
                )
                .optional()
                .ok()??;
            Some((
                "task_new",
                base(json!({ "task": t, "post": post_ctx(s, post) })),
            ))
        }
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

    /// Runs a workflow's steps for one event, from step `from` (counted from
    /// 0); returns the step log. A step that waits for a person's yes ends
    /// it there; `yes` is who said it, for step `from` alone, and the commit
    /// they were shown.
    fn run_steps(
        self: &Shared,
        row: &Row,
        ev: &Value,
        run: &str,
        from: usize,
        yes: Option<(&str, Option<&str>)>,
    ) -> (bool, Vec<Value>) {
        let mut log = vec![];
        let mut ok = true;
        let post_of = |ev: &Value| ev["post"]["id"].as_str().map(str::to_string);
        for (i, st) in row.w.steps.iter().enumerate().skip(from) {
            if !crate::tools_down::up(self) {
                log.push(json!({ "step": i + 1, "do": st.kind, "ok": true, "result": "not done: tools are down" }));
                break;
            }
            // Stopped while it ran: nothing more is done.
            match self.with_store(|s| standing::settings(s, &row.space)) {
                Ok(st) if !st.stopped => {}
                Ok(_) => {
                    log.push(json!({ "step": i + 1, "do": st.kind, "ok": true, "result": "not done: workflows were stopped in this space" }));
                    break;
                }
                Err(e) => {
                    ok = false;
                    log.push(json!({ "step": i + 1, "do": st.kind, "ok": false, "error": format!("{e:#}") }));
                    break;
                }
            }
            let said = yes.filter(|_| i == from);
            if said.is_none() {
                match self.ask_first(row, ev, run, i) {
                    Ok(None) => {}
                    Ok(Some(id)) => {
                        log.push(json!({ "step": i + 1, "do": st.kind, "ok": true, "result": "waiting for a yes", "approval": id }));
                        break;
                    }
                    Err(e) => {
                        ok = false;
                        log.push(json!({ "step": i + 1, "do": st.kind, "ok": false, "error": format!("{e:#}") }));
                        break;
                    }
                }
            }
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
                    let asked = new_id("r");
                    self.with_store(|s| {
                        // Under the same lock as the stop, so that none slips past it.
                        ensure!(
                            !standing::settings(s, &row.space)?.stopped,
                            "workflows were stopped in this space"
                        );
                        standing::asked(s, &asked, &row.space)?;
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
                                run: asked,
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
                "merge" => {
                    let (who, head) = said.context("merging waits for a person's yes")?;
                    let head = head.context("no commit to merge")?;
                    let post = post_of(ev).context("no pull request")?;
                    self.with_store(|s| {
                        ensure!(
                            crate::forge_prs::is_ready(s, &post)?,
                            "it isn't ready any more; look at it again"
                        );
                        Ok(())
                    })?;
                    let method = match f("method") {
                        m if m.is_empty() => "merge".to_string(),
                        m => m,
                    };
                    tokio::runtime::Handle::try_current()?
                        .block_on(crate::forge_prs::merge_at(self, who, &post, &method, head))
                        .map_err(|e| anyhow::anyhow!(e.1))?;
                    Ok("merged".into())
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

    /// Puts step `i` to a person when it needs their yes; the question's id.
    fn ask_first(
        self: &Shared,
        row: &Row,
        ev: &Value,
        run: &str,
        i: usize,
    ) -> Result<Option<String>> {
        let st = &row.w.steps[i];
        let level = self
            .with_store(|s| standing::settings(s, &row.space))?
            .level;
        if !standing::asks_first(&level, &row.w, st, &row.space) {
            return Ok(None);
        }
        let (would, text) = self.with_store(|s| {
            let with = resolve(s, st, ev);
            let would = preview(self, s, &row.space, &row.created_by, st, &with, ev)?;
            Ok((would, shown(&with)))
        })?;
        // A merge is for the commit there is now, read as the owner.
        let head = match (st.kind.as_str(), ev["post"]["id"].as_str()) {
            ("merge", Some(p)) => Some(
                tokio::runtime::Handle::try_current()?
                    .block_on(crate::forge_prs::open_head(self, &row.created_by, p))
                    .map_err(|e| anyhow::anyhow!(e.1))?,
            ),
            _ => None,
        };
        self.with_store(|s| {
            standing::ask(
                self,
                s,
                &standing::Ask {
                    workflow: &row.id,
                    run,
                    space: &row.space,
                    owner: &row.created_by,
                    name: &row.name,
                    w: &row.w,
                    ev,
                    step: i,
                    would,
                    text,
                    head,
                },
            )
        })
        .map(Some)
    }

    /// Goes on with a run after a person's yes for step `step`, with the
    /// workflow and event as they were when it asked.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn go_on(
        self: &Shared,
        workflow: &str,
        run: &str,
        space: &str,
        name: &str,
        w: Workflow,
        ev: &Value,
        step: usize,
        yes: (&str, Option<&str>),
    ) -> Result<Value> {
        let row = Row {
            id: workflow.into(),
            space: space.into(),
            name: name.into(),
            created_by: self.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT created_by FROM srv_workflows WHERE id = ?1",
                    [workflow],
                    |r| r.get(0),
                )?)
            })?,
            w,
        };
        let (ok, log) = crate::everyday::noise::as_workflow(workflow, || {
            self.run_steps(&row, ev, run, step, Some(yes))
        });
        self.with_store(|s| add_log(s, run, ok, &log))?;
        Ok(json!({ "ok": ok, "log": log }))
    }

    fn fire(self: &Shared, row: &Row, trigger: &str, ev: &Value) -> Result<Value> {
        if !crate::tools_down::up(self) {
            return Ok(json!({ "skipped": "tools are down: all automated work is paused" }));
        }
        // A workflow acts on its owner's say: when they can no longer
        // manage the space (demoted, removed, account turned off), it is
        // turned off before it does anything, and the space's admins hear.
        if let Some(why) = self.with_store(|s| owner_lapsed(s, &row.space, &row.created_by))? {
            self.stop_lapsed(row, trigger, &why)?;
            return Ok(json!({ "skipped": why, "turned_off": true }));
        }
        if self
            .with_store(|s| standing::settings(s, &row.space))?
            .stopped
        {
            return Ok(json!({ "skipped": "workflows are stopped in this space" }));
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
        if let Some(max) = row.w.max_per_day {
            let today: i64 = self.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT count(*) FROM srv_workflow_runs WHERE workflow = ?1 AND at > ?2",
                    params![row.id, now_ms() - 86_400_000],
                    |r| r.get(0),
                )?)
            })?;
            if today >= i64::from(max) {
                return Ok(json!({ "skipped": format!("ran {max} times in 24 hours") }));
            }
        }
        if trigger == "pull_request" && row.w.standing == Some(true) {
            if let Some((why, tell)) = self.with_store(|s| standing::hold_pr(s, &row.id, ev))? {
                if let (true, Some(post)) = (tell, ev["post"]["id"].as_str()) {
                    self.with_store(|s| {
                        self.wf_apply(
                            s,
                            &row.space,
                            Op::CommentCreate {
                                comment: new_id("c"),
                                post: post.to_string(),
                                parent: None,
                                body: format!(
                                    "“{}” leaves this pull request to people now: {why}, and it still needs work.",
                                    row.name
                                ),
                                comment_kind: CommentKind::System,
                                anchor: None,
                                card: None,
                            },
                        )
                    })?;
                    self.notify_pub();
                }
                return Ok(json!({ "skipped": why }));
            }
        }
        let run = new_id("wr");
        let (ok, log) =
            crate::everyday::noise::as_workflow(&row.id, || self.run_steps(row, ev, &run, 0, None));
        self.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_workflow_runs(id, workflow, at, trigger, ok, log) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![run, row.id, now_ms(), trigger, ok, serde_json::to_string(&log)?],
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
            let Ok(v) = serde_json::from_str::<Value>(&j) else {
                continue;
            };
            let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
                continue;
            };
            // @furnace's own events start nothing, except a task it made for
            // someone else (a form's response, an issue): never a workflow's.
            let ours = author == self.bot.account;
            if ours
                && (!matches!(op, Op::TaskSet { .. })
                    || self.with_store(|s| {
                        Ok(s.conn()
                            .prepare("SELECT 1 FROM srv_workflow_outputs WHERE seq = ?1")?
                            .exists([seq])?)
                    })?)
            {
                continue;
            }
            let ts = v["event"]["ts"].as_i64().unwrap_or(0);
            let Some((on, ev)) = self
                .with_store(|s| Ok(context(s, &space, &author, ts, &op)))
                .ok()
                .flatten()
            else {
                continue;
            };
            // A task an agent makes starts nothing, so that agents sorting
            // tasks can't set each other off.
            if on == "task_new" && !ours && ev["author"]["agent"] == true
                || ours && on != "task_new"
            {
                continue;
            }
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
        let down = self.with_store(|s| s.tools_down())?;
        if down.on {
            return Ok(());
        }
        let lifted = down.lifted_at.unwrap_or(0);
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
            // A time that passed while tools were down isn't made up for.
            let due = schedule_due(
                &row.w.trigger,
                last.map(|l| l.max(lifted)),
                saved.max(lifted),
                now,
            );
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
    srv.with_store(|s| s.tools_up())?;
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
        "post" | "comment" | "reaction" | "task_done" | "task_new" | "list_item"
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
        let ts = v["event"]["ts"].as_i64().unwrap_or(0);
        if let Some((name, ev)) = context(s, space, &author, ts, &op) {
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

/// A step's filled-in settings, for the person who is asked about it.
fn shown(with: &Map<String, Value>) -> String {
    with.iter()
        .map(|(k, v)| match v {
            Value::String(t) => format!("{k}: {t}"),
            x => format!("{k}: {x}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Adds to a run's log, as when a person answered.
pub(crate) fn add_log(s: &Store, run: &str, ok: bool, more: &[Value]) -> Result<()> {
    let old: Option<String> = s
        .conn()
        .query_row(
            "SELECT log FROM srv_workflow_runs WHERE id = ?1",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    let Some(old) = old else { return Ok(()) };
    let mut log: Vec<Value> = serde_json::from_str(&old).unwrap_or_default();
    log.extend(more.iter().cloned());
    s.conn().execute(
        "UPDATE srv_workflow_runs SET ok = ok AND ?2, log = ?3 WHERE id = ?1",
        params![run, ok, serde_json::to_string(&log)?],
    )?;
    Ok(())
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
        "merge" => {
            let p = post()?;
            let pr =
                crate::forge_flow::pr_of_post(s, &p)?.context("the post isn't a pull request's")?;
            ensure!(
                crate::forge_prs::is_ready(s, &p)?,
                "it isn't ready to merge"
            );
            format!("merge {}#{} “{}”", pr.repo, pr.number, pr.title)
        }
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
    let level = standing::settings(s, &space)?;
    if level.stopped {
        notes.push("workflows are stopped in this space, so it wouldn't run".into());
    }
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
                    v["asks_first"] = json!(standing::asks_first(&level.level, &w, st, &space));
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
        "would_act": matched && !failed && enabled && !level.stopped, "notes": notes,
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
                s2.with_store(|s| standing::tick(s, now_ms()))?;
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
    fn a_calendar_schedule_keeps_local_days_and_times() {
        let ms = |t: &str| t.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let tr = |v: Value| serde_json::from_value::<Trigger>(v).unwrap();
        // Friday 08:30 in Tokyo is Thursday 23:30 UTC.
        let fri = tr(
            json!({"on": "schedule", "at": "08:30", "days": ["fri"], "time_zone": "Asia/Tokyo"}),
        );
        let saved = ms("2026-12-28T00:00:00Z");
        let due = ms("2026-12-31T23:30:00Z");
        assert!(!schedule_due(&fri, None, saved, due - 1));
        assert!(schedule_due(&fri, None, saved, due));
        assert!(!schedule_due(&fri, Some(due), saved, due + 60_000));
        // Not the next day, but late the same day after the server was off.
        assert!(schedule_due(&fri, None, saved, due + 10 * 3_600_000));
        assert!(!schedule_due(&fri, None, saved, due + 25 * 3_600_000));
        // Saved after the time: next week.
        assert!(!schedule_due(&fri, None, due + 1, due + 60_000));
        // The 31st is the last day of a shorter month.
        let last = tr(json!({"on": "schedule", "at": "09:00", "month_day": 31}));
        assert!(schedule_due(&last, None, saved, ms("2027-02-28T09:00:00Z")));
        assert!(!schedule_due(
            &last,
            None,
            saved,
            ms("2027-02-27T09:00:00Z")
        ));
        // 02:30 doesn't exist in New York on 14 March 2027: 03:30 there.
        let gap = tr(json!({"on": "schedule", "at": "02:30", "time_zone": "America/New_York"}));
        let yesterday = ms("2027-03-13T07:30:00Z");
        assert!(!schedule_due(
            &gap,
            Some(yesterday),
            saved,
            ms("2027-03-14T07:29:00Z")
        ));
        assert!(schedule_due(
            &gap,
            Some(yesterday),
            saved,
            ms("2027-03-14T07:30:00Z")
        ));
        // What doesn't go together is refused.
        for t in [
            json!({"on": "schedule", "at": "09:00", "days": ["friday"]}),
            json!({"on": "schedule", "at": "09:00", "days": ["fri"], "month_day": 1}),
            json!({"on": "schedule", "at": "09:00", "month_day": 32}),
            json!({"on": "schedule", "at": "09:00", "time_zone": "Tokyo"}),
            json!({"on": "schedule", "every_minutes": 60, "days": ["fri"]}),
            json!({"on": "post", "needs": ["ready"]}),
        ] {
            let w: Workflow = serde_json::from_value(
                json!({"trigger": t, "steps": [{"do": "react", "emoji": "x"}]}),
            )
            .unwrap();
            assert!(w.check().is_err(), "{t}");
        }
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
