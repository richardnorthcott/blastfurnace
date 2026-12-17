// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Cross-company federation (spec §14): the records servers exchange.
//!
//! Every server has a **federation key**, a hybrid key of the same form as a
//! device key, named by its key id ([`key_id`]). A host invites a partner's
//! domain to a space with a signed, single-use, expiring [`Invite`]; a key
//! change is a [`Rotation`] signed by the old key. Space-wide [`Rules`] are
//! the host's; each partner sets its own [`Policy`].

use crate::keys::{DeviceKey, PublicDeviceKey};
use crate::{b64, canonical, check_id, unb64};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const INVITE_CTX: &[u8] = b"blastfurnace-federation-invite-v1";
pub const ROTATION_CTX: &[u8] = b"blastfurnace-federation-rotation-v1";
/// An invite lasts this long unless the host says otherwise…
pub const INVITE_DAYS: i64 = 7;
/// …and never longer than this.
pub const MAX_INVITE_DAYS: i64 = 30;
/// How long a partner queues its members' events while the host is away.
pub const QUEUE_DAYS: i64 = 7;
const DAY_MS: i64 = 24 * 3600 * 1000;

/// A federation key's id: `fk_` and the first 16 bytes of SHA-256 of the
/// public key, in hex.
pub fn key_id(pk: &PublicDeviceKey) -> String {
    format!("fk_{}", hex::encode(&Sha256::digest(pk.as_bytes())[..16]))
}

/// A federation domain: lower-case letters, digits and `-` in dot-separated
/// labels of 1 to 63, at least two labels, at most 253 bytes.
pub fn valid_domain(d: &str) -> bool {
    d.len() <= 253
        && d.contains('.')
        && d.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

/// Lower-cases and trims a domain the way people type it.
pub fn normalize_domain(d: &str) -> String {
    d.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// How an account of another server is named here: `handle@domain`.
pub fn remote_handle(handle: &str, home: &str) -> String {
    if handle.contains('@') {
        handle.to_string()
    } else {
        format!("{handle}@{home}")
    }
}

/// The short code both admins can read to each other to check they see the
/// same link: three groups of four digits over the invite id and both keys.
pub fn verification_code(invite: &str, host_key: &str, partner_key: &str) -> String {
    let mut h = Sha256::new();
    for part in [
        b"blastfurnace-federation-code-v1".as_slice(),
        invite.as_bytes(),
        host_key.as_bytes(),
        partner_key.as_bytes(),
    ] {
        h.update(part);
        h.update([0u8]);
    }
    let d = h.finalize();
    (0..3)
        .map(|i| {
            let n = u32::from_be_bytes([0, d[i * 3], d[i * 3 + 1], d[i * 3 + 2]]) % 10_000;
            format!("{n:04}")
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Space-wide rules, set by the host and shown to partners before they
/// accept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    /// Whether agents from partner companies may join.
    #[serde(default)]
    pub outside_agents: bool,
    /// Every company keeps its copy at least this long (a promise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_retention_days: Option<u32>,
    /// Delete after this long, everywhere (a promise backed by contract).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retention_days: Option<u32>,
    /// How the space is moderated, in words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub moderation: String,
    /// The space is end-to-end encrypted (MLS, feature `e2ee`): partners
    /// replicate only sealed words, and their people's devices join the
    /// space's group. Always the space's own setting, which is fixed when
    /// it is made.
    #[serde(default)]
    pub e2ee: bool,
}

impl Rules {
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.moderation.len() <= 2000,
            "invalid: moderation is too long"
        );
        if let (Some(a), Some(b)) = (self.min_retention_days, self.max_retention_days) {
            ensure!(a <= b, "invalid: minimum retention is above the maximum");
        }
        Ok(())
    }
}

/// What the cloud-AI label says about a company's posts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiLabel {
    /// Agents may send this company's posts to cloud AI models.
    #[default]
    Allowed,
    /// Only on-premises or on-device models may read them.
    LocalOnly,
    /// No AI may read them.
    NotAllowed,
}

/// A partner's own policy for its copy and its people.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    /// Whether this company's agents may join.
    #[serde(default)]
    pub agents: bool,
    /// How long this company keeps its copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    /// The label on this company's posts.
    #[serde(default)]
    pub ai: AiLabel,
    /// A legal hold on this company's copy: deletes are recorded but the
    /// copy is kept.
    #[serde(default)]
    pub legal_hold: bool,
}

