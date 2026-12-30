// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Email through a person's own mail app (feature `mail.asks`).
//!
//! On a post, a person asks their mail app (Butter, say) for a draft, a send
//! or a send at a set time; an agent's run may ask the person it works for.
//! The server only keeps the request: the mail app fetches it with that
//! person's token, the person decides there, and the app reports what
//! became of it. Nothing here sends mail, and the server's own mail address
//! (feature `mail`) has no part in it.
//!
//! The asker and the person see the whole request. Others in the space see
//! that there is one, its subject and its state, never addresses or text.

use crate::integrations::{rate_ok, writer, Writer};
use crate::{auth, blocking, db, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mail_asks(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    run TEXT,
    asker TEXT NOT NULL,
    device TEXT NOT NULL,
    person TEXT NOT NULL,
    subject TEXT NOT NULL,
    mail TEXT,
    send INTEGER NOT NULL,
    send_at INTEGER,
    state TEXT NOT NULL DEFAULT 'waiting',
    due_at INTEGER,
    by_agent INTEGER NOT NULL DEFAULT 0,
    note TEXT,
    taker TEXT,
    taker_name TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    closed_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_mail_asks_person ON srv_mail_asks(person, state);
CREATE INDEX IF NOT EXISTS srv_mail_asks_post ON srv_mail_asks(post);
"#;

/// The token scope a mail app needs.
pub(crate) const SCOPE: &str = "mail";

const DAY: i64 = 24 * 3_600_000;
/// Nobody dealt with it in this time: closed.
const WAIT: i64 = 30 * DAY;
/// How long a closed request keeps its addresses and text, and its row.
const KEEP_MAIL: i64 = 7 * DAY;
const KEEP: i64 = 365 * DAY;
const MAX_ADDRESSES: usize = 50;
const MAX_SUBJECT: usize = 500;
const MAX_BODY: usize = 100 * 1024;
const MAX_NOTE: usize = 300;
/// Open at once for one person, and for one run in all.
const MAX_OPEN: i64 = 200;
const MAX_RUN: i64 = 20;

/// What the email says. Kept as JSON until some days after it's closed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Mail {
    #[serde(default)]
    to: Vec<String>,
    #[serde(default)]
    cc: Vec<String>,
    #[serde(default)]
    bcc: Vec<String>,
    #[serde(default)]
    body: String,
    /// The Message-ID it answers, when it answers one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_reply_to: Option<String>,
    /// Put what was sent on the post as a comment (never Bcc).
    #[serde(default)]
    comment: bool,
}

#[derive(Deserialize)]
struct AskB {
    /// `ma_` and 24 hex digits, made by the app, so a retry asks once.
    #[serde(default)]
    id: Option<String>,
    post: String,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    send: bool,
    #[serde(default)]
    send_at: Option<i64>,
    /// An AI wrote it with the person's own sign-in.
    #[serde(default)]
    by_agent: bool,
    #[serde(flatten)]
    mail: Mail,
}

fn open(state: &str) -> bool {
    matches!(state, "waiting" | "draft" | "scheduled" | "failed")
}

/// Closes what nobody dealt with, and forgets the text of what's closed.
pub(crate) fn expire(s: &Store, now: i64) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_mail_asks SET state = 'expired', updated_at = ?1, closed_at = ?1
         WHERE state IN ('waiting', 'draft', 'failed') AND updated_at < ?2",
        [now, now - WAIT],
    )?;
    s.conn().execute(
        "UPDATE srv_mail_asks SET mail = NULL WHERE mail IS NOT NULL AND closed_at < ?1",
        [now - KEEP_MAIL],
    )?;
    s.conn().execute(
        "DELETE FROM srv_mail_asks WHERE closed_at < ?1",
        [now - KEEP],
    )?;
    Ok(())
}

/// Every minute, from the server's own loop.
pub fn tick(srv: &Server) -> Result<()> {
    srv.with_store(|s| expire(s, now_ms()))
}

/// `Name <a@b.c>` or `a@b.c`, on one line; the address must be one.
fn address(a: &str) -> Result<String> {
    let a = a.trim();
    ensure!(
        a.chars().count() <= 320 && !a.chars().any(char::is_control),
        "invalid: give email addresses"
    );
    let (name, bare) = match a.rsplit_once('<') {
        Some((n, rest)) => (
            n.trim().trim_matches('"').replace(['"', '<', '>'], ""),
            rest.strip_suffix('>')
                .context("invalid: an address is a@example.com or Name <a@example.com>")?,
        ),
        None => (String::new(), a),
    };
    // Checked, not lowercased: some servers tell capitals apart before the @.
    crate::mail::clean_email(bare)?;
    Ok(if name.is_empty() {
        bare.trim().to_string()
    } else {
        format!("{name} <{}>", bare.trim())
    })
}

