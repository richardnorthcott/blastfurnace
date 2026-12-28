// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Federation over other networks than the internet, for servers that can't
//! reach each other over it (spec §18). Off until an admin turns it on.
//!
//! A request goes this way when the direct attempt, and the hub's relay
//! where that is in use, have failed. Two servers first open a post-quantum
//! session with their pinned federation keys ([`blastfurnace_proto::mesh`]);
//! requests and answers are sealed in it. Each network has a separate
//! program, a [`carrier`], that is only ever given sealed bytes. Reticulum's
//! is the first.
//!
//! Sessions belong to two servers, not to a carrier: an answer may come
//! back another way than its request went. So a network that only sends,
//! and another that only receives, make a pair.
//!
//! Text and small events travel. Files, voice and avatars wait for a
//! direct connection.

mod carrier;
pub mod routes;

use crate::federation::{self as fed, Peer};
use crate::{db, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Body;
use blastfurnace_engine::Store;
use blastfurnace_proto::federation::{normalize_domain, valid_domain};
use blastfurnace_proto::mesh::{self as wire, Card, Pending, Session};
use blastfurnace_proto::{now_ms, PublicDeviceKey};
use carrier::{Limits, Way};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch, Semaphore};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mesh_peers(
    domain TEXT PRIMARY KEY,
    card TEXT NOT NULL,
    at INTEGER NOT NULL,
    checked_at INTEGER NOT NULL DEFAULT 0,
    down_at INTEGER NOT NULL DEFAULT 0,
    used_at INTEGER NOT NULL DEFAULT 0,
    via TEXT NOT NULL DEFAULT ''
);
"#;

/// The largest sealed message given to a carrier, whatever it can take.
const MAX_MESSAGE: usize = 1 << 20;
/// The largest message once unpacked.
const MAX_UNPACKED: usize = 16 * 1024 * 1024;
/// After the ordinary ways fail, go straight to a carrier for this long.
const DOWN_MS: i64 = 10 * 60 * 1000;
/// A space shows a carrier's name while its peer was reached so recently.
const VIA_MS: i64 = 24 * 3600 * 1000;
/// Ask linked servers for their card again this often.
const CARD_EVERY_MS: i64 = 6 * 3600 * 1000;
/// A session is replaced after this long, so old keys go.
const SESSION_LIFE: Duration = Duration::from_secs(24 * 3600);
/// Sessions kept with one server: both sides may open one at once.
const SESSIONS: usize = 4;
/// A hello without a welcome is forgotten after this long.
const HELLO_LIFE: Duration = Duration::from_secs(2 * 3600);
/// The way to other servers may still be opening for so long after a start.
const SETTLING: Duration = Duration::from_secs(10 * 60);
/// Hellos looked at in a minute, from anyone. Each costs a signature.
const HELLOS_PER_MINUTE: usize = 30;
/// A carrier that a message was lost on is tried last for so long.
const DOUBT: Duration = Duration::from_secs(10 * 60);
const NEW_HERE: &str =
    "a new address can take some minutes until others find it, so try again later";
const TOO_LARGE: &str = "too large for this network; it waits for a direct connection";
/// The most carriers in the settings, and the size of one's options.
const MAX_CARRIERS: usize = wire::MAX_ADDRESSES;
const MAX_OPTIONS: usize = 8 * 1024;
/// Requests from other servers handled at a time.
const AT_ONCE: usize = 8;

// MARK: settings

/// The admin's settings. Everything is off by default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub carriers: BTreeMap<String, Chosen>,
}

/// The settings of one carrier.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Chosen {
    #[serde(default)]
    pub enabled: bool,
    /// What the carrier's own description lists. Only it knows what they
    /// mean, and it checks them when it starts.
    #[serde(default)]
    pub options: Map<String, Value>,
}