impl Policy {
    /// The policy must keep the space's promises.
    pub fn check(&self, rules: &Rules) -> Result<()> {
        if let (Some(min), Some(r)) = (rules.min_retention_days, self.retention_days) {
            ensure!(
                r >= min,
                "invalid: the space asks every company to keep it at least {min} days"
            );
        }
        if let (Some(max), Some(r)) = (rules.max_retention_days, self.retention_days) {
            ensure!(
                r <= max,
                "invalid: the space asks every company to delete it after {max} days"
            );
        }
        ensure!(
            !self.agents || rules.outside_agents,
            "invalid: the host doesn't let outside agents join this space"
        );
        Ok(())
    }
}

/// Where a partner's copy starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backfill {
    /// The whole history.
    #[default]
    Full,
    /// The space's structure, and posts made from the link on.
    FromNow,
}

/// A host's signed invitation of a partner domain to a space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    pub v: u32,
    /// The link id (`fl_…`), the same on both servers.
    pub id: String,
    pub space: String,
    pub space_name: String,
    #[serde(default)]
    pub topic: String,
    /// The host's federation domain.
    pub host: String,
    /// The host's federation key (base64url).
    pub host_key: String,
    /// The invited domain. The invite is good only there.
    pub to: String,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub backfill: Backfill,
    pub created_at: i64,
    pub expires_at: i64,
    pub sig: String,
}

impl Invite {
    fn bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("invite serialises");
        v["sig"] = serde_json::Value::String(String::new());
        canonical::to_vec(&v)
    }

    pub fn sign(mut self, key: &DeviceKey) -> Self {
        self.host_key = key.public().to_b64();
        self.sig = String::new();
        let sig = key.sign(INVITE_CTX, &self.bytes());
        self.sig = b64(&sig);
        self
    }

    pub fn host_public(&self) -> Result<PublicDeviceKey> {
        PublicDeviceKey::from_b64(&self.host_key).context("invalid: bad host key")
    }

    /// The checks a partner makes on an invite it receives (spec §14.5):
    /// version, ids, domains, that it is for `me`, the rules, the time
    /// window and the host's signature. Single use is the host's to keep
    /// (it accepts each invite once).
    pub fn check(&self, me: &str, now: i64) -> Result<()> {
        ensure!(self.v == 1, "invalid: unknown invite version");
        check_id(&self.id)?;
        ensure!(self.id.starts_with("fl_"), "invalid: bad link id");
        check_id(&self.space)?;
        ensure!(
            valid_domain(&self.host) && valid_domain(&self.to),
            "invalid: bad domain in the invite"
        );
        ensure!(
            self.to == me,
            "forbidden: this invite is for {}, not {me}",
            self.to
        );
        ensure!(self.host != me, "invalid: an invite from ourselves");
        ensure!(
            !self.space_name.trim().is_empty() && self.space_name.len() <= crate::MAX_TITLE,
            "invalid: bad space name"
        );
        ensure!(
            self.topic.len() <= crate::MAX_BODY,
            "invalid: topic too long"
        );
        self.rules.check()?;
        ensure!(self.expires_at > now, "forbidden: the invite has expired");
        ensure!(
            self.expires_at <= now + MAX_INVITE_DAYS * DAY_MS + 60_000
                && self.created_at <= now + 300_000,
            "invalid: the invite's dates are out of range"
        );
        let pk = self.host_public()?;
        pk.verify(INVITE_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the invite's signature doesn't verify")?;
        Ok(())
    }
}

/// A federation key change, signed by the old key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rotation {
    pub v: u32,
    pub domain: String,
    /// Key id of the old key.
    pub old: String,
    /// Key id of the new key.
    pub new: String,
    /// The new public key (base64url).
    pub key: String,
    pub at: i64,
    pub sig: String,
}

impl Rotation {
    fn bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("rotation serialises");
        v["sig"] = serde_json::Value::String(String::new());
        canonical::to_vec(&v)
    }

    pub fn new(domain: &str, old: &DeviceKey, new: &PublicDeviceKey, at: i64) -> Self {
        let mut r = Self {
            v: 1,
            domain: domain.to_string(),
            old: key_id(&old.public()),
            new: key_id(new),
            key: new.to_b64(),
            at,
            sig: String::new(),
        };
        r.sig = b64(&old.sign(ROTATION_CTX, &r.bytes()));
        r
    }

    /// Checks the rotation against the pinned old key; answers the new key.
    pub fn verify(&self, old: &PublicDeviceKey) -> Result<PublicDeviceKey> {
        ensure!(self.v == 1, "invalid: unknown rotation version");
        ensure!(self.old == key_id(old), "invalid: rotation of another key");
        let new = PublicDeviceKey::from_b64(&self.key)?;
        ensure!(
            self.new == key_id(&new),
            "invalid: rotation names another key"
        );
        old.verify(ROTATION_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the rotation isn't signed by the old key")?;
        Ok(new)
    }
}

