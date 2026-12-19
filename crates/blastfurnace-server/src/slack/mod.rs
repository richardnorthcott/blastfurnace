// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slack: a live bridge between Slack channels and spaces, so a team can
//! run Blastfurnace alongside Slack and move over.
//!
//! A server admin makes a Slack app in their workspace and connects it
//! with the bot token (`xoxb-…`) and the signing secret, and optionally an
//! app-level token (`xapp-…`) for Socket Mode, so a server without a public
//! address still hears from Slack. Tokens stay in the server's encrypted
//! database and are never answered.
//!
//! A space admin links channels to a space (several channels may feed one
//! space). Then:
//!
//! - a top-level message becomes a Discussion post, a thread reply a
//!   comment on it; both carry a `slack_message` card (Source, Channel,
//!   From, Link) and are signed by @furnace. Edits in Slack edit them;
//!   deletes mark them deleted in Slack; common reactions are mirrored;
//!   files arrive as links. The text goes through the secret firewall.
//! - a post or comment written in the space goes to the channel (a post to
//!   the space's first outbound channel, a comment to its post's thread),
//!   sent by the app under the writer's name; edits and deletes follow.
//!   Our own messages coming back from Slack are recognised and dropped.
//!
//! Every Events API request is checked against the signing secret (v0
//! HMAC-SHA256 over `v0:timestamp:body`, within five minutes); Socket Mode
//! needs no signature, as the socket itself is signed in. Slack people are
//! external identities: a name and avatar, linked to a Blastfurnace account
//! when the person sends the app a one-time code (`slack_link_me`) or a
//! server admin confirms the match (`slack_people`, `slack_confirm`).

pub mod text;
pub mod ws;

use crate::forge::{clip, Ctx};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::firewall::{self, Mode};
use blastfurnace_proto::{new_id, now_ms, Card, CardField, CommentKind, Op, PostType};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_slack(
    id TEXT PRIMARY KEY,
    team TEXT NOT NULL,
    team_name TEXT NOT NULL,
    team_url TEXT NOT NULL DEFAULT '',
    api TEXT NOT NULL,
    bot_user TEXT NOT NULL,
    bot_id TEXT NOT NULL DEFAULT '',
    secret TEXT NOT NULL,
    config TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL,
    socket TEXT,
    last_event INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_slack_links(
    id TEXT PRIMARY KEY,
    conn TEXT NOT NULL,
    space TEXT NOT NULL,
    channel TEXT NOT NULL,
    channel_name TEXT NOT NULL,
    outbound INTEGER NOT NULL DEFAULT 1,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(conn, channel)
);
CREATE INDEX IF NOT EXISTS srv_slack_links_space ON srv_slack_links(space);
CREATE TABLE IF NOT EXISTS srv_slack_users(
    conn TEXT NOT NULL,
    user TEXT NOT NULL,
    name TEXT NOT NULL,
    avatar TEXT,
    email TEXT,
    account TEXT,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY(conn, user)
);
CREATE TABLE IF NOT EXISTS srv_slack_codes(
    hash TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_slack_seen(
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_slack_reactions(
    target TEXT NOT NULL,
    emoji TEXT NOT NULL,
    user TEXT NOT NULL,
    PRIMARY KEY(target, emoji, user)
);
"#;

pub(crate) const API: &str = "https://slack.com/api";
const AGENT: &str = "Blastfurnace (https://github.com/richardnorthcott/blastfurnace)";
/// Seconds a signed request may be away from our clock.
pub const WINDOW: i64 = 300;
/// Slack advises keeping a message to about 4,000 characters.
const MAX_TEXT: usize = 3_900;
/// Messages read by one backfill, at most.
const MAX_BACKFILL: usize = 1_000;
/// Threads whose replies one backfill reads, at most.
const MAX_THREADS: usize = 50;
const DELETED: &str = "_Deleted in Slack._";

// MARK: signatures

/// Checks a request from Slack: `X-Slack-Signature` is `v0=` and the hex
/// HMAC-SHA256 of `v0:{timestamp}:{body}` keyed with the signing secret,
/// and `X-Slack-Request-Timestamp` is within five minutes of `now` (seconds).
pub fn verify(secret: &str, ts: &str, sig: &str, body: &[u8], now: i64) -> Result<()> {
    let t: i64 = ts
        .trim()
        .parse()
        .map_err(|_| anyhow!("forbidden: no Slack timestamp"))?;
    ensure!(
        (now - t).abs() <= WINDOW,
        "forbidden: the Slack request is too old (or our clock is wrong)"
    );
    let hexsig = sig
        .trim()
        .strip_prefix("v0=")
        .context("forbidden: unsigned Slack request")?;
    let want = hex::decode(hexsig).map_err(|_| anyhow!("forbidden: bad Slack signature"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(b"v0:");
    mac.update(ts.trim().as_bytes());
    mac.update(b":");
    mac.update(body);
    mac.verify_slice(&want)
        .map_err(|_| anyhow!("forbidden: the Slack signature does not match"))
}

/// The signature Slack would send (for tests and tools).
pub fn sign(secret: &str, ts: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("v0:{ts}:").as_bytes());
    mac.update(body);
    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
}

// MARK: the Web API

fn http() -> &'static reqwest::Client {
    static H: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(AGENT)
            .build()
            .expect("http client")
    });
    &H
}

pub(crate) fn safe_base(u: &str) -> bool {
    cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:")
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

/// A Slack Web API client (also used by Weld's gateway).
pub(crate) struct Api {
    base: String,
    token: String,
}

impl Api {
    pub(crate) fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
        }
    }

    /// Calls a Web API method with form arguments. A 429 (or `ratelimited`)
    /// waits as long as Retry-After says and tries again, up to three
    /// times; errors never carry the token.
    pub(crate) async fn call(&self, method: &str, args: &[(&str, &str)]) -> Result<Value> {
        let body: Vec<String> = args
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect();
        for attempt in 0..4 {
            let mut req = http().post(format!("{}/{method}", self.base));
            // oauth.v2.access is called with the app's client id and
            // secret in the form instead of a token.
            if !self.token.is_empty() {
                req = req.bearer_auth(&self.token);
            }
            let r = req
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body.join("&"))
                .send()
                .await
                .map_err(|e| anyhow!("Slack didn't answer: {}", e.without_url()))?;
            let status = r.status();
            let wait = r
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if status.as_u16() == 429 || v["error"] == "ratelimited" {
                let wait = wait.unwrap_or(30);
                ensure!(
                    attempt < 3 && wait <= 60,
                    "Slack is limiting {method}; try again in {wait}s"
                );
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            if v["ok"] == true {
                return Ok(v);
            }
            let e = v["error"].as_str().unwrap_or("");
            match e {
                "" => bail!("Slack answered {status} to {method}"),
                "invalid_auth" | "not_authed" | "token_revoked" | "token_expired"
                | "account_inactive" => {
                    bail!("Slack refused the token ({e}); check it, or install the app again")
                }
                "missing_scope" => bail!(
                    "the Slack app is missing the scope {method} needs ({}); add it and reinstall",
                    v["needed"].as_str().unwrap_or("see docs/RUNNING.md")
                ),
                _ => bail!("Slack answered {e} to {method}"),
            }
        }
        bail!("Slack is limiting {method}")
    }
}

// MARK: connections

#[derive(Clone)]
struct Conn {
    id: String,
    team: String,
    team_url: String,
    api: String,
    bot_user: String,
    bot_id: String,
    bot_token: String,
    signing_secret: String,
    app_token: Option<String>,
    config: Value,
}

impl Conn {
    fn bot(&self) -> Api {
        Api {
            base: self.api.clone(),
            token: self.bot_token.clone(),
        }
    }

    /// A message the app itself sent.
    fn mine(&self, m: &Value) -> bool {
        (!self.bot_id.is_empty() && m["bot_id"].as_str() == Some(&self.bot_id))
            || m["user"].as_str() == Some(&self.bot_user)
    }
}

fn conn_of(r: &rusqlite::Row) -> rusqlite::Result<Conn> {
    let sec: Value = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
    Ok(Conn {
        id: r.get(0)?,
        team: r.get(1)?,
        team_url: r.get(2)?,
        api: r.get(3)?,
        bot_user: r.get(4)?,
        bot_id: r.get(5)?,
        bot_token: sec["bot_token"].as_str().unwrap_or("").into(),
        signing_secret: sec["signing_secret"].as_str().unwrap_or("").into(),
        app_token: sec["app_token"].as_str().map(str::to_string),
        config: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
    })
}

