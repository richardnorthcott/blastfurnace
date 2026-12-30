// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Intake forms: a request form a space admin builds, whose answers turn
//! into work.
//!
//! A form has a title, a description and up to 20 fields (short text, long
//! text, choice, multi-choice, email, date, number, checkbox, file link),
//! each optionally required. Each response becomes one of: a task on a
//! chosen post, a new Request post in the space, or a ticket in the
//! space's Counter. @furnace writes it, with a server-driven card (kind
//! `form_submission`, one field per answer), so apps show it with no
//! change, and it can fire workflows (trigger `form_submitted`).
//!
//! Internal forms take answers from anyone signed in to this server; public
//! forms from anyone with the link, through the Counter's abuse controls: a
//! proof-of-work stamp, a honeypot field, per-address, per-form and
//! per-email limits, size limits, the prompt firewall on every answer, and
//! a switch to stop taking responses.
//!
//! The builder (`/forms/builder`) and the fill-in page (`/form/{slug}`) are
//! pages this server hosts. The apps open them with a short-lived grant in
//! the address's fragment (`#k=`), which the server never logs or sees in
//! a referrer; a grant reaches only the form endpoints, for one space (the
//! builder) or one form (filling it in).

use crate::desk::{self, check_pow, clip, ip_key, limit, valid_email};
use crate::{auth, blocking, db, guard, ApiError, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    new_id, now_ms, Card, CardAction, CardField, CommentKind, Op, PostType, TaskStatus,
};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::net::SocketAddr;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forms(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    def TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_forms_space ON srv_forms(space);
CREATE TABLE IF NOT EXISTS srv_form_submissions(
    id TEXT PRIMARY KEY,
    form TEXT NOT NULL,
    at INTEGER NOT NULL,
    account TEXT,
    via TEXT NOT NULL,
    answers TEXT NOT NULL,
    post TEXT,
    task TEXT,
    ticket TEXT
);
CREATE INDEX IF NOT EXISTS srv_form_submissions_f ON srv_form_submissions(form, at);
"#;

pub const KINDS: &[&str] = &[
    "short_text",
    "long_text",
    "choice",
    "multi_choice",
    "email",
    "date",
    "number",
    "checkbox",
    "file_link",
];
pub const TARGETS: &[&str] = &["task", "post", "ticket"];
/// Most fields a form has: one card field each.
const MAX_FIELDS: usize = 20;
/// Most bytes of answers in one response.
const MAX_ANSWERS: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Field {
    /// Stable within the form: letters, digits, `_` and `-`. Given `f1`,
    /// `f2`… when left out.
    #[serde(default)]
    pub id: String,
    pub label: String,
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    /// For choice and multi_choice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// A line of help under the field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Target {
    /// task (on `post`), post (a new Request) or ticket (in the space's Counter).
    pub kind: String,
    /// For task: the post the tasks go on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// For task: who the task is for (a handle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The task's, post's or ticket's title; takes {{form.title}} and
    /// {{answers.<field id>}}.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// For ticket: question, bug, suggestion or other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FormDef {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub fields: Vec<Field>,
    pub target: Target,
    /// Anyone with the link (otherwise: people signed in to this server).
    #[serde(default)]
    pub public: bool,
    /// Taking responses.
    #[serde(default = "yes")]
    pub open: bool,
    /// Proof-of-work difficulty for public responses, in bits.
    #[serde(default = "bits")]
    pub pow_bits: u32,
    /// Shown after someone sends the form.
    #[serde(default)]
    pub confirmation: String,
}

fn yes() -> bool {
    true
}
fn bits() -> u32 {
    16
}

/// At most `max` bytes, cut at a character, with an ellipsis when cut.
fn fit(t: &str, max: usize) -> String {
    if t.len() <= max {
        return t.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &t[..end])
}

fn word(w: &str, max: usize) -> bool {
    !w.is_empty()
        && w.len() <= max
        && w.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn has_counter(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_desks WHERE space = ?1)",
        [space],
        |r| r.get(0),
    )?)
}

