// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Microsoft Teams: a live bridge between channels of the organisation's
//! own Teams and spaces, like the Slack bridge beside it, so a team can run
//! both while it moves over. Not another company's Teams: Microsoft lets a
//! custom app into its own organisation only.
//!
//! - A server admin registers a bot in their own Entra (a single-tenant app
//!   with an Azure Bot) and gives its tenant, id and secret once. The
//!   secret stays in the server's encrypted database and is never answered.
//! - The app is added to a team in Teams. It asks for one
//!   resource-specific permission, `ChannelMessage.Read.Group`, which a
//!   team's owner grants for that team alone. Nothing here needs, or asks
//!   for, a permission over the whole organisation.
//! - A space admin links a standard channel of such a team to a space.
//!   Messages become Discussion posts and replies comments, with a
//!   `teams_message` card; edits, deletes and reactions follow. Posts and
//!   comments written in the space go back as the app's messages, whose
//!   first line names the writer ([`send`]).
//! - Microsoft delivers messages to `/v1/teams/events`, checked by
//!   [`auth`], queued, answered at once and filed in order ([`bring`]).
//! - Teams people are shown as they are. One is linked to an account only
//!   by a one-time code they send the app themselves, or by a server
//!   admin; never because a name or an address looks alike.
//! - A channel's recent history can be brought in through Microsoft Graph
//!   with that same permission.

pub mod auth;
pub mod bring;
pub mod send;
#[cfg(debug_assertions)]
pub mod standin;
pub mod text;

