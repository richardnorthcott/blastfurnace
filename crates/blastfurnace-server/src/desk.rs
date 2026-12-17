// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter (the support desk) and The Forecourt (the user forum): a
//! space opened to the public for questions, bug reports and suggestions.
//!
//! Customers have no accounts. They write in through the desk's page (or by
//! email through Syrup, Butter or any mail system that can post a signed
//! webhook) and get a private link to follow their ticket. Each ticket is a
//! post in the desk space, written by @furnace, so the team works it like any
//! thread: internal replies stay internal, and only replies sent with
//! `desk_reply` reach the customer. Tickets have a number, kind, status,
//! priority, owner and SLA, can be escalated into a work space as a linked
//! post, and suggestions can go onto a list. Questions marked public form
//! the forum.
//!
//! Abuse controls: a proof-of-work stamp on every public write (no third
//! party CAPTCHA), a honeypot field, per-address and per-email limits, size
//! limits, the prompt firewall on everything that comes in, and a switch to
//! close the desk.

use crate::{auth, blocking, db, guard, ApiError, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, CommentKind, Event, Op, PostState, PostType};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_desks(
    space TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    config TEXT NOT NULL,
    next_number INTEGER NOT NULL DEFAULT 1000,
    email_secret TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tickets(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    number INTEGER NOT NULL,
    post TEXT NOT NULL,
    token TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    status TEXT NOT NULL,
    priority TEXT NOT NULL,
    assignee TEXT,
    public INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    sla_due INTEGER NOT NULL,
    first_reply_at INTEGER,
    links TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS srv_tickets_space ON srv_tickets(space, status);
CREATE TABLE IF NOT EXISTS srv_ticket_messages(
    ticket TEXT NOT NULL,
    at INTEGER NOT NULL,
    from_customer INTEGER NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    comment TEXT
);
CREATE INDEX IF NOT EXISTS srv_ticket_messages_t ON srv_ticket_messages(ticket, at);
"#;

pub const KINDS: &[&str] = &["question", "bug", "suggestion", "other"];
pub const STATUSES: &[&str] = &["new", "open", "waiting", "solved", "closed"];
pub const PRIORITIES: &[&str] = &["urgent", "high", "normal", "low"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeskConfig {
    pub name: String,
    /// Taking new tickets.
    #[serde(default = "yes")]
    pub open: bool,
    /// Questions marked public are listed for everyone.
    #[serde(default = "yes")]
    pub forum: bool,
    /// Proof-of-work difficulty, in bits.
    #[serde(default = "bits")]
    pub pow_bits: u32,
    /// Hours to a first reply, by priority.
    #[serde(default = "sla")]
    pub sla_hours: HashMap<String, i64>,
    /// Where to send customer-facing events (Syrup turns them into mail).
    #[serde(default)]
    pub notify_url: String,
    /// A line shown above the form.
    #[serde(default)]
    pub welcome: String,
}

fn yes() -> bool {
    true
}
fn bits() -> u32 {
    16
}
fn sla() -> HashMap<String, i64> {
    HashMap::from([
        ("urgent".into(), 4),
        ("high".into(), 24),
        ("normal".into(), 72),
        ("low".into(), 168),
    ])
}

#[derive(Default)]
struct Limits {
    hits: HashMap<String, (i64, u32)>,
}

static LIMITS: Mutex<Option<Limits>> = Mutex::new(None);

/// At most `n` events per `window_ms` for a key.
pub(crate) fn limit(key: &str, n: u32, window_ms: i64) -> Result<()> {
    let mut g = LIMITS.lock().map_err(|_| anyhow::anyhow!("limits"))?;
    let l = g.get_or_insert_with(Limits::default);
    let now = now_ms();
    if l.hits.len() > 50_000 {
        l.hits.retain(|_, (t, _)| now - *t < 86_400_000);
    }
    let e = l.hits.entry(key.to_string()).or_insert((now, 0));
    if now - e.0 > window_ms {
        *e = (now, 0);
    }
    e.1 += 1;
    ensure!(e.1 <= n, "slow down: too many requests; try again later");
    Ok(())
}

// MARK: Proof of work

fn pow_key(s: &Store) -> Result<Vec<u8>> {
    Ok(match s.meta_get("desk_pow_key")? {
        Some(k) => hex::decode(k)?,
        None => {
            let k = db::random_token();
            s.meta_set("desk_pow_key", &hex::encode(k.as_bytes()))?;
            k.into_bytes()
        }
    })
}

/// A challenge good for 10 minutes: time and an HMAC, so the server keeps no state.
pub(crate) fn challenge(s: &Store, slug: &str) -> Result<String> {
    let t = now_ms();
    let mut m = Hmac::<Sha256>::new_from_slice(&pow_key(s)?)?;
    m.update(format!("{slug}:{t}").as_bytes());
    Ok(format!(
        "{t}.{}",
        hex::encode(&m.finalize().into_bytes()[..16])
    ))
}

fn leading_zero_bits(h: &[u8]) -> u32 {
    let mut n = 0;
    for b in h {
        if *b == 0 {
            n += 8;
        } else {
            return n + b.leading_zeros();
        }
    }
    n
}

static SPENT: Mutex<Vec<(i64, String)>> = Mutex::new(Vec::new());

pub(crate) fn check_pow(s: &Store, slug: &str, ch: &str, nonce: &str, bits: u32) -> Result<()> {
    let (t, mac) = ch.split_once('.').context("bad stamp")?;
    let t: i64 = t.parse().context("bad stamp")?;
    ensure!(
        now_ms() - t < 10 * 60_000,
        "the stamp has expired; reload the page"
    );
    let mut m = Hmac::<Sha256>::new_from_slice(&pow_key(s)?)?;
    m.update(format!("{slug}:{t}").as_bytes());
    ensure!(
        hex::encode(&m.finalize().into_bytes()[..16]) == mac,
        "bad stamp"
    );
    let h = Sha256::digest(format!("{ch}:{nonce}").as_bytes());
    ensure!(leading_zero_bits(&h) >= bits, "the stamp's work isn't done");
    let mut spent = SPENT.lock().map_err(|_| anyhow::anyhow!("spent"))?;
    let now = now_ms();
    spent.retain(|(at, _)| now - at < 11 * 60_000);
    ensure!(
        !spent.iter().any(|(_, c)| c == ch),
        "that stamp was used already"
    );
    spent.push((now, ch.to_string()));
    Ok(())
}

// MARK: The desk itself

pub fn desk_by_slug(s: &Store, slug: &str) -> Result<(String, DeskConfig)> {
    let (space, cfg): (String, String) = s
        .conn()
        .query_row(
            "SELECT space, config FROM srv_desks WHERE slug = ?1",
            [slug],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found")?;
    Ok((space, serde_json::from_str(&cfg)?))
}

fn desk_of(s: &Store, space: &str) -> Result<Option<(String, DeskConfig)>> {
    let r: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT slug, config FROM srv_desks WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match r {
        Some((slug, c)) => Some((slug, serde_json::from_str(&c)?)),
        None => None,
    })
}

pub(crate) fn bot_apply(srv: &crate::Server, s: &mut Store, space: &str, op: Op) -> Result<()> {
    let ev = Event::new(space, &srv.bot.account, &srv.bot.key.public().id(), op).sign(&srv.bot.key);
    s.host_apply(&ev)?;
    Ok(())
}

pub(crate) fn clip(t: &str, n: usize) -> String {
    t.chars().take(n).collect()
}

pub(crate) fn valid_email(e: &str) -> bool {
    let e = e.trim();
    e.len() <= 200
        && e.contains('@')
        && !e.contains(char::is_whitespace)
        && e.rsplit('@').next().is_some_and(|d| d.contains('.'))
}

#[derive(Deserialize)]
pub struct NewTicket {
    #[serde(default)]
    pub name: String,
    pub email: String,
    #[serde(default)]
    pub kind: String,
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub stamp: String,
    #[serde(default)]
    pub nonce: String,
    /// A field people can't see; bots fill it in.
    #[serde(default)]
    pub website: String,
}

/// Opens a ticket: a post in the desk space by @furnace.
pub fn open_ticket(
    srv: &crate::Server,
    s: &mut Store,
    space: &str,
    t: &NewTicket,
    via: &str,
) -> Result<Value> {
    let (_slug, cfg) = desk_of(s, space)?.context("not found")?;
    ensure!(cfg.open, "The Counter is closed right now");
    ensure!(valid_email(&t.email), "give an email address we can answer");
    ensure!(
        !t.subject.trim().is_empty() && t.subject.len() <= 200,
        "a short subject, please"
    );
    ensure!(
        !t.body.trim().is_empty() && t.body.len() <= 20_000,
        "say what happened, in under 20,000 characters"
    );
    let kind = if KINDS.contains(&t.kind.as_str()) {
        t.kind.as_str()
    } else {
        "question"
    };
    // The firewall always cleans what the public sends in.
    let subject = guard::outbound(s, &clip(t.subject.trim(), 200));
    let body = guard::outbound(s, &t.body);
    let name = clip(
        if t.name.trim().is_empty() {
            t.email.split('@').next().unwrap_or("")
        } else {
            t.name.trim()
        },
        80,
    );
    let number: i64 = s.conn().query_row("UPDATE srv_desks SET next_number = next_number + 1 WHERE space = ?1 RETURNING next_number - 1", [space], |r| r.get(0))?;
    let post = new_id("p");
    let id = new_id("tk");
    let token = db::random_token();
    let now = now_ms();
    let due = now + cfg.sla_hours.get("normal").copied().unwrap_or(72) * 3_600_000;
    let post_type = match kind {
        "bug" => PostType::Incident,
        "suggestion" => PostType::Request,
        _ => PostType::Question,
    };
    let label = match kind {
        "bug" => "Bug report",
        "suggestion" => "Suggestion",
        "question" => "Question",
        _ => "Ticket",
    };
    let text = format!(
        "**{label} #{number}** from {name} <{}> via {via}\n\n{body}",
        t.email.trim()
    );
    bot_apply(
        srv,
        s,
        space,
        Op::PostCreate {
            post: post.clone(),
            title: format!("#{number} {subject}"),
            body: text,
            post_type,
            no_bump: false,
            card: None,
        },
    )?;
    s.conn().execute(
        "INSERT INTO srv_tickets(id, space, number, post, token, name, email, kind, subject, status, priority, public, created_at, updated_at, sla_due)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'new', 'normal', 0, ?10, ?10, ?11)",
        params![id, space, number, post, token, name, t.email.trim().to_lowercase(), kind, subject, now, due],
    )?;
    s.conn().execute(
        "INSERT INTO srv_ticket_messages(ticket, at, from_customer, author, body) VALUES (?1, ?2, 1, ?3, ?4)",
        params![id, now, name, body],
    )?;
    Ok(json!({ "ticket": id, "number": number, "token": token, "post": post }))
}

fn ticket_row(s: &Store, id: &str) -> Result<(String, i64, String, String, String, String)> {
    s.conn()
        .query_row(
            "SELECT space, number, post, email, subject, token FROM srv_tickets WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .context("not found")
}

/// A customer writes again on their ticket.
pub fn customer_reply(srv: &crate::Server, s: &mut Store, token: &str, body: &str) -> Result<()> {
    ensure!(
        !body.trim().is_empty() && body.len() <= 20_000,
        "say something, in under 20,000 characters"
    );
    let (id, space, post, name, status): (String, String, String, String, String) = s
        .conn()
        .query_row(
            "SELECT id, space, post, name, status FROM srv_tickets WHERE token = ?1",
            [token],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(status != "closed", "this ticket is closed; open a new one");
    let body = guard::outbound(s, body);
    bot_apply(
        srv,
        s,
        &space,
        Op::CommentCreate {
            comment: new_id("c"),
            post: post.clone(),
            parent: None,
            body: format!("**{name}** wrote:\n\n{body}"),
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: None,
        },
    )?;
    let now = now_ms();
    s.conn().execute("INSERT INTO srv_ticket_messages(ticket, at, from_customer, author, body) VALUES (?1, ?2, 1, ?3, ?4)", params![id, now, name, body])?;
    s.conn().execute("UPDATE srv_tickets SET status = CASE WHEN status IN ('waiting', 'solved') THEN 'open' ELSE status END, updated_at = ?2 WHERE id = ?1", params![id, now])?;
    if status == "solved" {
        bot_apply(
            srv,
            s,
            &space,
            Op::PostSetState {
                post,
                state: PostState::Open,
                answer: None,
            },
        )?;
    }
    Ok(())
}

fn member(s: &Store, space: &str, account: &str) -> Result<String> {
    s.role(space, account)?.context("not found")
}

fn can_admin(s: &Store, space: &str, account: &str) -> Result<bool> {
    let r = member(s, space, account)?;
    Ok(r == "owner" || r == "admin" || db::is_admin(s, account)?)
}

/// Turns a space into a desk (or changes its settings).
pub fn configure(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    space: &str,
    slug: &str,
    cfg: &DeskConfig,
) -> Result<Value> {
    ensure!(
        can_admin(s, space, account)?,
        "forbidden: space admins open a Counter"
    );
    ensure!(
        s.role(space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it writes the tickets"
    );
    let taken: Option<String> = s
        .conn()
        .query_row("SELECT space FROM srv_desks WHERE slug = ?1", [slug], |r| {
            r.get(0)
        })
        .optional()?;
    ensure!(taken.is_none_or(|t| t == space), "that address is taken");
    ensure!(
        !slug.is_empty()
            && slug.len() <= 40
            && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "the desk's address is letters, digits and dashes"
    );
    ensure!(
        !cfg.name.trim().is_empty() && cfg.name.len() <= 100,
        "give the Counter a name"
    );
    ensure!(
        (8..=24).contains(&cfg.pow_bits),
        "difficulty is 8 to 24 bits"
    );
    ensure!(
        cfg.notify_url.is_empty()
            || cfg.notify_url.starts_with("https://")
            || cfg.notify_url.starts_with("http://127.0.0.1")
            || cfg.notify_url.starts_with("http://localhost"),
        "the notify address must be https"
    );
    let secret: Option<String> = s
        .conn()
        .query_row(
            "SELECT email_secret FROM srv_desks WHERE space = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?;
    let secret = secret.unwrap_or_else(db::random_token);
    s.conn().execute(
        "INSERT INTO srv_desks(space, slug, config, email_secret) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(space) DO UPDATE SET slug = excluded.slug, config = excluded.config",
        params![space, slug, serde_json::to_string(cfg)?, secret],
    )?;
    db::audit(s, account, "desk_configured", &format!("{space} as {slug}"))?;
    Ok(json!({ "slug": slug, "email_secret": secret }))
}

/// The Counters this person works, with how many tickets need someone.
pub fn desks(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT d.space, d.slug, d.config,
                (SELECT count(*) FROM srv_tickets t WHERE t.space = d.space AND t.status IN ('new', 'open')),
                (SELECT count(*) FROM srv_tickets t WHERE t.space = d.space AND t.status IN ('new', 'open') AND t.first_reply_at IS NULL AND t.sla_due < ?2)
         FROM srv_desks d JOIN members m ON m.space = d.space AND m.account = ?1",
    )?;
    let v: Vec<Value> = q
        .query_map(params![account, now_ms()], |r| {
            let cfg: DeskConfig = serde_json::from_str(&r.get::<_, String>(2)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(json!({ "space": r.get::<_, String>(0)?, "slug": r.get::<_, String>(1)?, "name": cfg.name, "open": cfg.open, "forum": cfg.forum,
                       "waiting": r.get::<_, i64>(3)?, "overdue": r.get::<_, i64>(4)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn tickets(s: &Store, account: &str, space: &str, status: Option<&str>) -> Result<Value> {
    member(s, space, account)?;
    let (slug, cfg) = desk_of(s, space)?.context("not found: this space isn't a Counter")?;
    let now = now_ms();
    let mut q = s.conn().prepare(
        "SELECT t.id, t.number, t.post, t.name, t.email, t.kind, t.subject, t.status, t.priority, a.handle, t.public, t.created_at, t.updated_at, t.sla_due, t.first_reply_at, t.links
         FROM srv_tickets t LEFT JOIN accounts a ON a.id = t.assignee WHERE t.space = ?1 AND (?2 IS NULL OR t.status = ?2)
         ORDER BY t.status IN ('solved', 'closed'), CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 ELSE 3 END, t.sla_due",
    )?;
    let rows: Vec<Value> = q
        .query_map(params![space, status], |r| {
            let due: i64 = r.get(13)?;
            let first: Option<i64> = r.get(14)?;
            let st: String = r.get(7)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?, "number": r.get::<_, i64>(1)?, "post": r.get::<_, String>(2)?,
                "name": r.get::<_, String>(3)?, "email": r.get::<_, String>(4)?, "kind": r.get::<_, String>(5)?,
                "subject": r.get::<_, String>(6)?, "status": st, "priority": r.get::<_, String>(8)?,
                "assignee": r.get::<_, Option<String>>(9)?, "public": r.get::<_, bool>(10)?,
                "created_at": r.get::<_, i64>(11)?, "updated_at": r.get::<_, i64>(12)?, "sla_due": due, "first_reply_at": first,
                "overdue": first.is_none() && now > due && !matches!(st.as_str(), "solved" | "closed"),
                "links": serde_json::from_str::<Value>(&r.get::<_, String>(15)?).unwrap_or(json!([])),
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!({ "slug": slug, "config": cfg, "tickets": rows }))
}

#[derive(Deserialize)]
pub struct TicketUpdate {
    pub ticket: String,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub assignee: Option<String>,
    pub kind: Option<String>,
    pub public: Option<bool>,
}

pub fn update(
    srv: &crate::Server,
    s: &mut Store,
    account: &str,
    u: &TicketUpdate,
) -> Result<Value> {
    let (space, number, post, email, subject, _token) = ticket_row(s, &u.ticket)?;
    member(s, &space, account)?;
    let (_slug, cfg) = desk_of(s, &space)?.context("not found")?;
    let now = now_ms();
    if let Some(st) = &u.status {
        ensure!(
            STATUSES.contains(&st.as_str()),
            "status is one of {}",
            STATUSES.join(", ")
        );
        s.conn().execute(
            "UPDATE srv_tickets SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![u.ticket, st, now],
        )?;
        let state = if matches!(st.as_str(), "solved" | "closed") {
            PostState::Resolved
        } else {
            PostState::Open
        };
        bot_apply(
            srv,
            s,
            &space,
            Op::PostSetState {
                post: post.clone(),
                state,
                answer: None,
            },
        )?;
        if matches!(st.as_str(), "solved" | "waiting") {
            notify(
                &cfg,
                json!({ "event": format!("ticket_{st}"), "to": email, "number": number, "subject": subject }),
            );
        }
    }
    if let Some(p) = &u.priority {
        ensure!(
            PRIORITIES.contains(&p.as_str()),
            "priority is one of {}",
            PRIORITIES.join(", ")
        );
        let created: i64 = s.conn().query_row(
            "SELECT created_at FROM srv_tickets WHERE id = ?1",
            [&u.ticket],
            |r| r.get(0),
        )?;
        let due = created + cfg.sla_hours.get(p.as_str()).copied().unwrap_or(72) * 3_600_000;
        s.conn().execute(
            "UPDATE srv_tickets SET priority = ?2, sla_due = ?3, updated_at = ?4 WHERE id = ?1",
            params![u.ticket, p, due, now],
        )?;
    }
    if let Some(a) = &u.assignee {
        let who = if a.is_empty() {
            None
        } else {
            Some(
                s.account_by_handle(a.trim_start_matches('@'))?
                    .context("no such person")?
                    .id,
            )
        };
        if let Some(w) = &who {
            member(s, &space, w)
                .map_err(|_| anyhow::anyhow!("the owner must be in the desk's space"))?;
        }
        s.conn().execute(
            "UPDATE srv_tickets SET assignee = ?2, updated_at = ?3 WHERE id = ?1",
            params![u.ticket, who, now],
        )?;
    }
    if let Some(k) = &u.kind {
        ensure!(
            KINDS.contains(&k.as_str()),
            "kind is one of {}",
            KINDS.join(", ")
        );
        s.conn().execute(
            "UPDATE srv_tickets SET kind = ?2 WHERE id = ?1",
            params![u.ticket, k],
        )?;
    }
    if let Some(p) = u.public {
        ensure!(!p || cfg.forum, "this Counter has no Forecourt");
        s.conn().execute(
            "UPDATE srv_tickets SET public = ?2 WHERE id = ?1",
            params![u.ticket, p],
        )?;
    }
    db::audit(s, account, "ticket_updated", &format!("#{number}"))?;
    Ok(json!({ "ok": true }))
}

/// Records a reply the team member already posted in the thread as one the
/// customer sees, and tells them.
pub fn staff_reply(s: &Store, account: &str, ticket: &str, comment: &str) -> Result<Value> {
    let (space, number, post, email, subject, token) = ticket_row(s, ticket)?;
    member(s, &space, account)?;
    let (cpost, author, body): (String, String, String) = s
        .conn()
        .query_row(
            "SELECT post, author, body FROM comments WHERE id = ?1 AND deleted = 0",
            [comment],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("no such comment")?;
    ensure!(
        cpost == post && author == account,
        "reply in the ticket's thread first"
    );
    let (_slug, cfg) = desk_of(s, &space)?.context("not found")?;
    let who = s.person(account)?.name;
    let now = now_ms();
    let body = guard::outbound(s, &body);
    s.conn().execute(
        "INSERT INTO srv_ticket_messages(ticket, at, from_customer, author, body, comment) VALUES (?1, ?2, 0, ?3, ?4, ?5)",
        params![ticket, now, who, body, comment],
    )?;
    s.conn().execute(
        "UPDATE srv_tickets SET first_reply_at = coalesce(first_reply_at, ?2), status = CASE WHEN status = 'new' THEN 'open' ELSE status END, updated_at = ?2 WHERE id = ?1",
        params![ticket, now],
    )?;
    notify(
        &cfg,
        json!({ "event": "reply", "to": email, "number": number, "subject": subject, "from": who, "body": body, "token": token }),
    );
    Ok(json!({ "ok": true }))
}

type TicketRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    bool,
    i64,
    Option<i64>,
    String,
    i64,
);

/// One ticket for the team: who, what, and the conversation the customer sees.
pub fn ticket_detail(s: &Store, account: &str, id: &str) -> Result<Value> {
    let (space, number, post, email, subject, _) = ticket_row(s, id)?;
    member(s, &space, account)?;
    let (kind, status, priority, name, assignee, public, sla_due, first, links, created): TicketRow =
        s.conn().query_row(
            "SELECT t.kind, t.status, t.priority, t.name, a.handle, t.public, t.sla_due, t.first_reply_at, t.links, t.created_at
             FROM srv_tickets t LEFT JOIN accounts a ON a.id = t.assignee WHERE t.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )?;
    Ok(
        json!({ "id": id, "space": space, "number": number, "post": post, "email": email, "name": name, "subject": subject,
        "kind": kind, "status": status, "priority": priority, "assignee": assignee, "public": public, "sla_due": sla_due,
        "first_reply_at": first, "created_at": created, "links": serde_json::from_str::<Value>(&links).unwrap_or(json!([])),
        "messages": messages(s, id)? }),
    )
}

/// Notes that a ticket was escalated to a work post, or added to a list.
pub fn link(
    srv: &crate::Server,
    s: &mut Store,
    account: &str,
    ticket: &str,
    kind: &str,
    target: &str,
    title: &str,
) -> Result<Value> {
    let (space, _number, post, ..) = ticket_row(s, ticket)?;
    member(s, &space, account)?;
    ensure!(
        matches!(kind, "post" | "list_item"),
        "a link is to a post or a list item"
    );
    let mut links: Vec<Value> = s
        .conn()
        .query_row(
            "SELECT links FROM srv_tickets WHERE id = ?1",
            [ticket],
            |r| r.get::<_, String>(0),
        )
        .map(|l| serde_json::from_str(&l).unwrap_or_default())?;
    links.push(
        json!({ "kind": kind, "target": target, "title": title, "by": account, "at": now_ms() }),
    );
    s.conn().execute("UPDATE srv_tickets SET links = ?2, status = CASE WHEN status = 'new' THEN 'open' ELSE status END WHERE id = ?1", params![ticket, serde_json::to_string(&links)?])?;
    let who = s.person(account)?.name;
    let note = match kind {
        "post" => format!("{who} escalated this to blastfurnace://post/{target} “{title}”"),
        _ => format!("{who} added this to the list “{title}”"),
    };
    bot_apply(
        srv,
        s,
        &space,
        Op::CommentCreate {
            comment: new_id("c"),
            post,
            parent: None,
            body: note,
            comment_kind: CommentKind::System,
            anchor: None,
            card: None,
        },
    )?;
    Ok(json!({ "ok": true }))
}

fn notify(cfg: &DeskConfig, event: Value) {
    if cfg.notify_url.is_empty() {
        return;
    }
    let url = cfg.notify_url.clone();
    let desk = cfg.name.clone();
    tokio::spawn(async move {
        let mut e = event;
        e["desk"] = json!(desk);
        let _ = reqwest::Client::new()
            .post(url)
            .json(&e)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await;
    });
}

/// What a customer sees of their ticket.
pub fn public_ticket(s: &Store, slug: &str, token: &str) -> Result<Value> {
    let (space, _) = desk_by_slug(s, slug)?;
    let (id, number, subject, status, kind): (String, i64, String, String, String) = s
        .conn()
        .query_row("SELECT id, number, subject, status, kind FROM srv_tickets WHERE token = ?1 AND space = ?2", params![token, space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?
        .context("not found")?;
    Ok(
        json!({ "number": number, "subject": subject, "status": status, "kind": kind, "messages": messages(s, &id)? }),
    )
}

fn messages(s: &Store, ticket: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare("SELECT at, from_customer, author, body FROM srv_ticket_messages WHERE ticket = ?1 ORDER BY at")?;
    let v = q
        .query_map([ticket], |r| Ok(json!({ "at": r.get::<_, i64>(0)?, "customer": r.get::<_, bool>(1)?, "author": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)? })))?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// The Forecourt: questions the team made public, with their public replies.
/// Customers' email addresses never appear; names are first names only.
pub fn forum(s: &Store, slug: &str, number: Option<i64>) -> Result<Value> {
    let (space, cfg) = desk_by_slug(s, slug)?;
    ensure!(cfg.forum, "not found");
    let mut q = s.conn().prepare(
        "SELECT id, number, subject, status, kind, updated_at FROM srv_tickets WHERE space = ?1 AND public = 1 AND (?2 IS NULL OR number = ?2) ORDER BY updated_at DESC LIMIT 200",
    )?;
    let rows: Vec<(String, i64, String, String, String, i64)> = q
        .query_map(params![space, number], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, n, subject, status, kind, at) in rows {
        let mut t = json!({ "number": n, "subject": subject, "status": status, "kind": kind, "updated_at": at });
        if number.is_some() {
            let mut m = messages(s, &id)?;
            for x in &mut m {
                if x["customer"] == true {
                    let first = x["author"]
                        .as_str()
                        .unwrap_or("")
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    x["author"] = json!(first);
                }
            }
            t["messages"] = json!(m);
        }
        out.push(t);
    }
    Ok(json!({ "name": cfg.name, "topics": out }))
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/desk", get(get_desk).put(put_desk))
        .route("/v1/desks", get(get_desks))
        .route("/v1/desk/ticket", get(get_ticket).put(put_ticket))
        .route("/v1/desk/reply", post(post_reply))
        .route("/v1/desk/link", post(post_link))
        .route("/v1/public/desk/{slug}", get(pub_desk))
        .route("/v1/public/desk/{slug}/stamp", get(pub_stamp))
        .route("/v1/public/desk/{slug}/tickets", post(pub_new_ticket))
        .route(
            "/v1/public/desk/{slug}/ticket",
            get(pub_ticket).post(pub_ticket_reply),
        )
        .route("/v1/public/desk/{slug}/forum", get(pub_forum))
        .route("/v1/public/desk/{slug}/email", post(pub_email))
        .route("/desk/{slug}", get(page))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: String,
    status: Option<String>,
}

async fn get_desk(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| tickets(s, &a.account, &q.space, q.status.as_deref())))
            .await?,
    ))
}

async fn get_desks(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| desks(s, &a.account))).await?,
    ))
}

#[derive(Deserialize)]
struct PutDesk {
    space: String,
    slug: String,
    config: DeskConfig,
}

async fn put_desk(State(srv): State<Shared>, h: HeaderMap, Json(p): Json<PutDesk>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| configure(&s2, s, &a.account, &p.space, &p.slug, &p.config))
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct IdQ {
    id: String,
}

async fn get_ticket(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<IdQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| ticket_detail(s, &a.account, &q.id))).await?,
    ))
}

async fn put_ticket(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(u): Json<TicketUpdate>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let r = blocking(move || s2.with_store(|s| update(&s2, s, &a.account, &u))).await?;
    srv.notify_pub();
    Ok(Json(r))
}

#[derive(Deserialize)]
struct ReplyReq {
    ticket: String,
    comment: String,
}

async fn post_reply(State(srv): State<Shared>, h: HeaderMap, Json(r): Json<ReplyReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| staff_reply(s, &a.account, &r.ticket, &r.comment)))
            .await?,
    ))
}

