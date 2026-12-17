// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Flux's own event kinds, and the post-quantum attestations they carry.
//!
//! | Kind | Signed by | What |
//! |---|---|---|
//! | 31640 | furnace | Flux announcement (addressable, `d` = company id) |
//! | 31641 | person | Identity claim: "this key is account A on company C" |
//! | 31642 | furnace | Identity attestation (addressable, `d` = the person's key) |
//! | 4640 | furnace | Approval request, in a linked channel |
//! | 4641 | person | Approval answer to a request |
//!
//! An attestation is signed by the furnace's company key (Ed25519 and
//! ML-DSA-65, both must verify; context `blastfurnace-flux-attestation-v1`)
//! over the canonical JSON of `{v, purpose, company, pubkey, account?, ts}`,
//! so the link between a Nostr key and a Blastfurnace id doesn't rest on
//! secp256k1 alone.

use crate::event::{Event, Unsigned};
use crate::kind;
use anyhow::{ensure, Context, Result};
use blastfurnace_proto::{b64, canonical, dht, unb64, DeviceKey, PublicDeviceKey};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const ATTESTATION_CTX: &[u8] = b"blastfurnace-flux-attestation-v1";
/// An identity claim older than this is refused.
pub const CLAIM_TTL_SECS: u64 = 24 * 3600;

/// A company key's signed statement about a Nostr key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    pub v: u32,
    /// `furnace`: the key is this company's Flux key. `identity`: the key
    /// belongs to `account` on this company.
    pub purpose: String,
    pub company: String,
    /// The Nostr public key, hex.
    pub pubkey: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Seconds since 1970.
    pub ts: u64,
    /// The company's hybrid public key, base64.
    pub key: String,
    /// Ed25519 ‖ ML-DSA-65 signature, base64.
    pub sig: String,
}

impl Attestation {
    fn signed_bytes(&self) -> Vec<u8> {
        let mut v = json!({
            "v": self.v, "purpose": self.purpose, "company": self.company,
            "pubkey": self.pubkey, "ts": self.ts,
        });
        if let Some(a) = &self.account {
            v["account"] = json!(a);
        }
        canonical::to_vec(&v)
    }

    pub fn new(
        company_key: &DeviceKey,
        purpose: &str,
        pubkey: &str,
        account: Option<&str>,
        ts: u64,
    ) -> Self {
        let public = company_key.public();
        let mut a = Attestation {
            v: 1,
            purpose: purpose.into(),
            company: dht::company_id(&public),
            pubkey: pubkey.into(),
            account: account.map(str::to_string),
            ts,
            key: public.to_b64(),
            sig: String::new(),
        };
        a.sig = b64(&company_key.sign(ATTESTATION_CTX, &a.signed_bytes()));
        a
    }

    /// Checks the key is the company's (its id is the key's hash) and both
    /// halves of the signature verify.
    pub fn verify(&self) -> Result<()> {
        ensure!(self.v == 1, "unknown attestation version");
        ensure!(
            matches!(self.purpose.as_str(), "furnace" | "identity"),
            "unknown attestation purpose"
        );
        let public = PublicDeviceKey::from_b64(&self.key)?;
        ensure!(
            dht::company_id(&public) == self.company,
            "the attestation's key isn't its company's"
        );
        public
            .verify(ATTESTATION_CTX, &self.signed_bytes(), &unb64(&self.sig)?)
            .context("the attestation's signature does not verify")
    }
}

/// The furnace's announcement: who it is, where it answers, its relays,
/// and its company key's attestation of this Nostr key. Content is JSON:
/// `{name, company, endpoint, attestation}`.
pub fn announcement(
    name: &str,
    company: &str,
    endpoint: &str,
    relays: &[String],
    att: &Attestation,
    now: u64,
) -> Unsigned {
    let content = json!({
        "name": name, "company": company, "endpoint": endpoint, "attestation": att,
    })
    .to_string();
    let mut u = Unsigned::new(kind::FLUX_ANNOUNCEMENT, content, now)
        .tag(&["d", company])
        .tag(&["blastfurnace", company]);
    if !endpoint.is_empty() {
        u = u.tag(&["endpoint", endpoint]);
    }
    for r in relays {
        u = u.tag(&["r", r]);
    }
    u.tag(&["alt", "Blastfurnace Flux announcement"])
}

