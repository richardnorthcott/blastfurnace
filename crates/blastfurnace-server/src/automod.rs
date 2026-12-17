// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Auto-mod (feature `automod`): per-space rules the host runs on every
//! post and comment before it orders it.
//!
//! Members sign their own events, so the host can't change one: it takes
//! it, refuses it, or holds it. A held event is kept here, signed, and a
//! moderator's yes puts it in the log as it was signed; a no drops it.
//! Connectors, hooks and REST writes reach the log through the same
//! `POST /v1/events`, so the rules check them too. The server's own
//! messages (@furnace) don't pass through auto-mod.
//!
//! Rules: keyword lists and regular expressions (the `regex` crate, which
//! runs in linear time, with compiled-size limits and at most 20 patterns
//! of 200 characters), blocked links and domains, invite links to other
//! chat services, mention floods, the same message again and again, new
//! accounts, and shouting. Actions: block, hold for review, warn, time
//! out, or only alert moderators; any rule may also alert. Roles (custom
//! or built-in) can be exempted, per space or per rule; people who may
//! answer auto-mod (`moderate.automod`) or manage posts are never held.
//! An end-to-end encrypted space's words are sealed, so only the
//! account-age rule applies there.

use crate::{auth, blocking, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, text, Card, CardAction, CardField, Op, PostType, Signed};
use regex::{Regex, RegexBuilder};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_automod(
    space TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_automod_held(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    author TEXT NOT NULL,
    event TEXT NOT NULL,
    rule TEXT NOT NULL,
    reason TEXT NOT NULL,
    at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'held',
    decided_by TEXT,
    decided_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_automod_held_space ON srv_automod_held(space, status);
CREATE TABLE IF NOT EXISTS srv_automod_log(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    rule TEXT NOT NULL,
    action TEXT NOT NULL,
    reason TEXT NOT NULL,
    excerpt TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_automod_log_space ON srv_automod_log(space, at);
CREATE TABLE IF NOT EXISTS srv_automod_timeouts(
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    until INTEGER NOT NULL,
    PRIMARY KEY(space, account)
);
"#;

pub const MAX_RULES: usize = 30;
pub const MAX_PATTERNS: usize = 20;
pub const MAX_PATTERN_LEN: usize = 200;
pub const MAX_WORDS: usize = 500;
/// Compiled-size limits for one rule's expressions (bytes).
const REGEX_SIZE: usize = 1 << 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Alert,
    Warn,
    Timeout,
    Hold,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Keyword,
    Links,
    Invites,
    Mentions,
    Repeat,
    NewAccount,
    Caps,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub kind: Kind,
    pub action: Action,
    /// keyword: words or phrases, whole words; `*` at either end matches
    /// any letters there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    /// keyword: regular expressions (case-insensitive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regex: Vec<String>,
    /// links: domains to refuse (subdomains too).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
    /// links: refuse every link but these domains.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_links: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_domains: Vec<String>,
    /// mentions: how many distinct @mentions trip it (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// repeat: how many identical messages within `window_secs` (default 3 in 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_secs: Option<u32>,
    /// new_account: accounts younger than this (default 24 hours).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_hours: Option<u32>,
    /// caps: messages with at least this many letters (default 12)...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_len: Option<u32>,
    /// ...of which this share are capitals (default 0.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    /// timeout: for how long (default 10 minutes, at most 28 days).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_roles: Vec<String>,
    /// Also tell the space's moderators.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alert: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Roles (custom role ids or built-in role names) no rule applies to.
    #[serde(default)]
    pub exempt_roles: Vec<String>,
}

fn compile(patterns: &[String]) -> Result<Option<Regex>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let joined = patterns
        .iter()
        .map(|p| format!("(?:{p})"))
        .collect::<Vec<_>>()
        .join("|");
    Ok(Some(
        RegexBuilder::new(&joined)
            .case_insensitive(true)
            .size_limit(REGEX_SIZE)
            .dfa_size_limit(REGEX_SIZE)
            .nest_limit(32)
            .build()
            .map_err(|e| anyhow::anyhow!("invalid: a pattern is too big or isn't valid: {e}"))?,
    ))
}

fn word_patterns(words: &[String]) -> Vec<String> {
    words
        .iter()
        .map(|w| {
            let w = w.trim().to_lowercase();
            let (head, w) = match w.strip_prefix('*') {
                Some(r) => ("", r.to_string()),
                None => (r"\b", w),
            };
            let (tail, w) = match w.strip_suffix('*') {
                Some(r) => ("", r.to_string()),
                None => (r"\b", w),
            };
            format!("{head}{}{tail}", regex::escape(&w))
        })
        .collect()
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.rules.len() <= MAX_RULES,
            "invalid: at most {MAX_RULES} rules"
        );
        let mut ids = std::collections::HashSet::new();
        for r in &self.rules {
            ensure!(
                !r.id.is_empty() && r.id.len() <= 40 && ids.insert(r.id.clone()),
                "invalid: each rule needs its own id"
            );
            ensure!(
                r.words.len() <= MAX_WORDS,
                "invalid: at most {MAX_WORDS} words in a rule"
            );
            ensure!(
                r.words
                    .iter()
                    .all(|w| !w.trim().is_empty() && w.chars().count() <= 100),
                "invalid: a word is 1 to 100 characters"
            );
            ensure!(
                r.regex.len() <= MAX_PATTERNS,
                "invalid: at most {MAX_PATTERNS} patterns in a rule"
            );
            ensure!(
                r.regex
                    .iter()
                    .all(|p| !p.is_empty() && p.len() <= MAX_PATTERN_LEN),
                "invalid: a pattern is 1 to {MAX_PATTERN_LEN} characters"
            );
            compile(&r.regex)?;
            compile(&word_patterns(&r.words))?;
            ensure!(
                r.domains.len() + r.allow_domains.len() <= 1000,
                "invalid: too many domains"
            );
            ensure!(
                r.ratio.is_none_or(|x| (0.1..=1.0).contains(&x)),
                "invalid: ratio is 0.1 to 1"
            );
            ensure!(
                r.timeout_secs
                    .is_none_or(|t| (t as i64) * 1000 <= blastfurnace_proto::perms::MAX_TIMEOUT_MS),
                "invalid: a timeout is at most 28 days"
            );
            if r.kind == Kind::Keyword {
                ensure!(
                    !r.words.is_empty() || !r.regex.is_empty(),
                    "invalid: a keyword rule needs words or regex"
                );
            }
        }
        Ok(())
    }
}