impl Settings {
    /// Whether any carrier is turned on.
    fn on(&self) -> bool {
        self.carriers.values().any(|c| c.enabled)
    }
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("mesh_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

/// Change one carrier's settings: `{enabled?, options?}`. An option that
/// isn't named stays as it is, and `null` takes one away.
pub fn update_settings(srv: &Server, name: &str, b: &Value, by: &str) -> Result<()> {
    ensure!(carrier::valid_name(name), "invalid: not a carrier's name");
    if b.get("enabled").and_then(Value::as_bool) != Some(false) {
        crate::hosting::refuse("a carrier (another program)")?;
    }
    srv.with_store(|s| {
        let mut st = settings(s);
        ensure!(
            st.carriers.contains_key(name) || st.carriers.len() < MAX_CARRIERS,
            "invalid: at most {MAX_CARRIERS} carriers"
        );
        let c = st.carriers.entry(name.to_string()).or_default();
        if let Some(on) = b.get("enabled").and_then(Value::as_bool) {
            c.enabled = on;
        }
        let mut changed = vec![];
        if let Some(v) = b.get("options").filter(|v| !v.is_null()) {
            let v = v.as_object().context("invalid: options is an object")?;
            for (k, v) in v {
                changed.push(k.as_str());
                if v.is_null() {
                    c.options.remove(k);
                } else {
                    c.options.insert(k.clone(), v.clone());
                }
            }
            ensure!(
                serde_json::to_vec(&c.options)?.len() <= MAX_OPTIONS,
                "invalid: the options are too large"
            );
        }
        if c.enabled {
            let f = fed::settings(s);
            ensure!(
                f.enabled && valid_domain(&f.domain),
                "invalid: turn federation on first (federation_settings)"
            );
        }
        // Names of options only: their values may be secret.
        let what = format!(
            "{name} enabled={} options changed: {}",
            c.enabled,
            changed.join(",")
        );
        if !c.enabled && c.options.is_empty() {
            st.carriers.remove(name);
        }
        s.meta_set("mesh_settings", &serde_json::to_string(&st)?)?;
        db::audit(s, by, "carrier_settings", &what)
    })?;
    srv.mesh.changed.send_replace(());
    Ok(())
}

// MARK: live state

/// What goes on over the carriers now, for one server.
pub struct Mesh {
    live: Mutex<Live>,
    /// The settings changed.
    changed: watch::Sender<()>,
    /// What a carrier needs was found when someone asked.
    found: watch::Sender<()>,
    /// A session opened.
    opened: watch::Sender<()>,
    room: Arc<Semaphore>,
    /// For a server without a data folder.
    scratch: u64,
}

impl Default for Mesh {
    fn default() -> Self {
        Mesh {
            live: Mutex::default(),
            changed: watch::channel(()).0,
            found: watch::channel(()).0,
            opened: watch::channel(()).0,
            room: Arc::new(Semaphore::new(AT_ONCE)),
            scratch: rand::random(),
        }
    }
}

struct Open {
    session: Session,
    since: Instant,
    /// The other side has shown that it has the keys too.
    proven: bool,
    /// Requests in a row that got no answer.
    silent: u32,
}

#[derive(Default)]
struct Backoff {
    fails: u32,
    until: Option<Instant>,
}

type Answer = (u16, Vec<u8>);

#[derive(Default)]
struct Live {
    running: HashMap<String, carrier::Running>,
    /// When a carrier last started.
    since: Option<Instant>,
    found: HashMap<String, (Instant, carrier::Found)>,
    errors: HashMap<String, String>,
    /// Where this server receives. An address stays while its carrier is
    /// started again.
    addresses: BTreeMap<String, String>,
    card: Option<(String, Instant, Card)>,
    /// When a message to a server was lost on a carrier.
    lost: HashMap<(String, String), Instant>,
    sessions: Vec<Open>,
    pending: Vec<(Pending, Instant)>,
    /// Hellos answered, so that each is answered once.
    answered: HashMap<[u8; 32], i64>,
    hellos: Vec<Instant>,
    waiting: HashMap<u32, (String, oneshot::Sender<Answer>)>,
    backoff: HashMap<String, Backoff>,
    busy: HashSet<String>,
    counts: Counts,
}

#[derive(Default, Clone, Serialize)]
struct Counts {
    sent: u64,
    received: u64,
    refused: u64,
    bytes_sent: u64,
    bytes_received: u64,
}

impl Mesh {
    /// Where a carrier may keep files of its own.
    fn dir(&self, data: Option<&std::path::Path>) -> std::path::PathBuf {
        match data {
            Some(d) => std::path::absolute(d)
                .unwrap_or_else(|_| d.into())
                .join("carriers"),
            None => {
                std::env::temp_dir().join(format!("blastfurnace-carriers-{:016x}", self.scratch))
            }
        }
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Claim a link for one round of replication; it is let go when the
    /// answer is dropped.
    pub fn claim(srv: &Shared, link: &str) -> Option<Claim> {
        srv.mesh
            .live()
            .busy
            .insert(link.to_string())
            .then(|| Claim {
                srv: srv.clone(),
                link: link.to_string(),
            })
    }
}

impl Live {
    /// Whether a carrier started a short while ago.
    fn settling(&self) -> bool {
        self.since.is_some_and(|t| t.elapsed() < SETTLING)
    }

    fn limits(&self) -> HashMap<String, Limits> {
        self.running
            .iter()
            .map(|(n, r)| (n.clone(), r.limits.clone()))
            .collect()
    }

    /// The ways a message can take to a server, likeliest first.
    fn ways(&mut self, card: &Card, len: usize) -> Vec<Way> {
        self.lost.retain(|_, t| t.elapsed() < DOUBT);
        let mut out = carrier::ways(&self.limits(), card, len);
        out.sort_by_key(|(n, _)| self.lost.contains_key(&(card.domain.clone(), n.clone())));
        out
    }
}

pub struct Claim {
    srv: Shared,
    link: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.srv.mesh.live().busy.remove(&self.link);
    }
}

tokio::task_local! {
    static SENDER: String;
    static PATIENT: ();
}

/// The server whose request, taken from a session, is being handled.
pub fn sender() -> Option<String> {
    SENDER.try_with(Clone::clone).ok()
}

/// Run background work, which may wait long for an answer.
pub async fn patiently<F: std::future::Future>(f: F) -> F::Output {
    PATIENT.scope((), f).await
}

/// The longest wait for a message of `len` bytes and its answer: people wait
/// less than background work does.
fn patience(l: &Limits, len: usize) -> Duration {
    // There and back, for the session and for the message.
    let way = l.takes(len) + l.takes(wire::OVERHEAD) + 2 * l.takes(6 * 1024);
    if PATIENT.try_with(|_| ()).is_ok() {
        return Duration::from_secs(if l.slow() { 600 } else { 180 }) + way;
    }
    let base = Duration::from_secs(if l.slow() { 120 } else { 45 });
    // Clients give up after 200 seconds.
    (base + way).min(Duration::from_secs(180))
}

// MARK: other servers

fn card_of(s: &Store, domain: &str) -> Result<Option<Card>> {
    let c: Option<String> = s
        .conn()
        .query_row(
            "SELECT card FROM mesh_peers WHERE domain = ?1",
            [domain],
            |r| r.get(0),
        )
        .optional()?;
    Ok(c.and_then(|c| serde_json::from_str(&c).ok()))
}

/// Keep a peer's card: signed by the key pinned for its domain, and not
/// older than the one held.
fn keep(s: &Store, c: &Card) -> Result<()> {
    let k = c.verify()?;
    let p = fed::pinned(s, &c.domain)?
        .with_context(|| format!("forbidden: {} has no link with this server", c.domain))?;
    ensure!(
        p.key == k.to_b64(),
        "forbidden: the card isn't signed with {}'s pinned key",
        c.domain
    );
    ensure!(
        c.at <= now_ms() + wire::MAX_SKEW_MS,
        "invalid: the card is dated in the future"
    );
    s.conn().execute(
        "INSERT INTO mesh_peers(domain, card, at) VALUES (?1, ?2, ?3)
         ON CONFLICT(domain) DO UPDATE SET card = ?2, at = ?3 WHERE at <= ?3",
        params![c.domain, serde_json::to_string(c)?, c.at],
    )?;
    Ok(())
}

/// This server's card, when a carrier that receives is on and running.
pub fn card(srv: &Server, s: &Store) -> Option<Card> {
    let f = fed::settings(s);
    if !f.enabled || !valid_domain(&f.domain) || f.url.is_empty() {
        return None;
    }
    let k = fed::key(s).ok()?;
    let mut addresses = srv.mesh.live().addresses.clone();
    let on = settings(s).carriers;
    addresses.retain(|n, _| on.get(n).is_some_and(|c| c.enabled));
    if addresses.is_empty() {
        return None;
    }
    let about = json!([f.domain, f.url, k.public().to_b64(), addresses]).to_string();
    match &srv.mesh.live().card {
        // Signing takes a while, and anyone may ask.
        Some((a, t, c)) if *a == about && t.elapsed() < Duration::from_secs(12 * 3600) => {
            return Some(c.clone())
        }
        _ => {}
    }
    let seed = crate::hub::relay_seed(s).ok()?;
    let c = Card {
        v: 1,
        domain: f.domain.clone(),
        url: f.url.trim_end_matches('/').to_string(),
        key: String::new(),
        addresses,
        relay_key: blastfurnace_proto::hub::relay_public(&seed).ok()?,
        at: now_ms(),
        sig: String::new(),
    }
    .sign(&k);
    srv.mesh.live().card = Some((about, Instant::now(), c.clone()));
    Some(c)
}

/// Add a server by the card its admin handed over: how two servers that
/// never met on the internet begin. Its key is pinned, so the admins must
/// compare the fingerprint this answers.
pub fn add_peer(srv: &Server, card: &Value, by: &str) -> Result<Value> {
    let c: Card = serde_json::from_value(card.clone()).context("invalid: not a contact card")?;
    let k = c.verify()?;
    ensure!(
        normalize_domain(&c.domain) == c.domain && fed::url_ok(&c.url),
        "invalid: the card's address must be https"
    );
    let key_id = blastfurnace_proto::federation::key_id(&k);
    let known = srv.with_store(|s| {
        ensure!(
            c.domain != fed::settings(s).domain,
            "invalid: that's this server's own card"
        );
        ensure!(
            !fed::blocked(s, "domain", &c.domain)? && !fed::blocked(s, "key", &key_id)?,
            "forbidden: blocked"
        );
        let known = fed::pinned(s, &c.domain)?.is_some();
        if !known {
            fed::pin(
                s,
                &Peer {
                    domain: c.domain.clone(),
                    url: c.url.clone(),
                    key: c.key.clone(),
                    key_id: key_id.clone(),
                    company: None,
                    verified: false,
                    rotations: vec![],
                },
            )?;
        }
        keep(s, &c)?;
        db::audit(
            s,
            by,
            "carrier_peer",
            &format!("{} {} {key_id}", c.domain, json!(c.addresses)),
        )?;
        Ok(known)
    })?;
    srv.mesh.live().backoff.remove(&c.domain);
    Ok(
        json!({"domain": c.domain, "addresses": c.addresses, "key_id": key_id,
              "fingerprint": k.fingerprint(), "known": known}),
    )
}

/// Ask a linked server for its card over the internet.
async fn fetch_card(srv: &Shared, domain: &str) -> Result<()> {
    let p = srv
        .with_store(|s| {
            s.conn().execute(
                "UPDATE mesh_peers SET checked_at = ?2 WHERE domain = ?1",
                params![domain, now_ms()],
            )?;
            fed::pinned(s, domain)
        })?
        .context("not found")?;
    let (_, f) = fed::probe(srv, &p.url).await?;
    let c: Card = serde_json::from_value(f["carriers"].clone())
        .context("not found: that server has no carrier on")?;
    ensure!(c.domain == domain, "invalid: a card for another server");
    srv.with_store(|s| keep(s, &c))
}

/// Discovery's last resort: a server known by its card.
pub fn discover(s: &Store, domain: &str) -> Result<Option<Peer>> {
    if !settings(s).on() || card_of(s, domain)?.is_none() {
        return Ok(None);
    }
    fed::pinned(s, domain)
}

fn peer_at(s: &Store, url: &str) -> Result<Option<String>> {
    crate::hub::peer_of_url(s, url)
}

/// Whether requests to this server go over a carrier first: the ordinary
/// ways failed a short while ago.
pub fn prefers(s: &Store, domain: &str) -> bool {
    settings(s).on()
        && s.conn()
            .query_row(
                "SELECT down_at > ?2 FROM mesh_peers WHERE domain = ?1",
                params![domain, now_ms() - DOWN_MS],
                |r| r.get(0),
            )
            .unwrap_or(false)
}

pub fn prefers_url(s: &Store, url: &str) -> bool {
    matches!(peer_at(s, url), Ok(Some(d)) if prefers(s, &d))
}

/// The carrier a server was last reached over, in the last day.
pub fn via(s: &Store, domain: &str) -> Option<String> {
    s.conn()
        .query_row(
            "SELECT via FROM mesh_peers WHERE domain = ?1 AND used_at > ?2 AND via != ''",
            params![domain, now_ms() - VIA_MS],
            |r| r.get(0),
        )
        .ok()
}

fn used(s: &Store, domain: &str, via: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE mesh_peers SET used_at = ?2, via = ?3 WHERE domain = ?1",
        params![domain, now_ms(), via],
    )?;
    Ok(())
}

/// The ordinary ways to a server failed, and a carrier is used instead.
fn down(s: &Store, domain: &str, is: bool) -> Result<()> {
    s.conn().execute(
        "UPDATE mesh_peers SET down_at = ?2 WHERE domain = ?1 AND down_at != ?2",
        params![domain, if is { now_ms() } else { 0 }],
    )?;
    Ok(())
}

pub fn reached_directly(s: &Store, url: &str) {
    if let Ok(Some(d)) = peer_at(s, url) {
        let _ = down(s, &d, false);
    }
}

/// How much one request may carry over a carrier.
#[derive(Debug, Clone, Copy)]
pub struct Batch {
    pub entries: i64,
    pub bytes: usize,
    /// How often to ask the host for what is new.
    pub pull_every_ms: i64,
}

fn batch(l: &Limits) -> Batch {
    // What is counted is packed smaller, but signatures don't pack at all.
    let bytes = |n: usize| n.min(l.max / 4 * 3);
    if l.slow() {
        Batch {
            entries: 3,
            bytes: bytes(24 * 1024),
            pull_every_ms: 30 * 60 * 1000,
        }
    } else {
        Batch {
            entries: 50,
            bytes: bytes(768 * 1024),
            pull_every_ms: 2 * 60 * 1000,
        }
    }
}

/// The limits of the best carrier to a server, of those that run
/// ([`carrier::note_running`]).
fn best(s: &Store, domain: &str) -> Limits {
    let running = s.meta_get("mesh_running").ok().flatten();
    let mut running: HashMap<String, Limits> = running
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let card = card_of(s, domain).ok().flatten();
    let way = card.and_then(|c| carrier::ways(&running, &c, 0).into_iter().next());
    way.and_then(|(n, _)| running.remove(&n))
        .unwrap_or_default()
}

/// The batch for a server that was last reached over a carrier, and not
/// directly since.
pub fn batch_for(s: &Store, domain: &str) -> Option<Batch> {
    let here = settings(s).on()
        && s.conn()
            .query_row(
                "SELECT down_at > 0 FROM mesh_peers WHERE domain = ?1",
                [domain],
                |r| r.get(0),
            )
            .unwrap_or(false);
    here.then(|| batch(&best(s, domain)))
}

/// The batch for the request being handled, when it came over a carrier.
pub fn batch_here(s: &Store) -> Option<Batch> {
    sender().map(|d| batch(&best(s, &d)))
}

/// How many of `items` fit a batch: at least one, so that each is tried.
pub fn fit<T: Serialize>(items: &[T], b: Batch) -> usize {
    let mut left = b.bytes;
    let mut n = 0;
    for i in items.iter().take(b.entries as usize) {
        let size = serde_json::to_vec(i).map(|v| v.len()).unwrap_or(0);
        if n > 0 && size > left {
            break;
        }
        left = left.saturating_sub(size);
        n += 1;
    }
    n
}

/// Federation requests that go over a carrier; the rest wait.
fn carried(method: &str, path: &str) -> bool {
    if path.contains("..") || path.contains("//") || path.contains('#') || path.contains('%') {
        return false;
    }
    let p = path.split('?').next().unwrap_or("");
    let Some(p) = p.strip_prefix("/v1/federation/") else {
        return false;
    };
    match method {
        "POST" => matches!(
            p,
            "invites" | "accept" | "decline" | "events" | "push" | "link"
        ),
        "GET" => p
            .strip_prefix("spaces/")
            .and_then(|r| r.strip_suffix("/events"))
            .is_some_and(|id| !id.is_empty() && !id.contains('/')),
        _ => false,
    }
}

// MARK: messages

/// What is sealed in a session: a request, or the answer to one.
#[derive(Serialize, Deserialize)]
struct Message<'a> {
    /// A request's number, or the one answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    a: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    m: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    s: Option<u16>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    b: Option<&'a RawValue>,
}

