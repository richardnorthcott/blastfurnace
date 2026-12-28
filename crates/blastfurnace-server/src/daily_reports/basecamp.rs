// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Daily reports and Basecamp's Automatic Check-ins (feature
//! `daily_reports.basecamp`): one answer serves both.
//!
//! A space admin ties the space's daily reports to one check-in question,
//! through a Basecamp connection of the space. From then on:
//!
//! - answers people write in Basecamp appear on the day's post, and one by
//!   someone we know there counts as their report;
//! - a report sent here is also that person's answer in Basecamp, changed or
//!   taken back when the report is.
//!
//! **Whose name.** Basecamp writes an answer in the name of whoever's token
//! is used, and has no way to say it's somebody else's. So the space's
//! connection only reads. An answer is written with its person's own
//! sign-in or not at all, and only a sign-in says who someone is there:
//! names and addresses are never matched. The sign-in is for one question;
//! when an admin picks another, each person decides again.

use super::*;
use crate::basecamp as bc;
use crate::signin_code::{self, Code};
use anyhow::anyhow;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_daily_basecamp(
    space TEXT PRIMARY KEY,
    connection TEXT NOT NULL,
    question TEXT NOT NULL,
    title TEXT NOT NULL,
    project TEXT NOT NULL,
    url TEXT NOT NULL DEFAULT '',
    read_at INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE TABLE IF NOT EXISTS srv_daily_basecamp_people(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    account TEXT NOT NULL,
    secret TEXT NOT NULL DEFAULT '{}',
    -- Who they are in Basecamp; null until they have signed in.
    person TEXT,
    name TEXT,
    tried_at INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    UNIQUE(space, account)
);
CREATE TABLE IF NOT EXISTS srv_daily_answers(
    space TEXT NOT NULL,
    day TEXT NOT NULL,
    answer TEXT NOT NULL,
    comment TEXT NOT NULL,
    -- Whose report it is, when known.
    account TEXT,
    -- Written there from here, not the other way.
    ours INTEGER NOT NULL,
    -- Of what was written, or when it last changed there.
    version TEXT NOT NULL,
    PRIMARY KEY(space, answer)
);
"#;

/// How often Basecamp is read, and a person's failed answer tried again.
const EVERY: i64 = 5 * 60_000;
/// The longest one space may hold up the others.
const PATIENCE: Duration = Duration::from_secs(45);
const PAGES: usize = 10;
const ANSWER_CARD: &str = "basecamp_answer";

struct Link {
    connection: String,
    question: String,
    title: String,
    project: String,
    url: String,
    read_at: i64,
    error: Option<String>,
}

fn link(s: &Store, space: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            "SELECT connection, question, title, project, url, read_at, error FROM srv_daily_basecamp WHERE space = ?1",
            [space],
            |r| {
                Ok(Link {
                    connection: r.get(0)?,
                    question: r.get(1)?,
                    title: r.get(2)?,
                    project: r.get(3)?,
                    url: r.get(4)?,
                    read_at: r.get(5)?,
                    error: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// For [`super::view`]: the question, and the viewer's own sign-in.
pub(super) fn view(s: &Store, space: &str, viewer: &str) -> Result<Value> {
    let connections: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_basecamp WHERE space = ?1 AND status = 'connected'",
        [space],
        |r| r.get(0),
    )?;
    let me: Option<(Option<String>, Option<String>, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT person, name, error FROM srv_daily_basecamp_people WHERE space = ?1 AND account = ?2",
            [space, viewer],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (person, name, error) = me.unwrap_or_default();
    Ok(json!({
        "connections": connections,
        "question": link(s, space)?.map(|l| json!({
            "connection": l.connection, "id": l.question, "title": l.title, "project": l.project, "url": l.url, "error": l.error,
        })),
        "me": {"connected": person.is_some(), "name": name, "error": error},
    }))
}

// MARK: Asking Basecamp

/// Someone's way in: the connection's own, or a person's.
struct Door {
    api: String,
    token: String,
}

/// Through the space's connection, to read.
async fn space_door(srv: &Shared, connection: &str) -> Result<Door> {
    let (api, token) = bc::door(srv, connection).await?;
    Ok(Door { api, token })
}

/// Through a person's own sign-in, to write as them.
async fn person_door(srv: &Shared, connection: &str, id: &str) -> Result<Door> {
    let c = bc::load(srv, connection)?;
    let api = c.api.clone().context("Basecamp needs signing in")?;
    let secret: String = srv.with_store(|s| {
        Ok(s.conn().query_row(
            "SELECT secret FROM srv_daily_basecamp_people WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?)
    })?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    if sec["expires_at"].as_i64().unwrap_or(i64::MAX) < now_ms() + 60_000 {
        let refresh = sec["refresh_token"]
            .as_str()
            .context("sign in to Basecamp again")?
            .to_string();
        let v = bc::token(srv, &c, &[("type", "refresh"), ("refresh_token", &refresh)]).await?;
        keep_token(&mut sec, &v)?;
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_daily_basecamp_people SET secret = ?2 WHERE id = ?1",
                params![id, sec.to_string()],
            )?;
            Ok(())
        })?;
    }
    Ok(Door {
        api,
        token: sec["access_token"]
            .as_str()
            .context("sign in to Basecamp again")?
            .to_string(),
    })
}

fn keep_token(sec: &mut Value, v: &Value) -> Result<()> {
    ensure!(v["access_token"].is_string(), "Basecamp gave no token");
    sec["access_token"] = v["access_token"].clone();
    if v["refresh_token"].is_string() {
        sec["refresh_token"] = v["refresh_token"].clone();
    }
    if let Some(e) = v["expires_in"].as_i64() {
        sec["expires_at"] = json!(now_ms() + e * 1000);
    }
    Ok(())
}

/// One request. The status comes back for the caller to judge.
async fn call(
    d: &Door,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, bool, Value)> {
    let mut q = bc::http()?
        .request(method, format!("{}{path}", d.api))
        .bearer_auth(&d.token);
    if let Some(b) = body {
        q = q.json(&b);
    }
    let r = q
        .send()
        .await
        .map_err(|e| anyhow!("Basecamp didn't answer: {}", e.without_url()))?;
    let more = r
        .headers()
        .get("link")
        .and_then(|l| l.to_str().ok())
        .is_some_and(|l| l.contains("rel=\"next\""));
    Ok((
        r.status().as_u16(),
        more,
        r.json().await.unwrap_or(Value::Null),
    ))
}

fn good(status: u16) -> Result<()> {
    match status {
        200..=299 => Ok(()),
        401 => bail!("Basecamp wants a new sign-in"),
        403 | 404 => bail!("Basecamp says this sign-in can't reach the question"),
        429 => bail!("Basecamp asks to slow down"),
        n => bail!("Basecamp answered {n}"),
    }
}

/// Every item of a list, a page at a time. The pages are counted, not taken
/// from the answer's own links, so the token goes to the same place always.
async fn all(d: &Door, path: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for page in 1..=PAGES {
        let sep = if path.contains('?') { '&' } else { '?' };
        let (status, more, v) = call(
            d,
            reqwest::Method::GET,
            &format!("{path}{sep}page={page}"),
            None,
        )
        .await?;
        good(status)?;
        let items = match v {
            Value::Array(a) => a,
            _ => bail!("Basecamp's answer wasn't a list"),
        };
        let empty = items.is_empty();
        out.extend(items);
        if empty || !more {
            return Ok(out);
        }
    }
    Ok(out)
}

/// An id Basecamp gave, which goes into addresses: digits only.
fn number(v: &Value) -> Option<String> {
    let t = match v {
        Value::Number(n) => n.to_string(),
        Value::String(t) => t.clone(),
        _ => return None,
    };
    (!t.is_empty() && t.len() <= 20 && t.bytes().all(|b| b.is_ascii_digit())).then_some(t)
}

// MARK: Words, both ways

static CITES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t]*\[\\\[\d+\\\]\]\(blastfurnace://[^)]*\)").unwrap());
static LINKS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[((?:\\.|[^\]\\])*)\]\(blastfurnace://[^)]*\)").unwrap());
static BOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*\*([^*]+)\*\*").unwrap());

/// A report as Basecamp's rich text. Links into Blastfurnace open nothing
/// for its readers, so only their words stay.
fn html(body: &str, note: Option<&str>) -> String {
    let t = CITES.replace_all(body, "");
    let t = LINKS.replace_all(&t, "$1").replace('\u{2060}', "");
    let line = |l: &str| {
        let safe = l
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace("\\[", "[")
            .replace("\\]", "]");
        BOLD.replace_all(&safe, "<strong>$1</strong>").into_owned()
    };
    let mut out = String::new();
    let mut list = false;
    for l in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let item = l.strip_prefix("- ").or_else(|| l.strip_prefix("* "));
        if item.is_some() != list {
            out.push_str(if list { "</ul>" } else { "<ul>" });
            list = !list;
        }
        match item {
            Some(i) => out.push_str(&format!("<li>{}</li>", line(i))),
            None => out.push_str(&format!("<div>{}</div>", line(l))),
        }
    }
    if list {
        out.push_str("</ul>");
    }
    if let Some(n) = note {
        out.push_str(&format!("<div><em>{}</em></div>", line(n)));
    }
    out
}

/// What stays the same when Basecamp tidies the tags.
fn gist(html: &str) -> String {
    bc::text_of(html).split_whitespace().collect()
}

fn hash(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

fn theirs(a: &Value) -> String {
    let who = a["creator"]["name"].as_str().unwrap_or("Someone");
    let text = bc::text_of(a["content"].as_str().unwrap_or(""));
    // From another company's app: it calls nobody here.
    facts::clip_lines(
        &format!("**{}** on Basecamp:\n\n{text}", who.replace('*', "")),
        20_000,
    )
    .replace('@', "@\u{2060}")
}

// MARK: Keeping both the same

/// A report that isn't in Basecamp yet as it is here.
struct Out {
    account: String,
    /// The person's sign-in.
    id: String,
    person: String,
    day: String,
    /// The answer there already, when we wrote it.
    answer: Option<String>,
    /// The report's comment and words; none when it was taken back.
    now: Option<(String, String)>,
}

type AnswerRow = (String, String, String, String, String);

/// What to write in Basecamp: new and changed reports of the open day, and
/// answers of ours whose report is gone, whenever that was.
fn outgoing(s: &Store, space: &str, open: Option<&str>, now: i64) -> Result<Vec<Out>> {
    let mut out = vec![];
    let people: Vec<(String, String, String, i64, bool)> = s
        .conn()
        .prepare(
            "SELECT id, account, person, tried_at, error IS NOT NULL FROM srv_daily_basecamp_people
             WHERE space = ?1 AND person IS NOT NULL",
        )?
        .query_map([space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, account, person, tried, failed) in people {
        // Like every token that acts for a limited account, it rests.
        if failed && now - tried < EVERY || areas::limited(s, &account)? {
            continue;
        }
        let ours: Vec<AnswerRow> = s
            .conn()
            .prepare(
                "SELECT day, answer, comment, version, space FROM srv_daily_answers
                 WHERE space = ?1 AND account = ?2 AND ours = 1",
            )?
            .query_map([space, account.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut done = false;
        if let Some(day) = open {
            let r = report(s, space, day, &account)?
                .filter(|r| r.state == "sent" && r.how.as_deref() != Some("basecamp"));
            if let Some(c) = r.and_then(|r| r.comment) {
                let words = words_of(s, &c, &account)?;
                let known = ours.iter().find(|o| o.0 == day);
                done = known.is_some();
                if known.is_none_or(|o| o.2 != c || o.3 != hash(&words)) {
                    out.push(Out {
                        account: account.clone(),
                        id: id.clone(),
                        person: person.clone(),
                        day: day.into(),
                        answer: known.map(|o| o.1.clone()),
                        now: Some((c, words)),
                    });
                }
            }
        }
        for o in ours {
            if !(done && Some(o.0.as_str()) == open) && !live(s, Some(&o.2))? {
                out.push(Out {
                    account: account.clone(),
                    id: id.clone(),
                    person: person.clone(),
                    day: o.0,
                    answer: Some(o.1),
                    now: None,
                });
            }
        }
    }
    Ok(out)
}

/// A report's comment as it goes to Basecamp, with how it was made.
fn words_of(s: &Store, comment: &str, account: &str) -> Result<String> {
    let (body, card): (String, Option<String>) = s.conn().query_row(
        "SELECT body, card FROM comments WHERE id = ?1",
        [comment],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // One sent for them begins by naming them, for their notification.
    let call = format!("@{}\n", s.person(account)?.handle);
    let body = body.strip_prefix(&call).unwrap_or(&body);
    let card: Value = card
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or(Value::Null);
    let note = (card["kind"] == CARD)
        .then(|| card["fields"][0]["value"].as_str())
        .flatten();
    Ok(html(&crate::guard::outbound(s, body), note))
}

/// Writes one report to Basecamp, as its person.
async fn put_out(srv: &Shared, space: &str, l: &Link, o: &Out) -> Result<()> {
    use reqwest::Method;
    let d = person_door(srv, &l.connection, &o.id).await?;
    let Some((comment, words)) = &o.now else {
        let Some(a) = &o.answer else { return Ok(()) };
        let (status, _, _) = call(
            &d,
            Method::PUT,
            &format!("/recordings/{a}/status/trashed.json"),
            None,
        )
        .await?;
        // Gone already is as good.
        if status != 404 {
            good(status)?;
        }
        return srv.with_store(|s| forget(s, space, a));
    };
    let body = json!({"question_answer": {"content": words, "group_on": o.day}});
    let mut answer = None;
    if let Some(a) = &o.answer {
        let (status, _, v) = call(
            &d,
            Method::PUT,
            &format!("/question_answers/{a}.json"),
            Some(body.clone()),
        )
        .await?;
        if status == 404 || v["status"] == "trashed" {
            // Deleted in Basecamp: that was somebody's decision. It isn't
            // written again until the report changes.
            return remember(srv, space, o, a, comment, words);
        }
        good(status)?;
        answer = Some(a.clone());
    }
    if answer.is_none() {
        // They may have answered there already, or we did and stopped before
        // noting it.
        let there = all(
            &d,
            &format!(
                "/questions/{}/answers.json?date={}&creator_id={}",
                l.question, o.day, o.person
            ),
        )
        .await?;
        let mine = there.iter().find(|a| {
            number(&a["creator"]["id"]).as_deref() == Some(o.person.as_str())
                && a["group_on"].as_str() == Some(o.day.as_str())
        });
        if let Some(a) = mine {
            if gist(a["content"].as_str().unwrap_or("")) != gist(words) {
                return Ok(());
            }
            answer = number(&a["id"]);
        }
    }
    if answer.is_none() {
        let (status, _, v) = call(
            &d,
            Method::POST,
            &format!("/questions/{}/answers.json", l.question),
            Some(body),
        )
        .await?;
        good(status)?;
        answer = number(&v["id"]);
    }
    let a = answer.context("Basecamp didn't say which answer it is")?;
    remember(srv, space, o, &a, comment, words)
}

fn remember(
    srv: &Shared,
    space: &str,
    o: &Out,
    answer: &str,
    comment: &str,
    words: &str,
) -> Result<()> {
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_daily_answers(space, day, answer, comment, account, ours, version)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
             ON CONFLICT(space, answer) DO UPDATE SET comment = excluded.comment, account = excluded.account,
               ours = 1, version = excluded.version",
            params![space, o.day, answer, comment, o.account, hash(words)],
        )?;
        Ok(())
    })
}

fn forget(s: &Store, space: &str, answer: &str) -> Result<()> {
    s.conn().execute(
        "DELETE FROM srv_daily_answers WHERE space = ?1 AND answer = ?2",
        [space, answer],
    )?;
    Ok(())
}

/// Puts the day's answers from Basecamp on its post.
fn take_in(srv: &Server, s: &mut Store, space: &str, day: &str, answers: &[Value]) -> Result<()> {
    let post: String = s.conn().query_row(
        "SELECT post FROM srv_daily_days WHERE space = ?1 AND day = ?2",
        [space, day],
        |r| r.get(0),
    )?;
    let known: Vec<(String, String, bool, String)> = s
        .conn()
        .prepare("SELECT answer, comment, ours, version FROM srv_daily_answers WHERE space = ?1 AND day = ?2")?
        .query_map([space, day], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut there = vec![];
    for a in answers {
        // What the filter should have left out.
        if a["group_on"].as_str() != Some(day)
            || a["status"].as_str().is_some_and(|x| x != "active")
        {
            continue;
        }
        let Some(id) = number(&a["id"]) else { continue };
        let version = a["updated_at"].as_str().unwrap_or("").to_string();
        let row = known.iter().find(|k| k.0 == id);
        there.push(id.clone());
        if row.is_some_and(|k| k.2 || k.3 == version) {
            continue;
        }
        let body = crate::guard::outbound(s, &theirs(a));
        let comment = match row {
            Some(k) => {
                let same: Option<bool> = s
                    .conn()
                    .query_row(
                        "SELECT body = ?2 FROM comments WHERE id = ?1 AND deleted = 0",
                        params![k.1, body],
                        |r| r.get(0),
                    )
                    .optional()?;
                if same == Some(false) {
                    srv.wf_apply(
                        s,
                        space,
                        Op::CommentEdit {
                            comment: k.1.clone(),
                            body,
                        },
                    )?;
                }
                k.1.clone()
            }
            None => {
                let c = new_id("c");
                let url = a["app_url"].as_str().unwrap_or("");
                srv.wf_apply(
                    s,
                    space,
                    Op::CommentCreate {
                        comment: c.clone(),
                        post: post.clone(),
                        parent: None,
                        body,
                        comment_kind: CommentKind::Comment,
                        anchor: None,
                        card: Some(Card {
                            kind: ANSWER_CARD.into(),
                            title: "Answered in Basecamp".into(),
                            fields: if url.starts_with("https://") {
                                vec![CardField {
                                    label: "Link".into(),
                                    value: url.into(),
                                }]
                            } else {
                                vec![]
                            },
                            actions: vec![],
                        }),
                    },
                )?;
                c
            }
        };
        let account: Option<String> = match number(&a["creator"]["id"]) {
            Some(p) => s
                .conn()
                .query_row(
                    "SELECT account FROM srv_daily_basecamp_people WHERE space = ?1 AND person = ?2",
                    [space, p.as_str()],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        s.conn().execute(
            "INSERT INTO srv_daily_answers(space, day, answer, comment, account, ours, version)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
             ON CONFLICT(space, answer) DO UPDATE SET version = excluded.version, account = excluded.account",
            params![space, day, id, comment, account, version],
        )?;
        if let Some(who) = account {
            s.conn().execute(
                "UPDATE srv_daily_reports SET state = 'sent', how = 'basecamp', comment = ?4
                 WHERE space = ?1 AND day = ?2 AND account = ?3 AND state != 'sent'",
                params![space, day, who, comment],
            )?;
        }
    }
    // Deleted there, or moved to another day.
    for (id, comment, ours, _) in known {
        if !ours && !there.contains(&id) {
            take_down(srv, s, space, Some(&comment))?;
            forget(s, space, &id)?;
        }
    }
    Ok(())
}

struct Work {
    link: Link,
    /// The day that is still open.
    day: Option<String>,
    read: bool,
    out: Vec<Out>,
}

fn work(srv: &Server, s: &mut Store, space: &str, now: i64) -> Result<Option<Work>> {
    let Some(l) = link(s, space)? else {
        return Ok(None);
    };
    // Someone who left takes their sign-in with them.
    s.conn().execute(
        "DELETE FROM srv_daily_basecamp_people WHERE space = ?1
         AND account NOT IN (SELECT account FROM members WHERE space = ?1)",
        [space],
    )?;
    let mut day = None;
    let mut read = false;
    if settings(s, space)?.0.on {
        if let Some((d, _, _, due)) = latest(s, space)? {
            settle(srv, s, space, &d)?;
            if now <= due.max(end_of(s, space, &d)?) {
                // Once more when it's due, so nobody who answered there is
                // reminded, or answered for.
                read = now - l.read_at >= EVERY || (now >= due && l.read_at < due);
                day = Some(d);
            }
        }
    }
    let out = outgoing(s, space, day.as_deref(), now)?;
    Ok(Some(Work {
        link: l,
        day,
        read,
        out,
    }))
}

async fn space_once(srv: &Shared, space: &str, now: i64) -> Result<()> {
    let (s2, sp) = (srv.clone(), space.to_string());
    let Some(w) =
        tokio::task::spawn_blocking(move || s2.with_store(|s| work(&s2, s, &sp, now))).await??
    else {
        return Ok(());
    };
    for o in &w.out {
        let r = put_out(srv, space, &w.link, o).await;
        if let Err(e) = &r {
            crate::report!("daily reports: Basecamp: {e:#}");
        }
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_daily_basecamp_people SET tried_at = ?2, error = ?3 WHERE id = ?1",
                params![
                    o.id,
                    now,
                    r.err().map(|e| facts::clip(&format!("{e:#}"), 300))
                ],
            )?;
            Ok(())
        })?;
    }
    let (Some(day), true) = (w.day, w.read) else {
        return Ok(());
    };
    let read = async {
        let d = space_door(srv, &w.link.connection).await?;
        all(
            &d,
            &format!("/questions/{}/answers.json?date={day}", w.link.question),
        )
        .await
    }
    .await;
    let (s2, sp, question) = (srv.clone(), space.to_string(), w.link.question);
    tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            let error = match &read {
                Ok(a) => {
                    // Not when an admin picked another question meanwhile.
                    if link(s, &sp)?.is_some_and(|l| l.question == question) {
                        take_in(&s2, s, &sp, &day, a)?;
                    }
                    None
                }
                Err(e) => Some(facts::clip(&format!("{e:#}"), 300)),
            };
            s.conn().execute(
                "UPDATE srv_daily_basecamp SET read_at = ?2, error = ?3 WHERE space = ?1",
                params![sp, now, error],
            )?;
            Ok(())
        })
    })
    .await??;
    Ok(())
}

/// Before each pass of the reports, so it sees what Basecamp has.
pub(super) async fn pass(srv: &Shared, now: i64) -> Result<()> {
    let spaces: Vec<String> = srv.with_store(|s| {
        if s.tools_up().is_err() {
            return Ok(vec![]);
        }
        let v = s
            .conn()
            .prepare("SELECT b.space FROM srv_daily_basecamp b JOIN spaces p ON p.id = b.space WHERE p.archived = 0")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    })?;
    for space in spaces {
        let r = match tokio::time::timeout(PATIENCE, space_once(srv, &space, now)).await {
            Ok(r) => r,
            Err(_) => Err(anyhow!("Basecamp took too long")),
        };
        if let Err(e) = r {
            crate::report!("daily reports: Basecamp: {e:#}");
        }
    }
    Ok(())
}

// MARK: Setting it up

fn admin(s: &Store, space: &str, actor: &str) -> Result<()> {
    member(s, space, actor)?;
    ensure!(
        workflow::can_manage(s, space, actor)?,
        "forbidden: space admins set up daily reports"
    );
    Ok(())
}

fn connected(s: &Store, space: &str) -> Result<Vec<String>> {
    let v = s
        .conn()
        .prepare("SELECT id FROM srv_basecamp WHERE space = ?1 AND status = 'connected' ORDER BY created_at")?
        .query_map([space], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn question_view(connection: &str, q: &Value) -> Option<Value> {
    Some(json!({
        "connection": connection, "id": number(&q["id"])?, "title": q["title"], "project": q["bucket"]["name"],
        "url": q["app_url"], "paused": q["paused"] == true, "days": q["schedule"]["days"],
        "hour": q["schedule"]["hour"], "minute": q["schedule"]["minute"],
    }))
}

/// The check-in questions the space's connections can see.
pub(super) async fn questions(srv: &Shared, space: &str) -> Result<Value> {
    let mut out = vec![];
    for c in srv.with_store(|s| connected(s, space))? {
        let d = space_door(srv, &c).await?;
        for p in all(&d, "/projects.json").await? {
            let dock = p["dock"].as_array().into_iter().flatten();
            for t in dock.filter(|t| t["name"] == "questionnaire" && t["enabled"] == true) {
                let Some(id) = number(&t["id"]) else { continue };
                let qs = all(&d, &format!("/questionnaires/{id}/questions.json")).await?;
                out.extend(qs.iter().filter_map(|q| question_view(&c, q)));
            }
        }
    }
    Ok(json!(out))
}

#[derive(Deserialize)]
pub(super) struct Choose {
    space: String,
    #[serde(default)]
    connection: Option<String>,
    /// Absent: daily reports and Basecamp go their own ways.
    #[serde(default)]
    question: Option<String>,
}

fn unlink(s: &Store, space: &str) -> Result<()> {
    // What is in Basecamp stays there; it's no longer ours to change.
    for t in [
        "srv_daily_basecamp",
        "srv_daily_basecamp_people",
        "srv_daily_answers",
    ] {
        s.conn()
            .execute(&format!("DELETE FROM {t} WHERE space = ?1"), [space])?;
    }
    Ok(())
}

/// When a connection goes, so does what was built on it.
pub fn connection_removed(s: &Store, connection: &str) -> Result<()> {
    let spaces: Vec<String> = s
        .conn()
        .prepare("SELECT space FROM srv_daily_basecamp WHERE connection = ?1")?
        .query_map([connection], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    spaces.iter().try_for_each(|sp| unlink(s, sp))
}

pub(super) async fn choose(srv: &Shared, actor: &str, b: Choose) -> Result<Value> {
    let found = match &b.question {
        None => None,
        Some(q) => {
            let q = number(&json!(q)).context("invalid: question is a number from the list")?;
            let c = srv.with_store(|s| {
                admin(s, &b.space, actor)?;
                connected(s, &b.space)?
                    .into_iter()
                    .find(|c| b.connection.as_ref().is_none_or(|w| w == c))
                    .context("invalid: connect Basecamp to this space first")
            })?;
            let d = space_door(srv, &c).await?;
            let (status, _, v) = call(
                &d,
                reqwest::Method::GET,
                &format!("/questions/{q}.json"),
                None,
            )
            .await?;
            good(status)?;
            Some(question_view(&c, &v).context("Basecamp has no such question")?)
        }
    };
    let (s2, actor) = (srv.clone(), actor.to_string());
    tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            admin(s, &b.space, &actor)?;
            let same = match (&found, link(s, &b.space)?) {
                (Some(f), Some(l)) => f["id"] == json!(l.question) && f["connection"] == json!(l.connection),
                (None, None) => true,
                _ => false,
            };
            if !same {
                unlink(s, &b.space)?;
                if let Some(f) = &found {
                    let t = |k: &str| facts::clip(f[k].as_str().unwrap_or(""), 300);
                    s.conn().execute(
                        "INSERT INTO srv_daily_basecamp(space, connection, question, title, project, url) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![b.space, t("connection"), t("id"), t("title"), t("project"), t("url")],
                    )?;
                }
                db::audit(
                    s,
                    &actor,
                    "daily_reports_basecamp",
                    &format!("{} question={}", b.space, found.as_ref().map_or("none".into(), |f| f["id"].to_string())),
                )?;
            }
            super::view(&s2, s, &actor, &b.space)
        })
    })
    .await?
}

