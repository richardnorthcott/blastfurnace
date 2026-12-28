// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Everyday chat: pins, saved items, status and do not disturb, user groups,
//! keywords, scheduled messages, link previews, group direct messages,
//! forwarding, and spaces from templates. See docs/PARITY.md.

use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::{
    new_id, now_ms, Card, CardField, ColumnType, CommentKind, ListColumn, Op, PostType, Role,
    SpaceKind,
};
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn st<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|x| !x.trim().is_empty())
        .ok_or_else(|| anyhow!("invalid: give {k}"))
}

fn enc(v: &str) -> String {
    crate::actions::pct_pub(v)
}

fn handles(r: &Value, k: &str) -> Vec<String> {
    match &r[k] {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|h| h.trim().trim_start_matches('@').to_lowercase())
            .filter(|h| !h.is_empty())
            .collect(),
        Value::String(s) => s
            .split([',', ' '])
            .map(|h| h.trim().trim_start_matches('@').to_lowercase())
            .filter(|h| !h.is_empty())
            .collect(),
        _ => vec![],
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "pin" => {
            let sess = c.require_session()?;
            c.post(
                &sess,
                "/v1/pins",
                &json!({
                    "target": st(r, "target")?,
                    "on": r["on"].as_bool().unwrap_or(true),
                    "mine": r["mine"].as_bool().unwrap_or(false),
                }),
            )
        }
        "pins" if r["mine"].as_bool().unwrap_or(false) => {
            let sess = c.require_session()?;
            let path = match r["space"].as_str().filter(|x| !x.is_empty()) {
                Some(sp) => format!("/v1/pins/mine?space={}", enc(sp)),
                None => "/v1/pins/mine".to_string(),
            };
            c.get(&sess, &path, T)
        }
        "pins" => {
            let sess = c.require_session()?;
            c.get(
                &sess,
                &format!("/v1/spaces/{}/pins", enc(st(r, "space")?)),
                T,
            )
        }
        "save" => {
            let sess = c.require_session()?;
            let mut b =
                json!({"target": st(r, "target")?, "on": r["on"].as_bool().unwrap_or(true)});
            if let Some(n) = r["note"].as_str() {
                b["note"] = json!(n);
            }
            if let Some(d) = r["done"].as_bool() {
                b["done"] = json!(d);
            }
            // A reminder about it then (a Bellows reminder), or none (null).
            if let Some(m) = r["remind_in_minutes"].as_f64() {
                b["remind_at"] = json!(now_ms() + (m * 60_000.0) as i64);
            } else if let Some(v) = r.get("remind_at") {
                b["remind_at"] = match v {
                    Value::Null => Value::Null,
                    v => json!(when_of(&json!({"at": v}))?),
                };
            }
            c.post(&sess, "/v1/saved", &b)
        }
        "saved" => {
            let sess = c.require_session()?;
            let done = r["done"].as_bool().unwrap_or(false);
            c.get(&sess, &format!("/v1/saved?done={done}"), T)
        }
        "set_status" => {
            let sess = c.require_session()?;
            let mut b = json!({});
            for k in [
                "emoji",
                "text",
                "until",
                "clear",
                "dnd_minutes",
                "dnd_until",
            ] {
                if !r[k].is_null() {
                    b[k] = r[k].clone();
                }
            }
            if let Some(m) = r["in_minutes"].as_i64() {
                b["until"] = json!(now_ms() + m * 60_000);
            }
            c.put(&sess, "/v1/status", &b)
        }
        "presence" => {
            let sess = c.require_session()?;
            let hs = handles(r, "handles");
            let path = if hs.is_empty() {
                "/v1/status".to_string()
            } else {
                format!("/v1/status?handles={}", enc(&hs.join(",")))
            };
            c.get(&sess, &path, T)
        }
        "usergroups" => {
            let sess = c.require_session()?;
            let v = c.get(&sess, "/v1/usergroups", T)?;
            refresh_mine(c)?;
            Ok(v)
        }
        "usergroup" => {
            let sess = c.require_session()?;
            let mut b = json!({"handle": st(r, "handle")?});
            for k in ["name", "description"] {
                if let Some(v) = r[k].as_str() {
                    b[k] = json!(v);
                }
            }
            if !r["members"].is_null() {
                b["members"] = json!(handles(r, "members"));
            }
            b["add"] = json!(handles(r, "add"));
            b["remove"] = json!(handles(r, "remove"));
            let v = c.post(&sess, "/v1/usergroups", &b)?;
            refresh_mine(c)?;
            Ok(v)
        }
        "usergroup_delete" => {
            let sess = c.require_session()?;
            let v = c.delete(&sess, &format!("/v1/usergroups/{}", enc(st(r, "handle")?)))?;
            refresh_mine(c)?;
            Ok(v)
        }
        "keywords" => {
            let mine = refresh_mine(c)?;
            Ok(json!({"keywords": mine["keywords"]}))
        }
        "set_keywords" => {
            let sess = c.require_session()?;
            let words: Vec<String> = match &r["keywords"] {
                Value::Array(a) => a
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                Value::String(s) => s.split(',').map(str::to_string).collect(),
                _ => bail!("invalid: keywords is a list of words or phrases"),
            };
            let v = c.put(&sess, "/v1/keywords", &json!({"keywords": words}))?;
            refresh_mine(c)?;
            Ok(v)
        }
        "schedule" => schedule(c, r),
        "scheduled" => {
            let sess = c.require_session()?;
            let mut v = c.get(&sess, "/v1/scheduled", T)?;
            if let Some(a) = v.as_array_mut() {
                a.extend(crate::everyday::held_list(c)?);
                a.sort_by_key(|x| x["at"].as_i64().unwrap_or(0));
            }
            Ok(v)
        }
        "schedule_cancel" => {
            let sess = c.require_session()?;
            let id = st(r, "id")?;
            if crate::everyday::cancel_held(c, id)? {
                return Ok(json!({"id": id, "cancelled": true}));
            }
            c.delete(&sess, &format!("/v1/scheduled/{}", enc(id)))
        }
        "unfurl" => unfurl(c, r),
        "dm" => dm(c, r),
        "forward" => forward(c, r),
        "templates" => Ok(json!(TEMPLATES
            .iter()
            .map(|(id, about)| json!({"id": id, "about": about, "template": builtin(id)}))
            .collect::<Vec<_>>())),
        "space_template" => space_template(c, r),
        "create_from_template" => create_from_template(c, r),
        other => bail!("unknown action {other:?}"),
    }
}