fn checked(s: &Store, b: &mut AskB, now: i64) -> Result<()> {
    let n = b.mail.to.len() + b.mail.cc.len() + b.mail.bcc.len();
    ensure!(
        n <= MAX_ADDRESSES,
        "invalid: at most {MAX_ADDRESSES} addresses"
    );
    for l in [&mut b.mail.to, &mut b.mail.cc, &mut b.mail.bcc] {
        for a in l.iter_mut() {
            *a = address(a)?;
        }
    }
    b.subject = b.subject.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        b.subject.chars().count() <= MAX_SUBJECT,
        "invalid: a subject is at most {MAX_SUBJECT} characters"
    );
    ensure!(
        b.mail.body.len() <= MAX_BODY,
        "invalid: a body is at most {} KB",
        MAX_BODY / 1024
    );
    ensure!(
        !b.subject.is_empty() || !b.mail.body.trim().is_empty(),
        "invalid: give a subject or a body"
    );
    b.subject = crate::guard::clean(s, &b.subject)?;
    b.mail.body = crate::guard::clean(s, &b.mail.body)?;
    if let Some(m) = &b.mail.in_reply_to {
        let m = m.trim().trim_matches(['<', '>']);
        ensure!(
            !m.is_empty() && m.len() <= 900 && m.bytes().all(|c| c.is_ascii_graphic()),
            "invalid: in_reply_to is a Message-ID"
        );
        b.mail.in_reply_to = Some(m.to_string());
    }
    if let Some(at) = b.send_at {
        ensure!(b.send, "invalid: send_at goes with send: true");
        ensure!(
            at > now - 60_000 && at < now + 366 * DAY,
            "invalid: send_at is a time within the next year, in ms since 1970"
        );
    }
    ensure!(
        !b.send || n > 0,
        "invalid: an email to send needs an address"
    );
    Ok(())
}

