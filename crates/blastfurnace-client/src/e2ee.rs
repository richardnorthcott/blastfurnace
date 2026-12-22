// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End-to-end encrypted spaces on this device (feature `e2ee`, spec §17).
//!
//! Each encrypted space is one MLS group (RFC 9420, OpenMLS) of every
//! device of every member, with the X-Wing (ML-KEM-768 + X25519) cipher
//! suite. This module keeps the device's MLS state in the encrypted
//! library, publishes its key packages, seals the words of events before
//! they are sent and opens them as the log comes in, and keeps the group in
//! step with the space's members: a device that sees someone added or
//! removed (or a device added or revoked) commits the change, and the host
//! takes one commit per epoch, in its order.

use crate::{Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::LogEntry;
use blastfurnace_proto::e2ee::{self as pe, Content, Sealed};
use blastfurnace_proto::{b64, canonical, unb64, DeviceInfo, Event, Op, PublicDeviceKey, Signed};
use openmls::prelude::tls_codec::{self, Deserialize as _};
use openmls::prelude::{
    BasicCredential, Capabilities, Ciphersuite, Credential, CredentialType, CredentialWithKey,
    ExtensionType, GroupId, KeyPackage, KeyPackageIn, LeafNodeIndex, MlsGroup,
    MlsGroupCreateConfig, MlsGroupJoinConfig, MlsMessageBodyIn, MlsMessageIn,
    ProcessedMessageContent, ProtocolMessage, ProtocolVersion, StagedWelcome,
    MIXED_CIPHERTEXT_WIRE_FORMAT_POLICY,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_memory_storage::MemoryStorage;
use openmls_traits::OpenMlsProvider;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

const SUITE: Ciphersuite = Ciphersuite::MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519;
/// An X-Wing public key: ML-KEM-768 (1184 bytes) and X25519 (32). Every
/// HPKE key in a key package we add must be this long. libcrux-kem 0.0.9
/// (OpenMLS 0.9) panicked decoding a shorter one (RUSTSEC-2026-0331);
/// newer versions return an error, but such a package is never valid.
const XWING_PUBLIC_KEY_LEN: usize = 1184 + 32;
/// One-time key packages kept on the server.
const KEY_PACKAGES: usize = 20;
/// Top up when fewer than this are left.
const KEY_PACKAGES_LOW: i64 = 8;
/// A new last-resort key package after this long (its MLS lifetime is
/// about three months).
const LAST_RESORT_DAYS: i64 = 30;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mls_kv(k BLOB PRIMARY KEY, v BLOB NOT NULL);
-- This device's own sealed events, as written: MLS can't decrypt what
-- the sender sealed, so the words are kept here until the host's copy
-- comes back.
CREATE TABLE IF NOT EXISTS e2ee_sent(id TEXT PRIMARY KEY, space TEXT NOT NULL, op TEXT NOT NULL, at INTEGER NOT NULL);
";

/// OpenMLS's provider: libcrux crypto and an in-memory store that is
/// written through to the encrypted library after every change.
pub(crate) struct Provider {
    crypto: openmls_libcrux_crypto::CryptoProvider,
    storage: MemoryStorage,
}

impl OpenMlsProvider for Provider {
    type CryptoProvider = openmls_libcrux_crypto::CryptoProvider;
    type RandProvider = openmls_libcrux_crypto::CryptoProvider;
    type StorageProvider = MemoryStorage;
    fn storage(&self) -> &MemoryStorage {
        &self.storage
    }
    fn crypto(&self) -> &Self::CryptoProvider {
        &self.crypto
    }
    fn rand(&self) -> &Self::RandProvider {
        &self.crypto
    }
}

/// The device's MLS state.
pub(crate) struct Mls {
    p: Provider,
    /// What the library holds, to write only what changed.
    saved: HashMap<Vec<u8>, Vec<u8>>,
}

/// Our leaves' capabilities. Every list is given: OpenMLS 0.10 reads a
/// `None` as empty (0.9 filled in defaults, Basic for credentials), and a
/// leaf without Basic can't carry its own credential.
fn capabilities() -> Capabilities {
    Capabilities::new(
        None,
        Some(&[SUITE]),
        Some(&[ExtensionType::LastResort]),
        None,
        Some(&[CredentialType::Basic]),
    )
}

fn create_config() -> MlsGroupCreateConfig {
    MlsGroupCreateConfig::builder()
        .ciphersuite(SUITE)
        .use_ratchet_tree_extension(true)
        .capabilities(capabilities())
        .wire_format_policy(MIXED_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .max_past_epochs(2)
        .build()
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .use_ratchet_tree_extension(true)
        .wire_format_policy(MIXED_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .max_past_epochs(2)
        .build()
}

fn gid(space: &str) -> GroupId {
    GroupId::from_slice(space.as_bytes())
}

fn ser(m: &impl openmls::prelude::tls_codec::Serialize) -> Result<String> {
    Ok(b64(&m
        .tls_serialize_detached()
        .map_err(|e| anyhow!("MLS encoding: {e}"))?))
}

fn message_in(s: &str) -> Result<MlsMessageIn> {
    MlsMessageIn::tls_deserialize_exact(unb64(s)?).map_err(|e| anyhow!("bad MLS message: {e}"))
}

fn protocol(s: &str) -> Result<ProtocolMessage> {
    message_in(s)?
        .try_into_protocol_message()
        .map_err(|_| anyhow!("not an MLS protocol message"))
}

/// The length of a TLS-encoded HPKE public key (a variable-length vector).
fn hpke_key_len(k: &impl tls_codec::Serialize) -> Result<usize> {
    let raw = k
        .tls_serialize_detached()
        .map_err(|e| anyhow!("MLS encoding: {e}"))?;
    Ok(tls_codec::VLBytes::tls_deserialize_exact(raw)
        .map_err(|e| anyhow!("MLS encoding: {e}"))?
        .as_slice()
        .len())
}

/// OpenMLS (or a crypto crate under it) panicked; the call was undone.
#[derive(Debug)]
pub(crate) struct MlsPanic(pub(crate) String);

impl std::fmt::Display for MlsPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "e2ee: the MLS library failed ({})", self.0)
    }
}

impl std::error::Error for MlsPanic {}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

#[cfg(test)]
thread_local! {
    /// Tests turn the key length check off to reach the panic guard.
    pub(crate) static SKIP_KEY_LENGTH_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn identity(c: &Credential) -> Result<Vec<u8>> {
    Ok(BasicCredential::try_from(c.clone())
        .map_err(|_| anyhow!("not a basic credential"))?
        .identity()
        .to_vec())
}

impl Mls {
    fn load(c: &Client) -> Result<Self> {
        let saved: HashMap<Vec<u8>, Vec<u8>> = c.with_store(|s| {
            let mut st = s.conn().prepare("SELECT k, v FROM mls_kv")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        let storage = MemoryStorage::default();
        *storage
            .values
            .write()
            .map_err(|_| anyhow!("MLS store lock"))? = saved.clone();
        Ok(Self {
            p: Provider {
                crypto: openmls_libcrux_crypto::CryptoProvider::new()
                    .map_err(|e| anyhow!("MLS crypto: {e:?}"))?,
                storage,
            },
            saved,
        })
    }

    /// Writes what changed in the MLS store to the library.
    fn persist(&mut self, c: &Client) -> Result<()> {
        let now = self
            .p
            .storage
            .values
            .read()
            .map_err(|_| anyhow!("MLS store lock"))?
            .clone();
        let gone: Vec<&Vec<u8>> = self
            .saved
            .keys()
            .filter(|k| !now.contains_key(*k))
            .collect();
        let changed: Vec<(&Vec<u8>, &Vec<u8>)> = now
            .iter()
            .filter(|(k, v)| self.saved.get(*k) != Some(*v))
            .collect();
        if gone.is_empty() && changed.is_empty() {
            return Ok(());
        }
        c.with_store(|s| {
            let tx = s.conn().unchecked_transaction()?;
            for k in &gone {
                tx.execute("DELETE FROM mls_kv WHERE k = ?1", [k])?;
            }
            for (k, v) in &changed {
                tx.execute(
                    "INSERT INTO mls_kv(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
                    params![k, v],
                )?;
            }
            tx.commit()?;
            Ok(())
        })?;
        self.saved = now;
        Ok(())
    }

    fn group(&self, space: &str) -> Result<Option<MlsGroup>> {
        MlsGroup::load(self.p.storage(), &gid(space)).map_err(|e| anyhow!("MLS store: {e:?}"))
    }
}

/// A sealed event of a space this device can't read, and why.
/// What a log entry's sealed words turned out to be.
pub(crate) enum Opened {
    /// It isn't sealed.
    Plain,
    Words(Op),
    /// This device can't open it: the op with [`pe::UNREADABLE`] for words.
    Unreadable(Op),
    /// It opens, but says more than this version knows: the content.
    Newer(Value),
}

fn unreadable(outer: &Op) -> Op {
    outer.fill_texts(pe::UNREADABLE)
}

impl Client {
    /// Whether this library may hold MLS keys. A library the server keeps
    /// for a connector (Claude, ChatGPT) may not: it would make the server
    /// a reader of every encrypted space.
    pub fn e2ee_allowed(&self) -> bool {
        self.with_store(|s| s.meta_get("e2ee_off"))
            .ok()
            .flatten()
            .is_none()
    }

    /// Never hold MLS keys in this library (see [`Client::e2ee_allowed`]).
    pub fn disable_e2ee(&self) -> Result<()> {
        self.with_store(|s| s.meta_set("e2ee_off", "1"))
    }

    /// Runs `f` with the device's MLS state, then saves what changed.
    ///
    /// A panic inside `f` (in OpenMLS or the crypto under it) is caught
    /// and becomes an [`MlsPanic`] error: what `f` changed is dropped (the
    /// state is read again from the library next time), the lock isn't
    /// poisoned, and a security warning is recorded.
    fn with_mls<T>(&self, f: impl FnOnce(&mut Mls) -> Result<T>) -> Result<T> {
        self.mls_run(f, true)
    }

    /// Like [`Client::with_mls`], but nothing `f` does is kept: a trial.
    fn mls_trial<T>(&self, f: impl FnOnce(&mut Mls) -> Result<T>) -> Result<T> {
        self.mls_run(f, false)
    }

    fn mls_run<T>(&self, f: impl FnOnce(&mut Mls) -> Result<T>, keep: bool) -> Result<T> {
        let mut g = match self.mls.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                // Only a panic elsewhere while holding it; start afresh
                // from what the library holds.
                self.mls.clear_poison();
                let mut g = poisoned.into_inner();
                *g = None;
                g
            }
        };
        if g.is_none() {
            *g = Some(Mls::load(self)?);
        }
        let m = g.as_mut().expect("loaded");
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(m))) {
            Ok(out) => {
                if keep {
                    m.persist(self)?;
                } else {
                    *g = None;
                }
                out
            }
            Err(p) => {
                *g = None;
                drop(g);
                let what = panic_text(p.as_ref());
                self.warn(format!("the MLS library failed: {what}"));
                Err(MlsPanic(what).into())
            }
        }
    }

    /// This device's MLS signing key and credential, made on first use.
    /// The credential carries the device key's hybrid signature over the
    /// MLS key, so other devices can tie the leaf to this device.
    fn mls_identity(&self, m: &Mls) -> Result<(CredentialWithKey, SignatureKeyPair)> {
        let known = self.with_store(|s| s.meta_get("mls_sig_pub"))?;
        let sk =
            match known.map(|k| unb64(&k)).transpose()?.and_then(|pk| {
                SignatureKeyPair::read(m.p.storage(), &pk, SUITE.signature_algorithm())
            }) {
                Some(k) => k,
                None => {
                    let k = SignatureKeyPair::new(SUITE.signature_algorithm())
                        .map_err(|e| anyhow!("MLS key: {e:?}"))?;
                    k.store(m.p.storage())
                        .map_err(|e| anyhow!("MLS store: {e:?}"))?;
                    self.with_store(|s| s.meta_set("mls_sig_pub", &b64(k.public())))?;
                    k
                }
            };
        let id = pe::credential_identity(&self.device_key()?, sk.public());
        Ok((
            CredentialWithKey {
                credential: BasicCredential::new(id).into(),
                signature_key: sk.public().into(),
            },
            sk,
        ))
    }

    pub(crate) fn space_is_e2ee(&self, space: &str) -> Result<bool> {
        Ok(self.with_store(|s| s.space_e2ee(space))?.unwrap_or(false))
    }

    /// Makes the MLS group of a new encrypted space, with this device its
    /// only member (epoch 0).
    pub(crate) fn e2ee_create_group(&self, space: &str) -> Result<()> {
        ensure!(
            self.e2ee_allowed(),
            "e2ee: this library can't hold encryption keys (it belongs to a connector)"
        );
        self.with_mls(|m| {
            let (cred, sk) = self.mls_identity(m)?;
            MlsGroup::new_with_group_id(&m.p, &sk, &create_config(), gid(space), cred)
                .map_err(|e| anyhow!("MLS group: {e:?}"))?;
            Ok(())
        })
    }

    /// Forgets a group (the space's creation was refused, or we left).
    pub(crate) fn e2ee_forget(&self, space: &str) -> Result<()> {
        self.with_mls(|m| {
            if let Some(mut g) = m.group(space)? {
                g.delete(m.p.storage())
                    .map_err(|e| anyhow!("MLS store: {e:?}"))?;
            }
            Ok(())
        })
    }

    // MARK: key packages

    /// Keeps the server stocked with this device's key packages: one-time
    /// ones, and a last-resort one for when they run out. Asks the server
    /// at most every five minutes unless `force`.
    pub(crate) fn e2ee_upkeep(&self, sess: &Session, force: bool) -> Result<()> {
        if !self.e2ee_allowed() {
            return Ok(());
        }
        let now = blastfurnace_proto::now_ms();
        let last: i64 = self
            .with_store(|s| s.meta_get("e2ee_upkeep_at"))?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if !force && now - last < 300_000 {
            return Ok(());
        }
        let have = self.get(sess, "/v1/e2ee/key_packages", Duration::from_secs(20))?;
        let count = have["count"].as_i64().unwrap_or(0);
        let lr_at = have["last_resort_at"].as_i64().unwrap_or(0);
        let need_lr = lr_at == 0 || now - lr_at > LAST_RESORT_DAYS * 86_400_000;
        if count < KEY_PACKAGES_LOW || need_lr {
            let n = if count < KEY_PACKAGES_LOW {
                KEY_PACKAGES - count.max(0) as usize
            } else {
                0
            };
            let (packages, last_resort) = self.with_mls(|m| {
                let (cred, sk) = self.mls_identity(m)?;
                let make = |last: bool| -> Result<String> {
                    let mut b = KeyPackage::builder().leaf_node_capabilities(capabilities());
                    if last {
                        b = b.mark_as_last_resort();
                    }
                    let kp = b
                        .build(SUITE, &m.p, &sk, cred.clone())
                        .map_err(|e| anyhow!("MLS key package: {e:?}"))?;
                    ser(kp.key_package())
                };
                let packages = (0..n).map(|_| make(false)).collect::<Result<Vec<_>>>()?;
                let lr = if need_lr { Some(make(true)?) } else { None };
                Ok((packages, lr))
            })?;
            self.put(
                sess,
                "/v1/e2ee/key_packages",
                &json!({"packages": packages, "last_resort": last_resort}),
            )?;
        }
        self.with_store(|s| s.meta_set("e2ee_upkeep_at", &now.to_string()))
    }

    /// Checks a key package someone else's server handed over: it's well
    /// formed, of our cipher suite, and its leaf is tied to `device` by
    /// the device key from the directory.
    fn check_key_package(&self, m: &Mls, kp: &str, dev: &DeviceInfo) -> Result<KeyPackage> {
        let raw = unb64(kp)?;
        ensure!(raw.len() <= pe::MAX_KEY_PACKAGE, "key package too large");
        let kp = KeyPackageIn::tls_deserialize_exact(raw)
            .map_err(|e| anyhow!("bad key package: {e}"))?
            .validate(m.p.crypto(), ProtocolVersion::Mls10)
            .map_err(|e| anyhow!("key package doesn't verify: {e:?}"))?;
        ensure!(
            kp.ciphersuite() == SUITE,
            "key package of another cipher suite"
        );
        #[cfg(test)]
        let skip = SKIP_KEY_LENGTH_CHECK.with(|c| c.get());
        #[cfg(not(test))]
        let skip = false;
        if !skip {
            ensure!(
                kp.hpke_init_key().as_slice().len() == XWING_PUBLIC_KEY_LEN,
                "key package with a malformed init key"
            );
            ensure!(
                hpke_key_len(kp.leaf_node().encryption_key())? == XWING_PUBLIC_KEY_LEN,
                "key package with a malformed encryption key"
            );
        }
        let leaf = kp.leaf_node();
        let key = PublicDeviceKey::from_b64(&dev.public)?;
        let d = pe::verify_credential(
            &identity(leaf.credential())?,
            leaf.signature_key().as_slice(),
            &key,
        )?;
        ensure!(d == dev.id, "key package of another device");
        Ok(kp)
    }

    /// The device a group member's leaf belongs to, checked against the
    /// directory (refreshed once if the device is new to us).
    fn leaf_device(&self, sess: &Session, cred: &Credential, mls_key: &[u8]) -> Result<DeviceInfo> {
        let id = identity(cred)?;
        let d = pe::credential_device(&id)?;
        let mut dev = self.with_store(|s| s.device(&d))?;
        if dev.is_none() {
            let _ = self.refresh_directory(sess);
            dev = self.with_store(|s| s.device(&d))?;
        }
        let dev = dev.with_context(|| format!("unknown device {d}"))?;
        pe::verify_credential(&id, mls_key, &PublicDeviceKey::from_b64(&dev.public)?)?;
        Ok(dev)
    }

    /// Why nothing may be sealed to this leaf of the group of `space`, if
    /// anything: it must be a known device's own, not signed out, and a
    /// member's. A commit or welcome is merged whatever it brings (refusing
    /// would split the group), so this is what keeps words from a leaf that
    /// doesn't check out. Asks nobody: the directory is as last fetched.
    fn leaf_problem(&self, space: &str, cred: &Credential, mls_key: &[u8]) -> Option<String> {
        let check = || -> Result<()> {
            let id = identity(cred)?;
            let d = pe::credential_device(&id)?;
            let dev = self
                .with_store(|s| s.device(&d))?
                .with_context(|| format!("device {d} isn't in the directory"))?;
            ensure!(!dev.revoked, "device {d} was signed out");
            ensure!(
                self.with_store(|s| s.role(space, &dev.account))?.is_some(),
                "device {d} isn't a member's"
            );
            // Approved in its owner's device log (devices.log), when they
            // have one.
            if let Some(why) = crate::keys::out_of(self, space, &dev.account, &d) {
                anyhow::bail!("{why}");
            }
            let seen = {
                use sha2::Digest;
                let mut h = sha2::Sha256::new();
                for part in [&id[..], mls_key, dev.public.as_bytes()] {
                    h.update((part.len() as u64).to_be_bytes());
                    h.update(part);
                }
                <[u8; 32]>::from(h.finalize())
            };
            let lock = || self.good_leaves.lock().unwrap_or_else(|e| e.into_inner());
            if !lock().contains(&seen) {
                pe::verify_credential(&id, mls_key, &PublicDeviceKey::from_b64(&dev.public)?)
                    .with_context(|| format!("device {d}'s credential doesn't check out"))?;
                lock().insert(seen);
            }
            Ok(())
        };
        check().err().map(|e| e.to_string())
    }

    fn warn(&self, what: String) {
        let _ = self.security_warning(&what);
    }

    /// Runs `f` under the MLS guard (tests of the guard itself).
    #[cfg(test)]
    pub(crate) fn e2ee_with_mls_for_test<T>(&self, f: impl FnOnce() -> T) -> Result<T> {
        self.with_mls(|_| Ok(f()))
    }

    /// A key package of this device, validly signed and tied to it, whose
    /// X-Wing init key is 32 bytes: what a hostile device could publish.
    #[cfg(test)]
    pub(crate) fn e2ee_short_key_package(&self) -> Result<String> {
        use openmls_traits::signatures::Signer;
        use tls_codec::{Serialize as _, VLBytes};
        self.with_mls(|m| {
            let (cred, sk) = self.mls_identity(m)?;
            let good = KeyPackage::builder()
                .leaf_node_capabilities(capabilities())
                .mark_as_last_resort()
                .build(SUITE, &m.p, &sk, cred)
                .map_err(|e| anyhow!("{e:?}"))?
                .key_package()
                .tls_serialize_detached()?;
            let mut rest: &[u8] = &good[4..];
            VLBytes::tls_deserialize(&mut rest)?;
            let sig_len = VLBytes::new(vec![0u8; 64]).tls_serialize_detached()?.len();
            let mut tbs = good[..4].to_vec();
            tbs.extend(VLBytes::new(rand::random::<[u8; 32]>().to_vec()).tls_serialize_detached()?);
            tbs.extend_from_slice(&rest[..rest.len() - sig_len]);
            let mut content =
                VLBytes::new(b"MLS 1.0 KeyPackageTBS".to_vec()).tls_serialize_detached()?;
            content.extend(VLBytes::new(tbs.clone()).tls_serialize_detached()?);
            let sig = sk.sign(&content).map_err(|e| anyhow!("{e:?}"))?;
            tbs.extend(VLBytes::new(sig).tls_serialize_detached()?);
            Ok(b64(&tbs))
        })
    }

    // MARK: keeping the group in step with the space

    /// Commits whatever the group needs so it is exactly the devices of
    /// the space's members: removes devices of people who left and revoked
    /// devices, and adds devices that aren't in yet (claiming their key
    /// packages). Does nothing if this device isn't in the group or is
    /// behind the log. Returns whether a commit was taken.
    pub(crate) fn e2ee_reconcile(&self, sess: &Session, space: &str) -> Result<bool> {
        if !self.e2ee_allowed() || !self.space_is_e2ee(space)? {
            return Ok(false);
        }
        let Some(roster) = self.with_store(|s| s.mls_roster(space).map(Some))? else {
            return Ok(false);
        };
        let Some(group) = self.with_mls(|m| m.group(space))? else {
            return Ok(false);
        };
        if group.epoch().as_u64() != roster.epoch || !group.is_active() {
            return Ok(false);
        }
        // Who should be in: every device of every member that isn't revoked.
        let members: Vec<String> = self.with_store(|s| {
            let mut st = s
                .conn()
                .prepare("SELECT account FROM members WHERE space = ?1 ORDER BY account")?;
            let rows = st
                .query_map([space], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        let mut in_group: BTreeMap<String, LeafNodeIndex> = BTreeMap::new();
        // Leaves with a known device's name that aren't that device's own.
        let mut forged = vec![];
        for mb in group.members() {
            if let Ok(d) = identity(&mb.credential).and_then(|i| pe::credential_device(&i)) {
                let own = self
                    .leaf_device(sess, &mb.credential, &mb.signature_key)
                    .is_ok();
                if !own && d != sess.device {
                    forged.push(d.clone());
                }
                in_group.insert(d, mb.index);
            }
        }
        let me = sess.device.clone();
        let mut remove = vec![];
        let mut remove_idx = vec![];
        for (d, idx) in &in_group {
            if d == &me {
                continue;
            }
            let dev = self.with_store(|s| s.device(d))?;
            let keep = dev.is_some_and(|x| {
                !x.revoked
                    && members.contains(&x.account)
                    && crate::keys::out_of(self, space, &x.account, &x.id).is_none()
            });
            if !keep || forged.contains(d) {
                remove.push(d.clone());
                remove_idx.push(*idx);
            }
        }
        // Devices to add. Claiming key packages costs the owners one each,
        // so only when something changed or every five minutes.
        let known: Vec<String> = self
            .with_store(|s| {
                let mut v = vec![];
                for a in &members {
                    for d in s.devices_of(a)? {
                        if !d.revoked {
                            v.push(d);
                        }
                    }
                }
                Ok(v)
            })?
            .into_iter()
            // Only devices their owner's log approves (devices.log).
            .filter(|d| crate::keys::out_of(self, space, &d.account, &d.id).is_none())
            .map(|d| d.id)
            .collect();
        let missing: Vec<&String> = known
            .iter()
            .filter(|d| !in_group.contains_key(*d))
            .collect();
        let fingerprint = format!(
            "{}|{}|{}",
            members.join(","),
            known.join(","),
            in_group.len()
        );
        let key = format!("e2ee_claim:{space}");
        let (last_fp, last_at) = self
            .with_store(|s| s.meta_get(&key))?
            .and_then(|v| {
                let (a, b) = v.rsplit_once('@')?;
                Some((a.to_string(), b.parse::<i64>().ok()?))
            })
            .unwrap_or_default();
        let now = blastfurnace_proto::now_ms();
        let claim = !missing.is_empty() || last_fp != fingerprint || now - last_at > 300_000;
        let mut adds: Vec<(String, KeyPackage)> = vec![];
        if claim {
            let have: Vec<&String> = in_group.keys().collect();
            let r = self.post(
                sess,
                "/v1/e2ee/claim",
                &json!({"space": space, "accounts": members, "have": have}),
            );
            self.with_store(|s| s.meta_set(&key, &format!("{fingerprint}@{now}")))?;
            match r {
                Ok(v) => {
                    for p in v["packages"].as_array().cloned().unwrap_or_default() {
                        let Ok(dev) = serde_json::from_value::<DeviceInfo>(p["device"].clone())
                        else {
                            continue;
                        };
                        if in_group.contains_key(&dev.id)
                            || !members.contains(&dev.account)
                            || crate::keys::out_of(self, space, &dev.account, &dev.id).is_some()
                            || adds.iter().any(|a| a.0 == dev.id)
                        {
                            continue;
                        }
                        // The directory entry comes from the server too;
                        // the store checks the id is the key's.
                        if self.with_store(|s| s.upsert_device(&dev)).is_err() {
                            continue;
                        }
                        let kp = self.with_mls(|m| {
                            self.check_key_package(m, p["key_package"].as_str().unwrap_or(""), &dev)
                        });
                        match kp {
                            Ok(kp) => adds.push((dev.id.clone(), kp)),
                            Err(e) => self.warn(format!(
                                "a key package for device {} was refused: {e}",
                                dev.id
                            )),
                        }
                    }
                }
                Err(e) if e.to_string().starts_with("offline") => return Err(e),
                Err(_) => {}
            }
        }
        if adds.is_empty() && remove.is_empty() {
            return Ok(false);
        }
        match self.e2ee_commit(
            sess,
            space,
            adds.clone(),
            remove.clone(),
            remove_idx.clone(),
        ) {
            Err(e)
                if !adds.is_empty()
                    && (e.is::<MlsPanic>() || e.to_string().starts_with("MLS commit:")) =>
            {
                // Some key package makes OpenMLS fail: try each alone,
                // without keeping anything, and commit without those.
                let mut good = vec![];
                for (dev, kp) in adds {
                    let trial = self.mls_trial(|m| {
                        let (_, sk) = self.mls_identity(m)?;
                        let mut g = m.group(space)?.context("no group")?;
                        g.commit_builder()
                            .propose_adds([kp.clone()])
                            .load_psks(m.p.storage())
                            .map_err(|e| anyhow!("MLS commit: {e:?}"))?
                            .build(m.p.rand(), m.p.crypto(), &sk, |_| true)
                            .map_err(|e| anyhow!("MLS commit: {e:?}"))?
                            .stage_commit(&m.p)
                            .map_err(|e| anyhow!("MLS commit: {e:?}"))?;
                        Ok(())
                    });
                    match trial {
                        Ok(()) => good.push((dev, kp)),
                        Err(e) => {
                            self.warn(format!("a key package for device {dev} was refused: {e}"))
                        }
                    }
                }
                if good.is_empty() && remove.is_empty() {
                    return Ok(false);
                }
                self.e2ee_commit(sess, space, good, remove, remove_idx)
            }
            other => other,
        }
    }

    /// Makes, sends and (once the host takes it) merges one commit.
    fn e2ee_commit(
        &self,
        sess: &Session,
        space: &str,
        adds: Vec<(String, KeyPackage)>,
        remove: Vec<String>,
        remove_idx: Vec<LeafNodeIndex>,
    ) -> Result<bool> {
        let (epoch, commit, welcome) = self.with_mls(|m| {
            let (_, sk) = self.mls_identity(m)?;
            let mut g = m.group(space)?.context("no group")?;
            if g.pending_commit().is_some() {
                g.clear_pending_commit(m.p.storage())
                    .map_err(|e| anyhow!("MLS store: {e:?}"))?;
            }
            let epoch = g.epoch().as_u64();
            let bundle = g
                .commit_builder()
                .propose_adds(adds.iter().map(|a| a.1.clone()))
                .propose_removals(remove_idx.iter().copied())
                .load_psks(m.p.storage())
                .map_err(|e| anyhow!("MLS commit: {e:?}"))?
                .build(m.p.rand(), m.p.crypto(), &sk, |_| true)
                .map_err(|e| anyhow!("MLS commit: {e:?}"))?
                .stage_commit(&m.p)
                .map_err(|e| anyhow!("MLS commit: {e:?}"))?;
            let (commit, welcome, _) = bundle.into_messages();
            Ok((epoch, ser(&commit)?, welcome.as_ref().map(ser).transpose()?))
        })?;
        let op = Op::MlsCommit {
            epoch,
            commit,
            welcome,
            add: adds.iter().map(|a| a.0.clone()).collect(),
            remove,
        };
        let ev: Signed =
            Event::new(space, &sess.account, &sess.device, op).sign(&self.device_key()?);
        let pending_key = format!("e2ee_pending:{space}");
        self.with_store(|s| s.meta_set(&pending_key, &ev.id))?;
        let r = self.post(sess, "/v1/events", &json!({"events": [ev]}));
        let res = match r {
            Ok(v) => v["results"][0].clone(),
            // Maybe taken, maybe not: the log will say (see e2ee_on_commit).
            Err(e) if e.to_string().starts_with("offline") => return Err(e),
            Err(e) => json!({"error": e.to_string()}),
        };
        if res["seq"].is_i64() {
            self.with_mls(|m| {
                let mut g = m.group(space)?.context("no group")?;
                g.merge_pending_commit(&m.p)
                    .map_err(|e| anyhow!("MLS merge: {e:?}"))?;
                Ok(())
            })?;
            self.with_store(|s| {
                s.meta_delete(&pending_key)?;
                s.meta_set(&format!("e2ee_own:{}", ev.id), "1")
            })?;
            Ok(true)
        } else {
            self.with_mls(|m| {
                if let Some(mut g) = m.group(space)? {
                    g.clear_pending_commit(m.p.storage())
                        .map_err(|e| anyhow!("MLS store: {e:?}"))?;
                }
                Ok(())
            })?;
            self.with_store(|s| s.meta_delete(&pending_key))?;
            Ok(false)
        }
    }

    // MARK: the log

    /// An `mls_commit` from the log, after the engine took it: merge our
    /// own, process someone else's, or join from its welcome.
    ///
    /// `again`: it isn't new (the space's log is applied again, or its
    /// history fetched), so this device may have been through it already.
    pub(crate) fn e2ee_on_commit(&self, sess: &Session, e: &LogEntry, again: bool) -> Result<()> {
        let Op::MlsCommit {
            epoch,
            commit,
            welcome,
            add,
            remove,
        } = &e.event.event.op
        else {
            return Ok(());
        };
        if !self.e2ee_allowed() {
            return Ok(());
        }
        let space = e.event.event.space.clone();
        let own_key = format!("e2ee_own:{}", e.event.id);
        if self.with_store(|s| s.meta_get(&own_key))?.is_some() {
            return self.with_store(|s| s.meta_delete(&own_key));
        }
        let pending_key = format!("e2ee_pending:{space}");
        let pending = self.with_store(|s| s.meta_get(&pending_key))?;
        let group = self.with_mls(|m| m.group(&space))?;
        match group {
            Some(g) if pending.as_deref() == Some(e.event.id.as_str()) => {
                // Our commit, whose answer we never got.
                let _ = g;
                self.with_mls(|m| {
                    let mut g = m.group(&space)?.context("no group")?;
                    g.merge_pending_commit(&m.p)
                        .map_err(|e| anyhow!("MLS merge: {e:?}"))?;
                    Ok(())
                })?;
                self.with_store(|s| s.meta_delete(&pending_key))?;
            }
            Some(g) if again && g.epoch().as_u64() != *epoch => {}
            Some(g) if g.is_active() => {
                if g.epoch().as_u64() != *epoch {
                    bail!(
                        "e2ee: commit {} is for epoch {epoch}, this device's group is at {}",
                        e.event.id,
                        g.epoch().as_u64()
                    );
                }
                if pending.is_some() {
                    self.with_store(|s| s.meta_delete(&pending_key))?;
                }
                self.e2ee_process_commit(sess, &space, e, commit, add, remove)?;
            }
            Some(_) => {}
            None => {
                if let (Some(w), true) = (welcome, add.contains(&sess.device)) {
                    match self.e2ee_join(sess, &space, w, *epoch + 1) {
                        // Its key package is used up.
                        Err(err) if again && !err.to_string().starts_with("offline") => {}
                        r => r?,
                    }
                }
            }
        }
        Ok(())
    }

    fn e2ee_process_commit(
        &self,
        sess: &Session,
        space: &str,
        e: &LogEntry,
        commit: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        let msg = protocol(commit)?;
        // What the commit really does, read before it is merged.
        let (staged, removed_devices, author) = self.with_mls(|m| {
            let mut g = m.group(space)?.context("no group")?;
            if g.pending_commit().is_some() {
                g.clear_pending_commit(m.p.storage())
                    .map_err(|e| anyhow!("MLS store: {e:?}"))?;
            }
            let pm = g
                .process_message(&m.p, msg)
                .map_err(|e| anyhow!("MLS commit doesn't process: {e:?}"))?;
            let author = identity(pm.credential()).and_then(|i| pe::credential_device(&i));
            let ProcessedMessageContent::StagedCommitMessage(sc) = pm.into_content() else {
                bail!("e2ee: an mls_commit that isn't a commit");
            };
            let mut gone = BTreeSet::new();
            for r in sc.remove_proposals() {
                if let Some(mb) = g.member_at(r.remove_proposal().removed()) {
                    gone.insert(pe::credential_device(&identity(&mb.credential)?)?);
                }
            }
            Ok((sc, gone, author))
        })?;
        let mut added = BTreeSet::new();
        let mut problems = vec![];
        for a in staged.add_proposals() {
            let leaf = a.add_proposal().key_package().leaf_node();
            match self.leaf_device(sess, leaf.credential(), leaf.signature_key().as_slice()) {
                Ok(d) => {
                    let member = self.with_store(|s| Ok(s.role(space, &d.account)?.is_some()))?;
                    if !member {
                        problems.push(format!("it adds {} who isn't a member", d.id));
                    }
                    added.insert(d.id);
                }
                Err(err) => problems.push(format!("an added leaf doesn't check out: {err}")),
            }
        }
        if added != add.iter().cloned().collect::<BTreeSet<_>>()
            || removed_devices != remove.iter().cloned().collect::<BTreeSet<_>>()
        {
            problems.push("its add and remove lists don't match the MLS commit".into());
        }
        if author.as_deref().ok() != Some(e.event.event.device.as_str()) {
            problems.push("it was made by another device than the one that signed it".into());
        }
        if !problems.is_empty() {
            self.warn(format!(
                "encrypted group commit {} in {space}: {}",
                e.event.id,
                problems.join("; ")
            ));
        }
        let me_removed = staged.self_removed();
        self.with_mls(|m| {
            let mut g = m.group(space)?.context("no group")?;
            g.merge_staged_commit(&m.p, *staged)
                .map_err(|e| anyhow!("MLS merge: {e:?}"))?;
            if me_removed {
                g.delete(m.p.storage())
                    .map_err(|e| anyhow!("MLS store: {e:?}"))?;
            }
            Ok(())
        })
    }

    fn e2ee_join(&self, sess: &Session, space: &str, welcome: &str, epoch: u64) -> Result<()> {
        let w = match message_in(welcome)?.extract() {
            MlsMessageBodyIn::Welcome(w) => w,
            _ => bail!("e2ee: the welcome isn't one"),
        };
        let staged = self.with_mls(|m| {
            let jb = StagedWelcome::build_from_welcome(&m.p, &join_config(), w)
                .map_err(|e| anyhow!("MLS welcome: {e:?}"))?;
            // Old leaves may have outlived their key package's lifetime;
            // the hybrid-signed credentials are what we trust.
            jb.skip_lifetime_validation()
                .build()
                .map_err(|e| anyhow!("MLS welcome: {e:?}"))
        })?;
        let mut problems = vec![];
        for mb in staged.members() {
            if let Err(err) = self.leaf_device(sess, &mb.credential, &mb.signature_key) {
                problems.push(err.to_string());
            }
        }
        if !problems.is_empty() {
            self.warn(format!(
                "the encrypted group of {space} has members that don't check out: {}",
                problems.join("; ")
            ));
        }
        self.with_mls(|m| {
            let g = staged
                .into_group(&m.p)
                .map_err(|e| anyhow!("MLS join: {e:?}"))?;
            ensure!(
                g.epoch().as_u64() == epoch,
                "e2ee: the welcome is for another epoch"
            );
            Ok(())
        })
    }

    /// The words of a sealed event from the log: this device's own (kept
    /// when it was sent), as it opened them before, or decrypted. Anything
    /// that doesn't open, or doesn't match its event, gives
    /// [`pe::UNREADABLE`].
    pub(crate) fn e2ee_open(&self, e: &LogEntry) -> Result<Opened> {
        let s = &e.event;
        let Some(sealed) = &s.event.e2ee else {
            return Ok(Opened::Plain);
        };
        let own: Option<String> = self.with_store(|st| {
            Ok(st
                .conn()
                .query_row("SELECT op FROM e2ee_sent WHERE id = ?1", [&s.id], |r| {
                    r.get(0)
                })
                .optional()?)
        })?;
        let held = match own {
            Some(j) => Some(serde_json::from_str(&j)?),
            None => self.with_store(|st| st.opened(&s.id))?,
        };
        if let Some(op) = held {
            if op.seal_view() == s.event.op {
                return Ok(Opened::Words(op));
            }
        }
        if !self.e2ee_allowed() {
            return Ok(Opened::Unreadable(unreadable(&s.event.op)));
        }
        let content = self.e2ee_decrypt(
            &s.event.space,
            &s.event.device,
            sealed,
            &serde_json::to_value(&s.event.op)?,
        );
        Ok(match content {
            Ok(Some(c)) => self.e2ee_content(e, c),
            Ok(None) => Opened::Unreadable(unreadable(&s.event.op)),
            Err(err) => {
                self.warn(format!("sealed event {}: {err}", s.id));
                Opened::Unreadable(unreadable(&s.event.op))
            }
        })
    }

    /// What a sealed event of a kind this version knows says, from its
    /// decrypted content.
    pub(crate) fn e2ee_content(&self, e: &LogEntry, content: Value) -> Opened {
        let s = &e.event;
        let whole = |op: &Op| {
            serde_json::to_value(op)
                .is_ok_and(|v| canonical::to_vec(&v) == canonical::to_vec(&content["op"]))
        };
        let read = serde_json::from_value::<Content>(content.clone());
        let all = read.as_ref().is_ok_and(|c| whole(&c.op));
        match read {
            Ok(c) if all && c.op.seal_view() == s.event.op => Opened::Words(c.op),
            // The same op, with something in it this version doesn't know.
            _ if !all && content["op"]["kind"] == s.event.op.name() => Opened::Newer(content),
            _ => {
                self.warn(format!(
                    "sealed event {} carries words of another event",
                    s.id
                ));
                Opened::Unreadable(unreadable(&s.event.op))
            }
        }
    }

    /// The content of a sealed event this version can't read, while its key
    /// is here: none when it isn't sealed or doesn't open.
    pub(crate) fn e2ee_open_raw(&self, raw: &Value) -> Option<Value> {
        let ev = &raw["event"]["event"];
        let sealed: Sealed = serde_json::from_value(ev["e2ee"].clone()).ok()?;
        if !self.e2ee_allowed() {
            return None;
        }
        self.e2ee_decrypt(
            ev["space"].as_str()?,
            ev["device"].as_str()?,
            &sealed,
            &ev["op"],
        )
        .ok()
        .flatten()
    }

    /// Decrypts sealed content, made by `device` for an event whose op is
    /// `outer`. None when this device has no key for it.
    fn e2ee_decrypt(
        &self,
        space: &str,
        device: &str,
        sealed: &Sealed,
        outer: &Value,
    ) -> Result<Option<Value>> {
        self.with_mls(|m| -> Result<Option<Value>> {
            let Some(mut g) = m.group(space)? else {
                return Ok(None);
            };
            if !g.is_active() || g.epoch().as_u64() != sealed.epoch {
                return Ok(None);
            }
            let Ok(msg) = protocol(&sealed.ct) else {
                return Ok(None);
            };
            let pm = match g.process_message(&m.p, msg) {
                Ok(pm) => pm,
                Err(_) => return Ok(None),
            };
            let from = identity(pm.credential()).and_then(|i| pe::credential_device(&i));
            ensure!(
                from.as_deref().ok() == Some(device),
                "sealed by another device than the one that signed the event"
            );
            ensure!(
                pm.aad() == pe::aad_raw(space, outer).as_slice(),
                "sealed for another event"
            );
            let ProcessedMessageContent::ApplicationMessage(am) = pm.into_content() else {
                bail!("not an application message");
            };
            Ok(Some(serde_json::from_slice(&am.into_bytes())?))
        })
    }

    /// Seals a plaintext event signed here for sending: its words go into
    /// an MLS message in the group's current epoch, and the outer event,
    /// with its words taken out, is signed again. Records the words so the
    /// host's copy can be shown when it comes back.
    pub(crate) fn e2ee_seal(&self, plain: &Signed) -> Result<Signed> {
        let ev = &plain.event;
        let space = &ev.space;
        let outer = ev.op.seal_view();
        let content = serde_json::to_vec(&Content {
            op: ev.op.clone(),
            attachment_keys: BTreeMap::new(),
        })?;
        let sealed = self.with_mls(|m| {
            let (_, sk) = self.mls_identity(m)?;
            let mut g = m
                .group(space)?
                .context("e2ee_wait: this device hasn't joined the space's encrypted group yet")?;
            // The group as it is, not as the host says it is: the message
            // is sealed to these very leaves.
            for mb in g.members() {
                if let Some(why) = self.leaf_problem(space, &mb.credential, &mb.signature_key) {
                    bail!("e2ee_wait: held until it's out of the encrypted group: {why}");
                }
            }
            ensure!(
                g.is_active(),
                "e2ee: this device was removed from the encrypted group"
            );
            g.set_aad(pe::aad(space, &outer));
            let msg = g
                .create_message(&m.p, &sk, &content)
                .map_err(|e| anyhow!("MLS seal: {e:?}"))?;
            Ok(Sealed {
                epoch: g.epoch().as_u64(),
                ct: ser(&msg)?,
            })
        })?;
        let mut out = Event {
            op: outer,
            e2ee: Some(sealed),
            ..ev.clone()
        };
        out.ts = ev.ts;
        let signed = out.sign(&self.device_key()?);
        self.with_store(|s| {
            s.conn().execute(
                "INSERT OR REPLACE INTO e2ee_sent(id, space, op, at) VALUES (?1, ?2, ?3, ?4)",
                params![
                    signed.id,
                    space,
                    serde_json::to_string(&ev.op)?,
                    blastfurnace_proto::now_ms()
                ],
            )?;
            Ok(())
        })?;
        Ok(signed)
    }

    /// Housekeeping after a sync: key packages, and the group of every
    /// encrypted space this device is in. Returns whether a commit was made.
    pub(crate) fn e2ee_after_sync(&self, sess: &Session) -> Result<bool> {
        if !self.e2ee_allowed() {
            return Ok(false);
        }
        if let Err(e) = self.e2ee_upkeep(sess, false) {
            if e.to_string().starts_with("offline") {
                return Err(e);
            }
        }
        let spaces: Vec<String> = self.with_store(|s| {
            let mut st = s.conn().prepare(
                "SELECT s.id FROM spaces s JOIN members m ON m.space = s.id AND m.account = ?1
                 WHERE s.e2ee = 1",
            )?;
            let rows = st
                .query_map([&sess.account], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })?;
        let mut any = false;
        for sp in spaces {
            // Who is in it changed in a way this version can't read: its
            // group is for others to keep until this device is updated.
            if self.with_store(|s| s.kept_members(&sp))? {
                continue;
            }
            match self.e2ee_reconcile(sess, &sp) {
                Ok(c) => any |= c,
                Err(e) if e.to_string().starts_with("offline") => return Err(e),
                Err(e) => self.warn(format!("encrypted group of {sp}: {e}")),
            }
        }
        // Own words that came back are in the replica now.
        self.with_store(|s| {
            s.conn().execute(
                "DELETE FROM e2ee_sent WHERE id IN (SELECT id FROM events)",
                [],
            )?;
            Ok(())
        })?;
        Ok(any)
    }

    /// `e2ee_status {space}`: what the log and this device know of a
    /// space's encryption.
    pub(crate) fn e2ee_status(&self, space: &str) -> Result<Value> {
        let sess = self.require_session()?;
        let e2ee = self
            .with_store(|s| s.space_e2ee(space))?
            .ok_or_else(|| anyhow!("not found: no such space on this device"))?;
        if !e2ee {
            return Ok(json!({"space": space, "e2ee": false}));
        }
        let roster = self.with_store(|s| s.mls_roster(space))?;
        let group = self.with_mls(|m| m.group(space))?;
        let in_group: BTreeSet<String> = roster.devices.iter().map(|d| d.0.clone()).collect();
        let people = self.with_store(|s| {
            let mut out = vec![];
            for m in s.members(&sess.account, space)? {
                let devs = s.devices_of(&m.person.id)?;
                let devices: Vec<Value> = devs
                    .iter()
                    .filter(|d| !d.revoked)
                    .map(|d| json!({"device": d.id, "name": d.name, "in_group": in_group.contains(&d.id)}))
                    .collect();
                let reads = devs.iter().any(|d| in_group.contains(&d.id));
                out.push(json!({
                    "account": m.person.id, "handle": m.person.handle, "name": m.person.name,
                    "agent": m.person.agent, "role": m.role, "can_read": reads, "devices": devices,
                }));
            }
            Ok(out)
        })?;
        // Messages wait while the group has a leaf that doesn't check out.
        let held: Vec<String> = group
            .iter()
            .flat_map(|g| g.members())
            .filter_map(|mb| self.leaf_problem(space, &mb.credential, &mb.signature_key))
            .collect();
        let agents: Vec<Value> = people
            .iter()
            .filter(|p| p["agent"].as_bool() == Some(true) && p["can_read"].as_bool() == Some(true))
            .map(|p| json!({"account": p["account"], "handle": p["handle"]}))
            .collect();
        let waiting: Vec<Value> = people
            .iter()
            .filter(|p| p["can_read"].as_bool() != Some(true))
            .map(|p| json!({"account": p["account"], "handle": p["handle"]}))
            .collect();
        Ok(json!({
            "space": space,
            "e2ee": true,
            // A preview in 1.0: OpenMLS 0.10 is a release candidate.
            "preview": true,
            "protocol": "MLS 1.0 (RFC 9420)",
            "ciphersuite": pe::CIPHERSUITE_NAME,
            "ciphersuite_id": pe::CIPHERSUITE,
            "post_quantum": "hybrid: X-Wing (ML-KEM-768 + X25519) protects the words; events are signed Ed25519 + ML-DSA-65",
            "epoch": roster.epoch,
            "joined": group.as_ref().is_some_and(|g| g.is_active()),
            "device_epoch": group.as_ref().map(|g| g.epoch().as_u64()),
            "devices": roster.devices.len(),
            "pending_removals": roster.leftovers,
            "held": held,
            "high_security": crate::keys::high_security(self, space),
            "agents_reading": agents,
            "waiting": waiting,
            "members": people,
        }))
    }
}
