// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tongs: project-management tools as posts.
//!
//! A space admin connects Linear, Jira Cloud, Asana, Trello, monday.com,
//! ClickUp or Kintone with an API token and picks what to follow (a Linear
//! team, Jira project, Asana project, Trello board, monday board, ClickUp
//! list or Kintone app). Every few minutes the server asks the tool what changed:
//!
//! - each issue, task, card or item becomes a Request post with a card
//!   (`linear_issue`, `jira_issue`, `asana_task`, `trello_card`,
//!   `monday_item`, `clickup_task`, `kintone_record`): key, status, assignee, priority, due
//!   date, labels and link, with Comment, Status, Assign, Due and
//!   Close/Reopen buttons;
//! - a Jira or Linear issue, or a Kintone record, is also a task on its
//!   post, with its sprint or cycle, epic, parent, fields and status (`pm.rs`);
//! - its comments arrive as comments on the post;
//! - a change of status in the tool updates the card, and moving it to a
//!   done status resolves the post (back again reopens it).
//!
//! The buttons run `tool_action {post, do, …}`, which writes back to the
//! tool with the connection's token: comments (through the secret firewall),
//! a status (one of the tool's own, from `tool_statuses`), an assignee (from
//! `tool_people`) or a due date. Comments we send are remembered so they
//! don't come back as duplicates. Tokens stay in the server's encrypted
//! database and are never answered.
//!
//! Each tool's file is its API mapping; the posts, cards and links are here.
//! The `auth` in a connection's config is `token` today; OAuth can be added
//! as another kind with its tokens in the same secret.

use crate::forge::{clip, Ctx};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, Op, PostState, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub mod asana;
pub mod clickup;
pub mod jira;
pub mod kintone;
pub(crate) mod kintone_sync;
pub mod linear;
pub mod monday;
pub(crate) mod pm;
pub mod trello;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_tongs(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    tool TEXT NOT NULL,
    name TEXT NOT NULL,
    project TEXT NOT NULL,
    project_name TEXT NOT NULL,
    config TEXT NOT NULL DEFAULT '{}',
    secret TEXT NOT NULL DEFAULT '{}',
    meta TEXT NOT NULL DEFAULT '{}',
    cursor INTEGER,
    status TEXT NOT NULL,
    last_sync INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

const AGENT: &str = "Blastfurnace (https://github.com/richardnorthcott/blastfurnace)";
/// Items read on a connection's first sync.
const FIRST: usize = 200;
/// Items whose comments are read in one sync, when the tool needs a call each.
const COMMENT_READS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Linear,
    Jira,
    Kintone,
    Asana,
    Trello,
    Monday,
    ClickUp,
}

impl Tool {
    pub const ALL: [Tool; 7] = [
        Tool::Asana,
        Tool::ClickUp,
        Tool::Jira,
        Tool::Kintone,
        Tool::Linear,
        Tool::Monday,
        Tool::Trello,
    ];

    pub fn parse(s: &str) -> Option<Tool> {
        Tool::ALL
            .into_iter()
            .find(|t| t.id() == s.trim().to_ascii_lowercase())
    }

    pub fn id(self) -> &'static str {
        match self {
            Tool::Linear => "linear",
            Tool::Jira => "jira",
            Tool::Kintone => "kintone",
            Tool::Asana => "asana",
            Tool::Trello => "trello",
            Tool::Monday => "monday",
            Tool::ClickUp => "clickup",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Linear => "Linear",
            Tool::Jira => "Jira",
            Tool::Kintone => "Kintone",
            Tool::Asana => "Asana",
            Tool::Trello => "Trello",
            Tool::Monday => "monday.com",
            Tool::ClickUp => "ClickUp",
        }
    }

    pub fn card_kind(self) -> &'static str {
        match self {
            Tool::Linear => "linear_issue",
            Tool::Jira => "jira_issue",
            Tool::Kintone => "kintone_record",
            Tool::Asana => "asana_task",
            Tool::Trello => "trello_card",
            Tool::Monday => "monday_item",
            Tool::ClickUp => "clickup_task",
        }
    }

    fn base(self) -> &'static str {
        match self {
            Tool::Linear => "https://api.linear.app/graphql",
            Tool::Jira | Tool::Kintone => "",
            Tool::Asana => "https://app.asana.com/api/1.0",
            Tool::Trello => "https://api.trello.com/1",
            Tool::Monday => "https://api.monday.com/v2",
            Tool::ClickUp => "https://api.clickup.com/api/v2",
        }
    }
}

/// An issue, task, card or item, as every tool's file maps it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub id: String,
    /// The tool's own short name for it, such as `ENG-12`.
    pub key: Option<String>,
    pub title: String,
    pub body: String,
    pub url: String,
    pub status: String,
    pub done: bool,
    pub assignees: Vec<String>,
    pub priority: Option<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    pub labels: Vec<String>,
    /// Milliseconds.
    pub updated: i64,
    /// Comments, when the tool gave them with the item.
    pub comments: Option<Vec<Comment>>,
    /// Sprint, epic, custom fields and status, for tools that have them
    /// (Jira and Linear): the item then also becomes a task.
    pub pm: Option<Box<Pm>>,
    /// Not an issue but what gathers them (a Linear project), kept as an
    /// epic. Its id is `project:` and the tool's; it has no buttons.
    pub group: bool,
    /// The version of the item the tool gave, to write back against
    /// (Kintone's revision).
    pub rev: Option<String>,
    /// What a Kintone record has beside this.
    pub record: Option<Box<kintone::Record>>,
}

/// How a [group](Item::group)'s id starts.
pub(crate) const GROUP: &str = "project:";

/// What a project tool says about an item's place in the project.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pm {
    /// The item is an epic.
    pub epic: bool,
    /// What it belongs to (a parent issue, an epic), the closest first. A
    /// task has one parent: the first of these that is here.
    pub parents: Vec<PmParent>,
    pub sprint: Option<PmSprint>,
    /// The version (Jira) or milestone (Linear) it's meant for.
    pub version: Option<PmVersion>,
    /// The tool's status id and name, and its category: todo, doing, done
    /// or cancelled. Without an id the task has the category alone.
    pub status_id: String,
    pub status_name: String,
    pub category: String,
    pub fields: Vec<PmField>,
    /// The item's due date is the tool's alone: without one there, the task
    /// has none. Otherwise a due date set here stays.
    pub due: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PmParent {
    /// The tool's id for it, or `key:` and its short name.
    pub id: String,
    /// The field that names it on the task when it isn't the task's parent.
    pub field: Option<PmField>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PmSprint {
    pub id: String,
    /// Another name for it, for sources that don't give its id (a CSV file).
    pub alias: Option<String>,
    pub name: String,
    /// active, closed or future.
    pub state: String,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub goal: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PmVersion {
    pub id: String,
    pub name: String,
    pub note: String,
    pub target: Option<i64>,
    pub released: bool,
    pub archived: bool,
    /// The tool's id for the project it's a version of, when that is an
    /// epic here; none for the whole space.
    pub epic: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PmField {
    /// The tool's field id.
    pub id: String,
    pub name: String,
    pub ty: blastfurnace_proto::projects::FieldType,
    pub value: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    /// The author's login name, and when (ms), where the tool's file reads
    /// them (Kintone's).
    pub login: String,
    pub created: i64,
}

/// A status, a person or a project: something to pick.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    /// A project's key, a person's email.
    pub extra: Option<String>,
    /// For statuses: whether it counts as finished.
    pub done: bool,
}

impl Choice {
    pub fn new(id: impl ToString, name: impl ToString) -> Choice {
        Choice {
            id: id.to_string(),
            name: name.to_string(),
            extra: None,
            done: false,
        }
    }

    fn json(&self) -> Value {
        let mut v = json!({"id": self.id, "name": self.name});
        if let Some(e) = &self.extra {
            v["extra"] = json!(e);
        }
        v
    }

    fn matches(&self, want: &str) -> bool {
        let w = want.trim();
        self.id == w
            || self.name.eq_ignore_ascii_case(w)
            || self
                .extra
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(w))
    }
}

/// The tool is limiting requests for longer than a call waits: when to
/// ask again (ms).
#[derive(Debug)]
struct Limited {
    tool: &'static str,
    until: i64,
}

impl std::fmt::Display for Limited {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} is limiting requests; trying again later", self.tool)
    }
}

