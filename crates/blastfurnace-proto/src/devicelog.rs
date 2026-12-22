// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An account's device log (feature `devices.log`): the account's own
//! signed list of the devices it trusts. Only its trusted devices can
//! extend it; the server keeps it but can't write to it, so a device the
//! server adds to the directory on its own is *unapproved*.
//!
//! Each entry names the one before it by its [`head`], and is signed
//! (context [`LOG_CTX`]) by a key trusted at that point:
//!
//! - `root` starts the log, signed by the device it names;
//! - `add` and `revoke` are signed by a device (or recovery key) trusted in
//!   the current generation;
//! - `recover` starts a new generation, signed by the device it names, and
//!   drops trust in every earlier key; everyone sees "keys changed".
//!
//! A recovery key signs only `add` and `revoke`. A revoked key never comes
//! back. [`State::apply`] checks one entry against the log so far; the
//! server, the engine and every client use it, so they agree.

use crate::{b64, canonical, unb64, PublicDeviceKey};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::collections::BTreeMap;

/// Signature context of a log entry.
pub const LOG_CTX: &[u8] = b"blastfurnace-device-log-v1";
const HEAD_LABEL: &str = "blastfurnace-device-log-head-v1";
const RECOVERY_LABEL: &str = "blastfurnace-recovery-key-v1";
/// Characters in a recovery code (160 bits of [`crate::pairing::CODE_ALPHABET`]).
pub const RECOVERY_CODE_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Root,
    Add,
    Revoke,
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Device,
    Recovery,
}

/// How the signer knew the device was the account's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The account's first device.
    First,
    /// Paired with a trusted device (numbers compared).
    Paired,
    /// Already signed in when the log began; the person said it was theirs.
    Existing,
    /// Added with the recovery code.
    RecoveryCode,
    /// Nothing: a recovery without a code, or a revocation.
    None,
}

/// One entry of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub v: u32,
    pub account: String,
    pub n: u64,
    pub gen: u64,
    /// The head of entry `n - 1`; empty at `n = 0`.
    pub prev: String,
    pub kind: Kind,
    #[serde(default)]
    pub role: Role,
    /// The device (or recovery key) the entry is about: `d_…`.
    pub device: String,
    /// SHA-256 of its whole public key, base64url (the id holds 96 bits).
    pub key: String,
    /// The whole public key, for recovery keys only (they aren't in the
    /// directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<String>,
    /// The signing device or recovery key.
    pub by: String,
    pub basis: Basis,
    /// When, in ms; a claim.
    pub ts: i64,
}

/// An entry with its signature, as it travels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub entry: Entry,
    pub sig: String,
}

/// SHA-256 of a public key, base64url.
pub fn key_hash(k: &PublicDeviceKey) -> String {
    b64(&Sha256::digest(k.as_bytes()))
}

impl Entry {
    pub fn bytes(&self) -> Result<Vec<u8>> {
        Ok(canonical::to_vec(&serde_json::to_value(self)?))
    }

    /// The entry's head: what the next one names, and what people compare.
    /// The signature stays out (ML-DSA may be randomised).
    pub fn head(&self) -> Result<String> {
        let mut h = Sha256::new();
        h.update(HEAD_LABEL.as_bytes());
        h.update([0]);
        h.update(self.bytes()?);
        Ok(b64(&h.finalize()))
    }

    pub fn sign(self, key: &crate::DeviceKey) -> Result<Signed> {
        let sig = b64(&key.sign(LOG_CTX, &self.bytes()?));
        Ok(Signed { entry: self, sig })
    }
}

/// A key as the log knows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trusted {
    pub key: String,
    pub role: Role,
    pub gen: u64,
    pub revoked: bool,
}

/// The log so far: what [`State::apply`] checks the next entry against.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub account: String,
    /// Entries applied.
    pub len: u64,
    pub gen: u64,
    /// Head of the last entry; empty before `root`.
    pub head: String,
    /// Every device and recovery key the log has named, by id.
    pub keys: BTreeMap<String, Trusted>,
    /// Recovery keys' public halves, by id (they aren't in the directory).
    #[serde(default)]
    pub recovery: BTreeMap<String, String>,
}

impl State {
    pub fn new(account: &str) -> Self {
        State {
            account: account.into(),
            ..Default::default()
        }
    }

    /// Whether `device` is trusted now (in the current generation, not
    /// revoked, a device and not a recovery key).
    pub fn trusts(&self, device: &str) -> bool {
        self.keys
            .get(device)
            .is_some_and(|t| !t.revoked && t.gen == self.gen && t.role == Role::Device)
    }

