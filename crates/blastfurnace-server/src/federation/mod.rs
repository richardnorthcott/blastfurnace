// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-company federation of shared spaces (spec §14).
//!
//! Companies join up the way email does: a server is found from its
//! domain, servers prove who they are with a federation key pinned on first
//! contact, and both admins approve each link. One **host** server orders a
//! shared space (it already gives every event its seq); each **partner**
//! server keeps a full copy, applied in replica mode, and forwards its own
//! members' signed events to the host, which checks them, orders them and
//! fans them out. Nothing is accepted from a server without a link, except
//! an invite, and every server-to-server request carries an HTTP message
//! signature (RFC 9421, `blastfurnace_proto::httpsig`).
//!
//! Accounts of other servers live in the directory with a `handle@domain`
//! handle and their own device keys, so every copy checks every event
//! against its author's device key. Each company adds and removes only its
//! own people; the host's admins set the space's rules and can mute or
//! remove a whole partner company; either side can disconnect and keep its
//! copy.

pub mod files;
pub mod forks;
pub mod routes;
pub mod voice;

use crate::{db, guard, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::{kept::entry_for_partner, LogEntry, Store};
use blastfurnace_proto::federation::{
    self as fed, key_id, normalize_domain, remote_handle, valid_domain, Backfill, Invite, Policy,
    Rotation, Rules,
};
use blastfurnace_proto::{
    b64, httpsig, new_id, now_ms, unb64, AccountInfo, DeviceInfo, DeviceKey, Event, Op,
    PublicDeviceKey, Role, Signed,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fed_peers(
    domain TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    key TEXT NOT NULL,
    key_id TEXT NOT NULL,
    company TEXT,
    pinned_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS fed_links(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    space_name TEXT NOT NULL DEFAULT '',
    role TEXT NOT NULL,
    peer TEXT NOT NULL,
    state TEXT NOT NULL,
    muted INTEGER NOT NULL DEFAULT 0,
    rules TEXT NOT NULL DEFAULT '{}',
    policy TEXT NOT NULL DEFAULT '{}',
    backfill TEXT NOT NULL DEFAULT 'full',
    backfill_from INTEGER NOT NULL DEFAULT 0,
    code TEXT NOT NULL DEFAULT '',
    invite TEXT,
    expires_at INTEGER,
    cursor INTEGER NOT NULL DEFAULT 0,
    delegate TEXT,
    tries INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0,
    pulled_at INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS fed_links_space ON fed_links(space, role, state);
CREATE TABLE IF NOT EXISTS fed_accounts(
    account TEXT PRIMARY KEY,
    home TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS fed_outbox(
    id TEXT PRIMARY KEY,
    link TEXT NOT NULL,
    json TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE TABLE IF NOT EXISTS fed_nonces(
    key_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires INTEGER NOT NULL,
    PRIMARY KEY(key_id, nonce)
);
CREATE TABLE IF NOT EXISTS fed_blocks(
    kind TEXT NOT NULL,
    value TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(kind, value)
);
CREATE TABLE IF NOT EXISTS fed_files_sent(
    link TEXT NOT NULL,
    file TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(link, file)
);
CREATE TABLE IF NOT EXISTS fed_voice_rooms(
    room TEXT PRIMARY KEY,
    link TEXT NOT NULL,
    space TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS fed_forks(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    role TEXT NOT NULL,
    peer TEXT NOT NULL,
    remote_space TEXT NOT NULL,
    remote_name TEXT NOT NULL DEFAULT '',
    remote_url TEXT NOT NULL DEFAULT '',
    mirror TEXT NOT NULL,
    state TEXT NOT NULL,
    cursor INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_by TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS fed_forks_space ON fed_forks(space);
CREATE TABLE IF NOT EXISTS fed_fork_posts(
    link TEXT NOT NULL,
    remote TEXT NOT NULL,
    local TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(link, remote)
);
CREATE INDEX IF NOT EXISTS fed_fork_posts_local ON fed_fork_posts(local);
"#;

/// The largest server-to-server request body.
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// Events in one forward, entries in one push or pull.
pub const MAX_EVENTS: usize = 200;
pub const MAX_ENTRIES: i64 = 1000;
const DAY_MS: i64 = 24 * 3600 * 1000;

// MARK: settings and keys

/// The admin's federation settings. Federation is off until an admin turns
/// it on and names the server's domain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub enabled: bool,
    /// This server's federation domain, such as `example.com`.
    #[serde(default)]
    pub domain: String,
    /// The base address partners reach this server at.
    #[serde(default)]
    pub url: String,
    /// Fixed addresses for domains (like /etc/hosts), tried before DNS.
    #[serde(default)]
    pub hosts: BTreeMap<String, String>,
    /// Requests a peer may make in 5 minutes.
    #[serde(default = "default_rate")]
    pub rate_per_5min: u32,
}

fn default_rate() -> u32 {
    3000
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            domain: String::new(),
            url: String::new(),
            hosts: BTreeMap::new(),
            rate_per_5min: default_rate(),
        }
    }
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("fed_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn save_settings(s: &Store, st: &Settings) -> Result<()> {
    s.meta_set("fed_settings", &serde_json::to_string(st)?)
}

/// Plain HTTP only between servers on this machine, and only in debug
/// builds (tests); everything else is HTTPS.
pub fn url_ok(u: &str) -> bool {
    if u.starts_with("https://") {
        return true;
    }
    let Some(rest) = u.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let host = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    cfg!(debug_assertions) && matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// The server's federation key, made on first use.
pub fn key(s: &Store) -> Result<DeviceKey> {
    if let Some(k) = s.meta_get("fed_key")? {
        return DeviceKey::from_secret_bytes(&unb64(&k)?);
    }
    let k = DeviceKey::generate();
    s.meta_set("fed_key", &b64(&k.to_secret_bytes()))?;
    s.meta_set("server_first_key", &k.public().to_b64())?;
    Ok(k)
}

/// Rotations announced to peers: the latest 16 (all are kept, for the
/// server's identity record).
pub(crate) fn recent_rotations(s: &Store) -> Vec<Rotation> {
    let all = rotations(s);
    all[all.len().saturating_sub(16)..].to_vec()
}

/// The server's first federation key, recorded once. A server that rotated
/// before this was recorded doesn't know it.
pub fn first_key(s: &Store) -> Result<Option<String>> {
    if let Some(k) = s.meta_get("server_first_key")? {
        return Ok(Some(k));
    }
    if rotations(s).is_empty() {
        let k = key(s)?.public().to_b64();
        s.meta_set("server_first_key", &k)?;
        return Ok(Some(k));
    }
    Ok(None)
}

/// Marks one of the server's keys revoked (compromised or retired): kept in
/// its identity record, never removed.
pub fn revoke_key(s: &Store, key: &str, reason: &str) -> Result<()> {
    let id = identity(s)?;
    let known = id["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|k| k["key_id"] == key);
    ensure!(known, "not found: {key} isn't one of this server's keys");
    ensure!(
        id["key_id"] != key,
        "invalid: rotate away from the current key before revoking it"
    );
    let mut all: Vec<Value> = s
        .meta_get("server_key_revocations")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    ensure!(
        !all.iter().any(|r| r["key_id"] == key),
        "conflict: {key} is already revoked"
    );
    all.push(json!({"key_id": key, "at": blastfurnace_proto::now_ms(), "reason": reason.chars().take(200).collect::<String>()}));
    s.meta_set("server_key_revocations", &serde_json::to_string(&all)?)
}

/// The server's identity record (spec §11.8), signed by its current key: an
/// id that comes from its first key, so it survives domain changes,
/// restores and rotations; every rotation since; every key it has used;
/// and revocations.
pub fn identity(s: &Store) -> Result<Value> {
    let cur = key(s)?;
    let first = first_key(s)?;
    let rots = rotations(s);
    let first_id = match (&first, rots.first()) {
        (Some(k), _) => key_id(&PublicDeviceKey::from_b64(k)?),
        (None, Some(r)) => r.old.clone(),
        (None, None) => key_id(&cur.public()),
    };
    let revocations: Vec<Value> = s
        .meta_get("server_key_revocations")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let mut keys = vec![json!({"key_id": first_id, "since": Value::Null})];
    for r in &rots {
        if let Some(last) = keys.last_mut() {
            last["until"] = json!(r.at);
        }
        keys.push(json!({"key_id": r.new, "key": r.key, "since": r.at}));
    }
    let st = settings(s);
    let mut v = json!({
        "v": 1,
        "server_id": blastfurnace_proto::anchor::server_id_of(&first_id),
        "first_key": first, "key": cur.public().to_b64(), "key_id": key_id(&cur.public()),
        "keys": keys, "rotations": rots, "revocations": revocations,
        "domain": if st.domain.is_empty() { Value::Null } else { json!(st.domain) },
        "at": blastfurnace_proto::now_ms(), "sig": "",
    });
    v["sig"] = json!(b64(&cur.sign(
        blastfurnace_proto::anchor::IDENTITY_CTX,
        &blastfurnace_proto::anchor::identity_bytes(&v)
    )));
    Ok(v)
}

pub(crate) fn rotations(s: &Store) -> Vec<Rotation> {
    s.meta_get("fed_rotations")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

/// Replace the federation key; the new one is announced with a rotation
/// signed by the old one.
pub fn rotate(s: &Store) -> Result<Rotation> {
    let st = settings(s);
    ensure!(
        valid_domain(&st.domain),
        "invalid: set the federation domain first"
    );
    let old = key(s)?;
    let new = DeviceKey::generate();
    let r = Rotation::new(&st.domain, &old, &new.public(), now_ms());
    // The first key is recorded before it is replaced.
    first_key(s)?;
    let mut all = rotations(s);
    all.push(r.clone());
    s.meta_set("fed_rotations", &serde_json::to_string(&all)?)?;
    s.meta_set("fed_key", &b64(&new.to_secret_bytes()))?;
    Ok(r)
}

/// The federation agent: a local agent account that acts for the server in
/// shared spaces (it adds a partner's delegate, and removes a partner's
/// people when the partner leaves). Space admins make it an admin of a
/// space before inviting.
pub fn agent(s: &Store) -> Result<(String, DeviceKey)> {
    if let (Some(a), Some(k)) = (s.meta_get("fed_agent")?, s.meta_get("fed_agent_key")?) {
        if s.account(&a)?.is_some() {
            return Ok((a, DeviceKey::from_secret_bytes(&unb64(&k)?)?));
        }
    }
    let k = DeviceKey::generate();
    let mut handle = "federation".to_string();
    if s.account_by_handle(&handle)?.is_some() {
        handle = format!("federation-{}", hex::encode(rand::random::<[u8; 2]>()));
    }
    let a = db::create_account(s, &handle, "Federation", None, false, true)?;
    db::register_device(s, &a.id, &k.public().to_b64(), "federation")?;
    s.meta_set("fed_agent", &a.id)?;
    s.meta_set("fed_agent_key", &b64(&k.to_secret_bytes()))?;
    Ok((a.id, k))
}

/// The `federation` member of `/.well-known/blastfurnace`, when on.
pub fn well_known(s: &Store) -> Option<Value> {
    let st = settings(s);
    if !st.enabled || !valid_domain(&st.domain) || st.url.is_empty() {
        return None;
    }
    let k = key(s).ok()?.public();
    Some(json!({
        "endpoint": format!("{}/v1/federation", st.url.trim_end_matches('/')),
        "domain": st.domain,
        "key": k.to_b64(),
        "key_id": key_id(&k),
        "company": crate::dht::company_id(s).ok(),
        "rotations": recent_rotations(s),
    }))
}

// MARK: links

#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub id: String,
    pub space: String,
    pub space_name: String,
    /// host: we order the space; partner: the peer does.
    pub role: String,
    pub peer: String,
    /// invited, pending, active, declined, disconnected, removed, expired
    pub state: String,
    pub muted: bool,
    pub rules: Rules,
    pub policy: Policy,
    pub backfill: Backfill,
    pub backfill_from: i64,
    pub code: String,
    pub expires_at: Option<i64>,
    pub cursor: i64,
    pub delegate: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip)]
    pub invite: Option<String>,
    #[serde(skip)]
    pub tries: i64,
    #[serde(skip)]
    pub next_try: i64,
    #[serde(skip)]
    pub pulled_at: i64,
}

const LINK_COLS: &str = "id, space, space_name, role, peer, state, muted, rules, policy, backfill, \
    backfill_from, code, expires_at, cursor, delegate, error, created_at, updated_at, invite, tries, next_try, pulled_at";

fn link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Link> {
    let j = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    Ok(Link {
        id: r.get(0)?,
        space: r.get(1)?,
        space_name: r.get(2)?,
        role: r.get(3)?,
        peer: r.get(4)?,
        state: r.get(5)?,
        muted: r.get(6)?,
        rules: serde_json::from_str(&j(7)?).unwrap_or_default(),
        policy: serde_json::from_str(&j(8)?).unwrap_or_default(),
        backfill: if j(9)? == "from_now" {
            Backfill::FromNow
        } else {
            Backfill::Full
        },
        backfill_from: r.get(10)?,
        code: r.get(11)?,
        expires_at: r.get(12)?,
        cursor: r.get(13)?,
        delegate: r.get(14)?,
        error: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        invite: r.get(18)?,
        tries: r.get(19)?,
        next_try: r.get(20)?,
        pulled_at: r.get(21)?,
    })
}

pub fn link(s: &Store, id: &str) -> Result<Option<Link>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {LINK_COLS} FROM fed_links WHERE id = ?1"),
            [id],
            link_row,
        )
        .optional()?)
}

pub fn links_where(s: &Store, cond: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Link>> {
    let mut st = s.conn().prepare(&format!(
        "SELECT {LINK_COLS} FROM fed_links WHERE {cond} ORDER BY created_at"
    ))?;
    let rows = st
        .query_map(p, link_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn set_link(s: &Store, id: &str, sets: &str, p: &[&dyn rusqlite::ToSql]) -> Result<()> {
    let mut all: Vec<&dyn rusqlite::ToSql> = vec![&id];
    all.extend_from_slice(p);
    let now = now_ms();
    all.push(&now);
    let n = all.len();
    s.conn().execute(
        &format!("UPDATE fed_links SET {sets}, updated_at = ?{n} WHERE id = ?1"),
        all.as_slice(),
    )?;
    Ok(())
}

/// The partner-side link of a space this server keeps a copy of.
pub fn replica_link(s: &Store, space: &str) -> Result<Option<Link>> {
    Ok(links_where(
        s,
        "space = ?1 AND role = 'partner' AND state IN ('active', 'disconnected', 'removed')",
        &[&space],
    )?
    .pop())
}

/// Whether this server hosts `space` for other companies.
pub fn is_shared_host(s: &Store, space: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM fed_links WHERE space = ?1 AND role = 'host'
                       AND state IN ('invited', 'active'))",
        [space],
        |r| r.get(0),
    )?)
}

/// The company an account belongs to: `None` for this server's own.
pub fn home_of(s: &Store, account: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT home FROM fed_accounts WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?)
}

/// Whether a domain or key is blocked: by this server's admin, or by the
/// hub's blocklist when the admin subscribed to it (spec §16.7).
pub fn blocked(s: &Store, kind: &str, value: &str) -> Result<bool> {
    let own: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM fed_blocks WHERE kind = ?1 AND value = ?2)",
        params![kind, value],
        |r| r.get(0),
    )?;
    Ok(own || crate::hub::blocked(s, kind, value)?)
}

