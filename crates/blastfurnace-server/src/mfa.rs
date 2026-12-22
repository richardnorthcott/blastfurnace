// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A second factor for signing in (feature `signin.mfa`).
//!
//! - **Authenticator app codes** (TOTP, RFC 6238: SHA-1, 30 seconds, six
//!   digits, what every authenticator app reads from an `otpauth://`
//!   link or QR code). Turning it on takes a fresh password and a first
//!   code; a code is good once (the step it was for is remembered), one
//!   step either side of now.
//! - **Recovery codes**: ten, shown once when the second factor is turned
//!   on or the codes renewed, each good once; only their SHA-256 is kept.
//!   They are the way back in with the phone lost, offline.
//! - **Where it's asked for**: signing in with a password (`code` beside
//!   it: 401 `mfa_required` without one) and the fresh sign-in sensitive
//!   admin work needs (`POST /v1/session/reauth {password, code}`). So a
//!   stolen password isn't enough, and admin changes take the second
//!   factor from within the last few minutes (step-up).
//! - **Required for admins** (setting `admin_mfa: required`): an admin
//!   without a second factor can still sign in and turn one on, but
//!   sensitive admin requests answer 403 `mfa_setup_required` until they
//!   do. Admin keys (`bfadm_`), held by a supervisor that can't type a
//!   code, are exempt as from fresh sign-in.
//!
//! Passkeys and security keys (WebAuthn, [`crate::passkey`]) count as the
//! second factor too: `passkey` beside the password instead of `code`.