    /// Whether `device` was ever revoked here.
    pub fn revoked(&self, device: &str) -> bool {
        self.keys.get(device).is_some_and(|t| t.revoked)
    }

    /// Checks the next entry. `signer` is the public key of `entry.by`:
    /// from the directory for a device, or from the log for a recovery key
    /// (then it may be left out). `subject` is the key of `entry.device`
    /// when it is a device. Applies it when it is good.
    pub fn apply(
        &mut self,
        s: &Signed,
        signer: Option<&PublicDeviceKey>,
        subject: Option<&PublicDeviceKey>,
    ) -> Result<String> {
        let e = &s.entry;
        ensure!(e.v == 1, "invalid: device log entry version {}", e.v);
        ensure!(
            e.account == self.account,
            "invalid: entry for another account"
        );
        ensure!(
            e.n == self.len,
            "conflict: log_moved: entry {} where {} is next",
            e.n,
            self.len
        );
        ensure!(
            e.prev == self.head,
            "conflict: log_moved: the entry follows another head"
        );
        ensure!(
            e.device.starts_with("d_") && e.device.len() <= 64,
            "invalid: device"
        );
        ensure!(e.by.starts_with("d_") && e.by.len() <= 64, "invalid: by");
        // The signer's key: given, or a recovery key's from the log.
        let recovery_signer = self
            .keys
            .get(&e.by)
            .filter(|t| t.role == Role::Recovery)
            .and_then(|_| self.recovery_public(&e.by));
        let signer_key = match (signer, &recovery_signer) {
            (Some(k), _) => k.clone(),
            (None, Some(k)) => k.clone(),
            (None, None) => bail!("invalid: the signer's key isn't known"),
        };
        ensure!(
            signer_key.id() == e.by,
            "invalid: the signer's key isn't {}",
            e.by
        );
        signer_key
            .verify(LOG_CTX, &e.bytes()?, &unb64(&s.sig)?)
            .context("forbidden: the entry's signature doesn't verify")?;
        // The subject's key is the one named.
        match e.role {
            Role::Device => {
                let k = subject.context("invalid: the device's key isn't known")?;
                ensure!(
                    k.id() == e.device && key_hash(k) == e.key,
                    "invalid: the entry names another key"
                );
                ensure!(
                    e.public.is_none(),
                    "invalid: only recovery keys carry their key"
                );
            }
            Role::Recovery => {
                let p = e
                    .public
                    .as_deref()
                    .context("invalid: a recovery key carries its key")?;
                let k = PublicDeviceKey::from_b64(p)?;
                ensure!(
                    k.id() == e.device && key_hash(&k) == e.key,
                    "invalid: the entry names another key"
                );
                ensure!(
                    matches!(e.kind, Kind::Add | Kind::Revoke),
                    "invalid: a recovery key is only added or revoked"
                );
            }
        }
        let signer_trusted = self
            .keys
            .get(&e.by)
            .is_some_and(|t| !t.revoked && t.gen == self.gen);
        match e.kind {
            Kind::Root => {
                ensure!(e.n == 0 && e.gen == 0, "invalid: root starts the log");
                ensure!(
                    e.by == e.device,
                    "invalid: root is signed by the device it names"
                );
                ensure!(
                    e.role == Role::Device,
                    "invalid: a log starts with a device"
                );
            }
            Kind::Recover => {
                ensure!(e.n > 0, "invalid: recover follows a root");
                ensure!(
                    e.gen == self.gen + 1,
                    "invalid: recover starts the next generation"
                );
                ensure!(
                    e.by == e.device,
                    "invalid: recover is signed by the device it names"
                );
                ensure!(
                    !self.revoked(&e.device),
                    "forbidden: a revoked key never comes back"
                );
            }
            Kind::Add => {
                ensure!(
                    e.n > 0 && e.gen == self.gen,
                    "invalid: add is in the current generation"
                );
                ensure!(
                    signer_trusted,
                    "forbidden: {} isn't trusted in this log",
                    e.by
                );
                ensure!(
                    !self.revoked(&e.device),
                    "forbidden: a revoked key never comes back"
                );
                ensure!(
                    !self.keys.get(&e.device).is_some_and(|t| t.gen == self.gen),
                    "invalid: {} is already in the log",
                    e.device
                );
            }
            Kind::Revoke => {
                ensure!(
                    e.n > 0 && e.gen == self.gen,
                    "invalid: revoke is in the current generation"
                );
                ensure!(
                    signer_trusted,
                    "forbidden: {} isn't trusted in this log",
                    e.by
                );
                ensure!(
                    self.keys.get(&e.device).is_some_and(|t| !t.revoked),
                    "invalid: {} isn't in the log",
                    e.device
                );
                ensure!(
                    e.basis == Basis::None,
                    "invalid: a revocation's basis is none"
                );
            }
        }
        let head = e.head()?;
        match e.kind {
            Kind::Revoke => {
                if let Some(t) = self.keys.get_mut(&e.device) {
                    t.revoked = true;
                }
            }
            _ => {
                self.keys.insert(
                    e.device.clone(),
                    Trusted {
                        key: e.key.clone(),
                        role: e.role,
                        gen: e.gen,
                        revoked: false,
                    },
                );
            }
        }
        if e.kind == Kind::Recover {
            self.gen = e.gen;
        }
        self.len += 1;
        self.head = head.clone();
        // Remember recovery keys' public halves (they aren't in the directory).
        if e.role == Role::Recovery && e.kind == Kind::Add {
            if let Some(p) = &e.public {
                self.recovery.insert(e.device.clone(), p.clone());
            }
        }
        Ok(head)
    }