// MARK: peers and discovery

#[derive(Debug, Clone, Serialize)]
pub struct Peer {
    pub domain: String,
    pub url: String,
    pub key: String,
    pub key_id: String,
    pub company: Option<String>,
    /// The domain's DNS record names the same company as the server.
    pub verified: bool,
    /// Key changes the server published, each signed by the key before.
    #[serde(skip)]
    pub rotations: Vec<Rotation>,
}

pub fn pinned(s: &Store, domain: &str) -> Result<Option<Peer>> {
    Ok(s.conn()
        .query_row(
            "SELECT domain, url, key, key_id, company FROM fed_peers WHERE domain = ?1",
            [domain],
            |r| {
                Ok(Peer {
                    domain: r.get(0)?,
                    url: r.get(1)?,
                    key: r.get(2)?,
                    key_id: r.get(3)?,
                    company: r.get(4)?,
                    verified: false,
                    rotations: vec![],
                })
            },
        )
        .optional()?)
}

/// Pin a peer's key on first contact. A different key for a pinned domain
/// is refused unless signed rotations lead to it from the pinned one.
pub(crate) fn pin(s: &Store, p: &Peer) -> Result<()> {
    if let Some(old) = pinned(s, &p.domain)? {
        if old.key_id != p.key_id {
            let k = fed::follow_rotations(&PublicDeviceKey::from_b64(&old.key)?, &p.rotations, &p.key_id)
                .map_err(|_| anyhow!(
                    "forbidden: {} now shows another federation key than the one pinned; ask its admin, and compare the verification code",
                    p.domain
                ))?;
            repin(s, &p.domain, &k)?;
        }
        s.conn().execute(
            "UPDATE fed_peers SET url = ?2 WHERE domain = ?1",
            params![p.domain, p.url],
        )?;
        return Ok(());
    }
    s.conn().execute(
        "INSERT INTO fed_peers(domain, url, key, key_id, company, pinned_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![p.domain, p.url, p.key, p.key_id, p.company, now_ms()],
    )?;
    Ok(())
}

fn repin(s: &Store, domain: &str, k: &PublicDeviceKey) -> Result<()> {
    s.conn().execute(
        "UPDATE fed_peers SET key = ?2, key_id = ?3, pinned_at = ?4 WHERE domain = ?1",
        params![domain, k.to_b64(), key_id(k), now_ms()],
    )?;
    Ok(())
}

/// The largest answer read from a partner server (a file, as base64 in
/// JSON, is the largest thing one sends).
const MAX_ANSWER: usize = 64 * 1024 * 1024;

/// The hosts the admin listed in `hosts` (their domains, and the host and
/// port of each address): discovery and requests may reach these on a
/// private network (security review item 8).
pub fn listed_hosts(st: &Settings) -> crate::outbound::Lan {
    crate::outbound::Lan::from_urls(
        st.hosts.keys().map(String::as_str),
        st.hosts.values().map(String::as_str),
    )
}

/// A client for a partner's address, after the outbound checks
/// ([`crate::outbound`]): the name is looked up once and refused if it
/// points into a private network, unless the admin listed the host in
/// `hosts`; the connection goes to the checked address, without redirects
/// or a proxy. The error never carries the underlying connection error.
async fn client_for(srv: &Shared, url: &str, timeout: Duration) -> Result<reqwest::Client> {
    ensure!(url_ok(url), "invalid: {url} isn't https");
    let lan = srv.with_store(|s| Ok(listed_hosts(&settings(s))))?;
    let parsed =
        reqwest::Url::parse(url).map_err(|_| anyhow!("invalid: {url} isn't an address"))?;
    crate::outbound::client(&parsed, cfg!(debug_assertions), &lan, timeout)
        .await
        .map_err(|e| {
            let e = e.to_string();
            if e.starts_with("unreachable:") {
                anyhow!("unreachable: {url}'s name didn't resolve")
            } else {
                anyhow!("forbidden: {url} is on a private network; a server admin can list it in federation hosts")
            }
        })
}

/// Whether discovery may reach `url` (see [`client_for`]).
pub async fn reachable(srv: &Shared, url: &str) -> Result<()> {
    client_for(srv, url, Duration::from_secs(1))
        .await
        .map(|_| ())
}

/// Whether a listed address (a hub listing's) may be offered: an address
/// that is private as written is left out unless the admin listed it.
pub fn listable(st: &Settings, url: &str) -> bool {
    url_ok(url)
        && crate::outbound::check_url(url, cfg!(debug_assertions), &listed_hosts(st)).is_ok()
}

/// Reserved names (RFC 6761) are never looked up in DNS.
fn special_use(domain: &str) -> bool {
    [".test", ".localhost", ".invalid", ".example", ".local"]
        .iter()
        .any(|t| domain.ends_with(t))
}

/// Read a server's federation record from its well-known document. The
/// address goes through [`client_for`]'s checks; errors say what failed
/// (`forbidden:` a private network, `not found:` no record), never the
/// connection's own error.
pub(crate) async fn probe(srv: &Shared, url: &str) -> Result<(Value, Value)> {
    let c = client_for(srv, url, Duration::from_secs(8)).await?;
    let gone = || anyhow!("not found: {url} didn't answer as a Blastfurnace server");
    let r = c
        .get(format!(
            "{}/.well-known/blastfurnace",
            url.trim_end_matches('/')
        ))
        .send()
        .await
        .map_err(|_| gone())?
        .error_for_status()
        .map_err(|_| gone())?;
    let b = crate::outbound::read_capped(r, 256 * 1024)
        .await
        .map_err(|_| gone())?;
    let v: Value = serde_json::from_slice(&b).map_err(|_| gone())?;
    let f = v
        .get("federation")
        .cloned()
        .with_context(|| format!("not found: {url} doesn't offer federation"))?;
    Ok((v, f))
}

/// Find a partner's server from its domain: fixed hosts, then DNS SRV
/// `_blastfurnace._tcp.DOMAIN`, then the domain's `_blastfurnace` TXT
/// record (discovery, §10.4), then `https://DOMAIN`. Each candidate's
/// well-known document must name the same domain and a well-formed key.
/// A company id (`c_…`) is found through the discovery table instead.
/// When none answers and a hub's directory or relay is on, the hub is
/// asked last (spec §16.3).
pub async fn discover(srv: &Shared, target: &str) -> Result<Peer> {
    match discover_direct(srv, target).await {
        Ok(p) => Ok(p),
        Err(e) if !target.trim().starts_with("c_") => {
            match crate::hub::discover(srv, target).await {
                Ok(Some(p)) => Ok(p),
                // Or it is known by its contact card.
                _ => {
                    let d = normalize_domain(target);
                    match srv.with_store(|s| crate::mesh::discover(s, &d)) {
                        Ok(Some(p)) => Ok(p),
                        _ => Err(e),
                    }
                }
            }
        }
        Err(e) => Err(e),
    }
}