pub fn config(s: &Store, space: &str) -> Result<Config> {
    let c: Option<String> = s
        .conn()
        .query_row(
            "SELECT config FROM srv_automod WHERE space = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?;
    Ok(c.and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default())
}

fn may_moderate(s: &Store, space: &str, account: &str) -> Result<bool> {
    crate::perms::can(s, account, space, "moderate.automod")
}

pub fn set_config(s: &Store, account: &str, space: &str, c: &Config) -> Result<()> {
    ensure!(s.role(space, account)?.is_some(), "not found");
    ensure!(
        may_moderate(s, space, account)?,
        "forbidden: you need moderate.automod to set auto-mod rules"
    );
    c.validate()?;
    s.conn().execute(
        "INSERT INTO srv_automod(space, config, updated_by, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(space) DO UPDATE SET config = excluded.config, updated_by = excluded.updated_by, at = excluded.at",
        params![space, serde_json::to_string(c)?, account, now_ms()],
    )?;
    crate::db::audit(s, account, "automod_set", space)?;
    Ok(())
}

/// When an auto-mod timeout of `account` in `space` ends, if one is on.
pub fn timed_out(s: &Store, space: &str, account: &str) -> Result<Option<i64>> {
    Ok(s.conn()
        .query_row(
            "SELECT until FROM srv_automod_timeouts WHERE space = ?1 AND account = ?2 AND until > ?3",
            params![space, account, now_ms()],
            |r| r.get(0),
        )
        .optional()?)
}

/// What auto-mod decided about an event.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub action: Action,
    pub rule: String,
    pub reason: String,
    pub alert: bool,
}

