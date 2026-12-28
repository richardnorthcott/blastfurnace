// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Voice, video, screen sharing and stages: signalling and room control
//! (features `voice`, `voice.sfu`, `voice.stage`).
//!
//! The server never carries audio or video. It keeps:
//!
//! - **room definitions** in its database: persistent voice and stage rooms
//!   in a space, and huddles (ad-hoc rooms on a space or a post);
//! - **live state** in memory: who is in which room, their mute, deafen,
//!   video, screen, speaking and hand flags, a stage's speakers, audience
//!   and request-to-speak queue, and a short log of signalling messages.
//!
//! Small rooms are a WebRTC mesh: the server relays offers, answers and
//! ICE candidates between participants over a long-poll (or SSE) and POST
//! channel. Larger rooms and stages use an SFU the server admin runs; the
//! server mints its room access tokens ([`media::Sfu`], LiveKit today) and
//! takes its recording webhooks. ICE servers and time-limited TURN
//! credentials come from `GET /v1/voice/ice`.
//!
//! Who may do what is asked of [`crate::perms::can`] with `voice.*` and
//! `stage.*` permission strings, then narrowed by the room's own settings
//! (guests, agents, lock, bans, size).
//!
//! Lock order: the store's lock may be held while taking the live-state
//! lock, never the other way round.

pub mod media;

use crate::forge::{clip, Ctx};
use crate::perms::can;
use crate::{auth, blocking, db, ApiError, ApiResult, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, Card, CardAction, CardField, CommentKind, Op, PostType};
use media::Sfu;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_voice_rooms(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    max INTEGER NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0,
    allow_agents INTEGER NOT NULL DEFAULT 0,
    allow_guests INTEGER NOT NULL DEFAULT 0,
    recording_consent INTEGER NOT NULL DEFAULT 0,
    post TEXT,
    card_post TEXT,
    started_by TEXT,
    participants TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    ended_at INTEGER,
    deleted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_voice_rooms_space ON srv_voice_rooms(space);
CREATE TABLE IF NOT EXISTS srv_voice_bans(
    room TEXT NOT NULL,
    account TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(room, account)
);
CREATE TABLE IF NOT EXISTS srv_voice_recordings(
    room TEXT NOT NULL,
    url TEXT NOT NULL,
    egress TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(room, url)
);
"#;

/// Signalling messages kept per room for pollers to catch up on.
const LOG_MAX: usize = 1000;
/// A participant who hasn't polled for this long has gone.
const STALE: Duration = Duration::from_secs(60);
/// A huddle nobody joins ends after this long.
const HUDDLE_GRACE_MS: i64 = 120_000;
/// The largest `data` of one signalling message, as JSON.
pub const DATA_MAX: usize = 32 * 1024;
/// The largest request to the voice routes.
const BODY_MAX: usize = 64 * 1024;
/// Signalling message types clients may send to each other.
pub const SIGNAL_TYPES: &[&str] = &["answer", "bye", "ice", "offer", "restart"];
/// Rooms in one space (huddles that ended don't count).
const ROOMS_PER_SPACE: i64 = 200;
/// The longest a poll waits.
const WAIT_MAX: u64 = 25;

// MARK: settings

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The most people in a mesh room; more need an SFU.
    pub mesh_max: u32,
    /// Signalling messages and state changes per participant per 10 seconds.
    pub signal_rate: u32,
    /// The SFU adapter: `livekit`.
    pub sfu_kind: String,
    /// Where clients reach the SFU (`wss://sfu.example.com`).
    pub sfu_url: String,
    pub sfu_api_key: String,
    /// STUN URIs (`stun:stun.example.com:3478`).
    pub stun: Vec<String>,
    /// TURN URIs (`turn:turn.example.com:3478?transport=udp`, `turns:…`).
    pub turn: Vec<String>,
    /// Seconds TURN credentials last.
    pub turn_ttl: i64,
    /// Seconds an SFU token lasts.
    pub token_ttl: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mesh_max: 6,
            signal_rate: 200,
            sfu_kind: "livekit".into(),
            sfu_url: String::new(),
            sfu_api_key: String::new(),
            stun: vec![],
            turn: vec![],
            turn_ttl: 86_400,
            token_ttl: 3_600,
        }
    }
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("voice_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn secret(s: &Store, k: &str) -> Option<String> {
    s.meta_get(k).ok().flatten().filter(|v| !v.is_empty())
}

/// The SFU adapter, when the admin set one up.
pub fn sfu(s: &Store) -> Option<Box<dyn Sfu>> {
    let st = settings(s);
    let sec = secret(s, "voice_sfu_secret")?;
    if st.sfu_url.is_empty() || st.sfu_api_key.is_empty() {
        return None;
    }
    match st.sfu_kind.as_str() {
        "livekit" => Some(Box::new(media::LiveKit {
            url: st.sfu_url,
            api_key: st.sfu_api_key,
            api_secret: sec,
        })),
        _ => None,
    }
}

fn settings_json(srv: &Server, s: &Store) -> Value {
    let st = settings(s);
    let mut v = serde_json::to_value(&st).unwrap_or_else(|_| json!({}));
    v["sfu_secret_set"] = json!(secret(s, "voice_sfu_secret").is_some());
    v["turn_secret_set"] = json!(secret(s, "voice_turn_secret").is_some());
    v["sfu_ready"] = json!(sfu(s).is_some());
    v["webhook_url"] = json!(format!(
        "{}/v1/voice/sfu/webhook",
        srv.config.public_url.trim_end_matches('/')
    ));
    v
}

fn uris_ok(list: &[String], schemes: &[&str]) -> bool {
    list.len() <= 10
        && list.iter().all(|u| {
            u.len() <= 300
                && schemes.iter().any(|s| u.starts_with(s))
                && !u.contains(char::is_whitespace)
        })
}

fn set_settings(srv: &Server, s: &Store, actor: &str, b: &Value) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: server admins set up voice"
    );
    let mut st = settings(s);
    if let Some(n) = b["mesh_max"].as_u64() {
        ensure!((2..=16).contains(&n), "invalid: mesh_max is 2 to 16");
        st.mesh_max = n as u32;
    }
    if let Some(n) = b["signal_rate"].as_u64() {
        ensure!(
            (10..=2000).contains(&n),
            "invalid: signal_rate is 10 to 2000"
        );
        st.signal_rate = n as u32;
    }
    if let Some(k) = b["sfu_kind"].as_str() {
        ensure!(k == "livekit", "invalid: sfu_kind is livekit");
        st.sfu_kind = k.into();
    }
    if let Some(u) = b["sfu_url"].as_str() {
        let u = u.trim().trim_end_matches('/');
        ensure!(
            u.is_empty()
                || (u.len() <= 300
                    && ["wss://", "ws://", "https://", "http://"]
                        .iter()
                        .any(|p| u.starts_with(p))),
            "invalid: sfu_url is the SFU's wss:// address"
        );
        st.sfu_url = u.into();
    }
    if let Some(k) = b["sfu_api_key"].as_str() {
        ensure!(k.len() <= 200, "invalid: sfu_api_key is too long");
        st.sfu_api_key = k.trim().into();
    }
    if let Some(k) = b["sfu_api_secret"].as_str() {
        ensure!(
            k.is_empty() || (16..=500).contains(&k.len()),
            "invalid: sfu_api_secret is 16 to 500 characters"
        );
        s.meta_set("voice_sfu_secret", k.trim())?;
    }
    if let Some(v) = b.get("stun").filter(|v| v.is_array()) {
        let l: Vec<String> = serde_json::from_value(v.clone())?;
        ensure!(
            uris_ok(&l, &["stun:", "stuns:"]),
            "invalid: stun is a list of stun: URIs"
        );
        st.stun = l;
    }
    if let Some(v) = b.get("turn").filter(|v| v.is_array()) {
        let l: Vec<String> = serde_json::from_value(v.clone())?;
        ensure!(
            uris_ok(&l, &["turn:", "turns:"]),
            "invalid: turn is a list of turn: or turns: URIs"
        );
        st.turn = l;
    }
    if let Some(k) = b["turn_secret"].as_str() {
        ensure!(
            k.is_empty() || (16..=500).contains(&k.len()),
            "invalid: turn_secret is 16 to 500 characters"
        );
        s.meta_set("voice_turn_secret", k.trim())?;
    }
    if let Some(n) = b["turn_ttl"].as_i64() {
        ensure!(
            (60..=172_800).contains(&n),
            "invalid: turn_ttl is 60 to 172800 seconds"
        );
        st.turn_ttl = n;
    }
    if let Some(n) = b["token_ttl"].as_i64() {
        ensure!(
            (60..=86_400).contains(&n),
            "invalid: token_ttl is 60 to 86400 seconds"
        );
        st.token_ttl = n;
    }
    s.meta_set("voice_settings", &serde_json::to_string(&st)?)?;
    db::audit(
        s,
        actor,
        "voice_settings",
        &format!("sfu={} turn={}", st.sfu_url, st.turn.len()),
    )?;
    Ok(settings_json(srv, s))
}