async fn discover_direct(srv: &Shared, target: &str) -> Result<Peer> {
    let target = normalize_domain(target);
    if target.starts_with("c_") {
        let rec = crate::dht::resolve(srv, &target)
            .await?
            .with_context(|| format!("not found: no record for {target} in the discovery table"))?;
        rec.verify(now_ms())?;
        for u in &rec.endpoints {
            if let Ok((_, f)) = probe(srv, u).await {
                if f["company"].as_str() == Some(target.as_str()) {
                    let domain = f["domain"].as_str().unwrap_or("").to_string();
                    let mut p = peer_from(&domain, u, &f)?;
                    reachable(srv, &p.url).await?;
                    p.verified = true;
                    return Ok(p);
                }
            }
        }
        bail!("not found: {target}'s servers don't offer federation");
    }
    ensure!(valid_domain(&target), "invalid: {target} isn't a domain");
    let hosts = srv.with_store(|s| Ok(settings(s).hosts))?;
    let mut candidates: Vec<String> = hosts.get(&target).cloned().into_iter().collect();
    let mut dns_company = None;
    if !special_use(&target) {
        let t2 = target.clone();
        let (srvs, txt) = tokio::task::spawn_blocking(move || {
            let srvs =
                blastfurnace_client::discover::srv_lookup(&format!("_blastfurnace._tcp.{t2}"));
            use blastfurnace_client::discover::Txt;
            let txt = blastfurnace_client::discover::SystemDns.txt(&format!("_blastfurnace.{t2}"));
            (srvs, txt)
        })
        .await?;
        for r in srvs {
            candidates.push(format!(
                "https://{}:{}",
                r.target.trim_end_matches('.'),
                r.port
            ));
        }
        for t in txt {
            if let Some((id, urls)) = blastfurnace_proto::dht::parse_dns(&t) {
                dns_company = Some(id);
                candidates.extend(urls);
            }
        }
        candidates.push(format!("https://{target}"));
    }
    let mut last = anyhow!("not found: no Blastfurnace server answers for {target}");
    for u in candidates {
        if !url_ok(&u) {
            continue;
        }
        match probe(srv, &u).await {
            Ok((_, f)) if f["domain"].as_str() == Some(target.as_str()) => {
                let mut p = peer_from(&target, &u, &f)?;
                // The address it names for itself is checked too.
                reachable(srv, &p.url).await?;
                p.verified = dns_company.is_some() && dns_company == p.company;
                return Ok(p);
            }
            Ok(_) => last = anyhow!("not found: {u} serves another domain"),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn peer_from(domain: &str, probed: &str, f: &Value) -> Result<Peer> {
    ensure!(valid_domain(domain), "invalid: bad domain {domain}");
    let k = PublicDeviceKey::from_b64(f["key"].as_str().unwrap_or(""))
        .context("invalid: the server's federation key is malformed")?;
    ensure!(
        f["key_id"].as_str() == Some(key_id(&k).as_str()),
        "invalid: the server's key id doesn't match its key"
    );
    let url = f["endpoint"]
        .as_str()
        .and_then(|e| e.strip_suffix("/v1/federation"))
        .unwrap_or(probed)
        .trim_end_matches('/')
        .to_string();
    ensure!(url_ok(&url), "invalid: {url} isn't https");
    Ok(Peer {
        domain: domain.to_string(),
        url,
        key: k.to_b64(),
        key_id: key_id(&k),
        company: f["company"].as_str().map(str::to_string),
        verified: false,
        rotations: serde_json::from_value(f["rotations"].clone()).unwrap_or_default(),
    })
}

// MARK: signed requests

/// Send a signed request to a peer and read its JSON answer. Errors from
/// the peer keep its text; a peer that can't be reached gives an error
/// starting `offline:`.
///
/// When the peer can't be reached and this server uses a hub's relay, the
/// request goes through the relay instead (spec §16.5), signed and sealed
/// to the peer; after a failed direct attempt the relay is used first for
/// a while. When that fails too and a carrier is on, small requests go over
/// it (spec §18).
pub async fn send(
    srv: &Shared,
    peer_url: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value> {
    ensure!(url_ok(peer_url), "invalid: {peer_url} isn't https");
    let bytes = match body {
        Some(b) => serde_json::to_vec(b)?,
        None => Vec::new(),
    };
    let mesh_first = srv
        .with_store(|s| Ok(crate::mesh::prefers_url(s, peer_url)))
        .unwrap_or(false);
    let mut over_mesh = None;
    if mesh_first {
        match crate::mesh::send(srv, peer_url, method, path, &bytes).await {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => {}
            Err(e) if e.to_string().starts_with("offline: ") => over_mesh = Some(e),
            Err(e) => return Err(e),
        }
    }
    match send_online(srv, peer_url, method, path, &bytes).await {
        Err(e) if !mesh_first && e.to_string().starts_with("offline: ") => {
            match crate::mesh::send(srv, peer_url, method, path, &bytes).await? {
                Some(v) => Ok(v),
                None => Err(e),
            }
        }
        // The direct way was known to be shut: say why the other failed.
        Err(e) if e.to_string().starts_with("offline: ") => Err(over_mesh.unwrap_or(e)),
        r => r,
    }
}

/// Send a request over the internet: directly, or through the hub's relay.
async fn send_online(
    srv: &Shared,
    peer_url: &str,
    method: &str,
    path: &str,
    bytes: &[u8],
) -> Result<Value> {
    let relay_first = srv
        .with_store(|s| Ok(crate::hub::prefer_relay(s, peer_url)))
        .unwrap_or(false);
    if relay_first {
        if let Some(v) = crate::hub::relay_send(srv, peer_url, method, path, bytes).await? {
            return Ok(v);
        }
    }
    match send_direct(srv, peer_url, method, path, bytes.to_vec()).await? {
        Ok(v) => {
            let _ = srv.with_store(|s| {
                crate::mesh::reached_directly(s, peer_url);
                Ok(())
            });
            Ok(v)
        }
        Err(unreachable) => {
            let _ = srv.with_store(|s| crate::hub::direct_failed(s, peer_url));
            if relay_first {
                return Err(unreachable);
            }
            match crate::hub::relay_send(srv, peer_url, method, path, bytes).await? {
                Some(v) => Ok(v),
                None => Err(unreachable),
            }
        }
    }
}

/// One direct attempt. The inner error is a peer that couldn't be reached
/// at all; the outer one everything else (including the peer's refusal).
async fn send_direct(
    srv: &Shared,
    peer_url: &str,
    method: &str,
    path: &str,
    bytes: Vec<u8>,
) -> Result<Result<Value>> {
    let (k, me) = srv.with_store(|s| Ok((key(s)?, settings(s).domain)))?;
    ensure!(
        valid_domain(&me),
        "invalid: set this server's federation domain first"
    );
    let target = format!("{}{path}", peer_url.trim_end_matches('/'));
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let h = httpsig::sign(
        &k,
        &key_id(&k.public()),
        method,
        &target,
        &me,
        &bytes,
        now_ms() / 1000,
        &nonce,
    );
    let c = match client_for(srv, peer_url, Duration::from_secs(15)).await {
        Ok(c) => c,
        Err(e) if e.to_string().starts_with("unreachable:") => {
            return Ok(Err(anyhow!("offline: {e}")))
        }
        Err(e) => return Err(e),
    };
    let req = match method {
        "GET" => c.get(&target),
        _ => c
            .post(&target)
            .header("content-type", "application/json")
            .body(bytes),
    }
    .header("signature-input", h.signature_input)
    .header("signature", h.signature)
    .header("content-digest", h.content_digest)
    .header(httpsig::FROM_HEADER, h.from);
    let r = match req.send().await {
        Ok(r) => r,
        Err(_) => return Ok(Err(anyhow!("offline: {peer_url} didn't answer"))),
    };
    let status = r.status();
    let v: Value = crate::outbound::json_capped(r, MAX_ANSWER).await;
    if !status.is_success() {
        let msg = v["error"].as_str().unwrap_or("refused").to_string();
        if status.as_u16() == 429 {
            bail!("slow down: {msg}");
        }
        if status.is_server_error() {
            bail!("offline: {msg}");
        }
        bail!("{msg}");
    }
    Ok(Ok(v))
}

/// Requests per peer per 5 minutes, across this process (keyed by our
/// domain too, so servers in one process keep separate counts).
fn rate_ok(me: &str, peer: &str, limit: u32) -> bool {
    static M: Mutex<Option<HashMap<String, (Instant, u32)>>> = Mutex::new(None);
    let mut g = M.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let m = g.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(300));
    let e = m.entry(format!("{me}|{peer}")).or_insert((now, 0));
    e.1 += 1;
    e.1 <= limit
}

/// A verified sender.
pub struct Sender {
    pub domain: String,
    pub url: String,
}

/// Check a received server-to-server request (spec §14.3): federation is
/// on; the signature's shape, time and body digest; the sender isn't
/// blocked or over its rate; the key is the one pinned for the sender's
/// domain (or follows from it through signed rotations); the signature
/// verifies; and the nonce is new. Only an invite (`first_contact`) may
/// come from a domain not yet pinned: its key is then found by discovery
/// and pinned.
pub async fn verify(
    srv: &Shared,
    method: &str,
    path_and_query: &str,
    h: &axum::http::HeaderMap,
    body: &[u8],
    first_contact: bool,
) -> Result<Sender> {
    verify_max(
        srv,
        method,
        path_and_query,
        h,
        body,
        first_contact,
        MAX_BODY,
    )
    .await
}

/// [`verify`], for a route that takes bodies up to `max` bytes (files).
pub async fn verify_max(
    srv: &Shared,
    method: &str,
    path_and_query: &str,
    h: &axum::http::HeaderMap,
    body: &[u8],
    first_contact: bool,
    max: usize,
) -> Result<Sender> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(st.enabled, "not found");
    ensure!(body.len() <= max, "invalid: request too large");
    // Taken from an open carrier session: the sender proved its pinned
    // key when the session opened, and each message is sealed in it.
    if let Some(domain) = crate::mesh::sender() {
        let url = srv.with_store(|s| {
            let p = pinned(s, &domain)?
                .with_context(|| format!("forbidden: {domain} has no link with this server"))?;
            ensure!(
                !blocked(s, "domain", &domain)? && !blocked(s, "key", &p.key_id)?,
                "forbidden: blocked"
            );
            Ok(p.url)
        })?;
        ensure!(
            rate_ok(&st.domain, &domain, st.rate_per_5min),
            "slow down: too many requests from {domain}"
        );
        return Ok(Sender { domain, url });
    }
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok());
    let target = format!("{}{path_and_query}", st.url.trim_end_matches('/'));
    // A request taken from a hub's relay may have waited there: it carries
    // the relay tag and may live as long as the relay keeps it. The tag is
    // refused on requests that arrive directly.
    let relay_tag = [
        (httpsig::TAG, httpsig::MAX_LIFETIME_S),
        (httpsig::RELAY_TAG, httpsig::MAX_RELAY_LIFETIME_S),
    ];
    let tags: &[(&str, i64)] = if crate::hub::relayed() {
        &relay_tag
    } else {
        &relay_tag[..1]
    };
    let c = httpsig::check_tagged(
        method,
        &target,
        hv("signature-input"),
        hv("signature"),
        hv("content-digest"),
        hv(httpsig::FROM_HEADER),
        body,
        now_ms() / 1000,
        tags,
    )?;
    let domain = normalize_domain(&c.from);
    ensure!(valid_domain(&domain), "unsigned: bad Blastfurnace-From");
    ensure!(domain != st.domain, "forbidden: a request from ourselves");
    let keyid = c.params.keyid.clone();
    let (is_blocked, pinned_peer) = srv.with_store(|s| {
        Ok((
            blocked(s, "domain", &domain)? || blocked(s, "key", &keyid)?,
            pinned(s, &domain)?,
        ))
    })?;
    ensure!(!is_blocked, "forbidden: blocked");
    ensure!(
        rate_ok(&st.domain, &domain, st.rate_per_5min),
        "slow down: too many requests from {domain}"
    );
    let key = match pinned_peer {
        Some(p) if p.key_id == keyid => PublicDeviceKey::from_b64(&p.key)?,
        Some(p) => {
            // A new key: only through rotations signed by the pinned one.
            let (_, f) = probe(srv, &p.url)
                .await
                .map_err(|_| anyhow!("forbidden: unknown key"))?;
            let rots: Vec<Rotation> =
                serde_json::from_value(f["rotations"].clone()).unwrap_or_default();
            let k = fed::follow_rotations(&PublicDeviceKey::from_b64(&p.key)?, &rots, &keyid)
                .map_err(|_| anyhow!("forbidden: not signed with {domain}'s pinned key"))?;
            c.verify(&k)?;
            srv.with_store(|s| repin(s, &domain, &k))?;
            k
        }
        None if first_contact => {
            let p = discover(srv, &domain)
                .await
                .map_err(|e| anyhow!("forbidden: can't find {domain}'s server ({e})"))?;
            ensure!(
                p.key_id == keyid,
                "forbidden: the request isn't signed with {domain}'s published key"
            );
            let k = PublicDeviceKey::from_b64(&p.key)?;
            c.verify(&k)?;
            srv.with_store(|s| pin(s, &p))?;
            k
        }
        None => bail!("forbidden: {domain} has no link with this server"),
    };
    c.verify(&key)?;
    let expires = c.params.expires;
    let nonce = c.params.nonce.clone();
    srv.with_store(|s| {
        s.conn().execute(
            "DELETE FROM fed_nonces WHERE expires < ?1",
            [now_ms() / 1000 - httpsig::MAX_SKEW_S],
        )?;
        let fresh = s.conn().execute(
            "INSERT OR IGNORE INTO fed_nonces(key_id, nonce, expires) VALUES (?1, ?2, ?3)",
            params![keyid, nonce, expires],
        )?;
        ensure!(fresh == 1, "unsigned: replayed request");
        Ok(())
    })?;
    let url = srv.with_store(|s| Ok(pinned(s, &domain)?.map(|p| p.url).unwrap_or_default()))?;
    Ok(Sender { domain, url })
}

// MARK: directory

/// Accounts and device keys an entry list needs, for the receiver's
/// directory: every author (and redaction author) and member named.
pub fn directory_for(
    s: &Store,
    me: &str,
    events: &[&Signed],
) -> Result<(Vec<Value>, Vec<DeviceInfo>)> {
    let mut ids = BTreeSet::new();
    for e in events {
        ids.insert(e.event.author.clone());
        match &e.event.op {
            Op::MemberSet { account, .. } | Op::MemberRemove { account } => {
                ids.insert(account.clone());
            }
            // The devices an MLS commit adds (feature `e2ee`).
            Op::MlsCommit { add, .. } => {
                for d in add {
                    if let Some(dev) = s.device(d)? {
                        ids.insert(dev.account);
                    }
                }
            }
            _ => {}
        }
    }
    let (mut accounts, mut devices) = (vec![], vec![]);
    for id in ids {
        let Some(a) = s.account(&id)? else { continue };
        let home = home_of(s, &id)?.unwrap_or_else(|| me.to_string());
        let handle = a.handle.split('@').next().unwrap_or(&a.handle).to_string();
        accounts.push(
            json!({"id": a.id, "handle": handle, "name": a.name, "agent": a.agent, "home": home,
                   "avatar": a.avatar}),
        );
        devices.extend(crate::hidden::devices_for_others(s, &id)?);
    }
    Ok((accounts, devices))
}

/// Take accounts and devices of other servers into the directory. From a
/// partner (`only`), every account must be its own; from a host, accounts
/// of any company but ours. An id that is one of ours, or that another
/// company already has, is refused, so no server can speak for another's
/// people. Answers whether anything changed.
pub fn import_directory(
    s: &Store,
    me: &str,
    from: &str,
    only_own: bool,
    accounts: &[Value],
    devices: &[DeviceInfo],
) -> Result<bool> {
    let mut changed = false;
    let mut theirs = BTreeSet::new();
    for a in accounts {
        let home = normalize_domain(a["home"].as_str().unwrap_or(""));
        let id = a["id"].as_str().unwrap_or("");
        if home == me {
            continue;
        }
        ensure!(valid_domain(&home), "invalid: bad home domain for {id}");
        ensure!(
            !only_own || home == from,
            "forbidden: {from} can only speak for its own people"
        );
        blastfurnace_proto::check_id(id)?;
        let existing = home_of(s, id)?;
        match existing.as_deref() {
            Some(h) => ensure!(h == home, "forbidden: {id} belongs to {h}"),
            None => ensure!(
                s.account(id)?.is_none(),
                "forbidden: {id} is an account of this server"
            ),
        }
        let info = AccountInfo {
            id: id.to_string(),
            handle: remote_handle(a["handle"].as_str().unwrap_or(""), &home),
            name: a["name"].as_str().unwrap_or("").chars().take(80).collect(),
            agent: a["agent"].as_bool().unwrap_or(false),
            // The picture's name; its bytes come from the home server
            // when someone here first shows it (feature `avatars`).
            avatar: a["avatar"]
                .as_str()
                .filter(|h| blastfurnace_proto::avatar::valid_hash(h))
                .map(str::to_string),
        };
        if let Some(other) = s.account_by_handle(&info.handle)? {
            ensure!(other.id == info.id, "forbidden: {} is taken", info.handle);
        }
        if s.account(id)?.as_ref() != Some(&info) {
            s.upsert_account(&info)?;
            changed = true;
        }
        if existing.is_none() {
            s.conn().execute(
                "INSERT INTO fed_accounts(account, home) VALUES (?1, ?2)",
                params![id, home],
            )?;
        }
        theirs.insert(id.to_string());
    }
    for d in devices {
        if !theirs.contains(&d.account) {
            // Ours, or not vouched for in this batch.
            continue;
        }
        let before = s.device(&d.id)?;
        if before.as_ref() == Some(d) {
            continue;
        }
        ensure!(
            before.as_ref().is_none_or(|b| b.account == d.account),
            "forbidden: device {} belongs to another account",
            d.id
        );
        s.upsert_device(d)?;
        changed = true;
    }
    if changed {
        db::bump_directory(s)?;
    }
    Ok(changed)
}

// MARK: rules for shared spaces

/// Rules a host adds for events in a shared space (spec §14.7), on top of
/// the engine's: each company adds and removes only its own people (the
/// host's admins may remove anyone, and the federation agent adds each
/// partner's delegate); only the host's people change the space or other
/// companies' words; the server's integration bot stays out; outside
/// agents need the host's rules to allow them.
pub fn host_guard(s: &Store, ev: &Signed) -> Result<()> {
    let space = &ev.event.space;
    if !is_shared_host(s, space)? {
        return Ok(());
    }
    let author = &ev.event.author;
    ensure!(
        author != "a_furnace",
        "forbidden: the server's bot can't act in a space shared with other companies"
    );
    let mine = home_of(s, author)?;
    let agent = s.meta_get("fed_agent")?;
    let company_of_target = |t: &str| home_of(s, t);
    match &ev.event.op {
        Op::MemberSet { account, role } => {
            ensure!(
                mine.is_none() || *role <= blastfurnace_proto::Role::Member,
                "forbidden: only the host's admins make reviewers and admins in a shared space"
            );
            ensure!(
                account != "a_furnace",
                "forbidden: the server's bot can't join a space shared with other companies"
            );
            let theirs = company_of_target(account)?;
            if agent.as_deref() != Some(author.as_str()) {
                ensure!(
                    theirs == mine,
                    "forbidden: each company adds only its own people"
                );
            }
            if let Some(home) = &theirs {
                let l = links_where(
                    s,
                    "space = ?1 AND role = 'host' AND peer = ?2 AND state = 'active'",
                    &[space, home],
                )?;
                let l = l
                    .first()
                    .context("forbidden: that company isn't linked to this space")?;
                ensure!(!l.muted, "forbidden: that company is muted in this space");
                if s.account(account)?.is_some_and(|a| a.agent) {
                    ensure!(
                        l.rules.outside_agents && l.policy.agents,
                        "forbidden: agents from other companies can't join this space"
                    );
                }
            }
        }
        Op::MemberRemove { account } => {
            if mine.is_some() {
                ensure!(
                    company_of_target(account)? == mine,
                    "forbidden: each company removes only its own people"
                );
            }
        }
        Op::Branch { from_post, .. } => {
            // Partners make the copy from their own store, so the thread
            // has to be one they all have; else the replies to it can't
            // be placed there, and nothing after them either.
            let from: Option<String> = s
                .conn()
                .query_row("SELECT space FROM posts WHERE id = ?1", [from_post], |r| {
                    r.get(0)
                })
                .optional()?;
            ensure!(
                from.as_deref() == Some(space.as_str()),
                "forbidden: in a space shared with other companies, branch only from its own threads"
            );
            for l in links_where(
                s,
                "space = ?1 AND role = 'host' AND state = 'active'",
                &[space],
            )? {
                ensure!(
                    post_visible(s, from_post, l.backfill_from, 0)?,
                    "forbidden: that thread is from before the space was shared, so a partner doesn't have it"
                );
            }
        }
        Op::Attach {
            target, on: false, ..
        } if mine.is_some() => {
            let owner = author_of(s, target)?;
            ensure!(
                owner.map(|o| home_of(s, &o)).transpose()?.flatten() == mine,
                "forbidden: moderating another company's words is the host's"
            );
        }
        // A partner's admin runs their own people and agents, not the
        // host's: a run is theirs when they asked for it or it is their agent's.
        Op::RunSet { run, agent, .. } if mine.is_some() => {
            let by: Option<String> = s
                .conn()
                .query_row("SELECT requested_by FROM runs WHERE id = ?1", [run], |r| {
                    r.get(0)
                })
                .optional()?;
            let ours = |a: &str| -> Result<bool> { Ok(home_of(s, a)? == mine) };
            ensure!(
                by.is_none_or(|b| ours(&b).unwrap_or(false)) || ours(agent)?,
                "forbidden: another company's runs are theirs to change"
            );
        }
        Op::BoostRemove { boost: id } | Op::GaugeRemove { update: id } if mine.is_some() => {
            let by: Option<String> = s
                .conn()
                .query_row(
                    "SELECT by FROM boosts WHERE id = ?1 UNION ALL SELECT by FROM gauge_updates WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                by.is_none_or(|b| home_of(s, &b).is_ok_and(|h| h == mine)),
                "forbidden: moderating another company's words is the host's"
            );
        }
        Op::Delete { target } | Op::PostEdit { post: target, .. } if mine.is_some() => {
            if let Some(o) = author_of(s, target)? {
                ensure!(
                    home_of(s, &o)? == mine,
                    "forbidden: moderating another company's words is the host's"
                );
            }
        }
        // The rest of what a partner's people do every day. Whatever isn't
        // named (roles, moderation, the space's fields and policies, and
        // operations added later) is the host's.
        Op::PostCreate { .. }
        | Op::PostSetState { .. }
        | Op::CommentCreate { .. }
        | Op::CommentEdit { .. }
        | Op::TaskSet { .. }
        | Op::React { .. }
        | Op::Attach { .. }
        | Op::DocSet { .. }
        | Op::DocVersion { .. }
        | Op::NodeSet { .. }
        | Op::RunSet { .. }
        | Op::RunReview { .. }
        | Op::RunArtifacts { .. }
        | Op::RunCheck { .. }
        | Op::RunSandbox { .. }
        | Op::GoalSet { .. }
        | Op::GoalLink { .. }
        | Op::ListSet { .. }
        | Op::ListItemSet { .. }
        | Op::PollSet { .. }
        | Op::PollVote { .. }
        | Op::TimeSet { .. }
        | Op::TimeDelete { .. }
        | Op::TimeAdd { .. }
        | Op::TaskListSet { .. }
        | Op::TaskPlace { .. }
        | Op::HillSet { .. }
        | Op::HillMove { .. }
        | Op::GaugeMove { .. }
        | Op::BoostAdd { .. }
        | Op::TaskLink { .. }
        | Op::ViewSet { .. }
        | Op::ViewFollow { .. }
        | Op::TaskTriage { .. }
        | Op::CommissionSet { .. }
        | Op::CommissionRun { .. }
        | Op::CommissionReview { .. }
        | Op::MlsCommit { .. }
        | Op::Delete { .. }
        | Op::PostEdit { .. } => {}
        _ if mine.is_some() => {
            bail!("forbidden: only the host's admins change a shared space")
        }
        _ => {}
    }
    Ok(())
}

/// Who wrote a post or comment.
fn author_of(s: &Store, id: &str) -> Result<Option<String>> {
    if let Some(by) = s.doc_author(id)? {
        return Ok(Some(by));
    }
    Ok(s.conn()
        .query_row(
            "SELECT author FROM posts WHERE id = ?1 UNION ALL SELECT author FROM comments WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

// MARK: what a partner may read

fn post_of(s: &Store, id: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT id FROM posts WHERE id = ?1
             UNION ALL SELECT post FROM comments WHERE id = ?1
             UNION ALL SELECT post FROM tasks WHERE id = ?1
             UNION ALL SELECT post FROM runs WHERE id = ?1 LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// A post made from `from` on (and not branched from an older one).
fn post_visible(s: &Store, post: &str, from: i64, depth: u8) -> Result<bool> {
    let seq: Option<i64> = s
        .conn()
        .query_row("SELECT seq FROM posts WHERE id = ?1", [post], |r| r.get(0))
        .optional()?;
    if !seq.is_some_and(|q| q >= from) {
        return Ok(false);
    }
    let src: Option<String> = s
        .conn()
        .query_row(
            "SELECT from_post FROM branches WHERE new_post = ?1 LIMIT 1",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    match src {
        Some(p) if depth < 16 => post_visible(s, &p, from, depth + 1),
        Some(_) => Ok(false),
        None => Ok(true),
    }
}

/// Whether a partner linked "from now" at seq `from` gets this entry: the
/// space's structure always; posts, and everything on them, only when the
/// post was made from the link on. Every partner holds a complete copy of
/// what it got, so its replica never meets an event about a post it lacks.
fn visible(s: &Store, e: &LogEntry, from: i64) -> Result<bool> {
    if from <= 0 {
        return Ok(true);
    }
    let on = |id: &str| -> Result<bool> {
        Ok(match post_of(s, id)? {
            Some(p) => post_visible(s, &p, from, 0)?,
            None => false,
        })
    };
    Ok(match &e.event.event.op {
        Op::SpaceCreate { .. }
        | Op::SpaceUpdate { .. }
        | Op::MemberSet { .. }
        | Op::MemberRemove { .. }
        | Op::NodeSet { .. }
        | Op::AgentPolicySet { .. }
        | Op::GoalSet { .. }
        | Op::CommissionSet { .. }
        | Op::CommissionReview { .. }
        | Op::SprintSet { .. }
        | Op::VersionSet { .. }
        | Op::TaskListSet { .. }
        | Op::HillSet { .. }
        | Op::HillMove { .. }
        | Op::GaugeSet { .. }
        | Op::GaugeMove { .. }
        | Op::GaugeRemove { .. }
        | Op::SprintScheduleSet { .. }
        | Op::TaskRulesSet { .. }
        | Op::TriageSet { .. }
        | Op::AnchoringSet { .. }
        | Op::ViewSet { .. }
        | Op::ViewFollow { .. }
        | Op::FieldDefSet { .. }
        | Op::StatusDefSet { .. }
        | Op::ListSet { .. }
        | Op::ListItemSet { .. }
        | Op::RoleSet { .. }
        | Op::RoleAssign { .. }
        | Op::Moderate { .. }
        | Op::EmojiSet { .. }
        | Op::SignoffPolicySet { .. } => true,
        Op::SignoffSet { post, .. } => post_visible(s, post, from, 0)?,
        Op::SignoffAnswer { signoff, .. } => {
            let post: Option<String> = s
                .conn()
                .query_row("SELECT post FROM signoffs WHERE id = ?1", [signoff], |r| {
                    r.get(0)
                })
                .ok();
            match post {
                Some(p) => post_visible(s, &p, from, 0)?,
                None => false,
            }
        }
        Op::PollSet { post, .. } => post_visible(s, post, from, 0)?,
        Op::PollVote { poll, .. } => {
            let post: Option<String> = s
                .conn()
                .query_row("SELECT post FROM polls WHERE id = ?1", [poll], |r| r.get(0))
                .ok();
            match post {
                Some(p) => post_visible(s, &p, from, 0)?,
                None => false,
            }
        }
        Op::PostCreate { post, .. }
        | Op::PostEdit { post, .. }
        | Op::PostSetState { post, .. }
        | Op::CommentCreate { post, .. }
        | Op::TaskSet { post, .. }
        | Op::RunSet { post, .. } => post_visible(s, post, from, 0)?,
        Op::Branch { from_post, .. } => post_visible(s, from_post, from, 0)?,
        Op::CommentEdit { comment, .. } => on(comment)?,
        // A file or link on Docs & Files goes as posts do: whole, when it
        // was added from the link on.
        Op::DocSet { doc, .. } | Op::DocVersion { doc, .. } => {
            s.doc_first_seq(doc)?.is_some_and(|q| q >= from)
        }
        Op::Delete { target } => match s.doc_first_seq(target)? {
            Some(q) => q >= from,
            None => on(target)?,
        },
        Op::React { target, .. } | Op::Attach { target, .. } | Op::BoostAdd { target, .. } => {
            on(target)?
        }
        Op::BoostRemove { boost } => {
            let target: Option<String> = s
                .conn()
                .query_row("SELECT target FROM boosts WHERE id = ?1", [boost], |r| {
                    r.get(0)
                })
                .optional()?;
            match target {
                Some(t) => on(&t)?,
                None => false,
            }
        }
        // A version is the space's, like the goal; a task or post isn't.
        Op::GoalLink { target, .. } => {
            let version = s
                .conn()
                .query_row(
                    "SELECT 1 FROM project_versions WHERE id = ?1",
                    [target],
                    |_| Ok(()),
                )
                .optional()?;
            version.is_some() || on(target)?
        }
        Op::RunReview { run, .. }
        | Op::RunArtifacts { run, .. }
        | Op::RunSandbox { run, .. }
        | Op::RunCheck { run, .. } => match s.run(run)? {
            Some(r) => post_visible(s, &r.post, from, 0)?,
            None => false,
        },
        // A run's comes before the run itself, and then says only an id.
        Op::CommissionRun { run, .. } => match s.run(run)? {
            Some(r) => post_visible(s, &r.post, from, 0)?,
            None => true,
        },
        // The encrypted group's history is structure: every copy needs
        // every commit to follow the epochs.
        Op::MlsCommit { .. } => true,
        Op::SpaceHighSecurity {} | Op::MemberVerify { .. } => true,
        // Time goes with the post it is on (deleted entries keep their row).
        // What is on no post is the host's own.
        Op::TimeSet { task, post, .. } | Op::TimeAdd { task, post, .. } => {
            let post = match (post, task) {
                (Some(p), _) => Some(p.clone()),
                (None, Some(t)) => s
                    .conn()
                    .query_row("SELECT post FROM tasks WHERE id = ?1", [t], |r| r.get(0))
                    .ok(),
                (None, None) => None,
            };
            match post {
                Some(p) => post_visible(s, &p, from, 0)?,
                None => false,
            }
        }
        Op::TaskTriage { task, .. } | Op::TaskPlace { task, .. } => {
            let post: Option<String> = s
                .conn()
                .query_row("SELECT post FROM tasks WHERE id = ?1", [task], |r| r.get(0))
                .optional()?;
            match post {
                Some(p) => post_visible(s, &p, from, 0)?,
                None => false,
            }
        }
        Op::TaskLink { task, other, .. } => {
            let post_of_task = |t: &str| -> Option<String> {
                s.conn()
                    .query_row("SELECT post FROM tasks WHERE id = ?1", [t], |r| r.get(0))
                    .ok()
            };
            // Both tasks have to be ones the partner has.
            let mut both = true;
            for t in [task, other] {
                both &= match post_of_task(t) {
                    Some(p) => post_visible(s, &p, from, 0)?,
                    None => false,
                };
            }
            both
        }
        Op::TimeDelete { entry } => {
            let post: Option<String> = s
                .conn()
                .query_row(
                    "SELECT post FROM time_entries WHERE id = ?1",
                    [entry],
                    |r| r.get(0),
                )
                .ok();
            match post {
                Some(p) => post_visible(s, &p, from, 0)?,
                None => false,
            }
        }
    })
}

/// The host's log entries for a link after `since`: `(entries, next, more)`,
/// with `next` the last seq looked at.
pub fn entries_for(
    s: &Store,
    l: &Link,
    since: i64,
    limit: i64,
) -> Result<(Vec<LogEntry>, i64, bool)> {
    let all = s.space_events(&l.space, since, limit)?;
    let more = all.len() as i64 == limit;
    let next = all.last().map(|e| e.seq).unwrap_or(since);
    let mut out = vec![];
    for e in all {
        if visible(s, &e, l.backfill_from)? {
            out.push(e);
        }
    }
    Ok((out, next, more))
}

/// [`entries_for`], no more than a batch over a carrier holds.
pub fn entries_within(
    s: &Store,
    l: &Link,
    since: i64,
    limit: i64,
    batch: Option<crate::mesh::Batch>,
) -> Result<(Vec<LogEntry>, i64, bool)> {
    let limit = batch.map_or(limit, |b| b.entries.min(limit));
    let (mut entries, mut next, mut more) = entries_for(s, l, since, limit)?;
    if let Some(b) = batch {
        let n = crate::mesh::fit(&entries, b);
        if n < entries.len() {
            entries.truncate(n);
            next = entries.last().map_or(since, |e| e.seq);
            more = true;
        }
    }
    Ok((entries, next, more))
}

fn entry_events(entries: &[LogEntry]) -> Vec<&Signed> {
    let mut v: Vec<&Signed> = entries.iter().map(|e| &e.event).collect();
    v.extend(entries.iter().filter_map(|e| e.redaction.as_ref()));
    v
}

/// Apply entries from the host to our copy, in order, after the link's
/// cursor. Stops at the first that doesn't apply, and records why.
///
/// That goes for one made by a newer version too (spec §4.7): our copy is
/// a log in its own right, with its own numbers, which our people's devices
/// follow, so nothing can be put into it later. It waits there, and goes on
/// from the same entry once this server is updated.
pub fn apply_from_host(
    s: &mut Store,
    l: &Link,
    entries: &[Value],
    accounts: &[Value],
    devices: &[DeviceInfo],
    next: i64,
) -> Result<(usize, i64)> {
    let me = settings(s).domain;
    import_directory(s, &me, &l.peer, false, accounts, devices)?;
    // The cursor as it is now: a pull may have moved it since `l` was read.
    let start = link(s, &l.id)?.map(|x| x.cursor).unwrap_or(l.cursor);
    let mut cursor = start;
    let mut applied = 0;
    for raw in entries {
        if raw["seq"].as_i64().is_some_and(|n| n <= cursor) {
            continue;
        }
        let e = &match entry_for_partner(s, raw) {
            Ok(e) => e,
            Err(err) => {
                set_link(
                    s,
                    &l.id,
                    "cursor = ?2, error = ?3",
                    &[&cursor, &err.to_string()],
                )?;
                return Err(err);
            }
        };
        if e.event.event.space != l.space {
            let msg = format!("the host sent an event of another space ({})", e.event.id);
            set_link(s, &l.id, "error = ?2", &[&msg])?;
            bail!("forbidden: {msg}");
        }
        match s.replica_apply_next(e) {
            Ok(Some(_)) => applied += 1,
            Ok(None) => {}
            Err(err) => {
                let msg = format!(
                    "entry {} (host seq {}) doesn't apply: {err}",
                    e.event.id, e.seq
                );
                set_link(s, &l.id, "cursor = ?2, error = ?3", &[&cursor, &msg])?;
                bail!("{msg}");
            }
        }
        cursor = e.seq;
    }
    cursor = cursor.max(next.max(start));
    let none: Option<String> = None;
    set_link(
        s,
        &l.id,
        "cursor = ?2, error = ?3, pulled_at = ?4",
        &[&cursor, &none, &now_ms()],
    )?;
    Ok((applied, cursor))
}

// MARK: replication

/// Pull a partner link's copy up to date from the host.
pub async fn pull(srv: &Shared, link_id: &str) -> Result<usize> {
    let mut total = 0;
    for _ in 0..1000 {
        let l = srv.with_store(|s| link(s, link_id))?.context("not found")?;
        ensure!(
            l.role == "partner" && l.state == "active",
            "invalid: link isn't active"
        );
        let (url, limit) = srv.with_store(|s| {
            let limit = crate::mesh::batch_for(s, &l.peer).map_or(MAX_ENTRIES, |b| b.entries);
            Ok((pinned(s, &l.peer)?.map(|p| p.url), limit))
        })?;
        let url = url.context("no peer")?;
        let r = send(
            srv,
            &url,
            "GET",
            &format!(
                "/v1/federation/spaces/{}/events?since={}&limit={limit}",
                l.space, l.cursor
            ),
            None,
        )
        .await?;
        let entries = r["entries"].as_array().cloned().unwrap_or_default();
        let accounts: Vec<Value> =
            serde_json::from_value(r["accounts"].clone()).unwrap_or_default();
        let devices: Vec<DeviceInfo> =
            serde_json::from_value(r["devices"].clone()).unwrap_or_default();
        let next = r["next"].as_i64().unwrap_or(l.cursor);
        let (n, _) =
            srv.with_store(|s| apply_from_host(s, &l, &entries, &accounts, &devices, next))?;
        total += n;
        if n > 0 {
            srv.notify_pub();
        }
        if !r["more"].as_bool().unwrap_or(false) {
            break;
        }
    }
    Ok(total)
}

/// Push a host link's new entries to the partner. Answers how many went.
pub async fn push(srv: &Shared, link_id: &str) -> Result<usize> {
    let (l, me) = srv.with_store(|s| Ok((link(s, link_id)?, settings(s).domain)))?;
    let l = l.context("not found")?;
    ensure!(
        l.role == "host" && l.state == "active",
        "invalid: link isn't active"
    );
    let (entries, next, accounts, devices) = srv.with_store(|s| {
        let b = crate::mesh::batch_for(s, &l.peer);
        let (entries, next, _) = entries_within(s, &l, l.cursor, 500, b)?;
        let (a, d) = directory_for(s, &me, &entry_events(&entries))?;
        Ok((entries, next, a, d))
    })?;
    if next <= l.cursor {
        return Ok(0);
    }
    let url = srv
        .with_store(|s| Ok(pinned(s, &l.peer)?.map(|p| p.url)))?
        .context("no peer")?;
    let body = json!({"link": l.id, "after": l.cursor, "next": next, "entries": entries,
                      "accounts": accounts, "devices": devices});
    match send(srv, &url, "POST", "/v1/federation/push", Some(&body)).await {
        Ok(r) => {
            let cursor = r["cursor"].as_i64().unwrap_or(l.cursor).min(next);
            let none: Option<String> = None;
            srv.with_store(|s| {
                set_link(
                    s,
                    &l.id,
                    "cursor = ?2, tries = 0, next_try = 0, error = ?3",
                    &[&cursor, &none],
                )
            })?;
            // The rest of a small batch follows without waiting for news.
            if srv.with_store(|s| Ok(crate::mesh::batch_for(s, &l.peer).is_some()))? {
                srv.stir.send_replace(());
            }
            Ok(entries.len())
        }
        Err(e) => {
            let tries = l.tries + 1;
            let wait = (2_000i64 << tries.min(8)).min(300_000);
            let msg = e.to_string();
            srv.with_store(|s| {
                set_link(
                    s,
                    &l.id,
                    "tries = ?2, next_try = ?3, error = ?4",
                    &[&tries, &(now_ms() + wait), &msg],
                )
            })?;
            Err(e)
        }
    }
}

/// What became of one queued event.
#[derive(Debug, Clone)]
pub enum Outcome {
    Accepted(i64),
    Refused(String),
    Queued,
}

/// Forward a partner link's queued events to the host. Events older than
/// [`fed::QUEUE_DAYS`] are dropped.
pub async fn forward(srv: &Shared, link_id: &str) -> Result<HashMap<String, Outcome>> {
    let mut out = HashMap::new();
    let (l, me) = srv.with_store(|s| Ok((link(s, link_id)?, settings(s).domain)))?;
    let l = l.context("not found")?;
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE fed_outbox SET error = 'expired: the host was away for too long' WHERE link = ?1 AND queued_at < ?2 AND error IS NULL",
            params![l.id, now_ms() - fed::QUEUE_DAYS * DAY_MS],
        )?;
        Ok(())
    })?;
    loop {
        let batch: Vec<(String, String)> = srv.with_store(|s| {
            let mut st = s.conn().prepare(
                "SELECT id, json FROM fed_outbox WHERE link = ?1 AND error IS NULL ORDER BY queued_at, rowid LIMIT 200",
            )?;
            let rows = st
                .query_map([&l.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let mut batch = batch;
        let mut events: Vec<Signed> = batch
            .iter()
            .map(|(_, j)| serde_json::from_str(j))
            .collect::<Result<_, _>>()?;
        if let Some(b) = srv.with_store(|s| Ok(crate::mesh::batch_for(s, &l.peer)))? {
            // Files wait for a direct connection; text doesn't wait for them.
            let waits = |e: &Signed| {
                matches!(
                    e.event.op,
                    Op::Attach { on: true, .. } | Op::DocVersion { .. }
                )
            };
            events.retain(|e| {
                if waits(e) {
                    out.insert(e.id.clone(), Outcome::Queued);
                }
                !waits(e)
            });
            events.truncate(crate::mesh::fit(&events, b));
            batch.retain(|(id, _)| events.iter().any(|e| e.id == *id));
        }
        if batch.is_empty() {
            return Ok(out);
        }
        let (accounts, devices) =
            srv.with_store(|s| directory_for(s, &me, &events.iter().collect::<Vec<_>>()))?;
        let accounts: Vec<Value> = accounts.into_iter().filter(|a| a["home"] == me).collect();
        let devices: Vec<DeviceInfo> = srv.with_store(|s| {
            Ok(devices
                .into_iter()
                .filter(|d| home_of(s, &d.account).ok().flatten().is_none())
                .collect())
        })?;
        let url = srv
            .with_store(|s| Ok(pinned(s, &l.peer)?.map(|p| p.url)))?
            .context("no peer")?;
        // Files go to the host before the events that attach them (§14.9).
        // A host that is away keeps the batch queued; a file it refuses
        // leaves the event to be refused with the reason.
        let mut pushed = Ok(());
        for ev in &events {
            if let Op::Attach { file, on: true, .. } | Op::DocVersion { file, .. } = &ev.event.op {
                if let Err(e) = files::push(srv, &l, &ev.event.author, file).await {
                    let m = e.to_string();
                    if m.starts_with("offline:") || m.starts_with("slow down") {
                        pushed = Err(e);
                        break;
                    }
                    crate::admin::log(
                        "warning",
                        format!("federation: the host refused file {}: {m}", file.id),
                    );
                }
            }
        }
        let sent = match pushed {
            Ok(()) => {
                let body = json!({"link": l.id, "events": events, "accounts": accounts,
                                  "devices": devices});
                send(srv, &url, "POST", "/v1/federation/events", Some(&body)).await
            }
            Err(e) => Err(e),
        };
        match sent {
            Ok(r) => {
                let results = r["results"].as_array().cloned().unwrap_or_default();
                srv.with_store(|s| {
                    for res in &results {
                        let id = res["id"].as_str().unwrap_or("");
                        let o = match res["seq"].as_i64() {
                            Some(q) => Outcome::Accepted(q),
                            None => {
                                let e = res["error"].as_str().unwrap_or("refused").to_string();
                                let msg = format!("the host refused {id}: {e}");
                                set_link(s, &l.id, "error = ?2", &[&msg])?;
                                Outcome::Refused(e)
                            }
                        };
                        s.conn()
                            .execute("DELETE FROM fed_outbox WHERE id = ?1", [id])?;
                        out.insert(id.to_string(), o);
                    }
                    set_link(s, &l.id, "tries = 0, next_try = 0", &[])
                })?;
                if results.len() < batch.len() {
                    return Ok(out);
                }
            }
            Err(e)
                if e.to_string().starts_with("offline:")
                    || e.to_string().starts_with("slow down") =>
            {
                let tries = l.tries + 1;
                let wait = (2_000i64 << tries.min(8)).min(300_000);
                let msg = e.to_string();
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE fed_outbox SET tries = tries + 1 WHERE link = ?1",
                        [&l.id],
                    )?;
                    set_link(
                        s,
                        &l.id,
                        "tries = ?2, next_try = ?3, error = ?4",
                        &[&tries, &(now_ms() + wait), &msg],
                    )
                })?;
                for (id, _) in batch {
                    out.insert(id, Outcome::Queued);
                }
                return Ok(out);
            }
            Err(e) => {
                // The host refused the whole batch (the link ended, say).
                let msg = e.to_string();
                srv.with_store(|s| {
                    for (id, _) in &batch {
                        s.conn()
                            .execute("DELETE FROM fed_outbox WHERE id = ?1", [id])?;
                    }
                    set_link(s, &l.id, "error = ?2", &[&msg])
                })?;
                for (id, _) in batch {
                    out.insert(id, Outcome::Refused(msg.clone()));
                }
                return Ok(out);
            }
        }
    }
}

/// Events a partner's own members sent for a shared space it keeps a copy
/// of: checked here (signature, the secret firewall, the link and the
/// partner's policy), queued, and forwarded to the host. The answer for
/// each is the host's (its seq, or its refusal), or `queued` while the host
/// is away.
pub async fn from_clients(srv: &Shared, events: Vec<(usize, Signed)>) -> Vec<(usize, Value)> {
    let mut out = vec![];
    let mut queued: Vec<(usize, String, String)> = vec![];
    for (i, ev) in events {
        let r = srv.with_store(|s| {
            let l = replica_link(s, &ev.event.space)?.context("not found")?;
            ensure!(
                l.state == "active",
                "forbidden: this shared space is read-only here: the link with {} is {}",
                l.peer,
                l.state
            );
            s.verify(&ev)?;
            guard::check_event(s, &ev)?;
            if let Op::MemberSet { account, .. } = &ev.event.op {
                if home_of(s, account)?.is_none()
                    && s.account(account)?.is_some_and(|a| a.agent)
                    && !l.policy.agents
                {
                    bail!("forbidden: this company's policy keeps its agents out of shared spaces");
                }
            }
            s.conn().execute(
                "INSERT OR IGNORE INTO fed_outbox(id, link, json, queued_at) VALUES (?1, ?2, ?3, ?4)",
                params![ev.id, l.id, serde_json::to_string(&ev)?, now_ms()],
            )?;
            Ok(l.id)
        });
        match r {
            Ok(link) => queued.push((i, ev.id.clone(), link)),
            Err(e) => out.push((i, json!({"id": ev.id, "error": e.to_string()}))),
        }
    }
    let links: BTreeSet<String> = queued.iter().map(|q| q.2.clone()).collect();
    let mut outcomes = HashMap::new();
    for l in &links {
        // Nobody waits for an answer over a carrier: the replication round
        // forwards these.
        let far = srv.with_store(|s| {
            Ok(link(s, l)?.is_some_and(|l| crate::mesh::batch_for(s, &l.peer).is_some()))
        });
        if far.unwrap_or(false) {
            srv.stir.send_replace(());
            continue;
        }
        match forward(srv, l).await {
            Ok(m) => outcomes.extend(m),
            Err(e) => crate::admin::log("warning", format!("federation: forwarding failed: {e}")),
        }
        let _ = pull(srv, l).await;
    }
    for (i, id, _) in queued {
        let v = match outcomes.get(&id) {
            Some(Outcome::Accepted(seq)) => json!({"id": id, "seq": seq}),
            Some(Outcome::Refused(e)) => json!({"id": id, "error": e}),
            _ => json!({"id": id, "seq": 0, "queued": true}),
        };
        out.push((i, v));
    }
    out
}

/// Apply an event as the federation agent.
pub fn apply_as_agent(srv: &Server, space: &str, op: Op) -> Result<i64> {
    let seq = srv.with_store(|s| {
        let (a, k) = agent(s)?;
        let ev = Event::new(space, &a, &k.public().id(), op).sign(&k);
        Ok(s.host_apply(&ev)?.seq)
    })?;
    srv.notify_pub();
    Ok(seq)
}

/// Take a partner company out of a space: the federation agent removes
/// every member from that company, and the link ends in `state`.
pub fn remove_company(srv: &Server, l: &Link, state: &str) -> Result<usize> {
    // The link ends first, so the removals below aren't sent: the partner
    // keeps its copy as it was, its people included.
    srv.with_store(|s| set_link(s, &l.id, "state = ?2", &[&state]))?;
    let members: Vec<String> = srv.with_store(|s| {
        let mut st = s.conn().prepare(
            "SELECT m.account FROM members m JOIN fed_accounts f ON f.account = m.account
             WHERE m.space = ?1 AND f.home = ?2",
        )?;
        let rows = st
            .query_map(params![l.space, l.peer], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })?;
    let mut n = 0;
    for m in &members {
        match apply_as_agent(srv, &l.space, Op::MemberRemove { account: m.clone() }) {
            Ok(_) => n += 1,
            Err(e) => crate::admin::log("warning", format!("federation: removing {m}: {e}")),
        }
    }
    Ok(n)
}

/// What a round of replication did.
#[derive(Default)]
struct Done {
    pushed: usize,
    forwarded: usize,
    pulled: usize,
    errors: Vec<Value>,
}

/// One link's part of a round.
async fn replicate(srv: &Shared, l: &Link, all: bool, done: &mut Done) {
    let due = all || l.next_try <= now_ms();
    let every = srv
        .with_store(|s| Ok(crate::mesh::batch_for(s, &l.peer)))
        .ok()
        .flatten()
        .map_or(30_000, |b| b.pull_every_ms);
    if l.role == "host" {
        let behind = srv
            .with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT coalesce(max(seq), 0) FROM events WHERE space = ?1",
                    [&l.space],
                    |r| r.get::<_, i64>(0),
                )? > l.cursor)
            })
            .unwrap_or(false);
        if behind && due {
            match push(srv, &l.id).await {
                Ok(n) => done.pushed += n,
                Err(e) => done
                    .errors
                    .push(json!({"link": l.id, "error": e.to_string()})),
            }
        }
    } else {
        let waiting: bool = srv
            .with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM fed_outbox WHERE link = ?1 AND error IS NULL)",
                    [&l.id],
                    |r| r.get(0),
                )?)
            })
            .unwrap_or(false);
        if waiting && due {
            if let Ok(m) = forward(srv, &l.id).await {
                done.forwarded += m
                    .values()
                    .filter(|o| matches!(o, Outcome::Accepted(_)))
                    .count();
            }
        }
        if all || now_ms() - l.pulled_at > every {
            match pull(srv, &l.id).await {
                Ok(n) => done.pulled += n,
                Err(e) => done
                    .errors
                    .push(json!({"link": l.id, "error": e.to_string()})),
            }
        }
    }
}

