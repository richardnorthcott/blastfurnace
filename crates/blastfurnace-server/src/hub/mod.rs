// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's hub client (spec §16).
//!
//! A hub is one optional peer, never an authority and never required:
//! servers always find each other through DNS, their well-known documents
//! and the discovery table, and federate directly. An admin may point the
//! server at any hub that speaks the open hub protocol, pin its key, and
//! turn on each service on its own (all are off by default):
//!
//! - **directory**: publish this server's signed profile so others can find
//!   it by name or domain, and look others up; a verified badge after a DNS
//!   TXT proof. Federation discovery asks the hub last, after DNS, the
//!   well-known document and the discovery table.
//! - **invites**: one link that resolves to the right server for an invite,
//!   or says the company has no server yet.
//! - **relay**: store and forward for servers behind NAT or offline. Every
//!   relayed request keeps its own RFC 9421 signature and is sealed to the
//!   receiver's relay key, so the hub sees only who, when and how much.
//! - **push**: content-free wake-ups for devices, for servers without their
//!   own APNs or FCM keys.
//! - **blocklist**: the hub's signed list of abusive domains and keys,
//!   added to federation's own blocks.
//! - **reports**: abuse reports that reach the reported server's admin.
//!
//! Every hub answer is signed with the hub's key and bound to the request's
//! nonce ([`blastfurnace_proto::hub::open_answer`]), so a tampered answer is
//! refused.

pub mod listings;
pub mod routes;

