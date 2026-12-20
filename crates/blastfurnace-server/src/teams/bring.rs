// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What comes from Teams: activities checked and queued, then filed one at
//! a time in the order they came, and a channel's history.
//!
//! A message's key is `channel|thread|message`: Teams' message ids are
//! only unique within a thread, and a reply needs its thread's id.

use super::auth::{self, Fail};
use super::{
    channel_ok, details, link_by_id, link_where, load, note_fail, redeem, set_removed, team_of,
    text, Conn, Link, Team, SRC,
};
use crate::bridge::{self, can_manage, Made};
use crate::forge::clip;
use crate::{blocking, Shared};
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// A delivery repeated within this time is dropped. A token ends long
/// before, so an old delivery can't be played again.
const SEEN_MS: i64 = 48 * 3_600_000;
/// Messages read by one backfill, at most.
const MAX_BACKFILL: usize = 1_000;
/// Threads whose replies one backfill reads, at most.
const MAX_THREADS: usize = 50;

static WAKE: LazyLock<tokio::sync::watch::Sender<u64>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

pub(crate) fn wake() {
    WAKE.send_modify(|n| *n += 1);
}

// MARK: the webhook

/// Which connection a checked activity is for, or why it's refused. The
/// token names the service address; it must be the activity's, and one of
/// Microsoft's. The activity's tenant must be the connection's.
pub(crate) fn accept<'a>(conns: &'a [Conn], claims: &Value, v: &Value) -> Result<&'a Conn> {
    let service = v["serviceUrl"].as_str().unwrap_or("");
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    ensure!(
        !service.is_empty() && auth::claimed_service(claims).is_some_and(|c| same(c, service)),
        "unauthorized: the token is for another service address"
    );
    ensure!(
        v["channelId"] == "msteams",
        "forbidden: not from Microsoft Teams"
    );
    let said: Vec<&str> = [
        &v["channelData"]["tenant"]["id"],
        &v["conversation"]["tenantId"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .collect();
    let conn = conns
        .iter()
        .find(|c| !said.is_empty() && said.iter().all(|t| t.eq_ignore_ascii_case(&c.app.tenant)))
        .ok_or_else(|| anyhow!("forbidden: that organisation isn't connected here"))?;
    ensure!(
        conn.app.cloud.service_ok(service),
        "forbidden: that service address isn't Microsoft's"
    );
    Ok(conn)
}

/// Keeps an activity to be filed, once: a delivery Teams repeats is the
/// same activity with the same time.
pub(crate) fn keep(s: &Store, conn: &str, v: &Value) -> Result<bool> {
    let now = now_ms();
    let t = |v: &Value| v.as_str().unwrap_or("").to_string();
    let seen = [
        conn.to_string(),
        t(&v["type"]),
        t(&v["channelData"]["eventType"]),
        t(&v["conversation"]["id"]),
        t(&v["id"]),
        t(&v["timestamp"]),
    ]
    .join("\n");
    let seen = bridge::digest(&seen);
    let tx = s.conn().unchecked_transaction()?;
    tx.execute("DELETE FROM srv_teams_seen WHERE at < ?1", [now - SEEN_MS])?;
    let new = tx.execute(
        "INSERT OR IGNORE INTO srv_teams_seen(id, at) VALUES (?1, ?2)",
        params![seen, now],
    )? == 1;
    if new {
        tx.execute(
            "UPDATE srv_teams SET last_event = ?2 WHERE id = ?1",
            params![conn, now],
        )?;
        let ours = matches!(
            v["type"].as_str(),
            Some(
                "message"
                    | "messageUpdate"
                    | "messageDelete"
                    | "messageReaction"
                    | "conversationUpdate"
                    | "installationUpdate"
            )
        );
        if ours {
            tx.execute(
                "INSERT INTO srv_teams_in(conn, json, at) VALUES (?1, ?2, ?3)",
                params![conn, v.to_string(), now],
            )?;
        }
    }
    tx.commit()?;
    Ok(new)
}

// MARK: a message

/// A message's key, or None when its parts can't be Teams'.
pub(crate) fn key(channel: &str, root: &str, id: &str) -> Option<String> {
    let ok = |i: &str| {
        !i.is_empty()
            && i.len() <= 100
            && i.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":._-".contains(&b))
    };
    (channel_ok(channel) && ok(root) && ok(id)).then(|| format!("{channel}|{root}|{id}"))
}

/// Who wrote or was mentioned: the Entra object id where Teams gives it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Who {
    user: String,
    teams_id: Option<String>,
    name: String,
}