/// Fetches your user groups and keywords into the library, where the
/// home lanes read them (meta `mention_groups` and `keywords`).
pub(crate) fn refresh_mine(c: &Client) -> Result<Value> {
    let sess = c.require_session()?;
    let v = c.get(&sess, "/v1/chat/mine", T)?;
    c.with_store(|s| {
        s.meta_set("mention_groups", &v["mention_groups"].to_string())?;
        s.meta_set("keywords", &v["keywords"].to_string())
    })?;
    Ok(v)
}

fn when_of(r: &Value) -> Result<i64> {
    if let Some(m) = r["in_minutes"].as_f64() {
        return Ok(now_ms() + (m * 60_000.0) as i64);
    }
    match &r["at"] {
        Value::Number(n) => n.as_i64().context("invalid: at is ms since 1970"),
        Value::String(s) => blastfurnace_proto::time::parse_rfc3339(s)
            .map(Ok)
            .unwrap_or_else(|| s.trim().parse::<i64>())
            .map_err(|_| anyhow!("invalid: at is ms since 1970 or an RFC 3339 time")),
        _ => bail!("invalid: give at (a time) or in_minutes"),
    }
}

/// Signs a post or comment dated later and gives it to the server to send then.
fn schedule(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let at = when_of(r)?;
    let (space, op) = match (r["post"].as_str(), r["space"].as_str()) {
        (Some(post), _) => {
            let space = c.space_of_target(post)?;
            (
                space,
                Op::CommentCreate {
                    comment: new_id("c"),
                    post: post.into(),
                    parent: r["parent"].as_str().map(str::to_string),
                    body: st(r, "body")?.to_string(),
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: None,
                },
            )
        }
        (None, Some(space)) => (
            space.to_string(),
            Op::PostCreate {
                post: new_id("p"),
                title: st(r, "title")?.trim().to_string(),
                body: r["body"].as_str().unwrap_or("").to_string(),
                post_type: match &r["type"] {
                    Value::Null => PostType::default(),
                    t => serde_json::from_value(t.clone()).map_err(|_| anyhow!("bad type: {t}"))?,
                },
                no_bump: false,
                card: None,
            },
        ),
        _ => bail!(
            "invalid: give a space (and title) for a post, or a post (and body) for a comment"
        ),
    };
    // An encrypted space's server can't hold it; this device does.
    if c.seal_needed(&space)? {
        return crate::everyday::hold(c, &space, op, at);
    }
    let ev = c.sign_at(&space, op, at)?;
    c.post(&sess, "/v1/scheduled", &json!({"event": ev}))
}