// MARK: Signing in as oneself

pub const STATE: &str = "dbp";

fn start(srv: &Server, s: &Store, me: &str, space: &str) -> Result<Value> {
    member(s, space, me)?;
    let l = link(s, space)?.context("invalid: this space's reports aren't tied to Basecamp")?;
    let id: String = s
        .conn()
        .query_row(
            "SELECT id FROM srv_daily_basecamp_people WHERE space = ?1 AND account = ?2",
            [space, me],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| new_id(STATE));
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_daily_basecamp_people(id, space, account) VALUES (?1, ?2, ?3)",
        [id.as_str(), space, me],
    )?;
    let link = bc::link_for(srv, s, &l.connection, "srv_daily_basecamp_people", &id, me)?;
    Ok(json!({"sign_in": link}))
}

/// The browser came back from Basecamp with a person's own sign-in.
pub async fn finish(srv: &Shared, id: &str, state: &str, code: &str) -> Result<String> {
    let (secret, connection): (String, String) = srv.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT p.secret, b.connection FROM srv_daily_basecamp_people p JOIN srv_daily_basecamp b ON b.space = p.space
                 WHERE p.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("that sign-in link expired; start again")
    })?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    bc::check_state(&sec, state)?;
    let c = bc::load(srv, &connection)?;
    let api = c.api.clone().context("Basecamp needs signing in")?;
    let v = bc::token(srv, &c, &[("type", "web_server"), ("code", code)]).await?;
    keep_token(&mut sec, &v)?;
    let d = Door {
        api,
        token: sec["access_token"].as_str().unwrap_or("").to_string(),
    };
    // Who that is, in the account the question is in.
    let (status, _, me) = call(&d, reqwest::Method::GET, "/my/profile.json", None).await?;
    ensure!(
        (200..300).contains(&status),
        "that person isn't in the Basecamp account this space is connected to"
    );
    let person = number(&me["id"]).context("Basecamp didn't say who that is")?;
    let name = facts::clip(me["name"].as_str().unwrap_or("someone"), 80);
    srv.with_store(|s| {
        signin_code::wait(
            s,
            "srv_daily_basecamp_people",
            id,
            sec,
            json!({"person": person, "name": name}),
            &format!("Basecamp as {name}, for their own daily reports,"),
        )
    })
}