use crate::federation::{self as fed, Peer};
use crate::{db, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Body;
use blastfurnace_engine::Store;
use blastfurnace_proto::federation::{follow_rotations, key_id, normalize_domain, valid_domain};
use blastfurnace_proto::hub::{self as wire, Profile, Relayed, Reply, Sealed};
use blastfurnace_proto::{b64, httpsig, new_id, now_ms, unb64, PublicDeviceKey};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_peers(
    domain TEXT PRIMARY KEY,
    relay_key TEXT NOT NULL DEFAULT '',
    relay INTEGER NOT NULL DEFAULT 0,
    verified INTEGER NOT NULL DEFAULT 0,
    seen_at INTEGER NOT NULL,
    direct_failed_at INTEGER NOT NULL DEFAULT 0,
    relayed_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS hub_blocks(
    kind TEXT NOT NULL,
    value TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(kind, value)
);
CREATE TABLE IF NOT EXISTS hub_reports(
    id TEXT PRIMARY KEY,
    direction TEXT NOT NULL,
    peer TEXT NOT NULL,
    about TEXT NOT NULL,
    reason TEXT NOT NULL,
    details TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hub_push(
    device TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    platform TEXT NOT NULL,
    handle TEXT NOT NULL,
    at INTEGER NOT NULL,
    woken_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS hub_relay_seen(
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hub_listings(
    kind TEXT NOT NULL,
    local TEXT NOT NULL,
    id TEXT NOT NULL DEFAULT '',
    want INTEGER NOT NULL DEFAULT 0,
    published_at INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    PRIMARY KEY(kind, local)
);
"#;

/// How long a sender waits for the answer to a relayed request before
/// treating the peer as away (the request stays at the relay).
const REPLY_WAIT: Duration = Duration::from_secs(30);
/// How long a long poll of the relay waits.
const POLL_WAIT_S: u64 = 20;
/// After a direct attempt fails, go straight to the relay for this long.
const DIRECT_RETRY_MS: i64 = 10 * 60 * 1000;
/// A space shows "through the hub" while its peer was relayed this recently.
const VIA_HUB_MS: i64 = 24 * 3600 * 1000;
/// Republish the profile this often.
const PUBLISH_EVERY_MS: i64 = 30 * 60 * 1000;
/// Refresh the blocklist this often.
const BLOCKLIST_EVERY_MS: i64 = 3600 * 1000;
/// Fetch reports this often.
const REPORTS_EVERY_MS: i64 = 5 * 60 * 1000;
/// At most one wake-up per device this often.
const WAKE_EVERY_MS: i64 = 15_000;

// MARK: settings

/// Which hub services this server uses. Every one is off by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Services {
    #[serde(default)]
    pub directory: bool,
    #[serde(default)]
    pub invites: bool,
    #[serde(default)]
    pub relay: bool,
    #[serde(default)]
    pub push: bool,
    #[serde(default)]
    pub blocklist: bool,
    #[serde(default)]
    pub reports: bool,
}

impl Services {
    pub fn names(&self) -> Vec<String> {
        [
            ("directory", self.directory),
            ("invites", self.invites),
            ("relay", self.relay),
            ("push", self.push),
            ("blocklist", self.blocklist),
            ("reports", self.reports),
        ]
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(n, _)| n.to_string())
        .collect()
    }

    /// Services that need this server registered at the hub (all but the
    /// blocklist, which anyone may read).
    pub fn need_registration(&self) -> bool {
        self.directory || self.invites || self.relay || self.push || self.reports
    }

    fn set(&mut self, name: &str, on: bool) -> Result<()> {
        match name {
            "directory" => self.directory = on,
            "invites" => self.invites = on,
            "relay" => self.relay = on,
            "push" => self.push = on,
            "blocklist" => self.blocklist = on,
            "reports" => self.reports = on,
            other => bail!("invalid: unknown hub service {other:?}"),
        }
        Ok(())
    }
}

/// The admin's hub settings: the hub's address and pinned key, and the
/// services in use.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub url: String,
    /// The hub's public key (base64url), pinned by the admin or on first
    /// contact.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub services: Services,
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get("hub_settings")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn save_settings(s: &Store, st: &Settings) -> Result<()> {
    s.meta_set("hub_settings", &serde_json::to_string(st)?)
}

/// What the hub last said about this server, and what went wrong.
fn state(s: &Store) -> Value {
    s.meta_get("hub_state")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_else(|| json!({}))
}

fn set_state(s: &Store, f: impl FnOnce(&mut Value)) -> Result<()> {
    let mut v = state(s);
    f(&mut v);
    s.meta_set("hub_state", &v.to_string())
}

fn bump(s: &Store, counter: &str, error: Option<String>) {
    let _ = set_state(s, |v| {
        let n = v["relay"][counter].as_i64().unwrap_or(0) + 1;
        v["relay"][counter] = json!(n);
        if let Some(e) = error {
            v["relay"]["last_error"] = json!(e);
        }
    });
}

fn hub_key(st: &Settings) -> Result<PublicDeviceKey> {
    ensure!(
        !st.url.is_empty(),
        "invalid: no hub is set; set one with hub_settings"
    );
    PublicDeviceKey::from_b64(&st.key).context("invalid: the hub's pinned key is malformed")
}

/// This server's relay key seed, made on first use.
pub(crate) fn relay_seed(s: &Store) -> Result<Vec<u8>> {
    if let Some(k) = s.meta_get("hub_relay_seed")? {
        return unb64(&k);
    }
    let (seed, _) = wire::relay_keypair();
    s.meta_set("hub_relay_seed", &b64(&seed))?;
    Ok(seed)
}

// MARK: talking to the hub

fn http(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

/// Send a signed request to the hub (spec §16.2) and check its signed
/// answer against the pinned key; answers the body.
pub async fn call(
    srv: &Shared,
    method: &str,
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<Value> {
    let (st, k, me) =
        srv.with_store(|s| Ok((settings(s), fed::key(s)?, fed::settings(s).domain)))?;
    let pk = hub_key(&st)?;
    ensure!(
        valid_domain(&me),
        "invalid: set this server's federation domain first (federation_settings)"
    );
    let bytes = match body {
        Some(b) => serde_json::to_vec(b)?,
        None => Vec::new(),
    };
    let target = format!("{}{}{path}", st.url.trim_end_matches('/'), wire::PREFIX);
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let h = httpsig::sign_tagged(
        &k,
        &key_id(&k.public()),
        method,
        &target,
        &me,
        &bytes,
        now_ms() / 1000,
        &nonce,
        httpsig::HUB_TAG,
        httpsig::MAX_LIFETIME_S,
    );
    let c = http(timeout);
    let req = match method {
        "GET" => c.get(&target),
        "DELETE" => c.delete(&target),
        "PUT" => c
            .put(&target)
            .header("content-type", "application/json")
            .body(bytes),
        _ => c
            .post(&target)
            .header("content-type", "application/json")
            .body(bytes),
    }
    .header("signature-input", h.signature_input)
    .header("signature", h.signature)
    .header("content-digest", h.content_digest)
    .header(httpsig::FROM_HEADER, h.from);
    let r = req
        .send()
        .await
        .map_err(|e| anyhow!("offline: the hub can't be reached: {e}"))?;
    let status = r.status();
    let v: Value = crate::outbound::json_capped(r, 8 * 1024 * 1024).await;
    if !status.is_success() {
        let msg = v["error"].as_str().unwrap_or("refused").to_string();
        if status.as_u16() == 429 {
            bail!("slow down: the hub says {msg}");
        }
        if status.is_server_error() {
            bail!("offline: the hub says {msg}");
        }
        if msg.starts_with("not found")
            || msg.starts_with("forbidden")
            || msg.starts_with("invalid")
        {
            bail!("{msg}");
        }
        bail!("invalid: the hub says {msg}");
    }
    wire::open_answer(&pk, &nonce, &v, now_ms())
}

/// Read a hub's own description, to pin its key on first contact:
/// `{name, key, key_id, services, retention_days}`, signed by that key.
async fn info(url: &str) -> Result<Value> {
    ensure!(fed::url_ok(url), "invalid: the hub's address must be https");
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let r = http(Duration::from_secs(10))
        .get(format!(
            "{}{}?nonce={nonce}",
            url.trim_end_matches('/'),
            wire::PREFIX
        ))
        .send()
        .await
        .map_err(|e| anyhow!("offline: the hub can't be reached: {e}"))?
        .error_for_status()
        .map_err(|e| anyhow!("not found: no hub answers at {url} ({e})"))?;
    let v: Value = crate::outbound::read_capped(r, 256 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| anyhow!("not found: no hub answers at {url}"))?;
    let key = PublicDeviceKey::from_b64(v["body"]["key"].as_str().unwrap_or(""))
        .context("invalid: the hub's key is malformed")?;
    wire::open_answer(&key, &nonce, &v, now_ms())
}

// MARK: settings changes

/// Apply a settings change from the admin: `{url?, key?, services?}`.
/// A new address without a key pins the key the hub shows (the answer
/// includes its fingerprint for the admin to compare); a key that doesn't
/// match what the hub shows is refused.
pub async fn update_settings(srv: &Shared, b: &Value, by: &str) -> Result<()> {
    let mut st = srv.with_store(|s| Ok(settings(s)))?;
    let before = st.clone();
    if let Some(u) = b.get("url").and_then(Value::as_str) {
        let u = u.trim().trim_end_matches('/').to_string();
        if u != st.url {
            ensure!(
                u.is_empty() || fed::url_ok(&u),
                "invalid: the hub's address must start with https://"
            );
            st.url = u;
            st.key.clear();
            st.name.clear();
        }
    }
    if let Some(k) = b.get("key").and_then(Value::as_str) {
        let pk = PublicDeviceKey::from_b64(k.trim())
            .context("invalid: key is a hub public key (base64url)")?;
        st.key = pk.to_b64();
    }
    if let Some(sv) = b.get("services").and_then(Value::as_object) {
        for (name, on) in sv {
            st.services.set(name, on.as_bool().unwrap_or(false))?;
        }
    }
    if !st.url.is_empty() && (st.key.is_empty() || st.url != before.url || st.key != before.key) {
        let i = info(&st.url).await?;
        let shown = i["key"].as_str().unwrap_or("").to_string();
        if st.key.is_empty() {
            st.key = shown;
        } else {
            ensure!(
                shown == st.key,
                "forbidden: the hub at {} shows another key than the one given",
                st.url
            );
        }
        st.name = i["name"].as_str().unwrap_or("").chars().take(100).collect();
    }
    if st.url.is_empty() {
        st.services = Services::default();
    }
    let was_registered = before.services.need_registration() && !before.url.is_empty();
    // Leaving a hub (or every service that needs it): tell it to forget
    // this server, while the old settings still say where it is.
    if was_registered && (st.url != before.url || !st.services.need_registration()) {
        let me = srv.with_store(|s| Ok(fed::settings(s).domain))?;
        if let Err(e) = call(
            srv,
            "DELETE",
            &format!("/servers/{me}"),
            None,
            Duration::from_secs(15),
        )
        .await
        {
            crate::admin::log("warning", format!("hub: leaving {}: {e}", before.url));
        }
        srv.with_store(|s| s.meta_set("hub_state", "{}"))?;
    }
    srv.with_store(|s| {
        save_settings(s, &st)?;
        if !st.services.blocklist {
            s.conn().execute("DELETE FROM hub_blocks", [])?;
            s.meta_delete("hub_blocklist")?;
        }
        db::audit(
            s,
            by,
            "hub_settings",
            &format!("url={} services={}", st.url, st.services.names().join(",")),
        )
    })?;
    if st.services.need_registration() {
        publish(srv).await?;
    }
    if st.services.directory {
        let _ = listings::sync(srv).await;
    }
    if st.services.blocklist {
        let _ = refresh_blocklist(srv).await;
    }
    Ok(())
}

// MARK: directory

/// Make and sign this server's profile.
fn profile(srv: &Server, s: &Store) -> Result<Profile> {
    let st = settings(s);
    let f = fed::settings(s);
    ensure!(
        valid_domain(&f.domain) && !f.url.is_empty(),
        "invalid: set this server's federation domain and address first (federation_settings)"
    );
    let record = crate::dht::own_record(srv, s).ok();
    let name = record
        .as_ref()
        .map(|r| r.name.clone())
        .filter(|n| !n.trim().is_empty())
        .or_else(|| Some(srv.config.name.clone()).filter(|n| !n.trim().is_empty()))
        .unwrap_or_else(|| f.domain.clone());
    let relay_key = if st.services.relay {
        wire::relay_public(&relay_seed(s)?)?
    } else {
        String::new()
    };
    let company = crate::dht::company_key(s)?;
    Ok(Profile {
        v: 1,
        domain: f.domain.clone(),
        name,
        endpoint: format!("{}/v1/federation", f.url.trim_end_matches('/')),
        key: String::new(),
        key_id: String::new(),
        rotations: fed::recent_rotations(s),
        relay_key,
        services: st.services.names(),
        listed: st.services.directory && !srv.hidden(),
        record: record.filter(|_| !srv.hidden()),
        at: now_ms(),
        company_sig: String::new(),
        sig: String::new(),
    }
    .sign(&fed::key(s)?, Some(&company)))
}

/// Publish (or refresh) this server's profile at the hub.
pub async fn publish(srv: &Shared) -> Result<Value> {
    let (p, st) = srv.with_store(|s| Ok((profile(srv, s)?, settings(s))))?;
    ensure!(
        st.services.need_registration(),
        "invalid: turn on a hub service first (hub_settings)"
    );
    let r = call(
        srv,
        "PUT",
        &format!("/servers/{}", p.domain),
        Some(&serde_json::to_value(&p)?),
        Duration::from_secs(20),
    )
    .await;
    match r {
        Ok(v) => {
            srv.with_store(|s| {
                set_state(s, |st| {
                    st["registered"] = json!(true);
                    st["published_at"] = json!(now_ms());
                    st["listed"] = v["listed"].clone();
                    st["verified"] = v["verified"].clone();
                    st["verified_at"] = v["verified_at"].clone();
                    st["last_error"] = Value::Null;
                })
            })?;
            Ok(v)
        }
        Err(e) => {
            let msg = e.to_string();
            srv.with_store(|s| set_state(s, |st| st["last_error"] = json!(msg)))?;
            Err(e)
        }
    }
}

/// A profile from the hub, checked: its own signatures, and when we have
/// pinned the domain, that it is signed by the pinned key (or one signed
/// rotations lead to).
fn checked_profile(s: &Store, v: &Value) -> Result<Profile> {
    let p: Profile = serde_json::from_value(v.clone()).context("invalid: bad profile")?;
    p.verify(now_ms())?;
    if let Some(pin) = fed::pinned(s, &p.domain)? {
        if pin.key_id != p.key_id {
            follow_rotations(
                &PublicDeviceKey::from_b64(&pin.key)?,
                &p.rotations,
                &p.key_id,
            )
            .map_err(|_| {
                anyhow!(
                    "forbidden: the hub shows {} with another key than the one pinned",
                    p.domain
                )
            })?;
        }
    }
    Ok(p)
}

/// One result of a lookup, as apps see it.
fn found_json(p: &Profile, hit: &Value) -> Value {
    json!({
        "domain": p.domain, "name": p.name, "url": p.base_url(), "endpoint": p.endpoint,
        "company": p.company(), "key_id": p.key_id, "services": p.services,
        "relay": p.services.iter().any(|x| x == "relay") && !p.relay_key.is_empty(),
        "verified": hit["verified"].as_bool().unwrap_or(false),
        "verified_at": hit["verified_at"].clone(),
        "how": "hub",
    })
}

/// Look a company up through the hub's directory, by domain or by name:
/// the profiles that check out, with what the hub says of each.
async fn lookup_profiles(
    srv: &Shared,
    domain: Option<&str>,
    name: Option<&str>,
) -> Result<Vec<(Profile, Value)>> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(
        st.services.directory || st.services.relay,
        "forbidden: the hub's directory is off on this server (hub_settings)"
    );
    let q = match (domain, name) {
        (Some(d), _) => {
            let d = normalize_domain(d);
            ensure!(valid_domain(&d), "invalid: {d} isn't a domain");
            format!("domain={d}")
        }
        (None, Some(n)) => {
            ensure!(
                !n.trim().is_empty() && n.len() <= 200,
                "invalid: give a name"
            );
            format!("name={}", urlencode(n.trim()))
        }
        _ => bail!("invalid: give domain or name"),
    };
    let body = call(
        srv,
        "GET",
        &format!("/directory?{q}"),
        None,
        Duration::from_secs(15),
    )
    .await?;
    let want = name.map(blastfurnace_proto::dht::normalize_name);
    srv.with_store(|s| {
        let mut out = vec![];
        for hit in body["results"].as_array().cloned().unwrap_or_default() {
            let Ok(p) = checked_profile(s, &hit["profile"]) else {
                continue;
            };
            if let Some(d) = domain {
                if p.domain != normalize_domain(d) {
                    continue;
                }
            }
            if let Some(w) = &want {
                if blastfurnace_proto::dht::normalize_name(&p.name) != *w {
                    continue;
                }
            }
            remember(s, &p, hit["verified"].as_bool().unwrap_or(false))?;
            out.push((p, hit));
        }
        Ok(out)
    })
}

/// Look a company up through the hub's directory, by domain or by name.
pub async fn lookup(srv: &Shared, domain: Option<&str>, name: Option<&str>) -> Result<Value> {
    let url = srv.with_store(|s| Ok(settings(s).url))?;
    let found = lookup_profiles(srv, domain, name).await?;
    let results: Vec<Value> = found.iter().map(|(p, h)| found_json(p, h)).collect();
    Ok(json!({"results": results, "hub": url}))
}

fn remember(s: &Store, p: &Profile, verified: bool) -> Result<()> {
    let relay = p.services.iter().any(|x| x == "relay") && !p.relay_key.is_empty();
    s.conn().execute(
        "INSERT INTO hub_peers(domain, relay_key, relay, verified, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(domain) DO UPDATE SET relay_key = ?2, relay = ?3, verified = ?4, seen_at = ?5",
        params![p.domain, p.relay_key, relay, verified, now_ms()],
    )?;
    Ok(())
}

/// Federation discovery's last resort (spec §14.2, §16.3): after the
/// pinned hosts, DNS, the well-known document and the discovery table,
/// ask the hub, when its directory or relay is on here. The profile is
/// signed by the server's own federation key, so the hub can't make one
/// up for a domain already pinned; a first contact trusts it as it would
/// a well-known document.
pub async fn discover(srv: &Shared, domain: &str) -> Result<Option<Peer>> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    if st.url.is_empty() || !(st.services.directory || st.services.relay) {
        return Ok(None);
    }
    let Some((p, _)) = lookup_profiles(srv, Some(domain), None)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let url = p.base_url();
    ensure!(fed::url_ok(&url), "invalid: {url} isn't https");
    // Not into a private network unless the admin listed it (review item 8).
    fed::reachable(srv, &url).await?;
    Ok(Some(Peer {
        domain: p.domain.clone(),
        url,
        key: p.key.clone(),
        key_id: p.key_id.clone(),
        company: p.company(),
        verified: false,
        rotations: p.rotations.clone(),
    }))
}

// MARK: relay

tokio::task_local! {
    static RELAYED: bool;
}

/// Whether the request being handled came through the relay, so its
/// signature may carry the relay tag (spec §16.5).
pub fn relayed() -> bool {
    RELAYED.try_with(|v| *v).unwrap_or(false)
}

type Waiting = HashMap<String, oneshot::Sender<Reply>>;

fn waiting() -> &'static Mutex<Waiting> {
    static W: std::sync::OnceLock<Mutex<Waiting>> = std::sync::OnceLock::new();
    W.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn peer_of_url(s: &Store, url: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT domain FROM fed_peers WHERE url = ?1",
            [url.trim_end_matches('/')],
            |r| r.get(0),
        )
        .optional()?)
}

/// After a direct attempt to a peer fails: note it, so the next requests
/// go straight to the relay for a while.
pub fn direct_failed(s: &Store, peer_url: &str) -> Result<()> {
    if let Some(d) = peer_of_url(s, peer_url)? {
        s.conn().execute(
            "UPDATE hub_peers SET direct_failed_at = ?2 WHERE domain = ?1",
            params![d, now_ms()],
        )?;
    }
    Ok(())
}

/// Whether to skip the direct attempt: the relay is on, the peer takes
/// relayed traffic, and a direct attempt failed recently.
pub fn prefer_relay(s: &Store, peer_url: &str) -> bool {
    if !settings(s).services.relay {
        return false;
    }
    let Ok(Some(d)) = peer_of_url(s, peer_url) else {
        return false;
    };
    s.conn()
        .query_row(
            "SELECT relay = 1 AND direct_failed_at > ?2 FROM hub_peers WHERE domain = ?1",
            params![d, now_ms() - DIRECT_RETRY_MS],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

/// Whether traffic with a peer goes through the hub: it was relayed in
/// the last day.
pub fn via_hub(s: &Store, domain: &str) -> bool {
    s.conn()
        .query_row(
            "SELECT relayed_at > ?2 FROM hub_peers WHERE domain = ?1",
            params![domain, now_ms() - VIA_HUB_MS],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

fn mark_relayed(s: &Store, domain: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO hub_peers(domain, seen_at, relayed_at) VALUES (?1, ?2, ?2)
         ON CONFLICT(domain) DO UPDATE SET relayed_at = ?2",
        params![domain, now_ms()],
    )?;
    Ok(())
}

/// A peer's relay key, checked against its pinned federation key; looked
/// up at the hub when not known yet.
async fn relay_key_of(srv: &Shared, domain: &str) -> Result<Option<String>> {
    let known = |s: &Store| -> Result<Option<String>> {
        Ok(s.conn()
            .query_row(
                "SELECT relay_key FROM hub_peers WHERE domain = ?1 AND relay = 1 AND relay_key != ''",
                [domain],
                |r| r.get(0),
            )
            .optional()?)
    };
    if let Some(k) = srv.with_store(|s| known(s))? {
        return Ok(Some(k));
    }
    let _ = lookup_profiles(srv, Some(domain), None).await?;
    srv.with_store(|s| known(s))
}

/// Send a federation request through the hub's relay (spec §16.5) when the
/// peer can't be reached directly. Answers `None` when the relay isn't in
/// use here or the peer takes no relayed traffic. The request is signed as
/// a direct one would be (with the relay tag, valid for the relay's
/// retention) and sealed to the peer's relay key; the answer comes back
/// the same way, signed by the peer. A peer that doesn't answer in time is
/// `offline:`; the request stays at the relay and is handled when the
/// peer is back.
pub async fn relay_send(
    srv: &Shared,
    peer_url: &str,
    method: &str,
    path: &str,
    bytes: &[u8],
) -> Result<Option<Value>> {
    let (st, domain) = srv.with_store(|s| Ok((settings(s), peer_of_url(s, peer_url)?)))?;
    if !st.services.relay || st.url.is_empty() {
        return Ok(None);
    }
    let Some(domain) = domain else {
        return Ok(None);
    };
    let Some(rk) = relay_key_of(srv, &domain).await.ok().flatten() else {
        return Ok(None);
    };
    let (k, me) = srv.with_store(|s| Ok((fed::key(s)?, fed::settings(s).domain)))?;
    let target = format!("{}{path}", peer_url.trim_end_matches('/'));
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let h = httpsig::sign_tagged(
        &k,
        &key_id(&k.public()),
        method,
        &target,
        &me,
        bytes,
        now_ms() / 1000,
        &nonce,
        httpsig::RELAY_TAG,
        httpsig::MAX_RELAY_LIFETIME_S,
    );
    let id = new_id("rm");
    let m = Relayed::Request {
        method: method.to_string(),
        target,
        signature_input: h.signature_input,
        signature: h.signature,
        content_digest: h.content_digest,
        from: me.clone(),
        body: b64(bytes),
        reply: true,
    };
    let sealed = wire::seal(&rk, &id, &me, &domain, &m)?;
    let (tx, rx) = oneshot::channel();
    waiting()
        .lock()
        .map_err(|_| anyhow!("relay lock"))?
        .insert(id.clone(), tx);
    let deposit = call(
        srv,
        "POST",
        "/relay",
        Some(&json!({"id": id, "to": domain, "enc": sealed.enc, "ct": sealed.ct})),
        Duration::from_secs(30),
    )
    .await;
    if let Err(e) = deposit {
        waiting()
            .lock()
            .map_err(|_| anyhow!("relay lock"))?
            .remove(&id);
        return Err(anyhow!(
            "offline: {domain} can't be reached, and the hub's relay refused: {e}"
        ));
    }
    srv.with_store(|s| {
        mark_relayed(s, &domain)?;
        bump(s, "sent", None);
        Ok(())
    })?;
    let reply = tokio::time::timeout(REPLY_WAIT, rx).await;
    waiting()
        .lock()
        .map_err(|_| anyhow!("relay lock"))?
        .remove(&id);
    let Ok(Ok(r)) = reply else {
        bail!("offline: {domain} hasn't answered through the hub's relay yet; the request waits there for up to {} days", wire::RETENTION_DAYS);
    };
    let v: Value = serde_json::from_slice(&unb64(&r.body)?).unwrap_or(Value::Null);
    if !(200..300).contains(&r.status) {
        let msg = v["error"].as_str().unwrap_or("refused").to_string();
        if r.status == 429 {
            bail!("slow down: {msg}");
        }
        if r.status >= 500 {
            bail!("offline: {msg}");
        }
        bail!("{msg}");
    }
    Ok(Some(v))
}

/// Handle one message taken from the relay.
async fn take(srv: &Shared, m: Sealed) -> Result<()> {
    // Each message once, even if two polls take it.
    let (seed, me, url, fresh) = srv.with_store(|s| {
        s.conn().execute(
            "DELETE FROM hub_relay_seen WHERE at < ?1",
            [now_ms() - (wire::RETENTION_DAYS + 1) * 24 * 3600 * 1000],
        )?;
        let fresh = s.conn().execute(
            "INSERT OR IGNORE INTO hub_relay_seen(id, at) VALUES (?1, ?2)",
            params![format!("{}|{}", m.from, m.id), now_ms()],
        )? == 1;
        let f = fed::settings(s);
        Ok((relay_seed(s)?, f.domain, f.url, fresh))
    })?;
    if !fresh {
        return Ok(());
    }
    ensure!(m.to == me, "forbidden: a relayed message for {}", m.to);
    match wire::open(&seed, &m)? {
        Relayed::Request {
            method,
            target,
            signature_input,
            signature,
            content_digest,
            from,
            body,
            reply,
        } => {
            ensure!(
                normalize_domain(&from) == m.from,
                "forbidden: the relayed request names another sender than the hub saw"
            );
            let base = format!("{}/v1/federation/", url.trim_end_matches('/'));
            ensure!(
                target.starts_with(&base),
                "forbidden: a relayed request may only reach federation routes"
            );
            let pq = target[url.trim_end_matches('/').len()..].to_string();
            ensure!(
                !pq.contains("..") && !pq.contains("//") && !pq.contains('#'),
                "forbidden: a relayed request with a strange path"
            );
            let bytes = unb64(&body)?;
            let req = axum::http::Request::builder()
                .method(method.as_str())
                .uri(pq)
                .header("content-type", "application/json")
                .header("signature-input", signature_input)
                .header("signature", signature)
                .header("content-digest", content_digest)
                .header(httpsig::FROM_HEADER, from.clone())
                .body(Body::from(bytes))?;
            let router = crate::federation::routes::routes().with_state(srv.clone());
            let resp = RELAYED
                .scope(true, tower::ServiceExt::oneshot(router, req))
                .await
                .map_err(|e| anyhow!("relay dispatch: {e}"))?;
            let status = resp.status().as_u16();
            let out = axum::body::to_bytes(resp.into_body(), fed::files::MAX_BODY)
                .await
                .unwrap_or_default();
            srv.with_store(|s| {
                if (200..300).contains(&status) {
                    mark_relayed(s, &m.from)?;
                    bump(s, "received", None);
                } else {
                    let why: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
                    bump(
                        s,
                        "refused",
                        Some(format!(
                            "a relayed request from {} was refused: {}",
                            m.from,
                            why["error"].as_str().unwrap_or("")
                        )),
                    );
                }
                Ok(())
            })?;
            if reply {
                let rk = relay_key_of(srv, &m.from)
                    .await?
                    .with_context(|| format!("not found: {} takes no relayed answers", m.from))?;
                let k = srv.with_store(|s| fed::key(s))?;
                let r = Reply {
                    v: 1,
                    in_reply_to: m.id.clone(),
                    from: me.clone(),
                    to: m.from.clone(),
                    status,
                    body: b64(&out),
                    at: now_ms(),
                    sig: String::new(),
                }
                .sign(&k);
                let id = new_id("rm");
                let sealed = wire::seal(&rk, &id, &me, &m.from, &Relayed::Reply(r))?;
                call(
                    srv,
                    "POST",
                    "/relay",
                    Some(&json!({"id": id, "to": m.from, "enc": sealed.enc, "ct": sealed.ct})),
                    Duration::from_secs(30),
                )
                .await?;
            }
        }
        Relayed::Reply(r) => {
            ensure!(
                r.from == m.from && r.to == me,
                "forbidden: a relayed answer with the wrong addresses"
            );
            let pin = srv
                .with_store(|s| fed::pinned(s, &r.from))?
                .with_context(|| {
                    format!("forbidden: an answer from {}, which isn't pinned", r.from)
                })?;
            r.verify(&PublicDeviceKey::from_b64(&pin.key)?)?;
            if let Some(tx) = waiting()
                .lock()
                .map_err(|_| anyhow!("relay lock"))?
                .remove(&r.in_reply_to)
            {
                let _ = tx.send(r);
            }
        }
    }
    Ok(())
}

/// One long poll of the relay: take what waits, handle it, ack it.
pub async fn poll(srv: &Shared, wait: u64) -> Result<usize> {
    let b = call(
        srv,
        "GET",
        &format!("/relay?wait={wait}"),
        None,
        Duration::from_secs(wait + 15),
    )
    .await?;
    let msgs: Vec<Sealed> =
        serde_json::from_value(b["messages"].clone()).context("invalid: the hub's relay answer")?;
    let mut ids = vec![];
    for m in msgs {
        ids.push(m.id.clone());
        let from = m.from.clone();
        if let Err(e) = take(srv, m).await {
            srv.with_store(|s| {
                bump(
                    s,
                    "refused",
                    Some(format!("a relayed message from {from} was dropped: {e}")),
                );
                Ok(())
            })?;
        }
    }
    let n = ids.len();
    if !ids.is_empty() {
        call(
            srv,
            "POST",
            "/relay/ack",
            Some(&json!({"ids": ids})),
            Duration::from_secs(15),
        )
        .await?;
    }
    Ok(n)
}

// MARK: blocklist

/// Fetch the hub's blocklist and use it, when the admin subscribed. A list
/// older than the one held is refused.
pub async fn refresh_blocklist(srv: &Shared) -> Result<Value> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(
        st.services.blocklist,
        "forbidden: the hub's blocklist is off on this server (hub_settings)"
    );
    let body = call(srv, "GET", "/blocklist", None, Duration::from_secs(20)).await?;
    let list: wire::Blocklist =
        serde_json::from_value(body["list"].clone()).context("invalid: the hub's blocklist")?;
    list.verify(&hub_key(&st)?)?;
    srv.with_store(|s| {
        let held: i64 = s
            .meta_get("hub_blocklist")?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or(-1);
        ensure!(
            list.seq >= held,
            "forbidden: the hub sent an older blocklist than the one held"
        );
        let tx = s.conn().unchecked_transaction()?;
        tx.execute("DELETE FROM hub_blocks", [])?;
        for e in &list.entries {
            tx.execute(
                "INSERT OR IGNORE INTO hub_blocks(kind, value, reason) VALUES (?1, ?2, ?3)",
                params![e.kind, e.value, e.reason],
            )?;
        }
        tx.commit()?;
        s.meta_set(
            "hub_blocklist",
            &json!({"seq": list.seq, "at": list.at, "fetched_at": now_ms(), "entries": list.entries.len()})
                .to_string(),
        )?;
        Ok(json!({"seq": list.seq, "entries": list.entries.len()}))
    })
}

/// Whether the hub's blocklist (when subscribed) names this domain or key.
pub fn blocked(s: &Store, kind: &str, value: &str) -> Result<bool> {
    if !settings(s).services.blocklist {
        return Ok(false);
    }
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_blocks WHERE kind = ?1 AND value = ?2)",
        params![kind, value],
        |r| r.get(0),
    )?)
}