/// A link's preview, from the server; never asked for in an end-to-end
/// encrypted space, so its server doesn't learn the link.
fn unfurl(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let url = st(r, "url")?;
    let space = r["space"].as_str();
    if let Some(sp) = space {
        if c.seal_needed(sp)? {
            return Ok(json!({"url": url, "skipped": "e2ee"}));
        }
    }
    let mut b = json!({"url": url});
    if let Some(sp) = space {
        b["space"] = json!(sp);
    }
    let mut v = c.post(&sess, "/v1/unfurl", &b)?;
    // A card ready to put on a post or comment.
    let mut fields = vec![];
    for (label, k) in [("Site", "site_name"), ("Description", "description")] {
        if let Some(x) = v[k].as_str().filter(|x| !x.is_empty()) {
            fields.push(json!({"label": label, "value": x}));
        }
    }
    fields.push(json!({"label": "Link", "value": v["url"]}));
    v["card"] = json!({"kind": "link", "title": v["title"].as_str().or(v["url"].as_str()).unwrap_or(url), "fields": fields});
    Ok(v)
}

/// The direct message with exactly these people (you and them), made if
/// there isn't one: two people, or a group of up to 50.
fn dm(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let mut others = vec![];
    for h in handles(r, "handles") {
        let a = c
            .with_store(|s| s.account_by_handle(&h))?
            .with_context(|| format!("not found: no one called @{h}"))?;
        if a.id != sess.account && !others.iter().any(|(id, _): &(String, String)| *id == a.id) {
            others.push((a.id, a.name));
        }
    }
    ensure!(
        !others.is_empty(),
        "invalid: give handles, the people to message"
    );
    ensure!(
        others.len() < 50,
        "invalid: a group direct message has at most 50 people"
    );
    let mut want: Vec<String> = others.iter().map(|o| o.0.clone()).collect();
    want.push(sess.account.clone());
    want.sort();
    let found: Option<String> = c.with_store(|s| {
        let spaces: Vec<String> = s
            .conn()
            .prepare(
                "SELECT s.id FROM spaces s JOIN members m ON m.space = s.id AND m.account = ?1
                 WHERE s.kind = 'dm' AND s.archived = 0 ORDER BY s.created_at",
            )?
            .query_map([&sess.account], |x| x.get(0))?
            .collect::<Result<_, _>>()?;
        for sp in spaces {
            let mut m: Vec<String> = s
                .conn()
                .prepare("SELECT account FROM members WHERE space = ?1")?
                .query_map([&sp], |x| x.get(0))?
                .collect::<Result<_, _>>()?;
            m.sort();
            if m == want {
                return Ok(Some(sp));
            }
        }
        Ok(None)
    })?;
    if let Some(sp) = found {
        return Ok(json!({"space": sp, "created": false}));
    }
    let mut names: Vec<String> = others.iter().map(|o| o.1.clone()).collect();
    names.sort();
    let name = r["name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| names.join(", "));
    let space = new_id("s");
    c.submit_now(
        &space,
        Op::SpaceCreate {
            name: name
                .chars()
                .take(blastfurnace_engine::DM_NAME_MAX)
                .collect(),
            topic: String::new(),
            space_kind: SpaceKind::Dm,
            project: false,
            e2ee: false,
        },
    )?;
    for (id, _) in &others {
        c.submit_now(
            &space,
            Op::MemberSet {
                account: id.clone(),
                role: Role::Member,
            },
        )?;
    }
    Ok(json!({"space": space, "created": true, "name": name}))
}

/// Shares a post or comment in another space (as a new post) or thread
/// (as a comment), quoted, with a `forwarded` card saying where it's from.
fn forward(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let target = st(r, "target")?;
    let src_space = c.space_of_target(target)?;
    let (title, body, author, at, space_name) = c.with_store(|s| {
        let row = s
            .conn()
            .query_row(
                "SELECT p.title, p.body, p.author, p.created_at FROM posts p WHERE p.id = ?1 AND p.deleted = 0
                 UNION ALL
                 SELECT p.title, c.body, c.author, c.created_at FROM comments c JOIN posts p ON p.id = c.post
                 WHERE c.id = ?1 AND c.deleted = 0",
                [target],
                |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?, x.get::<_, String>(2)?, x.get::<_, i64>(3)?)),
            )
            .map_err(|_| anyhow!("not found: nothing to forward with that id"))?;
        ensure!(
            s.role(&src_space, &sess.account)?.is_some(),
            "not found: nothing to forward with that id"
        );
        let name: String = s
            .conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [&src_space], |x| x.get(0))?;
        Ok((row.0, row.1, row.2, row.3, name))
    })?;
    let (dest_space, dest_post) = match (r["post"].as_str(), r["space"].as_str()) {
        (Some(p), _) => (c.space_of_target(p)?, Some(p.to_string())),
        (None, Some(sp)) => (sp.to_string(), None),
        _ => bail!("invalid: give space (a new post there) or post (a comment on it)"),
    };
    ensure!(
        !c.seal_needed(&src_space)? || c.seal_needed(&dest_space)?,
        "forbidden: this is from an end-to-end encrypted space; forward it only to another encrypted space"
    );
    let who = c
        .with_store(|s| s.account(&author))?
        .map(|a| format!("{} (@{})", a.name, a.handle))
        .unwrap_or_else(|| "Someone".into());
    let mut text = String::new();
    if let Some(n) = r["note"].as_str().filter(|n| !n.trim().is_empty()) {
        text.push_str(n.trim());
        text.push_str("\n\n");
    }
    for line in body.lines() {
        text.push_str("> ");
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!("\n*— {who} in {space_name}*"));
    let date = blastfurnace_proto::time::minute_utc(at).unwrap_or_default();
    let card = Card {
        kind: "forwarded".into(),
        title: format!("Forwarded from {space_name}")
            .chars()
            .take(200)
            .collect(),
        fields: vec![
            CardField {
                label: "From".into(),
                value: who.chars().take(300).collect(),
            },
            CardField {
                label: "Space".into(),
                value: space_name.chars().take(300).collect(),
            },
            CardField {
                label: "Original date".into(),
                value: date,
            },
            CardField {
                label: "Original".into(),
                value: target.to_string(),
            },
        ],
        actions: vec![],
    };
    card.validate().map_err(|e| anyhow!("invalid: {e}"))?;
    match dest_post {
        Some(p) => {
            let comment = new_id("c");
            let mut out = c.submit_now(
                &dest_space,
                Op::CommentCreate {
                    comment: comment.clone(),
                    post: p,
                    parent: None,
                    body: text,
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: Some(card),
                },
            )?;
            out["comment"] = json!(comment);
            Ok(out)
        }
        None => {
            let post = new_id("p");
            let t = r["title"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("Fwd: {title}"));
            let mut out = c.submit_now(
                &dest_space,
                Op::PostCreate {
                    post: post.clone(),
                    title: t.chars().take(290).collect(),
                    body: text,
                    post_type: PostType::default(),
                    no_bump: false,
                    card: Some(card),
                },
            )?;
            out["post"] = json!(post);
            Ok(out)
        }
    }
}