use crate::{blocking, db, sessions, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_mfa(
    account TEXT PRIMARY KEY,
    secret TEXT,
    pending TEXT,
    on_at INTEGER,
    last_step INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS srv_mfa_recovery(
    account TEXT NOT NULL,
    hash TEXT NOT NULL,
    used_at INTEGER,
    PRIMARY KEY(account, hash)
);
"#;

const STEP_SECS: i64 = 30;
const DIGITS: u32 = 6;
const RECOVERY_CODES: usize = 10;

pub const MFA_REQUIRED: &str =
    "mfa_required: use your passkey, or enter the code from your authenticator app or a recovery code";
pub const SETUP_REQUIRED: &str =
    "mfa_setup_required: admins on this server need a second factor; turn one on first (POST /v1/mfa/totp/start)";

// MARK: codes

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32, without padding (as authenticator apps take it).
pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn unbase32(s: &str) -> Result<Vec<u8>> {
    let mut out = vec![];
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = B32
            .iter()
            .position(|&x| x == c.to_ascii_uppercase())
            .context("not base32")? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

/// The code for a time step (RFC 6238 over RFC 4226, SHA-1).
pub fn totp_at(secret: &[u8], step: i64) -> String {
    let mut m = Hmac::<sha1::Sha1>::new_from_slice(secret).expect("any key length");
    m.update(&(step as u64).to_be_bytes());
    let h = m.finalize().into_bytes();
    let o = (h[19] & 0x0f) as usize;
    let n = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    format!("{:0w$}", n % 10u32.pow(DIGITS), w = DIGITS as usize)
}

fn step_of(ms: i64) -> i64 {
    ms / 1000 / STEP_SECS
}

/// The step a code matches, one step either side of now.
fn matching_step(secret: &[u8], code: &str, now: i64) -> Option<i64> {
    let s = step_of(now);
    (s - 1..=s + 1).find(|&t| {
        let want = totp_at(secret, t);
        // Same length; compared without stopping early.
        want.len() == code.len()
            && want
                .bytes()
                .zip(code.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
    })
}

/// The code an authenticator app shows for a secret at a time (for
/// tests and tools that stand in for the phone).
pub fn code_for(secret: &str, ms: i64) -> Result<String> {
    Ok(totp_at(&unbase32(secret)?, step_of(ms)))
}

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

/// A recovery code as people type it: "7kq2-m9xd-4tpa", lower case, no
/// look-alike letters.
fn recovery_code() -> String {
    const A: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let mut b = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let c: String = b.iter().map(|x| A[*x as usize % A.len()] as char).collect();
    format!("{}-{}-{}", &c[0..4], &c[4..8], &c[8..12])
}

fn normal(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

// MARK: state

/// Whether the account has a second factor on: an authenticator app or a
/// passkey.
pub fn enabled(s: &Store, account: &str) -> Result<bool> {
    Ok(totp_on(s, account)? || crate::passkey::count(s, account)? > 0)
}

/// Whether the account has an authenticator app on.
pub fn totp_on(s: &Store, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_mfa WHERE account = ?1 AND on_at IS NOT NULL",
            [account],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether admins must have one (`admin_mfa`, optional unless set).
pub fn required_for_admins(s: &Store) -> bool {
    crate::admin::saved(s)
        .get("admin_mfa")
        .and_then(Value::as_str)
        == Some("required")
}

/// Whether this account has to turn a second factor on before sensitive
/// admin work.
pub fn needs_setup(s: &Store, account: &str) -> Result<bool> {
    Ok(required_for_admins(s) && db::is_admin(s, account)? && !enabled(s, account)?)
}

/// Checks a code for an account with a second factor: an authenticator
/// code (each good once) or a recovery code (each good once).
pub fn check(s: &Store, account: &str, code: &str, now: i64) -> Result<bool> {
    let code = normal(code);
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT secret, last_step FROM srv_mfa WHERE account = ?1 AND on_at IS NOT NULL",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((secret, last)) = row else {
        return Ok(false);
    };
    if code.len() == DIGITS as usize && code.bytes().all(|b| b.is_ascii_digit()) {
        let Some(step) = matching_step(&unbase32(&secret)?, &code, now) else {
            return Ok(false);
        };
        // A code seen once (or an older one) doesn't work again.
        let n = s.conn().execute(
            "UPDATE srv_mfa SET last_step = ?2 WHERE account = ?1 AND last_step < ?2",
            params![account, step],
        )?;
        return Ok(n == 1 && step > last);
    }
    let n = s.conn().execute(
        "UPDATE srv_mfa_recovery SET used_at = ?3 WHERE account = ?1 AND hash = ?2 AND used_at IS NULL",
        params![account, sha(&code), now],
    )?;
    if n == 1 {
        db::audit(
            s,
            account,
            "mfa_recovery_used",
            &format!("{} left", recovery_left(s, account)?),
        )?;
    }
    Ok(n == 1)
}

/// The second factor given with a password.
#[derive(Default, Clone, Copy)]
pub struct Proof<'a> {
    pub code: Option<&'a str>,
    /// A passkey's answer to `navigator.credentials.get`.
    pub passkey: Option<&'a Value>,
    /// The server's `public_url`, which passkeys are bound to.
    pub public_url: &'a str,
}

/// For a password sign-in or a fresh sign-in: nothing to do without a
/// second factor; with one, a passkey's answer or a code must be given and
/// right.
pub fn verify_for(s: &Store, account: &str, p: Proof, what: &str) -> Result<()> {
    if !enabled(s, account)? {
        return Ok(());
    }
    if let Some(pk) = p.passkey.filter(|v| v.is_object()) {
        return crate::passkey::verify(s, account, p.public_url, pk, now_ms()).inspect_err(|_| {
            let _ = db::audit(s, account, "mfa_failed", &format!("{what} (passkey)"));
        });
    }
    let Some(code) = p.code.filter(|c| !c.trim().is_empty()) else {
        bail!("{MFA_REQUIRED}");
    };
    if !check(s, account, code, now_ms())? {
        db::audit(s, account, "mfa_failed", what)?;
        bail!("invalid: that code is wrong or was used already");
    }
    Ok(())
}

fn recovery_left(s: &Store, account: &str) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM srv_mfa_recovery WHERE account = ?1 AND used_at IS NULL",
        [account],
        |r| r.get(0),
    )?)
}

fn new_recovery(s: &Store, account: &str) -> Result<Vec<String>> {
    s.conn()
        .execute("DELETE FROM srv_mfa_recovery WHERE account = ?1", [account])?;
    let codes: Vec<String> = (0..RECOVERY_CODES).map(|_| recovery_code()).collect();
    for c in &codes {
        s.conn().execute(
            "INSERT INTO srv_mfa_recovery(account, hash) VALUES (?1, ?2)",
            params![account, sha(c)],
        )?;
    }
    Ok(codes)
}

pub fn status(s: &Store, account: &str) -> Result<Value> {
    let on_at: Option<i64> = s
        .conn()
        .query_row(
            "SELECT on_at FROM srv_mfa WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(json!({
        "totp": on_at.is_some(),
        "passkeys": crate::passkey::count(s, account)?,
        "on_at": on_at,
        "recovery_left": recovery_left(s, account)?,
        "required": required_for_admins(s) && db::is_admin(s, account)?,
    }))
}