/// ICE servers for a client, with TURN credentials for `account`.
pub fn ice(s: &Store, account: &str) -> Value {
    let st = settings(s);
    let mut servers = vec![];
    if !st.stun.is_empty() {
        servers.push(json!({"urls": st.stun}));
    }
    let mut out = json!({});
    if let (false, Some(sec)) = (st.turn.is_empty(), secret(s, "voice_turn_secret")) {
        let (user, pass, exp) =
            media::turn_credentials(sec.as_bytes(), account, now_ms() / 1000, st.turn_ttl);
        servers.push(json!({"urls": st.turn, "username": user, "credential": pass}));
        // draft-uberti-behave-turn-rest-00's response, for clients that want it.
        out = json!({"username": user, "password": pass, "ttl": st.turn_ttl, "uris": st.turn, "expires_at": exp});
    }
    out["ice_servers"] = json!(servers);
    out
}

// MARK: rooms

#[derive(Debug, Clone)]
struct Def {
    id: String,
    space: String,
    name: String,
    /// `voice`, `stage` or `huddle`.
    kind: String,
    max: u32,
    locked: bool,
    allow_agents: bool,
    allow_guests: bool,
    recording_consent: bool,
    /// The post a huddle is on.
    post: Option<String>,
    /// The post with the huddle's card (a post of its own, or `post`).
    card_post: Option<String>,
    started_by: Option<String>,
    created_at: i64,
    ended_at: Option<i64>,
}

const COLS: &str = "id, space, name, kind, max, locked, allow_agents, allow_guests, recording_consent, post, card_post, started_by, created_at, ended_at";

fn def_row(r: &rusqlite::Row) -> rusqlite::Result<Def> {
    Ok(Def {
        id: r.get(0)?,
        space: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        max: r.get::<_, i64>(4)? as u32,
        locked: r.get::<_, i64>(5)? != 0,
        allow_agents: r.get::<_, i64>(6)? != 0,
        allow_guests: r.get::<_, i64>(7)? != 0,
        recording_consent: r.get::<_, i64>(8)? != 0,
        post: r.get(9)?,
        card_post: r.get(10)?,
        started_by: r.get(11)?,
        created_at: r.get(12)?,
        ended_at: r.get(13)?,
    })
}

/// A room the account can see (a member of its space).
fn load(s: &Store, id: &str, account: &str) -> Result<Def> {
    let d = s
        .conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_voice_rooms WHERE id = ?1 AND deleted = 0"),
            [id],
            def_row,
        )
        .optional()?
        .context("not found: no such room")?;
    ensure!(
        s.role(&d.space, account)?.is_some(),
        "not found: no such room"
    );
    Ok(d)
}

fn def_json(d: &Def) -> Value {
    json!({"id": d.id, "space": d.space, "name": d.name, "kind": d.kind, "max": d.max,
           "locked": d.locked, "allow_agents": d.allow_agents, "allow_guests": d.allow_guests,
           "recording_consent": d.recording_consent, "post": d.post, "card_post": d.card_post,
           "started_by": d.started_by, "created_at": d.created_at, "ended_at": d.ended_at})
}

fn media_for(st: &Settings, has_sfu: bool, d: &Def) -> &'static str {
    if has_sfu && (d.kind == "stage" || d.max > st.mesh_max) {
        "sfu"
    } else {
        "mesh"
    }
}

/// What one account may do in one room.
struct Who {
    agent: bool,
    connect: bool,
    speak: bool,
    video: bool,
    screen: bool,
    moderate: bool,
}

fn who(s: &Store, d: &Def, account: &str) -> Result<Who> {
    let role = s.role(&d.space, account)?;
    let agent = s.person(account)?.agent || role.as_deref() == Some("agent");
    let p = |perm: &str| can(s, account, &d.space, perm);
    let mut w = Who {
        agent,
        connect: p("voice.connect")?,
        speak: p("voice.speak")?,
        video: p("voice.video")?,
        screen: p("voice.screen")?,
        moderate: p(if d.kind == "stage" {
            "stage.moderate"
        } else {
            "voice.moderate"
        })?,
    };
    if d.kind == "huddle" && d.started_by.as_deref() == Some(account) && w.connect {
        w.moderate = true;
    }
    if role.as_deref() == Some("guest") && d.allow_guests && !agent {
        w.connect = true;
        w.speak = true;
    }
    if agent {
        // Apprentices only ever listen, and only where the room allows it.
        w.connect = d.allow_agents && role.is_some();
        w.speak = false;
        w.video = false;
        w.screen = false;
        w.moderate = false;
    }
    Ok(w)
}

fn banned(s: &Store, room: &str, account: &str) -> Result<bool> {
    Ok(s.conn()
        .prepare("SELECT 1 FROM srv_voice_bans WHERE room = ?1 AND account = ?2")?
        .exists(params![room, account])?)
}

fn resolve(s: &Store, who: &str) -> Result<String> {
    let w = who.trim();
    if w.starts_with("a_") {
        return Ok(w.to_string());
    }
    Ok(s.account_by_handle(w.trim_start_matches('@'))?
        .context("not found: no such person")?
        .id)
}

// MARK: live state

#[derive(Default)]
pub struct Live {
    rooms: Mutex<HashMap<String, Room>>,
    sweeping: AtomicBool,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Room>> {
        self.rooms.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Room {
    kind: String,
    started: i64,
    parts: BTreeMap<String, Part>,
    /// A stage's request-to-speak queue, oldest first.
    queue: Vec<String>,
    log: VecDeque<Msg>,
    seq: u64,
    tx: watch::Sender<u64>,
    /// Everyone who was in it (account, name), for a huddle's card.
    everyone: Vec<(String, String)>,
}

#[derive(Clone, Serialize)]
struct Part {
    account: String,
    handle: String,
    name: String,
    /// `speaker`, `audience` (stages) or `listener` (agents).
    role: String,
    muted: bool,
    deafened: bool,
    video: bool,
    screen: bool,
    speaking: bool,
    hand: bool,
    /// Invited to speak on a stage, not yet accepted.
    invited: bool,
    /// Muted by a moderator: can't unmute until they lift it.
    server_muted: bool,
    agent: bool,
    joined_at: i64,
    #[serde(skip)]
    session: String,
    #[serde(skip)]
    seen: Instant,
    #[serde(skip)]
    window: (Instant, u32),
}

#[derive(Clone, Serialize)]
struct Msg {
    seq: u64,
    from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    data: Value,
    at: i64,
}

impl Room {
    fn new(kind: &str, started: i64) -> Room {
        let (tx, _) = watch::channel(0);
        Room {
            kind: kind.into(),
            started,
            parts: BTreeMap::new(),
            queue: vec![],
            log: VecDeque::new(),
            seq: 0,
            tx,
            everyone: vec![],
        }
    }

    fn emit(&mut self, from: &str, to: Option<&str>, kind: &str, data: Value) -> u64 {
        self.seq += 1;
        self.log.push_back(Msg {
            seq: self.seq,
            from: from.into(),
            to: to.map(str::to_string),
            kind: kind.into(),
            data,
            at: now_ms(),
        });
        while self.log.len() > LOG_MAX {
            self.log.pop_front();
        }
        self.tx.send_replace(self.seq);
        self.seq
    }

    fn state(&mut self, account: &str) {
        if let Some(p) = self.parts.get(account).cloned() {
            self.emit(account, None, "state", json!(p));
        }
    }

    fn live_json(&self) -> Value {
        let parts: Vec<&Part> = self.parts.values().collect();
        let audience = parts.iter().filter(|p| p.role != "speaker").count();
        json!({"participants": parts, "speakers": parts.len() - audience, "audience": audience,
               "queue": self.queue, "started_at": self.started, "seq": self.seq})
    }

    /// Messages after `after` that `me` may see: broadcasts and those to them.
    fn visible(&self, me: &str, after: u64) -> (Vec<Msg>, bool) {
        let reset = after > 0 && self.log.front().is_some_and(|m| m.seq > after + 1);
        let out = self
            .log
            .iter()
            .filter(|m| m.seq > after)
            .filter(|m| match &m.to {
                None => true,
                Some(t) => t == me,
            })
            .cloned()
            .collect();
        (out, reset)
    }
}

fn part_mut<'a>(room: &'a mut Room, account: &str, session: &str) -> Result<&'a mut Part> {
    let p = room
        .parts
        .get_mut(account)
        .ok_or_else(|| anyhow!("gone: you aren't in this room; join it again"))?;
    ensure!(
        p.session == session,
        "gone: you joined this room from another device"
    );
    p.seen = Instant::now();
    Ok(p)
}

