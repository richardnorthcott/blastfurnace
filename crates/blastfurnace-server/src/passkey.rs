// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Passkeys and security keys as a second factor (feature `signin.passkey`).
//!
//! WebAuthn, as browsers speak it: a passkey kept by the phone or computer
//! (Touch ID, Windows Hello, a password manager) or a hardware security key
//! (YubiKey and the like) proves the person is there, bound to this
//! server's address so a look-alike site gets nothing it can use.
//!
//! - The relying party is the host of `public_url`, and the origin must
//!   be `public_url`'s own: the web client on this server can use them,
//!   other pages can't.
//! - Signatures: ES256 (P-256) and EdDSA (Ed25519), checked with the
//!   server's own crypto library. Attestation isn't checked (`none`): what
//!   the key is doesn't matter here, only that it is the same key.
//! - Each sign-in is one challenge (two minutes, used once). The
//!   authenticator's counter must go up when it counts, so a cloned key
//!   shows.
//! - A passkey counts as the second factor wherever an authenticator code
//!   does ([`crate::mfa`]): signing in and fresh sign-in, and
//!   `admin_mfa: required`.

use crate::{blocking, db, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64U;
use base64::Engine;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_passkeys(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    cred_id TEXT NOT NULL UNIQUE,
    alg INTEGER NOT NULL,
    public_key BLOB NOT NULL,
    name TEXT NOT NULL,
    sign_count INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    last_used INTEGER
);
CREATE INDEX IF NOT EXISTS srv_passkeys_account ON srv_passkeys(account);
CREATE TABLE IF NOT EXISTS srv_passkey_challenges(
    challenge TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    purpose TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
"#;

const CHALLENGE_MS: i64 = 2 * 60_000;
const MAX_PASSKEYS: i64 = 20;
const ES256: i64 = -7;
const EDDSA: i64 = -8;

// MARK: CBOR, the little WebAuthn needs

#[derive(Debug, Clone, PartialEq)]
pub enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Simple(u8),
}

impl Cbor {
    fn get(&self, key: &Cbor) -> Option<&Cbor> {
        match self {
            Cbor::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn int(&self, k: i64) -> Option<&Cbor> {
        self.get(&Cbor::Int(k))
    }
    fn text(&self, k: &str) -> Option<&Cbor> {
        self.get(&Cbor::Text(k.into()))
    }
    fn bytes(&self) -> Option<&[u8]> {
        match self {
            Cbor::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

/// Reads one CBOR item from the front of `b`: the item and how many bytes
/// it took. Definite lengths only (as authenticators write), nesting at
/// most 8 deep.
pub fn cbor(b: &[u8]) -> Result<(Cbor, usize)> {
    read(b, 0, 0)
}

fn read(b: &[u8], at: usize, depth: u8) -> Result<(Cbor, usize)> {
    ensure!(depth <= 8, "cbor: too deep");
    let first = *b.get(at).context("cbor: short")?;
    let (major, info) = (first >> 5, first & 31);
    let mut p = at + 1;
    let arg = |p: &mut usize| -> Result<u64> {
        let n = match info {
            0..=23 => return Ok(info as u64),
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => bail!("cbor: indefinite or reserved length"),
        };
        let s = b.get(*p..*p + n).context("cbor: short")?;
        *p += n;
        Ok(s.iter().fold(0u64, |a, x| (a << 8) | *x as u64))
    };
    let item = match major {
        0 => Cbor::Int(i64::try_from(arg(&mut p)?).context("cbor: too big")?),
        1 => Cbor::Int(-1 - i64::try_from(arg(&mut p)?).context("cbor: too big")?),
        2 | 3 => {
            let n = arg(&mut p)? as usize;
            ensure!(n <= b.len(), "cbor: short");
            let s = b.get(p..p + n).context("cbor: short")?.to_vec();
            p += n;
            if major == 2 {
                Cbor::Bytes(s)
            } else {
                Cbor::Text(String::from_utf8(s).context("cbor: not UTF-8")?)
            }
        }
        4 => {
            let n = arg(&mut p)? as usize;
            ensure!(n <= 1024, "cbor: too long");
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let (x, used) = read(b, p, depth + 1)?;
                p += used;
                v.push(x);
            }
            Cbor::Array(v)
        }
        5 => {
            let n = arg(&mut p)? as usize;
            ensure!(n <= 1024, "cbor: too long");
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let (k, used) = read(b, p, depth + 1)?;
                p += used;
                let (x, used) = read(b, p, depth + 1)?;
                p += used;
                v.push((k, x));
            }
            Cbor::Map(v)
        }
        7 if info < 24 => Cbor::Simple(info),
        _ => bail!("cbor: unsupported item"),
    };
    Ok((item, p - at))
}

// MARK: WebAuthn

/// Where passkeys are bound: the host of `public_url`, and its origin.
pub fn relying_party(public_url: &str) -> Result<(String, String)> {
    let u = reqwest::Url::parse(public_url).context("public_url isn't an address")?;
    let host = u.host_str().context("public_url has no host")?.to_string();
    let origin = u.origin().ascii_serialization();
    Ok((host, origin))
}

struct AuthData {
    flags: u8,
    count: u32,
    /// The new key, at registration: (credential id, COSE key).
    cred: Option<(Vec<u8>, Cbor)>,
}

const UP: u8 = 0x01;
const UV: u8 = 0x04;
const AT: u8 = 0x40;

fn auth_data(b: &[u8], rp_id: &str) -> Result<AuthData> {
    ensure!(b.len() >= 37, "invalid: authenticator data is short");
    ensure!(
        b[..32] == Sha256::digest(rp_id.as_bytes())[..],
        "invalid: the passkey is for another site"
    );
    let flags = b[32];
    ensure!(flags & UP != 0, "invalid: the person wasn't present");
    let count = u32::from_be_bytes([b[33], b[34], b[35], b[36]]);
    let mut cred = None;
    if flags & AT != 0 {
        ensure!(b.len() >= 55, "invalid: authenticator data is short");
        let n = u16::from_be_bytes([b[53], b[54]]) as usize;
        ensure!((1..=1023).contains(&n), "invalid: credential id length");
        let id = b.get(55..55 + n).context("invalid: short")?.to_vec();
        let (key, _) = cbor(&b[55 + n..])?;
        cred = Some((id, key));
    }
    Ok(AuthData { flags, count, cred })
}

/// The COSE key as the bytes the verifier takes: (alg, public key).
fn cose_key(k: &Cbor) -> Result<(i64, Vec<u8>)> {
    let kty = k.int(1);
    let alg = match k.int(3) {
        Some(Cbor::Int(a)) => *a,
        _ => bail!("invalid: the key names no algorithm"),
    };
    match alg {
        ES256 => {
            ensure!(kty == Some(&Cbor::Int(2)), "invalid: not an EC2 key");
            ensure!(k.int(-1) == Some(&Cbor::Int(1)), "invalid: not P-256");
            let x = k.int(-2).and_then(Cbor::bytes).context("invalid: no x")?;
            let y = k.int(-3).and_then(Cbor::bytes).context("invalid: no y")?;
            ensure!(x.len() == 32 && y.len() == 32, "invalid: P-256 point size");
            let mut pk = vec![4u8];
            pk.extend_from_slice(x);
            pk.extend_from_slice(y);
            Ok((alg, pk))
        }
        EDDSA => {
            ensure!(kty == Some(&Cbor::Int(1)), "invalid: not an OKP key");
            ensure!(k.int(-1) == Some(&Cbor::Int(6)), "invalid: not Ed25519");
            let x = k.int(-2).and_then(Cbor::bytes).context("invalid: no x")?;
            ensure!(x.len() == 32, "invalid: Ed25519 key size");
            Ok((alg, x.to_vec()))
        }
        a => bail!("invalid: algorithm {a} isn't supported; use ES256 or EdDSA"),
    }
}

fn verify_sig(alg: i64, public_key: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
    use aws_lc_rs::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, ED25519};
    let ok = match alg {
        ES256 => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public_key)
            .verify(msg, sig)
            .is_ok(),
        EDDSA => UnparsedPublicKey::new(&ED25519, public_key)
            .verify(msg, sig)
            .is_ok(),
        _ => false,
    };
    ensure!(ok, "invalid: the passkey's signature doesn't check");
    Ok(())
}

/// Checks clientDataJSON: its type, that it answers our challenge, and
/// that it came from our own origin. Answers the challenge.
fn client_data(raw: &[u8], kind: &str, origin: &str) -> Result<String> {
    let v: Value = serde_json::from_slice(raw).context("invalid: client data isn't JSON")?;
    ensure!(v["type"] == kind, "invalid: wrong kind of passkey answer");
    ensure!(
        v["origin"].as_str() == Some(origin),
        "invalid: the passkey answer came from another site"
    );
    ensure!(
        v["crossOrigin"].as_bool() != Some(true),
        "invalid: a passkey answer from inside another site"
    );
    Ok(v["challenge"]
        .as_str()
        .context("invalid: no challenge")?
        .to_string())
}

fn b64(v: &Value, k: &str) -> Result<Vec<u8>> {
    B64U.decode(
        v[k].as_str()
            .with_context(|| format!("invalid: {k} is required"))?
            .trim_end_matches('='),
    )
    .with_context(|| format!("invalid: {k} isn't base64url"))
}

fn challenge(s: &Store, account: &str, purpose: &str, now: i64) -> Result<String> {
    s.conn().execute(
        "DELETE FROM srv_passkey_challenges WHERE expires_at < ?1",
        [now],
    )?;
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let c = B64U.encode(b);
    s.conn().execute(
        "INSERT INTO srv_passkey_challenges(challenge, account, purpose, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![c, account, purpose, now + CHALLENGE_MS],
    )?;
    Ok(c)
}

/// Uses a challenge up: it must be ours, for this account and purpose,
/// and not expired.
fn take_challenge(s: &Store, c: &str, account: &str, purpose: &str, now: i64) -> Result<()> {
    let n = s.conn().execute(
        "DELETE FROM srv_passkey_challenges WHERE challenge = ?1 AND account = ?2 AND purpose = ?3 AND expires_at >= ?4",
        params![c, account, purpose, now],
    )?;
    ensure!(n == 1, "invalid: that passkey answer is stale; try again");
    Ok(())
}

pub fn count(s: &Store, account: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM srv_passkeys WHERE account = ?1",
        [account],
        |r| r.get(0),
    )?)
}

