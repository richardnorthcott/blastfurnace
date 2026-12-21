// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End-to-end encrypted spaces (feature `e2ee`, spec §17).
//!
//! An encrypted space is one MLS group (RFC 9420) of every device of every
//! member. The words of an event (titles, bodies, cards, steps, list
//! values…) travel as an MLS application message in [`Sealed`], inside the
//! ordinary signed event: the outer event keeps its ids, parents, kinds and
//! times, so the host can order, bump and federate it, and stays signed by
//! the author's device with the hybrid Ed25519 + ML-DSA-65 key.
//!
//! The MLS cipher suite is X-Wing (ML-KEM-768 + X25519) with ChaCha20-
//! Poly1305, SHA-256 and Ed25519 ([`CIPHERSUITE`]): hybrid post-quantum
//! confidentiality. MLS's own signatures are Ed25519 only, so every MLS
//! credential carries a hybrid signature of the device key over the leaf's
//! MLS signature key ([`credential_identity`]), and every MLS message
//! travels inside a hybrid-signed event.

use crate::{canonical, Op, PublicDeviceKey};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519. Not yet registered with
/// IANA (draft-ietf-mls-pq-ciphersuites); see docs/SECURITY.md.
pub const CIPHERSUITE: u16 = 0x004D;
/// Name of [`CIPHERSUITE`], for status screens.
pub const CIPHERSUITE_NAME: &str = "MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519";
/// Context of the device key's signature over a leaf's MLS signature key.
pub const CREDENTIAL_CTX: &[u8] = b"blastfurnace-mls-credential-v1";
/// Prefix of the MLS authenticated data that binds a ciphertext to its event.
pub const AAD_CTX: &[u8] = b"blastfurnace-e2ee-v1";
/// Largest sealed ciphertext (base64url characters).
pub const MAX_SEALED: usize = 768 * 1024;
/// Largest MLS commit (base64url characters).
pub const MAX_COMMIT: usize = 1024 * 1024;
/// Largest MLS welcome (base64url characters).
pub const MAX_WELCOME: usize = 3 * 1024 * 1024;
/// Largest key package (bytes).
pub const MAX_KEY_PACKAGE: usize = 16 * 1024;
/// What a sealed event shows for a link (a run artifact's url).
pub const SEALED_URL: &str = "https://sealed.invalid/";
/// What a replica shows for words it can't decrypt: sealed before this
/// device joined, or for a device that was removed.
pub const UNREADABLE: &str = "[encrypted]";

/// The encrypted words of an event: an MLS `PrivateMessage` (TLS
/// serialised, base64url) made in group epoch `epoch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    pub epoch: u64,
    pub ct: String,
}

/// What a [`Sealed`] decrypts to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Content {
    /// The whole op, words included. With its words taken out
    /// ([`Op::seal_view`]) it must equal the outer event's op.
    pub op: Op,
    /// Keys of encrypted attachments, by attachment id (reserved for the
    /// attachments feature; base64url).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attachment_keys: BTreeMap<String, String>,
}

/// The MLS authenticated data of a sealed event: binds the ciphertext to
/// its space and to the outer op, so it can't be moved to another post.
pub fn aad(space: &str, outer: &Op) -> Vec<u8> {
    aad_raw(space, &serde_json::to_value(outer).expect("op serialises"))
}

/// [`aad`] for an outer op as sent, which this version may not know.
pub fn aad_raw(space: &str, outer: &serde_json::Value) -> Vec<u8> {
    let mut v = AAD_CTX.to_vec();
    v.push(0);
    v.extend_from_slice(space.as_bytes());
    v.push(0);
    v.extend_from_slice(&canonical::to_vec(outer));
    v
}

fn credential_message(device: &str, mls_key: &[u8]) -> Vec<u8> {
    let mut m = device.as_bytes().to_vec();
    m.push(0);
    m.extend_from_slice(mls_key);
    m
}

/// The identity of a device's MLS basic credential: its device id, a zero
/// byte, and the device key's hybrid signature over `device ‖ 0x00 ‖
/// mls_key` (context [`CREDENTIAL_CTX`]). Anyone with the directory can
/// check that the leaf belongs to that device.
pub fn credential_identity(key: &crate::DeviceKey, mls_key: &[u8]) -> Vec<u8> {
    let device = key.public().id();
    let sig = key.sign(CREDENTIAL_CTX, &credential_message(&device, mls_key));
    let mut v = device.into_bytes();
    v.push(0);
    v.extend_from_slice(&sig);
    v
}

/// The device id a credential names, unchecked.
pub fn credential_device(identity: &[u8]) -> Result<String> {
    let at = identity
        .iter()
        .position(|b| *b == 0)
        .context("credential has no device id")?;
    let d = std::str::from_utf8(&identity[..at]).context("bad device id")?;
    crate::check_id(d)?;
    ensure!(d.starts_with("d_"), "credential doesn't name a device");
    Ok(d.to_string())
}

/// Checks a credential against the device's key from the directory and
/// the leaf's MLS signature key; returns the device id.
pub fn verify_credential(
    identity: &[u8],
    mls_key: &[u8],
    device_key: &PublicDeviceKey,
) -> Result<String> {
    let device = credential_device(identity)?;
    ensure!(device_key.id() == device, "credential names another device");
    let sig = &identity[device.len() + 1..];
    device_key
        .verify(CREDENTIAL_CTX, &credential_message(&device, mls_key), sig)
        .context("the device key didn't sign this MLS key")?;
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceKey, PostType};

    #[test]
    fn credential_roundtrip() {
        let k = DeviceKey::generate();
        let other = DeviceKey::generate();
        let id = credential_identity(&k, b"mls-key");
        assert_eq!(credential_device(&id).unwrap(), k.public().id());
        assert_eq!(
            verify_credential(&id, b"mls-key", &k.public()).unwrap(),
            k.public().id()
        );
        assert!(verify_credential(&id, b"another-key", &k.public()).is_err());
        assert!(verify_credential(&id, b"mls-key", &other.public()).is_err());
    }

    #[test]
    fn seal_view_and_aad() {
        let op = Op::PostCreate {
            post: "p_1".into(),
            title: "Plans".into(),
            body: "secret".into(),
            post_type: PostType::Question,
            no_bump: false,
            card: None,
        };
        let blank = op.seal_view();
        assert!(blank.sealable());
        assert!(blank.validate_sealed().is_ok());
        assert!(op.validate_sealed().is_err(), "words left in the outer op");
        assert_ne!(aad("s_1", &blank), aad("s_2", &blank));
        let filled = blank.fill_texts(UNREADABLE);
        assert!(filled.validate().is_ok());
        assert!(!Op::Delete {
            target: "p_1".into()
        }
        .sealable());
        // A run's artifacts: titles and links are sealed, and the outer op
        // still validates.
        let op = Op::RunArtifacts {
            run: "r_1".into(),
            artifacts: vec![crate::RunArtifact {
                kind: "plan".into(),
                title: "Migration plan".into(),
                url: Some("https://example.com/private/plan".into()),
                post: None,
                comment: None,
                file: None,
                sha256: None,
            }],
        };
        let blank = op.seal_view();
        let Op::RunArtifacts { artifacts, .. } = &blank else {
            unreachable!()
        };
        assert_eq!(artifacts[0].title, "");
        assert_eq!(artifacts[0].url.as_deref(), Some(SEALED_URL));
        assert!(blank.validate_sealed().is_ok());
        assert!(blank.fill_texts(UNREADABLE).validate().is_ok());
    }
}