impl std::error::Error for Limited {}

/// The longest one call waits for a limit to pass, and how often.
const LIMIT_WAIT_MS: i64 = 30_000;
const LIMIT_TRIES: u32 = 3;

/// Whether an answer says we ask too much: a 429, or a GraphQL error with
/// Linear's code for it (which some versions of the API send with a 400).
fn is_limited(status: u16, text: &str) -> bool {
    status == 429
        || (text.contains("RATELIMITED")
            && serde_json::from_str::<Value>(text).is_ok_and(|v| {
                v["errors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|e| e["extensions"]["code"] == "RATELIMITED")
            }))
}

/// How long a limited answer asks us to wait: `Retry-After` (seconds), else
/// when Linear's used-up budget fills again, else a little longer each try.
fn limit_wait(h: &HeaderMap, tries: u32, now: i64) -> i64 {
    let num = |k: &str| -> Option<i64> { h.get(k)?.to_str().ok()?.trim().parse().ok() };
    if let Some(s) = num("retry-after") {
        return s.clamp(0, 86_400) * 1000;
    }
    ["requests", "endpoint-requests", "complexity"]
        .iter()
        .filter(|k| num(&format!("x-ratelimit-{k}-remaining")).is_some_and(|n| n <= 0))
        .filter_map(|k| num(&format!("x-ratelimit-{k}-reset")))
        .max()
        .map(|t| (t - now).clamp(0, 86_400_000))
        .unwrap_or(2_000 << tries.min(4))
}

/// What a tool's file needs to call its API.
pub struct Api {
    pub tool: Tool,
    pub base: String,
    pub cfg: Value,
    pub sec: Value,
    /// The followed team, project, board or list.
    pub project: String,
    pub h: reqwest::Client,
    /// The item's version we last read, for a write ([`Item::rev`]).
    pub rev: Option<String>,
    /// Requests sent so far.
    pub calls: std::sync::atomic::AtomicU32,
}

impl Api {
    fn new(tool: Tool, cfg: Value, sec: Value, project: String) -> Result<Api> {
        let base = match cfg["base"].as_str() {
            Some(b) => b.trim_end_matches('/').to_string(),
            None => tool.base().to_string(),
        };
        ensure!(!base.is_empty(), "invalid: {} needs its site", tool.name());
        crate::hosting::guard_url(&base)?;
        let mut h = crate::hosting::fence(reqwest::Client::builder())
            .timeout(Duration::from_secs(60))
            .user_agent(AGENT);
        if tool == Tool::Kintone {
            // The token goes to the site it was given for, nowhere else.
            h = h.redirect(reqwest::redirect::Policy::none());
        }
        Ok(Api {
            tool,
            base,
            cfg,
            sec,
            project,
            h: h.build()?,
            rev: None,
            calls: Default::default(),
        })
    }

    pub fn token(&self) -> &str {
        self.sec["token"].as_str().unwrap_or("")
    }

    /// A request to `path` under the API's address, signed in.
    pub fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let url = if path.is_empty() {
            self.base.clone()
        } else {
            format!("{}{path}", self.base)
        };
        let rb = self.h.request(method, url);
        let t = self.token();
        match self.tool {
            Tool::Jira => rb.basic_auth(self.cfg["email"].as_str().unwrap_or(""), Some(t)),
            Tool::Kintone => rb.header("X-Cybozu-API-Token", t),
            Tool::Asana => rb.bearer_auth(t),
            Tool::Trello => rb.header(
                "Authorization",
                format!(
                    "OAuth oauth_consumer_key=\"{}\", oauth_token=\"{t}\"",
                    self.sec["key"].as_str().unwrap_or("")
                ),
            ),
            Tool::Monday => rb
                .header("Authorization", t)
                .header("API-Version", "2025-04"),
            Tool::Linear | Tool::ClickUp => rb.header("Authorization", t),
        }
    }

    /// Sends a request once. Errors never carry the address, which could
    /// hold a token.
    async fn once(&self, rb: &reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let name = self.tool.name();
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        rb.try_clone()
            .with_context(|| format!("{name}: that request can't be sent"))?
            .send()
            .await
            .map_err(|e| anyhow!("{name} didn't answer: {}", e.without_url()))
    }

    /// Waits out a limited answer, or gives up when that takes too long.
    async fn wait(&self, headers: &HeaderMap, tries: &mut u32) -> Result<()> {
        let wait = limit_wait(headers, *tries, now_ms());
        *tries += 1;
        if wait > LIMIT_WAIT_MS || *tries > LIMIT_TRIES {
            bail!(Limited {
                tool: self.tool.name(),
                until: now_ms() + wait,
            });
        }
        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
        Ok(())
    }

    /// Sends a request, waiting when the tool says it's too much; answers
    /// the status and the text.
    pub async fn answer(&self, rb: reqwest::RequestBuilder) -> Result<(u16, String)> {
        let mut tries = 0;
        loop {
            let r = self.once(&rb).await?;
            let status = r.status().as_u16();
            let headers = r.headers().clone();
            let text = r.text().await.unwrap_or_default();
            if !is_limited(status, &text) {
                return Ok((status, text));
            }
            self.wait(&headers, &mut tries).await?;
        }
    }

    /// The same, with the body still to be read (a file).
    pub async fn reply(&self, rb: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let mut tries = 0;
        loop {
            let r = self.once(&rb).await?;
            if r.status().as_u16() != 429 {
                return Ok(r);
            }
            self.wait(&r.headers().clone(), &mut tries).await?;
        }
    }

    /// Sends a request and reads its JSON answer, saying plainly what went
    /// wrong.
    pub async fn send(&self, rb: reqwest::RequestBuilder) -> Result<Value> {
        let name = self.tool.name();
        let (status, text) = self.answer(rb).await?;
        let status = reqwest::StatusCode::from_u16(status)?;
        match status.as_u16() {
            200..=299 => {}
            401 | 403 => bail!("{name} refused the token ({status}); check it, or make a new one"),
            404 => bail!("not found: {name} has no such item, or the token can't see it"),
            _ => bail!("{name} answered {status}: {}", clip(text.trim(), 200)),
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("{name} answered something odd"))
    }

    /// A GraphQL query (Linear, monday.com); answers `data`.
    pub async fn gql(&self, query: &str, vars: Value) -> Result<Value> {
        let v = self
            .send(
                self.req(reqwest::Method::POST, "")
                    .json(&json!({"query": query, "variables": vars})),
            )
            .await?;
        if let Some(e) = v["errors"].as_array().and_then(|e| e.first()) {
            let msg = e["message"].as_str().unwrap_or("an error");
            if msg.to_ascii_lowercase().contains("authenticat") {
                bail!("{} refused the token: {msg}", self.tool.name());
            }
            bail!("{} answered: {}", self.tool.name(), clip(msg, 200));
        }
        Ok(v["data"].clone())
    }

    pub async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.req(reqwest::Method::GET, path)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> Result<Value> {
        self.send(self.req(reqwest::Method::PUT, path).json(&body))
            .await
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.send(self.req(reqwest::Method::POST, path).json(&body))
            .await
    }
}