/// Options for `navigator.credentials.create`, to add a passkey.
pub fn register_options(s: &Store, account: &str, public_url: &str, server: &str) -> Result<Value> {
    ensure!(
        count(s, account)? < MAX_PASSKEYS,
        "invalid: at most {MAX_PASSKEYS} passkeys"
    );
    let (rp_id, _) = relying_party(public_url)?;
    let a = s.account(account)?.context("no such account")?;
    let mut q = s
        .conn()
        .prepare("SELECT cred_id FROM srv_passkeys WHERE account = ?1")?;
    let have: Vec<String> = q
        .query_map([account], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "challenge": challenge(s, account, "register", now_ms())?,
        "rp": {"id": rp_id, "name": if server.is_empty() { "Blastfurnace" } else { server }},
        "user": {"id": B64U.encode(account.as_bytes()), "name": a.handle, "displayName": a.name},
        "pubKeyCredParams": [{"type": "public-key", "alg": ES256}, {"type": "public-key", "alg": EDDSA}],
        "timeout": CHALLENGE_MS,
        "attestation": "none",
        "authenticatorSelection": {"residentKey": "preferred", "userVerification": "preferred"},
        "excludeCredentials": have.iter().map(|id| json!({"type": "public-key", "id": id})).collect::<Vec<_>>(),
    }))
}