use crate::bridge::{self, can_manage, code_hash, Source};
use crate::forge::clip;
use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use auth::{App, Cloud, Fail};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_teams(
    id TEXT PRIMARY KEY,
    tenant TEXT NOT NULL,
    tenant_name TEXT NOT NULL,
    client_id TEXT NOT NULL,
    secret TEXT NOT NULL,
    base TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    last_event INTEGER,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(tenant, client_id)
);
CREATE TABLE IF NOT EXISTS srv_teams_teams(
    conn TEXT NOT NULL,
    team TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    aad_group TEXT NOT NULL DEFAULT '',
    service_url TEXT NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0,
    seen_at INTEGER NOT NULL,
    PRIMARY KEY(conn, team)
);
CREATE TABLE IF NOT EXISTS srv_teams_links(
    id TEXT PRIMARY KEY,
    conn TEXT NOT NULL,
    space TEXT NOT NULL,
    team TEXT NOT NULL,
    channel TEXT NOT NULL UNIQUE,
    channel_name TEXT NOT NULL,
    outbound INTEGER NOT NULL DEFAULT 1,
    error TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_teams_links_space ON srv_teams_links(space);
CREATE TABLE IF NOT EXISTS srv_teams_users(
    conn TEXT NOT NULL,
    user TEXT NOT NULL,
    teams_id TEXT,
    name TEXT NOT NULL,
    account TEXT,
    seen_at INTEGER NOT NULL,
    PRIMARY KEY(conn, user)
);
CREATE TABLE IF NOT EXISTS srv_teams_codes(
    hash TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_teams_seen(
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_teams_reactions(
    target TEXT NOT NULL,
    emoji TEXT NOT NULL,
    user TEXT NOT NULL,
    PRIMARY KEY(target, emoji, user)
);
CREATE TABLE IF NOT EXISTS srv_teams_in(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conn TEXT NOT NULL,
    json TEXT NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_teams_out(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    link TEXT NOT NULL,
    kind TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT,
    state TEXT NOT NULL DEFAULT 'queued',
    tries INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    queued_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_teams_out_link ON srv_teams_out(state, link, id);
"#;

pub(crate) const SRC: Source = Source {
    prefix: "teams",
    name: "Microsoft Teams",
};
/// A webhook's body, at most. Teams messages end at about 100 KB.
const MAX_EVENT: usize = 1024 * 1024;
const REMOVED: &str = "the app was removed from this team in Teams; add it again to go on";

// MARK: connections

#[derive(Clone)]
pub(crate) struct Conn {
    pub id: String,
    pub app: App,
}

impl Conn {
    pub fn bot_id(&self) -> String {
        format!("28:{}", self.app.client_id)
    }
}

const CONN_COLS: &str = "id, tenant, client_id, secret, base";

fn conn_of(r: &rusqlite::Row) -> rusqlite::Result<Conn> {
    let sec: Value = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
    Ok(Conn {
        id: r.get(0)?,
        app: App {
            tenant: r.get(1)?,
            client_id: r.get(2)?,
            secret: sec["client_secret"].as_str().unwrap_or("").into(),
            cloud: Cloud::new(&r.get::<_, String>(4)?).unwrap_or_default(),
        },
    })
}

pub(crate) fn load(s: &Store, id: &str) -> Result<Conn> {
    s.conn()
        .query_row(
            &format!("SELECT {CONN_COLS} FROM srv_teams WHERE id = ?1"),
            [id],
            conn_of,
        )
        .optional()?
        .context("no such Teams connection")
}

fn all(s: &Store) -> Result<Vec<Conn>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {CONN_COLS} FROM srv_teams ORDER BY created_at"
    ))?;
    let v = q.query_map([], conn_of)?.collect::<Result<_, _>>()?;
    Ok(v)
}

/// The connections asked for: one, or all.
fn some(s: &Store, id: Option<&str>) -> Result<Vec<Conn>> {
    if let Some(id) = id.filter(|i| !i.is_empty()) {
        return Ok(vec![load(s, id)?]);
    }
    let v = all(s)?;
    ensure!(
        !v.is_empty(),
        "not found: Microsoft Teams isn't connected; a server admin runs teams_connect"
    );
    Ok(v)
}

/// The connection asked for, or the only one.
fn pick(s: &Store, id: Option<&str>) -> Result<Conn> {
    let mut v = some(s, id)?;
    ensure!(
        v.len() == 1,
        "invalid: several Teams apps are connected; say which (connection)"
    );
    Ok(v.remove(0))
}

fn events_url(srv: &crate::Server) -> String {
    let base = srv.config.public_url.trim_end_matches('/');
    if base.is_empty() {
        String::new()
    } else {
        format!("{base}/v1/teams/events")
    }
}

/// The Teams app to upload: what `manifest.json` in the package says.
pub fn manifest(srv: &crate::Server, client_id: &str) -> Value {
    manifest_at(&srv.config.public_url, client_id)
}

fn manifest_at(public_url: &str, client_id: &str) -> Value {
    let site = Some(public_url.trim_end_matches('/'))
        .filter(|u| u.starts_with("https://"))
        .unwrap_or("https://blastfurnace.example.com");
    let host = site
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    json!({
        "$schema": "https://developer.microsoft.com/json-schemas/teams/v1.25/MicrosoftTeams.schema.json",
        "manifestVersion": "1.25",
        "version": "1.0.0",
        "id": client_id,
        "developer": {
            "name": "Your organisation",
            "websiteUrl": site,
            "privacyUrl": site,
            "termsOfUseUrl": site,
        },
        "name": {"short": "Blastfurnace", "full": "Blastfurnace for Microsoft Teams"},
        "description": {
            "short": "Links Teams channels with Blastfurnace spaces.",
            "full": "Messages and replies in a linked channel become posts and comments in a Blastfurnace space of your own organisation, and what people write there comes back to the channel under their names. Only teams this app is added to are read, and only channels an admin links are kept. Send the app a code from Blastfurnace in a chat to link your own name.",
        },
        "icons": {"color": "color.png", "outline": "outline.png"},
        "accentColor": "#B4531A",
        "bots": [{
            "botId": client_id,
            "scopes": ["team", "personal"],
            "supportsFiles": false,
            "isNotificationOnly": false,
        }],
        "validDomains": [host],
        "webApplicationInfo": {"id": client_id, "resource": "https://RscBasedStoreApp"},
        "authorization": {"permissions": {"resourceSpecific": [
            {"name": "ChannelMessage.Read.Group", "type": "Application"},
        ]}},
    })
}

#[derive(Debug, Deserialize)]
pub struct ConnectReq {
    /// The Directory (tenant) ID, or one of the tenant's domains.
    pub tenant: String,
    /// The Application (client) ID, which is also the bot's id.
    pub client_id: String,
    pub client_secret: String,
    /// For tests: a stand-in for Microsoft (http://127.0.0.1 in debug builds).
    #[serde(default)]
    pub base: Option<String>,
}

pub async fn connect(srv: &Shared, actor: &str, req: &ConnectReq) -> Result<Value> {
    let a = actor.to_string();
    srv.with_store(|s| {
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: server admins connect Microsoft Teams"
        );
        Ok(())
    })?;
    let base = req.base.as_deref().unwrap_or("").trim_end_matches('/');
    let cloud = Cloud::new(base)?;
    let client_id = req.client_id.trim().to_ascii_lowercase();
    ensure!(
        auth::is_guid(&client_id),
        "invalid: client_id is the Application (client) ID of the app in Entra"
    );
    let secret = req.client_secret.trim();
    ensure!(
        (8..512).contains(&secret.len()) && secret.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: client_secret is the Value of a client secret of the app (not its Secret ID)"
    );
    let said = req.tenant.trim();
    let tenant = auth::tenant_id(&cloud, said).await?;
    let app = App {
        cloud,
        tenant: tenant.clone(),
        client_id: client_id.clone(),
        secret: secret.to_string(),
    };
    app.forget();
    app.token(auth::BOT_SCOPE)
        .await
        .map_err(|f| anyhow!("invalid: {}", f.text()))?;
    let name = if auth::is_guid(said) { &tenant } else { said };
    let sec = json!({"client_secret": secret}).to_string();
    let id = srv.with_store(|s| {
        let id: String = s.conn().query_row(
            "INSERT INTO srv_teams(id, tenant, tenant_name, client_id, secret, base, status, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'connected', ?7, ?8)
             ON CONFLICT(tenant, client_id) DO UPDATE SET tenant_name = excluded.tenant_name,
               secret = excluded.secret, base = excluded.base, status = 'connected', error = NULL
             RETURNING id",
            params![new_id("tm"), tenant, name, client_id, sec, base, a, now_ms()],
            |r| r.get(0),
        )?;
        s.conn().execute(
            "UPDATE srv_teams_out SET next_try = 0 WHERE state = 'queued' AND link IN (SELECT id FROM srv_teams_links WHERE conn = ?1)",
            [&id],
        )?;
        db::audit(s, &a, "teams_connected", &format!("{id} {tenant}"))?;
        Ok(id)
    })?;
    send::wake();
    Ok(json!({
        "id": id,
        "tenant": tenant,
        "tenant_name": name,
        "status": "connected",
        "events_url": events_url(srv),
        "consent_url": null,
        "manifest": manifest(srv, &client_id),
        "how": HOW,
    }))
}

const HOW: &str = "In Azure Bot, set the messaging endpoint to events_url and turn on the Microsoft Teams channel. Save manifest as manifest.json, zip it with color.png (192x192) and outline.png (32x32), upload the zip to your organisation in Teams, and add the app to each team whose channels you want to link.";

pub fn status(srv: &crate::Server, s: &Store, account: &str) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let out: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT c.id, c.tenant, c.tenant_name, c.status, c.last_event, c.error,
                    (SELECT count(*) FROM srv_teams_links l WHERE l.conn = c.id),
                    (SELECT count(*) FROM srv_teams_teams t WHERE t.conn = c.id AND t.removed = 0)
             FROM srv_teams c ORDER BY c.created_at",
        )?
        .query_map([], |r| {
            let mut v = json!({
                "id": r.get::<_, String>(0)?, "tenant": r.get::<_, String>(1)?,
                "tenant_name": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?,
                "last_event": r.get::<_, Option<i64>>(4)?, "links": r.get::<_, i64>(6)?,
                "teams": r.get::<_, i64>(7)?,
            });
            if admin {
                v["error"] = json!(r.get::<_, Option<String>>(5)?);
                v["events_url"] = json!(events_url(srv));
                v["consent_url"] = Value::Null;
            }
            Ok(v)
        })?
        .collect::<Result<_, _>>()?;
    let mut v = json!({"connected": !out.is_empty(), "connections": out});
    if admin {
        v["events_url"] = json!(events_url(srv));
    }
    Ok(v)
}