/// Calls the same function in the tool's own file.
macro_rules! each {
    ($a:expr, $f:ident ( $($arg:expr),* )) => {
        match $a.tool {
            Tool::Linear => linear::$f($a, $($arg),*).await,
            Tool::Jira => jira::$f($a, $($arg),*).await,
            Tool::Kintone => kintone::$f($a, $($arg),*).await,
            Tool::Asana => asana::$f($a, $($arg),*).await,
            Tool::Trello => trello::$f($a, $($arg),*).await,
            Tool::Monday => monday::$f($a, $($arg),*).await,
            Tool::ClickUp => clickup::$f($a, $($arg),*).await,
        }
    };
}

// MARK: helpers for the tools' files

/// Milliseconds from an RFC 3339 time (or Jira's `+0000` form).
pub fn ms_of(t: &str) -> i64 {
    blastfurnace_proto::time::parse_rfc3339(t)
        .or_else(|| blastfurnace_proto::time::parse_offset(t, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .unwrap_or(0)
}

/// RFC 3339 for milliseconds.
pub fn iso_of(ms: i64) -> String {
    blastfurnace_proto::time::rfc3339_millis(ms)
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into())
}

/// The `YYYY-MM-DD` at the start of a date or time.
pub fn day_of(t: &str) -> Option<String> {
    let d = t.get(..10)?;
    blastfurnace_proto::time::parse_ymd(d)?;
    Some(d.to_string())
}

/// Milliseconds at noon UTC on a `YYYY-MM-DD` (so the day is right
/// everywhere a tool shows it).
pub fn noon_ms(day: &str) -> Result<i64> {
    let d = blastfurnace_proto::time::parse_ymd(day).context("invalid: due is YYYY-MM-DD")?;
    blastfurnace_proto::time::date_ms(d, 12).context("invalid date")
}

/// A string from a JSON string or number.
pub fn sid(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

pub fn opt(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Statuses that usually mean finished, for tools without a category.
pub fn done_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "done" | "complete" | "completed" | "closed" | "finished" | "shipped" | "resolved"
    )
}

// MARK: connections

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn safe_base(u: &str) -> bool {
    cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:")
}

#[derive(Debug, Default, Deserialize)]
pub struct AddReq {
    pub space: String,
    pub tool: String,
    #[serde(default)]
    pub name: Option<String>,
    /// The team, project, board or list: its id, key or name.
    #[serde(default)]
    pub project: Option<String>,
    pub token: String,
    /// Jira: the account's email.
    #[serde(default)]
    pub email: Option<String>,
    /// Jira or Kintone: the site, such as `acme.atlassian.net` or
    /// `acme.cybozu.com`.
    #[serde(default)]
    pub site: Option<String>,
    /// Trello: the API key the token belongs to.
    #[serde(default)]
    pub key: Option<String>,
    /// Kintone: which field is the title, body, assignee and due date.
    #[serde(default)]
    pub fields: Option<kintone::FieldMap>,
    /// Kintone: each status → `todo`, `doing`, `done` or `cancelled`.
    #[serde(default)]
    pub status_map: HashMap<String, String>,
    /// For tests: another API address (http://127.0.0.1 in debug builds).
    #[serde(default)]
    pub base: Option<String>,
}

/// The config and secret for a request to connect, checked.
fn config_of(req: &AddReq) -> Result<(Tool, Value, Value)> {
    let tool = Tool::parse(&req.tool).with_context(|| {
        format!(
            "invalid: tool is one of {}",
            Tool::ALL.map(|t| t.id()).join(", ")
        )
    })?;
    let token = req.token.trim();
    ensure!(
        !token.is_empty() && token.len() < 4096,
        "invalid: {} needs a token",
        tool.name()
    );
    let mut cfg = json!({"auth": "token"});
    let mut sec = json!({"token": token});
    if let Some(b) = &req.base {
        ensure!(safe_base(b), "invalid: base is only for tests");
        cfg["base"] = json!(b.trim_end_matches('/'));
    }
    match tool {
        Tool::Jira => {
            let email = req
                .email
                .as_deref()
                .map(str::trim)
                .filter(|e| e.contains('@'))
                .context("invalid: Jira needs the email of the account the API token belongs to")?;
            cfg["email"] = json!(email);
            if req.base.is_none() {
                let site = req
                    .site
                    .as_deref()
                    .context("invalid: Jira needs its site, such as acme.atlassian.net")?
                    .trim()
                    .trim_start_matches("https://")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                ensure!(
                    (site.ends_with(".atlassian.net") || site.ends_with(".jira.com"))
                        && site
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
                    "invalid: site is your Jira Cloud address, such as acme.atlassian.net"
                );
                cfg["base"] = json!(format!("https://{site}"));
            }
        }
        Tool::Kintone => {
            let site = req
                .site
                .as_deref()
                .context("invalid: Kintone needs its site, such as example.cybozu.com")?;
            let host = kintone::host_of(site)?;
            if req.base.is_none() {
                cfg["base"] = json!(format!("https://{host}"));
            }
            cfg["host"] = json!(host);
        }
        Tool::Trello => {
            let key = req
                .key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .context("invalid: Trello needs the API key as well as the token")?;
            sec["key"] = json!(key);
        }
        _ => {}
    }
    Ok((tool, cfg, sec))
}

fn check_space(srv: &Shared, space: &str, actor: &str, posting: bool) -> Result<()> {
    let (sp, a) = (space.to_string(), actor.to_string());
    srv.with_store(|s| {
        ensure!(
            can_manage(s, &sp, &a)?,
            "forbidden: space admins connect project tools"
        );
        ensure!(
            !posting || s.role(&sp, &srv.bot.account)?.is_some(),
            "add @furnace to the space as an agent first; it signs the tools' posts"
        );
        Ok(())
    })
}

/// The projects a token can see, to pick from; nothing is kept.
pub async fn projects(srv: &Shared, actor: &str, req: &AddReq) -> Result<Value> {
    check_space(srv, &req.space, actor, false)?;
    let (tool, cfg, sec) = config_of(req)?;
    if tool == Tool::Kintone {
        let (a, form) = kintone_sync::open(req).await?;
        let row = kintone_sync::row(srv, &req.space, &a, &form, None)?;
        return Ok(json!([row]));
    }
    let a = Api::new(tool, cfg, sec, String::new())?;
    let list: Vec<Choice> = each!(&a, projects())?;
    Ok(json!(list.iter().map(Choice::json).collect::<Vec<_>>()))
}

/// A project's whole history, read for an import (the Smelter).
pub(crate) struct History {
    pub tool: Tool,
    /// The API's address (for Jira, the site its ids belong to).
    pub base: String,
    pub project: Choice,
    pub people: Vec<Choice>,
    pub items: Vec<Item>,
    /// Items whose comments weren't read (over the limit).
    pub unread_comments: usize,
}

/// Items whose comments one import reads, at most.
const HISTORY_COMMENT_READS: usize = 5_000;

/// Every item of the project a token can see, with comments. The tools'
/// own clients are used with an `updated since 1970` window, which pages
/// further than a first sync does.
pub(crate) async fn history_with_token(req: &AddReq) -> Result<History> {
    let (tool, cfg, sec) = config_of(req)?;
    let want = req
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .context("invalid: say which project to import (project); tool_projects lists them")?;
    let mut a = Api::new(tool, cfg, sec, String::new())?;
    let list: Vec<Choice> = each!(&a, projects())?;
    let p = list
        .iter()
        .find(|c| c.matches(want))
        .with_context(|| {
            format!(
                "not found: no {} project {want} for that token",
                tool.name()
            )
        })?
        .clone();
    a.project = p.id.clone();
    history_of(&a, p).await
}

/// The same, with a connection's stored token: (its space, the history).
pub(crate) async fn history_of_connection(srv: &Shared, id: &str) -> Result<(String, History)> {
    let c = load(srv, id)?;
    let name: String = srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT project_name FROM srv_tongs WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default())
    })?;
    let p = Choice::new(&c.api.project, name);
    Ok((c.space.clone(), history_of(&c.api, p).await?))
}