fn pack(m: &Message) -> Result<Vec<u8>> {
    Ok(miniz_oxide::deflate::compress_to_vec(
        &serde_json::to_vec(m)?,
        9,
    ))
}

fn unpack(b: &[u8]) -> Result<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_with_limit(b, MAX_UNPACKED)
        .map_err(|_| anyhow!("invalid: a mesh message that doesn't unpack"))
}

fn raw(body: &[u8]) -> Option<&RawValue> {
    serde_json::from_slice(body).ok()
}

/// Send a sealed message the best way there is, and the next when that
/// fails. Answers with the carrier once it has done its part: the other
/// side has the message, or a network that can't tell has taken it.
async fn pass_on(srv: &Shared, card: &Card, sealed: &[u8], patience: Duration) -> Result<String> {
    let until = Instant::now() + patience;
    let ways = {
        let mut l = srv.mesh.live();
        let ways = l.ways(card, sealed.len());
        ensure!(
            !ways.is_empty() || l.ways(card, 0).is_empty(),
            "offline: {TOO_LARGE}"
        );
        ways
    };
    let mut failed = anyhow!("offline: no carrier that reaches {} runs", card.domain);
    let last = ways.len().saturating_sub(1);
    for (i, (name, address)) in ways.into_iter().enumerate() {
        let left = until.saturating_duration_since(Instant::now());
        let left = if i < last { left / 2 } else { left };
        let done = {
            let mut l = srv.mesh.live();
            l.counts.bytes_sent += sealed.len() as u64;
            let r = l.running.get_mut(&name);
            r.context("offline: the carrier ended")
                .and_then(|r| r.send(&address, sealed))
        };
        failed = match done {
            Err(e) => e,
            Ok(done) => match tokio::time::timeout(left, done).await {
                Ok(Ok(Ok(()))) => return Ok(name),
                Ok(Ok(Err(why))) => anyhow!("offline: {why}"),
                _ => anyhow!("offline: no answer over {name}"),
            },
        };
        lost(srv, &card.domain, &name);
    }
    Err(failed)
}