pub fn disconnect(s: &Store, actor: &str, id: Option<&str>) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins disconnect Microsoft Teams"
    );
    let c = pick(s, id)?;
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "DELETE FROM srv_teams_out WHERE link IN (SELECT id FROM srv_teams_links WHERE conn = ?1)",
        [&c.id],
    )?;
    for t in ["links", "users", "teams", "in"] {
        tx.execute(
            &format!("DELETE FROM srv_teams_{t} WHERE conn = ?1"),
            [&c.id],
        )?;
    }
    tx.execute("DELETE FROM srv_teams WHERE id = ?1", [&c.id])?;
    tx.commit()?;
    c.app.forget();
    db::audit(s, actor, "teams_disconnected", &c.id)?;
    Ok(json!({"ok": true, "id": c.id}))
}

/// What to tell people about a failure, kept on the link and, when the
/// app's own sign-in failed, on the connection.
pub(crate) fn note_fail(s: &Store, conn: &str, link: Option<&str>, f: &Fail) -> Result<()> {
    let m = clip(f.text(), 300);
    if let Some(l) = link {
        s.conn().execute(
            "UPDATE srv_teams_links SET error = ?2 WHERE id = ?1",
            params![l, m],
        )?;
    }
    if matches!(f, Fail::SignIn(_)) {
        s.conn().execute(
            "UPDATE srv_teams SET status = 'sign_in', error = ?2 WHERE id = ?1",
            params![conn, m],
        )?;
    }
    Ok(())
}

