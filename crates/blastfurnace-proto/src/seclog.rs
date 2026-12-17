// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Encrypted, self-wiping logs: the Pancake Log Envelope (PLE1), the same
//! format Butter, Syrup and FrontierStack use, so a FrontierStack escrow
//! holder can open Blastfurnace's logs too (spec: Butter's docs/LOG-ESCROW.md).
//!
//! - Each segment file has its own random AES-256-GCM key (SK). SK is only
//!   stored wrapped: with HPKE X-Wing (ML-KEM-768 + X25519) to each escrow
//!   holder (FrontierStack) and to this device's local log key, whose private
//!   half the app keeps behind the user's unlock. Writers need no secret.
//! - Records are authenticated in order; a segment ends with a close record
//!   (record count, hash chain, hybrid Ed25519 + ML-DSA-65 signature).
//! - Wiping is crypto-shredding: the header with the wrapped keys is
//!   overwritten, then the file is removed.

use crate::keys::{DeviceKey, PublicDeviceKey};

/// The hybrid Ed25519 + ML-DSA-65 signer (Blastfurnace's device key; the same
/// construction as Butter's, so signatures check across the apps).
#[derive(Clone)]
pub struct HybridKey(pub DeviceKey);

impl HybridKey {
    pub fn generate() -> HybridKey {
        HybridKey(DeviceKey::generate())
    }
    pub fn public(&self) -> Vec<u8> {
        self.0.public().as_bytes().to_vec()
    }
    pub fn sign(&self, ctx: &[u8], msg: &[u8]) -> Vec<u8> {
        self.0.sign(ctx, msg)
    }
}

fn verify_hybrid(public: &[u8], ctx: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
    PublicDeviceKey::from_bytes(public)?.verify(ctx, msg, sig)
}
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::XWing;
use hpke::{Deserializable, Kem as _, OpModeR, OpModeS, Serializable};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"PLE1";
const ESCROW_INFO: &[u8] = b"pancake-log-escrow-v1";
const LOCAL_INFO: &[u8] = b"pancake-log-local-v1";
const CLOSE_CTX: &[u8] = b"pancake-log-close-v1";
const CERT_CTX: &[u8] = b"pancake-escrow-cert-v1";
/// A segment is closed and a new one started past this size.
pub const MAX_SEGMENT: u64 = 16 << 20;
/// Most escrow holders a segment is wrapped to.
pub const MAX_ESCROW: usize = 3;

mod b64u {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&URL_SAFE_NO_PAD.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        URL_SAFE_NO_PAD
            .decode(s.trim_end_matches('='))
            .map_err(serde::de::Error::custom)
    }
}

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(s: &str) -> Result<Vec<u8>> {
    ensure!(s.len().is_multiple_of(2), "bad hex");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("bad hex"))
        .collect()
}

// ---- X-Wing (HPKE RFC 9180, KEM 0x647a, HKDF-SHA-256, AES-256-GCM) ----

/// A new X-Wing key pair: (private seed, 32 bytes; public key, 1216 bytes).
pub fn xwing_generate() -> (Vec<u8>, Vec<u8>) {
    let (sk, pk) = XWing::gen_keypair();
    (sk.to_bytes().to_vec(), pk.to_bytes().to_vec())
}

/// The public key for an X-Wing private seed.
pub fn xwing_public(seed: &[u8]) -> Result<Vec<u8>> {
    let sk = <XWing as hpke::Kem>::PrivateKey::from_bytes(seed)
        .map_err(|_| anyhow::anyhow!("bad X-Wing private key"))?;
    Ok(XWing::sk_to_pk(&sk).to_bytes().to_vec())
}

pub(crate) fn xwing_seal(
    public: &[u8],
    info: &[u8],
    aad: &[u8],
    plain: &[u8],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let pk = <XWing as hpke::Kem>::PublicKey::from_bytes(public)
        .map_err(|_| anyhow::anyhow!("bad X-Wing public key"))?;
    let (enc, ct) = hpke::single_shot_seal::<AesGcm256, HkdfSha256, XWing>(
        &OpModeS::Base,
        &pk,
        info,
        plain,
        aad,
    )
    .map_err(|e| anyhow::anyhow!("HPKE seal failed: {e:?}"))?;
    Ok((enc.to_bytes().to_vec(), ct))
}