/// Try another carrier first from now on, if there is one.
fn lost(srv: &Shared, domain: &str, carrier: &str) {
    let k = (domain.to_string(), carrier.to_string());
    srv.mesh.live().lost.insert(k, Instant::now());
}

/// The newest session with a server that may be used for sending.
fn usable<'a>(l: &'a mut Live, domain: &str) -> Option<&'a mut Open> {
    l.sessions
        .retain(|o| o.since.elapsed() < SESSION_LIFE + HELLO_LIFE);
    l.sessions.iter_mut().rev().find(|o| {
        o.session.peer == domain
            && o.proven
            && o.silent == 0
            && !o.session.spent()
            && o.since.elapsed() < SESSION_LIFE
    })
}

fn add_session(l: &mut Live, session: Session, proven: bool) {
    let peer = session.peer.clone();
    l.sessions.push(Open {
        session,
        since: Instant::now(),
        proven,
        silent: 0,
    });
    // Unproven ones go first: a hello someone recorded and sent again must
    // not push out a session in use.
    while l.sessions.iter().filter(|o| o.session.peer == peer).count() > SESSIONS {
        let mine = |o: &Open| o.session.peer == peer;
        let last = l.sessions.len() - 1;
        let i = l.sessions[..last]
            .iter()
            .position(|o| mine(o) && !o.proven)
            .or_else(|| l.sessions.iter().position(mine))
            .unwrap_or(0);
        l.sessions.remove(i);
    }
}