/// Follow a chain of rotations from a pinned key to the key `want`.
pub fn follow_rotations(
    pinned: &PublicDeviceKey,
    rotations: &[Rotation],
    want: &str,
) -> Result<PublicDeviceKey> {
    let mut cur = pinned.clone();
    for _ in 0..rotations.len() + 1 {
        if key_id(&cur) == want {
            return Ok(cur);
        }
        let Some(r) = rotations.iter().find(|r| r.old == key_id(&cur)) else {
            break;
        };
        cur = r.verify(&cur)?;
    }
    bail!("forbidden: no signed rotation leads from the pinned key to {want}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invite(key: &DeviceKey, now: i64) -> Invite {
        Invite {
            v: 1,
            id: "fl_0123456789abcdef01234567".into(),
            space: "s_shared".into(),
            space_name: "Joint launch".into(),
            topic: String::new(),
            host: "alpha.example".into(),
            host_key: String::new(),
            to: "beta.example".into(),
            rules: Rules::default(),
            backfill: Backfill::Full,
            created_at: now,
            expires_at: now + INVITE_DAYS * DAY_MS,
            sig: String::new(),
        }
        .sign(key)
    }

    #[test]
    fn invites_are_bound_signed_and_expire() {
        let k = DeviceKey::generate();
        let now = 1_797_465_600_000;
        let i = invite(&k, now);
        i.check("beta.example", now).unwrap();
        // Bound to the invited domain.
        assert!(i.check("gamma.example", now).is_err());
        // Expires.
        assert!(i.check("beta.example", now + 8 * DAY_MS).is_err());
        // Any change breaks the signature.
        let mut t = i.clone();
        t.to = "gamma.example".into();
        assert!(t.check("gamma.example", now).is_err());
        let mut t = i.clone();
        t.backfill = Backfill::FromNow;
        assert!(t.check("beta.example", now).is_err());
        // Another key can't sign for it.
        let mut t = i.clone();
        t.host_key = DeviceKey::generate().public().to_b64();
        assert!(t.check("beta.example", now).is_err());
        // Too long a life is refused even when signed.
        let mut t = invite(&k, now);
        t.expires_at = now + 90 * DAY_MS;
        let t = t.sign(&k);
        assert!(t.check("beta.example", now).is_err());
        // An encrypted space can be shared (feature `e2ee`).
        let mut t = invite(&k, now);
        t.rules.e2ee = true;
        let t = t.sign(&k);
        assert!(t.check("beta.example", now).is_ok());
    }

    #[test]
    fn rotations_chain_from_the_pinned_key() {
        let (a, b, c) = (
            DeviceKey::generate(),
            DeviceKey::generate(),
            DeviceKey::generate(),
        );
        let r1 = Rotation::new("alpha.example", &a, &b.public(), 1);
        let r2 = Rotation::new("alpha.example", &b, &c.public(), 2);
        let got =
            follow_rotations(&a.public(), &[r2.clone(), r1.clone()], &key_id(&c.public())).unwrap();
        assert_eq!(got, c.public());
        // A rotation signed by someone else is refused.
        let forged = Rotation::new("alpha.example", &c, &DeviceKey::generate().public(), 3);
        let mut f = forged.clone();
        f.old = key_id(&a.public());
        assert!(follow_rotations(&a.public(), &[f], &forged.new).is_err());
        // No chain, no key.
        assert!(follow_rotations(&a.public(), &[r2], &key_id(&c.public())).is_err());
    }

    #[test]
    fn domains_codes_and_policies() {
        assert!(valid_domain("partner.co.jp"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("Partner.example"));
        assert!(!valid_domain("-a.example"));
        assert_eq!(normalize_domain(" Partner.Example. "), "partner.example");
        let code = verification_code("fl_x", "k1", "k2");
        assert_eq!(code.len(), 14);
        assert_eq!(code, verification_code("fl_x", "k1", "k2"));
        assert_ne!(code, verification_code("fl_x", "k2", "k1"));
        assert_eq!(remote_handle("ken", "beta.example"), "ken@beta.example");
        assert_eq!(remote_handle("x@c.example", "beta.example"), "x@c.example");
        let rules = Rules {
            min_retention_days: Some(365),
            ..Default::default()
        };
        assert!(Policy {
            retention_days: Some(30),
            ..Default::default()
        }
        .check(&rules)
        .is_err());
        assert!(Policy {
            agents: true,
            ..Default::default()
        }
        .check(&rules)
        .is_err());
        Policy::default().check(&rules).unwrap();
    }
}