pub(super) fn sign_in(
    srv: &Server,
    s: &Store,
    me: &str,
    space: &str,
    code: Option<&str>,
) -> Result<Value> {
    let Some(code) = code else {
        return start(srv, s, me, space);
    };
    member(s, space, me)?;
    let id: String = s
        .conn()
        .query_row(
            "SELECT id FROM srv_daily_basecamp_people WHERE space = ?1 AND account = ?2",
            [space, me],
            |r| r.get(0),
        )
        .optional()?
        .context("invalid: start the sign-in first")?;
    let (sec, more) = signin_code::take(s, "srv_daily_basecamp_people", &id, me, code)?;
    let person = more["person"].as_str().context("start the sign-in again")?;
    // Two people here can't be one there: whose answer it is has to be clear.
    let taken = s
        .conn()
        .prepare("SELECT 1 FROM srv_daily_basecamp_people WHERE space = ?1 AND person = ?2 AND account != ?3")?
        .exists([space, person, me])?;
    ensure!(
        !taken,
        "invalid: somebody else in this space is already signed in as that person in Basecamp"
    );
    s.conn().execute(
        "UPDATE srv_daily_basecamp_people SET secret = ?2, person = ?3, name = ?4, error = NULL, tried_at = 0 WHERE id = ?1",
        params![id, sec.to_string(), person, more["name"].as_str()],
    )?;
    // Read again soon: an answer of theirs may be there already.
    s.conn().execute(
        "UPDATE srv_daily_basecamp SET read_at = 0 WHERE space = ?1",
        [space],
    )?;
    s.conn().execute(
        "UPDATE srv_daily_answers SET version = '' WHERE space = ?1 AND ours = 0",
        [space],
    )?;
    db::audit(s, me, "daily_reports_basecamp_signed_in", space)?;
    Ok(json!({"status": "connected", "name": more["name"]}))
}