async fn history_of(a: &Api, project: Choice) -> Result<History> {
    let mut items: Vec<Item> = each!(a, items(Some(1)))?;
    items.sort_by_key(|i| i.updated);
    pm::sort(&mut items);
    let people: Vec<Choice> = each!(a, people()).unwrap_or_default();
    let mut reads = 0;
    let mut unread = 0;
    for it in items.iter_mut() {
        if it.comments.is_none() {
            if reads < HISTORY_COMMENT_READS {
                reads += 1;
                let cs: Vec<Comment> = each!(a, comments(&it.id))?;
                it.comments = Some(cs);
            } else {
                unread += 1;
            }
        }
    }
    Ok(History {
        tool: a.tool,
        base: a.base.clone(),
        project,
        people,
        items,
        unread_comments: unread,
    })
}

/// Whether an item is already a post through a connection to this tool
/// (in any space): its post.
pub(crate) fn linked_post(s: &Store, tool: Tool, id: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT l.post FROM srv_forge_links l JOIN srv_tongs t ON t.id = l.hook
             JOIN posts p ON p.id = l.post AND p.deleted = 0
             WHERE l.kind = 'tg_item' AND l.key = ?1 AND t.tool = ?2 LIMIT 1",
            params![id, tool.id()],
            |r| r.get(0),
        )
        .optional()?)
}

pub async fn add(srv: &Shared, actor: &str, req: &AddReq) -> Result<Value> {
    check_space(srv, &req.space, actor, true)?;
    let (tool, cfg, sec) = config_of(req)?;
    let want = req
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .with_context(|| {
            format!(
                "invalid: say which {} to follow (project); tool_projects lists them",
                match tool {
                    Tool::Linear => "team",
                    Tool::Trello | Tool::Monday => "board",
                    Tool::ClickUp => "list",
                    Tool::Kintone => "app",
                    _ => "project",
                }
            )
        })?;
    let mut a = Api::new(tool, cfg, sec, String::new())?;
    let p = if tool == Tool::Kintone {
        let (app, form) = kintone_sync::open(req).await?;
        a = app;
        kintone_sync::settle(&mut a, &form, req.fields.as_ref(), &req.status_map)?;
        Choice::new(&a.project, &form.name)
    } else {
        let list: Vec<Choice> = each!(&a, projects())?;
        list.iter()
            .find(|c| c.matches(want))
            .with_context(|| {
                format!(
                    "not found: no {} project {want} for that token",
                    tool.name()
                )
            })?
            .clone()
    };
    a.project = p.id.clone();
    let id = new_id("tg");
    let name = req
        .name
        .clone()
        .unwrap_or_else(|| format!("{}: {}", tool.name(), p.name));
    let (sp, ac, id2) = (req.space.clone(), actor.to_string(), id.clone());
    let (cfg, sec) = (a.cfg.to_string(), a.sec.to_string());
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_tongs(id, space, tool, name, project, project_name, config, secret, status, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'connected', ?9, ?10)",
            params![id2, sp, tool.id(), clip(name.trim(), 80), p.id, clip(&p.name, 200), cfg, sec, ac, now_ms()],
        )?;
        db::audit(s, &ac, "tool_connected", &id2)?;
        Ok(())
    })?;
    // The first sync reads a lot; it runs on its own.
    let (srv2, id2) = (srv.clone(), id.clone());
    tokio::spawn(async move {
        if let Err(e) = sync(&srv2, &id2).await {
            record_error(&srv2, &id2, &e);
        }
    });
    Ok(json!({
        "id": id,
        "tool": tool.id(),
        "project": {"id": p.id, "name": p.name},
        "status": "connected",
    }))
}

pub fn list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT id, space, tool, name, project, project_name, status, last_sync, error, config FROM srv_tongs
             WHERE (?1 IS NULL OR space = ?1) ORDER BY created_at",
        )?
        .query_map([space], |r| {
            let cfg: Value = serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default();
            let mut v = json!({
                "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?,
                "tool": r.get::<_, String>(2)?, "name": r.get::<_, String>(3)?,
                "project": {"id": r.get::<_, String>(4)?, "name": r.get::<_, String>(5)?},
                "status": r.get::<_, String>(6)?, "last_sync": r.get::<_, Option<i64>>(7)?,
                "error": r.get::<_, Option<String>>(8)?,
            });
            if v["tool"] == Tool::Kintone.id() {
                v["site"] = cfg["host"].clone();
                v["fields"] = cfg["fields"].clone();
                v["status_map"] = cfg["status_map"].clone();
            }
            Ok(v)
        })?
        .collect::<Result<_, _>>()?;
    let admin = db::is_admin(s, account)?;
    let mut out = vec![];
    for v in rows {
        if admin
            || s.role(v["space"].as_str().unwrap_or(""), account)?
                .is_some()
        {
            out.push(v);
        }
    }
    Ok(json!(out))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM srv_tongs WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("no such tool connection")?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins disconnect project tools"
    );
    s.conn()
        .execute("DELETE FROM srv_tongs WHERE id = ?1", [id])?;
    db::audit(s, actor, "tool_disconnected", id)?;
    Ok(())
}

struct Conn {
    space: String,
    cursor: Option<i64>,
    meta: Value,
    api: Api,
}

fn load(srv: &Shared, id: &str) -> Result<Conn> {
    type Row = (String, String, String, String, String, String, Option<i64>);
    let row: Row = srv.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT space, tool, project, config, secret, meta, cursor FROM srv_tongs WHERE id = ?1",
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
            .optional()?
            .context("no such tool connection")
    })?;
    let (space, tool, project, cfg, sec, meta, cursor) = row;
    let tool = Tool::parse(&tool).context("unknown tool")?;
    Ok(Conn {
        space,
        cursor,
        meta: serde_json::from_str(&meta).unwrap_or_default(),
        api: Api::new(
            tool,
            serde_json::from_str(&cfg).unwrap_or_default(),
            serde_json::from_str(&sec).unwrap_or_default(),
            project,
        )?,
    })
}

fn record_error(srv: &Shared, id: &str, e: &anyhow::Error) {
    let msg = format!("{e:#}");
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_tongs SET error = ?2 WHERE id = ?1",
            params![id, clip(&msg, 300)],
        )?;
        Ok(())
    });
}

/// One sync or action at a time per connection, so a comment we send is
/// remembered before a sync could read it back.
fn lock_of(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Default::default);
    LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(id.to_string())
        .or_default()
        .clone()
}

// MARK: posts and cards

fn statuses_of(meta: &Value) -> Vec<Choice> {
    meta["statuses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| Choice {
            id: sid(&s["id"]),
            name: s["name"].as_str().unwrap_or("").to_string(),
            extra: None,
            done: s["done"].as_bool().unwrap_or(false),
        })
        .collect()
}