/// Make sure a session with a server is open, within `patience`.
async fn open(srv: &Shared, card: &Card, patience: Duration) -> Result<()> {
    let until = tokio::time::Instant::now() + patience;
    let mut opened = srv.mesh.opened.subscribe();
    let blob = {
        let (k, me) = srv.with_store(|s| Ok((fed::key(s)?, fed::settings(s).domain)))?;
        let mut l = srv.mesh.live();
        if usable(&mut l, &card.domain).is_some() {
            return Ok(());
        }
        l.pending.retain(|(_, t)| t.elapsed() < HELLO_LIFE);
        // One hello at a time; others wait for its welcome.
        if l.pending.iter().any(|(p, _)| p.peer() == card.domain) {
            None
        } else {
            let (p, blob) = wire::hello(&k, &me, &card.domain, &card.relay_key, now_ms())?;
            let sid = p.sid();
            l.pending.push((p, Instant::now()));
            Some((sid, blob))
        }
    };
    let mut way = None;
    if let Some((sid, blob)) = blob {
        match pass_on(srv, card, &blob, patience).await {
            Ok(w) => way = Some(w),
            Err(e) => {
                srv.mesh.live().pending.retain(|(p, _)| p.sid() != sid);
                return Err(e);
            }
        }
    }
    loop {
        if usable(&mut srv.mesh.live(), &card.domain).is_some() {
            return Ok(());
        }
        if tokio::time::timeout_at(until, opened.changed())
            .await
            .is_err()
        {
            // The welcome may still come over a slow link; the next try
            // finds the session open, or asks again.
            let mut l = srv.mesh.live();
            let limits = way.as_ref().and_then(|w| l.running.get(w));
            let late = limits.map_or(patience, |r| 2 * r.limits.takes(6 * 1024));
            let keep = patience * 2 + late;
            l.pending
                .retain(|(p, t)| p.peer() != card.domain || t.elapsed() < keep);
            drop(l);
            if let Some(w) = &way {
                lost(srv, &card.domain, w);
            }
            bail!("offline: {} hasn't answered", card.domain);
        }
    }
}

