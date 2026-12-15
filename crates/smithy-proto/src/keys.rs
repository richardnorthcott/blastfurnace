// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Hybrid Ed25519 + ML-DSA-65 (FIPS 204) device keys.
//!
//! Both halves must verify, so a signature stays sound if either algorithm is
//! broken: ML-DSA covers a future quantum attacker, Ed25519 covers an
//! implementation flaw in the newer scheme. The signature is
//! Ed25519 (64 bytes) || ML-DSA-65 (3309 bytes); the public key is
//! Ed25519 (32) || ML-DSA-65 (1952). The secret is two 32-byte seeds.

use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use ml_dsa::{EncodedVerifyingKey, Keypair as _, MlDsa65};
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const ED_SIG: usize = 64;
const DSA_SIG: usize = 3309;
const ED_PK: usize = 32;
const DSA_PK: usize = 1952;

type DsaVerifying = ml_dsa::VerifyingKey<MlDsa65>;
type DsaSignature = ml_dsa::Signature<MlDsa65>;

/// A device's secret key. Zeroed when dropped; never leaves the device.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct DeviceKey {
    ed_seed: [u8; 32],
    dsa_seed: [u8; 32],
}

impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceKey({})", self.public().id())
    }
}

fn ed_message(ctx: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(ctx.len() + 1 + msg.len());
    m.extend_from_slice(ctx);
    m.push(0);
    m.extend_from_slice(msg);
    m
}

impl DeviceKey {
    pub fn generate() -> Self {
        let mut k = Self {
            ed_seed: [0; 32],
            dsa_seed: [0; 32],
        };
        rand::rngs::OsRng.fill_bytes(&mut k.ed_seed);
        rand::rngs::OsRng.fill_bytes(&mut k.dsa_seed);
        k
    }

    /// 64 bytes: the Ed25519 seed then the ML-DSA seed.
    pub fn to_secret_bytes(&self) -> zeroize::Zeroizing<Vec<u8>> {
        let mut v = zeroize::Zeroizing::new(Vec::with_capacity(64));
        v.extend_from_slice(&self.ed_seed);
        v.extend_from_slice(&self.dsa_seed);
        v
    }

    pub fn from_secret_bytes(b: &[u8]) -> Result<Self> {
        ensure!(b.len() == 64, "device secret has the wrong size");
        let mut k = Self {
            ed_seed: [0; 32],
            dsa_seed: [0; 32],
        };
        k.ed_seed.copy_from_slice(&b[..32]);
        k.dsa_seed.copy_from_slice(&b[32..]);
        Ok(k)
    }

    fn dsa(&self) -> ml_dsa::SigningKey<MlDsa65> {
        let seed = ml_dsa::Seed::try_from(&self.dsa_seed[..]).expect("32-byte seed");
        ml_dsa::SigningKey::<MlDsa65>::from_seed(&seed)
    }

    pub fn public(&self) -> PublicDeviceKey {
        let ed = SigningKey::from_bytes(&self.ed_seed).verifying_key();
        let mut bytes = ed.as_bytes().to_vec();
        bytes.extend_from_slice(&self.dsa().verifying_key().encode());
        PublicDeviceKey { bytes }
    }

    pub fn sign(&self, ctx: &[u8], msg: &[u8]) -> Vec<u8> {
        let ed = SigningKey::from_bytes(&self.ed_seed);
        let mut sig = ed.sign(&ed_message(ctx, msg)).to_bytes().to_vec();
        let dsa = self
            .dsa()
            .expanded_key()
            .sign_deterministic(msg, ctx)
            .expect("ML-DSA-65 signs any message with a short context");
        sig.extend_from_slice(&dsa.encode());
        sig
    }
}

/// The public half: Ed25519 || ML-DSA-65.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicDeviceKey {
    bytes: Vec<u8>,
}

impl std::fmt::Debug for PublicDeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PublicDeviceKey({})", self.id())
    }
}

impl PublicDeviceKey {
    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        ensure!(
            b.len() == ED_PK + DSA_PK,
            "device public key has the wrong size"
        );
        VerifyingKey::from_bytes(b[..ED_PK].try_into()?).context("bad Ed25519 key")?;
        Ok(Self { bytes: b.to_vec() })
    }

    pub fn from_b64(s: &str) -> Result<Self> {
        Self::from_bytes(&crate::unb64(s)?)
    }

    pub fn to_b64(&self) -> String {
        crate::b64(&self.bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `d_` and the first 96 bits of SHA-256 of the public key, in hex.
    pub fn id(&self) -> String {
        format!("d_{}", hex::encode(&Sha256::digest(&self.bytes)[..12]))
    }

    /// A short code people can compare to check they have the same key
    /// (safety number), as 6 groups of 5 digits.
    pub fn fingerprint(&self) -> String {
        let h = Sha256::digest(&self.bytes);
        (0..6)
            .map(|i| {
                let n = u32::from_be_bytes([0, h[i * 3], h[i * 3 + 1], h[i * 3 + 2]]) % 100_000;
                format!("{n:05}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn verify(&self, ctx: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
        ensure!(
            sig.len() == ED_SIG + DSA_SIG,
            "signature has the wrong size"
        );
        let ed = VerifyingKey::from_bytes(self.bytes[..ED_PK].try_into()?)?;
        ed.verify(&ed_message(ctx, msg), &sig[..ED_SIG].try_into()?)
            .context("Ed25519 signature does not verify")?;
        let enc = EncodedVerifyingKey::<MlDsa65>::try_from(&self.bytes[ED_PK..])
            .map_err(|_| anyhow::anyhow!("bad ML-DSA key"))?;
        let vk = DsaVerifying::decode(&enc);
        let s = DsaSignature::try_from(&sig[ED_SIG..])
            .map_err(|_| anyhow::anyhow!("bad ML-DSA signature"))?;
        ensure!(
            vk.verify_with_context(msg, ctx, &s),
            "ML-DSA signature does not verify"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let k = DeviceKey::generate();
        let again = DeviceKey::from_secret_bytes(&k.to_secret_bytes()).unwrap();
        assert_eq!(k.public(), again.public());
        let sig = k.sign(b"ctx", b"hello");
        k.public().verify(b"ctx", b"hello", &sig).unwrap();
        assert!(k.public().verify(b"other", b"hello", &sig).is_err());
        let pk = PublicDeviceKey::from_b64(&k.public().to_b64()).unwrap();
        assert_eq!(pk.fingerprint().len(), 35);
    }
}