/// One round of replication: push to partners, forward queued events to
/// hosts, and pull from hosts. `all` ignores waits and backoff.
pub async fn round(srv: &Shared, all: bool) -> Value {
    let links = match srv.with_store(|s| links_where(s, "state = 'active'", &[])) {
        Ok(l) => l,
        Err(_) => return json!({}),
    };
    let mut done = Done::default();
    for l in links {
        let far = srv
            .with_store(|s| Ok(crate::mesh::batch_for(s, &l.peer).is_some()))
            .unwrap_or(false);
        if far {
            // Over a carrier a round may take minutes: on its own, so that
            // other links don't wait for it.
            if let Some(claim) = crate::mesh::Mesh::claim(srv, &l.id) {
                let srv = srv.clone();
                tokio::spawn(async move {
                    let mut done = Done::default();
                    crate::mesh::patiently(replicate(&srv, &l, all, &mut done)).await;
                    drop(claim);
                });
            }
        } else {
            replicate(srv, &l, all, &mut done).await;
        }
    }
    let Done {
        pushed,
        forwarded,
        pulled,
        errors,
    } = done;
    let mirrored = forks::mirror_all(srv, all).await;
    json!({"pushed": pushed, "forwarded": forwarded, "pulled": pulled, "mirrored": mirrored,
           "errors": errors})
}