// MARK: teams and channels

/// A team the app is in.
#[derive(Clone, Debug)]
pub(crate) struct Team {
    pub team: String,
    pub name: String,
    pub group: String,
    pub service: String,
    pub removed: bool,
}

pub(crate) fn teams_of(s: &Store, conn: &str) -> Result<Vec<Team>> {
    let mut q = s.conn().prepare(
        "SELECT team, name, aad_group, service_url, removed FROM srv_teams_teams WHERE conn = ?1 ORDER BY name, team",
    )?;
    let v = q
        .query_map([conn], |r| {
            Ok(Team {
                team: r.get(0)?,
                name: r.get(1)?,
                group: r.get(2)?,
                service: r.get(3)?,
                removed: r.get(4)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

pub(crate) fn team_of(s: &Store, conn: &str, team: &str) -> Result<Option<Team>> {
    Ok(teams_of(s, conn)?.into_iter().find(|t| t.team == team))
}

/// The app is in a team no more: its links stop, and say why.
pub(crate) fn set_removed(s: &Store, conn: &str, team: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_teams_teams SET removed = 1 WHERE conn = ?1 AND team = ?2",
        params![conn, team],
    )?;
    s.conn().execute(
        "UPDATE srv_teams_links SET error = ?3 WHERE conn = ?1 AND team = ?2",
        params![conn, team, REMOVED],
    )?;
    s.conn().execute(
        "DELETE FROM srv_teams_out WHERE state = 'queued' AND link IN
           (SELECT id FROM srv_teams_links WHERE conn = ?1 AND team = ?2)",
        params![conn, team],
    )?;
    Ok(())
}

/// A team's name and Entra group, asked for when no activity said them.
pub(crate) async fn details(srv: &Shared, c: &Conn, mut t: Team) -> Result<Team, Fail> {
    if !t.name.is_empty() && !t.group.is_empty() {
        return Ok(t);
    }
    let v = c
        .app
        .bot(
            &t.service,
            reqwest::Method::GET,
            &format!("/teams/{}", auth::enc(&t.team)),
            None,
        )
        .await?;
    if let Some(n) = v["name"].as_str().filter(|n| !n.is_empty()) {
        t.name = clip(n, 120);
    }
    if let Some(g) = v["aadGroupId"].as_str().filter(|g| auth::is_guid(g)) {
        t.group = g.to_string();
    }
    let (cid, t2) = (c.id.clone(), t.clone());
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_teams_teams SET name = ?3, aad_group = ?4 WHERE conn = ?1 AND team = ?2",
            params![cid, t2.team, t2.name, t2.group],
        )?;
        Ok(())
    });
    Ok(t)
}

struct Channel {
    id: String,
    name: String,
    kind: &'static str,
}

impl Channel {
    /// Why this channel can't be linked, if it can't.
    fn why_not(&self) -> Option<&'static str> {
        match self.kind {
            "private" => Some("Teams apps can't post in private channels"),
            "shared" => Some(
                "shared channels can hold people of other organisations, so they can't be linked",
            ),
            _ => None,
        }
    }
}

async fn channels_in(c: &Conn, t: &Team) -> Result<Vec<Channel>, Fail> {
    let v = c
        .app
        .bot(
            &t.service,
            reqwest::Method::GET,
            &format!("/teams/{}/conversations", auth::enc(&t.team)),
            None,
        )
        .await?;
    Ok(v["conversations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|ch| {
            let id = ch["id"].as_str().filter(|i| channel_ok(i))?.to_string();
            // The first channel comes without a name.
            let name = match ch["name"].as_str().map(str::trim) {
                Some(n) if !n.is_empty() => clip(n, 80),
                _ => "General".into(),
            };
            let kind = match ch["type"].as_str().map(str::to_ascii_lowercase).as_deref() {
                Some("private") => "private",
                Some("shared") => "shared",
                _ => "standard",
            };
            Some(Channel { id, name, kind })
        })
        .collect())
}