    fn recovery_public(&self, id: &str) -> Option<PublicDeviceKey> {
        self.recovery
            .get(id)
            .and_then(|p| PublicDeviceKey::from_b64(p).ok())
    }
}

/// The recovery key a code stands for: SHA-512 of the label and the code
/// gives the 64 bytes of a device key.
pub fn recovery_key(code: &str) -> Result<crate::DeviceKey> {
    let c = crate::pairing::clean_code(code);
    ensure!(
        c.len() == RECOVERY_CODE_LEN
            && c.bytes()
                .all(|b| crate::pairing::CODE_ALPHABET.contains(&b)),
        "invalid: a recovery code is {RECOVERY_CODE_LEN} letters and digits"
    );
    let mut h = Sha512::new();
    h.update(RECOVERY_LABEL.as_bytes());
    h.update([0]);
    h.update(c.as_bytes());
    crate::DeviceKey::from_secret_bytes(&h.finalize())
}

/// A new recovery code, shown in groups of four.
pub fn new_recovery_code() -> String {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    let c: String = (0..RECOVERY_CODE_LEN)
        .map(|_| crate::pairing::CODE_ALPHABET[rng.gen_range(0..32)] as char)
        .collect();
    c.as_bytes()
        .chunks(4)
        .map(|g| String::from_utf8_lossy(g).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// Checks a whole log from the start; answers the state it leads to.
/// `key_of` gives a device's public key from the directory.
pub fn replay(
    account: &str,
    log: &[Signed],
    key_of: &dyn Fn(&str) -> Option<PublicDeviceKey>,
) -> Result<State> {
    let mut st = State::new(account);
    for s in log {
        let signer = key_of(&s.entry.by);
        let subject = match s.entry.role {
            Role::Device => key_of(&s.entry.device),
            Role::Recovery => None,
        };
        st.apply(s, signer.as_ref(), subject.as_ref())?;
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceKey;

    fn entry(st: &State, kind: Kind, device: &PublicDeviceKey, by: &str, basis: Basis) -> Entry {
        Entry {
            v: 1,
            account: st.account.clone(),
            n: st.len,
            gen: if kind == Kind::Recover {
                st.gen + 1
            } else {
                st.gen
            },
            prev: st.head.clone(),
            kind,
            role: Role::Device,
            device: device.id(),
            key: key_hash(device),
            public: None,
            by: by.into(),
            basis,
            ts: 1,
        }
    }

    #[test]
    fn a_log_grows_only_by_trusted_keys() {
        let (a, b, c, evil) = (
            DeviceKey::generate(),
            DeviceKey::generate(),
            DeviceKey::generate(),
            DeviceKey::generate(),
        );
        let (pa, pb, pc, pe) = (a.public(), b.public(), c.public(), evil.public());
        let mut st = State::new("a_1");
        // Root by itself.
        let r = entry(&st, Kind::Root, &pa, &pa.id(), Basis::First)
            .sign(&a)
            .unwrap();
        st.apply(&r, Some(&pa), Some(&pa)).unwrap();
        assert!(st.trusts(&pa.id()));
        // b added by a.
        let add = entry(&st, Kind::Add, &pb, &pa.id(), Basis::Paired)
            .sign(&a)
            .unwrap();
        // A copy with a changed field doesn't verify.
        let mut bad = add.clone();
        bad.entry.basis = Basis::Existing;
        assert!(st.clone().apply(&bad, Some(&pa), Some(&pb)).is_err());
        st.apply(&add, Some(&pa), Some(&pb)).unwrap();
        // An untrusted key can't add.
        let e = entry(&st, Kind::Add, &pc, &pe.id(), Basis::Paired)
            .sign(&evil)
            .unwrap();
        assert!(st
            .clone()
            .apply(&e, Some(&pe), Some(&pc))
            .unwrap_err()
            .to_string()
            .contains("isn't trusted"));
        // Out of order: refused as moved.
        let mut late = entry(&st, Kind::Add, &pc, &pa.id(), Basis::Paired);
        late.n += 1;
        let late = late.sign(&a).unwrap();
        assert!(st
            .clone()
            .apply(&late, Some(&pa), Some(&pc))
            .unwrap_err()
            .to_string()
            .contains("log_moved"));
        // Revoke b; it never comes back.
        let rv = entry(&st, Kind::Revoke, &pb, &pa.id(), Basis::None)
            .sign(&a)
            .unwrap();
        st.apply(&rv, Some(&pa), Some(&pb)).unwrap();
        assert!(!st.trusts(&pb.id()));
        let back = entry(&st, Kind::Add, &pb, &pa.id(), Basis::Paired)
            .sign(&a)
            .unwrap();
        assert!(st.clone().apply(&back, Some(&pa), Some(&pb)).is_err());
        // A revoked device can't sign.
        let by_b = entry(&st, Kind::Add, &pc, &pb.id(), Basis::Paired)
            .sign(&b)
            .unwrap();
        assert!(st.clone().apply(&by_b, Some(&pb), Some(&pc)).is_err());
        // Recover: a new generation, a drops out.
        let rec = entry(&st, Kind::Recover, &pc, &pc.id(), Basis::None)
            .sign(&c)
            .unwrap();
        st.apply(&rec, Some(&pc), Some(&pc)).unwrap();
        assert_eq!(st.gen, 1);
        assert!(st.trusts(&pc.id()) && !st.trusts(&pa.id()));
        // Replaying gives the same state.
        let keys = [pa.clone(), pb.clone(), pc.clone()];
        let all = replay("a_1", &[r, add, rv, rec], &|id| {
            keys.iter().find(|k| k.id() == id).cloned()
        })
        .unwrap();
        assert_eq!(all, st);
    }

    #[test]
    fn a_recovery_code_adds_a_device() {
        let a = DeviceKey::generate();
        let pa = a.public();
        let code = new_recovery_code();
        assert_eq!(code.len(), RECOVERY_CODE_LEN + 7);
        let rk = recovery_key(&code).unwrap();
        assert_eq!(
            rk.public(),
            recovery_key(&code.to_lowercase()).unwrap().public()
        );
        assert!(recovery_key("ABC").is_err());
        let prk = rk.public();
        let mut st = State::new("a_1");
        st.apply(
            &entry(&st, Kind::Root, &pa, &pa.id(), Basis::First)
                .sign(&a)
                .unwrap(),
            Some(&pa),
            Some(&pa),
        )
        .unwrap();
        let mut add_rk = entry(&st, Kind::Add, &prk, &pa.id(), Basis::First);
        add_rk.role = Role::Recovery;
        add_rk.public = Some(prk.to_b64());
        st.apply(&add_rk.sign(&a).unwrap(), Some(&pa), None)
            .unwrap();
        assert!(!st.trusts(&prk.id()), "a recovery key isn't a device");
        // Every device lost: the code adds a new one, the log goes on.
        let n = DeviceKey::generate();
        let pn = n.public();
        let add = entry(&st, Kind::Add, &pn, &prk.id(), Basis::RecoveryCode)
            .sign(&rk)
            .unwrap();
        st.apply(&add, None, Some(&pn)).unwrap();
        assert!(st.trusts(&pn.id()));
        assert_eq!(st.gen, 0);
        // A recovery key can't root or recover.
        let mut rec = entry(&st, Kind::Recover, &prk, &prk.id(), Basis::None);
        rec.role = Role::Recovery;
        rec.public = Some(prk.to_b64());
        assert!(st
            .clone()
            .apply(&rec.sign(&rk).unwrap(), None, None)
            .is_err());
    }
}
