// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The hub protocol (spec §16): the records a server and a hub exchange.
//!
//! A hub is one optional peer that servers may use for a directory, an
//! invite broker, a store-and-forward relay, content-free push wake-ups and
//! a shared blocklist. It is never an authority: everything a hub hands on
//! is either signed by the server it came from (a [`Profile`], a relayed
//! request) or signed by the hub's own key, which the server's admin pins
//! ([`sign_answer`], [`Blocklist`]). Relayed requests are sealed to the
//! receiving server's relay key ([`seal`]), so the hub sees who talks to
//! whom and when, and how much, but neither reads nor forges what they say.

use crate::dht::CompanyRecord;
use crate::federation::{key_id, valid_domain, Rotation};
use crate::keys::{DeviceKey, PublicDeviceKey};
use crate::seclog::{xwing_open, xwing_seal};
use crate::{b64, canonical, unb64};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A server's directory profile, signed by its federation key.
pub const PROFILE_CTX: &[u8] = b"blastfurnace-hub-profile-v1";
/// The company key's countersignature on a profile.
pub const PROFILE_COMPANY_CTX: &[u8] = b"blastfurnace-hub-profile-company-v1";
/// Every answer a hub gives, signed by the hub's key.
pub const ANSWER_CTX: &[u8] = b"blastfurnace-hub-answer-v1";
/// A hub's blocklist, signed by the hub's key.
pub const BLOCKLIST_CTX: &[u8] = b"blastfurnace-hub-blocklist-v1";
/// The answer to a relayed request, signed by the answering server's
/// federation key.
pub const REPLY_CTX: &[u8] = b"blastfurnace-hub-relay-reply-v1";
/// HPKE `info` of a sealed relay message.
pub const RELAY_INFO: &[u8] = b"blastfurnace-hub-relay-v1";
/// Where a hub's API lives under its base address.
pub const PREFIX: &str = "/hub/v1";
/// A relay keeps a message at most this long (and deletes it once acked).
pub const RETENTION_DAYS: i64 = 7;
/// The services a hub may offer and a server may use.
pub const SERVICES: [&str; 6] = [
    "directory",
    "invites",
    "relay",
    "push",
    "blocklist",
    "reports",
];
/// A domain proves itself to a hub with a TXT record at this label.
pub const VERIFY_LABEL: &str = "_blastfurnace-hub";
/// …whose value starts with this, followed by the hub's token.
pub const VERIFY_PREFIX: &str = "blastfurnace-hub-verify=";
/// How far a hub's answer may be dated from the reader's clock.
pub const MAX_ANSWER_SKEW_MS: i64 = 600_000;
/// The X-Wing public key of a relay key, in bytes.
pub const RELAY_KEY_LEN: usize = 1216;
/// Reasons an abuse report may give.
pub const REPORT_REASONS: [&str; 6] = [
    "spam",
    "harassment",
    "abuse",
    "illegal",
    "security",
    "other",
];
/// Push platforms a hub may wake devices on.
pub const PUSH_PLATFORMS: [&str; 3] = ["apns", "fcm", "webpush"];

/// The TXT record a domain shows a hub to be verified:
/// `(name, value)`.
pub fn verify_record(domain: &str, token: &str) -> (String, String) {
    (
        format!("{VERIFY_LABEL}.{domain}"),
        format!("{VERIFY_PREFIX}{token}"),
    )
}

fn signed_bytes(v: &Value, blank: &[&str]) -> Vec<u8> {
    let mut v = v.clone();
    for k in blank {
        v[*k] = Value::String(String::new());
    }
    canonical::to_vec(&v)
}

// MARK: profiles

/// What a server tells a hub about itself, signed with its federation key
/// (and, when it has a company record, countersigned by the company key,
/// which binds the federation key to the company id).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub v: u32,
    /// The federation domain.
    pub domain: String,
    /// The company's name as people know it.
    pub name: String,
    /// The federation endpoint, `https://…/v1/federation`, as in the
    /// well-known document. It may be unreachable from outside (a server
    /// behind NAT); then senders use the relay.
    pub endpoint: String,
    /// The federation public key (base64url) and its id.
    pub key: String,
    pub key_id: String,
    /// Key changes, each signed by the key before (spec §14.4).
    #[serde(default)]
    pub rotations: Vec<Rotation>,
    /// The X-Wing public key (base64url) relayed requests are sealed to;
    /// empty when the server takes no relayed traffic.
    #[serde(default)]
    pub relay_key: String,
    /// The hub services this server uses.
    #[serde(default)]
    pub services: Vec<String>,
    /// Whether the server wants to be found by name.
    #[serde(default)]
    pub listed: bool,
    /// The company's signed record (spec §10.1), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<CompanyRecord>,
    pub at: i64,
    #[serde(default)]
    pub company_sig: String,
    #[serde(default)]
    pub sig: String,
}