/// Whether an id can be a channel's (`19:…@thread.tacv2`).
pub(crate) fn channel_ok(id: &str) -> bool {
    (4..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":@._-".contains(&b))
}

/// The channels of the teams the app is in, for picking one to link.
pub async fn channels(
    srv: &Shared,
    actor: &str,
    conn: Option<&str>,
    query: Option<&str>,
) -> Result<Value> {
    let (a, cid) = (actor.to_string(), conn.map(str::to_string));
    let (conns, linked) = srv.with_store(|s| {
        let runs: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE account = ?1 AND role IN ('owner', 'admin'))",
            [&a],
            |r| r.get(0),
        )?;
        ensure!(
            runs || db::is_admin(s, &a)?,
            "forbidden: space admins see the Teams channels they can link"
        );
        let mut out = vec![];
        for c in some(s, cid.as_deref())? {
            let teams = teams_of(s, &c.id)?;
            out.push((c, teams));
        }
        let linked: Vec<String> = s
            .conn()
            .prepare("SELECT channel FROM srv_teams_links")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok((out, linked))
    })?;
    let q = query
        .unwrap_or("")
        .trim()
        .trim_start_matches('#')
        .to_lowercase();
    let (mut out, mut failed, mut read) = (vec![], None, 0);
    for (c, teams) in conns {
        for t in teams.into_iter().filter(|t| !t.removed).take(100) {
            let team = t.team.clone();
            let got = match details(srv, &c, t.clone()).await {
                Ok(t) => channels_in(&c, &t).await.map(|l| (t, l)),
                Err(f) => Err(f),
            };
            let (t, list) = match got {
                Ok(x) => x,
                Err(f) => {
                    let id = c.id.clone();
                    srv.with_store(|s| {
                        if matches!(f, Fail::Removed(_)) {
                            set_removed(s, &id, &team)?;
                        }
                        note_fail(s, &id, None, &f)
                    })?;
                    if !matches!(f, Fail::Removed(_)) {
                        failed = Some(f);
                    }
                    continue;
                }
            };
            read += 1;
            for ch in list {
                if !q.is_empty()
                    && !ch.name.to_lowercase().contains(&q)
                    && !t.name.to_lowercase().contains(&q)
                {
                    continue;
                }
                let mut v = json!({
                    "connection": c.id, "team": t.team, "team_name": t.name,
                    "channel": ch.id, "channel_name": ch.name, "kind": ch.kind,
                    "available": ch.why_not().is_none(), "linked": linked.contains(&ch.id),
                });
                if let Some(w) = ch.why_not() {
                    v["reason"] = json!(w);
                }
                out.push(v);
            }
        }
    }
    match failed {
        Some(f) if read == 0 => Err(f.into()),
        _ => Ok(json!(out)),
    }
}

// MARK: channel links

#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub id: String,
    pub conn: String,
    pub space: String,
    pub team: String,
    pub channel: String,
    pub channel_name: String,
}

const LINK_COLS: &str = "id, conn, space, team, channel, channel_name";