// MARK: HTTP

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/v1/daily-reports/basecamp",
            get(get_questions).put(put_question),
        )
        .route(
            "/v1/daily-reports/basecamp/sign_in",
            post(post_sign_in).delete(delete_sign_in),
        )
}

/// The check-in questions a space's daily reports can be tied to. Space
/// admins.
async fn get_questions(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (s2, space) = (srv.clone(), q.space.clone());
    blocking(move || s2.with_store(|s| admin(s, &space, &a.account))).await?;
    Ok(Json(questions(&srv, &q.space).await?))
}

/// Ties a space's daily reports to a check-in question, or unties them.
/// Space admins.
async fn put_question(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Choose>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(choose(&srv, &a.account, b).await?))
}

#[derive(Deserialize)]
struct SignIn {
    space: String,
    #[serde(flatten)]
    code: Code,
}

/// Signs the caller in to Basecamp for their own reports: a link, or with
/// the code the browser showed, done.
async fn post_sign_in(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SignIn>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                // Letting words go out in one's name is a person's to do.
                ensure!(
                    a.device != "admin-key" && !crate::integrations::is_via(s, &a.device)?,
                    "forbidden: only you, in person, can sign in to Basecamp"
                );
                sign_in(&srv, s, &a.account, &b.space, b.code.code.as_deref())
            })
        })
        .await?,
    ))
}