fn rate_ok(p: &mut Part, limit: u32) -> Result<()> {
    let now = Instant::now();
    if now.duration_since(p.window.0) >= Duration::from_secs(10) {
        p.window = (now, 0);
    }
    p.window.1 += 1;
    ensure!(
        p.window.1 <= limit,
        "slow down: too many signalling messages; wait a few seconds"
    );
    Ok(())
}

/// A request to the SFU's admin API, sent after the change is made.
pub(crate) struct Call(String, String, Value);

fn fire(calls: Vec<Call>) {
    if calls.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let Ok(h) = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
        else {
            return;
        };
        for Call(url, token, body) in calls {
            if let Err(e) = h.post(&url).bearer_auth(token).json(&body).send().await {
                crate::report!("voice: the SFU didn't take a change: {e}");
            }
        }
    });
}

fn grant(d: &Def, p: &Part, w: &Who) -> media::Grant {
    let speaker = p.role == "speaker";
    media::Grant {
        room: format!("bf_{}", d.id),
        identity: p.account.clone(),
        name: p.name.clone(),
        metadata: json!({"space": d.space, "room": d.id, "role": p.role}).to_string(),
        microphone: speaker && w.speak && !p.server_muted,
        camera: speaker && w.video,
        screen: speaker && w.screen,
        admin: w.moderate,
    }
}

fn token_json(s: &Store, sfu: &dyn Sfu, g: &media::Grant) -> Value {
    let st = settings(s);
    let now = now_ms() / 1000;
    json!({"kind": sfu.kind(), "url": sfu.url(), "room": g.room, "token": sfu.token(g, now, st.token_ttl),
           "expires_at": now + st.token_ttl})
}

/// After a participant's rights change on an SFU room: change them in
/// place on the SFU and hand the participant a fresh token.
fn sfu_changed(
    s: &Store,
    d: &Def,
    room: &mut Room,
    account: &str,
    calls: &mut Vec<Call>,
) -> Result<()> {
    let st = settings(s);
    let Some(sfu) = sfu(s) else { return Ok(()) };
    if media_for(&st, true, d) != "sfu" {
        return Ok(());
    }
    let Some(p) = room.parts.get(account).cloned() else {
        return Ok(());
    };
    let w = who(s, d, account)?;
    let g = grant(d, &p, &w);
    let (u, t, b) = sfu.update_participant(&g, now_ms() / 1000);
    calls.push(Call(u, t, b));
    room.emit("", Some(account), "token", token_json(s, sfu.as_ref(), &g));
    Ok(())
}

fn snapshot(s: &Store, srv: &Server, d: &Def, account: &str) -> Value {
    let st = settings(s);
    let mut v = def_json(d);
    v["media"] = json!(media_for(&st, sfu(s).is_some(), d));
    v["e2ee"] = json!(s.space_e2ee(&d.space).ok().flatten() == Some(true));
    let rooms = srv.voice.lock();
    v["live"] = rooms.get(&d.id).map(Room::live_json).unwrap_or(Value::Null);
    drop(rooms);
    if let Ok(w) = who(s, d, account) {
        v["you"] = json!({"connect": w.connect, "speak": w.speak, "video": w.video, "screen": w.screen,
                          "moderate": w.moderate, "agent": w.agent});
    }
    if let Ok(mut st) = s
        .conn()
        .prepare("SELECT url, egress, at FROM srv_voice_recordings WHERE room = ?1 ORDER BY at")
    {
        let recs: Vec<Value> = st
            .query_map([&d.id], |r| {
                Ok(json!({"url": r.get::<_, String>(0)?, "egress": r.get::<_, String>(1)?, "at": r.get::<_, i64>(2)?}))
            })
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        v["recordings"] = json!(recs);
    }
    v
}