// MARK: reports

/// Send an abuse report about a domain (or federation key) through the hub
/// to that server's admin.
pub async fn report(srv: &Shared, b: &Value, by: &str) -> Result<Value> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(
        st.services.reports,
        "forbidden: hub reports are off on this server (hub_settings)"
    );
    let about = b["domain"]
        .as_str()
        .map(normalize_domain)
        .or_else(|| b["key"].as_str().map(str::to_string))
        .context("invalid: give the domain (or key) the report is about")?;
    ensure!(
        valid_domain(&about) || (about.starts_with("fk_") && about.len() == 35),
        "invalid: {about} isn't a domain or a federation key id"
    );
    let reason = b["reason"].as_str().unwrap_or("other");
    ensure!(
        wire::REPORT_REASONS.contains(&reason),
        "invalid: reason is one of {}",
        wire::REPORT_REASONS.join(", ")
    );
    let details: String = b["details"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(4000)
        .collect();
    let out = call(
        srv,
        "POST",
        "/reports",
        Some(&json!({"about": about, "reason": reason, "details": details})),
        Duration::from_secs(20),
    )
    .await?;
    let id = out["id"].as_str().unwrap_or("").to_string();
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT OR REPLACE INTO hub_reports(id, direction, peer, about, reason, details, at)
             VALUES (?1, 'sent', ?2, ?2, ?3, ?4, ?5)",
            params![
                if id.is_empty() {
                    new_id("hr")
                } else {
                    id.clone()
                },
                about,
                reason,
                details,
                now_ms()
            ],
        )?;
        db::audit(s, by, "hub_report", &format!("{about}: {reason}"))
    })?;
    Ok(out)
}