impl FormDef {
    /// Checks the form and fills in missing field ids.
    pub fn check(&mut self, s: &Store, space: &str) -> Result<()> {
        self.title = self.title.trim().to_string();
        ensure!(
            !self.title.is_empty() && self.title.chars().count() <= 120,
            "give the form a title (up to 120 characters)"
        );
        ensure!(
            self.description.chars().count() <= 2_000,
            "the description is up to 2,000 characters"
        );
        ensure!(
            !self.fields.is_empty() && self.fields.len() <= MAX_FIELDS,
            "a form has 1 to {MAX_FIELDS} fields"
        );
        let mut ids = std::collections::HashSet::new();
        for (i, f) in self.fields.iter_mut().enumerate() {
            if f.id.trim().is_empty() {
                f.id = format!("f{}", i + 1);
            }
            ensure!(
                word(&f.id, 40) && ids.insert(f.id.clone()),
                "field ids are letters, digits, _ and -, and differ"
            );
            f.label = f.label.trim().to_string();
            ensure!(
                !f.label.is_empty() && f.label.chars().count() <= 60,
                "each field needs a label (up to 60 characters)"
            );
            ensure!(
                KINDS.contains(&f.kind.as_str()),
                "a field is one of {}",
                KINDS.join(", ")
            );
            ensure!(
                f.help.chars().count() <= 300,
                "help is up to 300 characters"
            );
            if matches!(f.kind.as_str(), "choice" | "multi_choice") {
                f.options = f
                    .options
                    .iter()
                    .map(|o| o.trim().to_string())
                    .filter(|o| !o.is_empty())
                    .collect();
                let distinct: std::collections::HashSet<_> = f.options.iter().collect();
                ensure!(
                    !f.options.is_empty()
                        && f.options.len() <= 50
                        && distinct.len() == f.options.len()
                        && f.options.iter().all(|o| o.chars().count() <= 100),
                    "“{}” needs 1 to 50 different options of up to 100 characters",
                    f.label
                );
            } else {
                f.options.clear();
            }
        }
        ensure!(
            TARGETS.contains(&self.target.kind.as_str()),
            "a response makes a task, a post or a ticket"
        );
        if let Some(t) = &self.target.title {
            ensure!(
                t.chars().count() <= 200,
                "the title template is up to 200 characters"
            );
        }
        match self.target.kind.as_str() {
            "task" => {
                let post = self
                    .target
                    .post
                    .as_deref()
                    .context("say which post the tasks go on")?;
                let sp: Option<String> = s
                    .conn()
                    .query_row(
                        "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                        [post],
                        |r| r.get(0),
                    )
                    .optional()?;
                ensure!(
                    sp.as_deref() == Some(space),
                    "the tasks' post must be in the form's space"
                );
                if let Some(h) = self.target.owner.as_deref().filter(|h| !h.is_empty()) {
                    let a = s
                        .account_by_handle(h.trim_start_matches('@'))?
                        .context("no such person for the tasks' owner")?;
                    ensure!(
                        s.role(space, &a.id)?.is_some(),
                        "the tasks' owner must be in the space"
                    );
                }
            }
            "ticket" => {
                ensure!(
                    has_counter(s, space)?,
                    "this space isn't a Counter; open one first, or choose a task or a post"
                );
                ensure!(
                    self.fields.iter().any(|f| f.kind == "email" && f.required),
                    "a ticket needs a required email field, so the team can answer"
                );
                if let Some(k) = &self.target.ticket_kind {
                    ensure!(
                        desk::KINDS.contains(&k.as_str()),
                        "a ticket is one of {}",
                        desk::KINDS.join(", ")
                    );
                }
            }
            _ => {}
        }
        ensure!(
            (8..=24).contains(&self.pow_bits),
            "difficulty is 8 to 24 bits"
        );
        ensure!(
            self.confirmation.chars().count() <= 500,
            "the confirmation is up to 500 characters"
        );
        Ok(())
    }
}

// MARK: Answers

fn valid_date(d: &str) -> bool {
    blastfurnace_proto::time::parse_ymd(d).is_some()
}

fn valid_link(u: &str) -> bool {
    (u.starts_with("https://") || u.starts_with("http://"))
        && u.len() <= 2_000
        && u.len() > 8
        && !u.contains(char::is_whitespace)
        && !u.contains(['<', '>', '"'])
}

/// One answer, checked: its stored value and how it reads.
struct Answer {
    field: Field,
    value: Value,
    text: String,
}