/// Replication in the background: woken by every new event, and every few
/// seconds for retries and pulls.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut rx = srv.stir.subscribe();
        loop {
            let on = srv.with_store(|s| Ok(settings(s).enabled)).unwrap_or(false);
            if on {
                round(&srv, false).await;
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), rx.changed()).await;
            // Let a burst of events settle into one push.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
}

/// A link's public view, with the peer and the policies on it.
pub fn link_json(s: &Store, l: &Link) -> Result<Value> {
    let mut v = serde_json::to_value(l)?;
    let queued: i64 = s.conn().query_row(
        "SELECT count(*) FROM fed_outbox WHERE link = ?1 AND error IS NULL",
        [&l.id],
        |r| r.get(0),
    )?;
    let members: i64 = s.conn().query_row(
        "SELECT count(*) FROM members m JOIN fed_accounts f ON f.account = m.account
         WHERE m.space = ?1 AND f.home = ?2",
        params![l.space, l.peer],
        |r| r.get(0),
    )?;
    v["queued"] = json!(queued);
    v["partner_members"] = json!(members);
    v["host"] = json!(if l.role == "host" {
        settings(s).domain
    } else {
        l.peer.clone()
    });
    v["peer_key_id"] = json!(pinned(s, &l.peer)?.map(|p| p.key_id));
    v["via_hub"] = json!(crate::hub::via_hub(s, &l.peer));
    v["via_carrier"] = json!(crate::mesh::via(s, &l.peer));
    Ok(v)
}