pub(crate) fn xwing_open(
    seed: &[u8],
    info: &[u8],
    aad: &[u8],
    enc: &[u8],
    ct: &[u8],
) -> Result<Vec<u8>> {
    let sk = <XWing as hpke::Kem>::PrivateKey::from_bytes(seed)
        .map_err(|_| anyhow::anyhow!("bad X-Wing private key"))?;
    let enc = <XWing as hpke::Kem>::EncappedKey::from_bytes(enc)
        .map_err(|_| anyhow::anyhow!("bad X-Wing encapsulation"))?;
    hpke::single_shot_open::<AesGcm256, HkdfSha256, XWing>(&OpModeR::Base, &sk, &enc, info, ct, aad)
        .map_err(|_| anyhow::anyhow!("this key cannot open the segment"))
}

/// Key id of a local log key (its X-Wing public key).
pub fn local_kid(public: &[u8]) -> String {
    hex(&sha(&[b"pancake-log-local-v1", public])[..24])
}

/// Fingerprint of a close-record signing key ([`HybridKey::public`] form).
pub fn signer_fingerprint(public: &[u8]) -> String {
    hex(&sha(&[b"pancake-log-signer-v1", public])[..24])
}

/// What the header says about the machine: a hash, never its name.
pub fn host_id(device_id: &str) -> String {
    hex(&sha(&[b"pancake-host", device_id.as_bytes()])[..12])
}

// ---- Escrow certificates ----

/// A FrontierStack escrow holder's certificate, as received over pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscrowCert {
    pub v: u8,
    pub purpose: String,
    pub holder: String,
    pub holder_name: String,
    #[serde(with = "b64u")]
    pub esc_kem: Vec<u8>,
    #[serde(with = "b64u")]
    pub esc_sig: Vec<u8>,
    pub created: String,
    #[serde(with = "b64u")]
    pub sig: Vec<u8>,
}

/// RFC 8785 (JCS) form of a JSON value: sorted keys, no whitespace. Our
/// certificates hold only ASCII-keyed strings and small integers, for which
/// serde_json's output with sorted maps is the JCS serialization.
fn jcs(v: &Value) -> Result<Vec<u8>> {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for k in keys {
                    out.insert(k.clone(), sorted(&m[k]));
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    let s = sorted(v);
    // serde_json without preserve_order keeps object keys sorted.
    Ok(serde_json::to_vec(&s)?)
}

impl EscrowCert {
    /// Parse and check a certificate: purpose, sizes and its hybrid self-signature.
    pub fn parse(json: &str) -> Result<EscrowCert> {
        let v: Value = serde_json::from_str(json)?;
        let c: EscrowCert = serde_json::from_value(v.clone())?;
        ensure!(c.v == 1, "unsupported escrow certificate version {}", c.v);
        ensure!(c.purpose == "log-escrow", "not a log escrow certificate");
        ensure!(c.esc_kem.len() == 1216, "escrow key is not an X-Wing key");
        let mut unsigned = v;
        unsigned
            .as_object_mut()
            .context("certificate is not an object")?
            .remove("sig");
        verify_hybrid(&c.esc_sig, CERT_CTX, &jcs(&unsigned)?, &c.sig)
            .context("escrow certificate signature")?;
        Ok(c)
    }

    pub fn fingerprint(&self) -> String {
        hex(&sha(&[b"pancake-escrow-v1", &self.esc_kem, &self.esc_sig])[..24])
    }

    /// Make a certificate (FrontierStack's side; used by tests and tools).
    pub fn issue(holder_name: &str, esc_kem: &[u8], key: &HybridKey, created: &str) -> EscrowCert {
        let mut c = EscrowCert {
            v: 1,
            purpose: "log-escrow".into(),
            holder: "frontierstack".into(),
            holder_name: holder_name.into(),
            esc_kem: esc_kem.to_vec(),
            esc_sig: key.public(),
            created: created.into(),
            sig: vec![],
        };
        let mut v = serde_json::to_value(&c).expect("serializable");
        v.as_object_mut().expect("object").remove("sig");
        c.sig = key.sign(CERT_CTX, &jcs(&v).expect("serializable"));
        c
    }
}

// ---- Segments ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wrap {
    /// "escrow" or "local" ("local-sym" is Syrup-only, on macOS 14–15).
    pub k: String,
    pub kid: String,
    #[serde(default, with = "b64u", skip_serializing_if = "Vec::is_empty")]
    pub enc: Vec<u8>,
    #[serde(with = "b64u")]
    pub ct: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub v: u8,
    pub app: String,
    pub source: String,
    pub host: String,
    #[serde(with = "b64u")]
    pub seg: Vec<u8>,
    pub opened: String,
    #[serde(with = "b64u")]
    pub salt: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    pub wraps: Vec<Wrap>,
}