/// Checks a response against the form. Unknown fields are refused.
fn check_answers(def: &FormDef, a: &Map<String, Value>) -> Result<Vec<Answer>> {
    ensure!(
        serde_json::to_string(a)?.len() <= MAX_ANSWERS,
        "the answers are too long"
    );
    for k in a.keys() {
        ensure!(
            def.fields.iter().any(|f| &f.id == k),
            "this form has no field “{}”",
            clip(k, 40)
        );
    }
    let mut out = vec![];
    for f in &def.fields {
        let v = a.get(&f.id).cloned().unwrap_or(Value::Null);
        let as_text = |v: &Value| -> String {
            match v {
                Value::String(s) => s.trim().to_string(),
                Value::Null => String::new(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => String::new(),
            }
        };
        let name = &f.label;
        let (value, text) = match f.kind.as_str() {
            "checkbox" => {
                let on = match &v {
                    Value::Bool(b) => *b,
                    Value::String(s) => matches!(s.as_str(), "true" | "on" | "yes" | "1"),
                    Value::Null => false,
                    _ => bail!("“{name}” is ticked or not"),
                };
                ensure!(!f.required || on, "please tick “{name}”");
                (json!(on), if on { "Yes" } else { "No" }.to_string())
            }
            "multi_choice" => {
                let picked: Vec<String> = match &v {
                    Value::Array(xs) => xs.iter().map(as_text).filter(|x| !x.is_empty()).collect(),
                    Value::Null => vec![],
                    Value::String(s) if s.trim().is_empty() => vec![],
                    Value::String(s) => vec![s.trim().to_string()],
                    _ => bail!("“{name}” is a list of options"),
                };
                for p in &picked {
                    ensure!(
                        f.options.contains(p),
                        "“{}” isn't an option of “{name}”",
                        clip(p, 60)
                    );
                }
                ensure!(!f.required || !picked.is_empty(), "please answer “{name}”");
                let text = picked.join(", ");
                (json!(picked), text)
            }
            _ => {
                ensure!(
                    matches!(v, Value::String(_) | Value::Null | Value::Number(_)),
                    "“{name}” is text"
                );
                let t = as_text(&v);
                if t.is_empty() {
                    ensure!(!f.required, "please answer “{name}”");
                    out.push(Answer {
                        field: f.clone(),
                        value: Value::Null,
                        text: String::new(),
                    });
                    continue;
                }
                match f.kind.as_str() {
                    "short_text" => ensure!(
                        t.chars().count() <= 500 && !t.contains('\n'),
                        "“{name}” is one line of up to 500 characters"
                    ),
                    "long_text" => ensure!(
                        t.chars().count() <= 10_000,
                        "“{name}” is up to 10,000 characters"
                    ),
                    "choice" => ensure!(
                        f.options.contains(&t),
                        "pick one of the options for “{name}”"
                    ),
                    "email" => ensure!(valid_email(&t), "“{name}” needs an email address"),
                    "date" => ensure!(valid_date(&t), "“{name}” is a date, YYYY-MM-DD"),
                    "number" => ensure!(
                        t.len() <= 40 && t.parse::<f64>().is_ok_and(f64::is_finite),
                        "“{name}” is a number"
                    ),
                    "file_link" => {
                        ensure!(valid_link(&t), "“{name}” is a link to the file (https://…)")
                    }
                    _ => {}
                }
                let t = if f.kind == "email" {
                    t.to_lowercase()
                } else {
                    t
                };
                (json!(t), t)
            }
        };
        out.push(Answer {
            field: f.clone(),
            value,
            text,
        });
    }
    Ok(out)
}

/// Stops "@name" in a public answer from mentioning anyone, leaving email
/// addresses as they are.
pub(crate) fn defang(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut prev: Option<char> = None;
    for c in t.chars() {
        if c == '@' && prev.is_none_or(|p| !blastfurnace_proto::text::joins_at(p)) {
            out.push('＠');
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    out
}

// MARK: Grants for the hosted pages

fn grant_key(s: &Store) -> Result<Vec<u8>> {
    Ok(match s.meta_get("form_grant_key")? {
        Some(k) => hex::decode(k)?,
        None => {
            let mut k = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut k);
            s.meta_set("form_grant_key", &hex::encode(k))?;
            k.to_vec()
        }
    })
}

/// A grant good for 12 hours: who, what for (`space:<id>` or `form:<id>`).
pub fn grant(s: &Store, account: &str, scope: &str) -> Result<String> {
    let payload = format!("{account}\n{scope}\n{}", now_ms() + 12 * 3_600_000);
    let mut m = Hmac::<Sha256>::new_from_slice(&grant_key(s)?)?;
    m.update(payload.as_bytes());
    Ok(format!(
        "{}.{}",
        hex::encode(payload),
        hex::encode(m.finalize().into_bytes())
    ))
}

fn check_grant(s: &Store, g: &str) -> Result<(String, String)> {
    let (p, mac) = g.split_once('.').context("unauthorized: bad grant")?;
    let payload = String::from_utf8(hex::decode(p).unwrap_or_default()).unwrap_or_default();
    let mut m = Hmac::<Sha256>::new_from_slice(&grant_key(s)?)?;
    m.update(payload.as_bytes());
    m.verify_slice(&hex::decode(mac).unwrap_or_default())
        .map_err(|_| anyhow::anyhow!("unauthorized: bad grant"))?;
    let mut it = payload.split('\n');
    let (Some(account), Some(scope), Some(exp)) = (it.next(), it.next(), it.next()) else {
        bail!("unauthorized: bad grant");
    };
    ensure!(
        exp.parse::<i64>().is_ok_and(|e| e > now_ms()),
        "unauthorized: this page has expired; open it again from the app"
    );
    Ok((account.to_string(), scope.to_string()))
}

/// Who is calling: a session, or a page's grant with its scope.
struct Caller {
    account: String,
    scope: Option<String>,
}

impl Caller {
    fn may(&self, scope: &str) -> Result<()> {
        match &self.scope {
            None => Ok(()),
            Some(s) if s == scope => Ok(()),
            Some(_) => bail!("forbidden: this page can't do that"),
        }
    }
}

async fn caller(srv: &Shared, h: &HeaderMap) -> Result<Caller, ApiError> {
    if let Some(g) = h
        .get("x-blastfurnace-grant")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    {
        let s2 = srv.clone();
        let (account, scope) = blocking(move || s2.with_store(|s| check_grant(s, &g))).await?;
        return Ok(Caller {
            account,
            scope: Some(scope),
        });
    }
    let a = auth(srv, h).await?;
    Ok(Caller {
        account: a.account,
        scope: None,
    })
}

// MARK: Managing forms

fn new_slug() -> String {
    let mut b = [0u8; 9];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

fn form_row(s: &Store, id: &str) -> Result<(String, String, FormDef)> {
    let (space, slug, def): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT space, slug, def FROM srv_forms WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found")?;
    Ok((space, slug, serde_json::from_str(&def)?))
}

fn form_by_slug(s: &Store, slug: &str) -> Result<(String, String, FormDef)> {
    let id: String = s
        .conn()
        .query_row("SELECT id FROM srv_forms WHERE slug = ?1", [slug], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found")?;
    let (space, _, def) = form_row(s, &id)?;
    Ok((id, space, def))
}

fn url(srv: &Server, path: &str) -> String {
    format!("{}{path}", srv.config.public_url.trim_end_matches('/'))
}

pub fn create(
    srv: &Server,
    s: &Store,
    actor: &str,
    space: &str,
    mut def: FormDef,
) -> Result<Value> {
    ensure!(
        can_manage(s, space, actor)?,
        "forbidden: space admins make forms"
    );
    ensure!(
        s.role(space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it writes the responses"
    );
    def.check(s, space)?;
    let id = new_id("fm");
    let slug = new_slug();
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_forms(id, space, slug, def, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, space, slug, serde_json::to_string(&def)?, actor, now],
    )?;
    db::audit(s, actor, "form_created", &format!("{id} {}", def.title))?;
    Ok(json!({ "id": id, "slug": slug, "url": url(srv, &format!("/form/{slug}")), "form": def }))
}

/// Changes a form: the keys given replace the form's.
pub fn update(srv: &Server, s: &Store, actor: &str, id: &str, patch: &Value) -> Result<Value> {
    let (space, slug, def) = form_row(s, id)?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins change forms"
    );
    let mut v = serde_json::to_value(&def)?;
    let p = patch.as_object().context("give the form's new settings")?;
    for (k, x) in p {
        ensure!(
            matches!(
                k.as_str(),
                "title"
                    | "description"
                    | "fields"
                    | "target"
                    | "public"
                    | "open"
                    | "pow_bits"
                    | "confirmation"
            ),
            "a form has no setting “{}”",
            clip(k, 40)
        );
        v[k] = x.clone();
    }
    let mut def: FormDef = serde_json::from_value(v).context("those settings don't fit a form")?;
    def.check(s, &space)?;
    s.conn().execute(
        "UPDATE srv_forms SET def = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, serde_json::to_string(&def)?, now_ms()],
    )?;
    db::audit(s, actor, "form_updated", id)?;
    Ok(json!({ "id": id, "slug": slug, "url": url(srv, &format!("/form/{slug}")), "form": def }))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let (space, ..) = form_row(s, id)?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins remove forms"
    );
    s.conn()
        .execute("DELETE FROM srv_forms WHERE id = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_form_submissions WHERE form = ?1", [id])?;
    db::audit(s, actor, "form_removed", id)?;
    Ok(())
}

/// The forms in spaces this person is in; with a space, also its open
/// posts (for a task form's post) and whether it's a Counter.
pub fn list(srv: &Server, s: &Store, viewer: &str, space: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT f.id, f.space, sp.name, f.slug, f.def, f.updated_at,
                (SELECT count(*) FROM srv_form_submissions x WHERE x.form = f.id),
                (SELECT max(at) FROM srv_form_submissions x WHERE x.form = f.id)
         FROM srv_forms f JOIN spaces sp ON sp.id = f.space
         JOIN members m ON m.space = f.space AND m.account = ?1
         WHERE (?2 IS NULL OR f.space = ?2) ORDER BY sp.name, f.created_at",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
        Option<i64>,
    )> = q
        .query_map(params![viewer, space], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut forms = vec![];
    for (id, sp, spn, slug, def, up, n, last) in rows {
        let def: FormDef = serde_json::from_str(&def)?;
        forms.push(json!({
            "id": id, "space": sp, "space_name": spn, "slug": slug, "url": url(srv, &format!("/form/{slug}")),
            "form": def, "updated_at": up, "responses": n, "last_response_at": last,
            "can_edit": can_manage(s, &sp, viewer)?,
        }));
    }
    let mut out = json!({ "forms": forms });
    if let Some(sp) = space {
        ensure!(s.role(sp, viewer)?.is_some(), "not found");
        let mut q = s.conn().prepare(
            "SELECT id, title FROM posts WHERE space = ?1 AND deleted = 0 AND state = 'open' ORDER BY activity_seq DESC LIMIT 100",
        )?;
        let posts: Vec<Value> = q
            .query_map([sp], |r| {
                Ok(json!({ "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)? }))
            })?
            .collect::<Result<_, _>>()?;
        out["posts"] = json!(posts);
        out["counter"] = json!(has_counter(s, sp)?);
        out["furnace_in_space"] = json!(s.role(sp, &srv.bot.account)?.is_some());
        out["can_edit"] = json!(can_manage(s, sp, viewer)?);
    }
    Ok(out)
}

pub fn submissions(s: &Store, viewer: &str, id: &str, limit: i64) -> Result<Value> {
    let (space, _, def) = form_row(s, id)?;
    ensure!(
        can_manage(s, &space, viewer)?,
        "forbidden: space admins see a form's responses"
    );
    let mut q = s.conn().prepare(
        "SELECT x.id, x.at, a.handle, x.via, x.answers, x.post, x.task, x.ticket
         FROM srv_form_submissions x LEFT JOIN accounts a ON a.id = x.account
         WHERE x.form = ?1 ORDER BY x.at DESC LIMIT ?2",
    )?;
    let v: Vec<Value> = q
        .query_map(params![id, limit.clamp(1, 500)], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "at": r.get::<_, i64>(1)?, "by": r.get::<_, Option<String>>(2)?,
                "via": r.get::<_, String>(3)?, "answers": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or_default(),
                "post": r.get::<_, Option<String>>(5)?, "task": r.get::<_, Option<String>>(6)?, "ticket": r.get::<_, Option<String>>(7)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!({ "form": def, "responses": v }))
}

// MARK: Responses

/// Who sent a response.
pub enum Sender {
    Member(String),
    Public(String),
}

/// Turns one response into a task, a post or a ticket, written by @furnace.
pub fn submit(
    srv: &Server,
    s: &mut Store,
    id: &str,
    answers: &Value,
    from: &Sender,
) -> Result<Value> {
    let (space, slug, def) = form_row(s, id)?;
    ensure!(def.open, "this form isn't taking responses right now");
    if let Sender::Public(_) = from {
        ensure!(def.public, "not found");
    }
    ensure!(
        s.role(&space, &srv.bot.account)?.is_some(),
        "this form can't take responses: @furnace isn't in its space"
    );
    let a = answers
        .as_object()
        .context("answers are an object of field ids")?;
    let mut list = check_answers(&def, a)?;
    // The firewall cleans every answer; public ones can't mention anyone.
    for x in &mut list {
        let mut t = guard::outbound(s, &x.text);
        if let Sender::Public(_) = from {
            t = defang(&t);
        }
        if t != x.text {
            if x.value.is_string() {
                x.value = json!(t);
            }
            x.text = t;
        }
    }
    let stored: Map<String, Value> = list
        .iter()
        .map(|x| (x.field.id.clone(), x.value.clone()))
        .collect();
    let by_id: Map<String, Value> = list
        .iter()
        .map(|x| (x.field.id.clone(), json!(x.text)))
        .collect();
    let (who, account) = match from {
        Sender::Member(a) => {
            let p = s.person(a)?;
            (p.name, Some(a.clone()))
        }
        Sender::Public(_) => ("someone outside the team".to_string(), None),
    };
    let title_t = def.target.title.clone().unwrap_or_else(|| {
        match def.fields.iter().find(|f| f.kind == "short_text") {
            Some(f) => format!("{{{{form.title}}}}: {{{{answers.{}}}}}", f.id),
            None => "{{form.title}}".into(),
        }
    });
    let ctx = json!({ "form": { "id": id, "title": def.title }, "answers": by_id });
    let mut title = crate::workflow::render(&title_t, &ctx)
        .replace('\n', " ")
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_string();
    if title.is_empty() {
        title = def.title.clone();
    }
    let title = guard::outbound(s, &fit(&title, 200));
    let mut body = format!("**{}**: a response from {who}\n", def.title);
    for x in &list {
        let v = if x.text.is_empty() { "—" } else { &x.text };
        if x.field.kind == "long_text" {
            body += &format!("\n**{}**\n\n{v}\n", x.field.label);
        } else {
            body += &format!("\n**{}**: {v}\n", x.field.label);
        }
    }
    let card = Card {
        kind: "form_submission".into(),
        title: fit(&def.title, 200),
        fields: list
            .iter()
            .map(|x| CardField {
                label: fit(&x.field.label, 60),
                value: if x.text.is_empty() {
                    "—".into()
                } else {
                    fit(&x.text, 500)
                },
            })
            .collect(),
        actions: vec![CardAction {
            id: "responses".into(),
            label: "All responses".into(),
            action: "form_submissions".into(),
            params: json!({ "form": id }),
        }],
    };
    let sub = new_id("fs");
    let post: Option<String>;
    let (mut task, mut ticket, mut follow) = (None, None, None);
    match def.target.kind.as_str() {
        "task" => {
            let p = def
                .target
                .post
                .clone()
                .context("the form has no post for its tasks")?;
            let owner = match def
                .target
                .owner
                .as_deref()
                .map(|h| h.trim_start_matches('@'))
            {
                Some(h) if !h.is_empty() => s.account_by_handle(h)?.map(|a| a.id),
                _ => None,
            };
            let comment = new_id("c");
            desk::bot_apply(
                srv,
                s,
                &space,
                Op::CommentCreate {
                    comment: comment.clone(),
                    post: p.clone(),
                    parent: None,
                    body,
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: Some(card),
                },
            )?;
            let t = new_id("t");
            desk::bot_apply(
                srv,
                s,
                &space,
                Op::TaskSet {
                    task: t.clone(),
                    post: p.clone(),
                    comment: Some(comment),
                    title,
                    owner,
                    due: None,
                    status: TaskStatus::default(),
                    priority: 0,
                    labels: vec!["form".into()],
                    start: None,
                    milestone: None,
                    depends_on: None,
                    clear: vec![],
                    work: Default::default(),
                    estimate_minutes: None,
                },
            )?;
            post = Some(p);
            task = Some(t);
        }
        "post" => {
            let p = new_id("p");
            desk::bot_apply(
                srv,
                s,
                &space,
                Op::PostCreate {
                    post: p.clone(),
                    title,
                    body,
                    post_type: PostType::Request,
                    no_bump: false,
                    card: Some(card),
                },
            )?;
            post = Some(p);
        }
        _ => {
            let email = list
                .iter()
                .find(|x| x.field.kind == "email" && !x.text.is_empty())
                .map(|x| x.text.clone())
                .context("a ticket needs an email address")?;
            if let Sender::Public(_) = from {
                limit(&format!("fe:{email}"), 20, 86_400_000)?;
            }
            let name = list
                .iter()
                .find(|x| {
                    x.field.kind == "short_text" && x.field.label.to_lowercase().contains("name")
                })
                .map(|x| x.text.clone())
                .unwrap_or_default();
            let t = desk::NewTicket {
                name,
                email,
                kind: def
                    .target
                    .ticket_kind
                    .clone()
                    .unwrap_or_else(|| "question".into()),
                subject: title,
                body: fit(&body, 19_000),
                stamp: String::new(),
                nonce: String::new(),
                website: String::new(),
            };
            let r = desk::open_ticket(srv, s, &space, &t, &format!("the form “{}”", def.title))?;
            let p = r["post"].as_str().unwrap_or_default().to_string();
            desk::bot_apply(
                srv,
                s,
                &space,
                Op::PostEdit {
                    post: p.clone(),
                    title: None,
                    body: None,
                    card: Some(card),
                },
            )?;
            let dslug: String = s.conn().query_row(
                "SELECT slug FROM srv_desks WHERE space = ?1",
                [&space],
                |r| r.get(0),
            )?;
            follow = Some(url(
                srv,
                &format!(
                    "/desk/{dslug}#t={}",
                    r["token"].as_str().unwrap_or_default()
                ),
            ));
            ticket = Some(r["number"].clone());
            post = Some(p);
        }
    }
    let via = match from {
        Sender::Member(_) => "member".to_string(),
        Sender::Public(_) => "public".to_string(),
    };
    s.conn().execute(
        "INSERT INTO srv_form_submissions(id, form, at, account, via, answers, post, task, ticket) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![sub, id, now_ms(), account, via, serde_json::to_string(&stored)?, post, task, ticket.as_ref().map(|t| t.to_string())],
    )?;
    let author = match &account {
        Some(a) => {
            let p = s.person(a)?;
            json!({ "id": p.id, "handle": p.handle, "name": p.name, "agent": p.agent })
        }
        None => json!({ "name": "public", "public": true }),
    };
    crate::workflow::enqueue(
        s,
        &space,
        "form_submitted",
        json!({
            "author": author,
            "form": { "id": id, "title": def.title, "slug": slug },
            "submission": { "id": sub, "answers": by_id, "via": via },
            "post_id": post, "task": task.as_ref().map(|t| json!({ "id": t })), "ticket": ticket.as_ref().map(|n| json!({ "number": n })),
        }),
    )?;
    let detail = match from {
        Sender::Member(a) => format!("{id} {sub} by {a}"),
        Sender::Public(ip) => format!("{id} {sub} from {ip}"),
    };
    db::audit(
        s,
        account.as_deref().unwrap_or("public"),
        "form_submitted",
        &detail,
    )?;
    let mut out = json!({ "submission": sub, "confirmation": if def.confirmation.is_empty() { "Thanks, we got it.".to_string() } else { def.confirmation.clone() } });
    // Members see where their answers went; the public sees only its ticket link.
    if account.is_some() {
        out["post"] = json!(post);
        out["task"] = json!(task);
    }
    if let Some(n) = ticket {
        out["ticket"] = n;
        out["follow"] = json!(follow);
    }
    Ok(out)
}

/// What the fill-in page shows of a form.
fn public_view(def: &FormDef, signed_in: bool) -> Value {
    json!({
        "title": def.title, "description": def.description, "fields": def.fields, "open": def.open,
        "public": def.public, "pow_bits": def.pow_bits, "signed_in": signed_in,
    })
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/forms", get(get_forms).post(post_form))
        .route(
            "/v1/forms/{id}",
            axum::routing::put(put_form).delete(del_form),
        )
        .route("/v1/forms/{id}/submissions", get(get_submissions))
        .route("/v1/forms/{id}/submit", post(post_submit))
        .route("/v1/forms/grant", post(post_grant))
        .route("/v1/public/form/{slug}", get(pub_form).post(pub_submit))
        .route("/v1/public/form/{slug}/stamp", get(pub_stamp))
        .route("/forms/builder", get(builder_page))
        .route("/form/{slug}", get(fill_page))
        .layer(DefaultBodyLimit::max(256 * 1024))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn get_forms(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let c = caller(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            if c.scope.is_some() {
                c.may(&format!("space:{}", q.space.as_deref().unwrap_or("")))?;
            }
            s2.with_store(|s| list(&s2, s, &c.account, q.space.as_deref()))
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct NewForm {
    space: String,
    form: FormDef,
}

async fn post_form(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NewForm>) -> ApiResult {
    let c = caller(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            c.may(&format!("space:{}", b.space))?;
            s2.with_store(|s| create(&s2, s, &c.account, &b.space, b.form))
        })
        .await?,
    ))
}

fn form_space(srv: &Shared, id: &str) -> Result<String> {
    srv.with_store(|s| Ok(form_row(s, id)?.0))
}

async fn put_form(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let c = caller(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            c.may(&format!("space:{}", form_space(&s2, &id)?))?;
            s2.with_store(|s| update(&s2, s, &c.account, &id, &b))
        })
        .await?,
    ))
}

async fn del_form(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let c = caller(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || {
        c.may(&format!("space:{}", form_space(&s2, &id)?))?;
        s2.with_store(|s| remove(s, &c.account, &id))
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<i64>,
}

async fn get_submissions(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<LimitQ>,
) -> ApiResult {
    let c = caller(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            c.may(&format!("space:{}", form_space(&s2, &id)?))?;
            s2.with_store(|s| submissions(s, &c.account, &id, q.limit.unwrap_or(100)))
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct SubmitB {
    #[serde(default)]
    answers: Value,
}

async fn post_submit(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SubmitB>,
) -> ApiResult {
    let c = caller(&srv, &h).await?;
    if c.scope.is_some() {
        c.may(&format!("form:{id}"))?;
    }
    limit(&format!("fm:{}", c.account), 30, 3_600_000)?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| submit(&s2, s, &id, &b.answers, &Sender::Member(c.account)))
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct GrantB {
    space: Option<String>,
    form: Option<String>,
}

/// A link to the builder (for a space) or to fill in a form, for the app's web panel.
async fn post_grant(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<GrantB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| match (&b.space, &b.form) {
                (Some(sp), _) => {
                    ensure!(
                        can_manage(s, sp, &a.account)?,
                        "forbidden: space admins build forms"
                    );
                    let g = grant(s, &a.account, &format!("space:{sp}"))?;
                    let path = format!("/forms/builder#space={sp}&k={g}");
                    Ok(json!({ "url": url(&s2, &path), "path": path, "expires_in": 43_200 }))
                }
                (None, Some(f)) => {
                    let (_, slug, _) = form_row(s, f)?;
                    let g = grant(s, &a.account, &format!("form:{f}"))?;
                    let path = format!("/form/{slug}#k={g}");
                    Ok(json!({ "url": url(&s2, &path), "path": path, "expires_in": 43_200 }))
                }
                _ => bail!("give a space (the builder) or a form (to fill it in)"),
            })
        })
        .await?,
    ))
}

async fn pub_form(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    let grant = h
        .get("x-blastfurnace-grant")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let r = blocking(move || {
        srv.with_store(|s| {
            let (id, _, def) = form_by_slug(s, &slug)?;
            let signed_in = match &grant {
                Some(g) => {
                    let (_, scope) = check_grant(s, g)?;
                    ensure!(scope == format!("form:{id}"), "not found");
                    true
                }
                None => false,
            };
            // An internal form is hidden from anyone without a grant.
            ensure!(def.public || signed_in, "not found");
            let mut v = public_view(&def, signed_in);
            if signed_in {
                v["id"] = json!(id);
            }
            Ok(v)
        })
    })
    .await?;
    Ok(Json(r))
}

async fn pub_stamp(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    let r = blocking(move || {
        srv.with_store(|s| {
            let (_, _, def) = form_by_slug(s, &slug)?;
            ensure!(def.public, "not found");
            Ok(json!({ "stamp": desk::challenge(s, &format!("form:{slug}"))?, "bits": def.pow_bits }))
        })
    })
    .await?;
    Ok(Json(r))
}

#[derive(Deserialize)]
struct PublicB {
    #[serde(default)]
    answers: Value,
    #[serde(default)]
    stamp: String,
    #[serde(default)]
    nonce: String,
    /// A field people can't see; bots fill it in.
    #[serde(default)]
    website: String,
}

async fn pub_submit(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(b): Json<PublicB>,
) -> ApiResult {
    let ip = ip_key(&addr, &h);
    limit(&format!("fw:{ip}"), 10, 3_600_000)?;
    if !b.website.is_empty() {
        // Look accepted, keep nothing.
        return Ok(Json(
            json!({ "submission": "", "confirmation": "Thanks, we got it." }),
        ));
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let (id, _, def) = form_by_slug(s, &slug)?;
            ensure!(def.public, "not found");
            ensure!(def.open, "this form isn't taking responses right now");
            limit(&format!("ff:{id}"), 300, 3_600_000)?;
            check_pow(s, &format!("form:{slug}"), &b.stamp, &b.nonce, def.pow_bits)?;
            submit(&s2, s, &id, &b.answers, &Sender::Public(ip.to_string()))
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

fn html(body: String) -> axum::response::Response {
    (
        [
            ("content-security-policy", PAGE_CSP),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("cache-control", "no-store"),
        ],
        Html(body),
    )
        .into_response()
}

async fn builder_page() -> axum::response::Response {
    html(include_str!("forms.html").to_string())
}

async fn fill_page(Path(slug): Path<String>) -> axum::response::Response {
    let safe: String = slug.chars().filter(char::is_ascii_alphanumeric).collect();
    if safe.is_empty() {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    html(include_str!("form.html").replace("{{SLUG}}", &safe))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def() -> FormDef {
        serde_json::from_value(json!({
            "title": "IT request",
            "fields": [
                {"id": "what", "label": "What do you need?", "kind": "short_text", "required": true},
                {"id": "why", "label": "Why", "kind": "long_text"},
                {"id": "os", "label": "Computer", "kind": "choice", "options": ["Mac", "PC"], "required": true},
                {"id": "extras", "label": "Extras", "kind": "multi_choice", "options": ["Mouse", "Screen"]},
                {"id": "mail", "label": "Email", "kind": "email"},
                {"id": "by", "label": "Needed by", "kind": "date"},
                {"id": "n", "label": "How many", "kind": "number"},
                {"id": "ok", "label": "Manager agrees", "kind": "checkbox", "required": true},
                {"id": "doc", "label": "Quote", "kind": "file_link"}
            ],
            "target": {"kind": "post"}
        }))
        .unwrap()
    }

    #[test]
    fn answers_are_checked() {
        let d = def();
        let good = json!({"what": "A laptop", "os": "Mac", "extras": ["Mouse"], "mail": "Ken@Example.com",
                          "by": "2027-01-31", "n": 2, "ok": true, "doc": "https://files.example/q.pdf"});
        let a = check_answers(&d, good.as_object().unwrap()).unwrap();
        assert_eq!(a[4].text, "ken@example.com");
        assert_eq!(a[3].text, "Mouse");
        assert_eq!(a[7].text, "Yes");
        for (k, v) in [
            ("what", json!("")),
            ("os", json!("Linux")),
            ("extras", json!(["Keyboard"])),
            ("mail", json!("nope")),
            ("by", json!("2027-02-30")),
            ("n", json!("lots")),
            ("ok", json!(false)),
            ("doc", json!("javascript:alert(1)")),
            ("what", json!("two\nlines")),
            ("nope", json!("x")),
        ] {
            let mut bad = good.clone();
            bad[k] = v;
            assert!(check_answers(&d, bad.as_object().unwrap()).is_err(), "{k}");
        }
        assert_eq!(
            defang("hi @aiko, mail ken@example.com"),
            "hi ＠aiko, mail ken@example.com"
        );
        // Every @ that would mention someone, also after Japanese.
        assert_eq!(defang("全員@everyoneへ"), "全員＠everyoneへ");
    }
}