/// Reads and checks an announcement: the event's signature, then the
/// company's attestation of the event's key. Returns (company, endpoint,
/// relays).
pub fn check_announcement(ev: &Event) -> Result<(String, String, Vec<String>)> {
    ev.verify()?;
    ensure!(
        ev.kind == kind::FLUX_ANNOUNCEMENT,
        "not a Flux announcement"
    );
    let v: serde_json::Value = serde_json::from_str(&ev.content)?;
    let att: Attestation = serde_json::from_value(v["attestation"].clone())?;
    att.verify()?;
    ensure!(
        att.purpose == "furnace" && att.pubkey == ev.pubkey,
        "the attestation is for another key"
    );
    ensure!(
        ev.tag("d") == Some(att.company.as_str()),
        "announcement names another company"
    );
    Ok((
        att.company,
        v["endpoint"].as_str().unwrap_or("").to_string(),
        ev.values("r").map(str::to_string).collect(),
    ))
}

/// The person's half of an identity link, which they sign with their own
/// Nostr key (in Buzz, say): it names their account, the furnace's key and
/// the one-time challenge the furnace gave them.
pub fn identity_claim(
    company: &str,
    account: &str,
    furnace: &str,
    challenge: &str,
    now: u64,
) -> Unsigned {
    Unsigned::new(
        kind::FLUX_IDENTITY_CLAIM,
        format!("I am Blastfurnace account {account} on {company}."),
        now,
    )
    .tag(&["d", &format!("{company}:{account}")])
    .tag(&["blastfurnace", company, account])
    .tag(&["p", furnace])
    .tag(&["challenge", challenge])
    .tag(&["alt", "Blastfurnace identity link"])
}

/// Checks a person's claim against what the furnace expects.
pub fn check_identity_claim(
    ev: &Event,
    company: &str,
    account: &str,
    furnace: &str,
    challenge: &str,
    now: u64,
) -> Result<()> {
    ev.verify()?;
    ensure!(
        ev.kind == kind::FLUX_IDENTITY_CLAIM,
        "not a Flux identity claim (kind 31641)"
    );
    let bf = ev
        .tags_named("blastfurnace")
        .next()
        .context("the claim names no Blastfurnace account")?;
    ensure!(
        bf.get(1).map(String::as_str) == Some(company)
            && bf.get(2).map(String::as_str) == Some(account),
        "the claim names another account"
    );
    ensure!(
        ev.values("p").any(|p| p == furnace),
        "the claim names another furnace"
    );
    ensure!(
        ev.tag("challenge") == Some(challenge),
        "the claim's challenge doesn't match"
    );
    ensure!(
        ev.created_at + CLAIM_TTL_SECS >= now && ev.created_at <= now + 600,
        "the claim is too old, or from the future"
    );
    Ok(())
}

/// The furnace's half: its company key's attestation that `pubkey` is
/// `account`, published by the furnace's Nostr key.
pub fn identity_attestation(att: &Attestation, claim: &str, now: u64) -> Unsigned {
    Unsigned::new(
        kind::FLUX_IDENTITY_ATTESTATION,
        serde_json::to_string(att).expect("attestations serialise"),
        now,
    )
    .tag(&["d", &att.pubkey])
    .tag(&["p", &att.pubkey])
    .tag(&["e", claim])
    .tag(&[
        "blastfurnace",
        &att.company,
        att.account.as_deref().unwrap_or(""),
    ])
    .tag(&["alt", "Blastfurnace identity attestation"])
}

/// An approval request in a linked channel. `native` says the action needs
/// an approval in Blastfurnace itself (ML-DSA), so a Buzz answer is only
/// advisory.
pub fn approval_request(
    group: &str,
    company: &str,
    request: &str,
    action: &str,
    summary: &str,
    native: bool,
    now: u64,
) -> Unsigned {
    Unsigned::new(kind::FLUX_APPROVAL_REQUEST, summary, now)
        .tag(&["h", group])
        .tag(&["d", request])
        .tag(&["blastfurnace", company, request])
        .tag(&["action", action])
        .tag(&["native", if native { "true" } else { "false" }])
        .tag(&["alt", "Blastfurnace approval request"])
}