/// Adds a passkey from the browser's answer to `create`:
/// `{id, clientDataJSON, attestationObject}` (base64url), and a name.
pub fn register(s: &Store, account: &str, public_url: &str, b: &Value, now: i64) -> Result<Value> {
    let (rp_id, origin) = relying_party(public_url)?;
    let cd = b64(b, "clientDataJSON")?;
    let c = client_data(&cd, "webauthn.create", &origin)?;
    take_challenge(s, &c, account, "register", now)?;
    let (att, _) = cbor(&b64(b, "attestationObject")?)?;
    let ad = att
        .text("authData")
        .and_then(Cbor::bytes)
        .context("invalid: no authenticator data")?;
    let ad = auth_data(ad, &rp_id)?;
    let (cred, key) = ad.cred.context("invalid: no new credential")?;
    let (alg, pk) = cose_key(&key)?;
    let cred_id = B64U.encode(&cred);
    ensure!(
        b["id"].as_str().map(|x| x.trim_end_matches('=')) == Some(cred_id.as_str()),
        "invalid: the credential id doesn't match"
    );
    let name: String = b["name"]
        .as_str()
        .unwrap_or("Passkey")
        .trim()
        .chars()
        .take(60)
        .collect();
    let id = new_id("pk");
    s.conn()
        .execute(
            "INSERT INTO srv_passkeys(id, account, cred_id, alg, public_key, name, sign_count, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, account, cred_id, alg, pk, if name.is_empty() { "Passkey".into() } else { name.clone() }, ad.count, now],
        )
        .map_err(|_| anyhow::anyhow!("invalid: that passkey is added already"))?;
    db::audit(s, account, "passkey_added", &name)?;
    Ok(json!({"id": id, "name": name, "verified_user": ad.flags & UV != 0}))
}

