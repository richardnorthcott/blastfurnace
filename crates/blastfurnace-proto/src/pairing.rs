// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Pairing a new device from one that is already signed in (feature
//! `pairing`, docs/protocol/onboarding.md).
//!
//! Both devices show a six-digit number worked out from both device keys,
//! the pairing's id and a random nonce from each side. Whoever relays the
//! messages (the server, or someone in the middle) can only make the
//! numbers differ: the old device fixes its nonce first by sending its
//! hash ([`commitment`]), the new device then sends its own, and only then
//! does the old one open the hash. So no key can be picked to fit a number
//! already seen, and a swapped key goes unnoticed with a chance of one in
//! a million per try. The order matters:
//!
//! 1. old → `commitment(old key, old nonce)`
//! 2. new → its key, and after it has the commitment, its nonce
//! 3. old → its nonce; the new device checks it against the commitment
//! 4. both show [`number`]; a person compares them
//! 5. old → an [`Approval`] signed with its device key
//!
//! The new device makes its own key; no private key is ever sent.

use crate::{b64, canonical, unb64, DeviceKey, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Signature context of an [`Approval`].
pub const APPROVAL_CTX: &[u8] = b"blastfurnace-pair-v1";
const COMMIT_LABEL: &str = "blastfurnace-pair-commit-v1";
const NUMBER_LABEL: &str = "blastfurnace-pair-number-v1";
/// Characters of a pairing code: no 0, 1, I or O, so it can be read aloud.
pub const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Characters in a pairing code (50 bits).
pub const CODE_LEN: usize = 10;

/// A nonce for one pairing: 32 random bytes.
pub fn nonce() -> String {
    b64(&crate::random_key()[..])
}

fn check_nonce(n: &str) -> Result<Vec<u8>> {
    let v = unb64(n).context("invalid: bad pairing nonce")?;
    ensure!(v.len() == 32, "invalid: a pairing nonce is 32 bytes");
    Ok(v)
}

/// Length-prefixed, so no two lists of parts hash alike.
fn hash(label: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(label.as_bytes());
    h.update([0]);
    for p in parts {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// The old device's promise of its nonce, sent before it hears of the new
/// device.
pub fn commitment(old: &PublicDeviceKey, old_nonce: &str) -> Result<String> {
    Ok(b64(&hash(
        COMMIT_LABEL,
        &[old.as_bytes(), &check_nonce(old_nonce)?],
    )))
}

/// The number both devices show, as `123 456`.
pub fn number(
    pair: &str,
    old: &PublicDeviceKey,
    new: &PublicDeviceKey,
    old_nonce: &str,
    new_nonce: &str,
) -> Result<String> {
    let h = hash(
        NUMBER_LABEL,
        &[
            pair.as_bytes(),
            old.as_bytes(),
            new.as_bytes(),
            &check_nonce(old_nonce)?,
            &check_nonce(new_nonce)?,
        ],
    );
    let mut n = [0u8; 8];
    n.copy_from_slice(&h[..8]);
    let n = u64::from_be_bytes(n) % 1_000_000;
    Ok(format!("{:03} {:03}", n / 1000, n % 1000))
}

/// The digits of a number however it was typed (`123456`, `123 456`).
pub fn digits(n: &str) -> String {
    n.chars().filter(char::is_ascii_digit).collect()
}

/// A pairing code as it is hashed: capitals, without spaces or dashes.
pub fn clean_code(c: &str) -> String {
    c.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// A pairing code as it is shown: `ABCDE-FGHJK`.
pub fn show_code(c: &str) -> String {
    let c = clean_code(c);
    match c.get(..5).zip(c.get(5..)) {
        Some((a, b)) if !b.is_empty() => format!("{a}-{b}"),
        _ => c,
    }
}

/// What the old device signs to let the new one in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub v: u32,
    pub pair: String,
    pub account: String,
    /// The old (signing) device's id.
    pub by: String,
    /// The new device's public key.
    pub device: String,
    /// The number the person compared.
    pub number: String,
    /// When, in ms since 1970.
    pub ts: i64,
}

impl Approval {
    fn bytes(&self) -> Result<Vec<u8>> {
        Ok(canonical::to_vec(&serde_json::to_value(self)?))
    }

    pub fn sign(&self, key: &DeviceKey) -> Result<String> {
        Ok(b64(&key.sign(APPROVAL_CTX, &self.bytes()?)))
    }

    pub fn verify(&self, old: &PublicDeviceKey, sig: &str) -> Result<()> {
        ensure!(
            self.v == 1 && self.by == old.id(),
            "forbidden: that approval is from another device"
        );
        old.verify(APPROVAL_CTX, &self.bytes()?, &unb64(sig)?)
            .context("forbidden: the approval's signature doesn't verify")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_get_the_same_number() {
        let (old, new) = (
            DeviceKey::generate().public(),
            DeviceKey::generate().public(),
        );
        let (a, b) = (nonce(), nonce());
        let n = number("pr_1", &old, &new, &a, &b).unwrap();
        assert_eq!(n.len(), 7);
        assert_eq!(digits(&n).len(), 6);
        assert_eq!(n, number("pr_1", &old, &new, &a, &b).unwrap());
        // Anything changed on the way changes it: 40 swapped keys, nonces
        // and ids can't all collide.
        let same = (0..10)
            .flat_map(|_| {
                let evil = DeviceKey::generate().public();
                [
                    number("pr_1", &old, &evil, &a, &b).unwrap(),
                    number("pr_1", &evil, &new, &a, &b).unwrap(),
                    number("pr_1", &old, &new, &a, &nonce()).unwrap(),
                    number("pr_1", &old, &new, &nonce(), &b).unwrap(),
                ]
            })
            .filter(|x| *x == n)
            .count();
        assert!(same <= 1, "{same}");
        assert_ne!(commitment(&old, &a).unwrap(), commitment(&old, &b).unwrap());
        assert_ne!(commitment(&old, &a).unwrap(), commitment(&new, &a).unwrap());
        assert!(commitment(&old, "short").is_err());
    }

    #[test]
    fn approvals_are_signed_over_every_field() {
        let (old, new) = (DeviceKey::generate(), DeviceKey::generate());
        let a = Approval {
            v: 1,
            pair: "pr_1".into(),
            account: "a_1".into(),
            by: old.public().id(),
            device: new.public().to_b64(),
            number: "123 456".into(),
            ts: 1,
        };
        let sig = a.sign(&old).unwrap();
        a.verify(&old.public(), &sig).unwrap();
        // Signed by the new device, or for another key or account: refused.
        assert!(a.verify(&old.public(), &a.sign(&new).unwrap()).is_err());
        assert!(a.verify(&new.public(), &sig).is_err());
        for b in [
            Approval {
                device: DeviceKey::generate().public().to_b64(),
                ..a.clone()
            },
            Approval {
                account: "a_2".into(),
                ..a.clone()
            },
            Approval {
                pair: "pr_2".into(),
                ..a.clone()
            },
        ] {
            assert!(b.verify(&old.public(), &sig).is_err());
        }
    }

    #[test]
    fn codes_are_read_however_typed() {
        assert_eq!(clean_code(" abcde-fghjk "), "ABCDEFGHJK");
        assert_eq!(show_code("abcdefghjk"), "ABCDE-FGHJK");
        assert_eq!(digits("12 34-56"), "123456");
    }
}