impl Who {
    /// From an activity's `from` or `mentioned`.
    fn of(v: &Value) -> Who {
        let teams_id = v["id"].as_str().unwrap_or("");
        let aad = v["aadObjectId"].as_str().filter(|a| auth::is_guid(a));
        Who {
            user: clip(aad.unwrap_or(teams_id), 200),
            teams_id: Some(clip(teams_id, 200)).filter(|t| !t.is_empty()),
            name: v["name"].as_str().unwrap_or("").trim().to_string(),
        }
    }
}

/// A message before it's turned into Markdown, from an activity or Graph.
#[derive(Debug, Default)]
struct Raw {
    id: String,
    root: String,
    from: Who,
    subject: String,
    html: Option<String>,
    plain: String,
    /// (number in the HTML, name as written, who)
    mentions: Vec<(Option<String>, String, Who)>,
    /// (id in the HTML, name, address)
    files: Vec<(String, String, String)>,
}

/// The channel and thread an activity belongs to.
fn place(a: &Value) -> Option<(String, String)> {
    let conv = a["conversation"]["id"].as_str().unwrap_or("");
    let (head, rest) = conv.split_once(';').unwrap_or((conv, ""));
    let channel = a["channelData"]["channel"]["id"].as_str().unwrap_or(head);
    let root = a["channelData"]["replyChain"]["id"]
        .as_str()
        .or(rest.strip_prefix("messageid="))
        .or(a["id"].as_str())
        .unwrap_or("");
    Some((channel.to_string(), root.to_string())).filter(|(c, r)| channel_ok(c) && !r.is_empty())
}

fn raw_of_activity(a: &Value, root: &str) -> Raw {
    let mut r = Raw {
        id: a["id"].as_str().unwrap_or("").into(),
        root: root.into(),
        from: Who::of(&a["from"]),
        plain: a["text"].as_str().unwrap_or("").into(),
        ..Raw::default()
    };
    for e in a["entities"].as_array().into_iter().flatten() {
        if e["type"] == "mention" {
            let w = Who::of(&e["mentioned"]);
            r.mentions.push((None, w.name.clone(), w));
        }
    }
    for f in a["attachments"].as_array().into_iter().flatten() {
        let kind = f["contentType"].as_str().unwrap_or("");
        if kind == "text/html" {
            r.html = r.html.or(f["content"].as_str().map(str::to_string));
            continue;
        }
        r.files.push(file_of(f, kind));
    }
    r
}

fn file_of(f: &Value, kind: &str) -> (String, String, String) {
    let name = match f["name"].as_str().map(str::trim) {
        Some(n) if !n.is_empty() => clip(n, 200),
        _ if kind.contains(".card.") => "a card (open it in Teams)".into(),
        _ if kind.starts_with("image/") => "an image (open it in Teams)".into(),
        _ => "a file (open it in Teams)".into(),
    };
    let url = f["contentUrl"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .and_then(text::safe_url)
        .unwrap_or_default();
    (f["id"].as_str().unwrap_or("").into(), name, url)
}

/// A Graph `chatMessage`, when it is a person's or app's message that is
/// still there and not one of ours.
fn raw_of_graph(m: &Value, ours: &str) -> Option<Raw> {
    if m["messageType"] != "message" || m["deletedDateTime"].is_string() {
        return None;
    }
    let id = m["id"].as_str()?.to_string();
    let who = |v: &Value| {
        let (u, app) = (&v["user"], &v["application"]);
        let x = if u.is_object() { u } else { app };
        Who {
            user: x["id"].as_str().unwrap_or("").into(),
            teams_id: None,
            name: x["displayName"].as_str().unwrap_or("").trim().into(),
        }
    };
    if m["from"]["application"]["id"].as_str() == Some(ours) {
        return None;
    }
    let content = m["body"]["content"].as_str().unwrap_or("").to_string();
    let html = m["body"]["contentType"] == "html";
    Some(Raw {
        root: m["replyToId"].as_str().unwrap_or(&id).into(),
        id,
        from: who(&m["from"]),
        subject: m["subject"].as_str().unwrap_or("").trim().into(),
        plain: if html { String::new() } else { content.clone() },
        html: html.then_some(content),
        mentions: m["mentions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| {
                let n = x["mentionText"].as_str().unwrap_or("").trim().to_string();
                (Some(x["id"].to_string()), n, who(&x["mentioned"]))
            })
            .collect(),
        files: m["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            // A quoted message is in the text already.
            .filter(|f| f["contentType"] != "messageReference")
            .map(|f| file_of(f, f["contentType"].as_str().unwrap_or("")))
            .collect(),
    })
}

/// A message ready to file.
struct Msg {
    key: String,
    title: String,
    text: String,
    card: blastfurnace_proto::Card,
}

/// Remembers a person, and answers the handle they're linked to.
fn person(s: &Store, conn: &str, w: &Who) -> Result<Option<String>> {
    if w.user.is_empty() {
        return Ok(None);
    }
    s.conn().execute(
        "INSERT INTO srv_teams_users(conn, user, teams_id, name, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conn, user) DO UPDATE SET teams_id = coalesce(excluded.teams_id, srv_teams_users.teams_id),
           name = CASE WHEN excluded.name = '' THEN srv_teams_users.name ELSE excluded.name END, seen_at = excluded.seen_at",
        params![conn, w.user, w.teams_id, clip(&w.name, 120), now_ms()],
    )?;
    handle_of(s, conn, &w.user)
}

fn handle_of(s: &Store, conn: &str, user: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT a.handle FROM srv_teams_users u JOIN accounts a ON a.id = u.account
             WHERE u.conn = ?1 AND u.user = ?2",
            params![conn, user],
            |r| r.get(0),
        )
        .optional()?)
}