impl Profile {
    fn bytes(&self) -> Vec<u8> {
        signed_bytes(
            &serde_json::to_value(self).expect("profile serialises"),
            &["sig", "company_sig"],
        )
    }

    /// Sign with the federation key, and the company key when the profile
    /// carries the company's record.
    pub fn sign(mut self, fed: &DeviceKey, company: Option<&DeviceKey>) -> Self {
        let pk = fed.public();
        self.key = pk.to_b64();
        self.key_id = key_id(&pk);
        self.sig = String::new();
        self.company_sig = String::new();
        let b = self.bytes();
        if let (Some(c), Some(_)) = (company, &self.record) {
            self.company_sig = b64(&c.sign(PROFILE_COMPANY_CTX, &b));
        }
        self.sig = b64(&fed.sign(PROFILE_CTX, &b));
        self
    }

    pub fn public(&self) -> Result<PublicDeviceKey> {
        PublicDeviceKey::from_b64(&self.key).context("invalid: bad federation key in the profile")
    }

    /// The base address of the server: the endpoint without `/v1/federation`.
    pub fn base_url(&self) -> String {
        self.endpoint
            .strip_suffix("/v1/federation")
            .unwrap_or(&self.endpoint)
            .trim_end_matches('/')
            .to_string()
    }

    /// The checks anyone makes on a profile, wherever it came from: shape,
    /// that the key id is the key's, the federation key's signature, and the
    /// company record and countersignature when there is one. `now` in ms.
    pub fn verify(&self, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown profile version");
        ensure!(
            valid_domain(&self.domain),
            "invalid: bad domain in the profile"
        );
        ensure!(
            !self.name.trim().is_empty() && self.name.len() <= 200,
            "invalid: bad name in the profile"
        );
        ensure!(
            (self.endpoint.starts_with("https://") || self.endpoint.starts_with("http://"))
                && self.endpoint.len() <= 300,
            "invalid: bad endpoint in the profile"
        );
        ensure!(
            self.services.len() <= SERVICES.len()
                && self.services.iter().all(|s| SERVICES.contains(&s.as_str())),
            "invalid: unknown service in the profile"
        );
        if !self.relay_key.is_empty() {
            ensure!(
                unb64(&self.relay_key)?.len() == RELAY_KEY_LEN,
                "invalid: bad relay key in the profile"
            );
        }
        ensure!(
            self.at <= now + 300_000,
            "invalid: the profile is dated in the future"
        );
        let pk = self.public()?;
        ensure!(
            key_id(&pk) == self.key_id,
            "invalid: the profile's key id isn't its key's"
        );
        let b = self.bytes();
        pk.verify(PROFILE_CTX, &b, &unb64(&self.sig)?)
            .context("forbidden: the profile isn't signed by its federation key")?;
        if let Some(r) = &self.record {
            // The record binds the company id to the federation key here;
            // a server offline for days still has a usable profile, so an
            // expired record is checked as of its last valid moment.
            r.verify(now.min(r.expires_at - 1))
                .context("invalid: the profile's company record")?;
            PublicDeviceKey::from_b64(&r.key)?
                .verify(PROFILE_COMPANY_CTX, &b, &unb64(&self.company_sig)?)
                .context("forbidden: the company key didn't countersign the profile")?;
        }
        Ok(())
    }

    /// The company id, when the profile proves one.
    pub fn company(&self) -> Option<String> {
        self.record.as_ref().map(|r| r.id.clone())
    }
}

// MARK: answers

/// Wrap a hub's answer: `{v, hub, nonce, at, body, sig}`, signed by the
/// hub's key. `nonce` is the nonce of the request it answers, so an answer
/// can't be replayed for another request.
pub fn sign_answer(hub: &DeviceKey, nonce: &str, body: Value, now: i64) -> Value {
    let mut v = json!({"v": 1, "hub": key_id(&hub.public()), "nonce": nonce, "at": now,
                       "body": body, "sig": ""});
    let sig = hub.sign(ANSWER_CTX, &signed_bytes(&v, &["sig"]));
    v["sig"] = json!(b64(&sig));
    v
}