/// Who is in which room, for the spaces `account` is in (or one space):
/// only rooms with someone in them.
pub fn presence(srv: &Server, s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let mut st = s.conn().prepare(
        "SELECT r.id, r.space, r.name, r.kind FROM srv_voice_rooms r JOIN members m ON m.space = r.space AND m.account = ?2
         WHERE r.deleted = 0 AND r.ended_at IS NULL AND (?1 IS NULL OR r.space = ?1) ORDER BY r.created_at",
    )?;
    let defs: Vec<(String, String, String, String)> = st
        .query_map(params![space, account], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let rooms = srv.voice.lock();
    let mut out = vec![];
    for (id, sp, name, kind) in defs {
        let Some(r) = rooms.get(&id).filter(|r| !r.parts.is_empty()) else {
            continue;
        };
        let people: Vec<Value> = r
            .parts
            .values()
            .filter(|p| p.role == "speaker" || r.kind != "stage")
            .map(|p| {
                json!({"account": p.account, "name": p.name, "muted": p.muted, "video": p.video,
                            "screen": p.screen, "speaking": p.speaking, "hand": p.hand})
            })
            .collect();
        let audience = r.parts.values().filter(|p| p.role != "speaker").count();
        out.push(
            json!({"room": id, "space": sp, "name": name, "kind": kind, "participants": people,
                        "count": r.parts.len(), "audience": audience, "started_at": r.started}),
        );
    }
    Ok(json!(out))
}

// MARK: huddle cards

fn names_text(names: &[String]) -> String {
    match names.len() {
        0 => "nobody".into(),
        1 => names[0].clone(),
        n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// "under a minute", "12 min", "1 h 5 min".
pub fn duration_text(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    match m {
        0 => "under a minute".into(),
        m if m < 60 => format!("{m} min"),
        m if m % 60 == 0 => format!("{} h", m / 60),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

fn huddle_card(d: &Def, starter: &str, ended: Option<(i64, &[String])>) -> Card {
    let mut fields = vec![
        CardField {
            label: "State".into(),
            value: if ended.is_some() { "Ended" } else { "Live" }.into(),
        },
        CardField {
            label: "Started by".into(),
            value: starter.into(),
        },
    ];
    let mut actions = vec![];
    match ended {
        Some((ms, names)) => {
            fields.push(CardField {
                label: "Duration".into(),
                value: duration_text(ms),
            });
            fields.push(CardField {
                label: "Participants".into(),
                value: clip(&names.join(", "), 1000),
            });
        }
        None => actions.push(CardAction {
            id: "join".into(),
            label: "Join".into(),
            action: "voice_join".into(),
            params: json!({"room": d.id}),
        }),
    }
    Card {
        kind: "huddle".into(),
        title: clip(&d.name, 200),
        fields,
        actions,
    }
}

fn bot_may_post(srv: &Server, s: &Store, space: &str) -> Result<bool> {
    Ok(s.role(space, &srv.bot.account)?.is_some() && s.space_e2ee(space)? != Some(true))
}

/// Posts the card for a huddle that just started; returns the card's post.
fn post_start(srv: &Server, s: &mut Store, d: &Def, starter: &str) -> Result<Option<String>> {
    if !bot_may_post(srv, s, &d.space)? {
        return Ok(None);
    }
    let card = huddle_card(d, starter, None);
    let body = format!("{starter} started a huddle.");
    let mut cx = Ctx {
        store: s,
        bot: &srv.bot,
        hook: "voice",
        space: &d.space,
        applied: vec![],
        woke: 0,
    };
    let post = match &d.post {
        Some(p) => {
            cx.apply(Op::CommentCreate {
                comment: new_id("c"),
                post: p.clone(),
                parent: None,
                body,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: Some(card),
            })?;
            p.clone()
        }
        None => cx.create(
            "huddle",
            &d.id,
            PostType::Discussion,
            d.name.clone(),
            body,
            None,
            Some(card),
        )?,
    };
    Ok(Some(post))
}

/// Ends a huddle: records who was in it and updates its card.
fn end_huddle(
    srv: &Server,
    s: &mut Store,
    id: &str,
    everyone: &[(String, String)],
    started: i64,
) -> Result<()> {
    let Some(d) = s
        .conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_voice_rooms WHERE id = ?1 AND kind = 'huddle' AND ended_at IS NULL"),
            [id],
            def_row,
        )
        .optional()?
    else {
        return Ok(());
    };
    let now = now_ms();
    let names: Vec<String> = everyone.iter().map(|(_, n)| n.clone()).collect();
    s.conn().execute(
        "UPDATE srv_voice_rooms SET ended_at = ?2, participants = ?3 WHERE id = ?1",
        params![
            id,
            now,
            json!(everyone.iter().map(|(a, _)| a).collect::<Vec<_>>()).to_string()
        ],
    )?;
    let Some(card_post) = d.card_post.clone() else {
        return Ok(());
    };
    if !bot_may_post(srv, s, &d.space)? {
        return Ok(());
    }
    let starter = d
        .started_by
        .as_deref()
        .and_then(|a| s.person(a).ok())
        .map(|p| p.name)
        .unwrap_or_default();
    let took = now - started;
    let card = huddle_card(&d, &starter, Some((took, names.as_slice())));
    let body = if names.is_empty() {
        "The huddle ended; nobody joined.".to_string()
    } else {
        format!(
            "Huddle with {}, {}.",
            names_text(&names),
            duration_text(took)
        )
    };
    let mut cx = Ctx {
        store: s,
        bot: &srv.bot,
        hook: "voice",
        space: &d.space,
        applied: vec![],
        woke: 0,
    };
    if d.post.is_some() {
        cx.apply(Op::CommentCreate {
            comment: new_id("c"),
            post: card_post,
            parent: None,
            body,
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: Some(card),
        })?;
    } else {
        let mut card = card;
        crate::forge::stamp(&mut card, &card_post);
        cx.apply(Op::PostEdit {
            post: card_post,
            title: None,
            body: Some(body),
            card: Some(card),
        })?;
    }
    Ok(())
}

// MARK: sweeping

fn ensure_sweeper(srv: &Shared) {
    if srv.voice.sweeping.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(srv);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let Some(srv) = weak.upgrade() else { break };
            let ended = sweep(&srv);
            if !ended.is_empty() {
                let s2 = srv.clone();
                let _ = blocking(move || {
                    s2.with_store(|s| {
                        for (id, everyone, started) in &ended {
                            if let Err(e) = end_huddle(&s2, s, id, everyone, *started) {
                                crate::report!("voice: ending huddle {id}: {e:#}");
                            }
                        }
                        Ok(())
                    })
                })
                .await;
                srv.notify_pub();
            }
        }
    });
}

type Ended = Vec<(String, Vec<(String, String)>, i64)>;

/// Drops participants who stopped polling and rooms nobody is in; returns
/// the huddles that ended.
fn sweep(srv: &Server) -> Ended {
    let mut rooms = srv.voice.lock();
    let now = now_ms();
    let mut empty = vec![];
    for (id, r) in rooms.iter_mut() {
        let gone: Vec<String> = r
            .parts
            .values()
            .filter(|p| p.seen.elapsed() > STALE)
            .map(|p| p.account.clone())
            .collect();
        for a in gone {
            r.parts.remove(&a);
            r.queue.retain(|q| q != &a);
            r.emit(&a, None, "left", json!({"account": a, "reason": "timeout"}));
        }
        if r.parts.is_empty()
            && (r.kind != "huddle" || !r.everyone.is_empty() || now - r.started > HUDDLE_GRACE_MS)
        {
            empty.push(id.clone());
        }
    }
    let mut ended = vec![];
    for id in empty {
        if let Some(r) = rooms.remove(&id) {
            if r.kind == "huddle" {
                ended.push((id, r.everyone, r.started));
            }
        }
    }
    ended
}

// MARK: operations

fn create(srv: &Server, s: &Store, account: &str, b: &Value) -> Result<Value> {
    let space = b["space"].as_str().context("invalid: space is required")?;
    ensure!(
        s.role(space, account)?.is_some(),
        "not found: no such space"
    );
    ensure!(
        can(s, account, space, "voice.manage")?,
        "forbidden: space admins make voice rooms"
    );
    let name = b["name"].as_str().unwrap_or("").trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 100,
        "invalid: a room needs a name (up to 100 characters)"
    );
    let kind = b["kind"].as_str().unwrap_or("voice");
    ensure!(
        matches!(kind, "voice" | "stage"),
        "invalid: kind is voice or stage"
    );
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_voice_rooms WHERE space = ?1 AND deleted = 0 AND ended_at IS NULL",
        [space],
        |r| r.get(0),
    )?;
    ensure!(
        n < ROOMS_PER_SPACE,
        "invalid: a space has at most {ROOMS_PER_SPACE} rooms"
    );
    let max = b["max"]
        .as_u64()
        .unwrap_or(if kind == "stage" { 500 } else { 25 });
    ensure!((2..=1000).contains(&max), "invalid: max is 2 to 1000");
    let id = new_id("vr");
    let flag = |k: &str| b[k].as_bool().unwrap_or(false) as i64;
    s.conn().execute(
        "INSERT INTO srv_voice_rooms(id, space, name, kind, max, locked, allow_agents, allow_guests, recording_consent, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![id, space, name, kind, max as i64, flag("locked"), flag("allow_agents"), flag("allow_guests"),
                flag("recording_consent"), account, now_ms()],
    )?;
    db::audit(
        s,
        account,
        "voice_room_create",
        &format!("{id} {space} {kind}"),
    )?;
    let d = load(s, &id, account)?;
    Ok(snapshot(s, srv, &d, account))
}

fn may_manage(s: &Store, d: &Def, account: &str) -> Result<bool> {
    Ok(can(s, account, &d.space, "voice.manage")?
        || (d.kind == "huddle" && who(s, d, account)?.moderate))
}

fn update(srv: &Server, s: &Store, id: &str, account: &str, b: &Value) -> Result<Value> {
    let d = load(s, id, account)?;
    ensure!(
        may_manage(s, &d, account)?,
        "forbidden: space admins change voice rooms"
    );
    if let Some(n) = b["name"].as_str() {
        let n = n.trim();
        ensure!(
            !n.is_empty() && n.chars().count() <= 100,
            "invalid: a room needs a name (up to 100 characters)"
        );
        s.conn().execute(
            "UPDATE srv_voice_rooms SET name = ?2 WHERE id = ?1",
            params![id, n],
        )?;
    }
    if let Some(m) = b["max"].as_u64() {
        ensure!((2..=1000).contains(&m), "invalid: max is 2 to 1000");
        s.conn().execute(
            "UPDATE srv_voice_rooms SET max = ?2 WHERE id = ?1",
            params![id, m as i64],
        )?;
    }
    for k in [
        "locked",
        "allow_agents",
        "allow_guests",
        "recording_consent",
    ] {
        if let Some(v) = b[k].as_bool() {
            s.conn().execute(
                &format!("UPDATE srv_voice_rooms SET {k} = ?2 WHERE id = ?1"),
                params![id, v as i64],
            )?;
        }
    }
    let d = load(s, id, account)?;
    let mut calls = vec![];
    {
        let mut rooms = srv.voice.lock();
        if let Some(r) = rooms.get_mut(id) {
            // Turning agents or guests away takes them out now.
            let out: Vec<String> = r
                .parts
                .keys()
                .filter(|a| !who(s, &d, a).map(|w| w.connect).unwrap_or(false))
                .cloned()
                .collect();
            for a in out {
                r.parts.remove(&a);
                r.queue.retain(|q| q != &a);
                r.emit(
                    account,
                    Some(&a),
                    "kicked",
                    json!({"reason": "not_allowed"}),
                );
                r.emit(
                    &a,
                    None,
                    "left",
                    json!({"account": a, "reason": "not_allowed"}),
                );
                if let Some(sfu) = sfu(s) {
                    let (u, t, b) =
                        sfu.remove_participant(&format!("bf_{id}"), &a, now_ms() / 1000);
                    calls.push(Call(u, t, b));
                }
            }
            r.emit(account, None, "room", def_json(&d));
        }
    }
    fire(calls);
    db::audit(s, account, "voice_room_update", id)?;
    Ok(snapshot(s, srv, &d, account))
}

/// Deletes a room, or ends a huddle; everyone in it is let go.
fn close(srv: &Server, s: &mut Store, id: &str, account: &str) -> Result<Value> {
    let d = load(s, id, account)?;
    ensure!(
        may_manage(s, &d, account)?,
        "forbidden: space admins close voice rooms"
    );
    let live = {
        let mut rooms = srv.voice.lock();
        rooms.remove(id).map(|mut r| {
            r.emit(account, None, "ended", json!({"by": account}));
            (r.everyone, r.started)
        })
    };
    if d.kind == "huddle" {
        let (everyone, started) = live.unwrap_or((vec![], d.created_at));
        end_huddle(srv, s, id, &everyone, started)?;
    } else {
        s.conn()
            .execute("UPDATE srv_voice_rooms SET deleted = 1 WHERE id = ?1", [id])?;
        db::audit(s, account, "voice_room_delete", id)?;
    }
    Ok(json!({"closed": id}))
}