/// Options for `navigator.credentials.get`, before a sign-in or a fresh
/// sign-in: the account's passkeys.
pub fn sign_in_options(s: &Store, account: &str, public_url: &str) -> Result<Value> {
    let (rp_id, _) = relying_party(public_url)?;
    let mut q = s
        .conn()
        .prepare("SELECT cred_id FROM srv_passkeys WHERE account = ?1")?;
    let have: Vec<String> = q
        .query_map([account], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ensure!(!have.is_empty(), "invalid: no passkeys on this account");
    Ok(json!({
        "challenge": challenge(s, account, "sign_in", now_ms())?,
        "rpId": rp_id,
        "timeout": CHALLENGE_MS,
        "userVerification": "preferred",
        "allowCredentials": have.iter().map(|id| json!({"type": "public-key", "id": id})).collect::<Vec<_>>(),
    }))
}

/// Checks the browser's answer to `get`:
/// `{id, clientDataJSON, authenticatorData, signature}` (base64url).
pub fn verify(s: &Store, account: &str, public_url: &str, b: &Value, now: i64) -> Result<()> {
    let (rp_id, origin) = relying_party(public_url)?;
    let cred_id = b["id"]
        .as_str()
        .context("invalid: id is required")?
        .trim_end_matches('=')
        .to_string();
    let row: Option<(String, i64, Vec<u8>, i64)> = s
        .conn()
        .query_row(
            "SELECT id, alg, public_key, sign_count FROM srv_passkeys WHERE account = ?1 AND cred_id = ?2",
            params![account, cred_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (id, alg, pk, last) = row.context("invalid: that passkey isn't on this account")?;
    let cd = b64(b, "clientDataJSON")?;
    let c = client_data(&cd, "webauthn.get", &origin)?;
    take_challenge(s, &c, account, "sign_in", now)?;
    let raw = b64(b, "authenticatorData")?;
    let ad = auth_data(&raw, &rp_id)?;
    let mut msg = raw.clone();
    msg.extend_from_slice(&Sha256::digest(&cd));
    verify_sig(alg, &pk, &msg, &b64(b, "signature")?)?;
    // A counter that counts must go up; one that stays at 0 doesn't count.
    if ad.count != 0 || last != 0 {
        ensure!(
            ad.count as i64 > last,
            "invalid: this passkey's counter went back; it may have been copied"
        );
    }
    s.conn().execute(
        "UPDATE srv_passkeys SET sign_count = ?2, last_used = ?3 WHERE id = ?1",
        params![id, ad.count, now],
    )?;
    Ok(())
}

pub fn list(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, name, alg, created_at, last_used FROM srv_passkeys WHERE account = ?1 ORDER BY created_at",
    )?;
    let v: Vec<Value> = q
        .query_map([account], |r| {
            Ok(
                json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                      "kind": if r.get::<_, i64>(2)? == EDDSA { "EdDSA" } else { "ES256" },
                      "created_at": r.get::<_, i64>(3)?, "last_used": r.get::<_, Option<i64>>(4)?}),
            )
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"passkeys": v}))
}