const CONN_COLS: &str = "id, team, team_url, api, bot_user, bot_id, secret, config";

fn load(s: &Store, id: &str) -> Result<Conn> {
    s.conn()
        .query_row(
            &format!("SELECT {CONN_COLS} FROM srv_slack WHERE id = ?1"),
            [id],
            conn_of,
        )
        .optional()?
        .context("no such Slack connection")
}

fn all(s: &Store) -> Result<Vec<Conn>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {CONN_COLS} FROM srv_slack ORDER BY created_at"
    ))?;
    let v = q.query_map([], conn_of)?.collect::<Result<_, _>>()?;
    Ok(v)
}

/// The connection asked for, or the only one.
fn pick(s: &Store, id: Option<&str>) -> Result<Conn> {
    if let Some(id) = id.filter(|i| !i.is_empty()) {
        return load(s, id);
    }
    let mut v = all(s)?;
    ensure!(
        !v.is_empty(),
        "not found: Slack isn't connected; a server admin runs slack_connect"
    );
    ensure!(
        v.len() == 1,
        "invalid: several Slack workspaces are connected; say which (connection)"
    );
    Ok(v.remove(0))
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

fn events_url(srv: &crate::Server) -> String {
    let base = srv.config.public_url.trim_end_matches('/');
    if base.is_empty() {
        String::new()
    } else {
        format!("{base}/v1/slack/events")
    }
}

#[derive(Debug, Deserialize)]
pub struct ConnectReq {
    pub bot_token: String,
    #[serde(default)]
    pub signing_secret: Option<String>,
    /// For Socket Mode.
    #[serde(default)]
    pub app_token: Option<String>,
    /// For tests: another Web API address (http://127.0.0.1 in debug builds).
    #[serde(default)]
    pub api: Option<String>,
}

fn token_ok(t: &str, prefix: &str) -> bool {
    t.starts_with(prefix) && t.len() < 512 && t.bytes().all(|b| b.is_ascii_graphic())
}

pub async fn connect(srv: &Shared, actor: &str, req: &ConnectReq) -> Result<Value> {
    let a = actor.to_string();
    srv.with_store(|s| {
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: server admins connect Slack"
        );
        Ok(())
    })?;
    let bot = req.bot_token.trim();
    ensure!(
        token_ok(bot, "xoxb-"),
        "invalid: bot_token is the app's Bot User OAuth Token (xoxb-…)"
    );
    let app = req
        .app_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if let Some(t) = app {
        ensure!(
            token_ok(t, "xapp-"),
            "invalid: app_token is an app-level token (xapp-…) with connections:write"
        );
    }
    let signing = req
        .signing_secret
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if let Some(sec) = signing {
        ensure!(
            sec.len() >= 16 && sec.len() < 256 && sec.bytes().all(|b| b.is_ascii_alphanumeric()),
            "invalid: signing_secret is the Signing Secret from the app's Basic Information page"
        );
    }
    ensure!(
        signing.is_some() || app.is_some(),
        "invalid: Slack needs the signing_secret (Events API), or an app_token for Socket Mode"
    );
    let base = match &req.api {
        Some(b) => {
            ensure!(safe_base(b), "invalid: api is only for tests");
            b.trim_end_matches('/').to_string()
        }
        None => API.to_string(),
    };
    let me = Api {
        base: base.clone(),
        token: bot.to_string(),
    }
    .call("auth.test", &[])
    .await?;
    let team = me["team_id"]
        .as_str()
        .context("Slack didn't say which workspace")?;
    let team_name = me["team"].as_str().unwrap_or("Slack");
    let team_url = me["url"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .unwrap_or("");
    let bot_user = me["user_id"]
        .as_str()
        .context("Slack didn't say who the app is")?;
    let bot_id = me["bot_id"].as_str().unwrap_or("");
    let mut sec = json!({"bot_token": bot});
    if let Some(s) = signing {
        sec["signing_secret"] = json!(s);
    }
    if let Some(t) = app {
        sec["app_token"] = json!(t);
    }
    let socket = app.is_some();
    let id = srv.with_store(|s| {
        let old: Option<String> = s
            .conn()
            .query_row("SELECT id FROM srv_slack WHERE team = ?1", [team], |r| {
                r.get(0)
            })
            .optional()?;
        let id = match old {
            Some(id) => {
                s.conn().execute(
                    "UPDATE srv_slack SET team_name = ?2, team_url = ?3, api = ?4, bot_user = ?5, bot_id = ?6, secret = ?7, status = 'connected', error = NULL WHERE id = ?1",
                    params![id, team_name, team_url, base, bot_user, bot_id, sec.to_string()],
                )?;
                id
            }
            None => {
                let id = new_id("sl");
                s.conn().execute(
                    "INSERT INTO srv_slack(id, team, team_name, team_url, api, bot_user, bot_id, secret, config, status, created_by, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '{}', 'connected', ?9, ?10)",
                    params![id, team, clip(team_name, 120), team_url, base, bot_user, bot_id, sec.to_string(), a, now_ms()],
                )?;
                id
            }
        };
        db::audit(s, &a, "slack_connected", &format!("{id} {team}"))?;
        Ok(id)
    })?;
    if socket {
        start_socket(srv, &id);
    }
    Ok(json!({
        "id": id,
        "team": team,
        "team_name": team_name,
        "bot_user": bot_user,
        "status": "connected",
        "socket_mode": socket,
        "events_url": events_url(srv),
    }))
}

pub fn status(srv: &crate::Server, s: &Store, account: &str) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    type Row = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        String,
    );
    let rows: Vec<Row> = s
        .conn()
        .prepare(
            "SELECT id, team, team_name, bot_user, status, socket, last_event, error, secret FROM srv_slack ORDER BY created_at",
        )?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, team, name, bot, st, socket, last, error, sec) in rows {
        let links: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_slack_links WHERE conn = ?1",
            [&id],
            |r| r.get(0),
        )?;
        let sec: Value = serde_json::from_str(&sec).unwrap_or_default();
        let mut v = json!({
            "id": id, "team": team, "team_name": name, "bot_user": bot, "status": st,
            "socket_mode": sec["app_token"].is_string(), "socket": socket,
            "last_event": last, "links": links,
        });
        if admin {
            v["error"] = json!(error);
            v["events_url"] = json!(events_url(srv));
        }
        out.push(v);
    }
    Ok(json!({"connected": !out.is_empty(), "connections": out}))
}

pub fn disconnect(s: &Store, actor: &str, id: Option<&str>) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins disconnect Slack"
    );
    let c = pick(s, id)?;
    s.conn()
        .execute("DELETE FROM srv_slack_links WHERE conn = ?1", [&c.id])?;
    s.conn()
        .execute("DELETE FROM srv_slack_users WHERE conn = ?1", [&c.id])?;
    s.conn()
        .execute("DELETE FROM srv_slack WHERE id = ?1", [&c.id])?;
    db::audit(s, actor, "slack_disconnected", &c.id)?;
    Ok(json!({"ok": true, "id": c.id}))
}

// MARK: channel links

#[derive(Clone, Debug)]
struct Link {
    id: String,
    conn: String,
    space: String,
    channel: String,
    channel_name: String,
}