/// Check a hub's answer against the pinned hub key and the request's
/// nonce; answers its body.
pub fn open_answer(hub: &PublicDeviceKey, nonce: &str, answer: &Value, now: i64) -> Result<Value> {
    let fail = || anyhow::anyhow!("forbidden: the hub's answer isn't signed with its pinned key");
    ensure!(answer["v"] == 1, "invalid: not a hub answer");
    ensure!(answer["hub"].as_str() == Some(key_id(hub).as_str()), fail());
    ensure!(
        answer["nonce"].as_str() == Some(nonce),
        "forbidden: the hub's answer is for another request"
    );
    let at = answer["at"].as_i64().unwrap_or(0);
    ensure!(
        (at - now).abs() <= MAX_ANSWER_SKEW_MS,
        "forbidden: the hub's answer is stale"
    );
    let sig = unb64(answer["sig"].as_str().unwrap_or("")).map_err(|_| fail())?;
    hub.verify(ANSWER_CTX, &signed_bytes(answer, &["sig"]), &sig)
        .map_err(|_| fail())?;
    Ok(answer["body"].clone())
}

// MARK: listings

/// A directory listing, signed by the listing server's federation key.
pub const LISTING_CTX: &[u8] = b"blastfurnace-hub-listing-v1";
/// The kinds of listing a hub's directory keeps.
pub const LISTING_KINDS: [&str; 2] = ["app", "community"];
/// A reader ignores listings older than this (servers republish every 30
/// minutes while listed).
pub const LISTING_MAX_AGE_MS: i64 = 7 * 24 * 3600 * 1000;

/// A member (or install) count as listings give it: under 10 is 0, under
/// 100 rounded down to the ten, above that rounded down to two
/// significant figures, so a listing doesn't tell who just joined.
pub fn round_count(n: u64) -> u64 {
    if n < 10 {
        return 0;
    }
    if n < 100 {
        return n / 10 * 10;
    }
    let mut unit = 1u64;
    while n / unit >= 100 {
        unit *= 10;
    }
    n / unit * unit
}

/// A community or a portable app a server lists in a hub's directory
/// (spec §16.9). Signed by the server's federation key, so a hub can hold
/// and hand it on but can't change it; the reader checks it against the
/// server's profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    pub v: u32,
    /// `community` or `app`.
    pub kind: String,
    /// The listing server's federation domain and key id.
    pub domain: String,
    pub key_id: String,
    /// A community's space id; an app's manifest digest.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub language: String,
    /// A community: the join link on its own server. An app: its home
    /// server's address.
    pub url: String,
    /// Members (communities) or installs (apps), as [`round_count`] gives.
    #[serde(default)]
    pub members: u64,
    /// An app's manifest, whose digest is `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Value>,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

impl Listing {
    fn bytes(&self) -> Vec<u8> {
        signed_bytes(
            &serde_json::to_value(self).expect("listing serialises"),
            &["sig"],
        )
    }

    pub fn sign(mut self, fed: &DeviceKey) -> Self {
        self.key_id = key_id(&fed.public());
        self.sig = String::new();
        self.sig = b64(&fed.sign(LISTING_CTX, &self.bytes()));
        self
    }