/// Who a run's request is for, when `account` on `device` works on the run.
fn for_run(
    s: &Store,
    account: &str,
    device: &str,
    run: &str,
    on: &str,
) -> Result<(String, String)> {
    let no = "forbidden: only the agent working on a run can ask for an email for it";
    let (agent, node, space, state): (String, Option<String>, String, String) = s
        .conn()
        .query_row(
            "SELECT agent, node, space, state FROM runs WHERE id = ?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .context(no)?;
    ensure!(
        (agent == account || node.as_deref() == Some(device)) && space == on,
        "{no}"
    );
    ensure!(
        matches!(state.as_str(), "running" | "needs_approval" | "paused"),
        "conflict: the run isn't under way"
    );
    let person = s.run_person(run)?.context(
        "forbidden: no person asked for this run, so there is nobody whose mail app to ask",
    )?;
    Ok((agent, person))
}

fn space_of(s: &Store, post: &str, account: &str) -> Result<String> {
    let space: Option<String> = s
        .conn()
        .query_row(
            "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    // A post that isn't there and one not seen here look the same.
    let space = space.context("not found: no such post")?;
    ensure!(
        s.role(&space, account)?.is_some(),
        "not found: no such post"
    );
    Ok(space)
}

pub(crate) struct Ask {
    id: String,
    space: String,
    post: String,
    run: Option<String>,
    asker: String,
    device: String,
    person: String,
    subject: String,
    mail: Option<String>,
    send: bool,
    send_at: Option<i64>,
    state: String,
    due_at: Option<i64>,
    note: Option<String>,
    taker: Option<String>,
    taker_name: Option<String>,
    created_at: i64,
    updated_at: i64,
    by_agent: bool,
}

const COLS: &str = "id, space, post, run, asker, device, person, subject, mail, send, send_at, state, due_at, note, taker, taker_name, created_at, updated_at, by_agent";

fn row(r: &Row) -> rusqlite::Result<Ask> {
    Ok(Ask {
        id: r.get(0)?,
        space: r.get(1)?,
        post: r.get(2)?,
        run: r.get(3)?,
        asker: r.get(4)?,
        device: r.get(5)?,
        person: r.get(6)?,
        subject: r.get(7)?,
        mail: r.get(8)?,
        send: r.get(9)?,
        send_at: r.get(10)?,
        state: r.get(11)?,
        due_at: r.get(12)?,
        note: r.get(13)?,
        taker: r.get(14)?,
        taker_name: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        by_agent: r.get(18)?,
    })
}

fn find(s: &Store, id: &str) -> Result<Option<Ask>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_mail_asks WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

/// One request as `viewer` may see it.
fn shown(s: &Store, a: &Ask, viewer: &str) -> Result<Value> {
    let asker = s.person(&a.asker)?;
    let agent = a.by_agent || s.account(&a.asker)?.is_some_and(|x| x.agent);
    let mine = viewer == a.asker || viewer == a.person;
    let mut v = json!({
        "id": a.id, "space": a.space, "post": a.post, "run": a.run,
        "asker": asker, "by_agent": agent, "person": s.person(&a.person)?, "yours": viewer == a.person,
        "subject": a.subject, "send": a.send, "send_at": a.send_at,
        "state": a.state, "due_at": a.due_at, "app": a.taker_name,
        "created_at": a.created_at, "updated_at": a.updated_at,
        // What wrote it for the person, when it was a connected app.
        "via": crate::integrations::via_of(s, &a.device)?,
    });
    if mine {
        v["note"] = json!(a.note);
        // Null once it's long closed.
        v["mail"] = match &a.mail {
            Some(m) => serde_json::from_str(m)?,
            None => Value::Null,
        };
    }
    Ok(v)
}

/// A nudge to the person that an agent asks for an email.
fn tell(s: &Store, a: &Ask) -> Result<()> {
    let p = s.person(&a.asker)?;
    let who = if p.name.trim().is_empty() {
        p.handle
    } else {
        p.name
    };
    let what = if a.send {
        "wants you to send an email it wrote"
    } else {
        "wrote an email draft for you"
    };
    let why = crate::guard::outbound(s, &format!("{who} {what}; it waits in your mail app"));
    let id = new_id("ng");
    s.conn().execute(
        "INSERT INTO srv_nudges(id, account, space, post, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, 2, 'thread', ?6)",
        params![id, a.person, a.space, a.post, why, now_ms()],
    )?;
    crate::tuyeres::nudge(
        s,
        &a.person,
        &id,
        &why,
        &a.space,
        Some(&a.post),
        None,
        false,
    )?;
    Ok(())
}

fn ask(s: &Store, account: &str, device: &str, mut b: AskB) -> Result<Value> {
    let now = now_ms();
    expire(s, now)?;
    let id = b.id.take().unwrap_or_else(|| new_id("ma"));
    ensure!(
        id.len() == 27 && id.starts_with("ma_") && id[3..].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid: id is ma_ and 24 hex digits"
    );
    if let Some(old) = find(s, &id)? {
        ensure!(
            old.device == device,
            "conflict: that request was already made"
        );
        return shown(s, &old, account);
    }
    let space = space_of(s, &b.post, account)?;
    ensure!(
        !s.space_e2ee(&space)?.unwrap_or(false),
        "forbidden: in an end-to-end encrypted space, write the email in your mail app; the server would see its text"
    );
    let (asker, person) = match b.run.as_deref().filter(|r| !r.is_empty()) {
        Some(run) => for_run(s, account, device, run, &space)?,
        None => {
            ensure!(
                !s.account(account)?.is_some_and(|x| x.agent),
                "invalid: an agent names the run it works on, so its person can be asked"
            );
            (account.to_string(), account.to_string())
        }
    };
    ensure!(
        crate::federation::home_of(s, &person)?.is_none(),
        "forbidden: that person is on another server, where their mail app can't be asked yet"
    );
    checked(s, &mut b, now)?;
    let (open, of_run): (i64, i64) = s.conn().query_row(
        "SELECT count(*) FILTER (WHERE person = ?1 AND state IN ('waiting', 'draft', 'failed')),
                count(*) FILTER (WHERE run = ?2) FROM srv_mail_asks",
        params![person, b.run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        open < MAX_OPEN && of_run < MAX_RUN,
        "too many: deal with the emails already waiting first"
    );
    s.conn().execute(
        "INSERT INTO srv_mail_asks(id, space, post, run, asker, device, person, subject, mail, send, send_at, created_at, updated_at, by_agent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13)",
        params![id, space, b.post, b.run, asker, device, person, b.subject,
                serde_json::to_string(&b.mail)?, b.send, b.send_at, now, b.by_agent],
    )?;
    db::audit(
        s,
        &asker,
        "mail_asked",
        &format!("request {id} on {}", b.post),
    )?;
    let a = find(s, &id)?.context("not found: no such request")?;
    if a.asker != a.person {
        if let Err(e) = tell(s, &a) {
            crate::report!("mail requests: {e:#}");
        }
    }
    shown(s, &a, account)
}

/// Requests on a post, or the viewer's own (asked by them or of them).
fn list(
    s: &Store,
    viewer: &str,
    post: Option<&str>,
    space: Option<&str>,
    only_open: bool,
) -> Result<Value> {
    expire(s, now_ms())?;
    if let Some(p) = post {
        space_of(s, p, viewer)?;
    }
    let mut st = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_mail_asks
         WHERE (?1 IS NOT NULL AND post = ?1 OR ?1 IS NULL AND (person = ?2 OR asker = ?2))
           AND (?4 IS NULL OR space = ?4)
           AND (?3 = 0 OR state IN ('waiting', 'draft', 'scheduled', 'failed'))
         ORDER BY created_at DESC, id LIMIT 200"
    ))?;
    let rows = st
        .query_map(params![post, viewer, only_open, space], row)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for a in &rows {
        // They may have left its space since.
        if s.role(&a.space, viewer)?.is_some() {
            out.push(shown(s, a, viewer)?);
        }
    }
    Ok(json!(out))
}

/// The asker or the person takes it back. Mail already sent stays sent.
fn withdraw(s: &Store, account: &str, id: &str) -> Result<Value> {
    let a = find(s, id)?
        .filter(|a| a.asker == account || a.person == account)
        .context("not found: no such request of yours")?;
    ensure!(
        open(&a.state),
        "conflict: that email is already {}",
        a.state
    );
    let now = now_ms();
    s.conn().execute(
        "UPDATE srv_mail_asks SET state = 'withdrawn', updated_at = ?2, closed_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    db::audit(s, account, "mail_ask_withdrawn", &format!("request {id}"))?;
    let a = find(s, id)?.context("not found: no such request")?;
    shown(s, &a, account)
}

// MARK: the mail app's side

/// Which copy of the mail app talks: its token, and the id it gives itself
/// (or its name), as the same token may be on two computers.
fn taker(w: &Writer, device: Option<&str>, by: Option<&str>) -> String {
    format!("{}:{}", w.id, device.or(by).unwrap_or("").trim())
}

fn check_by(device: Option<&str>, by: Option<&str>) -> Result<()> {
    ensure!(
        [device, by]
            .into_iter()
            .flatten()
            .all(|b| b.chars().count() <= 100 && !b.chars().any(char::is_control)),
        "invalid: device and by are at most 100 characters each"
    );
    Ok(())
}

/// What waits for the token's person, and what this copy of the app took,
/// so it learns of one that was withdrawn.
fn inbox(s: &Store, w: &Writer, device: Option<&str>, by: Option<&str>) -> Result<Value> {
    let now = now_ms();
    expire(s, now)?;
    let me = taker(w, device, by);
    let mut st = s.conn().prepare(&format!(
        "SELECT {COLS} FROM srv_mail_asks
         WHERE person = ?1 AND (state IN ('waiting', 'draft', 'scheduled', 'failed')
                                OR taker = ?2 AND updated_at > ?3)
         ORDER BY created_at, id LIMIT 500"
    ))?;
    let rows = st
        .query_map(params![w.account, me, now - KEEP_MAIL], row)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = vec![];
    for a in &rows {
        if w.space_ok(&a.space).is_err() || s.role(&a.space, &w.account)?.is_none() {
            continue;
        }
        let mut v = shown(s, a, &w.account)?;
        v["taken"] = json!(match a.taker.as_deref() {
            None => "no",
            Some(t) if t == me => "here",
            Some(_) => "elsewhere",
        });
        let title: Option<String> = s
            .conn()
            .query_row(
                "SELECT title FROM posts WHERE id = ?1 AND deleted = 0",
                [&a.post],
                |r| r.get(0),
            )
            .optional()?;
        v["post_title"] = json!(title);
        v["space_name"] = json!(s
            .conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [&a.space], |r| {
                r.get::<_, String>(0)
            })
            .optional()?);
        out.push(v);
    }
    Ok(json!({"asks": out}))
}

#[derive(Deserialize)]
struct ReportB {
    state: String,
    /// The copy of the app: an id that stays, and a name people know.
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    by: Option<String>,
    /// For `scheduled`: when it goes out.
    #[serde(default)]
    at: Option<i64>,
    /// Why it failed or was declined, in the person's or the app's words.
    #[serde(default)]
    note: Option<String>,
    /// Take it from another copy of the app: a person's choice there.
    #[serde(default)]
    take: bool,
}

fn report(s: &Store, w: &Writer, id: &str, b: ReportB) -> Result<Value> {
    let now = now_ms();
    check_by(b.device.as_deref(), b.by.as_deref())?;
    let a = find(s, id)?
        .filter(|a| a.person == w.account)
        .context("not found: no such request for you")?;
    w.space_ok(&a.space)?;
    ensure!(
        s.role(&a.space, &w.account)?.is_some(),
        "not found: no such request for you"
    );
    let me = taker(w, b.device.as_deref(), b.by.as_deref());
    if let Some(t) = a.taker.as_deref().filter(|t| *t != me) {
        // What is scheduled or sent there would go out twice.
        ensure!(
            b.take && matches!(a.state.as_str(), "draft" | "failed"),
            "conflict: {} already has this email{}",
            a.taker_name.as_deref().unwrap_or("another mail app"),
            if t.starts_with(&w.id) {
                " on another computer"
            } else {
                ""
            }
        );
    }
    if a.state == b.state && a.state != "scheduled" {
        return shown(s, &a, &w.account);
    }
    let ok = match b.state.as_str() {
        "draft" | "scheduled" | "declined" | "failed" => open(&a.state),
        // It may have left just before it was withdrawn: say what is true.
        "sent" => a.state != "declined",
        _ => bail!("invalid: state is draft, scheduled, sent, declined or failed"),
    };
    ensure!(ok, "conflict: that email is already {}", a.state);
    let due = match (b.state.as_str(), b.at) {
        ("scheduled", None) => bail!("invalid: at says when it goes out"),
        ("scheduled", at) => at,
        _ => None,
    };
    let note = match b.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => {
            let n: String = n.split_whitespace().collect::<Vec<_>>().join(" ");
            Some(crate::guard::clean(
                s,
                &n.chars().take(MAX_NOTE).collect::<String>(),
            )?)
        }
        None => None,
    };
    let closed = (!open(&b.state)).then_some(now);
    let name = match b.by.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        Some(by) => by.to_string(),
        None => w.name.clone(),
    };
    s.conn().execute(
        "UPDATE srv_mail_asks SET state = ?2, due_at = ?3, note = ?4, taker = ?5, taker_name = ?6, updated_at = ?7, closed_at = ?8
         WHERE id = ?1",
        params![id, b.state, due, note, me, name, now, closed],
    )?;
    db::audit(
        s,
        &w.account,
        &format!("mail_ask_{}", b.state),
        &format!("request {id}"),
    )?;
    let a = find(s, id)?.context("not found: no such request")?;
    shown(s, &a, &w.account)
}