pub(crate) fn link_where(s: &Store, what: &str, v: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT {LINK_COLS} FROM srv_teams_links WHERE {what} ORDER BY created_at LIMIT 1"
            ),
            [v],
            |r| {
                Ok(Link {
                    id: r.get(0)?,
                    conn: r.get(1)?,
                    space: r.get(2)?,
                    team: r.get(3)?,
                    channel: r.get(4)?,
                    channel_name: r.get(5)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn link_by_id(s: &Store, id: &str) -> Result<Link> {
    link_where(s, "id = ?1", id)?.context("no such Teams link")
}

#[derive(Debug, Deserialize)]
pub struct LinkReq {
    pub space: String,
    /// The team, as `GET /v1/teams/channels` gives it.
    pub team: String,
    /// The channel's id, or its name in that team.
    pub channel: String,
    #[serde(default)]
    pub connection: Option<String>,
    /// Whether posts written in the space go to this channel (default true).
    #[serde(default)]
    pub outbound: Option<bool>,
}

pub async fn link(srv: &Shared, actor: &str, req: &LinkReq) -> Result<Value> {
    let (sp, a, cid) = (req.space.clone(), actor.to_string(), req.connection.clone());
    let team = req.team.trim().to_string();
    let (c, t) = srv.with_store(|s| {
        ensure!(
            can_manage(s, &sp, &a)?,
            "forbidden: space admins link Teams channels"
        );
        // Anyone can make a space and be its admin; what the company
        // writes in Teams isn't theirs to bring there.
        ensure!(
            db::is_admin(s, &a)?,
            "forbidden: ask a server admin to link a Teams channel to this space"
        );
        ensure!(
            s.role(&sp, &srv.bot.account)?.is_some(),
            "add @furnace to the space as an agent first; it signs the posts from Teams"
        );
        ensure!(
            s.space_e2ee(&sp)? != Some(true),
            "invalid: an end-to-end encrypted space can't be linked; the server can't read it"
        );
        for c in some(s, cid.as_deref())? {
            if let Some(t) = teams_of(s, &c.id)?
                .into_iter()
                .find(|t| t.team == team && !t.removed)
            {
                return Ok((c, t));
            }
        }
        anyhow::bail!("not found: the app isn't in that team; add it there in Teams first")
    })?;
    let t = details(srv, &c, t).await?;
    let want = req.channel.trim().trim_start_matches('#');
    let list = channels_in(&c, &t).await?;
    let ch = list
        .iter()
        .find(|x| x.id == want)
        .or_else(|| list.iter().find(|x| x.name == want))
        .with_context(|| format!("not found: no channel {want} in {}", t.name))?;
    if let Some(w) = ch.why_not() {
        anyhow::bail!("invalid: #{} can't be linked: {w}", ch.name);
    }
    let outbound = req.outbound.unwrap_or(true);
    let (sp, a) = (req.space.clone(), actor.to_string());
    let id = srv.with_store(|s| {
        if let Some(old) = link_where(s, "channel = ?1", &ch.id)? {
            ensure!(
                old.space == sp && old.conn == c.id,
                "invalid: #{} is already linked to another space; unlink it there first",
                ch.name
            );
            s.conn().execute(
                "UPDATE srv_teams_links SET outbound = ?2, channel_name = ?3, error = NULL WHERE id = ?1",
                params![old.id, outbound, ch.name],
            )?;
            return Ok(old.id);
        }
        let id = new_id("tml");
        s.conn().execute(
            "INSERT INTO srv_teams_links(id, conn, space, team, channel, channel_name, outbound, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, c.id, sp, t.team, ch.id, ch.name, outbound, a, now_ms()],
        )?;
        db::audit(s, &a, "teams_linked", &format!("{id} {sp} {}", ch.id))?;
        Ok(id)
    })?;
    let mut out = json!({
        "id": id, "connection": c.id, "space": req.space, "team": t.team, "team_name": t.name,
        "channel": ch.id, "channel_name": ch.name, "outbound": outbound,
    });
    if t.group.is_empty() {
        out["note"] = json!("Teams didn't say which Microsoft 365 group this team is, so its history and file names can't be read yet");
    }
    Ok(out)
}

pub fn links(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT l.id, l.conn, l.space, l.team, l.channel, l.channel_name, l.outbound, l.created_at, l.error, t.name
             FROM srv_teams_links l LEFT JOIN srv_teams_teams t ON t.conn = l.conn AND t.team = l.team
             WHERE (?1 IS NULL OR l.space = ?1) ORDER BY l.created_at",
        )?
        .query_map([space], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "connection": r.get::<_, String>(1)?,
                "space": r.get::<_, String>(2)?, "team": r.get::<_, String>(3)?,
                "channel": r.get::<_, String>(4)?, "channel_name": r.get::<_, String>(5)?,
                "outbound": r.get::<_, bool>(6)?, "created_at": r.get::<_, i64>(7)?,
                "error": r.get::<_, Option<String>>(8)?,
                "team_name": r.get::<_, Option<String>>(9)?.unwrap_or_default(),
            }))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for v in rows {
        let sp = v["space"].as_str().unwrap_or("");
        if admin || s.role(sp, account)?.is_some() {
            out.push(v);
        }
    }
    Ok(json!(out))
}