/// Make the invite for a new host link and record it (spec §14.5).
#[allow(clippy::too_many_arguments)]
pub fn make_invite(
    s: &Store,
    space: &str,
    by: &str,
    peer: &Peer,
    rules: &Rules,
    backfill: Backfill,
    days: i64,
) -> Result<(Invite, String)> {
    let st = settings(s);
    let k = key(s)?;
    let (name, topic): (String, String) = s.conn().query_row(
        "SELECT name, topic FROM spaces WHERE id = ?1",
        [space],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let id = new_id("fl");
    let now = now_ms();
    let from = match backfill {
        Backfill::Full => 0,
        Backfill::FromNow => s.last_seq()? + 1,
    };
    let inv = Invite {
        v: 1,
        id: id.clone(),
        space: space.to_string(),
        space_name: name.clone(),
        topic,
        host: st.domain.clone(),
        host_key: String::new(),
        to: peer.domain.clone(),
        rules: rules.clone(),
        backfill,
        created_at: now,
        expires_at: now + days.clamp(1, fed::MAX_INVITE_DAYS) * DAY_MS,
        sig: String::new(),
    }
    .sign(&k);
    let code = fed::verification_code(&id, &inv.host_key, &peer.key);
    // This one takes the place of tries that never got there.
    s.conn().execute(
        "DELETE FROM fed_links WHERE space = ?1 AND peer = ?2 AND role = 'host' AND state = 'failed'",
        [space, &peer.domain],
    )?;
    s.conn().execute(
        "INSERT INTO fed_links(id, space, space_name, role, peer, state, rules, backfill, backfill_from,
                               code, invite, expires_at, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'host', ?4, 'invited', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            id,
            space,
            name,
            peer.domain,
            serde_json::to_string(rules)?,
            if backfill == Backfill::FromNow { "from_now" } else { "full" },
            from,
            code,
            serde_json::to_string(&inv)?,
            inv.expires_at,
            by,
            now
        ],
    )?;
    Ok((inv, code))
}

