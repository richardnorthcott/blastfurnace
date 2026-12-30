// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Client approvals (feature `approvals.clients`): asking someone outside
//! the team, who has no account here, to approve a post.
//!
//! The client gets a mail with a link of their own. The page behind it shows
//! what they are asked about and takes "approve" or "not yet", with a few
//! words; they and the team can go on writing there. What the page shows is
//! a copy made when the team asked, so an approval is always of what the
//! client read: when the post changes afterwards the team sees that, and
//! asks again. Everything is kept, and @furnace says it on the post.
//!
//! The link holds a token in its fragment (`/approve#t=…`), which no server
//! log or referrer sees. The token is a MAC over the approval, the address
//! and a count that a new link raises, so none is stored. Whoever has the
//! link can answer, which is why a copied link is noted, and why an answer
//! here never counts as a sign-off ([`crate::signoffs`]).

use crate::desk::{clip, ip_key, limit};
use crate::mail::{clean_email, label_mac, mail_key, queue_server};
use crate::onboarding::invites::suppressed;
use crate::tuyeres::same;
use crate::{auth, blocking, db, guard, ApiResult, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardField, CommentKind, FileRef, Op};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_client_approvals(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    email TEXT NOT NULL,
    name TEXT NOT NULL,
    cc TEXT NOT NULL,
    lang TEXT NOT NULL,
    due_at INTEGER,
    state TEXT NOT NULL,
    round INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    files TEXT NOT NULL,
    asked_by TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    answered_at INTEGER,
    seen_at INTEGER,
    link INTEGER NOT NULL DEFAULT 1,
    copied_by TEXT,
    reminded_at INTEGER,
    mailed_at INTEGER,
    comment TEXT,
    origin TEXT
);
CREATE INDEX IF NOT EXISTS srv_client_approvals_space ON srv_client_approvals(space, asked_at);
CREATE INDEX IF NOT EXISTS srv_client_approvals_post ON srv_client_approvals(post);
CREATE INDEX IF NOT EXISTS srv_client_approvals_open ON srv_client_approvals(due_at) WHERE state = 'pending';
CREATE TABLE IF NOT EXISTS srv_client_approval_notes(
    id TEXT PRIMARY KEY,
    approval TEXT NOT NULL,
    at INTEGER NOT NULL,
    round INTEGER NOT NULL,
    who TEXT NOT NULL,
    account TEXT,
    name TEXT NOT NULL,
    what TEXT NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_client_approval_notes_a ON srv_client_approval_notes(approval, at);
"#;

const DAY: i64 = 86_400_000;
/// Longest reply, in characters.
const MAX_TEXT: usize = 5_000;
/// Most mails about one approval in a day.
const MAILS_A_DAY: u32 = 5;
/// Files bigger than this aren't handed to the client's page.
const MAX_FILE: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Row {
    id: String,
    space: String,
    post: String,
    email: String,
    name: String,
    cc: Vec<String>,
    lang: String,
    due_at: Option<i64>,
    /// `pending`, `approved`, `declined` or `cancelled`.
    state: String,
    round: i64,
    title: String,
    body: String,
    files: Vec<FileRef>,
    asked_by: String,
    asked_at: i64,
    answered_at: Option<i64>,
    seen_at: Option<i64>,
    link: i64,
    copied_by: Option<String>,
    reminded_at: Option<i64>,
    mailed_at: Option<i64>,
    comment: Option<String>,
    origin: Option<Value>,
}

const COLS: &str = "id, space, post, email, name, cc, lang, due_at, state, round, title, body, files, asked_by, asked_at,
    answered_at, seen_at, link, copied_by, reminded_at, mailed_at, comment, origin";

fn read(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let list = |t: String| serde_json::from_str(&t).unwrap_or_default();
    Ok(Row {
        id: r.get(0)?,
        space: r.get(1)?,
        post: r.get(2)?,
        email: r.get(3)?,
        name: r.get(4)?,
        cc: list(r.get(5)?),
        lang: r.get(6)?,
        due_at: r.get(7)?,
        state: r.get(8)?,
        round: r.get(9)?,
        title: r.get(10)?,
        body: r.get(11)?,
        files: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
        asked_by: r.get(13)?,
        asked_at: r.get(14)?,
        answered_at: r.get(15)?,
        seen_at: r.get(16)?,
        link: r.get(17)?,
        copied_by: r.get(18)?,
        reminded_at: r.get(19)?,
        mailed_at: r.get(20)?,
        comment: r.get(21)?,
        origin: r
            .get::<_, Option<String>>(22)?
            .and_then(|j| serde_json::from_str(&j).ok()),
    })
}

fn row(s: &Store, id: &str) -> Result<Row> {
    s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_client_approvals WHERE id = ?1"),
            [id],
            read,
        )
        .optional()?
        .context("not found: no such approval")
}