// MARK: templates

const TEMPLATES: &[(&str, &str)] = &[
    (
        "community",
        "An open community: rules (pinned), introductions and announcements",
    ),
    (
        "incident",
        "An incident room: a runbook (pinned) and a timeline list",
    ),
    (
        "project",
        "A project: kickoff post (pinned), tasks board, decisions list",
    ),
    (
        "support",
        "A support team: how we work (pinned) and a known-issues list",
    ),
    (
        "team",
        "A team's home: a welcome post (pinned) and a links list",
    ),
];

fn col(id: &str, name: &str, ty: &str, options: &[&str]) -> Value {
    json!({"id": id, "name": name, "ty": ty, "options": options})
}

fn builtin(id: &str) -> Value {
    match id {
        "community" => json!({
            "topic": "Welcome! Read the rules, then say hello.", "kind": "open", "project": false,
            "posts": [
                {"title": "Rules", "type": "announcement", "pin": true,
                 "body": "1. Be kind and assume good intent.\n2. Stay on topic; use threads.\n3. No spam or self-promotion without asking.\n4. Report problems to the moderators."},
                {"title": "Introductions", "type": "discussion", "pin": false, "body": "Say hello: who you are and what brings you here."}
            ],
            "lists": []
        }),
        "incident" => json!({
            "topic": "Incident response", "kind": "closed", "project": false,
            "posts": [{"title": "Runbook", "type": "incident", "pin": true,
                       "body": "1. Name an incident lead.\n2. Post updates here every 30 minutes.\n3. Record what happened in the Timeline list.\n4. Write the follow-ups as tasks."}],
            "lists": [{"name": "Timeline", "view": "table", "columns": [
                col("time", "Time", "text", &[]), col("what", "What happened", "text", &[]), col("who", "Who", "person", &[])]}]
        }),
        "project" => json!({
            "topic": "", "kind": "closed", "project": true,
            "posts": [{"title": "Kickoff", "type": "announcement", "pin": true,
                       "body": "What we're making, why, and by when. Owners and first milestones below."}],
            "lists": [{"name": "Decisions", "view": "table", "columns": [
                col("title", "Decision", "text", &[]), col("status", "Status", "status", &["Proposed", "Agreed", "Reversed"]),
                col("owner", "Owner", "person", &[]), col("due", "Date", "date", &[])]}]
        }),
        "support" => json!({
            "topic": "Support", "kind": "closed", "project": false,
            "posts": [{"title": "How we work", "type": "announcement", "pin": true,
                       "body": "Who's on duty, how fast we answer, and when to escalate."}],
            "lists": [{"name": "Known issues", "view": "board", "columns": [
                col("title", "Issue", "text", &[]), col("status", "Status", "status", &["Open", "Workaround", "Fixed"]),
                col("link", "Link", "link", &[])]}]
        }),
        "team" => json!({
            "topic": "", "kind": "open", "project": false,
            "posts": [{"title": "Welcome", "type": "announcement", "pin": true,
                       "body": "What this space is for, who's here, and where to find things."}],
            "lists": [{"name": "Links", "view": "list", "columns": [
                col("title", "Title", "text", &[]), col("link", "Link", "link", &[])]}]
        }),
        _ => Value::Null,
    }
}