// MARK: routes

/// `POST /v1/mail/asks`: ask for a draft, a send, or a send later.
async fn r_ask(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AskB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| ask(s, &a.account, &a.device, b))).await?,
    ))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    post: Option<String>,
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    open: bool,
}

/// `GET /v1/mail/asks?post=&open=`: those on a post, or your own.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| list(s, &a.account, q.post.as_deref(), q.space.as_deref(), q.open))
        })
        .await?,
    ))
}

/// `POST /v1/mail/asks/{id}/withdraw`.
async fn r_withdraw(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| withdraw(s, &a.account, &id))).await?,
    ))
}

#[derive(Deserialize)]
struct InboxQ {
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    by: Option<String>,
}

/// `GET /v1/integration/mail?device=&by=`: the mail app fetches its person's.
async fn r_inbox(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<InboxQ>) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need(SCOPE)?;
    check_by(q.device.as_deref(), q.by.as_deref())?;
    Ok(Json(
        blocking(move || srv.with_store(|s| inbox(s, &w, q.device.as_deref(), q.by.as_deref())))
            .await?,
    ))
}

/// `POST /v1/integration/mail/{id} {state, device?, by?, at?, note?, take?}`: the
/// mail app says what became of one.
async fn r_report(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ReportB>,
) -> ApiResult {
    let w = writer(&srv, &h).await?;
    w.need(SCOPE)?;
    let out = blocking(move || {
        rate_ok(&srv, &w.id)?;
        srv.with_store(|s| report(s, &w, &id, b))
    })
    .await?;
    Ok(Json(out))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/mail/asks", get(r_list).post(r_ask))
        .route("/v1/mail/asks/{id}/withdraw", post(r_withdraw))
        .route("/v1/integration/mail", get(r_inbox))
        .route("/v1/integration/mail/{id}", post(r_report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address(" Ken@Example.com ").unwrap(), "Ken@Example.com");
        assert_eq!(
            address("\"Ken Ito\" <ken@example.com>").unwrap(),
            "Ken Ito <ken@example.com>"
        );
        for bad in [
            "",
            "ken",
            "ken@localhost",
            "a@b.c, d@e.f",
            "a@b.c\r\nBcc: d@e.f",
            "Ken <ken@example.com",
            "Ken <a@b.c> <d@e.f",
        ] {
            assert!(address(bad).is_err(), "{bad:?}");
        }
    }
}