pub fn remove(s: &Store, account: &str, id: &str) -> Result<Value> {
    let others = count(s, account)? - 1;
    ensure!(
        others > 0
            || crate::mfa::totp_on(s, account)?
            || !(crate::mfa::required_for_admins(s) && db::is_admin(s, account)?),
        "forbidden: admins on this server need a second factor; add another first"
    );
    let n = s.conn().execute(
        "DELETE FROM srv_passkeys WHERE id = ?1 AND account = ?2",
        params![id, account],
    )?;
    ensure!(n == 1, "not found: no such passkey");
    db::audit(s, account, "passkey_removed", id)?;
    Ok(json!({"ok": true}))
}

// MARK: HTTP

async fn get_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

async fn reg_options(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let who = crate::mfa::fresh_person(&srv, &h).await?;
    let (url, name) = (srv.config.public_url.clone(), srv.config.name.clone());
    Ok(Json(
        blocking(move || srv.with_store(|s| register_options(s, &who, &url, &name))).await?,
    ))
}

async fn reg(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let who = crate::mfa::fresh_person(&srv, &h).await?;
    let url = srv.config.public_url.clone();
    Ok(Json(
        blocking(move || srv.with_store(|s| register(s, &who, &url, &b, now_ms()))).await?,
    ))
}

#[derive(Deserialize)]
struct OptionsB {
    /// Before signing in: whose passkeys (the password is checked again at
    /// `/v1/login`). Signed in: left out, for a fresh sign-in.
    #[serde(default)]
    handle: Option<String>,
}

/// `POST /v1/passkeys/options {handle?}`: a challenge for a sign-in. Asked
/// before signing in, it says nothing about whether the handle exists: an
/// unknown one gets options too, which no passkey will answer.
async fn options(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<OptionsB>,
) -> ApiResult {
    let url = srv.config.public_url.clone();
    let who = match &b.handle {
        // Before signing in: limited like sign-in attempts.
        Some(_) if !srv.rate_ok("login", &addr, &h) => {
            return Err(crate::ApiError(
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "too many attempts; try again in a few minutes".into(),
            ))
        }
        Some(_) => None,
        None => Some(crate::auth(&srv, &h).await?.account),
    };
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let account = match (who, &b.handle) {
                    (Some(a), _) => Some(a),
                    (None, Some(hd)) => s
                        .account_by_handle(hd.trim().trim_start_matches('@'))?
                        .map(|a| a.id),
                    _ => None,
                };
                match account.filter(|a| count(s, a).unwrap_or(0) > 0) {
                    Some(a) => sign_in_options(s, &a, &url),
                    None => {
                        let (rp_id, _) = relying_party(&url)?;
                        let mut b = [0u8; 32];
                        rand::rngs::OsRng.fill_bytes(&mut b);
                        Ok(json!({"challenge": B64U.encode(b), "rpId": rp_id, "timeout": CHALLENGE_MS,
                                  "userVerification": "preferred", "allowCredentials": []}))
                    }
                }
            })
        })
        .await?,
    ))
}