pub fn unlink(s: &Store, actor: &str, id: &str) -> Result<()> {
    let l = link_by_id(s, id)?;
    ensure!(
        can_manage(s, &l.space, actor)?,
        "forbidden: space admins unlink Teams channels"
    );
    s.conn()
        .execute("DELETE FROM srv_teams_out WHERE link = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_teams_links WHERE id = ?1", [id])?;
    db::audit(s, actor, "teams_unlinked", id)?;
    Ok(())
}

// MARK: people

/// A one-time code that links the caller's Teams identity when they send
/// it to the app in a chat. With `unlink`, forgets the link.
pub fn link_me(s: &Store, account: &str, unlink: bool) -> Result<Value> {
    let me = s.account(account)?.context("no such account")?;
    ensure!(
        !me.agent,
        "forbidden: people link their own Teams identity; agents have none"
    );
    if unlink {
        let n = s.conn().execute(
            "UPDATE srv_teams_users SET account = NULL WHERE account = ?1",
            [account],
        )?;
        return Ok(json!({"ok": true, "unlinked": n}));
    }
    some(s, None)?;
    let code = bridge::new_code();
    let until = now_ms() + 15 * 60_000;
    s.conn().execute(
        "DELETE FROM srv_teams_codes WHERE until < ?1 OR account = ?2",
        params![now_ms(), account],
    )?;
    s.conn().execute(
        "INSERT INTO srv_teams_codes(hash, account, until) VALUES (?1, ?2, ?3)",
        params![code_hash(&code), account, until],
    )?;
    Ok(json!({
        "code": code,
        "expires_at": until,
        "how": "Find the Blastfurnace app in Teams, open a chat with it and send this code within 15 minutes.",
    }))
}

/// Links the sender of a code; answers the account's handle.
pub(crate) fn redeem(s: &Store, conn: &str, user: &str, code: &str) -> Result<Option<String>> {
    let account: Option<String> = s
        .conn()
        .query_row(
            "DELETE FROM srv_teams_codes WHERE hash = ?1 RETURNING CASE WHEN until > ?2 THEN account END",
            params![code_hash(code), now_ms()],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(account) = account else {
        return Ok(None);
    };
    let n = s.conn().execute(
        "UPDATE srv_teams_users SET account = ?3 WHERE conn = ?1 AND user = ?2",
        params![conn, user, account],
    )?;
    ensure!(n == 1, "no such Teams person");
    db::audit(
        s,
        &account,
        "teams_identity_linked",
        &format!("{conn} {user}"),
    )?;
    Ok(Some(
        s.account(&account)?.map(|a| a.handle).unwrap_or(account),
    ))
}

/// Teams people seen, with what they're linked to (server admins).
pub fn people(s: &Store, actor: &str, conn: Option<&str>) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins see Teams people"
    );
    let rows: Vec<Value> = s
        .conn()
        .prepare(
            "SELECT u.conn, u.user, u.name, u.account, a.handle
             FROM srv_teams_users u LEFT JOIN accounts a ON a.id = u.account
             WHERE (?1 IS NULL OR u.conn = ?1) ORDER BY u.name",
        )?
        .query_map([conn], |r| {
            Ok(json!({
                "connection": r.get::<_, String>(0)?, "user": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?, "account": r.get::<_, Option<String>>(3)?,
                "handle": r.get::<_, Option<String>>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
}

/// A server admin links a Teams person to an account, or unlinks them (no
/// account).
pub fn confirm(
    s: &Store,
    actor: &str,
    conn: Option<&str>,
    user: &str,
    account: Option<&str>,
) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins link Teams people"
    );
    let c = pick(s, conn)?;
    let acct = match account.map(str::trim).filter(|a| !a.is_empty()) {
        None => None,
        Some(a) => {
            let x = s
                .account(a)?
                .or(s.account_by_handle(a)?)
                .with_context(|| format!("not found: no account {a}"))?;
            ensure!(!x.agent, "invalid: {a} is an agent, not a person");
            Some(x.id)
        }
    };
    let n = s.conn().execute(
        "UPDATE srv_teams_users SET account = ?3 WHERE conn = ?1 AND user = ?2",
        params![c.id, user, acct],
    )?;
    ensure!(n == 1, "not found: no Teams person {user} seen yet");
    db::audit(
        s,
        actor,
        "teams_identity_confirmed",
        &format!("{} {user} {}", c.id, acct.as_deref().unwrap_or("-")),
    )?;
    Ok(json!({"ok": true, "user": user, "account": acct}))
}

pub fn spawn(srv: Shared) {
    bring::spawn(srv.clone());
    send::spawn(srv);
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
struct ChannelsQ {
    #[serde(default)]
    connection: Option<String>,
    #[serde(default)]
    query: Option<String>,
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

/// Microsoft's Bot Connector delivers here: the token is checked in full,
/// the activity kept, and the answer given at once (Teams waits 25
/// seconds at most); [`bring`] files it.
async fn events_route(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    let header = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (token, app, kid) = auth::peek(header)?;
    let (s2, app2) = (srv.clone(), app.clone());
    let conns = blocking(move || {
        s2.with_store(|s| {
            Ok(all(s)?
                .into_iter()
                .filter(|c| c.app.client_id == app2)
                .collect::<Vec<_>>())
        })
    })
    .await?;
    let first = conns
        .first()
        .context("unauthorized: the token is for another app")?;
    let keys = auth::keys(&first.app.cloud, &kid)
        .await
        .map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}")))?;
    let claims = auth::verify(token, &keys, &first.app.client_id, now_ms() / 1000)?;
    let v: Value = serde_json::from_slice(&body).map_err(|_| anyhow!("invalid: not JSON"))?;
    let conn = bring::accept(&conns, &claims, &v)?.id.clone();
    blocking(move || srv.with_store(|s| bring::keep(s, &conn, &v))).await?;
    bring::wake();
    Ok(Json(json!({})))
}

async fn connect_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ConnectReq>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(connect(&srv, &a.account, &b).await?))
}

async fn status_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| status(&s2, s, &a.account))).await?,
    ))
}