    /// The shape, and the signature with `fed`, the listing server's
    /// federation key (from its checked profile). `now` in ms.
    pub fn verify(&self, fed: &PublicDeviceKey, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown listing version");
        ensure!(
            LISTING_KINDS.contains(&self.kind.as_str()),
            "invalid: unknown listing kind"
        );
        ensure!(valid_domain(&self.domain), "invalid: bad listing domain");
        ensure!(
            !self.id.is_empty()
                && self.id.len() <= 80
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "invalid: bad listing id"
        );
        ensure!(
            !self.name.trim().is_empty()
                && self.name.len() <= 200
                && self.description.len() <= 2000
                && self.category.len() <= 24
                && self.language.len() <= 16
                && self.tags.len() <= 5
                && self.tags.iter().all(|t| t.len() <= 24),
            "invalid: a listing field is too long"
        );
        ensure!(
            (self.url.starts_with("https://") || self.url.starts_with("http://"))
                && self.url.len() <= 500,
            "invalid: bad listing url"
        );
        ensure!(
            self.members == round_count(self.members),
            "invalid: a listing's count is rounded"
        );
        ensure!(
            self.at <= now + 300_000 && self.at >= now - LISTING_MAX_AGE_MS,
            "invalid: the listing is out of date"
        );
        match self.kind.as_str() {
            "app" => {
                let m = self
                    .manifest
                    .as_ref()
                    .context("invalid: an app listing carries its manifest")?;
                let m = crate::apps::Manifest::from_json(m)?;
                ensure!(
                    m.digest() == self.id,
                    "invalid: the app listing's id isn't its manifest's digest"
                );
            }
            _ => ensure!(
                self.manifest.is_none(),
                "invalid: only app listings carry a manifest"
            ),
        }
        ensure!(
            key_id(fed) == self.key_id,
            "forbidden: the listing isn't signed with its server's key"
        );
        fed.verify(LISTING_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the listing isn't signed with its server's key")
    }
}

// MARK: blocklist

/// One entry of a hub's blocklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEntry {
    /// `domain` or `key` (a federation key id, `fk_…`).
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub reason: String,
}

/// A hub's list of abusive domains and keys, signed by the hub so servers
/// can keep and pass it on. A higher `seq` replaces a lower one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blocklist {
    pub v: u32,
    /// The hub's key id.
    pub hub: String,
    pub seq: i64,
    pub at: i64,
    pub entries: Vec<BlockEntry>,
    #[serde(default)]
    pub sig: String,
}

impl Blocklist {
    fn bytes(&self) -> Vec<u8> {
        signed_bytes(
            &serde_json::to_value(self).expect("blocklist serialises"),
            &["sig"],
        )
    }

    pub fn sign(mut self, hub: &DeviceKey) -> Self {
        self.hub = key_id(&hub.public());
        self.sig = String::new();
        self.sig = b64(&hub.sign(BLOCKLIST_CTX, &self.bytes()));
        self
    }

    pub fn verify(&self, hub: &PublicDeviceKey) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown blocklist version");
        ensure!(
            self.hub == key_id(hub),
            "forbidden: the blocklist is from another hub"
        );
        ensure!(self.entries.len() <= 100_000, "invalid: blocklist too long");
        for e in &self.entries {
            match e.kind.as_str() {
                "domain" => ensure!(valid_domain(&e.value), "invalid: bad domain {}", e.value),
                "key" => ensure!(
                    e.value.starts_with("fk_") && e.value.len() == 35,
                    "invalid: bad key id {}",
                    e.value
                ),
                k => bail!("invalid: unknown blocklist kind {k}"),
            }
        }
        hub.verify(BLOCKLIST_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the blocklist isn't signed by the pinned hub key")
    }
}

// MARK: relay

/// A message as the relay holds it: only the addressing is in the clear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sealed {
    /// `rm_` and 24 hex digits, chosen by the sender.
    pub id: String,
    /// The sending server's domain (the hub sets it from the deposit's
    /// signature).
    pub from: String,
    /// The receiving server's domain.
    pub to: String,
    /// The HPKE encapsulated key and ciphertext, base64url.
    pub enc: String,
    pub ct: String,
    /// When the hub took it (ms); not covered by the seal.
    #[serde(default)]
    pub at: i64,
}

/// What a sealed message holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Relayed {
    /// A federation request, signed (RFC 9421, [`crate::httpsig::RELAY_TAG`])
    /// exactly as if it were sent directly to `target`.
    Request {
        method: String,
        target: String,
        signature_input: String,
        signature: String,
        content_digest: String,
        from: String,
        /// The body, base64url.
        body: String,
        /// Whether the sender waits for a [`Reply`].
        #[serde(default)]
        reply: bool,
    },
    /// The answer to a relayed request.
    Reply(Reply),
}

/// The answer to a relayed request, signed by the answering server's
/// federation key, so the hub can't make one up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub v: u32,
    pub in_reply_to: String,
    pub from: String,
    pub to: String,
    pub status: u16,
    /// The answer's JSON body, base64url.
    pub body: String,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

impl Reply {
    fn bytes(&self) -> Vec<u8> {
        signed_bytes(
            &serde_json::to_value(self).expect("reply serialises"),
            &["sig"],
        )
    }

    pub fn sign(mut self, fed: &DeviceKey) -> Self {
        self.sig = String::new();
        self.sig = b64(&fed.sign(REPLY_CTX, &self.bytes()));
        self
    }

