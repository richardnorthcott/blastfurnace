// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What goes to Teams: posts, comments, edits and deletes people make in a
//! linked space. They are queued in the database, so a restart loses
//! nothing, and leave in order, one at a time per channel. A limit
//! (`429`) waits as long as Teams says; other passing failures back off,
//! up to an hour apart, for a day.
//!
//! Teams lets an app write only as itself, so a message's first line names
//! the writer. @furnace's own events (Teams' messages among them) aren't
//! sent, and Teams doesn't deliver an app's own messages to it: nothing
//! echoes.

use super::auth::{enc, Fail};
use super::{link_by_id, link_where, load, note_fail, set_removed, team_of, text, Link};
use crate::bridge::{name_of, record};
use crate::forge::clip;
use crate::Shared;
use anyhow::Result;
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, CommentKind, Op};
use reqwest::Method;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

/// Bytes of text in one message, at most. Teams ends at about 100 KB,
/// counted as UTF-16 with everything around it.
const MAX_TEXT: usize = 20_000;
/// How long a message is tried for, and a failed one remembered.
const KEEP_MS: i64 = 24 * 3_600_000;

static WAKE: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

pub(crate) fn wake() {
    WAKE.send_modify(|n| *n += 1);
}

// MARK: queueing

/// A place in Teams: a thread and a message in it.
struct Spot {
    channel: String,
    root: String,
    id: String,
}

fn spot(key: &str) -> Option<Spot> {
    let mut p = key.split('|').map(str::to_string);
    Some(Spot {
        channel: p.next()?,
        root: p.next()?,
        id: p.next()?,
    })
}

/// Where a post is in Teams: (connection, its message).
fn root_of(s: &Store, post: &str) -> Result<Option<(String, Spot)>> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT l.hook, l.key FROM srv_forge_links l JOIN srv_teams c ON c.id = l.hook
             WHERE l.post = ?1 AND l.kind IN ('teams_post', 'teams_post_out') LIMIT 1",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(h, k)| Some((h, spot(&k)?))))
}

/// Our own message for a post or comment.
fn ours(s: &Store, post: &str, comment: Option<&str>) -> Result<Option<(String, Spot)>> {
    let key: Option<String> = match comment {
        Some(c) => s.conn().query_row(
            "SELECT key FROM srv_forge_links WHERE kind = 'teams_comment_out' AND sha = ?1 LIMIT 1",
            [c],
            |r| r.get(0),
        ),
        None => s.conn().query_row(
            "SELECT key FROM srv_forge_links WHERE kind = 'teams_post_out' AND post = ?1 LIMIT 1",
            [post],
            |r| r.get(0),
        ),
    }
    .optional()?;
    Ok(key.and_then(|k| Some((k.clone(), spot(&k)?))))
}

/// The link a post goes out by: its thread's channel, else the space's
/// first channel that takes new posts.
fn way(s: &Store, space: &str, post: &str) -> Result<Option<Link>> {
    let l = match root_of(s, post)? {
        Some((_, at)) => link_where(s, "channel = ?1", &at.channel)?.filter(|l| l.space == space),
        None => link_where(s, "space = ?1 AND outbound = 1", space)?,
    };
    let Some(l) = l else {
        return Ok(None);
    };
    let there = team_of(s, &l.conn, &l.team)?.is_some_and(|t| !t.removed);
    Ok(there.then_some(l))
}

fn post_of(s: &Store, comment: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row("SELECT post FROM comments WHERE id = ?1", [comment], |r| {
            r.get(0)
        })
        .optional()?)
}

/// What an event asks of Teams: (kind, post, comment).
fn job(s: &Store, op: &Op) -> Result<Option<(&'static str, String, Option<String>)>> {
    Ok(match op {
        Op::PostCreate { post, .. } => Some(("new", post.clone(), None)),
        Op::CommentCreate {
            comment,
            post,
            comment_kind,
            ..
        } if !matches!(comment_kind, CommentKind::System | CommentKind::Moved) => {
            Some(("new", post.clone(), Some(comment.clone())))
        }
        Op::PostEdit {
            post, title, body, ..
        } if title.is_some() || body.is_some() => Some(("edit", post.clone(), None)),
        Op::CommentEdit { comment, .. } => {
            post_of(s, comment)?.map(|p| ("edit", p, Some(comment.clone())))
        }
        Op::Delete { target } => Some(match post_of(s, target)? {
            Some(p) => ("delete", p, Some(target.clone())),
            None => ("delete", target.clone(), None),
        }),
        _ => None,
    })
}

fn queued(s: &Store, post: &str, comment: Option<&str>) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_teams_out WHERE state = 'queued' AND kind = 'new' AND post = ?1 AND comment IS ?2)",
        params![post, comment],
        |r| r.get(0),
    )?)
}