/// Record an invite received from a host, for our admin to accept.
pub fn receive_invite(s: &Store, inv: &Invite, from: &str) -> Result<Value> {
    let st = settings(s);
    inv.check(&st.domain, now_ms())?;
    ensure!(inv.host == from, "forbidden: the invite names another host");
    let p = pinned(s, from)?.context("forbidden: unknown host")?;
    ensure!(
        p.key == inv.host_key,
        "forbidden: the invite isn't signed with the host's key"
    );
    if let Some(l) = link(s, &inv.id)? {
        ensure!(
            l.role == "partner" && l.peer == from && l.state == "pending",
            "forbidden: this invite was already used"
        );
        return Ok(json!({"link": l.id, "state": l.state}));
    }
    ensure!(
        replica_link(s, &inv.space)?.is_none_or(|l| l.state != "active"),
        "invalid: this server already shares that space"
    );
    let mine = key(s)?.public().to_b64();
    let code = fed::verification_code(&inv.id, &inv.host_key, &mine);
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO fed_links(id, space, space_name, role, peer, state, rules, backfill, code, invite,
                               expires_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'partner', ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
        params![
            inv.id,
            inv.space,
            inv.space_name,
            from,
            serde_json::to_string(&inv.rules)?,
            if inv.backfill == Backfill::FromNow { "from_now" } else { "full" },
            code,
            serde_json::to_string(inv)?,
            inv.expires_at,
            now
        ],
    )?;
    db::audit(
        s,
        "-",
        "federation_invite_received",
        &format!("{} from {from} for {}", inv.id, inv.space),
    )?;
    Ok(json!({"link": inv.id, "state": "pending"}))
}