    pub fn verify(&self, from: &PublicDeviceKey) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown reply version");
        from.verify(REPLY_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the relayed answer isn't signed by the server's pinned key")
    }
}

fn relay_aad(id: &str, from: &str, to: &str) -> Vec<u8> {
    canonical::to_vec(&json!({"from": from, "id": id, "to": to}))
}

/// Seal a message to a server's relay key (HPKE base mode, X-Wing:
/// ML-KEM-768 + X25519, HKDF-SHA-256, AES-256-GCM). The addressing is the
/// associated data, so the hub can't send it to anyone else.
pub fn seal(relay_key: &str, id: &str, from: &str, to: &str, m: &Relayed) -> Result<Sealed> {
    let pk = unb64(relay_key)?;
    ensure!(pk.len() == RELAY_KEY_LEN, "invalid: bad relay key");
    let plain = serde_json::to_vec(m)?;
    let (enc, ct) = xwing_seal(&pk, RELAY_INFO, &relay_aad(id, from, to), &plain)?;
    Ok(Sealed {
        id: id.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        enc: b64(&enc),
        ct: b64(&ct),
        at: 0,
    })
}

/// Open a message sealed to this server's relay key (its 32-byte seed).
pub fn open(seed: &[u8], s: &Sealed) -> Result<Relayed> {
    let plain = xwing_open(
        seed,
        RELAY_INFO,
        &relay_aad(&s.id, &s.from, &s.to),
        &unb64(&s.enc)?,
        &unb64(&s.ct)?,
    )
    .context("forbidden: the relayed message doesn't open with this server's relay key")?;
    serde_json::from_slice(&plain).context("invalid: the relayed message is malformed")
}

/// A new relay key pair: (seed, public key base64url).
pub fn relay_keypair() -> (Vec<u8>, String) {
    let (sk, pk) = crate::seclog::xwing_generate();
    (sk, b64(&pk))
}

