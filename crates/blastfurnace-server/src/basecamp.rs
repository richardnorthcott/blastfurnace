// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Basecamp: to-dos, messages and comments as posts.
//!
//! A space admin registers Blastfurnace as an app at
//! launchpad.37signals.com/integrations (redirect URI
//! `<public URL>/v1/basecamp/oauth`), adds the client id and secret, and
//! signs in once. Every few minutes the server asks Basecamp (Basecamp 4
//! API) what changed:
//!
//! - each to-do becomes a Request post with a card (project, list, who
//!   it's assigned to, due date, link) and Comment and Complete buttons;
//!   completing or reopening it in Basecamp resolves or reopens the post;
//! - each message (message board post) becomes a Discussion post;
//! - comments on them arrive as comments on the post.
//!
//! The buttons run `basecamp_action {post, do: comment|complete|reopen,
//! body?}`, which writes back to Basecamp with the connection's token;
//! comments go through the secret firewall first. Tokens stay in the
//! server's encrypted database.

use crate::forge::{clip, Ctx};
use crate::signin_code::{self, Code};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, PostState, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_basecamp(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    config TEXT NOT NULL,
    secret TEXT NOT NULL DEFAULT '{}',
    api TEXT,
    cursors TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL,
    last_sync INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

const LAUNCHPAD: &str = "https://launchpad.37signals.com";
const AGENT: &str = "Blastfurnace (https://github.com/richardnorthcott/blastfurnace)";
/// The kinds of recording followed, in the order they're read.
const TYPES: [&str; 3] = ["Todo", "Message", "Comment"];

pub(crate) fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(AGENT)
        .build()?)
}