/// A template made from a space you're in: its topic, kind, lists'
/// columns and pinned posts (none of the conversation).
fn space_template(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let space = st(r, "space")?;
    let (topic, kind, project, lists) = c.with_store(|s| {
        ensure!(s.role(space, &sess.account)?.is_some(), "not found: no such space");
        let (topic, kind, project): (String, String, bool) = s.conn().query_row(
            "SELECT topic, kind, project FROM spaces WHERE id = ?1",
            [space],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
        )?;
        let lists: Vec<(String, String, String)> = s
            .conn()
            .prepare("SELECT name, view, columns FROM lists WHERE space = ?1 AND archived = 0 ORDER BY created_at")?
            .query_map([space], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok((topic, kind, project, lists))
    })?;
    let pins = c.get(&sess, &format!("/v1/spaces/{}/pins", enc(space)), T)?;
    let mut posts = vec![];
    for p in pins
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["kind"] == "post")
    {
        let row: Option<(String, String, String)> = c.with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT title, body, post_type FROM posts WHERE id = ?1 AND deleted = 0",
                    [p["target"].as_str().unwrap_or("")],
                    |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
                )
                .ok())
        })?;
        if let Some((title, body, ty)) = row {
            posts.push(json!({"title": title, "body": body, "type": ty, "pin": true}));
        }
    }
    let lists: Vec<Value> = lists
        .into_iter()
        .map(|(name, view, cols)| {
            json!({"name": name, "view": view, "columns": serde_json::from_str::<Value>(&cols).unwrap_or(json!([]))})
        })
        .collect();
    Ok(
        json!({"topic": topic, "kind": if kind == "dm" { "closed".into() } else { kind }, "project": project, "posts": posts, "lists": lists}),
    )
}