/// The words of an op auto-mod reads.
fn words_of(op: &Op) -> Option<String> {
    match op {
        Op::PostCreate { .. }
        | Op::PostEdit { .. }
        | Op::CommentCreate { .. }
        | Op::CommentEdit { .. }
        | Op::PollSet { .. } => {
            let mut o = op.clone();
            Some(
                o.texts_mut()
                    .into_iter()
                    .map(|t| t.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        _ => None,
    }
}

fn hosts(t: &str) -> Vec<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:https?://|www\.)([a-z0-9.-]+\.[a-z]{2,})").expect("link pattern")
    });
    re.captures_iter(t)
        .map(|c| c[1].to_lowercase().trim_start_matches("www.").to_string())
        .collect()
}

fn domain_in(host: &str, list: &[String]) -> bool {
    list.iter().any(|d| {
        let d = d.trim().trim_start_matches("*.").to_lowercase();
        !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
    })
}

fn invite_link(t: &str) -> bool {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:discord(?:app)?\.(?:gg|com/invite|io|me)/\w|t\.me/(?:joinchat/|\+)\w|chat\.whatsapp\.com/\w|join\.slack\.com/|invite\.gg/|guilded\.gg/i/)",
        )
        .expect("invite pattern")
    })
    .is_match(t)
}

/// The role ids that exempt someone: their built-in role's name and their custom roles.
fn role_ids(s: &Store, space: &str, account: &str) -> Result<Vec<String>> {
    let mut v: Vec<String> = s
        .conn()
        .prepare("SELECT role FROM role_members WHERE space = ?1 AND account = ?2")?
        .query_map(params![space, account], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if let Some(r) = s.role(space, account)? {
        v.push(
            serde_json::to_value(r)?
                .as_str()
                .unwrap_or_default()
                .to_string(),
        );
    }
    Ok(v)
}

/// Runs the space's rules on an event; `None` when nothing trips.
pub fn check(s: &Store, ev: &Signed) -> Result<Option<Verdict>> {
    let e = &ev.event;
    let cfg = config(s, &e.space)?;
    if !cfg.enabled || cfg.rules.is_empty() {
        return Ok(None);
    }
    let Some(text) = words_of(&e.op) else {
        return Ok(None);
    };
    if may_moderate(s, &e.space, &e.author)?
        || crate::perms::can(s, &e.author, &e.space, "manage.posts")?
    {
        return Ok(None);
    }
    let mine = role_ids(s, &e.space, &e.author)?;
    if mine.iter().any(|r| cfg.exempt_roles.contains(r)) {
        return Ok(None);
    }
    let lower = text.to_lowercase();
    let now = now_ms();
    let mut worst: Option<Verdict> = None;
    for r in &cfg.rules {
        if mine.iter().any(|x| r.exempt_roles.contains(x)) {
            continue;
        }
        let hit: Option<String> = match r.kind {
            Kind::Keyword => {
                let words = compile(&word_patterns(&r.words))?;
                let pats = compile(&r.regex)?;
                words
                    .and_then(|re| {
                        re.find(&lower)
                            .map(|m| format!("it says \"{}\"", m.as_str()))
                    })
                    .or_else(|| {
                        pats.and_then(|re| {
                            re.find(&text)
                                .map(|_| "it matches a blocked pattern".to_string())
                        })
                    })
            }
            Kind::Links => hosts(&text).into_iter().find_map(|h| {
                let bad =
                    domain_in(&h, &r.domains) || (r.all_links && !domain_in(&h, &r.allow_domains));
                bad.then(|| format!("it links to {h}"))
            }),
            Kind::Invites => invite_link(&text).then(|| "it has an invite link".to_string()),
            Kind::Mentions => {
                let m = text::mentions(&text);
                let max = r.max.unwrap_or(5).max(1) as usize;
                (m.len() >= max).then(|| format!("it mentions {} people", m.len()))
            }
            Kind::Repeat => {
                let count = r.count.unwrap_or(3).max(2) as i64;
                let window = r.window_secs.unwrap_or(60) as i64 * 1000;
                let body = match &e.op {
                    Op::PostCreate { body, .. } | Op::CommentCreate { body, .. } => body.clone(),
                    _ => String::new(),
                };
                if body.trim().is_empty() {
                    None
                } else {
                    let same: i64 = s.conn().query_row(
                        "SELECT count(*) FROM events WHERE space = ?1 AND author = ?2
                         AND kind IN ('post_create', 'comment_create') AND received > ?3
                         AND json_extract(json, '$.event.op.body') = ?4",
                        params![e.space, e.author, now - window, body],
                        |x| x.get(0),
                    )?;
                    (same + 1 >= count).then(|| format!("the same message {} times", same + 1))
                }
            }
            Kind::NewAccount => {
                let created: Option<i64> = s
                    .conn()
                    .query_row(
                        "SELECT created_at FROM srv_accounts WHERE id = ?1",
                        [&e.author],
                        |x| x.get(0),
                    )
                    .optional()?;
                let hours = r.min_age_hours.unwrap_or(24) as i64;
                created
                    .filter(|c| *c > now - hours * 3_600_000)
                    .map(|_| format!("the account is under {hours} hours old"))
            }
            Kind::Caps => {
                let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
                let caps = letters.iter().filter(|c| c.is_uppercase()).count();
                let min = r.min_len.unwrap_or(12) as usize;
                let ratio = r.ratio.unwrap_or(0.7);
                (letters.len() >= min && caps as f64 >= ratio * letters.len() as f64)
                    .then(|| "it is mostly capitals".to_string())
            }
        };
        if let Some(reason) = hit {
            let v = Verdict {
                action: r.action,
                rule: r.id.clone(),
                reason,
                alert: r.alert || r.action == Action::Alert,
            };
            if worst.as_ref().is_none_or(|w| v.action > w.action) {
                worst = Some(v);
            }
        }
    }
    Ok(worst)
}

fn excerpt(op: &Op) -> String {
    words_of(op)
        .map(|t| text::preview(&t, 200))
        .unwrap_or_default()
}

fn log_entry(s: &Store, space: &str, account: &str, v: &Verdict, ex: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_automod_log(id, space, account, rule, action, reason, excerpt, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            new_id("am"),
            space,
            account,
            v.rule,
            serde_json::to_value(v.action)?.as_str().unwrap_or_default(),
            v.reason,
            crate::guard::outbound(s, ex),
            now_ms()
        ],
    )?;
    Ok(())
}