/// Turns a message into what we file: Markdown, through the secret
/// firewall, with files as links.
fn render(s: &Store, c: &Conn, l: &Link, group: &str, r: &Raw) -> Result<Msg> {
    let key =
        key(&l.channel, &r.root, &r.id).ok_or_else(|| anyhow!("a message without a proper id"))?;
    let handle = person(s, &c.id, &r.from)?;
    let name = text::plain_name(if r.from.name.is_empty() {
        "Someone in Teams"
    } else {
        &r.from.name
    });
    let mut handles: HashMap<String, Option<String>> = HashMap::new();
    for (_, _, w) in r.mentions.iter().take(50) {
        handles.insert(w.user.clone(), handle_of(s, &c.id, &w.user)?);
    }
    let mention = |id: Option<&str>, said: &str| {
        let by_id = id.and_then(|i| r.mentions.iter().find(|m| m.0.as_deref() == Some(i)));
        // Without numbers, the name picks among the people Teams said are
        // mentioned; two of one name stay names.
        let by_name = || {
            let mut m = r.mentions.iter().filter(|m| m.1 == said);
            m.next().filter(|a| m.all(|b| b.2.user == a.2.user))
        };
        match by_id.or_else(by_name).and_then(|m| handles.get(&m.2.user)) {
            Some(Some(h)) => format!("@{h}"),
            _ => format!("**{}**", text::plain_name(said)),
        }
    };
    let (mut body, placed) = match &r.html {
        Some(h) => text::from_html(h, &mention),
        None => (text::from_plain(&r.plain, &mention), vec![]),
    };
    let mut lines: Vec<String> = r
        .files
        .iter()
        .take(20)
        .map(|(_, n, u)| {
            if u.is_empty() {
                format!("📎 {n}")
            } else {
                format!("📎 [{}]({u})", n.replace(['[', ']', '\n'], ""))
            }
        })
        .collect();
    let unknown = placed
        .iter()
        .filter(|p| !r.files.iter().any(|f| f.0 == **p))
        .count();
    for _ in lines.len()..(lines.len() + unknown).min(20) {
        lines.push("📎 a file (open it in Teams)".into());
    }
    for x in lines {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&x);
    }
    let link = text::permalink(&c.app.tenant, group, &l.channel, &r.root, &r.id);
    Ok(Msg {
        key,
        title: crate::guard::inbound(s, &r.subject),
        text: crate::guard::inbound(s, &body),
        card: bridge::card(&SRC, &name, handle.as_deref(), &l.channel_name, &[], &link),
    })
}

/// The post a thread became: its first message's, or the post of a reply
/// that came without it.
fn thread_post(s: &Store, conn: &str, channel: &str, root: &str) -> Result<Option<String>> {
    let Some(first) = key(channel, root, root) else {
        return Ok(None);
    };
    let start = &first[..first.len() - root.len()];
    Ok(s.conn()
        .query_row(
            "SELECT l.post FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
             WHERE l.hook = ?1 AND l.kind IN ('teams_post', 'teams_post_out') AND substr(l.key, 1, length(?2)) = ?2
             ORDER BY l.key = ?3 DESC LIMIT 1",
            params![conn, start, first],
            |r| r.get(0),
        )
        .optional()?)
}