/// The card for an item. The Status button carries the tool's statuses when
/// they fit, so an app can offer them without asking.
pub fn card_for(tool: Tool, it: &Item, statuses: &[Choice]) -> Card {
    let mut fields = vec![];
    let mut add = |l: &str, v: String| {
        if !v.trim().is_empty() {
            fields.push(CardField {
                label: l.into(),
                value: clip(v.trim(), 300),
            })
        }
    };
    add("Key", it.key.clone().unwrap_or_default());
    add("Status", it.status.clone());
    add("Assignee", it.assignees.join(", "));
    add("Priority", it.priority.clone().unwrap_or_default());
    add("Due", it.due.clone().unwrap_or_default());
    add("Labels", it.labels.join(", "));
    add("Link", it.url.clone());
    for (l, v) in it.record.iter().flat_map(|r| r.card()) {
        add(&l, v);
    }
    let title = if it.title.trim().is_empty() {
        tool.name()
    } else {
        it.title.trim()
    };
    if it.group {
        return Card {
            kind: "linear_project".into(),
            title: clip(title, 200),
            fields,
            actions: vec![],
        };
    }
    let act = |id: &str, label: &str| CardAction {
        id: id.into(),
        label: label.into(),
        action: "tool_action".into(),
        params: json!({ "do": id }),
    };
    let mut status = act("status", "Status");
    // Where a record of Kintone's can go is its own.
    let statuses = it.record.as_ref().map_or(statuses, |r| &r.next);
    let list: Vec<Value> = statuses
        .iter()
        .map(|s| json!({"id": s.id, "name": s.name, "done": s.done}))
        .collect();
    if !list.is_empty() && json!(list).to_string().len() < 1_500 {
        status.params["statuses"] = json!(list);
    }
    let mut actions = vec![
        act("comment", "Comment"),
        status,
        act("assign", "Assign"),
        act("due", "Due date"),
    ];
    actions.push(if it.done {
        act("reopen", "Reopen")
    } else {
        act("close", "Close")
    });
    if let Some(r) = &it.record {
        actions.retain(|a| !r.without.contains(&a.id.as_str()));
    }
    Card {
        kind: tool.card_kind().into(),
        title: clip(title, 200),
        fields,
        actions,
    }
}