/// Take the reports other servers sent about this one.
pub async fn fetch_reports(srv: &Shared) -> Result<usize> {
    let since = srv.with_store(|s| {
        Ok(s.conn().query_row(
            "SELECT coalesce(max(at), 0) FROM hub_reports WHERE direction = 'received'",
            [],
            |r| r.get::<_, i64>(0),
        )?)
    })?;
    let b = call(
        srv,
        "GET",
        &format!("/reports?since={since}"),
        None,
        Duration::from_secs(20),
    )
    .await?;
    let mut n = 0;
    srv.with_store(|s| {
        for r in b["reports"].as_array().cloned().unwrap_or_default() {
            let id = r["id"].as_str().unwrap_or("");
            if blastfurnace_proto::check_id(id).is_err() {
                continue;
            }
            let fresh = s.conn().execute(
                "INSERT OR IGNORE INTO hub_reports(id, direction, peer, about, reason, details, at)
                 VALUES (?1, 'received', ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    r["from"].as_str().unwrap_or(""),
                    r["about"].as_str().unwrap_or(""),
                    r["reason"].as_str().unwrap_or("other"),
                    r["details"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(4000)
                        .collect::<String>(),
                    r["at"].as_i64().unwrap_or_else(now_ms),
                ],
            )?;
            if fresh == 1 {
                n += 1;
                db::audit(
                    s,
                    "-",
                    "hub_report_received",
                    &format!(
                        "from {} about {}",
                        r["from"].as_str().unwrap_or(""),
                        r["about"].as_str().unwrap_or("")
                    ),
                )?;
            }
        }
        Ok(())
    })?;
    if n > 0 {
        crate::admin::log(
            "warning",
            format!("hub: {n} abuse report(s) about this server; see hub_status"),
        );
    }
    Ok(n)
}

// MARK: push

/// Register a device's push token with the hub; the server keeps only the
/// opaque handle the hub answers.
pub async fn push_register(
    srv: &Shared,
    account: &str,
    device: &str,
    platform: &str,
    token: &str,
) -> Result<Value> {
    let st = srv.with_store(|s| Ok(settings(s)))?;
    ensure!(
        st.services.push,
        "forbidden: hub push is off on this server (hub_settings)"
    );
    ensure!(
        wire::PUSH_PLATFORMS.contains(&platform),
        "invalid: platform is one of {}",
        wire::PUSH_PLATFORMS.join(", ")
    );
    ensure!(
        !token.trim().is_empty() && token.len() <= 4096,
        "invalid: give the device's push token"
    );
    let out = call(
        srv,
        "POST",
        "/push/register",
        Some(&json!({"platform": platform, "token": token})),
        Duration::from_secs(20),
    )
    .await?;
    let handle = out["handle"]
        .as_str()
        .context("invalid: the hub gave no handle")?
        .to_string();
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT OR REPLACE INTO hub_push(device, account, platform, handle, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![device, account, platform, handle, now_ms()],
        )?;
        Ok(())
    })?;
    Ok(json!({"registered": true, "platform": platform}))
}