/// Who a new segment is written for.
#[derive(Clone)]
pub struct WriterKeys {
    pub app: String,
    pub host: String,
    pub escrow: Vec<EscrowCert>,
    /// X-Wing public key of the local log key.
    pub local: Option<Vec<u8>>,
    pub signer: Option<HybridKey>,
}

fn wrap_aad(seg: &[u8]) -> Vec<u8> {
    let mut a = MAGIC.to_vec();
    a.extend_from_slice(seg);
    a
}

fn record_nonce(salt: &[u8], i: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(salt);
    n[4..].copy_from_slice(&i.to_be_bytes());
    n
}

fn record_aad(hh: &[u8; 32], i: u64) -> Vec<u8> {
    let mut a = hh.to_vec();
    a.extend_from_slice(&i.to_be_bytes());
    a
}

fn close_message(seg: &[u8], n: u64, chain: &[u8]) -> Vec<u8> {
    let mut m = seg.to_vec();
    m.extend_from_slice(&n.to_be_bytes());
    m.extend_from_slice(chain);
    m
}

/// An open segment being written.
pub struct SegmentWriter {
    file: File,
    pub path: PathBuf,
    cipher: Aes256Gcm,
    salt: Vec<u8>,
    hh: [u8; 32],
    seg: Vec<u8>,
    n: u64,
    chain: [u8; 32],
    size: u64,
    signer: Option<HybridKey>,
}