/// Queues what people wrote in linked spaces since `from`; answers how far
/// it got. The place is kept with the queue, so nothing goes out twice.
fn gather(s: &mut Store, bot: &str, from: i64) -> Result<i64> {
    let last = s.last_seq()?;
    let rows: Vec<(i64, String, String, String)> = s
        .conn()
        .prepare(
            "SELECT seq, space, author, json FROM events
             WHERE seq > ?1 AND seq <= ?2 AND space IN (SELECT space FROM srv_teams_links)
             ORDER BY seq LIMIT 200",
        )?
        .query_map(params![from, last], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let upto = match rows.last() {
        Some(r) if rows.len() == 200 => r.0,
        _ => last,
    };
    if upto == from {
        return Ok(from);
    }
    let tx = s.conn().unchecked_transaction()?;
    for (_, space, author, j) in rows {
        if author == bot {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&j) else {
            continue;
        };
        let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
            continue;
        };
        let Some((kind, post, comment)) = job(s, &op)? else {
            continue;
        };
        let c = comment.as_deref();
        // Only our own messages can be changed there.
        if kind != "new" && ours(s, &post, c)?.is_none() && !queued(s, &post, c)? {
            continue;
        }
        let Some(l) = way(s, &space, &post)? else {
            continue;
        };
        tx.execute(
            "INSERT INTO srv_teams_out(link, kind, post, comment, queued_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![l.id, kind, post, comment, now_ms()],
        )?;
    }
    s.meta_set("teams_seq", &upto.to_string())?;
    tx.commit()?;
    Ok(upto)
}

// MARK: sending

/// A message as Teams takes it: who wrote it, then the text.
pub(crate) fn activity(
    name: &str,
    agent: bool,
    md: &str,
    people: &HashMap<String, text::Person>,
) -> Value {
    let (t, entities) = text::to_teams(&clip(md, MAX_TEXT), people);
    let who = text::plain_name(name);
    let tag = if agent { " · AI agent" } else { "" };
    // Extended Markdown renders tables and code; mentions are documented
    // for the plain kind.
    let format = if entities.is_empty() {
        "extendedmarkdown"
    } else {
        "markdown"
    };
    json!({"type": "message", "textFormat": format,
        "text": format!("**{who}**{tag}\n\n{t}"), "entities": entities})
}