fn safe_base(u: &str) -> bool {
    u.starts_with("https://") || (cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:"))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn redirect(srv: &crate::Server) -> Result<String> {
    let base = srv.config.public_url.trim_end_matches('/');
    ensure!(
        !base.is_empty(),
        "the server needs --public-url for sign-in"
    );
    Ok(format!("{base}/v1/basecamp/oauth"))
}

/// Basecamp's rich text as plain text.
pub fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    let mut name = String::new();
    for ch in html.chars() {
        match ch {
            '<' => {
                tag = true;
                name.clear();
            }
            '>' if tag => {
                tag = false;
                let n = name.trim_start_matches('/').to_ascii_lowercase();
                if matches!(
                    n.as_str(),
                    "br" | "div" | "p" | "li" | "h1" | "h2" | "h3" | "blockquote"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
            }
            _ if tag => {
                if !name.contains(' ') {
                    name.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

fn html_of(text: &str) -> String {
    text.lines()
        .map(|l| {
            format!(
                "<div>{}</div>",
                l.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            )
        })
        .collect()
}

#[derive(Debug, Deserialize)]
pub struct AddReq {
    pub space: String,
    #[serde(default)]
    pub name: Option<String>,
    pub client_id: String,
    pub client_secret: String,
    /// Which Basecamp account, when the person has several.
    #[serde(default)]
    pub account: Option<String>,
    /// For tests: another Launchpad (http://127.0.0.1 in debug builds).
    #[serde(default)]
    pub launchpad: Option<String>,
}

fn sign_in_link(srv: &crate::Server, s: &Store, id: &str, by: &str) -> Result<String> {
    link_for(srv, s, id, "srv_basecamp", id, by)
}

/// A link to sign in with, through the app of connection `conn`. What comes
/// back belongs to row `id` of `table`, which is ours, never input.
pub(crate) fn link_for(
    srv: &crate::Server,
    s: &Store,
    conn: &str,
    table: &str,
    id: &str,
    by: &str,
) -> Result<String> {
    let config: String = s.conn().query_row(
        "SELECT config FROM srv_basecamp WHERE id = ?1",
        [conn],
        |r| r.get(0),
    )?;
    let secret: String = s.conn().query_row(
        &format!("SELECT secret FROM {table} WHERE id = ?1"),
        [id],
        |r| r.get(0),
    )?;
    let cfg: Value = serde_json::from_str(&config)?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    let state = format!("{id}.{}", db::random_token());
    sec["state"] = json!(state);
    sec["state_until"] = json!(now_ms() + 15 * 60_000);
    signin_code::started(&mut sec, by);
    s.conn().execute(
        &format!("UPDATE {table} SET secret = ?2 WHERE id = ?1"),
        params![id, sec.to_string()],
    )?;
    Ok(format!(
        "{}/authorization/new?type=web_server&client_id={}&redirect_uri={}&state={}",
        cfg["launchpad"].as_str().unwrap_or(LAUNCHPAD),
        enc(cfg["client_id"].as_str().unwrap_or("")),
        enc(&redirect(srv)?),
        enc(&state)
    ))
}

pub fn add(srv: &crate::Server, s: &Store, actor: &str, req: &AddReq) -> Result<Value> {
    ensure!(
        can_manage(s, &req.space, actor)?,
        "forbidden: space admins connect Basecamp"
    );
    ensure!(
        s.role(&req.space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it signs Basecamp's posts"
    );
    ensure!(
        !req.client_id.trim().is_empty() && !req.client_secret.trim().is_empty(),
        "invalid: Basecamp needs the client_id and client_secret of the app you registered at launchpad.37signals.com/integrations"
    );
    let mut cfg = json!({"client_id": req.client_id.trim()});
    if let Some(a) = &req.account {
        cfg["account"] = json!(a);
    }
    if let Some(l) = &req.launchpad {
        ensure!(
            cfg!(debug_assertions) && l.starts_with("http://127.0.0.1:"),
            "invalid: launchpad is only for tests"
        );
        cfg["launchpad"] = json!(l.trim_end_matches('/'));
    }
    let id = new_id("bc");
    let name = req.name.clone().unwrap_or_else(|| "Basecamp".into());
    s.conn().execute(
        "INSERT INTO srv_basecamp(id, space, name, config, secret, status, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, 'needs sign-in', ?6, ?7)",
        params![id, req.space, clip(name.trim(), 80), cfg.to_string(), json!({"client_secret": req.client_secret.trim()}).to_string(), actor, now_ms()],
    )?;
    db::audit(s, actor, "basecamp_added", &id)?;
    Ok(json!({
        "id": id,
        "status": "needs sign-in",
        "sign_in": sign_in_link(srv, s, &id, actor)?,
        "redirect_uri": redirect(srv)?,
    }))
}

pub fn list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    type Row = (String, String, String, String, Option<i64>, Option<String>);
    let rows: Vec<Row> = s
        .conn()
        .prepare(
            "SELECT id, space, name, status, last_sync, error FROM srv_basecamp
             WHERE (?1 IS NULL OR space = ?1) ORDER BY created_at",
        )?
        .query_map([space], |r| {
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
    let mut out = vec![];
    for (id, sp, name, status, last, error) in rows {
        if s.role(&sp, account)?.is_some() || db::is_admin(s, account)? {
            out.push(json!({"id": id, "space": sp, "name": name, "status": status, "last_sync": last, "error": error}));
        }
    }
    Ok(json!(out))
}

pub fn remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM srv_basecamp WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("no such Basecamp connection")?;
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins disconnect Basecamp"
    );
    s.conn()
        .execute("DELETE FROM srv_basecamp WHERE id = ?1", [id])?;
    crate::daily_reports::basecamp_removed(s, id)?;
    db::audit(s, actor, "basecamp_removed", id)?;
    Ok(())
}

pub(crate) struct Conn {
    space: String,
    cfg: Value,
    sec: Value,
    pub(crate) api: Option<String>,
    cursors: Value,
}

pub(crate) fn load(srv: &Shared, id: &str) -> Result<Conn> {
    srv.with_store(|s| {
        s.conn()
            .query_row(
                "SELECT space, config, secret, api, cursors FROM srv_basecamp WHERE id = ?1",
                [id],
                |r| {
                    Ok(Conn {
                        space: r.get(0)?,
                        cfg: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                        sec: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                        api: r.get(3)?,
                        cursors: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    })
                },
            )
            .optional()?
            .context("no such Basecamp connection")
    })
}

fn save_secret(srv: &Shared, id: &str, sec: &Value) -> Result<()> {
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_basecamp SET secret = ?2 WHERE id = ?1",
            params![id, sec.to_string()],
        )?;
        Ok(())
    })
}

/// Launchpad's token endpoint: a code, or a refresh.
pub(crate) async fn token(srv: &Shared, c: &Conn, grant: &[(&str, &str)]) -> Result<Value> {
    let lp = c.cfg["launchpad"].as_str().unwrap_or(LAUNCHPAD);
    let mut q = vec![
        (
            "client_id",
            c.cfg["client_id"].as_str().unwrap_or("").to_string(),
        ),
        (
            "client_secret",
            c.sec["client_secret"].as_str().unwrap_or("").to_string(),
        ),
        ("redirect_uri", redirect(srv)?),
    ];
    q.extend(grant.iter().map(|(k, v)| (*k, v.to_string())));
    let qs: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect();
    let r = http()?
        .post(format!("{lp}/authorization/token?{}", qs.join("&")))
        .send()
        .await?;
    ensure!(
        r.status().is_success(),
        "Basecamp's sign-in answered {}",
        r.status()
    );
    Ok(r.json().await?)
}

/// The address and a current token of a connection, to read with.
pub(crate) async fn door(srv: &Shared, id: &str) -> Result<(String, String)> {
    let mut c = load(srv, id)?;
    let api = c.api.clone().context("Basecamp needs signing in")?;
    Ok((api, access(srv, id, &mut c).await?))
}

/// A current access token, refreshed when it's near expiry.
async fn access(srv: &Shared, id: &str, c: &mut Conn) -> Result<String> {
    let exp = c.sec["expires_at"].as_i64().unwrap_or(i64::MAX);
    if exp < now_ms() + 60_000 {
        let rt = c.sec["refresh_token"]
            .as_str()
            .context("Basecamp needs signing in again")?
            .to_string();
        let v = token(srv, c, &[("type", "refresh"), ("refresh_token", &rt)]).await?;
        c.sec["access_token"] = v["access_token"].clone();
        if let Some(e) = v["expires_in"].as_i64() {
            c.sec["expires_at"] = json!(now_ms() + e * 1000);
        }
        save_secret(srv, id, &c.sec)?;
    }
    c.sec["access_token"]
        .as_str()
        .map(str::to_string)
        .context("Basecamp needs signing in")
}

#[derive(Deserialize)]
struct OAuthQ {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Whether the browser came back from the link we made last.
pub(crate) fn check_state(sec: &Value, state: &str) -> Result<()> {
    let expected = sec["state"].as_str().unwrap_or("");
    ensure!(
        !expected.is_empty()
            && bool::from(subtle::ConstantTimeEq::ct_eq(
                expected.as_bytes(),
                state.as_bytes()
            ))
            && sec["state_until"].as_i64().unwrap_or(0) > now_ms(),
        "that sign-in link expired; start again"
    );
    Ok(())
}

async fn finish(srv: &Shared, q: OAuthQ) -> Result<String> {
    if let Some(e) = q.error {
        bail!("{e}");
    }
    let state = q.state.context("no state")?;
    let code = q.code.context("no code")?;
    let id = state.split('.').next().unwrap_or("").to_string();
    // Someone's own sign-in, for their daily reports.
    if id.starts_with(crate::daily_reports::BASECAMP_STATE) {
        return crate::daily_reports::basecamp_signed_in(srv, &id, &state, &code).await;
    }
    let mut c = load(srv, &id)?;
    check_state(&c.sec, &state)?;
    let v = token(srv, &c, &[("type", "web_server"), ("code", &code)]).await?;
    let at = v["access_token"]
        .as_str()
        .context("no access token")?
        .to_string();
    // Which Basecamp account to read.
    let lp = c.cfg["launchpad"].as_str().unwrap_or(LAUNCHPAD);
    let who: Value = http()?
        .get(format!("{lp}/authorization.json"))
        .bearer_auth(&at)
        .send()
        .await?
        .json()
        .await?;
    let want = c.cfg["account"].as_str().map(str::to_string);
    let acct = who["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| matches!(a["product"].as_str(), Some("bc3" | "bc4")))
        .find(|a| {
            want.as_deref()
                .is_none_or(|w| a["id"].to_string().trim_matches('"') == w)
        })
        .context("no Basecamp account for this sign-in")?;
    let api = acct["href"]
        .as_str()
        .context("no API address")?
        .trim_end_matches('/')
        .to_string();
    ensure!(safe_base(&api), "Basecamp gave an odd API address");
    let name = acct["name"].as_str().unwrap_or("Basecamp").to_string();
    c.sec["access_token"] = json!(at);
    if let Some(rt) = v["refresh_token"].as_str() {
        c.sec["refresh_token"] = json!(rt);
    }
    if let Some(e) = v["expires_in"].as_i64() {
        c.sec["expires_at"] = json!(now_ms() + e * 1000);
    }
    srv.with_store(|s| {
        signin_code::wait(
            s,
            "srv_basecamp",
            &id,
            c.sec,
            json!({ "api": api }),
            &format!("{name} on Basecamp"),
        )
    })
}

fn card_for(kind: &str, r: &Value, open: bool) -> Card {
    let mut fields = vec![];
    let mut add = |l: &str, v: String| {
        if !v.is_empty() {
            fields.push(CardField {
                label: l.into(),
                value: clip(&v, 300),
            })
        }
    };
    if kind == "todo" {
        add("State", if open { "Open".into() } else { "Done".into() });
    }
    add("Project", r["bucket"]["name"].as_str().unwrap_or("").into());
    if kind == "todo" {
        add("List", r["parent"]["title"].as_str().unwrap_or("").into());
        let who: Vec<&str> = r["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["name"].as_str())
            .collect();
        add("Assigned to", who.join(", "));
        add("Due", r["due_on"].as_str().unwrap_or("").into());
    } else {
        add("Author", r["creator"]["name"].as_str().unwrap_or("").into());
    }
    add("Link", r["app_url"].as_str().unwrap_or("").into());
    let act = |id: &str, label: &str| CardAction {
        id: id.into(),
        label: label.into(),
        action: "basecamp_action".into(),
        params: json!({ "do": id }),
    };
    let mut actions = vec![act("comment", "Comment")];
    if kind == "todo" {
        actions.push(if open {
            act("complete", "Complete")
        } else {
            act("reopen", "Reopen")
        });
    }
    let title = if kind == "todo" {
        r["title"].as_str().or(r["content"].as_str())
    } else {
        r["title"].as_str().or(r["subject"].as_str())
    };
    Card {
        kind: format!("basecamp_{kind}"),
        title: clip(title.unwrap_or("Basecamp"), 200),
        fields,
        actions,
    }
}

fn set_card(cx: &mut Ctx, post: &str, mut card: Card) -> Result<()> {
    for a in &mut card.actions {
        a.params["post"] = json!(post);
    }
    cx.apply(blastfurnace_proto::Op::PostEdit {
        post: post.to_string(),
        title: None,
        body: None,
        card: Some(card),
    })
}

/// A post the Smelter imported for this recording before Basecamp was
/// connected: linked now, so it isn't posted twice.
fn adopted(cx: &mut Ctx, kind: &str, key: &str, space: &str) -> Result<Option<String>> {
    let what = if kind == "bc_comment" {
        "comment"
    } else {
        "item"
    };
    let Some((post, _)) = crate::smelter::adopt(cx.store, "basecamp", what, key, None, space)?
    else {
        return Ok(None);
    };
    cx.set_link(kind, key, &post, None)?;
    Ok(Some(post))
}

/// Turns recordings into posts and comments. Returns events applied.
fn apply_recordings(
    s: &mut Store,
    bot: &crate::db::Bot,
    id: &str,
    space: &str,
    kind: &str,
    items: &[Value],
) -> Result<usize> {
    let mut cx = Ctx {
        store: s,
        bot,
        hook: id,
        space,
        applied: vec![],
        woke: 0,
    };
    for r in items {
        let rid = r["id"].to_string();
        match kind {
            "Todo" => {
                let key = format!("todo:{rid}");
                let open = !r["completed"].as_bool().unwrap_or(false);
                let mut found = cx.link("bc_todo", &key)?;
                if found.is_none() {
                    found = adopted(&mut cx, "bc_todo", &key, space)?;
                }
                match found {
                    None => {
                        let card = card_for("todo", r, open);
                        let body = text_of(r["description"].as_str().unwrap_or(""));
                        let post = cx.create(
                            "bc_todo",
                            &key,
                            PostType::Request,
                            card.title.clone(),
                            body,
                            Some(&format!("{}:{rid}", r["bucket"]["id"])),
                            None,
                        )?;
                        set_card(&mut cx, &post, card)?;
                        if !open {
                            cx.state(&post, PostState::Resolved)?;
                        }
                    }
                    Some(post) => {
                        let was_open: Option<String> = cx
                            .store
                            .conn()
                            .query_row("SELECT state FROM posts WHERE id = ?1", [&post], |x| {
                                x.get(0)
                            })
                            .optional()?;
                        let was_open = was_open.as_deref() != Some("resolved");
                        set_card(&mut cx, &post, card_for("todo", r, open))?;
                        if was_open && !open {
                            let by = r["completion"]["creator"]["name"]
                                .as_str()
                                .unwrap_or("someone");
                            cx.note(&post, format!("Completed in Basecamp by {by}"))?;
                            cx.state(&post, PostState::Resolved)?;
                        } else if !was_open && open {
                            cx.note(&post, "Reopened in Basecamp".into())?;
                            cx.state(&post, PostState::Open)?;
                        }
                    }
                }
            }
            "Message" => {
                let key = format!("message:{rid}");
                if cx.link("bc_message", &key)?.is_none()
                    && adopted(&mut cx, "bc_message", &key, space)?.is_none()
                {
                    let card = card_for("message", r, true);
                    let post = cx.create(
                        "bc_message",
                        &key,
                        PostType::Discussion,
                        card.title.clone(),
                        text_of(r["content"].as_str().unwrap_or("")),
                        Some(&format!("{}:{rid}", r["bucket"]["id"])),
                        None,
                    )?;
                    set_card(&mut cx, &post, card)?;
                }
            }
            _ => {
                // A comment: on a to-do or message we follow, once.
                let key = format!("comment:{rid}");
                if cx.link("bc_comment", &key)?.is_some()
                    || adopted(&mut cx, "bc_comment", &key, space)?.is_some()
                {
                    continue;
                }
                let pid = r["parent"]["id"].to_string();
                let parent = match r["parent"]["type"].as_str() {
                    Some("Todo") => cx.link("bc_todo", &format!("todo:{pid}"))?,
                    Some("Message") => cx.link("bc_message", &format!("message:{pid}"))?,
                    _ => None,
                };
                let Some(post) = parent else { continue };
                let who = r["creator"]["name"].as_str().unwrap_or("Someone");
                let text = text_of(r["content"].as_str().unwrap_or(""));
                cx.apply(blastfurnace_proto::Op::CommentCreate {
                    comment: new_id("c"),
                    post: post.clone(),
                    parent: None,
                    body: clip(&format!("**{who}** on Basecamp:\n\n{text}"), 60_000),
                    comment_kind: blastfurnace_proto::CommentKind::System,
                    anchor: None,
                    card: None,
                })?;
                cx.set_link("bc_comment", &key, &post, None)?;
            }
        }
    }
    Ok(cx.applied.len())
}

/// Every to-do, message and comment Basecamp has, oldest first, for an
/// import (the Smelter): through a signed-in connection, or an access
/// token and the account's number. Answers (type, recording) and the
/// connection's space when there is one.
pub(crate) async fn history(
    srv: &Shared,
    conn: Option<&str>,
    token: Option<&str>,
    account: Option<&str>,
    base: Option<&str>,
) -> Result<(Option<String>, Vec<(&'static str, Value)>)> {
    let (space, api, token) = match conn {
        Some(id) => {
            let mut c = load(srv, id)?;
            let api = c.api.clone().context("Basecamp needs signing in")?;
            let t = access(srv, id, &mut c).await?;
            (Some(c.space), api, t)
        }
        None => {
            let t = token
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() < 4096)
                .context("invalid: Basecamp needs connection, or token and account")?;
            let acct = account
                .map(str::trim)
                .filter(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()))
                .context("invalid: account is the number in your Basecamp address")?;
            let api = match base {
                Some(b) if cfg!(debug_assertions) && b.starts_with("http://127.0.0.1:") => {
                    format!("{}/{acct}", b.trim_end_matches('/'))
                }
                Some(_) => bail!("invalid: base is only for tests"),
                None => format!("https://3.basecampapi.com/{acct}"),
            };
            (None, api, t.to_string())
        }
    };
    ensure!(safe_base(&api), "invalid: Basecamp's address");
    let h = http()?;
    let mut out = vec![];
    for kind in TYPES {
        for page in 1..=200 {
            let r = h
                .get(format!(
                    "{api}/projects/recordings.json?type={kind}&sort=created_at&direction=asc&page={page}"
                ))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| anyhow!("Basecamp didn't answer: {}", e.without_url()))?;
            ensure!(r.status().is_success(), "Basecamp answered {}", r.status());
            let more = r
                .headers()
                .get("link")
                .and_then(|l| l.to_str().ok())
                .is_some_and(|l| l.contains("rel=\"next\""));
            let items: Vec<Value> = r.json().await?;
            let empty = items.is_empty();
            out.extend(items.into_iter().map(|i| (kind, i)));
            if empty || !more {
                break;
            }
        }
    }
    Ok((space, out))
}

/// Reads what changed in Basecamp since last time.
pub async fn sync(srv: &Shared, id: &str) -> Result<usize> {
    let mut c = load(srv, id)?;
    let api = c.api.clone().context("Basecamp needs signing in")?;
    let token = access(srv, id, &mut c).await?;
    let h = http()?;
    let mut total = 0;
    let mut cursors = c.cursors.clone();
    for kind in TYPES {
        let r = h
            .get(format!(
                "{api}/projects/recordings.json?type={kind}&sort=updated_at&direction=desc"
            ))
            .bearer_auth(&token)
            .send()
            .await?;
        ensure!(r.status().is_success(), "Basecamp answered {}", r.status());
        let items: Vec<Value> = r.json().await?;
        let since = cursors[kind].as_str().unwrap_or("").to_string();
        let mut fresh: Vec<Value> = items
            .into_iter()
            .filter(|i| i["updated_at"].as_str().unwrap_or("") > since.as_str())
            .collect();
        fresh.reverse();
        if let Some(last) = fresh.last().and_then(|i| i["updated_at"].as_str()) {
            cursors[kind] = json!(last);
        }
        if fresh.is_empty() {
            continue;
        }
        let (srv2, id2, space) = (srv.clone(), id.to_string(), c.space.clone());
        total += blocking(move || {
            let bot = &srv2.bot;
            srv2.with_store(|s| apply_recordings(s, bot, &id2, &space, kind, &fresh))
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
    }
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_basecamp SET cursors = ?2, last_sync = ?3, error = NULL WHERE id = ?1",
            params![id, cursors.to_string(), now_ms()],
        )?;
        Ok(())
    })?;
    if total > 0 {
        srv.notify();
    }
    Ok(total)
}

/// Acts on the to-do or message behind a post.
pub async fn act(
    srv: &Shared,
    account: &str,
    post: &str,
    what: &str,
    body: Option<&str>,
) -> Result<Value> {
    let (p, a) = (post.to_string(), account.to_string());
    let (id, kind, key, at) = srv.with_store(|s| {
        let row: Option<(String, String, String, String)> = s
            .conn()
            .query_row(
                "SELECT l.hook, l.kind, l.key, coalesce(l.sha, '') FROM srv_forge_links l JOIN srv_basecamp b ON b.id = l.hook
                 WHERE l.post = ?1 AND l.kind IN ('bc_todo', 'bc_message')",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let row = row.context("that post didn't come from Basecamp")?;
        let space: String = s.conn().query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))?;
        ensure!(
            matches!(s.role(&space, &a)?.as_deref(), Some("owner" | "admin" | "member")),
            "forbidden: members of the space act on its Basecamp items"
        );
        Ok(row)
    })?;
    let (bucket, rid) = at
        .split_once(':')
        .context("no Basecamp project for that post")?;
    let mut c = load(srv, &id)?;
    let api = c.api.clone().context("Basecamp needs signing in")?;
    let token = access(srv, &id, &mut c).await?;
    let h = http()?;
    let name: String =
        srv.with_store(|s| Ok(s.account(account)?.map(|a| a.name).unwrap_or_default()))?;
    let resp = match (what, kind.as_str()) {
        ("complete", "bc_todo") => {
            h.post(format!(
                "{api}/buckets/{bucket}/todos/{rid}/completion.json"
            ))
            .bearer_auth(&token)
            .send()
            .await?
        }
        ("reopen", "bc_todo") => {
            h.delete(format!(
                "{api}/buckets/{bucket}/todos/{rid}/completion.json"
            ))
            .bearer_auth(&token)
            .send()
            .await?
        }
        ("comment", _) => {
            let text = body
                .filter(|b| !b.trim().is_empty())
                .context("invalid: comment needs body")?;
            let text = srv.with_store(|s| Ok(crate::guard::outbound(s, text)))?;
            let signed = format!("{text}\n\n— {name}, from Blastfurnace");
            h.post(format!(
                "{api}/buckets/{bucket}/recordings/{rid}/comments.json"
            ))
            .bearer_auth(&token)
            .json(&json!({"content": html_of(&signed)}))
            .send()
            .await?
        }
        _ => bail!("invalid: do is comment, or complete or reopen for a to-do"),
    };
    let status = resp.status();
    ensure!(status.is_success(), "Basecamp answered {status}");
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    let (p, w, n, k) = (post.to_string(), what.to_string(), name, key);
    let id2 = id.clone();
    let space: String = srv.with_store(|s| {
        Ok(s.conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [&p], |r| r.get(0))?)
    })?;
    blocking({
        let srv = srv.clone();
        move || {
            let bot = &srv.bot;
            srv.with_store(|s| {
                let mut cx = Ctx {
                    store: s,
                    bot,
                    hook: &id2,
                    space: &space,
                    applied: vec![],
                    woke: 0,
                };
                // Our own comment comes back in the next sync; don't post it twice.
                if let Some(cid) = out["id"].as_i64() {
                    cx.set_link("bc_comment", &format!("comment:{cid}"), &p, None)?;
                }
                match w.as_str() {
                    "complete" => {
                        cx.note(&p, format!("{n} completed it in Basecamp"))?;
                        cx.state(&p, PostState::Resolved)?;
                    }
                    "reopen" => {
                        cx.note(&p, format!("{n} reopened it in Basecamp"))?;
                        cx.state(&p, PostState::Open)?;
                    }
                    _ => {}
                }
                let _ = k;
                Ok(())
            })
        }
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    srv.notify();
    Ok(json!({"ok": true}))
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(25)).await;
        loop {
            let ids: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s
                        .conn()
                        .prepare("SELECT id FROM srv_basecamp WHERE status = 'connected'")?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for id in ids {
                if let Err(e) = sync(&srv, &id).await {
                    let msg = format!("{e:#}");
                    let _ = srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_basecamp SET error = ?2 WHERE id = ?1",
                            params![id, clip(&msg, 300)],
                        )?;
                        Ok(())
                    });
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
struct ActB {
    post: String,
    #[serde(rename = "do")]
    what: String,
    #[serde(default)]
    body: Option<String>,
}

fn page(msg: &str) -> Html<String> {
    let esc = msg
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Html(format!(
        "<!doctype html><meta charset=utf-8><title>Blastfurnace</title><body style=\"font: 16px system-ui; margin: 3em\"><p style=\"white-space: pre-line; max-width: 36em\">{esc}</p></body>"
    ))
}

async fn oauth_back(State(srv): State<Shared>, Query(q): Query<OAuthQ>) -> Html<String> {
    match finish(&srv, q).await {
        Ok(said) => page(&said),
        Err(e) => page(&format!("Sign-in didn't work: {e}")),
    }
}

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| add(&s2, s, &a.account, &b))).await?,
    ))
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