async fn on_store<T: Send + 'static>(
    srv: &Shared,
    f: impl FnOnce(&mut Store, &crate::db::Bot) -> Result<T> + Send + 'static,
) -> Result<T> {
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| f(s, &s2.bot)))
        .await
        .map_err(|e| anyhow!(e.1))
}

/// Files one message: a reply on its thread's post when we have that.
async fn file(srv: &Shared, c: &Conn, l: &Link, group: &str, r: Raw) -> Result<Made> {
    let (c, l, group) = (c.clone(), l.clone(), group.to_string());
    on_store(srv, move |s, bot| {
        let Some(k) = key(&l.channel, &r.root, &r.id) else {
            return Ok(Made::Nothing);
        };
        if bridge::find(s, &SRC, &c.id, &k)?.is_some() {
            return Ok(Made::Nothing);
        }
        let root = if r.root == r.id {
            None
        } else {
            thread_post(s, &c.id, &l.channel, &r.root)?
        };
        let m = render(s, &c, &l, &group, &r)?;
        let mut cx = bridge::ctx(s, bot, &c.id, &l.space);
        bridge::file(
            &mut cx,
            &SRC,
            &m.key,
            m.card,
            &m.title,
            &m.text,
            root.as_deref(),
        )
    })
    .await
}

/// One message as Graph has it, which the team's own consent lets us read:
/// the names of its files, its subject, or a thread we haven't seen.
async fn from_graph(c: &Conn, l: &Link, group: &str, root: &str, id: &str) -> Option<Raw> {
    if group.is_empty() {
        return None;
    }
    let e = auth::enc;
    let mut path = format!(
        "/teams/{}/channels/{}/messages/{}",
        e(group),
        e(&l.channel),
        e(root)
    );
    if root != id {
        path.push_str(&format!("/replies/{}", e(id)));
    }
    let v = c.app.graph(&c.app.cloud.graph(&path)).await.ok()?;
    raw_of_graph(&v, &c.app.client_id)
}

// MARK: activities

/// Remembers the team an activity came from: the only way to know which
/// teams the app is in.
fn note_team(s: &Store, conn: &str, a: &Value) -> Result<Option<Team>> {
    let d = &a["channelData"];
    let team = d["team"]["id"]
        .as_str()
        .or(d["teamsTeamId"].as_str())
        .filter(|t| channel_ok(t));
    let Some(team) = team else {
        return Ok(None);
    };
    let group = d["team"]["aadGroupId"]
        .as_str()
        .filter(|g| auth::is_guid(g));
    s.conn().execute(
        "INSERT INTO srv_teams_teams(conn, team, name, aad_group, service_url, seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(conn, team) DO UPDATE SET service_url = excluded.service_url, seen_at = excluded.seen_at,
           name = CASE WHEN excluded.name = '' THEN srv_teams_teams.name ELSE excluded.name END,
           aad_group = CASE WHEN excluded.aad_group = '' THEN srv_teams_teams.aad_group ELSE excluded.aad_group END",
        params![
            conn,
            team,
            clip(d["team"]["name"].as_str().unwrap_or(""), 120),
            group.unwrap_or(""),
            a["serviceUrl"].as_str().unwrap_or(""),
            now_ms()
        ],
    )?;
    team_of(s, conn, team)
}

/// The app came to a team, or left it.
fn membership(c: &Conn, a: &Value) -> Option<bool> {
    let me = |list: &Value| {
        list.as_array()
            .into_iter()
            .flatten()
            .any(|m| m["id"].as_str() == Some(&c.bot_id()))
    };
    if a["type"] == "installationUpdate" {
        let what = a["action"].as_str().unwrap_or("");
        return Some(!what.starts_with("remove"));
    }
    let ev = a["channelData"]["eventType"].as_str().unwrap_or("");
    if me(&a["membersRemoved"]) || matches!(ev, "teamDeleted" | "teamHardDeleted") {
        return Some(false);
    }
    // Anything else it's told about a team means it is in it.
    Some(true)
}

/// Channels and teams that were renamed, deleted or brought back.
fn changes(s: &Store, conn: &str, a: &Value) -> Result<()> {
    let d = &a["channelData"];
    let Some(ch) = d["channel"]["id"].as_str() else {
        return Ok(());
    };
    let set = |sql: &str, v: Option<&str>| {
        s.conn().execute(
            &format!("UPDATE srv_teams_links SET {sql} WHERE conn = ?1 AND channel = ?2"),
            params![conn, ch, v],
        )
    };
    match d["eventType"].as_str() {
        Some("channelRenamed") => {
            if let Some(n) = d["channel"]["name"].as_str().filter(|n| !n.is_empty()) {
                set("channel_name = ?3", Some(&clip(n, 80)))?;
            }
        }
        Some("channelDeleted") => {
            set("error = ?3", Some("the channel was deleted in Teams"))?;
        }
        Some("channelRestored") => {
            set("error = ?3", None)?;
        }
        _ => {}
    }
    Ok(())
}