/// Send a federation request over a carrier. Answers `None` when that way
/// isn't open: no carrier that reaches the peer runs here, or the request is
/// one that waits for a direct connection.
pub async fn send(
    srv: &Shared,
    peer_url: &str,
    method: &str,
    path: &str,
    bytes: &[u8],
) -> Result<Option<Value>> {
    let Some((domain, card, limits)) = srv.with_store(|s| {
        if srv.mesh.live().running.is_empty() {
            return Ok(None);
        }
        let Some(d) = peer_at(s, peer_url)? else {
            return Ok(None);
        };
        let Some(c) = card_of(s, &d)? else {
            return Ok(None);
        };
        let limits = {
            let mut l = srv.mesh.live();
            let way = l.ways(&c, 0).into_iter().next();
            way.and_then(|(n, _)| Some(l.running.get(&n)?.limits.clone()))
        };
        let Some(limits) = limits else {
            return Ok(None);
        };
        if !carried(method, path) {
            // The peer is away all the same: what does travel goes this
            // way now, without waiting for this.
            if !prefers(s, &d) {
                down(s, &d, true)?;
            }
            return Ok(None);
        }
        Ok(Some((d, c, limits)))
    })?
    else {
        return Ok(None);
    };
    {
        let l = srv.mesh.live();
        if let Some(u) = l.backoff.get(&domain).and_then(|b| b.until) {
            ensure!(
                u <= Instant::now(),
                "offline: {domain} didn't answer; {}",
                if l.settling() {
                    NEW_HERE
                } else {
                    "it is tried again soon"
                }
            );
        }
    }
    let patience = patience(&limits, bytes.len());
    let mut out = exchange(srv, &card, method, path, bytes, patience).await;
    let why = out.as_ref().err().map(|e| e.to_string());
    if why.as_ref().is_some_and(|e| e.contains(TOO_LARGE)) {
        // Smaller batches from now on ([`batch_for`]).
        srv.with_store(|s| down(s, &domain, true))?;
    } else if why.is_some_and(|e| e.starts_with("offline: ")) {
        let mut l = srv.mesh.live();
        let new = l.settling();
        let b = l.backoff.entry(domain).or_default();
        b.fails += 1;
        // A new address may take a network some minutes to make known, as
        // Reticulum's does: soon after a start, ask again quickly.
        let wait = if new {
            15
        } else {
            (30u64 << b.fails.min(7)).min(1800)
        };
        b.until = Some(Instant::now() + Duration::from_secs(wait));
        if new {
            out = out.map_err(|e| anyhow!("{e}; {NEW_HERE}"));
        }
    } else {
        srv.with_store(|s| {
            // Not again each time, or the direct way is never tried again.
            if !prefers(s, &domain) {
                down(s, &domain, true)?;
            }
            match &out {
                Ok((_, via)) => used(s, &domain, via),
                Err(_) => Ok(()),
            }
        })?;
        let mut l = srv.mesh.live();
        l.backoff.remove(&domain);
        l.counts.sent += 1;
    }
    let ((status, body), _) = out?;
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Ok(Some(v));
    }
    let msg = v["error"].as_str().unwrap_or("refused");
    match status {
        429 => bail!("slow down: {msg}"),
        500.. => bail!("offline: {msg}"),
        _ => bail!("{msg}"),
    }
}

async fn exchange(
    srv: &Shared,
    card: &Card,
    method: &str,
    path: &str,
    bytes: &[u8],
    patience: Duration,
) -> Result<(Answer, String)> {
    let until = Instant::now() + patience;
    let left = || until.saturating_duration_since(Instant::now());
    let id: u32 = rand::random();
    let packed = pack(&Message {
        r: Some(id),
        a: None,
        m: Some(method.into()),
        p: Some(path.into()),
        s: None,
        b: raw(bytes),
    })?;
    ensure!(fits(srv, card, &packed), "offline: {TOO_LARGE}");
    open(srv, card, left()).await?;
    let (tx, rx) = oneshot::channel();
    let (sid, sealed) = {
        let mut l = srv.mesh.live();
        let o = usable(&mut l, &card.domain).context("offline: the session closed")?;
        let out = (o.session.sid(), o.session.seal(&packed)?);
        l.waiting.insert(id, (card.domain.clone(), tx));
        out
    };
    let out = async {
        let via = pass_on(srv, card, &sealed, left()).await?;
        match tokio::time::timeout(left(), rx).await {
            Ok(Ok(a)) => Ok((a, via)),
            _ => {
                lost(srv, &card.domain, &via);
                bail!("offline: {} hasn't answered over {via}", card.domain)
            }
        }
    }
    .await;
    let mut l = srv.mesh.live();
    l.waiting.remove(&id);
    if let Some(o) = l.sessions.iter_mut().find(|o| o.session.sid() == sid) {
        // A server that restarted has lost its sessions and can't say so.
        o.silent = if out.is_ok() { 0 } else { o.silent + 1 };
    }
    out
}

/// Whether a packed message, once sealed, can go to a server at all.
fn fits(srv: &Shared, card: &Card, packed: &[u8]) -> bool {
    let len = packed.len() + wire::OVERHEAD;
    let mut l = srv.mesh.live();
    !l.ways(card, len).is_empty() || l.ways(card, 0).is_empty()
}

/// Take one message from the network. Nothing about it is trusted yet.
async fn take(srv: &Shared, blob: Vec<u8>) -> Result<()> {
    srv.mesh.live().counts.bytes_received += blob.len() as u64;
    match blob.first() {
        Some(&wire::HELLO) => take_hello(srv, &blob).await,
        Some(&wire::WELCOME) => {
            let sid = wire::sid_of(&blob).context("invalid: short")?;
            let peer = {
                let l = srv.mesh.live();
                let p = l.pending.iter().find(|(p, _)| p.sid() == sid);
                p.context("invalid: a welcome nobody waits for")?
                    .0
                    .peer()
                    .to_string()
            };
            let key = srv.with_store(|s| may(s, &peer))?;
            let mut l = srv.mesh.live();
            let i = l
                .pending
                .iter()
                .position(|(p, _)| p.sid() == sid)
                .context("invalid: a welcome nobody waits for")?;
            let session = l.pending[i].0.finish(&key, &blob)?;
            l.pending.remove(i);
            add_session(&mut l, session, true);
            drop(l);
            srv.mesh.opened.send_replace(());
            Ok(())
        }
        Some(&wire::DATA) => {
            let sid = wire::sid_of(&blob).context("invalid: short")?;
            let (peer, packed) = {
                let mut l = srv.mesh.live();
                let o = l
                    .sessions
                    .iter_mut()
                    .find(|o| o.session.sid() == sid)
                    .context("invalid: a message of a session that isn't open here")?;
                let p = o.session.open(&blob)?;
                o.proven = true;
                let peer = o.session.peer.clone();
                // It hears us and we hear it.
                l.backoff.remove(&peer);
                (peer, p)
            };
            srv.mesh.opened.send_replace(());
            srv.with_store(|s| may(s, &peer))?;
            let text = unpack(&packed)?;
            let m: Message =
                serde_json::from_slice(&text).context("invalid: a strange mesh message")?;
            if let Some(id) = m.a {
                let mut l = srv.mesh.live();
                if l.waiting.get(&id).is_some_and(|(d, _)| *d == peer) {
                    if let Some((_, tx)) = l.waiting.remove(&id) {
                        let body = m.b.map(|b| b.get().as_bytes().to_vec());
                        let _ = tx.send((m.s.unwrap_or(500), body.unwrap_or_default()));
                    }
                }
                return Ok(());
            }
            let (Some(id), Some(method), Some(path)) = (m.r, m.m, m.p) else {
                bail!("invalid: a strange mesh message");
            };
            let body = m.b.map(|b| b.get().as_bytes().to_vec()).unwrap_or_default();
            answer(srv, &peer, id, &method, &path, body).await
        }
        _ => bail!("invalid: not a mesh message"),
    }
}