fn huddle_start(srv: &Server, s: &mut Store, account: &str, b: &Value) -> Result<Value> {
    let post = b["post"].as_str().filter(|p| !p.is_empty());
    let space = match (post, b["space"].as_str()) {
        (Some(p), _) => s
            .conn()
            .query_row(
                "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
                [p],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .context("not found: no such post")?,
        (None, Some(sp)) => sp.to_string(),
        _ => bail!("invalid: give space or post"),
    };
    ensure!(
        s.role(&space, account)?.is_some(),
        "not found: no such space"
    );
    ensure!(
        can(s, account, &space, "voice.connect")?,
        "forbidden: you can't start huddles in this space"
    );
    // One live huddle per space or post: starting again joins it.
    let live: Option<String> = s
        .conn()
        .query_row(
            "SELECT id FROM srv_voice_rooms WHERE kind = 'huddle' AND space = ?1 AND post IS ?2 AND ended_at IS NULL AND deleted = 0",
            params![space, post],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = live {
        if srv.voice.lock().contains_key(&id) {
            let d = load(s, &id, account)?;
            let mut v = snapshot(s, srv, &d, account);
            v["existing"] = json!(true);
            return Ok(v);
        }
        // Left over from before a restart: it ended then.
        end_huddle(srv, s, &id, &[], now_ms())?;
    }
    let st = settings(s);
    let has_sfu = sfu(s).is_some();
    let max = if has_sfu { 50 } else { st.mesh_max };
    let name = b["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| clip(n, 100))
        .unwrap_or_else(|| "Huddle".into());
    let id = new_id("vh");
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_voice_rooms(id, space, name, kind, max, post, started_by, created_by, created_at)
         VALUES (?1, ?2, ?3, 'huddle', ?4, ?5, ?6, ?6, ?7)",
        params![id, space, name, max as i64, post, account, now],
    )?;
    srv.voice
        .lock()
        .insert(id.clone(), Room::new("huddle", now));
    let d = load(s, &id, account)?;
    let starter = s.person(account)?.name;
    let card_post = post_start(srv, s, &d, &starter)?;
    if let Some(cp) = &card_post {
        s.conn().execute(
            "UPDATE srv_voice_rooms SET card_post = ?2 WHERE id = ?1",
            params![id, cp],
        )?;
    }
    let d = load(s, &id, account)?;
    Ok(snapshot(s, srv, &d, account))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct JoinB {
    /// Agreed to the room's recording notice.
    consent: bool,
    /// Join a stage as a speaker (moderators only).
    #[serde(rename = "as")]
    as_role: Option<String>,
    muted: bool,
}

fn join(srv: &Server, s: &Store, id: &str, account: &str, b: &JoinB) -> Result<(Value, Vec<Call>)> {
    let d = load(s, id, account)?;
    ensure!(d.ended_at.is_none(), "gone: this huddle has ended");
    let w = who(s, &d, account)?;
    if !w.connect {
        if w.agent {
            bail!("forbidden: this room doesn't let agents in; a moderator can let agents listen (allow_agents)");
        }
        bail!("forbidden: you can't join voice rooms in this space");
    }
    ensure!(
        !banned(s, id, account)?,
        "forbidden: you were banned from this room"
    );
    ensure!(
        !d.recording_consent || b.consent,
        "consent: this room may be recorded; join with consent: true once the person agrees"
    );
    let st = settings(s);
    let sfu = sfu(s);
    let media = media_for(&st, sfu.is_some(), &d);
    let person = s.person(account)?;
    let mut rooms = srv.voice.lock();
    let room = rooms
        .entry(id.to_string())
        .or_insert_with(|| Room::new(&d.kind, now_ms()));
    let old = room.parts.get(account).cloned();
    if old.is_none() {
        ensure!(!d.locked || w.moderate, "forbidden: the room is locked");
        ensure!(
            (room.parts.len() as u32) < d.max,
            "full: the room holds {} people",
            d.max
        );
        ensure!(
            media != "mesh" || (room.parts.len() as u32) < st.mesh_max,
            "full: more than {} people need an SFU, which the server admin can set up",
            st.mesh_max
        );
    }
    let role = match &old {
        Some(o) => o.role.clone(),
        None if w.agent => "listener".into(),
        None if d.kind == "stage" => {
            if w.moderate && b.as_role.as_deref() == Some("speaker") {
                "speaker".into()
            } else {
                "audience".into()
            }
        }
        None => "speaker".into(),
    };
    let may_talk = role == "speaker" && w.speak;
    let session = new_id("vs");
    let now = Instant::now();
    let p = Part {
        account: account.into(),
        handle: person.handle.clone(),
        name: person.name.clone(),
        role,
        muted: !may_talk || b.muted || old.as_ref().is_some_and(|o| o.server_muted),
        deafened: false,
        video: false,
        screen: false,
        speaking: false,
        hand: old.as_ref().is_some_and(|o| o.hand),
        invited: old.as_ref().is_some_and(|o| o.invited),
        server_muted: old.as_ref().is_some_and(|o| o.server_muted),
        agent: w.agent,
        joined_at: old.as_ref().map(|o| o.joined_at).unwrap_or_else(now_ms),
        session: session.clone(),
        seen: now,
        window: (now, 0),
    };
    room.parts.insert(account.into(), p.clone());
    if !room.everyone.iter().any(|(a, _)| a == account) {
        room.everyone.push((account.into(), person.name.clone()));
    }
    let after = room.emit(account, None, "joined", json!(p));
    let peers: Vec<&String> = room.parts.keys().filter(|a| *a != account).collect();
    let peers = json!(peers);
    drop(rooms);
    let mut out = json!({"session": session, "participant": p, "media": media, "peers": peers,
                         "after": after, "ice": ice(s, account)});
    if let (Some(sfu), "sfu") = (&sfu, media) {
        out["sfu"] = token_json(s, sfu.as_ref(), &grant(&d, &p, &w));
    }
    out["room"] = snapshot(s, srv, &d, account);
    Ok((out, vec![]))
}

/// Lets an account go from every room it is in (its access was limited).
/// Takes the store's lock: never call it inside `with_store`.
pub(crate) fn let_go(srv: &Server, account: &str) {
    let ids: Vec<String> = {
        let rooms = srv.voice.lock();
        rooms
            .iter()
            .filter(|(_, r)| r.parts.contains_key(account))
            .map(|(id, _)| id.clone())
            .collect()
    };
    for id in ids {
        let r = srv.with_store(|s| {
            let mut ended = None;
            {
                let mut rooms = srv.voice.lock();
                let Some(room) = rooms.get_mut(&id) else {
                    return Ok(vec![]);
                };
                room.parts.remove(account);
                room.queue.retain(|q| q != account);
                room.emit(
                    account,
                    None,
                    "left",
                    json!({"account": account, "reason": "kick"}),
                );
                if room.parts.is_empty() {
                    ended = rooms
                        .remove(&id)
                        .filter(|r| r.kind == "huddle")
                        .map(|r| (r.everyone, r.started));
                }
            }
            if let Some((everyone, started)) = ended {
                end_huddle(srv, s, &id, &everyone, started)?;
            }
            Ok(sfu(s)
                .map(|x| {
                    let (u, t, b) =
                        x.remove_participant(&format!("bf_{id}"), account, now_ms() / 1000);
                    Call(u, t, b)
                })
                .into_iter()
                .collect())
        });
        match r {
            Ok(calls) => fire(calls),
            Err(e) => crate::report!("voice: letting {account} go from {id}: {e:#}"),
        }
    }
}

fn leave(srv: &Server, s: &mut Store, id: &str, account: &str, session: &str) -> Result<Value> {
    let ended = {
        let mut rooms = srv.voice.lock();
        let Some(room) = rooms.get_mut(id) else {
            return Ok(json!({"left": false}));
        };
        part_mut(room, account, session)?;
        room.parts.remove(account);
        room.queue.retain(|q| q != account);
        room.emit(
            account,
            None,
            "left",
            json!({"account": account, "reason": "left"}),
        );
        if room.parts.is_empty() {
            rooms.remove(id).map(|r| (r.kind, r.everyone, r.started))
        } else {
            None
        }
    };
    if let Some((kind, everyone, started)) = ended {
        if kind == "huddle" {
            end_huddle(srv, s, id, &everyone, started)?;
        }
    }
    Ok(json!({"left": true}))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StateB {
    session: String,
    muted: Option<bool>,
    deafened: Option<bool>,
    video: Option<bool>,
    screen: Option<bool>,
    speaking: Option<bool>,
    hand: Option<bool>,
}

fn set_state(srv: &Server, s: &Store, id: &str, account: &str, b: &StateB) -> Result<Value> {
    let d = load(s, id, account)?;
    let w = who(s, &d, account)?;
    let limit = settings(s).signal_rate;
    let mut rooms = srv.voice.lock();
    let room = rooms
        .get_mut(id)
        .ok_or_else(|| anyhow!("gone: nobody is in this room; join it again"))?;
    let stage = room.kind == "stage";
    let p = part_mut(room, account, &b.session)?;
    rate_ok(p, limit)?;
    let speaker = p.role == "speaker";
    if let Some(m) = b.muted {
        if !m {
            ensure!(
                speaker && w.speak,
                "forbidden: you can't speak here{}",
                if stage { "; ask to speak first" } else { "" }
            );
            ensure!(!p.server_muted, "forbidden: a moderator muted you");
        }
        p.muted = m;
    }
    if let Some(x) = b.deafened {
        p.deafened = x;
        if x {
            p.muted = true;
        }
    }
    if let Some(v) = b.video {
        ensure!(
            !v || (speaker && w.video),
            "forbidden: you can't turn on video here"
        );
        p.video = v;
    }
    if let Some(v) = b.screen {
        ensure!(
            !v || (speaker && w.screen),
            "forbidden: you can't share your screen here"
        );
        p.screen = v;
    }
    if let Some(v) = b.speaking {
        p.speaking = v;
    }
    if p.muted {
        p.speaking = false;
    }
    let mut queue_changed = false;
    if let Some(h) = b.hand {
        p.hand = h;
        if stage && p.role == "audience" {
            queue_changed = true;
        }
    }
    let (hand, audience) = (p.hand, p.role == "audience");
    let out = json!(p.clone());
    if queue_changed {
        room.queue.retain(|q| q != account);
        if hand && audience {
            room.queue.push(account.into());
        }
    }
    room.state(account);
    if queue_changed {
        let q = room.queue.clone();
        room.emit(account, None, "queue", json!({"queue": q}));
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SignalB {
    session: String,
    to: String,
    #[serde(rename = "type")]
    kind: String,
    data: Value,
}

fn signal(srv: &Server, s: &Store, id: &str, account: &str, b: &SignalB) -> Result<Value> {
    ensure!(
        SIGNAL_TYPES.contains(&b.kind.as_str()),
        "invalid: type is one of {}",
        SIGNAL_TYPES.join(", ")
    );
    ensure!(
        serde_json::to_string(&b.data)?.len() <= DATA_MAX,
        "too large: a signalling message's data is at most {DATA_MAX} bytes"
    );
    let limit = settings(s).signal_rate;
    let mut rooms = srv.voice.lock();
    let room = rooms
        .get_mut(id)
        .ok_or_else(|| anyhow!("gone: nobody is in this room; join it again"))?;
    let p = part_mut(room, account, &b.session)?;
    rate_ok(p, limit)?;
    ensure!(
        b.to != account && room.parts.contains_key(&b.to),
        "invalid: {} isn't in the room",
        b.to
    );
    let seq = room.emit(account, Some(&b.to), &b.kind, b.data.clone());
    Ok(json!({"seq": seq}))
}

fn token(srv: &Server, s: &Store, id: &str, account: &str, session: &str) -> Result<Value> {
    let d = load(s, id, account)?;
    let w = who(s, &d, account)?;
    let sfu = sfu(s).context("invalid: this server has no SFU; the room is a mesh")?;
    ensure!(
        media_for(&settings(s), true, &d) == "sfu",
        "invalid: this room is a mesh"
    );
    let mut rooms = srv.voice.lock();
    let room = rooms
        .get_mut(id)
        .ok_or_else(|| anyhow!("gone: join the room first"))?;
    let p = part_mut(room, account, session)?.clone();
    drop(rooms);
    Ok(token_json(s, sfu.as_ref(), &grant(&d, &p, &w)))
}

fn moderate(srv: &Server, s: &mut Store, id: &str, actor: &str, b: &Value) -> Result<Value> {
    let d = load(s, id, actor)?;
    ensure!(
        who(s, &d, actor)?.moderate,
        "forbidden: only the room's moderators can do that"
    );
    let what = b["do"].as_str().context("invalid: do is required")?;
    let target = resolve(
        s,
        b["account"]
            .as_str()
            .context("invalid: account is required")?,
    )?;
    let mut calls = vec![];
    let sfu_room = format!("bf_{id}");
    if what == "unban" {
        s.conn().execute(
            "DELETE FROM srv_voice_bans WHERE room = ?1 AND account = ?2",
            params![id, target],
        )?;
        db::audit(s, actor, "voice_unban", &format!("{id} {target}"))?;
        return Ok(json!({"unbanned": target}));
    }
    if what == "ban" {
        s.conn().execute(
            "INSERT OR REPLACE INTO srv_voice_bans(room, account, by, at) VALUES (?1, ?2, ?3, ?4)",
            params![id, target, actor, now_ms()],
        )?;
        db::audit(s, actor, "voice_ban", &format!("{id} {target}"))?;
    }
    let mut ended = None;
    {
        let mut rooms = srv.voice.lock();
        let Some(room) = rooms.get_mut(id) else {
            ensure!(what == "ban", "invalid: {target} isn't in the room");
            return Ok(json!({"banned": target}));
        };
        let present = room.parts.contains_key(&target);
        ensure!(
            present || what == "ban",
            "invalid: {target} isn't in the room"
        );
        match what {
            "mute" | "unmute" => {
                let p = room.parts.get_mut(&target).expect("present");
                p.server_muted = what == "mute";
                if p.server_muted {
                    p.muted = true;
                    p.speaking = false;
                }
                room.state(&target);
                sfu_changed(s, &d, room, &target, &mut calls)?;
            }
            "kick" | "ban" => {
                if present {
                    room.parts.remove(&target);
                    room.queue.retain(|q| q != &target);
                    room.emit(
                        actor,
                        Some(&target),
                        "kicked",
                        json!({"reason": what, "by": actor}),
                    );
                    room.emit(
                        &target,
                        None,
                        "left",
                        json!({"account": target, "reason": what}),
                    );
                    if let Some(sfu) = sfu(s) {
                        let (u, t, b) = sfu.remove_participant(&sfu_room, &target, now_ms() / 1000);
                        calls.push(Call(u, t, b));
                    }
                }
                if room.parts.is_empty() {
                    ended = rooms
                        .remove(id)
                        .filter(|r| r.kind == "huddle")
                        .map(|r| (r.everyone, r.started));
                }
            }
            "invite" => {
                ensure!(
                    room.kind == "stage",
                    "invalid: only stages have speakers to invite"
                );
                let p = room.parts.get_mut(&target).expect("present");
                ensure!(
                    p.role == "audience",
                    "invalid: {target} is already a speaker"
                );
                ensure!(!p.agent, "forbidden: agents only listen");
                if p.hand || target == actor {
                    p.role = "speaker".into();
                    p.hand = false;
                    p.invited = false;
                    room.queue.retain(|q| q != &target);
                    room.state(&target);
                    let q = room.queue.clone();
                    room.emit(actor, None, "queue", json!({"queue": q}));
                    sfu_changed(s, &d, room, &target, &mut calls)?;
                } else {
                    p.invited = true;
                    room.state(&target);
                    room.emit(actor, Some(&target), "invited", json!({"by": actor}));
                }
            }
            "audience" => {
                ensure!(
                    room.kind == "stage",
                    "invalid: only stages have an audience"
                );
                to_audience(room, &target);
                sfu_changed(s, &d, room, &target, &mut calls)?;
            }
            _ => bail!("invalid: do is mute, unmute, kick, ban, unban, invite or audience"),
        }
    }
    if let Some((everyone, started)) = ended {
        end_huddle(srv, s, id, &everyone, started)?;
    }
    fire(calls);
    Ok(json!({"done": what, "account": target}))
}

fn to_audience(room: &mut Room, account: &str) {
    if let Some(p) = room.parts.get_mut(account) {
        p.role = "audience".into();
        p.muted = true;
        p.speaking = false;
        p.video = false;
        p.screen = false;
        p.invited = false;
        p.hand = false;
    }
    room.queue.retain(|q| q != account);
    room.state(account);
}

/// A participant's own stage moves: ask to speak, accept an invitation, step down.
fn stage(srv: &Server, s: &Store, id: &str, account: &str, b: &Value) -> Result<Value> {
    let d = load(s, id, account)?;
    ensure!(d.kind == "stage", "invalid: this room isn't a stage");
    let w = who(s, &d, account)?;
    let session = b["session"].as_str().unwrap_or("");
    let what = b["do"].as_str().context("invalid: do is required")?;
    let limit = settings(s).signal_rate;
    let mut calls = vec![];
    {
        let mut rooms = srv.voice.lock();
        let room = rooms
            .get_mut(id)
            .ok_or_else(|| anyhow!("gone: join the room first"))?;
        let p = part_mut(room, account, session)?;
        rate_ok(p, limit)?;
        match what {
            "request" | "cancel" => {
                ensure!(p.role == "audience", "invalid: you're already a speaker");
                ensure!(w.speak, "forbidden: you can't speak in this space");
                p.hand = what == "request";
                let h = p.hand;
                room.queue.retain(|q| q != account);
                if h {
                    room.queue.push(account.into());
                }
                room.state(account);
                let q = room.queue.clone();
                room.emit(account, None, "queue", json!({"queue": q}));
            }
            "accept" => {
                ensure!(p.invited, "invalid: nobody invited you to speak");
                p.role = "speaker".into();
                p.invited = false;
                p.hand = false;
                room.queue.retain(|q| q != account);
                room.state(account);
                sfu_changed(s, &d, room, account, &mut calls)?;
            }
            "decline" => {
                p.invited = false;
                room.state(account);
            }
            "audience" => {
                to_audience(room, account);
                sfu_changed(s, &d, room, account, &mut calls)?;
            }
            _ => bail!("invalid: do is request, cancel, accept, decline or audience"),
        }
    }
    fire(calls);
    let d = load(s, id, account)?;
    Ok(snapshot(s, srv, &d, account))
}

fn list(srv: &Server, s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let mut st = s.conn().prepare(&format!(
        "SELECT {} FROM srv_voice_rooms r JOIN members m ON m.space = r.space AND m.account = ?2
         WHERE r.deleted = 0 AND r.ended_at IS NULL AND (?1 IS NULL OR r.space = ?1) ORDER BY r.created_at",
        COLS.split(", ")
            .map(|c| format!("r.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))?;
    let defs: Vec<Def> = st
        .query_map(params![space, account], def_row)?
        .collect::<Result<_, _>>()?;
    // A huddle with nobody in memory ended (the server restarted).
    let live: Vec<String> = srv.voice.lock().keys().cloned().collect();
    Ok(json!(defs
        .iter()
        .filter(|d| d.kind != "huddle" || live.contains(&d.id))
        .map(|d| snapshot(s, srv, d, account))
        .collect::<Vec<_>>()))
}

fn webhook(srv: &Server, s: &mut Store, auth: &str, body: &[u8]) -> Result<Value> {
    let sfu = sfu(s).context("not found: no SFU is set up")?;
    let ev = sfu.webhook(auth, body, now_ms() / 1000)?;
    let mut n = 0;
    for r in sfu.recordings(&ev) {
        let Some(id) = r.room.strip_prefix("bf_") else {
            continue;
        };
        let d = s
            .conn()
            .query_row(
                &format!("SELECT {COLS} FROM srv_voice_rooms WHERE id = ?1"),
                [id],
                def_row,
            )
            .optional()?;
        let Some(d) = d else { continue };
        ensure!(
            r.url.starts_with("https://")
                || r.url.starts_with("s3://")
                || r.url.starts_with("gs://"),
            "invalid: a recording's location is an https, s3 or gs URL"
        );
        let new = s.conn().execute(
            "INSERT OR IGNORE INTO srv_voice_recordings(room, url, egress, at) VALUES (?1, ?2, ?3, ?4)",
            params![id, clip(&r.url, 2000), r.id, now_ms()],
        )?;
        if new == 0 {
            continue;
        }
        n += 1;
        if let Some(r2) = srv.voice.lock().get_mut(id) {
            r2.emit("", None, "recording", json!({"url": r.url}));
        }
        if let (Some(post), true) = (&d.card_post, bot_may_post(srv, s, &d.space)?) {
            let mut cx = Ctx {
                store: s,
                bot: &srv.bot,
                hook: "voice",
                space: &d.space,
                applied: vec![],
                woke: 0,
            };
            cx.apply(Op::CommentCreate {
                comment: new_id("c"),
                post: post.clone(),
                parent: None,
                body: format!("Recording of {}: {}", d.name, clip(&r.url, 2000)),
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            })?;
        }
    }
    Ok(json!({"ok": true, "recordings": n}))
}

// MARK: people of other servers

/// The space a room is in, for checking a partner's request against its
/// link (federation, spec §14.10).
pub(crate) fn room_space(s: &Store, id: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT space FROM srv_voice_rooms WHERE id = ?1 AND deleted = 0",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// One request a partner server relays for one of its people, run here
/// as the room's home exactly as that person's own request would be:
/// [`crate::perms::can`] and the room's settings decide, and SFU tokens
/// and TURN credentials are this server's. `op` is the route's name:
/// `list`, `create`, `room`, `update`, `close`, `huddle`, `join`,
/// `leave`, `state`, `signal`, `token`, `moderate`, `stage` or `poll`.
pub(crate) async fn relayed(
    srv: &Shared,
    account: &str,
    op: &str,
    room: Option<&str>,
    b: Value,
) -> Result<Value, ApiError> {
    let id = room.unwrap_or("").to_string();
    let acct = account.to_string();
    if op == "poll" {
        let (id2, a2) = (id.clone(), acct.clone());
        let d = run(srv, move |_, s| load(s, &id2, &a2)).await?;
        let session = b["session"].as_str().unwrap_or("").to_string();
        let after = b["after"].as_u64().unwrap_or(0);
        let wait = b["wait"].as_u64().unwrap_or(WAIT_MAX).min(WAIT_MAX);
        return wait_poll(srv, d, &id, &acct, &session, after, wait).await;
    }
    let op = op.to_string();
    let (out, calls) = run(srv, move |srv, s| {
        let b2 = b.clone();
        let session = b["session"].as_str().unwrap_or("").to_string();
        let plain = |v: Result<Value>| v.map(|v| (v, vec![]));
        match op.as_str() {
            "list" => plain(list(srv, s, &acct, b["space"].as_str())),
            "create" => plain(create(srv, s, &acct, &b)),
            "room" => {
                let d = load(s, &id, &acct)?;
                Ok((snapshot(s, srv, &d, &acct), vec![]))
            }
            "update" => plain(update(srv, s, &id, &acct, &b)),
            "close" => plain(close(srv, s, &id, &acct)),
            "huddle" => plain(huddle_start(srv, s, &acct, &b)),
            "join" => {
                let jb: JoinB = serde_json::from_value(b2).unwrap_or_default();
                join(srv, s, &id, &acct, &jb)
            }
            "leave" => plain(leave(srv, s, &id, &acct, &session)),
            "state" => {
                let sb: StateB = serde_json::from_value(b2).map_err(|e| anyhow!("invalid: {e}"))?;
                plain(set_state(srv, s, &id, &acct, &sb))
            }
            "signal" => {
                let sb: SignalB =
                    serde_json::from_value(b2).map_err(|e| anyhow!("invalid: {e}"))?;
                plain(signal(srv, s, &id, &acct, &sb))
            }
            "token" => plain(token(srv, s, &id, &acct, &session)),
            "moderate" => plain(moderate(srv, s, &id, &acct, &b)),
            "stage" => plain(stage(srv, s, &id, &acct, &b)),
            other => bail!("invalid: unknown voice request {other:?}"),
        }
    })
    .await?;
    fire(calls);
    Ok(out)
}

/// A long poll of one room: waits up to `wait` seconds for messages.
#[allow(clippy::too_many_arguments)]
async fn wait_poll(
    srv: &Shared,
    d: Def,
    id: &str,
    account: &str,
    session: &str,
    after: u64,
    wait: u64,
) -> Result<Value, ApiError> {
    let deadline = Instant::now() + Duration::from_secs(wait.min(WAIT_MAX));
    loop {
        let (msgs, reset, seq, live, mut rx) =
            look(srv, id, account, session, after).map_err(|e| api(e.into()))?;
        if !msgs.is_empty() || reset || Instant::now() >= deadline {
            let mut room = def_json(&d);
            room["live"] = live;
            return Ok(json!({"messages": msgs, "next": seq, "reset": reset, "room": room}));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(left, rx.changed()).await;
    }
}

// MARK: HTTP

fn api(e: ApiError) -> ApiError {
    let code = if e.1.starts_with("gone") {
        StatusCode::GONE
    } else if e.1.starts_with("full") {
        StatusCode::CONFLICT
    } else if e.1.starts_with("too large") {
        StatusCode::PAYLOAD_TOO_LARGE
    } else if e.1.starts_with("consent") {
        StatusCode::PRECONDITION_REQUIRED
    } else {
        e.0
    };
    ApiError(code, e.1)
}

async fn run<T: Send + 'static>(
    srv: &Shared,
    f: impl FnOnce(&Shared, &mut Store) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    ensure_sweeper(srv);
    let s2 = srv.clone();
    let (out, wrote) = blocking(move || {
        s2.with_store(|s| {
            let before = s.last_seq()?;
            let out = f(&s2, s)?;
            Ok((out, s.last_seq()? != before))
        })
    })
    .await
    .map_err(api)?;
    // Huddle cards and recording notes are new events: wake the long-polls.
    if wrote {
        srv.notify_pub();
    }
    Ok(out)
}

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| {
            list(srv, s, &a.account, q.space.as_deref())
        })
        .await?,
    ))
}

async fn create_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| create(srv, s, &a.account, &b)).await?,
    ))
}

async fn room_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| {
            let d = load(s, &id, &a.account)?;
            Ok(snapshot(s, srv, &d, &a.account))
        })
        .await?,
    ))
}