/// A chat with the app: a one-time code links the sender.
async fn chat(srv: &Shared, c: &Conn, a: &Value) -> Result<()> {
    let code = a["text"].as_str().unwrap_or("").trim().to_string();
    let conv = a["conversation"]["id"].as_str().unwrap_or("").to_string();
    let who = Who::of(&a["from"]);
    if !code.to_ascii_uppercase().starts_with("BF-") || code.len() > 20 || who.user.is_empty() {
        return Ok(());
    }
    let cid = c.id.clone();
    let linked = on_store(srv, move |s, _| {
        person(s, &cid, &who)?;
        redeem(s, &cid, &who.user, &code)
    })
    .await?;
    let reply = match linked {
        Some(h) => format!("Linked: your Teams messages now show as @{h} in Blastfurnace."),
        None => {
            "That code didn't work; it may have expired. Ask Blastfurnace for a new one.".into()
        }
    };
    let said = c
        .app
        .bot(
            a["serviceUrl"].as_str().unwrap_or(""),
            reqwest::Method::POST,
            &format!("/conversations/{}/activities", auth::enc(&conv)),
            Some(&json!({"type": "message", "textFormat": "plain", "text": reply})),
        )
        .await;
    if let Err(f) = said {
        // The code is used; saying so again wouldn't help.
        crate::report!("teams: couldn't answer a code: {}", f.text());
    }
    Ok(())
}