/// Someone of the team: a member who is neither a guest nor an agent.
fn team(s: &Store, space: &str, account: &str) -> Result<()> {
    let role = s.role(space, account)?.context("not found")?;
    ensure!(
        role != "guest" && role != "agent" && !s.person(account)?.agent,
        "forbidden: client approvals are for the team's people"
    );
    Ok(())
}

/// Whoever asked, and those who run the space, change an approval.
fn may_change(s: &Store, a: &Row, account: &str) -> Result<()> {
    team(s, &a.space, account)?;
    ensure!(
        a.asked_by == account || s.can(account, &a.space, "manage.posts")?,
        "forbidden: only whoever asked, or a space admin, can change this"
    );
    Ok(())
}

/// The post as it is: title, body and files.
fn now_is(s: &Store, space: &str, post: &str) -> Result<(String, String, Vec<FileRef>)> {
    let (title, body): (String, String) = s
        .conn()
        .query_row(
            "SELECT title, body FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0",
            params![post, space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such post")?;
    // What is on the post itself, not on its comments.
    let files = s
        .attachments(None, Some(post), None)?
        .into_iter()
        .filter(|f| f.target == post)
        .map(|f| f.file)
        .collect();
    Ok((title, body, files))
}

fn changed(s: &Store, a: &Row) -> bool {
    match now_is(s, &a.space, &a.post) {
        Ok((t, b, f)) => t != a.title || b != a.body || f != a.files,
        Err(_) => true,
    }
}

// MARK: the link

fn token(s: &Store, a: &Row) -> Result<String> {
    let mac = label_mac(
        &mail_key(s)?,
        "blastfurnace-client-approval-v1",
        &format!("{}\0{}", a.id, a.link),
        &a.email,
    );
    Ok(format!("{}.{}", a.id, &mac[..40]))
}

fn by_token(s: &Store, given: &str) -> Result<Row> {
    let gone = "not found: this link isn't valid any more";
    let (id, _) = given.split_once('.').context(gone)?;
    let a = row(s, id).map_err(|_| anyhow::anyhow!(gone))?;
    ensure!(
        same(token(s, &a)?.as_bytes(), given.as_bytes()) && a.state != "cancelled",
        gone
    );
    Ok(a)
}

fn link(srv: &Server, s: &Store, a: &Row) -> Result<String> {
    Ok(format!(
        "{}/approve#t={}",
        srv.config.public_url.trim_end_matches('/'),
        token(s, a)?
    ))
}

// MARK: words

/// One line, for a subject or a name.
fn line(t: &str, max: usize) -> String {
    clip(&t.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Words from outside: cleaned as everything from outside is, and unable
/// to mention anyone.
fn outside(s: &Store, t: &str) -> Result<String> {
    Ok(crate::forms::defang(&guard::clean(
        s,
        &clip(t.trim(), MAX_TEXT),
    )?))
}

fn day(ms: i64) -> String {
    blastfurnace_engine::day_key(ms, 0)
}

#[derive(Clone, Copy, PartialEq)]
enum Letter {
    Ask,
    Again,
    Remind,
    Reply,
}

fn letter(
    srv: &Server,
    s: &Store,
    a: &Row,
    why: Letter,
    by: &str,
    said: &str,
) -> Result<(String, String)> {
    let (link, server) = (link(srv, s, a)?, &srv.config.name);
    let title = line(&a.title, 150);
    let ja = a.lang == "ja";
    let subject = match (why, ja) {
        (Letter::Ask, false) => format!("Your approval, please: {title}"),
        (Letter::Again, false) => format!("Changed, please look again: {title}"),
        (Letter::Remind, false) => format!("Reminder: {title}"),
        (Letter::Reply, false) => format!("{by} replied: {title}"),
        (Letter::Ask, true) => format!("ご承認のお願い：{title}"),
        (Letter::Again, true) => format!("変更しました。もう一度ご確認ください：{title}"),
        (Letter::Remind, true) => format!("ご確認のお願い（再送）：{title}"),
        (Letter::Reply, true) => format!("{by}さんからの返信：{title}"),
    };
    let mut t = String::new();
    let mut p = |x: String| {
        t.push_str(&x);
        t.push_str("\n\n");
    };
    if ja {
        if !a.name.is_empty() {
            p(format!("{}様", a.name));
        }
        p(match why {
            Letter::Ask => format!("{by}さんが「{title}」の承認をお願いしています。"),
            Letter::Again => {
                format!("{by}さんが「{title}」を変更しました。もう一度ご確認ください。")
            }
            Letter::Remind => format!("「{title}」へのご回答をお待ちしています。"),
            Letter::Reply => format!("{by}さんが「{title}」について返信しました。"),
        });
    } else {
        if !a.name.is_empty() {
            p(format!("Hello {},", a.name));
        }
        p(match why {
            Letter::Ask => format!("{by} asks for your approval of “{title}”."),
            Letter::Again => format!("{by} changed “{title}”. Please look at it again."),
            Letter::Remind => format!("“{title}” is still waiting for your answer."),
            Letter::Reply => format!("{by} replied about “{title}”."),
        });
    }
    if !said.is_empty() {
        p(said.to_string());
    }
    if let (Some(d), true) = (a.due_at, a.state == "pending") {
        p(if ja {
            format!("期限：{}", day(d))
        } else {
            format!("Please answer by {}.", day(d))
        });
    }
    p(if ja {
        format!(
            "こちらから内容を見て、承認または返信ができます。アカウントは必要ありません。\n{link}"
        )
    } else {
        format!("See it and answer here. You don't need an account:\n{link}")
    });
    p(if ja {
        format!("このリンクはあなた専用です。リンクを知っている人は誰でも回答できるため、転送しないでください。\n\n{server}")
    } else {
        format!("The link is yours alone: anyone who has it can answer for you, so please don't pass it on.\n\n{server}")
    });
    Ok((subject, guard::outbound(s, &t)))
}

/// Mails the client; answers `sent`, or why not.
fn mail(
    srv: &Server,
    s: &Store,
    a: &Row,
    why: Letter,
    by: &str,
    said: &str,
) -> Result<&'static str> {
    if !crate::onboarding::email::ready(s)? {
        return Ok("no_mail");
    }
    if suppressed(s, &a.email)?.is_some() {
        return Ok("suppressed");
    }
    if limit(&format!("ca:{}", a.id), MAILS_A_DAY, DAY).is_err()
        || limit(&format!("ca-to:{}", a.email), 30, DAY).is_err()
    {
        return Ok("limited");
    }
    let (subject, text) = letter(srv, s, a, why, by, said)?;
    queue_server(
        srv,
        s,
        &new_id("mo"),
        &a.email,
        &format!("{by} ({})", srv.config.name),
        &subject,
        &text,
        "client_approval",
    )?;
    s.conn().execute(
        "UPDATE srv_client_approvals SET mailed_at = ?2 WHERE id = ?1",
        params![a.id, now_ms()],
    )?;
    crate::mail::wake();
    Ok("sent")
}

// MARK: what is kept

/// `who` is `client` or `team`; `what` is `asked`, `again`, `approved`,
/// `declined`, `reply`, `cancelled` or `copied`.
#[allow(clippy::too_many_arguments)]
fn note(
    s: &Store,
    a: &Row,
    who: &str,
    account: Option<&str>,
    name: &str,
    what: &str,
    text: &str,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_client_approval_notes(id, approval, at, round, who, account, name, what, text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![new_id("cn"), a.id, now_ms(), a.round, who, account, name, what, text],
    )?;
    Ok(())
}

fn client_name(a: &Row) -> &str {
    if a.name.is_empty() {
        &a.email
    } else {
        &a.name
    }
}

/// What @furnace writes on the post, with a card, naming whoever wants to
/// know. The first is the thread the rest go under.
fn say(srv: &Server, s: &mut Store, a: &Row, body: &str, tell: bool) -> Result<()> {
    if s.role(&a.space, &srv.bot.account)?.is_none() || now_is(s, &a.space, &a.post).is_err() {
        return Ok(());
    }
    let mut body = body.to_string();
    if tell {
        let mut names = vec![];
        for p in std::iter::once(&a.asked_by).chain(&a.cc) {
            if s.role(&a.space, p)?.is_some() {
                names.push(format!("@{}", s.person(p)?.handle));
            }
        }
        names.dedup();
        if !names.is_empty() {
            body.push_str(&format!("\n\n{}", names.join(" ")));
        }
    }
    let f = |label: &str, value: String| CardField {
        label: label.into(),
        value,
    };
    // Not how it stands: this stays as written, and the approval moves on.
    let mut fields = vec![f("Client", client_name(a).to_string())];
    if let Some(d) = a.due_at {
        fields.push(f("Due", day(d)));
    }
    let comment = new_id("c");
    srv.wf_apply(
        s,
        &a.space,
        Op::CommentCreate {
            comment: comment.clone(),
            post: a.post.clone(),
            parent: a.comment.clone(),
            body,
            // What the team did itself is a note, not talk that needs anyone.
            comment_kind: if tell {
                CommentKind::Comment
            } else {
                CommentKind::System
            },
            anchor: None,
            card: Some(Card {
                kind: "client_approval".into(),
                title: line(&a.title, 200),
                fields,
                actions: vec![],
            }),
        },
    )?;
    if a.comment.is_none() {
        s.conn().execute(
            "UPDATE srv_client_approvals SET comment = ?2 WHERE id = ?1",
            params![a.id, comment],
        )?;
    }
    Ok(())
}

/// An approval as the team's apps show it.
fn view(s: &Store, a: &Row) -> Result<Value> {
    let notes: Vec<Value> = s
        .conn()
        .prepare_cached(
            "SELECT at, round, who, account, name, what, text FROM srv_client_approval_notes
             WHERE approval = ?1 ORDER BY at, rowid",
        )?
        .query_map([&a.id], |r| {
            Ok(json!({"at": r.get::<_, i64>(0)?, "round": r.get::<_, i64>(1)?, "who": r.get::<_, String>(2)?,
                "account": r.get::<_, Option<String>>(3)?, "name": r.get::<_, String>(4)?,
                "what": r.get::<_, String>(5)?, "text": r.get::<_, String>(6)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let cc: Vec<Value> =
        a.cc.iter()
            .map(|p| Ok(serde_json::to_value(s.person(p)?)?))
            .collect::<Result<_>>()?;
    let mut v = json!({
        "id": a.id, "space": a.space, "post": a.post, "title": a.title, "state": a.state, "round": a.round,
        "client": {"email": a.email, "name": a.name}, "cc": cc, "lang": a.lang, "due_at": a.due_at,
        "late": a.state == "pending" && a.due_at.is_some_and(|d| d + DAY <= now_ms()),
        "asked_by": s.person(&a.asked_by)?, "asked_at": a.asked_at, "answered_at": a.answered_at,
        "seen_at": a.seen_at, "mailed_at": a.mailed_at, "link_copied": a.copied_by.is_some(),
        "changed": a.state != "cancelled" && a.origin.is_none() && changed(s, a), "notes": notes,
    });
    if let Some(o) = &a.origin {
        v["brought"] = o.clone();
        if let Some(n) = o["asked_by"].as_str() {
            v["asked_by"] =
                json!({"id": format!("name:{n}"), "handle": "", "name": n, "agent": false});
        }
    }
    Ok(v)
}

// MARK: what the team does

#[derive(Debug, Default, Deserialize)]
pub struct Ask {
    pub post: String,
    pub email: String,
    #[serde(default)]
    pub name: String,
    /// People of the team who are told of the answer too: account ids.
    #[serde(default)]
    pub cc: Vec<String>,
    /// The last day to answer (ms).
    pub due_at: Option<i64>,
    /// The language the client is written to in: `en` or `ja`.
    #[serde(default)]
    pub lang: String,
    /// A few words for the mail.
    #[serde(default)]
    pub message: String,
}

fn check_cc(s: &Store, space: &str, cc: &[String]) -> Result<Vec<String>> {
    ensure!(cc.len() <= 20, "invalid: at most 20 people are told");
    let mut out = vec![];
    for p in cc {
        ensure!(
            s.role(space, p)?.is_some(),
            "invalid: whoever is told must be in the workspace"
        );
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    Ok(out)
}

pub fn ask(srv: &Server, s: &mut Store, me: &str, q: &Ask) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [&q.post], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found: no such post")?;
    team(s, &space, me)?;
    ensure!(
        s.space_e2ee(&space)? != Some(true),
        "e2ee: a client can't be asked about something in an end-to-end encrypted workspace (the server can't show it)"
    );
    ensure!(
        s.role(&space, &srv.bot.account)?.is_some(),
        "invalid: add @furnace to the workspace first; it tells the team what the client says"
    );
    ensure!(
        q.due_at.is_none_or(|d| d > now_ms() - DAY),
        "invalid: the day to answer by is past"
    );
    limit(&format!("ca-by:{me}"), 40, 3_600_000)?;
    let (title, body, files) = now_is(s, &space, &q.post)?;
    let email = clean_email(&q.email)?;
    let twice: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_client_approvals WHERE post = ?1 AND email = ?2 AND state = 'pending')",
        params![q.post, email],
        |r| r.get(0),
    )?;
    ensure!(
        !twice,
        "invalid: that client is being asked about this already"
    );
    let a = Row {
        id: new_id("ca"),
        email,
        name: line(&q.name, 80),
        cc: check_cc(s, &space, &q.cc)?,
        lang: if q.lang == "ja" { "ja" } else { "en" }.into(),
        due_at: q.due_at,
        state: "pending".into(),
        round: 1,
        title,
        body,
        files,
        asked_by: me.into(),
        asked_at: now_ms(),
        answered_at: None,
        seen_at: None,
        link: 1,
        copied_by: None,
        reminded_at: None,
        mailed_at: None,
        comment: None,
        origin: None,
        post: q.post.clone(),
        space,
    };
    insert(s, &a)?;
    let by = s.person(me)?.name;
    let said = clip(q.message.trim(), 2000);
    note(s, &a, "team", Some(me), &by, "asked", &said)?;
    say(
        srv,
        s,
        &a,
        &format!(
            "{by} asked {} to approve this.",
            crate::forms::defang(client_name(&a))
        ),
        false,
    )?;
    let sent = mail(srv, s, &a, Letter::Ask, &by, &said)?;
    db::audit(
        s,
        me,
        "client_approval_ask",
        &format!("{} {}", a.id, a.post),
    )?;
    let mut v = view(s, &row(s, &a.id)?)?;
    v["mail"] = json!(sent);
    Ok(v)
}

fn insert(s: &Store, a: &Row) -> Result<bool> {
    let n = s.conn().execute(
        &format!(
            "INSERT OR IGNORE INTO srv_client_approvals({COLS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)"
        ),
        params![
            a.id, a.space, a.post, a.email, a.name, serde_json::to_string(&a.cc)?, a.lang, a.due_at, a.state, a.round,
            a.title, a.body, serde_json::to_string(&a.files)?, a.asked_by, a.asked_at, a.answered_at, a.seen_at,
            a.link, a.copied_by, a.reminded_at, a.mailed_at, a.comment,
            a.origin.as_ref().map(Value::to_string)
        ],
    )?;
    Ok(n > 0)
}

#[derive(Debug, Default, Deserialize)]
pub struct Change {
    /// `again` (show the post as it is now and ask anew), `remind`,
    /// `reply`, `cancel`, `link` (get the link, to send it another way),
    /// `new_link` (the old one stops working) or `set`.
    #[serde(rename = "do")]
    pub what: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "given")]
    pub due_at: Option<Option<i64>>,
    pub cc: Option<Vec<String>>,
}

/// Tells null from left out.
fn given<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(d).map(Some)
}

pub fn change(srv: &Server, s: &mut Store, me: &str, id: &str, c: &Change) -> Result<Value> {
    let mut a = row(s, id)?;
    // Anyone on the team may write to the client; the rest is for whoever
    // asked and those who run the space.
    if c.what == "reply" {
        team(s, &a.space, me)?;
    } else {
        may_change(s, &a, me)?;
    }
    ensure!(
        a.state != "cancelled",
        "invalid: that approval was withdrawn"
    );
    let by = s.person(me)?.name;
    let text = clip(c.text.trim(), MAX_TEXT);
    let mut out = json!({});
    match c.what.as_str() {
        "set" => {
            if let Some(d) = c.due_at {
                a.due_at = d;
                a.reminded_at = None;
            }
            if let Some(cc) = &c.cc {
                a.cc = check_cc(s, &a.space, cc)?;
            }
            s.conn().execute(
                "UPDATE srv_client_approvals SET due_at = ?2, cc = ?3, reminded_at = ?4 WHERE id = ?1",
                params![a.id, a.due_at, serde_json::to_string(&a.cc)?, a.reminded_at],
            )?;
        }
        "again" => {
            let (title, body, files) = now_is(s, &a.space, &a.post)?;
            // One brought from elsewhere becomes one of ours.
            if a.origin.is_some() {
                clean_email(&a.email)
                    .context("invalid: no address came with this one; ask anew instead")?;
                a.asked_by = me.into();
                a.origin = None;
            }
            (a.title, a.body, a.files) = (title, body, files);
            a.round += 1;
            a.state = "pending".into();
            a.answered_at = None;
            if let Some(d) = c.due_at {
                a.due_at = d;
            }
            s.conn().execute(
                "UPDATE srv_client_approvals SET title = ?2, body = ?3, files = ?4, round = ?5, state = 'pending',
                   answered_at = NULL, reminded_at = NULL, seen_at = NULL, due_at = ?6, origin = NULL, asked_by = ?7 WHERE id = ?1",
                params![a.id, a.title, a.body, serde_json::to_string(&a.files)?, a.round, a.due_at, a.asked_by],
            )?;
            note(s, &a, "team", Some(me), &by, "again", &text)?;
            say(
                srv,
                s,
                &a,
                &format!(
                    "{by} asked {} again, with the post as it is now.",
                    crate::forms::defang(client_name(&a))
                ),
                false,
            )?;
            out["mail"] = json!(mail(srv, s, &a, Letter::Again, &by, &text)?);
        }
        "remind" => {
            ensure!(a.state == "pending", "invalid: the client has answered");
            out["mail"] = json!(mail(srv, s, &a, Letter::Remind, &by, &text)?);
        }
        "reply" => {
            ensure!(!text.is_empty(), "invalid: write something");
            ensure!(
                a.origin.is_none(),
                "invalid: this one was brought from another tool; ask again first"
            );
            note(s, &a, "team", Some(me), &by, "reply", &text)?;
            say(
                srv,
                s,
                &a,
                &format!(
                    "{by} to {}:\n\n{text}",
                    crate::forms::defang(client_name(&a))
                ),
                false,
            )?;
            out["mail"] = json!(mail(srv, s, &a, Letter::Reply, &by, &text)?);
        }
        "cancel" => {
            a.state = "cancelled".into();
            s.conn().execute(
                "UPDATE srv_client_approvals SET state = 'cancelled', answered_at = ?2 WHERE id = ?1",
                params![a.id, now_ms()],
            )?;
            note(s, &a, "team", Some(me), &by, "cancelled", &text)?;
            say(srv, s, &a, &format!("{by} withdrew this approval."), false)?;
        }
        "link" | "new_link" => {
            ensure!(
                a.origin.is_none(),
                "invalid: this one was brought from another tool; ask again first"
            );
            if c.what == "new_link" {
                a.link += 1;
            }
            s.conn().execute(
                "UPDATE srv_client_approvals SET link = ?2, copied_by = ?3 WHERE id = ?1",
                params![a.id, a.link, me],
            )?;
            // With the link, an answer may not be the client's own.
            if a.copied_by.is_none() || c.what == "new_link" {
                note(s, &a, "team", Some(me), &by, "copied", "")?;
            }
            db::audit(s, me, "client_approval_link", &a.id)?;
            out["link"] = json!(link(srv, s, &a)?);
        }
        _ => bail!("invalid: do is again, remind, reply, cancel, link, new_link or set"),
    }
    let mut v = view(s, &row(s, id)?)?;
    for (k, x) in out.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    Ok(v)
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQ {
    pub space: Option<String>,
    pub post: Option<String>,
    pub state: Option<String>,
}

/// The approvals of the viewer's spaces, newest first.
pub fn list(s: &Store, me: &str, q: &ListQ) -> Result<Value> {
    if s.person(me)?.agent {
        bail!("forbidden: client approvals are for the team's people");
    }
    let rows: Vec<Row> = s
        .conn()
        .prepare(&format!(
            "SELECT {COLS} FROM srv_client_approvals a WHERE (?2 IS NULL OR space = ?2) AND (?3 IS NULL OR post = ?3)
               AND (?4 IS NULL OR state = ?4)
               AND EXISTS(SELECT 1 FROM members m WHERE m.space = a.space AND m.account = ?1 AND m.role NOT IN ('guest', 'agent'))
             ORDER BY asked_at DESC, id LIMIT 500"
        ))?
        .query_map(params![me, q.space, q.post, q.state], read)?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for a in &rows {
        out.push(view(s, a)?);
    }
    Ok(json!({ "approvals": out, "can_mail": crate::onboarding::email::ready(s)? }))
}

// MARK: brought from another tool

/// An approval as another tool kept it, with what was said there.
#[derive(Debug, Clone, Default)]
pub struct Brought {
    /// `ca_…`, the same on every run: a second one adds nothing.
    pub id: String,
    /// The post it was put on, in this space.
    pub space: String,
    pub post: String,
    pub client_name: String,
    /// Empty when it isn't known.
    pub client_email: String,
    /// `pending`, `approved` or `declined`.
    pub state: String,
    pub asked_by: String,
    pub asked_at: i64,
    pub answered_at: Option<i64>,
    pub due_at: Option<i64>,
    /// The tool's name, and the approval's address there.
    pub from: String,
    pub url: Option<String>,
    pub notes: Vec<BroughtNote>,
}

#[derive(Debug, Clone, Default)]
pub struct BroughtNote {
    pub at: i64,
    pub client: bool,
    pub name: String,
    /// `approved`, `declined` or `reply`.
    pub what: String,
    pub text: String,
}

/// Keeps one, marked as brought from that tool. Nobody is mailed or told,
/// and the client gets no link until someone asks them again here. Answers
/// whether it was new.
pub fn bring(srv: &Server, s: &Store, b: &Brought) -> Result<bool> {
    blastfurnace_proto::check_id(&b.id)?;
    ensure!(
        matches!(b.state.as_str(), "pending" | "approved" | "declined"),
        "an approval is pending, approved or declined"
    );
    let (title, body, files) = now_is(s, &b.space, &b.post)?;
    let a = Row {
        id: b.id.clone(),
        space: b.space.clone(),
        post: b.post.clone(),
        email: clean_email(&b.client_email).unwrap_or_default(),
        name: line(&b.client_name, 80),
        cc: vec![],
        lang: "en".into(),
        due_at: b.due_at,
        state: b.state.clone(),
        round: 1,
        title,
        body,
        files,
        asked_by: srv.bot.account.clone(),
        asked_at: b.asked_at,
        answered_at: b.answered_at,
        seen_at: None,
        link: 1,
        copied_by: None,
        reminded_at: None,
        mailed_at: None,
        comment: None,
        origin: Some(json!({"from": b.from, "url": b.url, "asked_by": line(&b.asked_by, 80)})),
    };
    if !insert(s, &a)? {
        return Ok(false);
    }
    for (i, n) in b.notes.iter().enumerate() {
        ensure!(
            matches!(n.what.as_str(), "approved" | "declined" | "reply"),
            "a note says approved, declined or reply"
        );
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_client_approval_notes(id, approval, at, round, who, account, name, what, text)
             VALUES (?1, ?2, ?3, 1, ?4, NULL, ?5, ?6, ?7)",
            params![
                format!("cn_{}_{i}", b.id.trim_start_matches("ca_")),
                b.id,
                n.at,
                if n.client { "client" } else { "team" },
                line(&n.name, 80),
                n.what,
                guard::clean(s, &clip(n.text.trim(), MAX_TEXT))?
            ],
        )?;
    }
    Ok(true)
}

// MARK: what the client does

/// What the page shows.
fn public(srv: &Server, s: &Store, a: &Row) -> Result<Value> {
    let notes: Vec<Value> = s
        .conn()
        .prepare_cached(
            "SELECT at, who, name, what, text FROM srv_client_approval_notes
             WHERE approval = ?1 AND what != 'copied' ORDER BY at, rowid",
        )?
        .query_map([&a.id], |r| {
            Ok(json!({"at": r.get::<_, i64>(0)?, "who": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                "what": r.get::<_, String>(3)?, "text": r.get::<_, String>(4)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let files: Vec<Value> = a
        .files
        .iter()
        .map(|f| json!({"id": f.id, "name": f.name, "mime": f.mime, "size": f.size}))
        .collect();
    Ok(json!({
        "server": srv.config.name, "lang": a.lang, "title": a.title, "body": a.body, "files": files,
        "asked_by": s.person(&a.asked_by)?.name, "client": client_name(a), "due_at": a.due_at, "state": a.state,
        "round": a.round, "answered_at": a.answered_at, "notes": notes,
    }))
}

fn seen(srv: &Server, s: &Store, given: &str) -> Result<Value> {
    let a = by_token(s, given)?;
    if a.seen_at.is_none() {
        s.conn().execute(
            "UPDATE srv_client_approvals SET seen_at = ?2 WHERE id = ?1",
            params![a.id, now_ms()],
        )?;
    }
    public(srv, s, &a)
}

#[derive(Debug, Default, Deserialize)]
struct Answer {
    /// `approve`, `not_yet`, or empty to only write something.
    #[serde(default)]
    answer: String,
    #[serde(default)]
    text: String,
    /// The round the client read.
    round: i64,
}

fn answer(srv: &Server, s: &mut Store, given: &str, q: &Answer) -> Result<Value> {
    let mut a = by_token(s, given)?;
    limit(&format!("ca-n:{}", a.id), 60, DAY)?;
    ensure!(
        q.round == a.round,
        "conflict: this was changed since you opened it; read it again first"
    );
    let text = outside(s, &q.text)?;
    let name = client_name(&a).to_string();
    let (what, state) = match q.answer.as_str() {
        "" => {
            ensure!(!text.is_empty(), "invalid: write something");
            ("reply", None)
        }
        "approve" => ("approved", Some("approved")),
        "not_yet" => ("declined", Some("declined")),
        _ => bail!("invalid: the answer is approve or not_yet"),
    };
    if let Some(st) = state {
        // A "not yet" can turn into a yes; a yes stands.
        ensure!(
            a.state != "approved",
            "conflict: you have approved this already"
        );
        a.state = st.into();
        a.answered_at = Some(now_ms());
        s.conn().execute(
            "UPDATE srv_client_approvals SET state = ?2, answered_at = ?3 WHERE id = ?1",
            params![a.id, a.state, a.answered_at],
        )?;
    }
    note(s, &a, "client", None, &name, what, &text)?;
    let shown = crate::forms::defang(&name);
    let mut said = match what {
        "approved" => format!("{shown} approved this."),
        "declined" => format!("{shown} answered: not yet."),
        _ => format!("{shown} wrote:"),
    };
    if !text.is_empty() {
        said.push_str(&format!("\n\n{text}"));
    }
    say(srv, s, &a, &said, true)?;
    public(srv, s, &a)
}

/// Reminds clients the day before an answer is due, once.
pub fn remind_due(srv: &Server, s: &Store, now: i64) -> Result<usize> {
    let due: Vec<Row> = s
        .conn()
        .prepare_cached(&format!(
            "SELECT {COLS} FROM srv_client_approvals
             WHERE state = 'pending' AND origin IS NULL AND reminded_at IS NULL AND due_at IS NOT NULL
               AND due_at <= ?1 + ?2 AND due_at > ?1 - ?2 AND coalesce(mailed_at, asked_at) < ?1 - ?2 LIMIT 50"
        ))?
        .query_map([now, DAY], read)?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for a in due {
        s.conn().execute(
            "UPDATE srv_client_approvals SET reminded_at = ?2 WHERE id = ?1",
            params![a.id, now],
        )?;
        // Not about a post that is gone, nor for someone who has left.
        if now_is(s, &a.space, &a.post).is_err() || s.role(&a.space, &a.asked_by)?.is_none() {
            continue;
        }
        let by = s.person(&a.asked_by)?.name;
        if mail(srv, s, &a, Letter::Remind, &by, "")? == "sent" {
            n += 1;
        }
    }
    Ok(n)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        loop {
            let s2 = srv.clone();
            let r = blocking(move || s2.with_store(|s| remind_due(&s2, s, now_ms()))).await;
            if let Err(e) = r {
                crate::report!("client approvals: {}", e.1);
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/client-approvals", get(r_list).post(r_ask))
        .route("/v1/client-approvals/{id}", post(r_change))
        .route("/v1/public/approval", get(r_seen).post(r_answer))
        .route("/v1/public/approval/file/{id}", get(r_file))
        .route("/approve", get(r_page))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

/// Client approvals of the spaces you're in, newest first.
async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let me = auth(&srv, &h).await?.account;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &me, &q))).await?,
    ))
}

/// Asks a client to approve a post.
async fn r_ask(State(srv): State<Shared>, h: HeaderMap, Json(q): Json<Ask>) -> ApiResult {
    let me = auth(&srv, &h).await?.account;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| ask(&s2, s, &me, &q))).await?;
    srv.notify_pub();
    Ok(Json(v))
}

/// Asks again, reminds, replies, withdraws, or gets the client's link.
async fn r_change(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(c): Json<Change>,
) -> ApiResult {
    let me = auth(&srv, &h).await?.account;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| change(&s2, s, &me, &id, &c))).await?;
    srv.notify_pub();
    Ok(Json(v))
}

fn given_token(h: &HeaderMap) -> String {
    h.get("x-approval-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

/// What a client is asked about, by the token in their link.
async fn r_seen(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> ApiResult {
    limit(&format!("ca-r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    let t = given_token(&h);
    Ok(Json(
        blocking(move || srv.with_store(|s| seen(&srv, s, &t))).await?,
    ))
}

/// A client's answer, or a few words.
async fn r_answer(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Answer>,
) -> ApiResult {
    limit(&format!("ca-w:{}", ip_key(&addr, &h)), 30, 3_600_000)?;
    let t = given_token(&h);
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| answer(&s2, s, &t, &q))).await?;
    srv.notify_pub();
    Ok(Json(v))
}

/// A file a client is asked about, while it is still on the post.
async fn r_file(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, crate::ApiError> {
    limit(&format!("ca-f:{}", ip_key(&addr, &h)), 60, 60_000)?;
    let t = given_token(&h);
    let (mime, bytes) = blocking(move || {
        srv.with_store(|s| {
            let a = by_token(s, &t)?;
            let f = a
                .files
                .iter()
                .find(|f| f.id == id)
                .context("not found: no such file")?;
            ensure!(
                now_is(s, &a.space, &a.post)?.2.iter().any(|x| x.id == id),
                "not found: the team took that file away"
            );
            let b = crate::attachments::read_bytes(&srv, s, &id, MAX_FILE)?
                .context("invalid: that file is too big to show here; ask the team for it")?;
            // Only pictures keep their type: nothing else is opened here.
            let mime = match f.mime.as_str() {
                m @ ("image/png" | "image/jpeg" | "image/gif" | "image/webp") => m.to_string(),
                _ => "application/octet-stream".into(),
            };
            Ok((mime, b))
        })
    })
    .await?;
    Ok((
        [
            ("content-type", mime),
            ("content-disposition", "attachment".into()),
            ("x-content-type-options", "nosniff".into()),
            ("cache-control", "private, no-store".into()),
        ],
        bytes,
    )
        .into_response())
}

const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob:; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

async fn r_page() -> Response {
    (
        [
            ("content-security-policy", PAGE_CSP),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("cache-control", "no-store"),
        ],
        Html(include_str!("approve.html")),
    )
        .into_response()
}