/// The pinned key of a server that may talk to us.
fn may(s: &Store, domain: &str) -> Result<PublicDeviceKey> {
    ensure!(fed::settings(s).enabled, "forbidden: federation is off");
    let p = fed::pinned(s, domain)?
        .with_context(|| format!("forbidden: {domain} has no link with this server"))?;
    ensure!(
        !fed::blocked(s, "domain", domain)? && !fed::blocked(s, "key", &p.key_id)?,
        "forbidden: blocked"
    );
    PublicDeviceKey::from_b64(&p.key)
}

async fn take_hello(srv: &Shared, blob: &[u8]) -> Result<()> {
    {
        let mut l = srv.mesh.live();
        l.hellos.retain(|t| t.elapsed() < Duration::from_secs(60));
        ensure!(
            l.hellos.len() < HELLOS_PER_MINUTE,
            "slow down: too many hellos"
        );
        l.hellos.push(Instant::now());
    }
    let (seed, me, k) = srv.with_store(|s| {
        Ok((
            crate::hub::relay_seed(s)?,
            fed::settings(s).domain,
            fed::key(s)?,
        ))
    })?;
    let now = now_ms();
    let hello = wire::open_hello(&seed, &me, blob, now)?;
    let (id, at, from) = (hello.id, hello.at, hello.from.clone());
    let key = srv.with_store(|s| may(s, &from))?;
    // Its signature first: nobody makes us fetch a card in another's name.
    let (session, welcome) = hello.welcome(&k, &me, &key)?;
    if srv.with_store(|s| card_of(s, &from))?.is_none() {
        // It knows us, but we don't know where it is on the network.
        fetch_card(srv, &from).await?;
    }
    let card = srv
        .with_store(|s| card_of(s, &from))?
        .context("not found: no card for that server")?;
    {
        let mut l = srv.mesh.live();
        l.answered
            .retain(|_, t| (*t - now).abs() <= wire::MAX_SKEW_MS);
        ensure!(
            l.answered.insert(id, at).is_none(),
            "forbidden: a hello answered before"
        );
        add_session(&mut l, session, false);
    }
    let wait = patiently(async { patience(&Limits::default(), 0) }).await;
    pass_on(srv, &card, &welcome, wait).await?;
    Ok(())
}

/// Handle a request from another server, and send the answer.
async fn answer(
    srv: &Shared,
    peer: &str,
    id: u32,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> Result<()> {
    let (status, out) = if carried(method, path) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body))?;
        let router = crate::federation::routes::routes().with_state(srv.clone());
        let resp = SENDER
            .scope(peer.to_string(), tower::ServiceExt::oneshot(router, req))
            .await
            .map_err(|e| anyhow!("mesh dispatch: {e}"))?;
        let status = resp.status().as_u16();
        match axum::body::to_bytes(resp.into_body(), MAX_UNPACKED).await {
            Ok(b) => (status, b.to_vec()),
            Err(_) => (502, vec![]),
        }
    } else {
        (
            404,
            br#"{"error":"not found: that waits for a direct connection"}"#.to_vec(),
        )
    };
    let reply = |s: u16, b: &[u8]| {
        pack(&Message {
            r: None,
            a: Some(id),
            m: None,
            p: None,
            s: Some(s),
            b: raw(b),
        })
    };
    let card = srv
        .with_store(|s| card_of(s, peer))?
        .context("not found: no card for that server")?;
    let mut packed = reply(status, &out)?;
    if !fits(srv, &card, &packed) {
        packed = reply(502, json!({"error": TOO_LARGE}).to_string().as_bytes())?;
    }
    let (sealed, limits) = {
        let mut l = srv.mesh.live();
        if (200..300).contains(&status) {
            l.counts.received += 1;
        } else {
            l.counts.refused += 1;
        }
        let o = usable(&mut l, peer).context("offline: the session closed")?;
        let sealed = o.session.seal(&packed)?;
        let way = l.ways(&card, sealed.len()).into_iter().next();
        let limits = way.and_then(|(n, _)| Some(l.running.get(&n)?.limits.clone()));
        (sealed, limits.unwrap_or_default())
    };
    let wait = patiently(async { patience(&limits, sealed.len()) }).await;
    let via = pass_on(srv, &card, &sealed, wait).await?;
    srv.with_store(|s| used(s, peer, &via))
}

/// Take messages as they come, a few at a time.
fn arrived(srv: &Shared, carrier: &str, blob: Vec<u8>) {
    // Answers and welcomes are quick and somebody waits for them.
    let request = matches!(blob.first(), Some(&wire::HELLO) | Some(&wire::DATA));
    let (srv, carrier) = (srv.clone(), carrier.to_string());
    tokio::spawn(async move {
        let _room = match request {
            true => match tokio::time::timeout(
                Duration::from_secs(60),
                srv.mesh.room.clone().acquire_owned(),
            )
            .await
            {
                Ok(Ok(p)) => Some(p),
                _ => return,
            },
            false => None,
        };
        if let Err(e) = take(&srv, blob).await {
            let mut l = srv.mesh.live();
            l.errors
                .insert(carrier, format!("a message was dropped: {e}"));
        }
    });
}