/// Handles one activity; answers whether anything here changed.
async fn handle(srv: &Shared, c: &Conn, a: &Value) -> Result<bool> {
    let kind = a["type"].as_str().unwrap_or("");
    let talk = a["conversation"]["conversationType"].as_str();
    if kind == "message" && talk == Some("personal") {
        chat(srv, c, a).await?;
        return Ok(false);
    }
    let (c2, a2) = (c.clone(), a.clone());
    let update = matches!(kind, "conversationUpdate" | "installationUpdate");
    let team = on_store(srv, move |s, _| {
        let Some(t) = note_team(s, &c2.id, &a2)? else {
            return Ok(None);
        };
        if update && membership(&c2, &a2) == Some(false) {
            set_removed(s, &c2.id, &t.team)?;
            return Ok(None);
        }
        if t.removed {
            s.conn().execute(
                "UPDATE srv_teams_teams SET removed = 0 WHERE conn = ?1 AND team = ?2",
                params![c2.id, t.team],
            )?;
            s.conn().execute(
                "UPDATE srv_teams_links SET error = NULL WHERE conn = ?1 AND team = ?2",
                params![c2.id, t.team],
            )?;
        }
        if update {
            changes(s, &c2.id, &a2)?;
        }
        Ok(Some(t))
    })
    .await?;
    let (Some(team), Some((channel, root))) = (team, place(a)) else {
        return Ok(false);
    };
    if update {
        return Ok(false);
    }
    let cid = c.id.clone();
    let Some(l) = srv
        .with_store(|s| link_where(s, "channel = ?1", &channel))?
        .filter(|l| l.conn == cid)
    else {
        return Ok(false);
    };
    let from = a["from"]["id"].as_str().unwrap_or("");
    let ours = from == c.bot_id() || a["from"]["role"] == "bot" && a["recipient"]["id"] == from;
    if ours {
        return Ok(false);
    }
    // Files and thread starts are read with the team's group.
    let group = if team.group.is_empty() {
        details(srv, c, team.clone())
            .await
            .map(|t| t.group)
            .unwrap_or_default()
    } else {
        team.group.clone()
    };
    match kind {
        "message" => {
            let mut r = raw_of_activity(a, &root);
            let holes = r.html.as_deref().is_some_and(|h| h.contains("<attachment"));
            if holes {
                if let Some(g) = from_graph(c, &l, &group, &r.root, &r.id).await {
                    // Names and addresses from Graph; who wrote it, from Teams.
                    r.files = g.files;
                    r.subject = g.subject;
                }
            }
            if r.root != r.id {
                let (cid, ch, rt) = (c.id.clone(), l.channel.clone(), r.root.clone());
                let known = srv.with_store(|s| thread_post(s, &cid, &ch, &rt))?;
                if known.is_none() {
                    if let Some(first) = from_graph(c, &l, &group, &r.root, &r.root).await {
                        file(srv, c, &l, &group, first).await?;
                    }
                }
            }
            Ok(file(srv, c, &l, &group, r).await? != Made::Nothing)
        }
        "messageUpdate" => {
            let mut r = raw_of_activity(a, &root);
            let bare = r.html.is_none() && r.plain.trim().is_empty();
            let holes = r.html.as_deref().is_some_and(|h| h.contains("<attachment"));
            if bare || holes {
                match from_graph(c, &l, &group, &r.root, &r.id).await {
                    Some(g) if bare => {
                        r = Raw { from: r.from, ..g };
                    }
                    Some(g) => {
                        r.files = g.files;
                        r.subject = g.subject;
                    }
                    // An edit without its text can't be followed.
                    None if bare => return Ok(false),
                    None => {}
                }
            }
            let c2 = c.clone();
            on_store(srv, move |s, bot| {
                let m = render(s, &c2, &l, &group, &r)?;
                let Some(found) = bridge::find(s, &SRC, &c2.id, &m.key)? else {
                    return Ok(false);
                };
                let mut cx = bridge::ctx(s, bot, &c2.id, &l.space);
                bridge::edit(&mut cx, &SRC, found, &m.title, &m.text)
            })
            .await
        }
        "messageDelete" => {
            let Some(k) = key(&channel, &root, a["id"].as_str().unwrap_or("")) else {
                return Ok(false);
            };
            let cid = c.id.clone();
            on_store(srv, move |s, bot| {
                let Some(found) = bridge::find(s, &SRC, &cid, &k)? else {
                    return Ok(false);
                };
                bridge::delete(&mut bridge::ctx(s, bot, &cid, &l.space), &SRC, found)
            })
            .await
        }
        "messageReaction" => {
            let id = a["replyToId"].as_str().unwrap_or("");
            let Some(k) = key(&channel, &root, id) else {
                return Ok(false);
            };
            let (cid, who) = (c.id.clone(), Who::of(&a["from"]).user);
            let list = |v: &Value| -> Vec<&'static str> {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| text::emoji(r["type"].as_str()?))
                    .collect()
            };
            let (on, off) = (list(&a["reactionsAdded"]), list(&a["reactionsRemoved"]));
            on_store(srv, move |s, bot| {
                let mut changed = false;
                for (e, add) in off
                    .iter()
                    .map(|e| (*e, false))
                    .chain(on.iter().map(|e| (*e, true)))
                {
                    let Some(found) = bridge::find(s, &SRC, &cid, &k)? else {
                        return Ok(false);
                    };
                    let mut cx = bridge::ctx(s, bot, &cid, &l.space);
                    changed |= bridge::react(&mut cx, &SRC, found, &who, e, add)?;
                }
                Ok(changed)
            })
            .await
        }
        _ => Ok(false),
    }
}

/// One thing at a time per connection, so a live edit can't overtake the
/// same message in a backfill.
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

/// Files the oldest activity that waits; answers whether there was one.
async fn next(srv: &Shared) -> Result<bool> {
    let row: Option<(i64, String, String, i64)> = srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT id, conn, json, tries FROM srv_teams_in ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    })?;
    let Some((id, conn, raw, tries)) = row else {
        return Ok(false);
    };
    let c = srv.with_store(|s| Ok(load(s, &conn).ok()))?;
    let mut again = false;
    if let Some(c) = c {
        let lock = lock_of(&c.id);
        let _g = lock.lock().await;
        let a: Value = serde_json::from_str(&raw).unwrap_or_default();
        match handle(srv, &c, &a).await {
            Ok(true) => srv.notify_pub(),
            Ok(false) => {}
            Err(e) => {
                crate::report!("teams: an activity couldn't be filed: {e:#}");
                again = tries < 2;
            }
        }
    }
    srv.with_store(|s| {
        let sql = if again {
            "UPDATE srv_teams_in SET tries = tries + 1 WHERE id = ?1"
        } else {
            "DELETE FROM srv_teams_in WHERE id = ?1"
        };
        s.conn().execute(sql, [id])?;
        Ok(())
    })?;
    if again {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(true)
}