async fn update_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| update(srv, s, &id, &a.account, &b)).await?,
    ))
}

async fn close_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| close(srv, s, &id, &a.account)).await?,
    ))
}

async fn huddle_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| huddle_start(srv, s, &a.account, &b)).await?,
    ))
}

async fn join_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<JoinB>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let b = body.map(|Json(b)| b).unwrap_or_default();
    let (out, calls) = run(&srv, move |srv, s| join(srv, s, &id, &a.account, &b)).await?;
    fire(calls);
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SessionB {
    session: String,
}

async fn leave_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SessionB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| {
            leave(srv, s, &id, &a.account, &b.session)
        })
        .await?,
    ))
}

async fn state_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<StateB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| set_state(srv, s, &id, &a.account, &b)).await?,
    ))
}

async fn signal_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SignalB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| signal(srv, s, &id, &a.account, &b)).await?,
    ))
}

async fn token_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<SessionB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| {
            token(srv, s, &id, &a.account, &b.session)
        })
        .await?,
    ))
}

async fn moderate_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| moderate(srv, s, &id, &a.account, &b)).await?,
    ))
}

async fn stage_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| stage(srv, s, &id, &a.account, &b)).await?,
    ))
}

#[derive(Deserialize)]
struct PollQ {
    session: String,
    #[serde(default)]
    after: u64,
    #[serde(default)]
    wait: Option<u64>,
}