/// Makes a space from a template (a built-in's id, or a template object
/// such as `space_template` answers): its posts (pinning the ones marked)
/// and lists.
fn create_from_template(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let t = match &r["template"] {
        Value::String(id) => {
            let t = builtin(id);
            ensure!(!t.is_null(), "invalid: no template {id}; see templates");
            t
        }
        v @ Value::Object(_) => v.clone(),
        _ => bail!("invalid: template is a template's id or a template"),
    };
    let name = st(r, "name")?.trim().to_string();
    let kind: SpaceKind = match t["kind"].as_str().unwrap_or("open") {
        "dm" => SpaceKind::Closed,
        k => serde_json::from_value(json!(k)).map_err(|_| anyhow!("invalid: kind {k}"))?,
    };
    let space = new_id("s");
    c.submit_now(
        &space,
        Op::SpaceCreate {
            name: name.clone(),
            topic: r["topic"]
                .as_str()
                .or(t["topic"].as_str())
                .unwrap_or("")
                .to_string(),
            space_kind: r["kind"]
                .as_str()
                .and_then(|k| serde_json::from_value(json!(k)).ok())
                .unwrap_or(kind),
            project: t["project"].as_bool().unwrap_or(false),
            e2ee: false,
        },
    )?;
    let mut posts = vec![];
    for p in t["posts"].as_array().into_iter().flatten().take(20) {
        let post = new_id("p");
        let pt: PostType = serde_json::from_value(p["type"].clone()).unwrap_or_default();
        c.submit_now(
            &space,
            Op::PostCreate {
                post: post.clone(),
                title: p["title"]
                    .as_str()
                    .unwrap_or("Welcome")
                    .chars()
                    .take(290)
                    .collect(),
                body: p["body"].as_str().unwrap_or("").to_string(),
                post_type: pt,
                no_bump: false,
                card: None,
            },
        )?;
        if p["pin"].as_bool().unwrap_or(false) {
            c.post(&sess, "/v1/pins", &json!({"target": post, "on": true}))?;
        }
        posts.push(post);
    }
    let mut lists = vec![];
    for l in t["lists"].as_array().into_iter().flatten().take(10) {
        let columns: Vec<ListColumn> = serde_json::from_value(l["columns"].clone())
            .map_err(|e| anyhow!("invalid: a list's columns: {e}"))?;
        let group_by = columns
            .iter()
            .find(|c| c.ty == ColumnType::Status)
            .map(|c| c.id.clone());
        let list = new_id("l");
        c.submit_now(
            &space,
            Op::ListSet {
                list: list.clone(),
                name: l["name"].as_str().unwrap_or("List").to_string(),
                columns,
                view: l["view"].as_str().unwrap_or("table").to_string(),
                group_by,
                pinned: vec![],
                archived: false,
            },
        )?;
        lists.push(list);
    }
    Ok(json!({"space": space, "name": name, "posts": posts, "lists": lists}))
}