/// The public relay key of a seed, base64url.
pub fn relay_public(seed: &[u8]) -> Result<String> {
    Ok(b64(&crate::seclog::xwing_public(seed)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(fed: &DeviceKey, company: &DeviceKey, now: i64) -> Profile {
        let rec = CompanyRecord::new(
            company,
            "Beta Corp",
            vec!["https://beta.example".into()],
            1,
            now,
        );
        Profile {
            v: 1,
            domain: "beta.example".into(),
            name: "Beta Corp".into(),
            endpoint: "https://beta.example/v1/federation".into(),
            key: String::new(),
            key_id: String::new(),
            rotations: vec![],
            relay_key: relay_keypair().1,
            services: vec!["relay".into(), "directory".into()],
            listed: true,
            record: Some(rec),
            at: now,
            company_sig: String::new(),
            sig: String::new(),
        }
        .sign(fed, Some(company))
    }

    #[test]
    fn listings_are_signed_and_rounded() {
        assert_eq!(round_count(7), 0);
        assert_eq!(round_count(57), 50);
        assert_eq!(round_count(1234), 1200);
        assert_eq!(round_count(98_765), 98_000);
        let fed = DeviceKey::generate();
        let now = 1_797_465_600_000;
        let l = Listing {
            v: 1,
            kind: "community".into(),
            domain: "beta.example".into(),
            key_id: String::new(),
            id: "s_0123456789abcdef01234567".into(),
            name: "Pottery".into(),
            description: "Clay and kilns".into(),
            category: "art".into(),
            tags: vec!["clay".into()],
            language: "en".into(),
            url: "https://beta.example/join/jexample".into(),
            members: 120,
            manifest: None,
            at: now,
            sig: String::new(),
        }
        .sign(&fed);
        l.verify(&fed.public(), now).unwrap();
        // Another key, a changed field or an exact count are refused.
        assert!(l.verify(&DeviceKey::generate().public(), now).is_err());
        let mut t = l.clone();
        t.name = "Ceramics".into();
        assert!(t.verify(&fed.public(), now).is_err());
        let mut t = l.clone();
        t.members = 123;
        let t = t.sign(&fed);
        assert!(t.verify(&fed.public(), now).is_err());
        // Old listings are stale; app listings need their manifest.
        assert!(l
            .verify(&fed.public(), now + LISTING_MAX_AGE_MS + 1)
            .is_err());
        let mut a = l.clone();
        a.kind = "app".into();
        let a = a.sign(&fed);
        assert!(a.verify(&fed.public(), now).is_err());
    }

    #[test]
    fn profiles_are_signed_by_both_keys() {
        let (fed, company) = (DeviceKey::generate(), DeviceKey::generate());
        let now = 1_797_465_600_000;
        let p = profile(&fed, &company, now);
        p.verify(now).unwrap();
        assert_eq!(p.base_url(), "https://beta.example");
        assert!(p.company().unwrap().starts_with("c_"));
        // Any change breaks it.
        let mut t = p.clone();
        t.endpoint = "https://evil.example/v1/federation".into();
        assert!(t.verify(now).is_err());
        let mut t = p.clone();
        t.listed = false;
        assert!(t.verify(now).is_err());
        // Another company can't claim it.
        let other = DeviceKey::generate();
        let mut t = p.clone();
        t.record = Some(CompanyRecord::new(
            &other,
            "Beta Corp",
            vec!["https://x.example".into()],
            1,
            now,
        ));
        assert!(t.verify(now).is_err());
        // Another federation key can't sign for its id.
        let mut t = p.clone().sign(&DeviceKey::generate(), Some(&company));
        t.key_id = p.key_id.clone();
        assert!(t.verify(now).is_err());
    }

    #[test]
    fn answers_are_bound_to_the_hub_and_the_request() {
        let hub = DeviceKey::generate();
        let now = 1_797_465_600_000;
        let a = sign_answer(&hub, "n1", json!({"x": 1}), now);
        assert_eq!(
            open_answer(&hub.public(), "n1", &a, now).unwrap(),
            json!({"x": 1})
        );
        assert!(open_answer(&hub.public(), "n2", &a, now).is_err());
        assert!(open_answer(&DeviceKey::generate().public(), "n1", &a, now).is_err());
        assert!(open_answer(&hub.public(), "n1", &a, now + 3_600_000).is_err());
        let mut t = a.clone();
        t["body"]["x"] = json!(2);
        assert!(open_answer(&hub.public(), "n1", &t, now).is_err());
    }

    #[test]
    fn blocklists_verify() {
        let hub = DeviceKey::generate();
        let l = Blocklist {
            v: 1,
            hub: String::new(),
            seq: 3,
            at: 1,
            entries: vec![BlockEntry {
                kind: "domain".into(),
                value: "spam.example".into(),
                reason: "spam".into(),
            }],
            sig: String::new(),
        }
        .sign(&hub);
        l.verify(&hub.public()).unwrap();
        let mut t = l.clone();
        t.entries.clear();
        assert!(t.verify(&hub.public()).is_err());
        assert!(l.verify(&DeviceKey::generate().public()).is_err());
    }

    #[test]
    fn relay_messages_open_only_for_their_receiver() {
        let (seed, pk) = relay_keypair();
        assert_eq!(relay_public(&seed).unwrap(), pk);
        let m = Relayed::Request {
            method: "POST".into(),
            target: "https://beta.example/v1/federation/events".into(),
            signature_input: "bf=()".into(),
            signature: "bf=::".into(),
            content_digest: "sha-256=::".into(),
            from: "alpha.example".into(),
            body: b64(b"{\"secret\":\"launch plans\"}"),
            reply: true,
        };
        let s = seal(&pk, "rm_1", "alpha.example", "beta.example", &m).unwrap();
        assert!(!s.ct.contains("launch"));
        assert_eq!(open(&seed, &s).unwrap(), m);
        // Readdressed by the hub: refused.
        let mut t = s.clone();
        t.to = "gamma.example".into();
        assert!(open(&seed, &t).is_err());
        let mut t = s.clone();
        t.from = "gamma.example".into();
        assert!(open(&seed, &t).is_err());
        // Another server's key can't open it.
        let (other, _) = relay_keypair();
        assert!(open(&other, &s).is_err());
        // Replies are signed by the answering server.
        let k = DeviceKey::generate();
        let r = Reply {
            v: 1,
            in_reply_to: "rm_1".into(),
            from: "beta.example".into(),
            to: "alpha.example".into(),
            status: 200,
            body: b64(b"{}"),
            at: 1,
            sig: String::new(),
        }
        .sign(&k);
        r.verify(&k.public()).unwrap();
        let mut t = r.clone();
        t.status = 403;
        assert!(t.verify(&k.public()).is_err());
    }
}