#[derive(Deserialize)]
struct LinkReq {
    ticket: String,
    kind: String,
    target: String,
    #[serde(default)]
    title: String,
}

async fn post_link(State(srv): State<Shared>, h: HeaderMap, Json(r): Json<LinkReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| link(&s2, s, &a.account, &r.ticket, &r.kind, &r.target, &r.title))
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

pub(crate) fn ip_key(addr: &SocketAddr, h: &HeaderMap) -> IpAddr {
    // Behind a proxy on this machine, trust its forwarded address.
    if addr.ip().is_loopback() {
        if let Some(ip) = h
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
    }
    addr.ip()
}

async fn pub_desk(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    let r = blocking(move || {
        srv.with_store(|s| {
            let (_, c) = desk_by_slug(s, &slug)?;
            Ok(json!({ "name": c.name, "open": c.open, "forum": c.forum, "welcome": c.welcome, "kinds": KINDS, "pow_bits": c.pow_bits }))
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
            let (_, c) = desk_by_slug(s, &slug)?;
            Ok(json!({ "stamp": challenge(s, &slug)?, "bits": c.pow_bits }))
        })
    })
    .await?;
    Ok(Json(r))
}

async fn pub_new_ticket(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(t): Json<NewTicket>,
) -> ApiResult {
    let ip = ip_key(&addr, &h);
    limit(&format!("w:{ip}"), 10, 3_600_000)?;
    limit(
        &format!("e:{}", t.email.trim().to_lowercase()),
        20,
        86_400_000,
    )?;
    if !t.website.is_empty() {
        // Look accepted, keep nothing.
        return Ok(Json(json!({ "number": 0, "token": "" })));
    }
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let (space, c) = desk_by_slug(s, &slug)?;
            check_pow(s, &slug, &t.stamp, &t.nonce, c.pow_bits)?;
            let r = open_ticket(&s2, s, &space, &t, "the web")?;
            db::audit(
                s,
                "public",
                "ticket_opened",
                &format!("#{} from {ip}", r["number"]),
            )?;
            Ok(json!({ "number": r["number"], "token": r["token"] }))
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(r))
}