fn link_of(s: &Store, conn: &str, channel: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            "SELECT id, conn, space, channel, channel_name FROM srv_slack_links WHERE conn = ?1 AND channel = ?2",
            params![conn, channel],
            |r| {
                Ok(Link {
                    id: r.get(0)?,
                    conn: r.get(1)?,
                    space: r.get(2)?,
                    channel: r.get(3)?,
                    channel_name: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn link_by_id(s: &Store, id: &str) -> Result<Link> {
    s.conn()
        .query_row(
            "SELECT id, conn, space, channel, channel_name FROM srv_slack_links WHERE id = ?1",
            [id],
            |r| {
                Ok(Link {
                    id: r.get(0)?,
                    conn: r.get(1)?,
                    space: r.get(2)?,
                    channel: r.get(3)?,
                    channel_name: r.get(4)?,
                })
            },
        )
        .optional()?
        .context("no such Slack link")
}

#[derive(Debug, Deserialize)]
pub struct LinkReq {
    pub space: String,
    /// A channel id (`C…`) or name (`#general`).
    pub channel: String,
    #[serde(default)]
    pub connection: Option<String>,
    /// Whether posts written in the space go to this channel (default true).
    #[serde(default)]
    pub outbound: Option<bool>,
}

fn looks_like_id(c: &str) -> bool {
    c.len() >= 9
        && (c.starts_with('C') || c.starts_with('G'))
        && c.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

pub async fn link(srv: &Shared, actor: &str, req: &LinkReq) -> Result<Value> {
    let (sp, a, cid) = (req.space.clone(), actor.to_string(), req.connection.clone());
    let c = srv.with_store(|s| {
        ensure!(
            can_manage(s, &sp, &a)?,
            "forbidden: space admins link Slack channels"
        );
        ensure!(
            s.role(&sp, &srv.bot.account)?.is_some(),
            "add @furnace to the space as an agent first; it signs Slack's posts"
        );
        pick(s, cid.as_deref())
    })?;
    let api = c.bot();
    let want = req.channel.trim().trim_start_matches('#');
    ensure!(!want.is_empty(), "invalid: say which channel");
    let info = if looks_like_id(want) {
        api.call("conversations.info", &[("channel", want)]).await?["channel"].clone()
    } else {
        let mut cursor = String::new();
        let mut found = Value::Null;
        for _ in 0..20 {
            let v = api
                .call(
                    "conversations.list",
                    &[
                        ("types", "public_channel,private_channel"),
                        ("exclude_archived", "true"),
                        ("limit", "200"),
                        ("cursor", &cursor),
                    ],
                )
                .await?;
            if let Some(ch) = v["channels"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|ch| ch["name"].as_str() == Some(want))
            {
                found = ch.clone();
                break;
            }
            cursor = v["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or("")
                .to_string();
            if cursor.is_empty() {
                break;
            }
        }
        ensure!(
            found.is_object(),
            "not found: no channel #{want} that the app can see (for a private channel, /invite the app first)"
        );
        found
    };
    let channel = info["id"]
        .as_str()
        .context("Slack gave no channel id")?
        .to_string();
    let name = info["name"].as_str().unwrap_or(&channel).to_string();
    let mut note = None;
    if info["is_member"] != true {
        if info["is_private"] == true {
            note = Some(format!("invite the app to #{name} in Slack (/invite)"));
        } else if api
            .call("conversations.join", &[("channel", &channel)])
            .await
            .is_err()
        {
            note = Some(format!(
                "the app couldn't join #{name}; invite it in Slack (/invite), or add the channels:join scope"
            ));
        }
    }
    let outbound = req.outbound.unwrap_or(true);
    let (sp, a, ch, nm, cid) = (
        req.space.clone(),
        actor.to_string(),
        channel.clone(),
        name.clone(),
        c.id.clone(),
    );
    let id = srv.with_store(|s| {
        if let Some(old) = link_of(s, &cid, &ch)? {
            ensure!(
                old.space == sp,
                "invalid: #{nm} is already linked to another space; unlink it there first"
            );
            s.conn().execute(
                "UPDATE srv_slack_links SET outbound = ?2, channel_name = ?3 WHERE id = ?1",
                params![old.id, outbound, nm],
            )?;
            return Ok(old.id);
        }
        let id = new_id("sll");
        s.conn().execute(
            "INSERT INTO srv_slack_links(id, conn, space, channel, channel_name, outbound, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, cid, sp, ch, clip(&nm, 80), outbound, a, now_ms()],
        )?;
        db::audit(s, &a, "slack_linked", &format!("{id} {sp} {ch}"))?;
        Ok(id)
    })?;
    let mut out = json!({
        "id": id, "connection": c.id, "space": req.space, "channel": channel,
        "channel_name": name, "outbound": outbound,
    });
    if let Some(n) = note {
        out["note"] = json!(n);
    }
    Ok(out)
}

pub fn links(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT l.id, l.conn, l.space, l.channel, l.channel_name, l.outbound, l.created_at, c.team_name
             FROM srv_slack_links l JOIN srv_slack c ON c.id = l.conn
             WHERE (?1 IS NULL OR l.space = ?1) ORDER BY l.created_at",
        )?
        .query_map([space], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "connection": r.get::<_, String>(1)?,
                "space": r.get::<_, String>(2)?, "channel": r.get::<_, String>(3)?,
                "channel_name": r.get::<_, String>(4)?, "outbound": r.get::<_, bool>(5)?,
                "created_at": r.get::<_, i64>(6)?, "team_name": r.get::<_, String>(7)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for v in rows {
        if admin
            || s.role(v["space"].as_str().unwrap_or(""), account)?
                .is_some()
        {
            out.push(v);
        }
    }
    Ok(json!(out))
}

pub fn unlink(s: &Store, actor: &str, id: &str) -> Result<()> {
    let l = link_by_id(s, id)?;
    ensure!(
        can_manage(s, &l.space, actor)?,
        "forbidden: space admins unlink Slack channels"
    );
    s.conn()
        .execute("DELETE FROM srv_slack_links WHERE id = ?1", [id])?;
    db::audit(s, actor, "slack_unlinked", id)?;
    Ok(())
}

// MARK: people

fn code_hash(code: &str) -> String {
    let norm: String = code
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    hex::encode(Sha256::digest(norm.as_bytes()))
}

/// A one-time code that links the caller's Slack identity when they send
/// it to the app in a direct message. With `unlink`, forgets the link.
pub fn link_me(s: &Store, account: &str, unlink: bool) -> Result<Value> {
    if unlink {
        let n = s.conn().execute(
            "UPDATE srv_slack_users SET account = NULL WHERE account = ?1",
            [account],
        )?;
        return Ok(json!({"ok": true, "unlinked": n}));
    }
    ensure!(
        s.conn()
            .query_row("SELECT count(*) FROM srv_slack", [], |r| r.get::<_, i64>(0))?
            > 0,
        "not found: Slack isn't connected"
    );
    use rand::RngCore;
    const ALPHA: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let raw: String = b
        .iter()
        .map(|x| ALPHA[*x as usize % ALPHA.len()] as char)
        .collect();
    let code = format!("BF-{}-{}", &raw[..4], &raw[4..]);
    let until = now_ms() + 15 * 60_000;
    s.conn().execute(
        "DELETE FROM srv_slack_codes WHERE until < ?1 OR account = ?2",
        params![now_ms(), account],
    )?;
    s.conn().execute(
        "INSERT INTO srv_slack_codes(hash, account, until) VALUES (?1, ?2, ?3)",
        params![code_hash(&code), account, until],
    )?;
    Ok(json!({
        "code": code,
        "expires_at": until,
        "how": "Send this code to the Blastfurnace app in Slack as a direct message within 15 minutes.",
    }))
}

fn redeem(s: &Store, conn: &str, user: &str, code: &str) -> Result<Option<String>> {
    let h = code_hash(code);
    let account: Option<String> = s
        .conn()
        .query_row(
            "SELECT account FROM srv_slack_codes WHERE hash = ?1 AND until > ?2",
            params![h, now_ms()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(account) = account else {
        return Ok(None);
    };
    s.conn()
        .execute("DELETE FROM srv_slack_codes WHERE hash = ?1", [&h])?;
    s.conn().execute(
        "INSERT INTO srv_slack_users(conn, user, name, account, fetched_at) VALUES (?1, ?2, ?2, ?3, 0)
         ON CONFLICT(conn, user) DO UPDATE SET account = excluded.account",
        params![conn, user, account],
    )?;
    db::audit(
        s,
        &account,
        "slack_identity_linked",
        &format!("{conn} {user}"),
    )?;
    Ok(Some(
        s.account(&account)?.map(|a| a.handle).unwrap_or(account),
    ))
}

/// Slack people seen, with what they're linked to (server admins: emails
/// are personal).
pub fn people(s: &Store, actor: &str, conn: Option<&str>) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins see Slack people"
    );
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT u.conn, u.user, u.name, u.avatar, u.email, u.account, a.handle
             FROM srv_slack_users u LEFT JOIN accounts a ON a.id = u.account
             WHERE (?1 IS NULL OR u.conn = ?1) ORDER BY u.name",
        )?
        .query_map([conn], |r| {
            Ok(json!({
                "connection": r.get::<_, String>(0)?, "user": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?, "avatar": r.get::<_, Option<String>>(3)?,
                "email": r.get::<_, Option<String>>(4)?, "account": r.get::<_, Option<String>>(5)?,
                "handle": r.get::<_, Option<String>>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
}

/// A server admin links a Slack person to an account (say, after checking
/// their email matches), or unlinks them (no account).
pub fn confirm(
    s: &Store,
    actor: &str,
    conn: Option<&str>,
    user: &str,
    account: Option<&str>,
) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins link Slack people"
    );
    let c = pick(s, conn)?;
    let acct = match account.map(str::trim).filter(|a| !a.is_empty()) {
        None => None,
        Some(a) => Some(
            s.account(a)?
                .or(s.account_by_handle(a)?)
                .with_context(|| format!("not found: no account {a}"))?
                .id,
        ),
    };
    let n = s.conn().execute(
        "UPDATE srv_slack_users SET account = ?3 WHERE conn = ?1 AND user = ?2",
        params![c.id, user, acct],
    )?;
    ensure!(n == 1, "not found: no Slack person {user} seen yet");
    db::audit(
        s,
        actor,
        "slack_identity_confirmed",
        &format!("{} {user} {}", c.id, acct.as_deref().unwrap_or("-")),
    )?;
    Ok(json!({"ok": true, "user": user, "account": acct}))
}

/// A Slack user's name and linked handle, from the cache or users.info.
async fn person(srv: &Shared, c: &Conn, user: &str) -> (String, Option<String>) {
    let (cid, u) = (c.id.clone(), user.to_string());
    let cached: Option<(String, Option<String>, i64)> = srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT u.name, a.handle, u.fetched_at FROM srv_slack_users u LEFT JOIN accounts a ON a.id = u.account
                     WHERE u.conn = ?1 AND u.user = ?2",
                    params![cid, u],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
        .ok()
        .flatten();
    if let Some((name, handle, at)) = &cached {
        if now_ms() - at < 24 * 3_600_000 {
            return (name.clone(), handle.clone());
        }
    }
    match c.bot().call("users.info", &[("user", user)]).await {
        Ok(v) => {
            let p = &v["user"]["profile"];
            let name = [
                p["display_name"].as_str(),
                p["real_name"].as_str(),
                v["user"]["real_name"].as_str(),
                v["user"]["name"].as_str(),
            ]
            .into_iter()
            .flatten()
            .find(|n| !n.trim().is_empty())
            .unwrap_or(user)
            .trim()
            .to_string();
            let name = clip(&name, 80);
            let avatar = p["image_72"]
                .as_str()
                .filter(|a| a.starts_with("https://"))
                .map(str::to_string);
            let email = p["email"].as_str().map(str::to_string);
            let (cid, u, n2) = (c.id.clone(), user.to_string(), name.clone());
            let _ = srv.with_store(|s| {
                s.conn().execute(
                    "INSERT INTO srv_slack_users(conn, user, name, avatar, email, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(conn, user) DO UPDATE SET name = excluded.name, avatar = excluded.avatar,
                       email = excluded.email, fetched_at = excluded.fetched_at",
                    params![cid, u, n2, avatar, email, now_ms()],
                )?;
                Ok(())
            });
            (name, cached.and_then(|c| c.1))
        }
        Err(_) => cached
            .map(|c| (c.0, c.1))
            .unwrap_or_else(|| (user.to_string(), None)),
    }
}

// MARK: inbound

/// A Slack message as we file it.
#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    pub channel: String,
    pub channel_name: String,
    pub ts: String,
    pub from: String,
    pub handle: Option<String>,
    pub text: String,
    pub link: String,
}

/// The source badge on a post or comment that came from Slack.
pub fn card_of(m: &Msg) -> Card {
    let mut fields = vec![
        CardField {
            label: "Source".into(),
            value: "Slack".into(),
        },
        CardField {
            label: "Channel".into(),
            value: clip(&format!("#{}", m.channel_name), 120),
        },
        CardField {
            label: "From".into(),
            value: clip(
                &match &m.handle {
                    Some(h) => format!("{} (@{h})", m.from),
                    None => m.from.clone(),
                },
                200,
            ),
        },
    ];
    if !m.link.is_empty() {
        fields.push(CardField {
            label: "Link".into(),
            value: clip(&m.link, 500),
        });
    }
    Card {
        kind: "slack_message".into(),
        title: clip(&format!("{} in #{}", m.from, m.channel_name), 200),
        fields,
        actions: vec![],
    }
}

/// A message already filed: (kind, post, comment). Messages the Smelter
/// imported from an export count too, so a reply in an old thread lands on
/// the imported post.
fn find(s: &Store, conn: &str, key: &str) -> Result<Option<(String, String, Option<String>)>> {
    let found = s
        .conn()
        .query_row(
            "SELECT l.kind, l.post, l.sha FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
             WHERE l.hook = ?1 AND l.key = ?2 AND l.kind IN ('slack_post', 'slack_post_out', 'slack_comment', 'slack_comment_out')",
            params![conn, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if found.is_some() {
        return Ok(found);
    }
    Ok(
        crate::smelter::imported_slack(s, key)?.map(|(post, comment)| {
            let kind = if comment.is_some() {
                "slack_comment"
            } else {
                "slack_post"
            };
            (kind.to_string(), post, comment)
        }),
    )
}

fn ctx<'a>(s: &'a mut Store, bot: &'a db::Bot, conn: &'a str, space: &'a str) -> Ctx<'a> {
    Ctx {
        store: s,
        bot,
        hook: conn,
        space,
        applied: vec![],
        woke: 0,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Made {
    Nothing,
    Post,
    Comment,
}

/// Files a message: a post, or a comment on `root`'s post.
pub(crate) fn apply_message(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    m: &Msg,
    root: Option<&str>,
) -> Result<Made> {
    let key = format!("{}:{}", m.channel, m.ts);
    if find(s, conn, &key)?.is_some() {
        return Ok(Made::Nothing);
    }
    let card = card_of(m);
    let text = if m.text.trim().is_empty() {
        "(no text)".to_string()
    } else {
        clip(&m.text, 60_000)
    };
    let mut cx = ctx(s, bot, conn, space);
    match root {
        None => {
            let mut title = text::title_of(&m.text);
            if title.is_empty() {
                title = format!("{} in #{}", m.from, m.channel_name);
            }
            cx.create(
                "slack_post",
                &key,
                PostType::Discussion,
                title,
                text,
                None,
                Some(card),
            )?;
            Ok(Made::Post)
        }
        Some(post) => {
            let cid = new_id("c");
            cx.apply(Op::CommentCreate {
                comment: cid.clone(),
                post: post.to_string(),
                parent: None,
                body: text,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: Some(card),
            })?;
            cx.set_link("slack_comment", &key, post, Some(&cid))?;
            Ok(Made::Comment)
        }
    }
}

/// An edit in Slack: the post or comment it became follows.
pub(crate) fn apply_edit(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    m: &Msg,
) -> Result<bool> {
    let key = format!("{}:{}", m.channel, m.ts);
    let Some((kind, post, comment)) = find(s, conn, &key)? else {
        return Ok(false);
    };
    let text = if m.text.trim().is_empty() {
        "(no text)".to_string()
    } else {
        clip(&m.text, 60_000)
    };
    let mut cx = ctx(s, bot, conn, space);
    match (kind.as_str(), comment) {
        ("slack_post", _) => {
            let title = text::title_of(&m.text);
            cx.apply(Op::PostEdit {
                post,
                title: (!title.is_empty()).then(|| clip(&title, 290)),
                body: Some(text),
                card: None,
            })?;
        }
        ("slack_comment", Some(c)) => cx.apply(Op::CommentEdit {
            comment: c,
            body: text,
        })?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// A delete in Slack: the post or comment is marked deleted in Slack.
pub(crate) fn apply_delete(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    key: &str,
) -> Result<bool> {
    let Some((kind, post, comment)) = find(s, conn, key)? else {
        return Ok(false);
    };
    let old: Option<String> = s
        .conn()
        .query_row("SELECT card FROM posts WHERE id = ?1", [&post], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let mut cx = ctx(s, bot, conn, space);
    match (kind.as_str(), comment) {
        ("slack_post", _) => {
            let card = old
                .and_then(|o| serde_json::from_str::<Card>(&o).ok())
                .map(|mut c| {
                    c.fields.retain(|f| f.label != "State");
                    c.fields.insert(
                        0,
                        CardField {
                            label: "State".into(),
                            value: "Deleted in Slack".into(),
                        },
                    );
                    c
                });
            cx.apply(Op::PostEdit {
                post,
                title: None,
                body: Some(DELETED.into()),
                card,
            })?;
        }
        ("slack_comment", Some(c)) => cx.apply(Op::CommentEdit {
            comment: c,
            body: DELETED.into(),
        })?,
        ("slack_post_out", _) => cx.note(&post, "Its copy in Slack was deleted.".into())?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// A reaction in Slack, mirrored by @furnace while anyone in Slack has it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_reaction(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    key: &str,
    user: &str,
    emoji: &str,
    on: bool,
) -> Result<bool> {
    let Some((_, post, comment)) = find(s, conn, key)? else {
        return Ok(false);
    };
    let target = comment.unwrap_or(post);
    let changed = if on {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_slack_reactions(target, emoji, user) VALUES (?1, ?2, ?3)",
            params![target, emoji, user],
        )?
    } else {
        s.conn().execute(
            "DELETE FROM srv_slack_reactions WHERE target = ?1 AND emoji = ?2 AND user = ?3",
            params![target, emoji, user],
        )?
    };
    let left: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_slack_reactions WHERE target = ?1 AND emoji = ?2",
        params![target, emoji],
        |r| r.get(0),
    )?;
    if changed == 1 && ((on && left == 1) || (!on && left == 0)) {
        ctx(s, bot, conn, space).apply(Op::React {
            target,
            emoji: emoji.to_string(),
            on,
        })?;
        return Ok(true);
    }
    Ok(false)
}

/// Text from Slack through the secret firewall: redacted unless the
/// firewall is off or only warns.
fn inbound_text(s: &Store, text: &str) -> String {
    match crate::guard::policy(s).mode {
        Mode::Redact | Mode::Block => firewall::redact(text).0,
        Mode::Off | Mode::Warn => text.to_string(),
    }
}

/// A Slack message as a [`Msg`]: who, the text as Markdown, files as links.
async fn render(srv: &Shared, c: &Conn, l: &Link, m: &Value) -> Result<Msg> {
    let ts = m["ts"].as_str().context("no ts")?.to_string();
    let (from, handle) = match m["user"].as_str() {
        Some(u) => person(srv, c, u).await,
        None => (
            [m["username"].as_str(), m["bot_profile"]["name"].as_str()]
                .into_iter()
                .flatten()
                .find(|n| !n.trim().is_empty())
                .unwrap_or("A Slack app")
                .to_string(),
            None,
        ),
    };
    let raw = m["text"].as_str().unwrap_or("");
    let mut names = HashMap::new();
    for u in text::mentioned(raw).into_iter().take(20) {
        let p = person(srv, c, &u).await;
        names.insert(u, p);
    }
    let mut body = text::from_slack(raw, &names);
    for f in m["files"].as_array().into_iter().flatten().take(10) {
        let name = [f["name"].as_str(), f["title"].as_str()]
            .into_iter()
            .flatten()
            .find(|n| !n.is_empty())
            .unwrap_or("a file");
        let url = [f["permalink"].as_str(), f["url_private"].as_str()]
            .into_iter()
            .flatten()
            .find(|u| u.starts_with("https://"));
        let line = match url {
            Some(u) => format!("📎 [{}]({u})", name.replace(['[', ']'], "")),
            None => format!("📎 {name}"),
        };
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&line);
    }
    let body = srv.with_store(|s| Ok(inbound_text(s, &body)))?;
    let thread = m["thread_ts"].as_str();
    Ok(Msg {
        channel: l.channel.clone(),
        channel_name: l.channel_name.clone(),
        link: text::permalink(&c.team_url, &l.channel, &ts, thread),
        ts,
        from,
        handle,
        text: body,
    })
}

/// Files one message; a reply goes on its thread's post when we have it.
async fn ingest_one(srv: &Shared, c: &Conn, l: &Link, m: &Value) -> Result<Made> {
    if c.mine(m) {
        return Ok(Made::Nothing);
    }
    let Some(ts) = m["ts"].as_str() else {
        return Ok(Made::Nothing);
    };
    let key = format!("{}:{ts}", l.channel);
    let thread = m["thread_ts"].as_str().filter(|t| *t != ts);
    let (cid, k2, rk) = (
        c.id.clone(),
        key,
        thread.map(|t| format!("{}:{t}", l.channel)),
    );
    let (known, root) = srv.with_store(|s| {
        let known = find(s, &cid, &k2)?.is_some();
        let root = match &rk {
            Some(rk) => find(s, &cid, rk)?.map(|f| f.1),
            None => None,
        };
        Ok((known, root))
    })?;
    if known {
        return Ok(Made::Nothing);
    }
    let msg = render(srv, c, l, m).await?;
    let (srv2, cid, space) = (srv.clone(), c.id.clone(), l.space.clone());
    let made = blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| apply_message(s, bot, &cid, &space, &msg, root.as_deref()))
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    Ok(made)
}

/// Files a message; for a reply whose thread we haven't seen, its first
/// message is fetched and filed first.
async fn ingest(srv: &Shared, c: &Conn, l: &Link, m: &Value) -> Result<Made> {
    if let (Some(ts), Some(t)) = (m["ts"].as_str(), m["thread_ts"].as_str()) {
        let rk = format!("{}:{t}", l.channel);
        let cid = c.id.clone();
        if ts != t && srv.with_store(|s| find(s, &cid, &rk))?.is_none() {
            if let Ok(v) = c
                .bot()
                .call(
                    "conversations.replies",
                    &[("channel", &l.channel), ("ts", t), ("limit", "1")],
                )
                .await
            {
                if let Some(first) = v["messages"].as_array().and_then(|a| a.first()) {
                    ingest_one(srv, c, l, first).await?;
                }
            }
        }
    }
    ingest_one(srv, c, l, m).await
}

/// A direct message to the app: a one-time code links the sender.
async fn dm(srv: &Shared, c: &Conn, ev: &Value) -> Result<()> {
    if c.mine(ev) || ev["subtype"].is_string() {
        return Ok(());
    }
    let (Some(user), Some(channel)) = (ev["user"].as_str(), ev["channel"].as_str()) else {
        return Ok(());
    };
    let text = ev["text"].as_str().unwrap_or("").trim();
    if !text.to_ascii_uppercase().starts_with("BF-") || text.len() > 20 {
        return Ok(());
    }
    person(srv, c, user).await;
    let (cid, u, t) = (c.id.clone(), user.to_string(), text.to_string());
    let linked = srv.with_store(|s| redeem(s, &cid, &u, &t))?;
    let reply = match linked {
        Some(h) => format!("Linked: your Slack messages now show as @{h} in Blastfurnace."),
        None => "That code didn't work; it may have expired. Ask for a new one with slack_link_me."
            .into(),
    };
    c.bot()
        .call(
            "chat.postMessage",
            &[("channel", channel), ("text", &reply)],
        )
        .await?;
    Ok(())
}

async fn on_message(srv: &Shared, c: &Conn, ev: &Value) -> Result<bool> {
    let channel = ev["channel"].as_str().unwrap_or("").to_string();
    if ev["channel_type"] == "im" || channel.starts_with('D') {
        dm(srv, c, ev).await?;
        return Ok(false);
    }
    let cid = c.id.clone();
    let Some(l) = srv.with_store(|s| link_of(s, &cid, &channel))? else {
        return Ok(false);
    };
    match ev["subtype"].as_str() {
        Some("message_changed") => {
            let m = &ev["message"];
            if c.mine(m) || m["ts"].as_str().is_none() {
                return Ok(false);
            }
            // An unfurl or a reply count changing isn't an edit.
            let prev = &ev["previous_message"];
            if prev.is_object() && prev["text"] == m["text"] && prev["files"] == m["files"] {
                return Ok(false);
            }
            let msg = render(srv, c, &l, m).await?;
            let (srv2, space) = (srv.clone(), l.space.clone());
            blocking(move || {
                let bot = &srv2.bot;
                srv2.with_store(|s| apply_edit(s, bot, &cid, &space, &msg))
            })
            .await
            .map_err(|e| anyhow!(e.1))
        }
        Some("message_deleted") => {
            let Some(ts) = ev["deleted_ts"]
                .as_str()
                .or(ev["previous_message"]["ts"].as_str())
            else {
                return Ok(false);
            };
            let key = format!("{channel}:{ts}");
            let (srv2, space) = (srv.clone(), l.space.clone());
            blocking(move || {
                let bot = &srv2.bot;
                srv2.with_store(|s| apply_delete(s, bot, &cid, &space, &key))
            })
            .await
            .map_err(|e| anyhow!(e.1))
        }
        None | Some("thread_broadcast" | "file_share" | "bot_message" | "me_message") => {
            Ok(ingest(srv, c, &l, ev).await? != Made::Nothing)
        }
        _ => Ok(false),
    }
}

async fn on_reaction(srv: &Shared, c: &Conn, ev: &Value, on: bool) -> Result<bool> {
    let item = &ev["item"];
    let (Some(user), Some(channel), Some(ts), Some(e)) = (
        ev["user"].as_str(),
        item["channel"].as_str(),
        item["ts"].as_str(),
        ev["reaction"].as_str().and_then(text::emoji),
    ) else {
        return Ok(false);
    };
    if item["type"] != "message" || user == c.bot_user {
        return Ok(false);
    }
    let (cid, ch) = (c.id.clone(), channel.to_string());
    let Some(l) = srv.with_store(|s| link_of(s, &cid, &ch))? else {
        return Ok(false);
    };
    let (srv2, key, u) = (srv.clone(), format!("{channel}:{ts}"), user.to_string());
    blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| apply_reaction(s, bot, &cid, &l.space, &key, &u, e, on))
    })
    .await
    .map_err(|e| anyhow!(e.1))
}

/// One event at a time per connection, so an edit can't overtake its message.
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

/// Handles one Events API payload (`event_callback`), from either the
/// events endpoint or Socket Mode. Repeats (Slack's retries) are dropped.
pub async fn deliver(srv: &Shared, id: &str, p: &Value) -> Result<()> {
    if p["type"] != "event_callback" {
        if p["type"] == "app_rate_limited" {
            crate::report!("slack: Slack is holding back events for {id} (app_rate_limited)");
        }
        return Ok(());
    }
    let id2 = id.to_string();
    let c = srv.with_store(|s| load(s, &id2))?;
    if p["team_id"].as_str().is_some_and(|t| t != c.team) {
        return Ok(());
    }
    let lock = lock_of(id);
    let _g = lock.lock().await;
    if let Some(eid) = p["event_id"].as_str() {
        let (eid, id2) = (eid.to_string(), id.to_string());
        let fresh = srv.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_slack_seen WHERE at < ?1",
                [now_ms() - 24 * 3_600_000],
            )?;
            let n = s.conn().execute(
                "INSERT OR IGNORE INTO srv_slack_seen(id, at) VALUES (?1, ?2)",
                params![eid, now_ms()],
            )?;
            s.conn().execute(
                "UPDATE srv_slack SET last_event = ?2 WHERE id = ?1",
                params![id2, now_ms()],
            )?;
            Ok(n == 1)
        })?;
        if !fresh {
            return Ok(());
        }
    }
    let ev = &p["event"];
    let changed = match ev["type"].as_str() {
        Some("message") => on_message(srv, &c, ev).await?,
        Some("reaction_added") => on_reaction(srv, &c, ev, true).await?,
        Some("reaction_removed") => on_reaction(srv, &c, ev, false).await?,
        _ => false,
    };
    if changed {
        srv.notify();
    }
    Ok(())
}

// MARK: backfill

#[derive(Debug, Deserialize)]
pub struct BackfillReq {
    pub link: String,
    /// Top-level messages to read, newest first (default 100, at most 1,000).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Read the threads' replies too (default true; at most 50 threads).
    #[serde(default)]
    pub replies: Option<bool>,
}

/// Imports a channel's recent history, oldest first; what's already here
/// is skipped.
pub async fn backfill(srv: &Shared, actor: &str, req: &BackfillReq) -> Result<Value> {
    let (lid, a) = (req.link.clone(), actor.to_string());
    let (c, l) = srv.with_store(|s| {
        let l = link_by_id(s, &lid)?;
        ensure!(
            can_manage(s, &l.space, &a)?,
            "forbidden: space admins import Slack history"
        );
        Ok((load(s, &l.conn)?, l))
    })?;
    let want = req.limit.unwrap_or(100).clamp(1, MAX_BACKFILL);
    let api = c.bot();
    let mut msgs: Vec<Value> = vec![];
    let mut cursor = String::new();
    while msgs.len() < want {
        let n = (want - msgs.len()).min(200).to_string();
        let v = api
            .call(
                "conversations.history",
                &[("channel", &l.channel), ("limit", &n), ("cursor", &cursor)],
            )
            .await?;
        let page = v["messages"].as_array().cloned().unwrap_or_default();
        if page.is_empty() {
            break;
        }
        msgs.extend(page);
        cursor = v["response_metadata"]["next_cursor"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if cursor.is_empty() || v["has_more"] != true {
            break;
        }
    }
    msgs.truncate(want);
    msgs.reverse();
    let lock = lock_of(&c.id);
    let _g = lock.lock().await;
    let (mut posts, mut comments, mut threads) = (0, 0, 0);
    let ok_kind = |m: &Value| {
        matches!(
            m["subtype"].as_str(),
            None | Some("thread_broadcast" | "file_share" | "bot_message" | "me_message")
        )
    };
    for m in &msgs {
        if !ok_kind(m) {
            continue;
        }
        // A broadcast reply shows in the channel, but belongs to its thread.
        if m["thread_ts"]
            .as_str()
            .is_some_and(|t| Some(t) != m["ts"].as_str())
        {
            continue;
        }
        match ingest_one(srv, &c, &l, m).await? {
            Made::Post => posts += 1,
            Made::Comment => comments += 1,
            Made::Nothing => {}
        }
        let has_replies = m["reply_count"].as_i64().unwrap_or(0) > 0;
        if req.replies.unwrap_or(true) && has_replies && threads < MAX_THREADS {
            threads += 1;
            let ts = m["ts"].as_str().unwrap_or("");
            let v = api
                .call(
                    "conversations.replies",
                    &[("channel", &l.channel), ("ts", ts), ("limit", "200")],
                )
                .await?;
            for r in v["messages"].as_array().into_iter().flatten() {
                if r["ts"].as_str() == Some(ts) || !ok_kind(r) {
                    continue;
                }
                if ingest_one(srv, &c, &l, r).await? == Made::Comment {
                    comments += 1;
                }
            }
        }
    }
    srv.notify();
    Ok(json!({"posts": posts, "comments": comments, "read": msgs.len(), "threads": threads}))
}

// MARK: outbound

/// Blastfurnace handles linked to Slack users, for mentions.
fn handles(s: &Store, conn: &str) -> Result<HashMap<String, String>> {
    let mut q = s.conn().prepare(
        "SELECT a.handle, u.user FROM srv_slack_users u JOIN accounts a ON a.id = u.account WHERE u.conn = ?1",
    )?;
    let v = q
        .query_map([conn], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// Markdown going to Slack: through the firewall, then as mrkdwn.
fn out_text(s: &Store, conn: &str, md: &str) -> Result<String> {
    let t = text::to_slack(&crate::guard::outbound(s, md), &handles(s, conn)?);
    Ok(clip(&t, MAX_TEXT))
}

fn name_of(s: &Store, account: &str) -> Result<String> {
    Ok(s.account(account)?
        .map(|a| a.name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Blastfurnace".into()))
}

/// Sends a message as the app, under the writer's name where the app may
/// (chat:write.customize), else with the name in front. Returns its ts.
async fn send(
    srv: &Shared,
    c: &Conn,
    channel: &str,
    text: &str,
    name: &str,
    thread: Option<&str>,
) -> Result<String> {
    let custom = c.config["customize"].as_bool().unwrap_or(true);
    let api = c.bot();
    let named = format!("*{name}*: {text}");
    let mut args: Vec<(&str, &str)> = vec![("channel", channel)];
    if let Some(t) = thread {
        args.push(("thread_ts", t));
    }
    let first = if custom {
        let mut a = args.clone();
        a.push(("text", text));
        a.push(("username", name));
        match api.call("chat.postMessage", &a).await {
            Err(e) if e.to_string().contains("missing the scope") => {
                let id = c.id.clone();
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_slack SET config = json_set(config, '$.customize', json('false')) WHERE id = ?1",
                        [id],
                    )?;
                    Ok(())
                })?;
                None
            }
            r => Some(r?),
        }
    } else {
        None
    };
    let v = match first {
        Some(v) => v,
        None => {
            args.push(("text", &named));
            api.call("chat.postMessage", &args).await?
        }
    };
    v["ts"]
        .as_str()
        .map(str::to_string)
        .context("Slack didn't say where the message went")
}

fn record(
    s: &Store,
    conn: &str,
    kind: &str,
    key: &str,
    post: &str,
    comment: Option<&str>,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_forge_links(hook, kind, key, post, sha) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(hook, kind, key) DO UPDATE SET post = excluded.post, sha = excluded.sha",
        params![conn, kind, key, post, comment],
    )?;
    Ok(())
}

/// Where a post is in Slack: (connection, channel, ts).
fn root_of(s: &Store, post: &str) -> Result<Option<(String, String, String)>> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT l.hook, l.key FROM srv_forge_links l JOIN srv_slack c ON c.id = l.hook
             WHERE l.post = ?1 AND l.kind IN ('slack_post', 'slack_post_out') LIMIT 1",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(h, k)| {
        k.split_once(':')
            .map(|(ch, ts)| (h, ch.to_string(), ts.to_string()))
    }))
}

/// A post written in a linked space goes to its first outbound channel.
async fn send_post(srv: &Shared, space: &str, post: &str) -> Result<()> {
    let (sp, p) = (space.to_string(), post.to_string());
    let plan = srv.with_store(|s| {
        if root_of(s, &p)?.is_some() {
            return Ok(None);
        }
        let row: Option<(String, String, String, bool)> = s
            .conn()
            .query_row(
                "SELECT title, body, author, deleted FROM posts WHERE id = ?1",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((title, body, author, false)) = row else {
            return Ok(None);
        };
        let home: Option<(String, String)> = s
            .conn()
            .query_row(
                "SELECT conn, channel FROM srv_slack_links WHERE space = ?1 AND outbound = 1 ORDER BY created_at LIMIT 1",
                [&sp],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((conn, channel)) = home else {
            return Ok(None);
        };
        let c = load(s, &conn)?;
        let md = if body.trim().is_empty() {
            format!("**{title}**")
        } else {
            format!("**{title}**\n{body}")
        };
        Ok(Some((c.clone(), channel, out_text(s, &c.id, &md)?, name_of(s, &author)?)))
    })?;
    let Some((c, channel, text, name)) = plan else {
        return Ok(());
    };
    let ts = send(srv, &c, &channel, &text, &name, None).await?;
    let key = format!("{channel}:{ts}");
    srv.with_store(|s| record(s, &c.id, "slack_post_out", &key, &p, None))
}

/// A comment goes to its post's thread (the post is sent first if Slack
/// hasn't seen it).
async fn send_comment(srv: &Shared, space: &str, post: &str, comment: &str) -> Result<()> {
    let (p, cm) = (post.to_string(), comment.to_string());
    let sent = srv.with_store(|s| {
        Ok(s.conn()
            .query_row(
                "SELECT 1 FROM srv_forge_links WHERE sha = ?1 AND kind IN ('slack_comment', 'slack_comment_out')",
                [&cm],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    })?;
    if sent {
        return Ok(());
    }
    if srv.with_store(|s| root_of(s, &p))?.is_none() {
        send_post(srv, space, post).await?;
    }
    let plan = srv.with_store(|s| {
        let Some((conn, channel, ts)) = root_of(s, &p)? else {
            return Ok(None);
        };
        let row: Option<(String, String, i64)> = s
            .conn()
            .query_row(
                "SELECT body, author, deleted FROM comments WHERE id = ?1",
                [&cm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((body, author, 0)) = row else {
            return Ok(None);
        };
        let c = load(s, &conn)?;
        Ok(Some((
            c.clone(),
            channel,
            ts,
            out_text(s, &c.id, &body)?,
            name_of(s, &author)?,
        )))
    })?;
    let Some((c, channel, root, text, name)) = plan else {
        return Ok(());
    };
    let ts = send(srv, &c, &channel, &text, &name, Some(&root)).await?;
    let key = format!("{channel}:{ts}");
    srv.with_store(|s| record(s, &c.id, "slack_comment_out", &key, &p, Some(&cm)))
}

/// Our own message for a post or comment: (connection, channel, ts).
fn ours(s: &Store, target: &str) -> Result<Option<(String, String, String)>> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT hook, key FROM srv_forge_links
             WHERE (kind = 'slack_post_out' AND post = ?1) OR (kind = 'slack_comment_out' AND sha = ?1) LIMIT 1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(h, k)| {
        k.split_once(':')
            .map(|(ch, ts)| (h, ch.to_string(), ts.to_string()))
    }))
}

/// An edit in Blastfurnace updates our message in Slack.
async fn send_edit(srv: &Shared, target: &str, is_post: bool) -> Result<()> {
    let t = target.to_string();
    let plan = srv.with_store(|s| {
        let Some((conn, channel, ts)) = ours(s, &t)? else {
            return Ok(None);
        };
        let (md, author): (String, String) = if is_post {
            s.conn().query_row(
                "SELECT '**' || title || '**' || char(10) || body, author FROM posts WHERE id = ?1 AND deleted = 0",
                [&t],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        } else {
            s.conn().query_row(
                "SELECT body, author FROM comments WHERE id = ?1 AND deleted = 0",
                [&t],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        let c = load(s, &conn)?;
        let mut text = out_text(s, &c.id, &md)?;
        if !c.config["customize"].as_bool().unwrap_or(true) {
            text = format!("*{}*: {text}", name_of(s, &author)?);
        }
        Ok(Some((c, channel, ts, text)))
    })?;
    let Some((c, channel, ts, text)) = plan else {
        return Ok(());
    };
    c.bot()
        .call(
            "chat.update",
            &[("channel", &channel), ("ts", &ts), ("text", &text)],
        )
        .await?;
    Ok(())
}

/// A delete in Blastfurnace deletes our message in Slack.
async fn send_delete(srv: &Shared, target: &str) -> Result<()> {
    let t = target.to_string();
    let plan = srv.with_store(|s| {
        let Some((conn, channel, ts)) = ours(s, &t)? else {
            return Ok(None);
        };
        // Forget it first, so Slack's message_deleted finds nothing.
        s.conn().execute(
            "DELETE FROM srv_forge_links WHERE hook = ?1 AND key = ?2 AND kind IN ('slack_post_out', 'slack_comment_out')",
            params![conn, format!("{channel}:{ts}")],
        )?;
        Ok(Some((load(s, &conn)?, channel, ts)))
    })?;
    let Some((c, channel, ts)) = plan else {
        return Ok(());
    };
    c.bot()
        .call("chat.delete", &[("channel", &channel), ("ts", &ts)])
        .await?;
    Ok(())
}

async fn send_op(srv: &Shared, space: &str, op: &Op) -> Result<()> {
    match op {
        Op::PostCreate { post, .. } => send_post(srv, space, post).await,
        Op::CommentCreate {
            comment,
            post,
            comment_kind,
            ..
        } if !matches!(comment_kind, CommentKind::System | CommentKind::Moved) => {
            send_comment(srv, space, post, comment).await
        }
        Op::PostEdit {
            post, title, body, ..
        } if title.is_some() || body.is_some() => send_edit(srv, post, true).await,
        Op::CommentEdit { comment, .. } => send_edit(srv, comment, false).await,
        Op::Delete { target } => send_delete(srv, target).await,
        _ => Ok(()),
    }
}

/// Sends what people wrote in linked spaces since `from`; answers how far
/// it got. @furnace's own events (Slack's messages among them) stay here.
async fn outbound(srv: &Shared, from: i64) -> Result<i64> {
    let (rows, last) = srv.with_store(|s| {
        let last = s.last_seq()?;
        let mut q = s.conn().prepare(
            "SELECT seq, space, author, json FROM events
             WHERE seq > ?1 AND seq <= ?2 AND space IN (SELECT space FROM srv_slack_links)
             ORDER BY seq LIMIT 200",
        )?;
        let rows: Vec<(i64, String, String, String)> = q
            .query_map(params![from, last], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok((rows, last))
    })?;
    let upto = if rows.len() == 200 {
        rows.last().map(|r| r.0).unwrap_or(last)
    } else {
        last
    };
    for (seq, space, author, j) in rows {
        if author == srv.bot.account {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&j) else {
            continue;
        };
        let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
            continue;
        };
        if let Err(e) = send_op(srv, &space, &op).await {
            crate::report!("slack: event {seq} didn't reach Slack: {e:#}");
            let (sp, msg) = (space.clone(), clip(&format!("{e:#}"), 300));
            let _ = srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_slack SET error = ?2 WHERE id IN (SELECT conn FROM srv_slack_links WHERE space = ?1)",
                    params![sp, msg],
                )?;
                Ok(())
            });
        }
    }
    Ok(upto)
}

// MARK: Socket Mode

fn sockets() -> &'static Mutex<HashSet<String>> {
    static S: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    &S
}

fn set_socket(srv: &Shared, id: &str, state: &str, error: Option<String>) {
    let (id, st) = (id.to_string(), state.to_string());
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_slack SET socket = ?2, error = coalesce(?3, error) WHERE id = ?1",
            params![id, st, error],
        )?;
        Ok(())
    });
}

/// Keeps a Socket Mode connection open while the connection has an
/// app-level token.
pub fn start_socket(srv: &Shared, id: &str) {
    if !sockets()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(id.to_string())
    {
        return;
    }
    let (srv, id) = (srv.clone(), id.to_string());
    tokio::spawn(async move {
        let mut wait = 2;
        loop {
            let c = match srv.with_store(|s| load(s, &id)) {
                Ok(c) if c.app_token.is_some() => c,
                _ => break,
            };
            match socket_once(&srv, &c).await {
                Ok(()) => wait = 2,
                Err(e) => {
                    set_socket(
                        &srv,
                        &id,
                        "reconnecting",
                        Some(clip(&format!("{e:#}"), 300)),
                    );
                    wait = (wait * 2).min(120);
                }
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
        sockets()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    });
}

async fn socket_once(srv: &Shared, c: &Conn) -> Result<()> {
    let app = Api {
        base: c.api.clone(),
        token: c.app_token.clone().unwrap_or_default(),
    };
    let v = app.call("apps.connections.open", &[]).await?;
    let url = v["url"].as_str().context("Slack gave no socket address")?;
    let mut sock = ws::connect(url).await?;
    set_socket(srv, &c.id, "connected", None);
    loop {
        let next = tokio::time::timeout(Duration::from_secs(300), sock.recv()).await;
        let Ok(msg) = next else {
            sock.close().await;
            return Ok(());
        };
        let Some(text) = msg? else {
            return Ok(());
        };
        let env: Value = serde_json::from_str(&text).unwrap_or_default();
        if let Some(eid) = env["envelope_id"].as_str() {
            sock.send_text(&json!({ "envelope_id": eid }).to_string())
                .await?;
        }
        match env["type"].as_str() {
            Some("events_api") => {
                if let Err(e) = deliver(srv, &c.id, &env["payload"]).await {
                    crate::report!("slack: {e:#}");
                }
            }
            Some("disconnect") => {
                sock.close().await;
                return Ok(());
            }
            _ => {}
        }
        let id = c.id.clone();
        if srv.with_store(|s| load(s, &id)).is_err() {
            sock.close().await;
            return Ok(());
        }
    }
}

pub fn spawn(srv: Shared) {
    if let Ok(list) = srv.with_store(|s| all(s)) {
        for c in list.iter().filter(|c| c.app_token.is_some()) {
            start_socket(&srv, &c.id);
        }
    }
    tokio::spawn(async move {
        let mut seq = srv.seq.subscribe();
        let start = srv.with_store(|s| s.last_seq()).unwrap_or(0);
        let mut from = srv
            .with_store(|s| {
                Ok(s.meta_get("slack_seq")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(start))
            })
            .unwrap_or(start);
        loop {
            match outbound(&srv, from).await {
                Ok(upto) => {
                    if upto != from {
                        from = upto;
                        let _ = srv.with_store(|s| s.meta_set("slack_seq", &from.to_string()));
                        continue;
                    }
                }
                Err(e) => crate::report!("slack: {e:#}"),
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

// MARK: HTTP

#[derive(Deserialize)]
struct SpaceQ {
    #[serde(default)]
    space: Option<String>,
}

#[derive(Deserialize)]
struct ConnQ {
    #[serde(default)]
    connection: Option<String>,
}

#[derive(Deserialize)]
struct LinkMeB {
    #[serde(default)]
    unlink: bool,
}

#[derive(Deserialize)]
struct ConfirmB {
    #[serde(default)]
    connection: Option<String>,
    user: String,
    #[serde(default)]
    account: Option<String>,
}

#[derive(Deserialize)]
struct BackfillB {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    replies: Option<bool>,
}

fn header<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// Slack's Events API: every request is signed; url_verification is
/// answered; events are filed before we answer (they're quick), and a
/// failure is logged rather than sent back, so Slack doesn't retry it.
async fn events_route(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    let now = now_ms() / 1000;
    let s2 = srv.clone();
    let list = blocking(move || s2.with_store(|s| all(s))).await?;
    let (ts, sig) = (
        header(&h, "x-slack-request-timestamp"),
        header(&h, "x-slack-signature"),
    );
    let mut err = anyhow!("forbidden: Slack isn't connected");
    let mut found = None;
    for c in list.iter().filter(|c| !c.signing_secret.is_empty()) {
        match verify(&c.signing_secret, ts, sig, &body, now) {
            Ok(()) => {
                found = Some(c.id.clone());
                break;
            }
            Err(e) => err = e,
        }
    }
    let Some(id) = found else {
        return Err(err.into());
    };
    let v: Value = serde_json::from_slice(&body).map_err(|_| anyhow!("invalid: not JSON"))?;
    if v["type"] == "url_verification" {
        return Ok(Json(json!({ "challenge": v["challenge"] })));
    }
    if let Err(e) = deliver(&srv, &id, &v).await {
        crate::report!("slack: {e:#}");
    }
    Ok(Json(json!({ "ok": true })))
}

async fn connect_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ConnectReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(connect(&srv, &a.account, &b).await?))
}

async fn status_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| status(&s2, s, &a.account))).await?,
    ))
}

async fn disconnect_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ConnQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| disconnect(s, &a.account, q.connection.as_deref())))
            .await?,
    ))
}