impl SegmentWriter {
    /// Start a segment at `path` (which must not exist).
    pub fn create(path: &Path, keys: &WriterKeys, source: &str) -> Result<SegmentWriter> {
        let mut sk = [0u8; 32];
        OsRng.fill_bytes(&mut sk);
        let mut seg = vec![0u8; 16];
        OsRng.fill_bytes(&mut seg);
        let mut salt = vec![0u8; 4];
        OsRng.fill_bytes(&mut salt);
        let aad = wrap_aad(&seg);
        let mut wraps = Vec::new();
        for c in keys.escrow.iter().take(MAX_ESCROW) {
            let (enc, ct) = xwing_seal(&c.esc_kem, ESCROW_INFO, &aad, &sk)?;
            wraps.push(Wrap {
                k: "escrow".into(),
                kid: c.fingerprint(),
                enc,
                ct,
            });
        }
        if let Some(pk) = &keys.local {
            let (enc, ct) = xwing_seal(pk, LOCAL_INFO, &aad, &sk)?;
            wraps.push(Wrap {
                k: "local".into(),
                kid: local_kid(pk),
                enc,
                ct,
            });
        }
        ensure!(!wraps.is_empty(), "no key to wrap the log segment to");
        let header = Header {
            v: 1,
            app: keys.app.clone(),
            source: source.into(),
            host: keys.host.clone(),
            seg: seg.clone(),
            opened: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            salt: salt.clone(),
            signer: keys
                .signer
                .as_ref()
                .map(|k| signer_fingerprint(&k.public())),
            wraps,
        };
        let hjson = serde_json::to_vec(&header)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("create {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let mut head = MAGIC.to_vec();
        head.extend_from_slice(&(hjson.len() as u32).to_be_bytes());
        head.extend_from_slice(&hjson);
        file.write_all(&head)?;
        let cipher = Aes256Gcm::new_from_slice(&sk)?;
        sk.fill(0);
        Ok(SegmentWriter {
            file,
            path: path.to_owned(),
            cipher,
            salt,
            hh: sha(&[&hjson]),
            seg,
            n: 0,
            chain: [0u8; 32],
            size: head.len() as u64,
            signer: keys.signer.clone(),
        })
    }

    fn put(&mut self, plain: &[u8]) -> Result<Vec<u8>> {
        let ct = self
            .cipher
            .encrypt(
                Nonce::from_slice(&record_nonce(&self.salt, self.n)),
                Payload {
                    msg: plain,
                    aad: &record_aad(&self.hh, self.n),
                },
            )
            .map_err(|_| anyhow::anyhow!("log encryption failed"))?;
        let mut rec = (ct.len() as u32).to_be_bytes().to_vec();
        rec.extend_from_slice(&ct);
        self.file.write_all(&rec)?;
        self.size += rec.len() as u64;
        Ok(ct)
    }

    /// Append one log line (a JSON object).
    pub fn append(&mut self, line: &Value) -> Result<()> {
        let ct = self.put(&serde_json::to_vec(line)?)?;
        self.chain = sha(&[&self.chain, &ct]);
        self.n += 1;
        Ok(())
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn records(&self) -> u64 {
        self.n
    }

    /// Write the close record and sync the file.
    pub fn close(mut self) -> Result<()> {
        let mut close = serde_json::json!({
            "close": true,
            "n": self.n,
            "chain": hex(&self.chain),
        });
        if let Some(k) = &self.signer {
            let sig = k.sign(CLOSE_CTX, &close_message(&self.seg, self.n, &self.chain));
            close["sig"] = Value::String(URL_SAFE_NO_PAD.encode(sig));
        }
        self.put(&serde_json::to_vec(&close)?)?;
        self.file.sync_all()?;
        Ok(())
    }
}

/// How a segment ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// Closed, and the close record's signature verified.
    Signed,
    /// Closed with a matching count and chain, but no signature could be checked.
    Closed,
    /// No close record: still being written, or the writer stopped.
    Open,
    /// A record failed authentication, or the close record does not match.
    Damaged(String),
}

/// A decrypted segment.
#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub header: Header,
    pub lines: Vec<Value>,
    pub ending: Ending,
}

/// Read only the header of a segment.
pub fn read_header(bytes: &[u8]) -> Result<(Header, usize)> {
    ensure!(bytes.starts_with(MAGIC), "not a PLE1 log segment");
    ensure!(bytes.len() >= 8, "truncated");
    let n = u32::from_be_bytes(bytes[4..8].try_into()?) as usize;
    ensure!(bytes.len() >= 8 + n, "truncated");
    let h: Header = serde_json::from_slice(&bytes[8..8 + n])?;
    ensure!(h.v == 1, "unsupported log segment version {}", h.v);
    ensure!(h.salt.len() == 4, "bad salt");
    Ok((h, 8 + n))
}

/// Recover a segment key with an escrow holder's X-Wing private seed.
pub fn unwrap_escrow(h: &Header, cert_fingerprint: &str, seed: &[u8]) -> Result<[u8; 32]> {
    unwrap(h, "escrow", cert_fingerprint, ESCROW_INFO, seed)
}

/// Recover a segment key with the local log key's X-Wing private seed.
pub fn unwrap_local(h: &Header, seed: &[u8]) -> Result<[u8; 32]> {
    let kid = local_kid(&xwing_public(seed)?);
    unwrap(h, "local", &kid, LOCAL_INFO, seed)
}