/// Messages, whether some were missed, the room's last seq, its live
/// state, and a receiver to wait on.
type Look = (Vec<Msg>, bool, u64, Value, watch::Receiver<u64>);

/// One look at the room for a poller: messages, or a receiver to wait on.
fn look(srv: &Server, id: &str, account: &str, session: &str, after: u64) -> Result<Look> {
    let mut rooms = srv.voice.lock();
    let room = rooms
        .get_mut(id)
        .ok_or_else(|| anyhow!("gone: the room has ended or you were let go; join it again"))?;
    part_mut(room, account, session)?;
    let (msgs, reset) = room.visible(account, after);
    Ok((msgs, reset, room.seq, room.live_json(), room.tx.subscribe()))
}

async fn poll_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PollQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (id2, acct) = (id.clone(), a.account.clone());
    let d = run(&srv, move |_, s| load(s, &id2, &acct)).await?;
    let wait = q.wait.unwrap_or(WAIT_MAX);
    Ok(Json(
        wait_poll(&srv, d, &id, &a.account, &q.session, q.after, wait).await?,
    ))
}

struct ChanBody(tokio::sync::mpsc::Receiver<Bytes>);

impl http_body::Body for ChanBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|o| o.map(|b| Ok(http_body::Frame::data(b))))
    }
}