fn status_field(card: &Value) -> String {
    card["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["label"] == "Status")
        .and_then(|f| f["value"].as_str())
        .unwrap_or("")
        .to_string()
}

/// Turns items into posts and comments, or brings their posts up to date.
/// `quiet` leaves out the notes about changes (we made them ourselves).
/// `first` skips items already finished when we first see them. `changed`
/// is sprints the tool changed. Returns events applied, and what went wrong
/// with the tasks, if anything did: the posts don't wait for that.
#[allow(clippy::too_many_arguments)]
fn apply_items(
    s: &mut Store,
    bot: &db::Bot,
    id: &str,
    space: &str,
    tool: Tool,
    base: &str,
    mut items: Vec<Item>,
    changed: &[PmSprint],
    statuses: &[Choice],
    quiet: bool,
    first: bool,
) -> Result<(usize, Option<String>)> {
    let mut cx = Ctx {
        store: s,
        bot,
        hook: id,
        space,
        applied: vec![],
        woke: 0,
    };
    let tn = tool.name();
    let scope = pm::Scope::of(&cx, tool, base)?;
    let mut trouble: Option<String> = None;
    let mut failed = |what: &str, e: anyhow::Error| {
        trouble.get_or_insert_with(|| format!("{what}: {e:#}"));
    };
    if let Err(e) = pm::sprints(&mut cx, &scope, changed) {
        failed("sprints", e);
    }
    // Epics and parents first, so their children find them.
    pm::sort(&mut items);
    // A finished project is only brought for an issue that is in it.
    let mut wanted: HashSet<String> = HashSet::new();
    for it in items.iter().filter(|i| !i.group) {
        if !(first && it.done) || cx.link("tg_item", &it.id)?.is_some() {
            let ups = it.pm.iter().flat_map(|p| &p.parents);
            wanted.extend(ups.map(|p| p.id.clone()));
        }
    }
    if tool == Tool::Kintone {
        for it in &mut items {
            kintone_sync::clean(cx.store, it);
        }
    }
    for it in &items {
        let card = card_for(tool, it, statuses);
        let mut found = cx.link("tg_item", &it.id)?;
        if found.is_none() {
            // Imported before the tool was connected: carry on with that post.
            if let Some((post, _)) = crate::smelter::adopt(
                cx.store,
                tool.id(),
                "item",
                &it.id,
                // A Kintone record's number is another record's in the next app.
                it.key.as_deref().filter(|_| tool != Tool::Kintone),
                space,
            )? {
                cx.set_link("tg_item", &it.id, &post, None)?;
                found = Some(post);
            }
        }
        if found.is_none() && it.group && scope.linked(&cx, "tg_item", &it.id)?.is_some() {
            // A project of several teams, here through another of them.
            found = cx.link("tg_item", &it.id)?;
        }
        let post = match found {
            None => {
                if it.done
                    && if it.group {
                        !wanted.contains(&it.id)
                    } else {
                        first
                    }
                {
                    continue;
                }
                let post = cx.create(
                    "tg_item",
                    &it.id,
                    PostType::Request,
                    card.title.clone(),
                    it.body.clone(),
                    None,
                    Some(card),
                )?;
                if it.done {
                    cx.state(&post, PostState::Resolved)?;
                }
                // Comments from before we followed it are its history.
                post
            }
            Some(post) => {
                type Row = (String, String, Option<String>, String);
                let (title, body, old, state): Row = cx.store.conn().query_row(
                    "SELECT title, body, card, state FROM posts WHERE id = ?1",
                    [&post],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                let old: Value = old
                    .and_then(|o| serde_json::from_str(&o).ok())
                    .unwrap_or_default();
                let mut new = card.clone();
                for a in &mut new.actions {
                    a.params["post"] = json!(post);
                }
                let new_title = clip(&card.title, 290);
                let new_body = clip(&it.body, 60_000);
                let card_changed = serde_json::to_value(&new)? != old;
                let title = (title != new_title).then_some(new_title);
                let body = (body != new_body).then_some(new_body);
                if card_changed || title.is_some() || body.is_some() {
                    cx.apply(Op::PostEdit {
                        post: post.clone(),
                        title,
                        body,
                        card: card_changed.then_some(new),
                    })?;
                }
                let was = status_field(&old);
                if !quiet && !was.is_empty() && was != it.status && !it.status.is_empty() {
                    cx.note(&post, format!("Moved to {} in {tn} (was {was})", it.status))?;
                }
                let resolved = state == "resolved";
                if it.done && !resolved {
                    cx.state(&post, PostState::Resolved)?;
                } else if !it.done && resolved {
                    cx.state(&post, PostState::Open)?;
                }
                post
            }
        };
        if let Some(pm) = &it.pm {
            let placed = pm::Placed {
                tool,
                id: &it.id,
                key: it.key.as_deref(),
                title: &it.title,
                due: it.due.as_deref(),
                labels: &it.labels,
            };
            if let Err(e) = pm::apply(&mut cx, &scope, &post, &placed, pm) {
                if tool == Tool::Kintone {
                    // The reason can quote a value.
                    let e = anyhow!("its task couldn't be brought up to date");
                    failed(it.key.as_deref().unwrap_or("a record"), e);
                } else {
                    failed(it.key.as_deref().unwrap_or(&it.title), e);
                }
            }
        }
        if let Some(rev) = &it.rev {
            cx.set_link("tg_item", &it.id, &post, Some(rev))?;
        }
        bring_comments(&mut cx, tool, &post, it.comments.iter().flatten())?;
    }
    Ok((cx.applied.len(), trouble))
}

/// Posts the comments of an item that aren't here yet.
fn bring_comments<'a>(
    cx: &mut Ctx,
    tool: Tool,
    post: &str,
    comments: impl Iterator<Item = &'a Comment>,
) -> Result<()> {
    let tn = tool.name();
    for c in comments {
        if cx.link("tg_comment", &c.id)?.is_some() {
            continue;
        }
        // Kintone's comments have ids in its exports too, so the same words
        // under another record aren't taken for this one.
        let text = (tool != Tool::Kintone).then_some(c.body.as_str());
        if let Some((p, _)) =
            crate::smelter::adopt(cx.store, tool.id(), "comment", &c.id, text, cx.space)?
        {
            cx.set_link("tg_comment", &c.id, &p, None)?;
            continue;
        }
        let comment_kind = cx.comment_kind()?;
        cx.apply(Op::CommentCreate {
            comment: new_id("c"),
            post: post.to_string(),
            parent: None,
            body: clip(&format!("**{}** on {tn}:\n\n{}", c.author, c.body), 60_000),
            comment_kind,
            anchor: None,
            card: (tool == Tool::Kintone).then(kintone::comment_card),
        })?;
        cx.set_link("tg_comment", &c.id, post, None)?;
    }
    Ok(())
}

async fn apply(
    srv: &Shared,
    id: &str,
    c: &Conn,
    items: Vec<Item>,
    changed: Vec<PmSprint>,
    statuses: Vec<Choice>,
    first: bool,
) -> Result<(usize, Option<String>)> {
    if items.is_empty() && changed.is_empty() {
        return Ok((0, None));
    }
    let (srv2, id2, space, tool) = (srv.clone(), id.to_string(), c.space.clone(), c.api.tool);
    let base = c.api.base.clone();
    let (n, trouble) = blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            apply_items(
                s, bot, &id2, &space, tool, &base, items, &changed, &statuses, false, first,
            )
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    if n > 0 {
        srv.notify();
    }
    Ok((n, trouble))
}

/// Brings the versions followed items are in up to date.
async fn apply_versions(srv: &Shared, id: &str, c: &Conn, all: Vec<PmVersion>) -> Result<usize> {
    if all.is_empty() {
        return Ok(0);
    }
    let (srv2, id2, space, tool) = (srv.clone(), id.to_string(), c.space.clone(), c.api.tool);
    let base = c.api.base.clone();
    let n = blocking(move || {
        srv2.with_store(|s| {
            let mut cx = Ctx {
                store: s,
                bot: &srv2.bot,
                hook: &id2,
                space: &space,
                applied: vec![],
                woke: 0,
            };
            let scope = pm::Scope::of(&cx, tool, &base)?;
            pm::versions(&mut cx, &scope, &all)?;
            Ok(cx.applied.len())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    if n > 0 {
        srv.notify();
    }
    Ok(n)
}

/// The newest items, for a connection's first look; all of the projects
/// they're in.
fn newest(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by_key(|i| (!i.group, i.updated));
    let groups = items.iter().filter(|i| i.group).count();
    if items.len() - groups > FIRST {
        items.drain(groups..items.len() - FIRST);
    }
    items
}

/// Reads what changed in the tool since last time.
pub async fn sync(srv: &Shared, id: &str) -> Result<usize> {
    let lock = lock_of(id);
    let _g = lock.lock().await;
    let mut c = load(srv, id)?;
    if c.api.tool == Tool::Kintone {
        return kintone_sync::run(srv, id, c).await;
    }
    let started = now_ms();
    let statuses: Vec<Choice> = each!(&c.api, statuses())?;
    c.meta["statuses"] = json!(statuses
        .iter()
        .map(|s| json!({"id": s.id, "name": s.name, "done": s.done}))
        .collect::<Vec<_>>());
    // A little overlap, for clocks and slow writes on the tool's side.
    let since = c.cursor.map(|t| t - 3 * 60_000);
    let mut items: Vec<Item> = each!(&c.api, items(since))?;
    items.sort_by_key(|i| i.updated);
    if since.is_none() {
        items = newest(items);
    }
    let mut changed = vec![];
    if let (Tool::Linear, Some(t)) = (c.api.tool, since) {
        changed = linear::cycles(&c.api, t).await?;
        // A cycle that closed passes its open issues on.
        let left = left_behind(srv, id, &c, &items, &changed)?;
        items.extend(linear::items_by_id(&c.api, &left).await?);
    }
    // Comments, for tools that need a call per item; newest items first.
    let mut reads = 0;
    for it in items.iter_mut().rev() {
        if it.comments.is_none() && reads < COMMENT_READS {
            reads += 1;
            let cs: Vec<Comment> = each!(&c.api, comments(&it.id))?;
            it.comments = Some(cs);
        }
    }
    let (mut n, mut trouble) = apply(
        srv,
        id,
        &c,
        items,
        changed,
        statuses.clone(),
        since.is_none(),
    )
    .await?;
    if c.api.tool == Tool::Jira {
        let all = jira::versions(&c.api).await;
        match apply_versions(srv, id, &c, all).await {
            Ok(m) => n += m,
            Err(e) => trouble = trouble.or(Some(format!("versions: {e:#}"))),
        }
    }
    if matches!(c.api.tool, Tool::Jira | Tool::Linear) {
        let full = srv.with_store(|s| pm::can_define(s, &c.space, &srv.bot.account))?;
        // Followed before tasks came along, or while they were held back:
        // look again at what's current.
        if full && since.is_some() && c.meta["tasks"] != true {
            let again: Vec<Item> = each!(&c.api, items(None))?;
            let (m, t) = apply(srv, id, &c, newest(again), vec![], statuses, true).await?;
            n += m;
            trouble = trouble.or(t);
        }
        c.meta["tasks"] = json!(full);
        if !full {
            trouble = Some(
                "@furnace can't make sprints, fields and statuses in this space, so they are kept as labels; make it an agent of the space to have them"
                    .into(),
            );
        }
    }
    let meta = c.meta.to_string();
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_tongs SET cursor = ?2, meta = ?3, last_sync = ?4, error = ?5 WHERE id = ?1",
            params![id, started, meta, now_ms(), trouble.map(|t| clip(&t, 300))],
        )?;
        Ok(())
    })?;
    Ok(n)
}

/// Issues still open here in a cycle Linear has just closed, beside the
/// ones already read.
fn left_behind(
    srv: &Shared,
    id: &str,
    c: &Conn,
    items: &[Item],
    changed: &[PmSprint],
) -> Result<Vec<String>> {
    let in_items = items.iter().filter_map(|i| i.pm.as_ref()?.sprint.clone());
    let seen: Vec<PmSprint> = changed.iter().cloned().chain(in_items).collect();
    let mut left = srv.with_store(|s| {
        let cx = Ctx {
            store: s,
            bot: &srv.bot,
            hook: id,
            space: &c.space,
            applied: vec![],
            woke: 0,
        };
        let scope = pm::Scope::of(&cx, c.api.tool, &c.api.base)?;
        pm::left_open(&cx, &scope, &seen)
    })?;
    left.retain(|l| !items.iter().any(|i| i.id == *l));
    Ok(left)
}

/// The connection and item behind a post, if a member may act on it.
fn item_of(srv: &Shared, account: &str, post: &str) -> Result<(String, String)> {
    let (p, a) = (post.to_string(), account.to_string());
    srv.with_store(|s| {
        let row: Option<(String, String)> = s
            .conn()
            .query_row(
                "SELECT l.hook, l.key FROM srv_forge_links l JOIN srv_tongs t ON t.id = l.hook
                 WHERE l.post = ?1 AND l.kind = 'tg_item'",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let row = row.context("not found: that post didn't come from a project tool")?;
        ensure!(
            !row.1.starts_with(GROUP),
            "invalid: that post is a project; change it in the tool, or act on its issues"
        );
        let space: String =
            s.conn()
                .query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))?;
        ensure!(
            matches!(
                s.role(&space, &a)?.as_deref(),
                Some("owner" | "admin" | "member")
            ),
            "forbidden: members of the space act on its tools' items"
        );
        Ok(row)
    })
}

/// The statuses the item behind a post can move to.
pub async fn statuses(srv: &Shared, account: &str, post: &str) -> Result<Value> {
    let (id, item) = item_of(srv, account, post)?;
    let c = load(srv, &id)?;
    let list: Vec<Choice> = match c.api.tool {
        Tool::Jira => jira::transitions(&c.api, &item).await?,
        Tool::Kintone => kintone::transitions(&c.api, &item).await?,
        _ => each!(&c.api, statuses())?,
    };
    kintone_sync::spent(srv, &id, &c.api);
    Ok(json!(list
        .iter()
        .map(|s| json!({"id": s.id, "name": s.name, "done": s.done}))
        .collect::<Vec<_>>()))
}

/// The people the item behind a post can be assigned to.
pub async fn people(srv: &Shared, account: &str, post: &str) -> Result<Value> {
    let (id, _) = item_of(srv, account, post)?;
    let c = load(srv, &id)?;
    let list: Vec<Choice> = each!(&c.api, people())?;
    kintone_sync::spent(srv, &id, &c.api);
    Ok(json!(list.iter().map(Choice::json).collect::<Vec<_>>()))
}

#[derive(Debug, Deserialize)]
pub struct ActReq {
    pub post: String,
    #[serde(rename = "do")]
    pub what: String,
    #[serde(default)]
    pub body: Option<String>,
    /// A status's id or name.
    #[serde(default)]
    pub status: Option<String>,
    /// A person's id, email or name; empty to unassign. With a Kintone
    /// status, who takes the record next, where the app asks.
    #[serde(default)]
    pub assignee: Option<String>,
    /// `YYYY-MM-DD`; empty to clear.
    #[serde(default)]
    pub due: Option<String>,
}

/// Picks the status for close (finished) or reopen (not).
fn pick(statuses: &[Choice], done: bool) -> Option<&Choice> {
    let pref: &[&str] = if done {
        &["done", "completed", "complete", "closed"]
    } else {
        &[
            "to do",
            "todo",
            "open",
            "not started",
            "backlog",
            "reopened",
        ]
    };
    pref.iter()
        .find_map(|p| {
            statuses
                .iter()
                .find(|s| s.done == done && s.name.eq_ignore_ascii_case(p))
        })
        .or_else(|| statuses.iter().find(|s| s.done == done))
}

/// Acts on the item behind a post, in the tool.
pub async fn act(srv: &Shared, account: &str, req: &ActReq) -> Result<Value> {
    let (id, item) = item_of(srv, account, &req.post)?;
    let lock = lock_of(&id);
    let _g = lock.lock().await;
    let mut c = load(srv, &id)?;
    if c.api.tool == Tool::Kintone {
        c.api.rev = kintone_sync::revision(srv, &id, &item)?;
    }
    let r = act_on(srv, account, req, &id, &item, &c).await;
    if r.as_ref().is_err_and(|e| e.is::<kintone::Conflict>()) {
        // Someone was there first: show what they did.
        kintone_sync::refresh(srv, &id, &c, &item).await;
    }
    kintone_sync::spent(srv, &id, &c.api);
    r
}

async fn act_on(
    srv: &Shared,
    account: &str,
    req: &ActReq,
    id: &str,
    item: &str,
    c: &Conn,
) -> Result<Value> {
    let a = &c.api;
    let tn = a.tool.name();
    let name: String =
        srv.with_store(|s| Ok(s.account(account)?.map(|a| a.name).unwrap_or_default()))?;
    let mut sent_comment = None;
    let note = match req.what.as_str() {
        "comment" => {
            let text = req
                .body
                .as_deref()
                .filter(|b| !b.trim().is_empty())
                .context("invalid: comment needs body")?;
            let text = srv.with_store(|s| Ok(crate::guard::outbound(s, text)))?;
            let signed = format!("{text}\n\n— {name}, from Blastfurnace");
            let cid: String = each!(a, comment(item, &signed))?;
            sent_comment = Some(cid);
            None
        }
        "status" | "close" | "reopen" => {
            let list: Vec<Choice> = match a.tool {
                Tool::Jira => jira::transitions(a, item).await?,
                Tool::Kintone => kintone::transitions(a, item).await?,
                _ => each!(a, statuses())?,
            };
            let to = match req.what.as_str() {
                "status" => {
                    let want = req
                        .status
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .context(
                            "invalid: status needs status (an id or name from tool_statuses)",
                        )?;
                    list.iter().find(|s| s.matches(want)).with_context(|| {
                        format!("invalid: {tn} has no status {want} for this item")
                    })?
                }
                w => pick(&list, w == "close")
                    .with_context(|| format!("invalid: {tn} offers no status to {w} this item"))?,
            }
            .clone();
            if a.tool == Tool::Kintone {
                kintone::move_to(a, item, &to, req.assignee.as_deref()).await?;
            } else {
                each!(a, set_status(item, &to))?;
            }
            Some(format!("{name} moved it to {} in {tn}", to.name))
        }
        "assign" => {
            let want = req.assignee.as_deref().unwrap_or("").trim();
            if want.is_empty() {
                each!(a, assign(item, None))?;
                Some(format!("{name} unassigned it in {tn}"))
            } else {
                let list: Vec<Choice> = each!(a, people())?;
                let p = list
                    .iter()
                    .find(|p| p.matches(want))
                    .with_context(|| format!("invalid: nobody called {want} in {tn}"))?
                    .clone();
                each!(a, assign(item, Some(&p)))?;
                Some(format!("{name} assigned it to {} in {tn}", p.name))
            }
        }
        "due" => {
            let d = req.due.as_deref().unwrap_or("").trim();
            if d.is_empty() {
                each!(a, set_due(item, None))?;
                Some(format!("{name} cleared the due date in {tn}"))
            } else {
                noon_ms(d)?;
                each!(a, set_due(item, Some(d)))?;
                Some(format!("{name} set it due {d} in {tn}"))
            }
        }
        _ => bail!("invalid: do is comment, status, close, reopen, assign or due"),
    };
    // Bring the post up to date now, quietly: we know what changed.
    let fresh: Result<Item> = each!(a, item(item));
    let statuses = statuses_of(&c.meta);
    let base = a.base.clone();
    let (srv2, id2, space, post, tool) = (
        srv.clone(),
        id.to_string(),
        c.space.clone(),
        req.post.clone(),
        a.tool,
    );
    blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            {
                let mut cx = Ctx {
                    store: s,
                    bot,
                    hook: &id2,
                    space: &space,
                    applied: vec![],
                    woke: 0,
                };
                // Our own comment comes back in the next sync; don't post it twice.
                if let Some(cid) = &sent_comment {
                    cx.set_link("tg_comment", cid, &post, Some("sent"))?;
                }
                if let Some(n) = note {
                    cx.note(&post, n)?;
                }
            }
            if let Ok(mut it) = fresh {
                it.comments = None;
                apply_items(
                    s,
                    bot,
                    &id2,
                    &space,
                    tool,
                    &base,
                    vec![it],
                    &[],
                    &statuses,
                    true,
                    false,
                )?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    srv.notify();
    Ok(json!({"ok": true}))
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(40)).await;
        // Connections whose tool asked for a longer rest, and until when.
        let mut resting: HashMap<String, i64> = HashMap::new();
        loop {
            let ids: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s
                        .conn()
                        .prepare("SELECT id FROM srv_tongs WHERE status = 'connected'")?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            resting.retain(|_, until| *until > now_ms());
            for id in ids {
                if kintone_sync::waiting(&srv, &id) {
                    continue;
                }
                if resting.contains_key(&id) {
                    continue;
                }
                if let Err(e) = sync(&srv, &id).await {
                    if let Some(l) = e.downcast_ref::<Limited>() {
                        resting.insert(id.clone(), l.until);
                    }
                    record_error(&srv, &id, &e);
                }
            }
            tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        }
    });
}