/// A person's answer: `approve` or `reject` as the content's first word.
pub fn approval(
    group: &str,
    request_event: &str,
    furnace: &str,
    approve: bool,
    now: u64,
) -> Unsigned {
    Unsigned::new(
        kind::FLUX_APPROVAL,
        if approve { "approve" } else { "reject" },
        now,
    )
    .tag(&["h", group])
    .tag(&["e", request_event])
    .tag(&["p", furnace])
}

/// Reads an approval answer: (request event id, approve?).
pub fn read_approval(ev: &Event) -> Option<(String, bool)> {
    if ev.kind != kind::FLUX_APPROVAL {
        return None;
    }
    let req = ev.tag("e")?.to_string();
    let word = ev
        .content
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match word.as_str() {
        "approve" | "approved" | "yes" | "+" => Some((req, true)),
        "reject" | "rejected" | "no" | "-" => Some((req, false)),
        _ => None,
    }
}

/// A NIP-01 profile (kind 0) for the furnace: a bot.
pub fn profile(name: &str, about: &str, website: &str, now: u64) -> Unsigned {
    let mut c = json!({"name": name, "display_name": name, "about": about, "bot": true});
    if !website.is_empty() {
        c["website"] = json!(website);
    }
    Unsigned::new(kind::PROFILE, c.to_string(), now)
}

/// A NIP-65 relay list (kind 10002): every relay is read and write.
pub fn relay_list(relays: &[String], now: u64) -> Unsigned {
    let mut u = Unsigned::new(kind::RELAY_LIST, "", now);
    for r in relays {
        u = u.tag(&["r", r]);
    }
    u
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Keys;

    #[test]
    fn announcements_and_identity_links() {
        let company_key = DeviceKey::from_secret_bytes(&[7u8; 64]).unwrap();
        let company = dht::company_id(&company_key.public());
        let furnace = Keys::from_secret_hex(&"11".repeat(32)).unwrap();
        let now = 1_800_000_000;
        let att = Attestation::new(&company_key, "furnace", &furnace.public_hex(), None, now);
        att.verify().unwrap();
        let relays = vec!["wss://relay.test".to_string()];
        let ev = announcement("Acme", &company, "https://bf.acme.test", &relays, &att, now)
            .sign(&furnace);
        let (c, e, r) = check_announcement(&ev).unwrap();
        assert_eq!(
            (c.as_str(), e.as_str(), r),
            (company.as_str(), "https://bf.acme.test", relays.clone())
        );
        // Another key can't reuse the attestation.
        let other = Keys::from_secret_hex(&"22".repeat(32)).unwrap();
        let stolen =
            announcement("Acme", &company, "https://evil.test", &relays, &att, now).sign(&other);
        assert!(check_announcement(&stolen).is_err());
        // A tampered attestation fails.
        let mut bad = att.clone();
        bad.pubkey = other.public_hex();
        assert!(bad.verify().is_err());

        // The person's claim.
        let person = Keys::from_secret_hex(&"33".repeat(32)).unwrap();
        let claim =
            identity_claim(&company, "a_ken", &furnace.public_hex(), "chal-1", now).sign(&person);
        check_identity_claim(
            &claim,
            &company,
            "a_ken",
            &furnace.public_hex(),
            "chal-1",
            now,
        )
        .unwrap();
        assert!(check_identity_claim(
            &claim,
            &company,
            "a_aiko",
            &furnace.public_hex(),
            "chal-1",
            now
        )
        .is_err());
        assert!(check_identity_claim(
            &claim,
            &company,
            "a_ken",
            &furnace.public_hex(),
            "chal-2",
            now
        )
        .is_err());
        assert!(check_identity_claim(
            &claim,
            &company,
            "a_ken",
            &furnace.public_hex(),
            "chal-1",
            now + 2 * CLAIM_TTL_SECS
        )
        .is_err());
        let ia = Attestation::new(
            &company_key,
            "identity",
            &person.public_hex(),
            Some("a_ken"),
            now,
        );
        let pub_ev = identity_attestation(&ia, &claim.id, now).sign(&furnace);
        pub_ev.verify().unwrap();
        let back: Attestation = serde_json::from_str(&pub_ev.content).unwrap();
        back.verify().unwrap();
        assert_eq!(back.account.as_deref(), Some("a_ken"));

        // Approvals.
        let a = approval("g", &"ab".repeat(32), &furnace.public_hex(), true, now).sign(&person);
        assert_eq!(read_approval(&a), Some(("ab".repeat(32), true)));
    }
}