fn sse(id: Option<u64>, event: &str, data: &Value) -> Bytes {
    let mut s = String::new();
    if let Some(i) = id {
        s.push_str(&format!("id: {i}\n"));
    }
    s.push_str(&format!("event: {event}\ndata: {data}\n\n"));
    Bytes::from(s)
}

/// The same messages as a poll, as Server-Sent Events.
async fn events_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PollQ>,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let after = h
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(q.after);
    let (id2, acct) = (id.clone(), a.account.clone());
    let d = run(&srv, move |_, s| load(s, &id2, &acct)).await?;
    // Check the session before answering 200.
    look(&srv, &id, &a.account, &q.session, after).map_err(|e| api(e.into()))?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let mut after = after;
        let mut first = true;
        loop {
            let (msgs, _, seq, live, mut rx) = match look(&srv, &id, &a.account, &q.session, after)
            {
                Ok(x) => x,
                Err(e) => {
                    let _ = tx
                        .send(sse(None, "gone", &json!({"error": e.to_string()})))
                        .await;
                    return;
                }
            };
            if first {
                let mut room = def_json(&d);
                room["live"] = live;
                if tx.send(sse(None, "room", &room)).await.is_err() {
                    return;
                }
                first = false;
            }
            for m in msgs {
                if tx
                    .send(sse(Some(m.seq), &m.kind.clone(), &json!(m)))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            after = seq;
            if tokio::time::timeout(Duration::from_secs(15), rx.changed())
                .await
                .is_err()
                && tx.send(Bytes::from_static(b": ping\n\n")).await.is_err()
            {
                return;
            }
        }
    });
    Ok((
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-cache"),
            ("x-accel-buffering", "no"),
        ],
        Body::new(ChanBody(rx)),
    )
        .into_response())
}

async fn ice_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(run(&srv, move |_, s| Ok(ice(s, &a.account))).await?))
}

async fn settings_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| {
            ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: server admins set up voice"
            );
            Ok(settings_json(srv, s))
        })
        .await?,
    ))
}

async fn set_settings_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        run(&srv, move |srv, s| set_settings(srv, s, &a.account, &b)).await?,
    ))
}

async fn webhook_route(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    let auth = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    Ok(Json(
        run(&srv, move |srv, s| webhook(srv, s, &auth, &body)).await?,
    ))
}

pub fn routes(srv: Shared) -> Router<Shared> {
    Router::new()
        .route("/v1/voice/rooms", get(list_route).post(create_route))
        .route(
            "/v1/voice/rooms/{id}",
            get(room_route).post(update_route).delete(close_route),
        )
        .route("/v1/voice/rooms/{id}/end", post(close_route))
        .route("/v1/voice/huddles", post(huddle_route))
        .route("/v1/voice/rooms/{id}/join", post(join_route))
        .route("/v1/voice/rooms/{id}/leave", post(leave_route))
        .route("/v1/voice/rooms/{id}/state", post(state_route))
        .route(
            "/v1/voice/rooms/{id}/signal",
            get(poll_route).post(signal_route),
        )
        .route("/v1/voice/rooms/{id}/events", get(events_route))
        .route("/v1/voice/rooms/{id}/token", post(token_route))
        .route("/v1/voice/rooms/{id}/moderate", post(moderate_route))
        .route("/v1/voice/rooms/{id}/stage", post(stage_route))
        .route("/v1/voice/ice", get(ice_route))
        .route("/v1/voice/sfu/webhook", post(webhook_route))
        .route(
            "/v1/admin/voice",
            get(settings_route).put(set_settings_route),
        )
        .layer(DefaultBodyLimit::max(BODY_MAX))
        // Rooms of a space another server hosts are that server's: their
        // requests are relayed there (federation, spec §14.10).
        .layer(axum::middleware::from_fn_with_state(
            srv,
            crate::federation::voice::to_home,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration_text(20_000), "under a minute");
        assert_eq!(duration_text(12 * 60_000 + 5_000), "12 min");
        assert_eq!(duration_text(65 * 60_000), "1 h 5 min");
        assert_eq!(duration_text(120 * 60_000), "2 h");
        assert_eq!(
            names_text(&["Aiko".into(), "Ken".into(), "Mai".into()]),
            "Aiko, Ken and Mai"
        );
    }

    #[test]
    fn log_visibility_and_reset() {
        let mut r = Room::new("voice", 0);
        r.emit("a", Some("b"), "offer", json!({"sdp": "x"}));
        r.emit("a", Some("c"), "offer", json!({"sdp": "y"}));
        r.emit("a", None, "state", json!({}));
        let (m, reset) = r.visible("b", 0);
        assert!(!reset);
        assert_eq!(m.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![1, 3]);
        for _ in 0..LOG_MAX + 5 {
            r.emit("a", None, "state", json!({}));
        }
        assert!(r.visible("b", 2).1);
    }
}