async fn remove_one(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let who = crate::mfa::fresh_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| remove(s, &who, &id))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/passkeys", get(get_list).post(reg))
        .route("/v1/passkeys/register/options", post(reg_options))
        .route("/v1/passkeys/options", post(options))
        .route("/v1/passkeys/{id}", delete(remove_one))
}

/// A stand-in for a browser and its authenticator, for tests here and in
/// the client core. No route reaches it.
#[doc(hidden)]
pub mod stand_in {
    use super::*;

    /// A stand-in authenticator: an Ed25519 key that answers `create` and
    /// `get` as a browser would pass them on.
    pub struct Authenticator {
        key: ed25519_dalek::SigningKey,
        pub cred: Vec<u8>,
        pub count: u32,
        rp_id: String,
        origin: String,
    }

    fn enc_len(out: &mut Vec<u8>, major: u8, n: usize) {
        if n < 24 {
            out.push(major << 5 | n as u8);
        } else if n < 256 {
            out.extend([major << 5 | 24, n as u8]);
        } else {
            out.extend([major << 5 | 25, (n >> 8) as u8, n as u8]);
        }
    }

    fn enc_int(out: &mut Vec<u8>, i: i64) {
        if i >= 0 {
            enc_len(out, 0, i as usize)
        } else {
            enc_len(out, 1, (-1 - i) as usize)
        }
    }

    fn enc_bytes(out: &mut Vec<u8>, b: &[u8]) {
        enc_len(out, 2, b.len());
        out.extend_from_slice(b);
    }

    fn enc_text(out: &mut Vec<u8>, t: &str) {
        enc_len(out, 3, t.len());
        out.extend_from_slice(t.as_bytes());
    }

    impl Authenticator {
        pub fn new(public_url: &str, seed: u8) -> Self {
            let (rp_id, origin) = relying_party(public_url).unwrap();
            Self {
                key: ed25519_dalek::SigningKey::from_bytes(&[seed; 32]),
                cred: vec![seed; 16],
                count: 0,
                rp_id,
                origin,
            }
        }

        fn auth_data(&self, with_key: bool) -> Vec<u8> {
            let mut d = Sha256::digest(self.rp_id.as_bytes()).to_vec();
            d.push(UP | UV | if with_key { AT } else { 0 });
            d.extend(self.count.to_be_bytes());
            if with_key {
                d.extend([0u8; 16]);
                d.extend((self.cred.len() as u16).to_be_bytes());
                d.extend(&self.cred);
                let mut k = vec![0xa4];
                enc_int(&mut k, 1);
                enc_int(&mut k, 1);
                enc_int(&mut k, 3);
                enc_int(&mut k, EDDSA);
                enc_int(&mut k, -1);
                enc_int(&mut k, 6);
                enc_int(&mut k, -2);
                enc_bytes(&mut k, self.key.verifying_key().as_bytes());
                d.extend(k);
            }
            d
        }

        fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
            json!({"type": kind, "challenge": challenge, "origin": self.origin, "crossOrigin": false})
                .to_string()
                .into_bytes()
        }

        pub fn create(&self, options: &Value) -> Value {
            let cd = self.client_data("webauthn.create", options["challenge"].as_str().unwrap());
            let mut att = vec![0xa3];
            enc_text(&mut att, "fmt");
            enc_text(&mut att, "none");
            enc_text(&mut att, "attStmt");
            att.push(0xa0);
            enc_text(&mut att, "authData");
            enc_bytes(&mut att, &self.auth_data(true));
            json!({"id": B64U.encode(&self.cred), "clientDataJSON": B64U.encode(cd),
                   "attestationObject": B64U.encode(att), "name": "Test key"})
        }