#[derive(Deserialize)]
struct TokenQ {
    token: String,
}

async fn pub_ticket(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<TokenQ>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| public_ticket(s, &slug, &q.token))).await?,
    ))
}

#[derive(Deserialize)]
struct CustomerReply {
    token: String,
    body: String,
    stamp: String,
    nonce: String,
}

async fn pub_ticket_reply(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(r): Json<CustomerReply>,
) -> ApiResult {
    limit(&format!("w:{}", ip_key(&addr, &h)), 30, 3_600_000)?;
    let s2 = srv.clone();
    blocking(move || {
        s2.with_store(|s| {
            let (_, c) = desk_by_slug(s, &slug)?;
            check_pow(s, &slug, &r.stamp, &r.nonce, c.pow_bits)?;
            customer_reply(&s2, s, &r.token, &r.body)
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ForumQ {
    number: Option<i64>,
}

async fn pub_forum(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<ForumQ>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| forum(s, &slug, q.number))).await?,
    ))
}

#[derive(Deserialize)]
struct EmailIn {
    from: String,
    #[serde(default)]
    name: String,
    subject: String,
    body: String,
    /// The ticket link's token, when the mail answers one.
    #[serde(default)]
    token: String,
}

/// Mail in, from Syrup, Butter or any mail system: HMAC-SHA256 of the body
/// with the desk's email secret, in X-Blastfurnace-Signature.
async fn pub_email(
    State(srv): State<Shared>,
    Path(slug): Path<String>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    let sig = h
        .get("x-blastfurnace-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let (space, _) = desk_by_slug(s, &slug)?;
            let secret: String = s.conn().query_row(
                "SELECT email_secret FROM srv_desks WHERE space = ?1",
                [&space],
                |r| r.get(0),
            )?;
            let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
            m.update(&body);
            m.verify_slice(&hex::decode(sig.trim_start_matches("sha256=")).unwrap_or_default())
                .map_err(|_| anyhow::anyhow!("unauthorized: bad signature"))?;
            let e: EmailIn = serde_json::from_slice(&body)?;
            limit(
                &format!("e:{}", e.from.trim().to_lowercase()),
                50,
                86_400_000,
            )?;
            if !e.token.is_empty() {
                customer_reply(&s2, s, &e.token, &e.body)?;
                return Ok(json!({ "ok": true }));
            }
            let t = NewTicket {
                name: e.name,
                email: e.from,
                kind: String::new(),
                subject: e.subject,
                body: e.body,
                stamp: String::new(),
                nonce: String::new(),
                website: String::new(),
            };
            open_ticket(&s2, s, &space, &t, "email")
        })
    })
    .await
    .map_err(|e| {
        if e.1.starts_with("unauthorized") {
            ApiError(StatusCode::UNAUTHORIZED, e.1)
        } else {
            e
        }
    })?;
    srv.notify_pub();
    Ok(Json(r))
}

async fn page(Path(slug): Path<String>) -> impl axum::response::IntoResponse {
    let safe: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    (
        [
            ("content-security-policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'"),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
        ],
        Html(include_str!("desk.html").replace("{{SLUG}}", &safe)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        assert_eq!(leading_zero_bits(&[0, 0x0f]), 12);
        assert!(valid_email("a@b.co") && !valid_email("nope") && !valid_email("a b@c.d"));
        for _ in 0..12 {
            limit("test-key", 12, 60_000).unwrap();
        }
        assert!(limit("test-key", 12, 60_000).is_err());
    }
}