// MARK: HTTP

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
}

#[derive(Deserialize)]
struct PostQ {
    post: String,
}

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(add(&srv, &a.account, &b).await?))
}

async fn projects_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<AddReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(projects(&srv, &a.account, &b).await?))
}

async fn update_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<kintone_sync::UpdateReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(kintone_sync::update(&srv, &a.account, &id, &b).await?))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn remove_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| remove(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn sync_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (s2, id2) = (srv.clone(), id.clone());
    blocking(move || {
        s2.with_store(|s| {
            let space: String = s
                .conn()
                .query_row("SELECT space FROM srv_tongs WHERE id = ?1", [&id2], |r| {
                    r.get(0)
                })
                .optional()?
                .context("no such tool connection")?;
            ensure!(
                s.role(&space, &a.account)?.is_some() || db::is_admin(s, &a.account)?,
                "forbidden: not in that space"
            );
            Ok(())
        })
    })
    .await?;
    match sync(&srv, &id).await {
        Ok(n) => Ok(Json(json!({"ok": true, "events": n}))),
        Err(e) => {
            record_error(&srv, &id, &e);
            Err(e.into())
        }
    }
}

async fn act_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<ActReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(act(&srv, &a.account, &b).await?))
}

async fn statuses_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<PostQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(statuses(&srv, &a.account, &q.post).await?))
}