/// The partner's accounts on a delegate's behalf: the delegate and its devices.
pub fn delegate_directory(
    s: &Store,
    me: &str,
    account: &str,
) -> Result<(Vec<Value>, Vec<DeviceInfo>)> {
    let a = s.account(account)?.context("no such account")?;
    Ok((
        vec![json!({"id": a.id, "handle": a.handle, "name": a.name, "agent": a.agent, "home": me})],
        crate::hidden::devices_for_others(s, account)?,
    ))
}

/// The host's side of an accept: the link must be one we invited this
/// peer to, still open and unexpired (each invite is used once). Records
/// the partner's policy and its delegate.
pub fn host_accept(s: &Store, from: &str, body: &Value) -> Result<(Link, String)> {
    let id = body["link"].as_str().context("invalid: link")?;
    let l = link(s, id)?.context("not found")?;
    ensure!(l.role == "host" && l.peer == from, "not found");
    ensure!(
        l.state == "invited",
        "forbidden: this invite was already used"
    );
    ensure!(
        l.expires_at.is_some_and(|e| e > now_ms()),
        "forbidden: the invite has expired"
    );
    let policy: Policy = serde_json::from_value(body["policy"].clone()).unwrap_or_default();
    policy.check(&l.rules)?;
    let accounts: Vec<Value> = serde_json::from_value(body["accounts"].clone()).unwrap_or_default();
    let devices: Vec<DeviceInfo> =
        serde_json::from_value(body["devices"].clone()).unwrap_or_default();
    let delegate = body["delegate"]
        .as_str()
        .context("invalid: delegate")?
        .to_string();
    let me = settings(s).domain;
    import_directory(s, &me, from, true, &accounts, &devices)?;
    ensure!(
        home_of(s, &delegate)?.as_deref() == Some(from),
        "invalid: the delegate must be one of {from}'s people"
    );
    set_link(
        s,
        &l.id,
        "state = 'active', policy = ?2, delegate = ?3, cursor = 0, error = NULL",
        &[&serde_json::to_string(&policy)?, &delegate],
    )?;
    db::audit(
        s,
        "-",
        "federation_accepted",
        &format!("{} by {from} for {}", l.id, l.space),
    )?;
    Ok((link(s, id)?.context("vanished")?, delegate))
}

/// The role a partner's delegate gets: it adds and removes its company's
/// people (and only them, see [`host_guard`]).
pub const DELEGATE_ROLE: Role = Role::Admin;

#[cfg(test)]
mod discovery_tests {
    use super::*;

    pub(super) fn server(dir: &std::path::Path, name: &str) -> Shared {
        let store = Store::open(&dir.join(format!("{name}.db")), &[9u8; 32]).unwrap();
        crate::Server::new(
            store,
            crate::Config {
                name: name.into(),
                open_registration: true,
                public_url: "http://127.0.0.1".into(),
                memory_vault: None,
                library_vault: None,
                dht_peers: vec![],
                data_dir: None,
                signpost: false,
                signpost_keys: vec![],
            },
        )
        .unwrap()
    }

    fn set(srv: &Shared, f: impl FnOnce(&mut Settings)) {
        srv.with_store(|s| {
            let mut st = settings(s);
            f(&mut st);
            save_settings(s, &st)
        })
        .unwrap();
    }

    /// Security review item 8: discovery doesn't reach a private network
    /// (a loopback port marked private stands in for a release build's
    /// LAN) unless the admin lists the host in `hosts`, and its errors
    /// never carry the connection's own error.
    #[test]
    fn discovery_stays_off_private_networks_unless_listed() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let b = server(dir.path(), "b");
        let l = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = l.local_addr().unwrap().port();
        let burl = format!("http://127.0.0.1:{port}");
        set(&b, |st| {
            st.enabled = true;
            st.domain = "b.test".into();
            st.url = burl.clone();
        });
        rt.spawn(crate::serve(b.clone(), l, None));
        crate::outbound::treat_loopback_port_as_private_for_tests(port);
        let a = server(dir.path(), "a");
        set(&a, |st| {
            st.enabled = true;
            st.domain = "a.test".into();
            st.url = "http://127.0.0.1:9".into();
        });
        rt.block_on(async {
            // A fork link without a domain probes the address it names.
            let e = probe(&a, &burl).await.unwrap_err().to_string();
            assert!(
                e.starts_with("forbidden:") && e.contains("private network"),
                "{e}"
            );
            assert!(discover(&a, "b.test").await.is_err());
            assert!(reachable(&a, &burl).await.is_err());

            // Listed in `hosts`: found, and reachable by that address.
            set(&a, |st| {
                st.hosts.insert("b.test".into(), burl.clone());
            });
            let p = discover(&a, "b.test").await.unwrap();
            assert_eq!(
                (p.domain.as_str(), p.url.as_str()),
                ("b.test", burl.as_str())
            );
            assert!(probe(&a, &burl).await.is_ok());
            assert!(reachable(&a, &format!("{burl}/v1/federation"))
                .await
                .is_ok());

            // Another port on that machine isn't listed.
            let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let oport = other.local_addr().unwrap().port();
            drop(other);
            crate::outbound::treat_loopback_port_as_private_for_tests(oport);
            let e = probe(&a, &format!("http://127.0.0.1:{oport}"))
                .await
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("forbidden:"), "{e}");

            // A server that doesn't answer: said so, without the
            // connection's error.
            let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gport = gone.local_addr().unwrap().port();
            drop(gone);
            let e = probe(&a, &format!("http://127.0.0.1:{gport}"))
                .await
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("not found:"), "{e}");
            assert!(!e.to_lowercase().contains("connect"), "{e}");
            assert!(!e.to_lowercase().contains("refused"), "{e}");
        });
        // Hub listings: an address private as written is left out unless
        // listed.
        let mut st = Settings::default();
        assert!(listable(&st, "https://hub-listed.example.com/join/x"));
        assert!(!listable(&st, "https://10.0.0.5/join/x"));
        assert!(!listable(&st, "https://intranet/join/x"));
        st.hosts
            .insert("c.example.com".into(), "https://10.0.0.5".into());
        assert!(listable(&st, "https://10.0.0.5/join/x"));
        assert!(!listable(&st, "https://10.0.0.6/join/x"));
        rt.shutdown_timeout(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod newer_tests {
    use super::*;
    use blastfurnace_proto::{new_id, newer::sign_raw, DeviceKey, Event, Op, SpaceKind};

    /// A partner's copy is a log of its own: it can't keep an entry aside
    /// and put it in later, so it stops at one it can't read and says why,
    /// and goes on from there once updated (spec §4.7, §14.6).
    #[test]
    fn a_partner_stops_at_an_entry_it_cant_read() {
        let dir = tempfile::tempdir().unwrap();
        let srv = discovery_tests::server(dir.path(), "beta");
        srv.with_store(check).unwrap();
    }

    fn check(s: &mut Store) -> Result<()> {
        let key = DeviceKey::generate();
        let dev = key.public();
        let (aiko, space) = (new_id("a"), new_id("s"));
        let accounts =
            vec![json!({"id": aiko, "handle": "aiko", "name": "Aiko", "home": "alpha.test"})];
        let devices = vec![DeviceInfo {
            id: dev.id(),
            account: aiko.clone(),
            public: dev.to_b64(),
            name: "Mac".into(),
            revoked: false,
        }];
        s.conn()
            .execute(
                "INSERT INTO fed_links(id, space, space_name, role, peer, state, rules, backfill, code,
                                       created_at, updated_at)
                 VALUES ('l_1', ?1, 'Joint', 'partner', 'alpha.test', 'active', ?2, 'full', 'x', 0, 0)",
                params![space, serde_json::to_string(&Rules::default()).unwrap()],
            )
            .unwrap();
        let l = link(s, "l_1").unwrap().unwrap();
        let ev = |op: Op| Event::new(&space, &aiko, &dev.id(), op).sign(&key);
        let entry = |seq: i64, e: Value| json!({"seq": seq, "event": e});
        let create = ev(Op::SpaceCreate {
            name: "Joint".into(),
            topic: "".into(),
            space_kind: SpaceKind::Closed,
            project: false,
            e2ee: false,
        });
        let future = sign_raw(
            json!({"v": 1, "space": space, "author": aiko, "device": dev.id(), "ts": 1,
                   "op": {"kind": "hologram_set", "hologram": "h_1"}}),
            &key,
        );
        let post = ev(Op::PostCreate {
            post: new_id("p"),
            title: "After".into(),
            body: "".into(),
            post_type: Default::default(),
            no_bump: false,
            card: None,
        });
        let entries = [
            entry(1, json!(create)),
            entry(2, future),
            entry(3, json!(post)),
        ];
        let e = apply_from_host(s, &l, &entries, &accounts, &devices, 3)
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with("unsupported:") && e.contains("newer version"),
            "{e}"
        );
        let now = link(s, "l_1").unwrap().unwrap();
        assert_eq!(now.cursor, 1);
        assert_eq!(now.error.as_deref(), Some(e.as_str()));
        assert!(s.has_event(&create.id)?);
        assert!(!s.has_event(&post.id)?);
        // Pulled again, it stops at the same place.
        let e = apply_from_host(s, &now, &entries, &accounts, &devices, 3)
            .unwrap_err()
            .to_string();
        assert!(e.contains("host seq 2"), "{e}");
        assert_eq!(link(s, "l_1").unwrap().unwrap().cursor, 1);
        // An altered event of a known kind is refused as ever.
        let mut bad = json!(post);
        bad["event"]["op"]["title"] = json!("Altered");
        let e = apply_from_host(s, &now, &[entry(2, bad)], &accounts, &devices, 2)
            .unwrap_err()
            .to_string();
        assert!(e.contains("doesn't apply"), "{e}");
        assert!(!e.contains("newer"), "{e}");
        Ok(())
    }
}