/// Auto-mod's entries for the moderation log, newest first.
pub fn log(s: &Store, space: &str, limit: i64) -> Result<Vec<Value>> {
    let mut st = s.conn().prepare(
        "SELECT account, rule, action, reason, excerpt, at FROM srv_automod_log WHERE space = ?1 ORDER BY at DESC LIMIT ?2",
    )?;
    let v = st
        .query_map(params![space, limit], |r| {
            Ok(json!({
                "by": "automod", "account": r.get::<_, String>(0)?, "rule": r.get::<_, String>(1)?,
                "action": r.get::<_, String>(2)?, "reason": r.get::<_, String>(3)?,
                "excerpt": r.get::<_, String>(4)?, "at": r.get::<_, i64>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// What the host does with a member's event, before ordering it: `Ok(None)`
/// to go on (a warning, if any, in `Some`), or an error that refuses it.
/// Holding keeps the signed event for a moderator and refuses it for now
/// with an error starting `held:`.
pub fn screen(srv: &crate::Server, s: &mut Store, ev: &Signed) -> Result<Option<String>> {
    let Some(v) = check(s, ev)? else {
        return Ok(None);
    };
    let e = &ev.event;
    let ex = excerpt(&e.op);
    log_entry(s, &e.space, &e.author, &v, &ex)?;
    let mut held = None;
    match v.action {
        Action::Hold => {
            let id = new_id("hold");
            s.conn().execute(
                "INSERT INTO srv_automod_held(id, space, author, event, rule, reason, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, e.space, e.author, serde_json::to_string(ev)?, v.rule, v.reason, now_ms()],
            )?;
            held = Some(id);
        }
        Action::Timeout => {
            let secs = config(s, &e.space)?
                .rules
                .iter()
                .find(|r| r.id == v.rule)
                .and_then(|r| r.timeout_secs)
                .unwrap_or(600) as i64;
            s.conn().execute(
                "INSERT INTO srv_automod_timeouts(space, account, until) VALUES (?1, ?2, ?3)
                 ON CONFLICT(space, account) DO UPDATE SET until = excluded.until",
                params![e.space, e.author, now_ms() + secs * 1000],
            )?;
        }
        _ => {}
    }
    if v.alert || held.is_some() {
        if let Err(err) = alert(srv, s, &e.space, &e.author, &v, &ex, held.as_deref()) {
            crate::report!("automod alert: {err:#}");
        }
    }
    let why = format!("{} (rule {})", v.reason, v.rule);
    match v.action {
        Action::Block => bail!("automod: this was blocked: {why}"),
        Action::Timeout => {
            bail!("automod: this was blocked and you're timed out for a while: {why}")
        }
        Action::Hold => bail!(
            "held: auto-mod is holding this for a moderator ({}): {why}",
            held.unwrap_or_default()
        ),
        Action::Warn => Ok(Some(format!("auto-mod warning: {why}"))),
        Action::Alert => Ok(None),
    }
}

/// Tells the space's moderators (who may answer auto-mod), each in their
/// direct messages with @furnace, with a card; a held event's card has
/// Approve and Reject buttons.
fn alert(
    srv: &crate::Server,
    s: &mut Store,
    space: &str,
    author: &str,
    v: &Verdict,
    ex: &str,
    held: Option<&str>,
) -> Result<()> {
    let mods: Vec<String> = s
        .conn()
        .prepare("SELECT account FROM members WHERE space = ?1 ORDER BY account")?
        .query_map([space], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let space_name: String = s
        .conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .unwrap_or_default();
    let who = s.person(author).map(|p| p.handle).unwrap_or_default();
    let mut actions = vec![];
    if let Some(h) = held {
        for (id, label, d) in [
            ("approve", "Approve", "approve"),
            ("reject", "Reject", "reject"),
        ] {
            actions.push(CardAction {
                id: id.into(),
                label: label.into(),
                action: "automod_review".into(),
                params: json!({ "hold": h, "decision": d }),
            });
        }
    }
    let card = Card {
        kind: "automod_alert".into(),
        title: format!("Auto-mod in {}", text::preview(&space_name, 80)),
        fields: vec![
            CardField {
                label: "Who".into(),
                value: format!("@{who}"),
            },
            CardField {
                label: "Rule".into(),
                value: v.rule.clone(),
            },
            CardField {
                label: "Why".into(),
                value: v.reason.clone(),
            },
            CardField {
                label: "Action".into(),
                value: serde_json::to_value(v.action)?
                    .as_str()
                    .unwrap_or_default()
                    .into(),
            },
            CardField {
                label: "Words".into(),
                value: crate::guard::outbound(s, &text::preview(ex, 400)),
            },
        ],
        actions,
    };
    let mut sent = 0;
    for m in mods {
        if m == srv.bot.account || m == author || sent >= 20 || !may_moderate(s, space, &m)? {
            continue;
        }
        let dm = srv.bot_dm(s, &m)?;
        srv.wf_apply(
            s,
            &dm,
            Op::PostCreate {
                post: new_id("p"),
                title: card.title.clone(),
                body: format!("@{who}: {}", v.reason),
                post_type: PostType::Incident,
                no_bump: false,
                card: Some(card.clone()),
            },
        )?;
        sent += 1;
    }
    Ok(())
}

/// What auto-mod holds in a space, oldest first (moderators).
pub fn held(s: &Store, account: &str, space: &str) -> Result<Value> {
    ensure!(s.role(space, account)?.is_some(), "not found");
    ensure!(
        may_moderate(s, space, account)?,
        "forbidden: moderators only"
    );
    let mut st = s.conn().prepare(
        "SELECT id, author, event, rule, reason, at FROM srv_automod_held WHERE space = ?1 AND status = 'held' ORDER BY at",
    )?;
    let rows: Vec<Value> = st
        .query_map([space], |r| {
            let ev: String = r.get(2)?;
            let op = serde_json::from_str::<Signed>(&ev).ok().map(|s| s.event.op);
            Ok(json!({
                "id": r.get::<_, String>(0)?, "author": r.get::<_, String>(1)?,
                "kind": op.as_ref().map(Op::name), "excerpt": op.as_ref().map(excerpt),
                "rule": r.get::<_, String>(3)?, "reason": r.get::<_, String>(4)?, "at": r.get::<_, i64>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
}

/// A moderator approves (the signed event goes in the log as it was
/// made) or rejects (it is dropped) a held event.
pub fn decide(s: &mut Store, account: &str, id: &str, approve: bool) -> Result<Value> {
    let (space, ev, status): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT space, event, status FROM srv_automod_held WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(s.role(&space, account)?.is_some(), "not found");
    ensure!(
        may_moderate(s, &space, account)?,
        "forbidden: moderators only"
    );
    ensure!(status == "held", "invalid: that was already {status}");
    let mut out = json!({ "id": id, "decision": if approve { "approved" } else { "rejected" } });
    if approve {
        let ev: Signed = serde_json::from_str(&ev)?;
        match s.host_apply(&ev) {
            Ok(a) => out["seq"] = json!(a.seq),
            Err(e) if e.to_string().starts_with("duplicate:") => {}
            Err(e) => bail!("{e}"),
        }
        out["event"] = json!(ev.id);
    }
    s.conn().execute(
        "UPDATE srv_automod_held SET status = ?2, decided_by = ?3, decided_at = ?4 WHERE id = ?1",
        params![
            id,
            if approve { "approved" } else { "rejected" },
            account,
            now_ms()
        ],
    )?;
    Ok(out)
}

// MARK: routes

async fn get_cfg(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> crate::ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            ensure!(s.role(&space, &a.account)?.is_some(), "not found");
            ensure!(
                may_moderate(s, &space, &a.account)?,
                "forbidden: moderators only"
            );
            Ok(serde_json::to_value(config(s, &space)?)?)
        })
    })
    .await?;
    Ok(Json(out))
}

async fn put_cfg(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(c): Json<Config>,
) -> crate::ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| set_config(s, &a.account, &space, &c))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_held(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> crate::ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| held(s, &a.account, &space))).await?,
    ))
}

#[derive(Deserialize)]
struct Decision {
    decision: String,
}

async fn post_decide(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(d): Json<Decision>,
) -> crate::ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        let approve = match d.decision.as_str() {
            "approve" => true,
            "reject" => false,
            _ => bail!("invalid: decision is approve or reject"),
        };
        s2.with_store(|s| decide(s, &a.account, &id, approve))
    })
    .await?;
    srv.notify();
    Ok(Json(out))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/spaces/{id}/automod", get(get_cfg).put(put_cfg))
        .route("/v1/spaces/{id}/automod/held", get(get_held))
        .route("/v1/automod/held/{id}", post(post_decide))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_words_links_and_limits() {
        let w = compile(&word_patterns(&["spam".into(), "free*".into()]))
            .unwrap()
            .unwrap();
        assert!(w.is_match("buy spam now"));
        assert!(!w.is_match("spammy"));
        assert!(w.is_match("freebies"));
        assert_eq!(
            hosts("see https://www.Evil.example/x and http://ok.test"),
            ["evil.example", "ok.test"]
        );
        assert!(domain_in("cdn.evil.example", &["evil.example".into()]));
        assert!(invite_link("join discord.gg/abc"));
        assert!(!invite_link("discord is fine"));
        // Expressions that would compile huge are refused, not run.
        assert!(compile(&["(?:a{1000}){1000}".into()]).is_err());
        let mut c = Config {
            enabled: true,
            rules: vec![Rule {
                id: "r".into(),
                kind: Kind::Keyword,
                action: Action::Block,
                words: vec![],
                regex: vec!["x".repeat(MAX_PATTERN_LEN + 1)],
                domains: vec![],
                all_links: false,
                allow_domains: vec![],
                max: None,
                count: None,
                window_secs: None,
                min_age_hours: None,
                min_len: None,
                ratio: None,
                timeout_secs: None,
                exempt_roles: vec![],
                alert: false,
            }],
            exempt_roles: vec![],
        };
        assert!(c.validate().is_err());
        c.rules[0].regex = vec!["fr[e3]{2} n[i1]tro".into()];
        c.validate().unwrap();
    }
}