/// Forgets the caller's sign-in. What was sent to Basecamp stays there.
async fn delete_sign_in(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_daily_basecamp_people WHERE space = ?1 AND account = ?2",
                [&q.space, &a.account],
            )?;
            s.conn().execute(
                "DELETE FROM srv_daily_answers WHERE space = ?1 AND account = ?2 AND ours = 1",
                [&q.space, &a.account],
            )?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_reads_well_in_basecamp_and_carries_no_dead_links() {
        let h = html(
            "**What did I do?**\n- Fixed [Login <b>](blastfurnace://post/p_1) [\\[1\\]](blastfurnace://post/p_1)\n- Asked @\u{2060}ken\n\nDone & dusted",
            Some("By AI."),
        );
        assert_eq!(
            h,
            "<div><strong>What did I do?</strong></div><ul><li>Fixed Login &lt;b&gt;</li><li>Asked @ken</li></ul>\
             <div>Done &amp; dusted</div><div><em>By AI.</em></div>"
        );
        assert_eq!(gist(&h), gist(&h.replace("div", "p")));
    }

    #[test]
    fn only_numbers_go_into_addresses() {
        assert_eq!(number(&json!(12)).as_deref(), Some("12"));
        assert_eq!(number(&json!("12")).as_deref(), Some("12"));
        for bad in [
            json!("1/../2"),
            json!(""),
            json!(null),
            json!(-1),
            json!(1.5),
        ] {
            assert_eq!(number(&bad), None);
        }
    }
}