fn people(s: &Store, conn: &str) -> Result<HashMap<String, text::Person>> {
    let mut q = s.conn().prepare(
        "SELECT a.handle, u.teams_id, u.name FROM srv_teams_users u JOIN accounts a ON a.id = u.account
         WHERE u.conn = ?1 AND u.teams_id IS NOT NULL",
    )?;
    let v = q
        .query_map([conn], |r| {
            Ok((
                r.get(0)?,
                text::Person {
                    id: r.get(1)?,
                    name: r.get(2)?,
                },
            ))
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// The message for a post or comment as it stands now; None once it's
/// deleted.
fn compose(s: &Store, conn: &str, post: &str, comment: Option<&str>) -> Result<Option<Value>> {
    let row: Option<(String, String)> = match comment {
        None => s.conn().query_row(
            "SELECT '**' || title || '**' || CASE WHEN trim(body) = '' THEN '' ELSE char(10) || char(10) || body END, author
             FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ),
        Some(c) => s.conn().query_row(
            "SELECT body, author FROM comments WHERE id = ?1 AND deleted = 0",
            [c],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ),
    }
    .optional()?;
    let Some((md, author)) = row else {
        return Ok(None);
    };
    let agent = s.account(&author)?.is_some_and(|a| a.agent);
    Ok(Some(activity(
        &name_of(s, &author)?,
        agent,
        &crate::guard::outbound(s, &md),
        &people(s, conn)?,
    )))
}

struct Job {
    id: i64,
    link: String,
    kind: String,
    post: String,
    comment: Option<String>,
    tries: i64,
    queued_at: i64,
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail::Later(None, format!("{e:#}"))
    }
}

/// Sends one thing. A comment whose post Teams hasn't seen sends the post
/// first.
async fn send(srv: &Shared, l: &Link, j: &Job) -> Result<(), Fail> {
    let (c, t) = srv.with_store(|s| Ok((load(s, &l.conn)?, team_of(s, &l.conn, &l.team)?)))?;
    let Some(t) = t.filter(|t| !t.removed) else {
        return Err(Fail::Removed(super::REMOVED.into()));
    };
    let comment = j.comment.as_deref();
    let path = |root: Option<&str>, id: Option<&str>| {
        let conv = match root {
            Some(r) => format!("{};messageid={r}", l.channel),
            None => l.channel.clone(),
        };
        match id {
            Some(i) => format!("/conversations/{}/activities/{}", enc(&conv), enc(i)),
            None => format!("/conversations/{}/activities", enc(&conv)),
        }
    };
    if j.kind != "new" {
        let Some((key, at)) = srv.with_store(|s| ours(s, &j.post, comment))? else {
            return Ok(());
        };
        let p = path(Some(&at.root), Some(&at.id));
        if j.kind == "edit" {
            let Some(body) = srv.with_store(|s| compose(s, &c.id, &j.post, comment))? else {
                return Ok(());
            };
            c.app.bot(&t.service, Method::PUT, &p, Some(&body)).await?;
            return Ok(());
        }
        match c.app.bot(&t.service, Method::DELETE, &p, None).await {
            Ok(_) | Err(Fail::No(404, _)) => {}
            Err(f) => return Err(f),
        }
        srv.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_forge_links WHERE hook = ?1 AND key = ?2 AND kind IN ('teams_post_out', 'teams_comment_out')",
                params![c.id, key],
            )?;
            Ok(())
        })?;
        return Ok(());
    }
    let new_id = |v: &Value| {
        v["id"]
            .as_str()
            .or(v["activityId"].as_str())
            .map(str::to_string)
            .ok_or_else(|| Fail::No(0, "Teams didn't say where the message went".into()))
    };
    let mut root = srv.with_store(|s| root_of(s, &j.post))?.map(|r| r.1.root);
    if root.is_none() {
        let Some(body) = srv.with_store(|s| compose(s, &c.id, &j.post, None))? else {
            return Ok(());
        };
        let v = c
            .app
            .bot(&t.service, Method::POST, &path(None, None), Some(&body))
            .await?;
        let id = new_id(&v)?;
        if let Some(k) = super::bring::key(&l.channel, &id, &id) {
            srv.with_store(|s| record(s, &c.id, "teams_post_out", &k, &j.post, None))?;
        }
        root = Some(id);
    }
    let (Some(cm), Some(root)) = (comment, root) else {
        return Ok(());
    };
    let plan = srv.with_store(|s| {
        Ok(if ours(s, &j.post, Some(cm))?.is_some() {
            None
        } else {
            compose(s, &c.id, &j.post, Some(cm))?
        })
    })?;
    let Some(body) = plan else {
        return Ok(());
    };
    let v = c
        .app
        .bot(
            &t.service,
            Method::POST,
            &path(Some(&root), None),
            Some(&body),
        )
        .await?;
    let id = new_id(&v)?;
    if let Some(k) = super::bring::key(&l.channel, &root, &id) {
        srv.with_store(|s| record(s, &c.id, "teams_comment_out", &k, &j.post, Some(cm)))?;
    }
    Ok(())
}

/// How long to wait before try `tries + 1`.
fn backoff(tries: i64, said: Option<Duration>) -> i64 {
    let own = (2_000i64 << tries.clamp(0, 11)).min(3_600_000);
    // A little apart, so many channels don't all come back at once.
    let apart = i64::from(rand::random::<u8>()) * 4;
    match said {
        Some(d) => d.as_millis() as i64 + apart,
        None => own + apart,
    }
}