fn unwrap(h: &Header, kind: &str, kid: &str, info: &[u8], seed: &[u8]) -> Result<[u8; 32]> {
    let w = h
        .wraps
        .iter()
        .find(|w| w.k == kind && w.kid == kid)
        .with_context(|| format!("segment is not wrapped to this {kind} key"))?;
    let sk = xwing_open(seed, info, &wrap_aad(&h.seg), &w.enc, &w.ct)?;
    sk.try_into()
        .map_err(|_| anyhow::anyhow!("bad segment key"))
}

/// Decrypt a segment with its key. `signer` is the writer's public key when
/// known (its fingerprint must match the header's).
pub fn open_segment(bytes: &[u8], sk: &[u8; 32], signer: Option<&[u8]>) -> Result<Segment> {
    let (header, start) = read_header(bytes)?;
    let hh = sha(&[&bytes[8..start]]);
    let cipher = Aes256Gcm::new_from_slice(sk)?;
    let mut lines = Vec::new();
    let mut chain = [0u8; 32];
    let mut pos = start;
    let mut i = 0u64;
    let ending = loop {
        if pos == bytes.len() {
            break Ending::Open;
        }
        if bytes.len() < pos + 4 {
            break Ending::Damaged("truncated record".into());
        }
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into()?) as usize;
        if bytes.len() < pos + 4 + len {
            break Ending::Damaged("truncated record".into());
        }
        let ct = &bytes[pos + 4..pos + 4 + len];
        pos += 4 + len;
        let Ok(plain) = cipher.decrypt(
            Nonce::from_slice(&record_nonce(&header.salt, i)),
            Payload {
                msg: ct,
                aad: &record_aad(&hh, i),
            },
        ) else {
            break Ending::Damaged(format!("record {i} failed authentication"));
        };
        let v: Value = match serde_json::from_slice(&plain) {
            Ok(v) => v,
            Err(_) => break Ending::Damaged(format!("record {i} is not JSON")),
        };
        if v.get("close") == Some(&Value::Bool(true)) {
            let n = v.get("n").and_then(Value::as_u64);
            let c = v.get("chain").and_then(Value::as_str).unwrap_or("");
            if n != Some(i) || c != hex(&chain) {
                break Ending::Damaged("close record does not match the records".into());
            }
            if pos != bytes.len() {
                break Ending::Damaged("data after the close record".into());
            }
            let sig = v
                .get("sig")
                .and_then(Value::as_str)
                .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok());
            break match (signer, sig, &header.signer) {
                (Some(pk), Some(sig), Some(fp)) if signer_fingerprint(pk) == *fp => {
                    match verify_hybrid(pk, CLOSE_CTX, &close_message(&header.seg, i, &chain), &sig)
                    {
                        Ok(()) => Ending::Signed,
                        Err(_) => Ending::Damaged("close record signature".into()),
                    }
                }
                (Some(_), _, Some(_)) => {
                    Ending::Damaged("close record is not signed by the expected key".into())
                }
                _ => Ending::Closed,
            };
        }
        chain = sha(&[&chain, ct]);
        lines.push(v);
        i += 1;
    };
    Ok(Segment {
        header,
        lines,
        ending,
    })
}

// ---- Wiping ----