pub(crate) fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut woken = WAKE.subscribe();
        loop {
            match next(&srv).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => crate::report!("teams: {e:#}"),
            }
            tokio::select! {
                _ = woken.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

// MARK: backfill

/// Why history can't be read, in words an admin can act on.
fn no_history(f: Fail) -> anyhow::Error {
    match f {
        Fail::No(403 | 404, m) => anyhow!(
            "not available: Microsoft Graph refused this team's history ({m}). It needs the app's ChannelMessage.Read.Group permission, granted when the app is added to the team; update the app from the current manifest and add it again"
        ),
        f => f.into(),
    }
}

/// Imports a channel's recent history, oldest first; what's already here
/// is skipped.
pub async fn backfill(
    srv: &Shared,
    actor: &str,
    link: &str,
    limit: Option<usize>,
    replies: bool,
) -> Result<Value> {
    let (lid, a) = (link.to_string(), actor.to_string());
    let (c, l, t) = srv.with_store(|s| {
        let l = link_by_id(s, &lid)?;
        ensure!(
            can_manage(s, &l.space, &a)?,
            "forbidden: space admins import Teams history"
        );
        let t = team_of(s, &l.conn, &l.team)?.filter(|t| !t.removed);
        Ok((load(s, &l.conn)?, l, t))
    })?;
    let Some(t) = t else {
        bail!("not available: {}", super::REMOVED);
    };
    let group = details(srv, &c, t).await?.group;
    ensure!(
        !group.is_empty(),
        "not available: Teams didn't say which Microsoft 365 group this team is, so its history can't be read"
    );
    let want = limit.unwrap_or(100).clamp(1, MAX_BACKFILL);
    let mut url = c.app.cloud.graph(&format!(
        "/teams/{}/channels/{}/messages?$top={}{}",
        auth::enc(&group),
        auth::enc(&l.channel),
        want.min(50),
        if replies { "&$expand=replies" } else { "" }
    ));
    let mut msgs: Vec<Value> = vec![];
    while msgs.len() < want {
        let v = c.app.graph(&url).await;
        if let Err(f) = &v {
            srv.with_store(|s| note_fail(s, &c.id, None, f))?;
        }
        let v = v.map_err(no_history)?;
        let page = v["value"].as_array().cloned().unwrap_or_default();
        if page.is_empty() {
            break;
        }
        msgs.extend(page);
        match v["@odata.nextLink"].as_str() {
            Some(n) if c.app.cloud.is_graph(n) => url = n.to_string(),
            _ => break,
        }
    }
    msgs.truncate(want);
    // Graph sorts threads by their last change; ids are the time each
    // message was written.
    let at = |m: &Value| {
        m["id"]
            .as_str()
            .and_then(|i| i.parse::<i64>().ok())
            .unwrap_or(0)
    };
    msgs.sort_by_key(at);
    let lock = lock_of(&c.id);
    let _g = lock.lock().await;
    let (mut posts, mut comments, mut threads) = (0, 0, 0);
    for m in &msgs {
        let Some(r) = raw_of_graph(m, &c.app.client_id) else {
            continue;
        };
        match file(srv, &c, &l, &group, r).await? {
            Made::Post => posts += 1,
            Made::Comment => comments += 1,
            Made::Nothing => {}
        }
        let mut kids = m["replies"].as_array().cloned().unwrap_or_default();
        if !replies || kids.is_empty() || threads >= MAX_THREADS {
            continue;
        }
        threads += 1;
        let mut more = m["replies@odata.nextLink"].as_str().map(str::to_string);
        for _ in 0..4 {
            let Some(u) = more.take().filter(|u| c.app.cloud.is_graph(u)) else {
                break;
            };
            let v = c.app.graph(&u).await.map_err(no_history)?;
            kids.extend(v["value"].as_array().cloned().unwrap_or_default());
            more = v["@odata.nextLink"].as_str().map(str::to_string);
        }
        kids.sort_by_key(at);
        for k in &kids {
            let Some(mut r) = raw_of_graph(k, &c.app.client_id) else {
                continue;
            };
            r.root = m["id"].as_str().unwrap_or("").into();
            if file(srv, &c, &l, &group, r).await? == Made::Comment {
                comments += 1;
            }
        }
    }
    srv.notify_pub();
    Ok(json!({"posts": posts, "comments": comments, "read": msgs.len(), "threads": threads}))
}

#[cfg(test)]
mod tests {
    use super::super::auth::{App, Cloud};
    use super::*;

    const TENANT: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const APP: &str = "bbbbbbbb-0000-4000-8000-000000000002";

    fn conn() -> Conn {
        Conn {
            id: "tm_1".into(),
            app: App {
                cloud: Cloud::default(),
                tenant: TENANT.into(),
                client_id: APP.into(),
                secret: String::new(),
            },
        }
    }

    #[test]
    fn only_our_tenant_and_microsofts_address() {
        let conns = [conn()];
        let url = "https://smba.trafficmanager.net/emea/";
        let a = |service: &str, tenant: &str| {
            json!({"type": "message", "channelId": "msteams", "serviceUrl": service,
                "conversation": {"id": "19:a@thread.tacv2", "tenantId": tenant},
                "channelData": {"tenant": {"id": tenant}}})
        };
        let claims = json!({"serviceurl": url});
        let no = |c: &Value, a: &Value| accept(&conns, c, a).err().unwrap().to_string();
        assert!(accept(&conns, &claims, &a(url, TENANT)).is_ok());
        assert!(accept(&conns, &claims, &a(url, &TENANT.to_uppercase())).is_ok());
        let other = "cccccccc-0000-4000-8000-000000000003";
        assert!(no(&claims, &a(url, other)).contains("organisation"));
        let mut mixed = a(url, TENANT);
        mixed["conversation"]["tenantId"] = json!(other);
        assert!(no(&claims, &mixed).contains("organisation"));
        mixed["conversation"] = json!({});
        mixed["channelData"] = json!({});
        assert!(no(&claims, &mixed).contains("organisation"));
        // The activity can't send us elsewhere than the token says, nor the
        // token elsewhere than Microsoft.
        let evil = "https://evil.example.com/";
        assert!(no(&claims, &a(evil, TENANT)).contains("another service address"));
        assert!(no(&json!({}), &a(url, TENANT)).contains("another service address"));
        assert!(no(&json!({"serviceurl": evil}), &a(evil, TENANT)).contains("isn't Microsoft's"));
        let mut web = a(url, TENANT);
        web["channelId"] = json!("webchat");
        assert!(no(&claims, &web).contains("not from Microsoft Teams"));
    }

    #[test]
    fn threads_and_keys() {
        let p = |v: Value| place(&v);
        assert_eq!(
            p(json!({"id": "2", "conversation": {"id": "19:a@thread.tacv2;messageid=1"}})),
            Some(("19:a@thread.tacv2".into(), "1".into()))
        );
        assert_eq!(
            p(
                json!({"id": "2", "conversation": {"id": "19:a@thread.tacv2;messageid=1"},
                "channelData": {"channel": {"id": "19:b@thread.tacv2"}, "replyChain": {"id": "9"}}})
            ),
            Some(("19:b@thread.tacv2".into(), "9".into()))
        );
        assert_eq!(
            p(json!({"id": "2", "conversation": {"id": "19:a@thread.tacv2"}})),
            Some(("19:a@thread.tacv2".into(), "2".into()))
        );
        assert_eq!(p(json!({"id": "2", "conversation": {"id": "x|y"}})), None);
        assert_eq!(key("19:a@t", "1", "2").as_deref(), Some("19:a@t|1|2"));
        assert_eq!(key("19:a@t", "1|3", "2"), None);
        assert_eq!(key("19:a@t", "1", ""), None);
    }

    #[test]
    fn graph_messages() {
        let m = json!({"id": "5", "replyToId": "1", "messageType": "message", "subject": "Plan",
            "from": {"user": {"id": "u-1", "displayName": "Mia"}},
            "body": {"contentType": "html", "content": "<p>Hi <at id=\"0\">Ken</at></p>"},
            "mentions": [{"id": 0, "mentionText": "Ken", "mentioned": {"user": {"id": "u-2", "displayName": "Ken"}}}],
            "attachments": [{"id": "F", "contentType": "reference", "name": "plan.docx",
                "contentUrl": "https://acme.example.com/plan.docx"}]});
        let r = raw_of_graph(&m, APP).unwrap();
        assert_eq!(
            (r.id.as_str(), r.root.as_str(), r.subject.as_str()),
            ("5", "1", "Plan")
        );
        assert_eq!(r.mentions[0].0.as_deref(), Some("0"));
        assert_eq!(r.files[0].1, "plan.docx");
        let with = |k: &str, v: Value| {
            let mut x = m.clone();
            x[k] = v;
            raw_of_graph(&x, APP)
        };
        assert!(with("messageType", json!("systemEventMessage")).is_none());
        assert!(with("deletedDateTime", json!("2026-01-01T00:00:00Z")).is_none());
        assert!(with(
            "from",
            json!({"application": {"id": APP, "displayName": "Blastfurnace"}})
        )
        .is_none());
    }
}