        pub fn get(&mut self, options: &Value) -> Value {
            use ed25519_dalek::Signer;
            self.count += 1;
            let cd = self.client_data("webauthn.get", options["challenge"].as_str().unwrap());
            let ad = self.auth_data(false);
            let mut msg = ad.clone();
            msg.extend_from_slice(&Sha256::digest(&cd));
            let sig = self.key.sign(&msg);
            json!({"id": B64U.encode(&self.cred), "clientDataJSON": B64U.encode(cd),
                   "authenticatorData": B64U.encode(ad), "signature": B64U.encode(sig.to_bytes())})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::stand_in::Authenticator;
    use super::*;

    #[test]
    fn cbor_reads_what_authenticators_write() {
        let (v, n) = cbor(&[0xa2, 0x01, 0x02, 0x20, 0x43, 1, 2, 3, 0xff]).unwrap();
        assert_eq!(n, 8);
        assert_eq!(v.int(1), Some(&Cbor::Int(2)));
        assert_eq!(v.int(-1).and_then(Cbor::bytes), Some(&[1u8, 2, 3][..]));
        // Short, indefinite and absurd lengths are refused, not trusted.
        assert!(cbor(&[0x43, 1]).is_err());
        assert!(cbor(&[0x5f]).is_err());
        assert!(cbor(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
        let deep = vec![0x81u8; 20];
        assert!(cbor(&deep).is_err());
    }

    #[test]
    fn a_passkey_signs_in_once_per_challenge_and_only_here() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db"), &[4u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        let a = db::create_account(
            &s,
            "aiko",
            "Aiko",
            Some("a long test password"),
            true,
            false,
        )
        .unwrap()
        .id;
        let url = "https://bf.example";
        let mut key = Authenticator::new(url, 7);
        let o = register_options(&s, &a, url, "Kiln").unwrap();
        assert_eq!(o["rp"]["id"], "bf.example");
        let made = key.create(&o);
        register(&s, &a, url, &made, now_ms()).unwrap();
        // The same answer twice: its challenge is spent.
        assert!(register(&s, &a, url, &made, now_ms()).is_err());
        assert_eq!(count(&s, &a).unwrap(), 1);

        let o = sign_in_options(&s, &a, url).unwrap();
        let ans = key.get(&o);
        verify(&s, &a, url, &ans, now_ms()).unwrap();
        assert!(verify(&s, &a, url, &ans, now_ms()).is_err(), "replayed");

        // Another site's key, or a page on another origin, gets nowhere.
        let mut phish = Authenticator::new("https://bf-example.evil", 7);
        let o = sign_in_options(&s, &a, url).unwrap();
        assert!(verify(&s, &a, url, &phish.get(&o), now_ms()).is_err());
        // A copied key whose counter goes back is refused.
        let o = sign_in_options(&s, &a, url).unwrap();
        key.count = 0;
        let e = verify(&s, &a, url, &key.get(&o), now_ms()).unwrap_err();
        assert!(e.to_string().contains("counter"), "{e}");
        // A wrong signature.
        let o = sign_in_options(&s, &a, url).unwrap();
        key.count = 10;
        let mut bad = key.get(&o);
        let mut sig = B64U.decode(bad["signature"].as_str().unwrap()).unwrap();
        sig[0] ^= 1;
        bad["signature"] = json!(B64U.encode(sig));
        assert!(verify(&s, &a, url, &bad, now_ms()).is_err());
        // An expired challenge.
        let o = sign_in_options(&s, &a, url).unwrap();
        assert!(verify(&s, &a, url, &key.get(&o), now_ms() + 3 * 60_000).is_err());
    }
}