// MARK: status

pub fn status(srv: &Server, s: &Store) -> Result<Value> {
    let st = settings(s);
    let mut q = s
        .conn()
        .prepare("SELECT domain, card, at, used_at, via FROM mesh_peers ORDER BY domain")?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let l = srv.mesh.live();
    let carriers: Vec<Value> = carrier::known(s)
        .into_iter()
        .map(|n| {
            let m = carrier::manifest(&n).ok().flatten().map(|(_, m)| m);
            let c = st.carriers.get(&n).cloned().unwrap_or_default();
            let mut options = c.options;
            for (k, v) in options.iter_mut() {
                // Without its description nobody knows which are secret.
                if m.as_ref().is_none_or(|m| m.secret_options.contains(k)) {
                    *v = json!({"set": true});
                }
            }
            let r = l.running.get(&n);
            let f = l.found.get(&n).map(|(_, f)| f);
            json!({"carrier": n, "title": m.as_ref().map_or(n.as_str(), |m| &m.title),
                   "about": m.as_ref().map_or("", |m| &m.about),
                   "enabled": c.enabled, "options": options,
                   "state": f.map(|f| f.state), "version": f.and_then(|f| f.version.as_ref()),
                   "message": f.and_then(|f| f.message.as_ref()),
                   "running": r.is_some(), "limits": r.map(|r| &r.limits),
                   "address": r.map(|r| &r.address).filter(|a| !a.is_empty()),
                   "library": r.map(|r| &r.library).filter(|a| !a.is_empty()),
                   "last_error": l.errors.get(&n)})
        })
        .collect();
    let peers: Vec<Value> = rows
        .into_iter()
        .map(|(domain, card, at, used, via)| {
            let c: Value = serde_json::from_str(&card).unwrap_or_default();
            let open = l
                .sessions
                .iter()
                .any(|o| o.session.peer == domain && o.proven);
            json!({"addresses": c["addresses"], "card_at": at, "used_at": (used > 0).then_some(used),
                   "via": (!via.is_empty()).then_some(via), "in_use": prefers(s, &domain),
                   "session": open, "domain": domain})
        })
        .collect();
    Ok(json!({"carriers": carriers, "counts": l.counts, "peers": peers}))
}

// MARK: background

/// Keep the carriers running that are turned on, and the linked servers'
/// cards fresh while they can be reached.
pub fn spawn(srv: Shared) {
    tokio::spawn(carrier::keep_running(srv.clone()));
    tokio::spawn(async move {
        let mut changed = srv.mesh.changed.subscribe();
        loop {
            let due: Vec<String> = srv
                .with_store(|s| {
                    if !settings(s).on() || !fed::settings(s).enabled {
                        return Ok(vec![]);
                    }
                    let mut q = s.conn().prepare(
                        "SELECT DISTINCT l.peer FROM fed_links l LEFT JOIN mesh_peers m ON m.domain = l.peer
                         WHERE l.state IN ('invited', 'pending', 'active') AND coalesce(m.checked_at, 0) < ?1",
                    )?;
                    let rows = q
                        .query_map([now_ms() - CARD_EVERY_MS], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(rows)
                })
                .unwrap_or_default();
            for d in due {
                let _ = fetch_card(&srv, &d).await;
            }
            // Servers without a card are asked again each minute.
            let _ = tokio::time::timeout(Duration::from_secs(60), changed.changed()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_small_requests_are_carried() {
        for (m, p) in [
            ("POST", "/v1/federation/events"),
            ("POST", "/v1/federation/invites"),
            ("GET", "/v1/federation/spaces/s_1/events?since=3&limit=5"),
        ] {
            assert!(carried(m, p), "{m} {p}");
        }
        for (m, p) in [
            ("POST", "/v1/federation/key"),
            ("POST", "/v1/federation/files"),
            ("GET", "/v1/federation/events"),
            ("GET", "/v1/federation/spaces/a/b/events"),
            ("GET", "/v1/federation/spaces//events"),
            ("GET", "/v1/federation/spaces/../events"),
            ("GET", "/v1/admin/federation"),
            ("PUT", "/v1/federation/events"),
            ("POST", "/v1/federation/%65vents"),
        ] {
            assert!(!carried(m, p), "{m} {p}");
        }
    }

    #[test]
    fn a_batch_has_at_least_one() {
        let b = Batch {
            entries: 3,
            bytes: 10,
            pull_every_ms: 0,
        };
        assert_eq!(fit(&["x".repeat(50), "y".into()], b), 1);
        // By count, then by size.
        assert_eq!(fit(&["a", "b", "c", "d"], b), 3);
        assert_eq!(fit(&["aaa", "bbb", "c"], b), 2);
        assert_eq!(fit::<&str>(&[], b), 0);
    }

    #[test]
    fn slow_and_paid_networks_get_less() {
        let fast = Limits::default();
        assert_eq!(batch(&fast).entries, 50);
        let paid = Limits {
            cost: carrier::Cost::Paid,
            max: 8192,
            ..Limits::default()
        };
        let b = batch(&paid);
        assert_eq!((b.entries, b.bytes), (3, 6144));
        // People are never kept waiting longer than their client waits.
        let far = Limits {
            delay_seconds: 600,
            bits_per_second: 300,
            ..Limits::default()
        };
        assert_eq!(patience(&far, 1 << 20), Duration::from_secs(180));
        assert_eq!(patience(&fast, 1 << 20), Duration::from_secs(45));
    }
}