async fn sign_in_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<Code>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let code = body.and_then(|b| b.0.code);
    let (id2, finishing) = (id.clone(), code.is_some());
    let out = blocking(move || {
        s2.with_store(|s| {
            let space: String = s
                .conn()
                .query_row("SELECT space FROM srv_basecamp WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .context("no such Basecamp connection")?;
            ensure!(
                can_manage(s, &space, &a.account)?,
                "forbidden: space admins sign in to Basecamp"
            );
            let Some(code) = &code else {
                return Ok(json!({"sign_in": sign_in_link(&s2, s, &id, &a.account)?}));
            };
            let (sec, more) = signin_code::take(s, "srv_basecamp", &id, &a.account, code)?;
            s.conn().execute(
                "UPDATE srv_basecamp SET secret = ?2, api = ?3, status = 'connected', error = NULL WHERE id = ?1",
                params![id, sec.to_string(), more["api"].as_str()],
            )?;
            db::audit(s, &a.account, "basecamp_signed_in", &id)?;
            Ok(json!({"status": "connected"}))
        })
    })
    .await?;
    if finishing {
        let _ = sync(&srv, &id2).await;
    }
    Ok(Json(out))
}

async fn sync_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (s2, id2) = (srv.clone(), id.clone());
    blocking(move || {
        s2.with_store(|s| {
            let space: String = s
                .conn()
                .query_row(
                    "SELECT space FROM srv_basecamp WHERE id = ?1",
                    [&id2],
                    |r| r.get(0),
                )
                .optional()?
                .context("no such Basecamp connection")?;
            ensure!(
                s.role(&space, &a.account)?.is_some(),
                "forbidden: not in that space"
            );
            Ok(())
        })
    })
    .await?;
    let n = sync(&srv, &id).await?;
    Ok(Json(json!({"ok": true, "events": n})))
}

async fn act_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<ActB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        act(&srv, &a.account, &b.post, &b.what, b.body.as_deref()).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/basecamp", get(list_route).post(add_route))
        .route("/v1/basecamp/oauth", get(oauth_back))
        .route("/v1/basecamp/action", post(act_route))
        .route("/v1/basecamp/{id}", axum::routing::delete(remove_route))
        .route("/v1/basecamp/{id}/sign_in", post(sign_in_route))
        .route("/v1/basecamp/{id}/sync", post(sync_route))
}