async fn link_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(link(&srv, &a.account, &b).await?))
}

async fn links_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| links(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn unlink_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| unlink(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn backfill_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<BackfillB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let req = BackfillReq {
        link: id,
        limit: b.limit,
        replies: b.replies,
    };
    Ok(Json(backfill(&srv, &a.account, &req).await?))
}

async fn link_me_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<LinkMeB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| link_me(s, &a.account, b.unlink))).await?,
    ))
}

async fn people_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ConnQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| people(s, &a.account, q.connection.as_deref())))
            .await?,
    ))
}

async fn confirm_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ConfirmB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                confirm(
                    s,
                    &a.account,
                    b.connection.as_deref(),
                    &b.user,
                    b.account.as_deref(),
                )
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/v1/slack",
            get(status_route)
                .post(connect_route)
                .delete(disconnect_route),
        )
        .route("/v1/slack/events", post(events_route))
        .route("/v1/slack/links", get(links_route).post(link_route))
        .route("/v1/slack/links/{id}", delete(unlink_route))
        .route("/v1/slack/links/{id}/backfill", post(backfill_route))
        .route("/v1/slack/link_me", post(link_me_route))
        .route("/v1/slack/people", get(people_route).post(confirm_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_are_checked() {
        let body = br#"{"type":"url_verification","challenge":"x"}"#;
        let secret = "8f742231b10e8888abcd99yyyzzz85a5";
        let now = 1_800_000_000;
        let ts = now.to_string();
        let sig = sign(secret, &ts, body);
        verify(secret, &ts, &sig, body, now).unwrap();
        verify(secret, &ts, &sig, body, now + WINDOW).unwrap();
        // Slack's own documented example.
        let ex = b"token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
        verify(
            secret,
            "1531420618",
            "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503",
            ex,
            1_531_420_618,
        )
        .unwrap();
        let e = |r: Result<()>| r.unwrap_err().to_string();
        assert!(e(verify(secret, &ts, &sig, b"{}", now)).contains("does not match"));
        assert!(e(verify("other", &ts, &sig, body, now)).contains("does not match"));
        assert!(e(verify(secret, &ts, &sig, body, now + WINDOW + 1)).contains("too old"));
        assert!(e(verify(secret, &ts, &sig, body, now - WINDOW - 1)).contains("too old"));
        assert!(e(verify(
            secret,
            &ts,
            sig.trim_start_matches("v0="),
            body,
            now
        ))
        .starts_with("forbidden"));
        assert!(e(verify(secret, "", &sig, body, now)).starts_with("forbidden"));
        assert!(e(verify(secret, &ts, "v0=zz", body, now)).starts_with("forbidden"));
    }

    #[test]
    fn cards_carry_the_source() {
        let m = Msg {
            channel: "C1".into(),
            channel_name: "general".into(),
            ts: "1.0".into(),
            from: "Ken".into(),
            handle: Some("ken".into()),
            text: "hi".into(),
            link: "https://acme.slack.com/archives/C1/p10".into(),
        };
        let c = card_of(&m);
        c.validate().unwrap();
        assert_eq!(c.kind, "slack_message");
        let f: Vec<(&str, &str)> = c
            .fields
            .iter()
            .map(|f| (f.label.as_str(), f.value.as_str()))
            .collect();
        assert_eq!(
            f,
            [
                ("Source", "Slack"),
                ("Channel", "#general"),
                ("From", "Ken (@ken)"),
                ("Link", "https://acme.slack.com/archives/C1/p10")
            ]
        );
        assert!(looks_like_id("C0123ABCDE") && !looks_like_id("general"));
        assert_eq!(code_hash("bf-abcd-2345"), code_hash(" BF-ABCD-2345 "));
        assert!(token_ok("xoxb-1-2", "xoxb-") && !token_ok("xoxb-1 2", "xoxb-"));
    }
}