async fn people_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<PostQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(people(&srv, &a.account, &q.post).await?))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/tongs", get(list_route).post(add_route))
        .route("/v1/tongs/projects", post(projects_route))
        .route("/v1/tongs/action", post(act_route))
        .route("/v1/tongs/statuses", get(statuses_route))
        .route("/v1/tongs/people", get(people_route))
        .route("/v1/tongs/{id}", post(update_route).delete(remove_route))
        .route("/v1/tongs/{id}/sync", post(sync_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Item {
        Item {
            id: "i1".into(),
            key: Some("ENG-1".into()),
            title: "Fix sign-in".into(),
            status: "In Progress".into(),
            assignees: vec!["Ken".into()],
            due: Some("2027-01-10".into()),
            labels: vec!["bug".into(), "web".into()],
            url: "https://linear.app/x/issue/ENG-1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn cards_carry_fields_and_statuses() {
        let st = vec![
            Choice::new("s1", "Todo"),
            Choice {
                done: true,
                ..Choice::new("s2", "Done")
            },
        ];
        let c = card_for(Tool::Linear, &item(), &st);
        c.validate().unwrap();
        assert_eq!(c.kind, "linear_issue");
        let f: Vec<(&str, &str)> = c
            .fields
            .iter()
            .map(|f| (f.label.as_str(), f.value.as_str()))
            .collect();
        assert_eq!(
            f,
            [
                ("Key", "ENG-1"),
                ("Status", "In Progress"),
                ("Assignee", "Ken"),
                ("Due", "2027-01-10"),
                ("Labels", "bug, web"),
                ("Link", "https://linear.app/x/issue/ENG-1")
            ]
        );
        let ids: Vec<&str> = c.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["comment", "status", "assign", "due", "close"]);
        assert_eq!(c.actions[1].params["statuses"][1]["done"], true);
        let done = Item {
            done: true,
            ..item()
        };
        assert_eq!(card_for(Tool::Jira, &done, &[]).actions[4].id, "reopen");
    }

    #[test]
    fn close_and_reopen_pick_sensible_statuses() {
        let st = vec![
            Choice::new("1", "Backlog"),
            Choice::new("2", "Todo"),
            Choice {
                done: true,
                ..Choice::new("3", "Canceled")
            },
            Choice {
                done: true,
                ..Choice::new("4", "Done")
            },
        ];
        assert_eq!(pick(&st, true).unwrap().name, "Done");
        assert_eq!(pick(&st, false).unwrap().name, "Todo");
        assert!(Choice {
            extra: Some("ENG".into()),
            ..Choice::new("t1", "Engineering")
        }
        .matches("eng"));
    }

    #[test]
    fn dates_and_tools() {
        assert_eq!(ms_of("2026-12-17T01:00:00.000+0000"), 1_797_469_200_000);
        assert_eq!(ms_of("2026-12-17T01:00:00Z"), 1_797_469_200_000);
        assert_eq!(ms_of("2026-12-17T10:00:00.000+0900"), 1_797_469_200_000);
        assert_eq!(ms_of("2026-12-16T20:00:00-05:00"), 1_797_469_200_000);
        assert_eq!(ms_of("yesterday"), 0);
        assert_eq!(iso_of(1_797_469_200_007), "2026-12-17T01:00:00.007Z");
        assert_eq!(
            noon_ms("2026-12-17").unwrap(),
            1_797_469_200_000 + 11 * 3_600_000
        );
        assert_eq!(
            day_of("2027-01-10T00:00:00.000Z").as_deref(),
            Some("2027-01-10")
        );
        assert_eq!(day_of("soon"), None);
        assert!(noon_ms("2027-02-30").is_err());
        assert_eq!(Tool::parse("ClickUp"), Some(Tool::ClickUp));
        assert_eq!(Tool::parse("notion"), None);
        let bad = AddReq {
            space: "s".into(),
            tool: "jira".into(),
            token: "t".into(),
            email: Some("a@b.co".into()),
            site: Some("evil.example.com".into()),
            ..AddReq::default()
        };
        assert!(config_of(&bad).is_err());
        let good = AddReq {
            site: Some("https://Acme.atlassian.net/".into()),
            ..bad
        };
        assert_eq!(
            config_of(&good).unwrap().1["base"],
            "https://acme.atlassian.net"
        );
    }

    #[test]
    fn limits_are_seen_and_waited_for() {
        let gql = r#"{"errors": [{"message": "Too many", "extensions": {"code": "RATELIMITED"}}]}"#;
        assert!(is_limited(429, "") && is_limited(400, gql));
        assert!(!is_limited(200, r#"{"data": {"title": "RATELIMITED"}}"#));
        let h = |l: &[(&'static str, &str)]| -> HeaderMap {
            l.iter()
                .map(|(k, v)| {
                    (
                        k.parse::<axum::http::HeaderName>().unwrap(),
                        v.parse().unwrap(),
                    )
                })
                .collect()
        };
        assert_eq!(limit_wait(&h(&[("retry-after", "7")]), 0, 0), 7_000);
        let spent = h(&[
            ("x-ratelimit-requests-remaining", "12"),
            ("x-ratelimit-requests-reset", "99000"),
            ("x-ratelimit-complexity-remaining", "0"),
            ("x-ratelimit-complexity-reset", "65000"),
        ]);
        assert_eq!(limit_wait(&spent, 0, 60_000), 5_000);
        assert_eq!(limit_wait(&h(&[]), 0, 0), 2_000);
        assert_eq!(limit_wait(&h(&[]), 2, 0), 8_000);
    }

    #[test]
    fn parents_come_first() {
        let at = |id: &str, up: &[&str]| Item {
            id: id.into(),
            key: Some(format!("K-{id}")),
            pm: Some(Box::new(Pm {
                parents: up
                    .iter()
                    .map(|u| PmParent {
                        id: u.to_string(),
                        field: None,
                    })
                    .collect(),
                ..Pm::default()
            })),
            ..Item::default()
        };
        let mut v = vec![
            at("c", &["b", "p"]),
            at("b", &["key:K-a"]),
            at("a", &["p"]),
            at("p", &[]),
            // A loop doesn't hang.
            at("x", &["y"]),
            at("y", &["x"]),
        ];
        pm::sort(&mut v);
        let pos = |id: &str| v.iter().position(|i| i.id == id).unwrap();
        assert!(pos("p") < pos("a") && pos("a") < pos("b") && pos("b") < pos("c"));
    }
}