/// The first waiting thing of every channel that is due.
fn due(s: &Store, now: i64) -> Result<Vec<Job>> {
    let mut q = s.conn().prepare(
        "SELECT id, link, kind, post, comment, tries, queued_at FROM srv_teams_out
         WHERE id IN (SELECT min(id) FROM srv_teams_out WHERE state = 'queued' GROUP BY link)
           AND next_try <= ?1 ORDER BY id",
    )?;
    let v = q
        .query_map([now], |r| {
            Ok(Job {
                id: r.get(0)?,
                link: r.get(1)?,
                kind: r.get(2)?,
                post: r.get(3)?,
                comment: r.get(4)?,
                tries: r.get(5)?,
                queued_at: r.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// Sends what is due; answers whether anything was.
async fn deliver(srv: &Shared) -> Result<bool> {
    let jobs = srv.with_store(|s| {
        s.conn().execute(
            "DELETE FROM srv_teams_out WHERE state = 'failed' AND queued_at < ?1",
            [now_ms() - 2 * KEEP_MS],
        )?;
        due(s, now_ms())
    })?;
    let any = !jobs.is_empty();
    for j in jobs {
        let Ok(l) = srv.with_store(|s| link_by_id(s, &j.link)) else {
            srv.with_store(|s| {
                s.conn()
                    .execute("DELETE FROM srv_teams_out WHERE id = ?1", [j.id])?;
                Ok(())
            })?;
            continue;
        };
        let done = send(srv, &l, &j).await;
        if let Err(f) = &done {
            crate::report!(
                "teams: {} of {} didn't reach Teams: {}",
                j.kind,
                j.post,
                f.text()
            );
        }
        srv.with_store(|s| {
            match &done {
                Ok(()) => {
                    s.conn()
                        .execute("DELETE FROM srv_teams_out WHERE id = ?1", [j.id])?;
                    s.conn().execute(
                        "UPDATE srv_teams_links SET error = NULL WHERE id = ?1 AND error IS NOT NULL",
                        [&l.id],
                    )?;
                    s.conn().execute(
                        "UPDATE srv_teams SET status = 'connected', error = NULL WHERE id = ?1 AND status != 'connected'",
                        [&l.conn],
                    )?;
                    return Ok(());
                }
                Err(Fail::Removed(_)) => return set_removed(s, &l.conn, &l.team),
                Err(f) => note_fail(s, &l.conn, Some(&l.id), f)?,
            }
            let (wait, m) = match &done {
                Err(Fail::Later(w, m)) => (Some(backoff(j.tries, *w)), m.as_str()),
                Err(Fail::SignIn(m)) => (Some(backoff(j.tries.max(5), None)), m.as_str()),
                Err(f) => (None, f.text()),
                Ok(()) => (None, ""),
            };
            let now = now_ms();
            match wait.filter(|_| now - j.queued_at < KEEP_MS) {
                Some(w) => s.conn().execute(
                    "UPDATE srv_teams_out SET tries = tries + 1, next_try = ?2, error = ?3 WHERE id = ?1",
                    params![j.id, now + w, clip(m, 300)],
                )?,
                None => s.conn().execute(
                    "UPDATE srv_teams_out SET state = 'failed', error = ?2 WHERE id = ?1",
                    params![j.id, clip(m, 300)],
                )?,
            };
            Ok(())
        })?;
    }
    Ok(any)
}

/// Until the next thing is due, at most half a minute.
fn rest(s: &Store) -> Result<Duration> {
    let at: Option<i64> = s.conn().query_row(
        "SELECT min(next_try) FROM srv_teams_out WHERE id IN
           (SELECT min(id) FROM srv_teams_out WHERE state = 'queued' GROUP BY link)",
        [],
        |r| r.get(0),
    )?;
    let ms = at.map_or(30_000, |a| (a - now_ms()).clamp(50, 30_000));
    Ok(Duration::from_millis(ms as u64))
}

pub(crate) fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.seq.subscribe();
        let mut woken = WAKE.subscribe();
        let start = srv.with_store(|s| s.last_seq()).unwrap_or(0);
        let mut from = srv
            .with_store(|s| {
                Ok(s.meta_get("teams_seq")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(start))
            })
            .unwrap_or(start);
        loop {
            let bot = srv.bot.account.clone();
            match srv.with_store(|s| gather(s, &bot, from)) {
                Ok(upto) => from = upto,
                Err(e) => crate::report!("teams: {e:#}"),
            }
            let more = deliver(&srv).await.unwrap_or_else(|e| {
                crate::report!("teams: {e:#}");
                false
            });
            if more || srv.with_store(|s| s.last_seq()).is_ok_and(|l| l > from) {
                // A failing store mustn't spin.
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            let wait = srv
                .with_store(|s| rest(s))
                .unwrap_or(Duration::from_secs(30));
            tokio::select! {
                _ = seq.changed() => {}
                _ = woken.changed() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_writer() {
        let none = HashMap::new();
        let a = activity("Aiko", false, "Ship **it**", &none);
        assert_eq!(a["text"], "**Aiko**\n\nShip **it**");
        assert_eq!(a["textFormat"], "extendedmarkdown");
        assert_eq!(
            activity("Bo*t*\n", true, "x", &none)["text"],
            "**Bo t** · AI agent\n\nx"
        );
        let mut p = HashMap::new();
        p.insert(
            "ken".to_string(),
            text::Person {
                id: "29:k".into(),
                name: "Ken".into(),
            },
        );
        let a = activity("Aiko", false, "hi @ken", &p);
        assert_eq!(a["textFormat"], "markdown");
        assert_eq!(a["text"], "**Aiko**\n\nhi <at>Ken</at>");
        assert_eq!(a["entities"][0]["text"], "<at>Ken</at>");
        let long = activity("A", false, &"あ".repeat(50_000), &none);
        assert!(long["text"].as_str().unwrap().len() <= MAX_TEXT + 20);
    }

    #[test]
    fn waits_grow_and_obey() {
        let near = |t, w: Option<Duration>, ms: i64| {
            let b = backoff(t, w);
            (ms..ms + 1_100).contains(&b)
        };
        assert!(near(0, None, 2_000) && near(3, None, 16_000) && near(40, None, 3_600_000));
        assert!(near(9, Some(Duration::from_secs(7)), 7_000));
    }
}