async fn manifest_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ConnQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(
                    db::is_admin(s, &a.account)?,
                    "forbidden: server admins set up Microsoft Teams"
                );
                let c = pick(s, q.connection.as_deref())?;
                Ok(json!({"manifest": manifest(&srv, &c.app.client_id),
                    "events_url": events_url(&srv), "how": HOW}))
            })
        })
        .await?,
    ))
}

async fn disconnect_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ConnQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| disconnect(s, &a.account, q.connection.as_deref())))
            .await?,
    ))
}

async fn channels_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ChannelsQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        channels(
            &srv,
            &a.account,
            q.connection.as_deref(),
            q.query.as_deref(),
        )
        .await?,
    ))
}

async fn link_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkReq>) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(link(&srv, &a.account, &b).await?))
}

async fn links_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| links(s, &a.account, q.space.as_deref()))).await?,
    ))
}

async fn unlink_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| unlink(s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn backfill_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<BackfillB>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        bring::backfill(&srv, &a.account, &id, b.limit, b.replies.unwrap_or(true)).await?,
    ))
}

async fn link_me_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<LinkMeB>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| link_me(s, &a.account, b.unlink))).await?,
    ))
}

async fn people_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ConnQ>,
) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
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
    let a = crate::auth(&srv, &h).await?;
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
            "/v1/teams",
            get(status_route)
                .post(connect_route)
                .delete(disconnect_route),
        )
        .route(
            "/v1/teams/events",
            post(events_route).layer(DefaultBodyLimit::max(MAX_EVENT)),
        )
        .route("/v1/teams/manifest", get(manifest_route))
        .route("/v1/teams/channels", get(channels_route))
        .route("/v1/teams/links", get(links_route).post(link_route))
        .route("/v1/teams/links/{id}", delete(unlink_route))
        .route("/v1/teams/links/{id}/backfill", post(backfill_route))
        .route("/v1/teams/link_me", post(link_me_route))
        .route("/v1/teams/people", get(people_route).post(confirm_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_manifest_is_this_one() {
        let doc: Value =
            serde_json::from_str(include_str!("../../../../docs/teams-app/manifest.json")).unwrap();
        let id = "00000000-0000-0000-0000-000000000000";
        assert_eq!(manifest_at("https://blastfurnace.example.com/", id), doc);
        // Teams' own limits.
        assert!(doc["description"]["short"].as_str().unwrap().len() <= 80);
        assert!(doc["name"]["short"].as_str().unwrap().len() <= 30);
        assert_eq!(manifest_at("http://127.0.0.1:8787", id), doc);
        let own = manifest_at("https://bf.example.com:8443/x", id);
        assert_eq!(own["validDomains"][0], "bf.example.com:8443");
    }
}