/// Starts turning the authenticator app on: a new secret, not yet in use.
pub fn start(s: &Store, account: &str, server: &str) -> Result<Value> {
    let mut key = [0u8; 20];
    rand::rngs::OsRng.fill_bytes(&mut key);
    let secret = base32(&key);
    s.conn().execute(
        "INSERT INTO srv_mfa(account, pending) VALUES (?1, ?2)
         ON CONFLICT(account) DO UPDATE SET pending = excluded.pending",
        params![account, secret],
    )?;
    let handle = s.account(account)?.context("no such account")?.handle;
    let label = |t: &str| {
        t.chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c.to_string(),
                c => format!("%{:02X}", c as u32 & 0xff),
            })
            .collect::<String>()
    };
    let issuer = label(if server.is_empty() {
        "Blastfurnace"
    } else {
        server
    });
    Ok(json!({
        "secret": secret,
        "uri": format!("otpauth://totp/{issuer}:{}?secret={secret}&issuer={issuer}&digits={DIGITS}&period={STEP_SECS}", label(&handle)),
    }))
}

/// Finishes turning it on with a first code: answers the recovery codes,
/// once.
pub fn confirm(s: &Store, account: &str, code: &str, now: i64) -> Result<Value> {
    let pending: Option<String> = s
        .conn()
        .query_row(
            "SELECT pending FROM srv_mfa WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let pending = pending.context("invalid: start first (POST /v1/mfa/totp/start)")?;
    let step = matching_step(&unbase32(&pending)?, &normal(code), now)
        .context("invalid: that code doesn't match; check the time on the phone")?;
    let tx = s.conn().unchecked_transaction()?;
    s.conn().execute(
        "UPDATE srv_mfa SET secret = pending, pending = NULL, on_at = ?2, last_step = ?3 WHERE account = ?1",
        params![account, now, step],
    )?;
    let codes = new_recovery(s, account)?;
    db::audit(s, account, "mfa_on", "authenticator app")?;
    tx.commit()?;
    Ok(json!({"ok": true, "recovery_codes": codes}))
}

/// Turns it off, with a code; refused where admins must have one.
pub fn turn_off(s: &Store, account: &str, code: &str) -> Result<Value> {
    ensure!(
        crate::passkey::count(s, account)? > 0
            || !(required_for_admins(s) && db::is_admin(s, account)?),
        "forbidden: admins on this server need a second factor"
    );
    ensure!(totp_on(s, account)?, "invalid: no authenticator app is on");
    verify_for(
        s,
        account,
        Proof {
            code: Some(code),
            ..Default::default()
        },
        "turning the authenticator app off",
    )?;
    s.conn()
        .execute("DELETE FROM srv_mfa WHERE account = ?1", [account])?;
    s.conn()
        .execute("DELETE FROM srv_mfa_recovery WHERE account = ?1", [account])?;
    db::audit(s, account, "mfa_off", "")?;
    Ok(json!({"ok": true}))
}

// MARK: HTTP

/// The signed-in person of a session (not an admin key or other token),
/// with a password typed in the last few minutes.
pub(crate) async fn fresh_person(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = crate::auth(srv, h).await?;
    let token = crate::bearer(h).unwrap_or_default();
    if sessions::prefixed(&token) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: a person signs in to change their second factor".into(),
        ));
    }
    sessions::require_fresh(srv, h).await?;
    Ok(a.account)
}

async fn get_status(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = crate::auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| status(s, &a.account))).await?,
    ))
}

async fn totp_start(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let who = fresh_person(&srv, &h).await?;
    let name = srv.config.name.clone();
    Ok(Json(
        blocking(move || srv.with_store(|s| start(s, &who, &name))).await?,
    ))
}