/// Crypto-shred one segment: overwrite its header (and so every wrapped key)
/// with zeros, sync, then remove the file.
pub fn shred(path: &Path) -> Result<()> {
    if let Ok(mut f) = OpenOptions::new().read(true).write(true).open(path) {
        let mut head = [0u8; 8];
        let n = if f.read_exact(&mut head).is_ok() && head.starts_with(MAGIC) {
            8 + u32::from_be_bytes(head[4..8].try_into()?) as u64
        } else {
            f.metadata()?.len().min(1 << 20)
        };
        f.seek(SeekFrom::Start(0))?;
        let zeros = vec![0u8; 64 * 1024];
        let mut left = n;
        while left > 0 {
            let k = left.min(zeros.len() as u64) as usize;
            f.write_all(&zeros[..k])?;
            left -= k as u64;
        }
        f.sync_all()?;
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Every segment under a logs directory (`<dir>/<yyyy-mm-dd>/<source>-<seq>.plog`),
/// oldest day first.
pub fn segments(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let Ok(days) = fs::read_dir(dir) else {
        return Ok(out);
    };
    for d in days {
        let d = d?;
        let day = d.file_name().to_string_lossy().into_owned();
        if !d.file_type()?.is_dir() || chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d").is_err()
        {
            continue;
        }
        for f in fs::read_dir(d.path())? {
            let p = f?.path();
            if p.extension().is_some_and(|e| e == "plog") {
                out.push((day.clone(), p));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Shred segments from days before `keep_from` (all of them when `None`),
/// skipping `except`. Returns how many went.
pub fn wipe(dir: &Path, keep_from: Option<chrono::NaiveDate>, except: &[PathBuf]) -> Result<usize> {
    let mut n = 0;
    for (day, p) in segments(dir)? {
        let old = match keep_from {
            Some(k) => chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d").is_ok_and(|d| d < k),
            None => true,
        };
        if old && !except.contains(&p) {
            shred(&p)?;
            n += 1;
        }
    }
    // Remove day folders left empty.
    if let Ok(days) = fs::read_dir(dir) {
        for d in days.flatten() {
            let _ = fs::remove_dir(d.path());
        }
    }
    Ok(n)
}

/// Parse a hex fingerprint (for callers that store them).
pub fn parse_fingerprint(s: &str) -> Result<Vec<u8>> {
    let b = hex_decode(s)?;
    if b.len() != 24 {
        bail!("fingerprint must be 24 bytes");
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys(
        escrow: Vec<EscrowCert>,
        local: Option<Vec<u8>>,
        signer: Option<HybridKey>,
    ) -> WriterKeys {
        WriterKeys {
            app: "blastfurnace".into(),
            host: host_id("test-device"),
            escrow,
            local,
            signer,
        }
    }

    #[test]
    fn write_read_escrow_and_local() {
        let dir = tempfile::tempdir().unwrap();
        let fs_key = HybridKey::generate();
        let (esc_seed, esc_pub) = xwing_generate();
        assert_eq!(esc_pub.len(), 1216);
        let cert = EscrowCert::issue(
            "Richard's Mac mini",
            &esc_pub,
            &fs_key,
            "2026-12-06T09:00:00Z",
        );
        // The certificate survives JSON and its signature checks.
        let cert = EscrowCert::parse(&serde_json::to_string(&cert).unwrap()).unwrap();
        let (local_seed, local_pub) = xwing_generate();
        assert_eq!(xwing_public(&local_seed).unwrap(), local_pub);
        let signer = HybridKey::generate();
        let p = dir.path().join("2026-12-06/app-1.plog");
        let mut w = SegmentWriter::create(
            &p,
            &keys(vec![cert.clone()], Some(local_pub), Some(signer.clone())),
            "app",
        )
        .unwrap();
        w.append(&json!({"t": "2026-12-06T09:00:00.000Z", "lvl": "info", "msg": "sync ok 日本語"}))
            .unwrap();
        w.append(&json!({"t": "2026-12-06T09:00:01.000Z", "lvl": "warn", "msg": "retry"}))
            .unwrap();
        w.close().unwrap();
        let bytes = fs::read(&p).unwrap();
        // Nothing readable on disk.
        assert!(!bytes.windows(5).any(|w| w == b"retry"));
        let (h, _) = read_header(&bytes).unwrap();
        assert_eq!(h.wraps.len(), 2);
        // FrontierStack opens it with the escrow key.
        let sk = unwrap_escrow(&h, &cert.fingerprint(), &esc_seed).unwrap();
        let s = open_segment(&bytes, &sk, Some(&signer.public())).unwrap();
        assert_eq!(s.lines.len(), 2);
        assert_eq!(s.lines[0]["msg"], "sync ok 日本語");
        assert_eq!(s.ending, Ending::Signed);
        // The app opens it with the local key after unlock.
        let sk2 = unwrap_local(&h, &local_seed).unwrap();
        assert_eq!(sk, sk2);
        // A wrong key opens nothing.
        let (other, _) = xwing_generate();
        assert!(unwrap_local(&h, &other).is_err());
        // Without the signer's key the ending is only "closed".
        assert_eq!(
            open_segment(&bytes, &sk, None).unwrap().ending,
            Ending::Closed
        );
    }

    #[test]
    fn tampering_and_truncation_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let (seed, public) = xwing_generate();
        let p = dir.path().join("2026-12-06/audit-1.plog");
        let mut w = SegmentWriter::create(&p, &keys(vec![], Some(public), None), "audit").unwrap();
        for i in 0..5 {
            w.append(&json!({"i": i})).unwrap();
        }
        w.close().unwrap();
        let bytes = fs::read(&p).unwrap();
        let (h, start) = read_header(&bytes).unwrap();
        let sk = unwrap_local(&h, &seed).unwrap();
        assert_eq!(
            open_segment(&bytes, &sk, None).unwrap().ending,
            Ending::Closed
        );
        // A flipped byte in a record.
        let mut t = bytes.clone();
        t[start + 10] ^= 1;
        let s = open_segment(&t, &sk, None).unwrap();
        assert!(matches!(s.ending, Ending::Damaged(_)), "{:?}", s.ending);
        // Cut after the third record: shown as open, never as closed.
        let mut pos = start;
        for _ in 0..3 {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4 + len;
        }
        let s = open_segment(&bytes[..pos], &sk, None).unwrap();
        assert_eq!((s.lines.len(), s.ending), (3, Ending::Open));
        // A changed header (say, a wrap removed) breaks every record.
        let (h2, _) = read_header(&bytes).unwrap();
        let mut h2 = h2;
        h2.source = "app".into();
        let hj = serde_json::to_vec(&h2).unwrap();
        let mut forged = MAGIC.to_vec();
        forged.extend_from_slice(&(hj.len() as u32).to_be_bytes());
        forged.extend_from_slice(&hj);
        forged.extend_from_slice(&bytes[start..]);
        let s = open_segment(&forged, &sk, None).unwrap();
        assert!(matches!(s.ending, Ending::Damaged(_)));
        assert!(s.lines.is_empty());
    }

    #[test]
    fn forged_certificate_is_refused() {
        let k = HybridKey::generate();
        let (_, public) = xwing_generate();
        let mut c = EscrowCert::issue("Mac", &public, &k, "2026-12-06T09:00:00Z");
        c.holder_name = "Mallory".into();
        assert!(EscrowCert::parse(&serde_json::to_string(&c).unwrap()).is_err());
    }

    #[test]
    fn wiping_shreds_old_days() {
        let dir = tempfile::tempdir().unwrap();
        let (seed, public) = xwing_generate();
        let k = keys(vec![], Some(public), None);
        for day in ["2026-11-20", "2026-12-01", "2026-12-06"] {
            let p = dir.path().join(format!("{day}/app-1.plog"));
            let mut w = SegmentWriter::create(&p, &k, "app").unwrap();
            w.append(&json!({"day": day})).unwrap();
            w.close().unwrap();
        }
        let keep = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
        assert_eq!(wipe(dir.path(), Some(keep), &[]).unwrap(), 1);
        assert!(!dir.path().join("2026-11-20").exists());
        let left = segments(dir.path()).unwrap();
        assert_eq!(left.len(), 2);
        let bytes = fs::read(&left[0].1).unwrap();
        let (h, _) = read_header(&bytes).unwrap();
        assert!(unwrap_local(&h, &seed).is_ok());
        assert_eq!(wipe(dir.path(), None, &[]).unwrap(), 2);
        assert!(segments(dir.path()).unwrap().is_empty());
    }
}