/// The devices to wake for events since `after`: `(device, handle)` of
/// people in spaces with new events (not the author's), not woken in the
/// last 15 seconds, and for whom something new gets past their noise
/// settings (feature `noise`: at `essential`, only mentions, work for
/// them, approvals, reviews, failures of their runs and SLA breaches wake
/// a device).
pub fn wake_targets(s: &Store, after: i64) -> Result<Vec<(String, String)>> {
    let mut q = s.conn().prepare(
        "SELECT DISTINCT p.device, p.handle, p.account FROM events e
         JOIN members m ON m.space = e.space
         JOIN hub_push p ON p.account = m.account
         WHERE e.seq > ?1 AND p.account != e.author AND p.woken_at < ?2
         LIMIT 500",
    )?;
    let rows: Vec<(String, String, String)> = q
        .query_map(params![after, now_ms() - WAKE_EVERY_MS], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut wants: std::collections::HashMap<String, bool> = Default::default();
    let mut out = Vec::new();
    for (device, handle, account) in rows {
        let w = match wants.get(&account) {
            Some(w) => *w,
            None => {
                let w = crate::everyday::noise::wakes(s, &account, after)?;
                wants.insert(account, w);
                w
            }
        };
        if w {
            out.push((device, handle));
        }
    }
    Ok(out)
}

/// Wake the devices [`wake_targets`] picks, at most once per device every
/// 15 seconds. The wake-up carries no content: only opaque handles go to
/// the hub.
async fn wake(srv: &Shared, after: i64) -> Result<usize> {
    let handles: Vec<(String, String)> = srv.with_store(|s| wake_targets(s, after))?;
    if handles.is_empty() {
        return Ok(0);
    }
    let hs: Vec<&String> = handles.iter().map(|(_, h)| h).collect();
    call(
        srv,
        "POST",
        "/push/wake",
        Some(&json!({"handles": hs})),
        Duration::from_secs(20),
    )
    .await?;
    srv.with_store(|s| {
        for (d, _) in &handles {
            s.conn().execute(
                "UPDATE hub_push SET woken_at = ?2 WHERE device = ?1",
                params![d, now_ms()],
            )?;
        }
        Ok(())
    })?;
    Ok(handles.len())
}

// MARK: status and background work

/// The admin's view: settings, what the hub said, and each service's state.
pub fn status(s: &Store) -> Result<Value> {
    let st = settings(s);
    let state = state(s);
    let key = PublicDeviceKey::from_b64(&st.key).ok();
    let blocklist: Value = s
        .meta_get("hub_blocklist")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let mut reports = vec![];
    let mut q = s.conn().prepare(
        "SELECT id, direction, peer, about, reason, details, at FROM hub_reports ORDER BY at DESC LIMIT 50",
    )?;
    for r in q.query_map([], |r| {
        Ok(
            json!({"id": r.get::<_, String>(0)?, "direction": r.get::<_, String>(1)?,
                  "peer": r.get::<_, String>(2)?, "about": r.get::<_, String>(3)?,
                  "reason": r.get::<_, String>(4)?, "details": r.get::<_, String>(5)?,
                  "at": r.get::<_, i64>(6)?}),
        )
    })? {
        reports.push(r?);
    }
    let mut via = vec![];
    let mut q = s
        .conn()
        .prepare("SELECT domain FROM hub_peers WHERE relayed_at > ?1 ORDER BY domain")?;
    for d in q.query_map([now_ms() - VIA_HUB_MS], |r| r.get::<_, String>(0))? {
        via.push(d?);
    }
    let push_devices: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM hub_push", [], |r| r.get(0))?;
    Ok(json!({
        "url": st.url, "name": st.name,
        "key_id": key.as_ref().map(key_id),
        "fingerprint": key.as_ref().map(|k| k.fingerprint()),
        "services": st.services,
        "registered": state["registered"].as_bool().unwrap_or(false),
        "listed": state["listed"].as_bool().unwrap_or(false),
        "verified": state["verified"].as_bool().unwrap_or(false),
        "verified_at": state["verified_at"].clone(),
        "published_at": state["published_at"].clone(),
        "relay": {
            "sent": state["relay"]["sent"].as_i64().unwrap_or(0),
            "received": state["relay"]["received"].as_i64().unwrap_or(0),
            "refused": state["relay"]["refused"].as_i64().unwrap_or(0),
            "last_error": state["relay"]["last_error"].clone(),
            "peers": via,
        },
        "blocklist": blocklist,
        "reports": reports,
        "push_devices": push_devices,
        "listings": listings::status(s)?,
        "last_error": state["last_error"].clone(),
    }))
}

/// Do now what the background does from time to time: publish, fetch the
/// blocklist and reports. Answers what happened to each.
pub async fn sync(srv: &Shared) -> Value {
    let st = srv.with_store(|s| Ok(settings(s))).unwrap_or_default();
    let mut out = json!({});
    if st.url.is_empty() {
        return out;
    }
    if st.services.need_registration() {
        out["published"] = match publish(srv).await {
            Ok(_) => json!(true),
            Err(e) => json!(e.to_string()),
        };
    }
    if st.services.directory {
        out["listings"] = match listings::sync(srv).await {
            Ok(v) => v,
            Err(e) => json!(e.to_string()),
        };
    }
    if st.services.blocklist {
        out["blocklist"] = match refresh_blocklist(srv).await {
            Ok(v) => v,
            Err(e) => json!(e.to_string()),
        };
    }
    if st.services.reports {
        out["reports"] = match fetch_reports(srv).await {
            Ok(n) => json!(n),
            Err(e) => json!(e.to_string()),
        };
    }
    if st.services.relay {
        out["relayed"] = match poll(srv, 0).await {
            Ok(n) => json!(n),
            Err(e) => json!(e.to_string()),
        };
    }
    let _ = srv.with_store(|s| {
        s.meta_set("hub_last_publish", &now_ms().to_string())?;
        s.meta_set("hub_last_blocklist", &now_ms().to_string())?;
        s.meta_set("hub_last_reports", &now_ms().to_string())
    });
    out
}

fn due(s: &Store, key: &str, every: i64) -> bool {
    let last = s
        .meta_get(key)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    now_ms() - last > every
}

pub(crate) fn usable(s: &Store) -> bool {
    let f = fed::settings(s);
    !settings(s).url.is_empty() && valid_domain(&f.domain) && !f.url.is_empty()
}

/// The hub's background work: the relay's long poll; republishing, the
/// blocklist and reports on their schedules; and push wake-ups after new
/// events. Nothing runs while the services are off.
pub fn spawn(srv: Shared) {
    let s1 = srv.clone();
    tokio::spawn(async move {
        loop {
            let on = s1
                .with_store(|s| Ok(usable(s) && settings(s).services.relay))
                .unwrap_or(false);
            if !on {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            if let Err(e) = poll(&s1, POLL_WAIT_S).await {
                let _ = s1.with_store(|s| {
                    set_state(s, |v| v["relay"]["last_error"] = json!(e.to_string()))
                });
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    });
    let s2 = srv.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let Ok((ok, st)) = s2.with_store(|s| Ok((usable(s), settings(s)))) else {
                continue;
            };
            if !ok {
                continue;
            }
            let (p, b, r) = s2
                .with_store(|s| {
                    Ok((
                        due(s, "hub_last_publish", PUBLISH_EVERY_MS),
                        due(s, "hub_last_blocklist", BLOCKLIST_EVERY_MS),
                        due(s, "hub_last_reports", REPORTS_EVERY_MS),
                    ))
                })
                .unwrap_or((false, false, false));
            if p && st.services.need_registration() {
                if publish(&s2).await.is_ok() && st.services.directory {
                    let _ = listings::sync(&s2).await;
                }
                let _ = s2.with_store(|s| s.meta_set("hub_last_publish", &now_ms().to_string()));
            }
            if b && st.services.blocklist {
                let _ = refresh_blocklist(&s2).await;
                let _ = s2.with_store(|s| s.meta_set("hub_last_blocklist", &now_ms().to_string()));
            }
            if r && st.services.reports {
                let _ = fetch_reports(&s2).await;
                let _ = s2.with_store(|s| s.meta_set("hub_last_reports", &now_ms().to_string()));
            }
        }
    });
    tokio::spawn(async move {
        let mut rx = srv.seq.subscribe();
        let mut last = *rx.borrow();
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(30), rx.changed()).await;
            let cur = *rx.borrow();
            if cur <= last {
                continue;
            }
            let on = srv
                .with_store(|s| Ok(usable(s) && settings(s).services.push))
                .unwrap_or(false);
            if on {
                // Let a burst of events settle into one wake-up.
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Err(e) = wake(&srv, last).await {
                    crate::admin::log("warning", format!("hub: push wake-up failed: {e}"));
                }
            }
            last = cur;
        }
    });
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