#[derive(Deserialize)]
struct CodeB {
    code: String,
}

async fn totp_confirm(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<CodeB>,
) -> ApiResult {
    let who = fresh_person(&srv, &h).await?;
    if !srv.rate_ok("password", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    Ok(Json(
        blocking(move || srv.with_store(|s| confirm(s, &who, &b.code, now_ms()))).await?,
    ))
}

async fn recovery_renew(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let who = fresh_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(enabled(s, &who)?, "invalid: turn a second factor on first");
                let codes = new_recovery(s, &who)?;
                db::audit(s, &who, "mfa_recovery_renewed", "")?;
                Ok(json!({"recovery_codes": codes}))
            })
        })
        .await?,
    ))
}

async fn off(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<CodeB>,
) -> ApiResult {
    let who = fresh_person(&srv, &h).await?;
    if !srv.rate_ok("password", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    Ok(Json(
        blocking(move || srv.with_store(|s| turn_off(s, &who, &b.code))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/mfa", get(get_status))
        .route("/v1/mfa/totp/start", post(totp_start))
        .route("/v1/mfa/totp/confirm", post(totp_confirm))
        .route("/v1/mfa/recovery", post(recovery_renew))
        .route("/v1/mfa/off", post(off))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238's SHA-1 test vectors (eight digits there; the last six
    /// are the same code at six digits).
    #[test]
    fn totp_matches_the_rfc() {
        let key = b"12345678901234567890";
        for (t, want) in [
            (59i64, "94287082"),
            (1111111109, "07081804"),
            (1234567890, "89005924"),
            (2000000000, "69279037"),
        ] {
            assert_eq!(totp_at(key, t / 30), want[2..]);
        }
        assert_eq!(unbase32(&base32(key)).unwrap(), key);
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
    }

    #[test]
    fn codes_work_once_and_recovery_codes_too() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("t.db"), &[3u8; 32]).unwrap();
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
        assert!(!enabled(&s, &a).unwrap());
        verify_for(&s, &a, Proof::default(), "t").unwrap();
        let st = start(&s, &a, "Kiln Works").unwrap();
        assert!(st["uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/Kiln%20Works:aiko?secret="));
        let key = unbase32(st["secret"].as_str().unwrap()).unwrap();
        let t0 = 1_800_000_000_000i64;
        let wrong = if totp_at(&key, step_of(t0)) == "000000" {
            "111111"
        } else {
            "000000"
        };
        assert!(confirm(&s, &a, wrong, t0).is_err());
        let codes = confirm(&s, &a, &totp_at(&key, step_of(t0)), t0).unwrap()["recovery_codes"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(codes.len(), 10);
        assert!(enabled(&s, &a).unwrap());
        // The code used to turn it on doesn't sign in.
        assert!(!check(&s, &a, &totp_at(&key, step_of(t0)), t0).unwrap());
        let next = t0 + 30_000;
        assert!(check(&s, &a, &totp_at(&key, step_of(next)), next).unwrap());
        assert!(!check(&s, &a, &totp_at(&key, step_of(next)), next).unwrap());
        // Too far off.
        let later = next + 5 * 60_000;
        assert!(!check(&s, &a, &totp_at(&key, step_of(later) - 3), later).unwrap());
        // A recovery code, typed in capitals with spaces, works once.
        let rc = codes[0]
            .as_str()
            .unwrap()
            .to_uppercase()
            .replace('-', " - ");
        assert!(check(&s, &a, &rc, later).unwrap());
        assert!(!check(&s, &a, &rc, later).unwrap());
        assert_eq!(status(&s, &a).unwrap()["recovery_left"], 9);
        let e = verify_for(&s, &a, Proof::default(), "t").unwrap_err();
        assert!(e.to_string().starts_with("mfa_required"));
        // Required for admins: can't be turned off then.
        let mut set = crate::admin::saved(&s);
        set.insert("admin_mfa".into(), json!("required"));
        s.meta_set("admin_settings", &Value::Object(set).to_string())
            .unwrap();
        if required_for_admins(&s) {
            assert!(turn_off(&s, &a, codes[1].as_str().unwrap()).is_err());
        }
    }
}
