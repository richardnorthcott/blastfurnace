// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pairing (feature `pairing`): a device that is signed in lets a new one
//! into the same account. The server only carries messages: what keeps it
//! honest is in [`blastfurnace_proto::pairing`] (the number both devices
//! show covers both keys; the old device signs the approval).
//!
//! States: `waiting` (a code, nobody yet) → `claimed` (a new device gave
//! its key) → `answered` (and its nonce) → `ready` (the old device opened
//! its commitment; both can show the number) → `approved` → `done` (the
//! new device has its session), or `rejected`.
//!
//! A code has 50 random bits, works once, for five minutes, and is kept
//! hashed. The first to type it has it: anyone else who tries is refused,
//! so a stolen code shows up as a pairing that doesn't work, and the
//! person never approves a number their new device doesn't show.

use super::*;
use axum::extract::{ConnectInfo, Path};
use axum::routing::{get, post};
use blastfurnace_proto::pairing::{self as pair, Approval, CODE_ALPHABET, CODE_LEN};
use blastfurnace_proto::{new_id, PublicDeviceKey};
use rand::Rng;

pub const MINUTES: i64 = 5;
/// Codes one network may try in 15 minutes, and everyone in 10.
const CLAIMS: u32 = 10;
const ALL_CLAIMS: u32 = 1000;

struct Row {
    id: String,
    account: String,
    old_device: String,
    commitment: String,
    state: String,
    new_public: Option<String>,
    new_name: Option<String>,
    new_nonce: Option<String>,
    old_nonce: Option<String>,
    approval: Option<String>,
    expires_at: i64,
}

fn find(s: &Store, col: &str, id: &str, v: &str) -> Result<Option<Row>> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT id, account, old_device, commitment, state, new_public, new_name, new_nonce, old_nonce, approval, expires_at
                 FROM srv_pairs WHERE id = ?1 AND {col} = ?2"
            ),
            [id, v],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    account: r.get(1)?,
                    old_device: r.get(2)?,
                    commitment: r.get(3)?,
                    state: r.get(4)?,
                    new_public: r.get(5)?,
                    new_name: r.get(6)?,
                    new_nonce: r.get(7)?,
                    old_nonce: r.get(8)?,
                    approval: r.get(9)?,
                    expires_at: r.get(10)?,
                })
            },
        )
        .optional()?)
}

impl Row {
    fn state(&self) -> &str {
        match self.state.as_str() {
            "done" | "rejected" => &self.state,
            _ if self.expires_at <= now_ms() => "expired",
            st => st,
        }
    }

    fn must_be(&self, state: &str) -> Result<()> {
        let now = self.state();
        ensure!(
            now == state,
            match now {
                "expired" => "forbidden: that pairing has expired; start again",
                "rejected" => "forbidden: that pairing was rejected",
                "done" | "approved" => "invalid: that pairing is finished",
                _ => "invalid: the other device isn't ready yet",
            }
        );
        Ok(())
    }
}

/// Moves a pairing on, unless something else did first.
fn step(s: &Store, r: &Row, to: &str, col: &str, v: &str) -> Result<()> {
    let n = s.conn().execute(
        &format!("UPDATE srv_pairs SET state = ?3, {col} = ?4 WHERE id = ?1 AND state = ?2"),
        params![r.id, r.state, to, v],
    )?;
    ensure!(n == 1, "invalid: that pairing has moved on");
    Ok(())
}

/// The old device's pairing; the same answer for no such pairing and
/// someone else's.
fn mine(s: &Store, a: &Authed, id: &str) -> Result<Row> {
    find(s, "old_device", id, &a.device)?
        .filter(|r| r.account == a.account)
        .context("not found: no such pairing")
}

/// The new device's pairing, by the secret its claim was answered with.
fn claimed(s: &Store, id: &str, claim: &str) -> Result<Row> {
    find(s, "claim", id, &sha(claim.trim()))?.context("not found: no such pairing")
}

#[derive(Deserialize)]
struct StartB {
    commitment: String,
}

fn start(s: &Store, a: &Authed, b: &StartB) -> Result<Value> {
    tidy(s)?;
    ensure!(
        blastfurnace_proto::unb64(&b.commitment).is_ok_and(|c| c.len() == 32),
        "invalid: bad commitment"
    );
    // One at a time on each device.
    s.conn().execute(
        "UPDATE srv_pairs SET state = 'rejected' WHERE old_device = ?1 AND state NOT IN ('done', 'rejected', 'approved')",
        [&a.device],
    )?;
    let mut rng = rand::rngs::OsRng;
    let code: String = (0..CODE_LEN)
        .map(|_| CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())] as char)
        .collect();
    let (id, now) = (new_id("pr"), now_ms());
    let until = now + MINUTES * 60_000;
    s.conn().execute(
        "INSERT INTO srv_pairs(id, code, account, old_device, commitment, state, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, 'waiting', ?6, ?7)",
        params![id, sha(&code), a.account, a.device, b.commitment, now, until],
    )?;
    db::audit(s, &a.account, "pair_started", &id)?;
    Ok(json!({"pair": id, "code": pair::show_code(&code), "expires_at": until}))
}

#[derive(Deserialize)]
struct DeviceB {
    public: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ClaimB {
    code: String,
    device: DeviceB,
}

fn claim(s: &Store, b: &ClaimB) -> Result<Value> {
    let pk = PublicDeviceKey::from_b64(&b.device.public).context("invalid: bad device key")?;
    let secret = db::random_token();
    let code = sha(&pair::clean_code(&b.code));
    let name = crate::desk::clip(&b.device.name.replace(|c: char| c.is_control(), " "), 80);
    // In one statement, so only one claim can win.
    let n = s.conn().execute(
        "UPDATE srv_pairs SET state = 'claimed', claim = ?2, new_public = ?3, new_name = ?4
         WHERE code = ?1 AND state = 'waiting' AND expires_at > ?5",
        params![code, sha(&secret), pk.to_b64(), name, now_ms()],
    )?;
    ensure!(n == 1, "forbidden: that code is wrong or has expired");
    let id: String =
        s.conn()
            .query_row("SELECT id FROM srv_pairs WHERE code = ?1", [&code], |r| {
                r.get(0)
            })?;
    let r = claimed(s, &id, &secret)?;
    let old = s
        .device(&r.old_device)?
        .context("not found: no such pairing")?;
    let a = s
        .account(&r.account)?
        .context("not found: no such pairing")?;
    db::audit(
        s,
        &r.account,
        "pair_claimed",
        &format!("{id} by device {}", pk.id()),
    )?;
    Ok(
        json!({"pair": id, "claim": secret, "commitment": r.commitment, "old_public": old.public,
        "account": {"id": a.id, "handle": a.handle, "name": a.name}, "expires_at": r.expires_at}),
    )
}

#[derive(Deserialize)]
struct NonceB {
    #[serde(default)]
    pair: String,
    #[serde(default)]
    claim: String,
    nonce: String,
}

fn check_nonce(n: &str) -> Result<()> {
    ensure!(
        blastfurnace_proto::unb64(n).is_ok_and(|v| v.len() == 32),
        "invalid: a pairing nonce is 32 bytes"
    );
    Ok(())
}

fn reveal(s: &Store, a: &Authed, id: &str, nonce: &str) -> Result<()> {
    check_nonce(nonce)?;
    let r = mine(s, a, id)?;
    r.must_be("answered")?;
    let old = old_key(s, &r)?;
    ensure!(
        pair::commitment(&old, nonce)? == r.commitment,
        "invalid: that isn't the nonce this pairing started with"
    );
    step(s, &r, "ready", "old_nonce", nonce)
}

/// The old device's key, while it is still signed in.
fn old_key(s: &Store, r: &Row) -> Result<PublicDeviceKey> {
    let d = s
        .device(&r.old_device)?
        .filter(|d| !d.revoked)
        .context("forbidden: the device that started this was signed out")?;
    PublicDeviceKey::from_b64(&d.public)
}

#[derive(Deserialize)]
struct DecideB {
    /// False turns the new device away.
    approve: bool,
    #[serde(default)]
    approval: Option<Approval>,
    #[serde(default)]
    sig: Option<String>,
}

fn decide(s: &Store, a: &Authed, id: &str, b: &DecideB) -> Result<Value> {
    let r = mine(s, a, id)?;
    if !b.approve {
        ensure!(
            !matches!(r.state(), "done" | "approved"),
            "invalid: that pairing is finished; sign the device out instead"
        );
        s.conn().execute(
            "UPDATE srv_pairs SET state = 'rejected' WHERE id = ?1",
            [id],
        )?;
        db::audit(s, &a.account, "pair_rejected", id)?;
        return Ok(json!({"pair": id, "state": "rejected"}));
    }
    r.must_be("ready")?;
    // A session alone isn't enough: the old device's key signs which key
    // it lets in, after a person compared the number.
    let (ap, sig) = b
        .approval
        .as_ref()
        .zip(b.sig.as_deref())
        .context("forbidden: an approval is signed by the device that started the pairing")?;
    let old = old_key(s, &r)?;
    let new = PublicDeviceKey::from_b64(r.new_public.as_deref().unwrap_or(""))?;
    let number = pair::number(
        &r.id,
        &old,
        &new,
        r.old_nonce.as_deref().unwrap_or(""),
        r.new_nonce.as_deref().unwrap_or(""),
    )?;
    ap.verify(&old, sig)?;
    ensure!(
        ap.pair == r.id
            && ap.account == r.account
            && ap.device == new.to_b64()
            && ap.number == number
            && (ap.ts - now_ms()).abs() < 10 * 60_000,
        "forbidden: that approval is for something else"
    );
    let tx = s.conn().unchecked_transaction()?;
    step(
        s,
        &r,
        "approved",
        "approval",
        &json!({"approval": ap, "sig": sig}).to_string(),
    )?;
    let device = db::register_device(
        s,
        &r.account,
        &new.to_b64(),
        r.new_name.as_deref().unwrap_or(""),
    )?;
    db::audit(
        s,
        &r.account,
        "pair_approved",
        &format!("{id} device {device} by {}", r.old_device),
    )?;
    tx.commit()?;
    Ok(json!({"pair": id, "state": "approved", "device": device}))
}

/// What the old device sees.
fn old_view(r: &Row) -> Value {
    let mut v = json!({"pair": r.id, "state": r.state(), "expires_at": r.expires_at});
    if let Some(p) = &r.new_public {
        v["new_public"] = json!(p);
        v["new_name"] = json!(r.new_name);
        v["new_nonce"] = json!(r.new_nonce);
    }
    v
}

#[derive(Deserialize)]
struct StatusB {
    pair: String,
    claim: String,
}

/// What the new device sees; its session, once, after the approval.
fn new_view(s: &Store, r: &Row, kind: crate::sessions::Kind) -> Result<Value> {
    let mut v = json!({"pair": r.id, "state": r.state(), "expires_at": r.expires_at});
    if let Some(n) = &r.old_nonce {
        v["old_nonce"] = json!(n);
    }
    if r.state() == "approved" {
        let new = PublicDeviceKey::from_b64(r.new_public.as_deref().unwrap_or(""))?;
        let live = s.device(&new.id())?.is_some_and(|d| !d.revoked) && {
            let off: bool = s.conn().query_row(
                "SELECT disabled FROM srv_accounts WHERE id = ?1",
                [&r.account],
                |x| x.get(0),
            )?;
            !off
        };
        ensure!(live, "forbidden: that device was signed out");
        let tx = s.conn().unchecked_transaction()?;
        let n = s.conn().execute(
            "UPDATE srv_pairs SET state = 'done' WHERE id = ?1 AND state = 'approved'",
            [&r.id],
        )?;
        ensure!(n == 1, "invalid: that pairing is finished");
        let agent = s.account(&r.account)?.is_some_and(|a| a.agent);
        let kind = if agent {
            crate::sessions::Kind::Agent
        } else {
            kind
        };
        // No password was typed: not fresh for sensitive admin requests.
        let token = crate::sessions::issue(s, &r.account, &new.id(), kind, false)?;
        let account = s.account(&r.account)?.context("account vanished")?;
        db::audit(
            s,
            &r.account,
            "login",
            &format!("device {} paired ({})", new.id(), r.id),
        )?;
        tx.commit()?;
        let signed: Value = serde_json::from_str(r.approval.as_deref().unwrap_or("null"))?;
        v["state"] = json!("done");
        v["approval"] = signed["approval"].clone();
        v["sig"] = signed["sig"].clone();
        v["session"] = json!({"token": token, "account": account, "device": new.id(),
            "admin": db::is_admin(s, &r.account)?});
    }
    Ok(v)
}

// MARK: HTTP

/// Starts pairing a new device from this one: a code to type or scan there.
async fn r_start(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<StartB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    limit(&srv, "pair-start", &a.account, 20, 10)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| start(s, &a, &b))).await?,
    ))
}

/// How a pairing this device started stands.
async fn r_get(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(old_view(&mine(s, &a, &id)?)))).await?,
    ))
}

/// Opens the commitment, once the new device has sent its nonce.
async fn r_reveal(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<NonceB>,
) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                reveal(s, &a, &id, &b.nonce)?;
                Ok(old_view(&mine(s, &a, &id)?))
            })
        })
        .await?,
    ))
}

/// Lets the new device in (signed by this one), or turns it away.
async fn r_decide(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<DecideB>,
) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| decide(s, &a, &id, &b))).await?;
    srv.notify();
    Ok(Json(v))
}

/// Takes a pairing code with a new device's own key.
async fn r_claim(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<ClaimB>,
) -> ApiResult {
    limit_network(&srv, "pair-claim", &addr, &h, CLAIMS, 15)?;
    limit(&srv, "pair-claim", "all", ALL_CLAIMS, 10)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| claim(s, &b))).await?,
    ))
}

/// The new device's nonce, sent after it has the commitment.
async fn r_nonce(State(srv): State<Shared>, Json(b): Json<NonceB>) -> ApiResult {
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                check_nonce(&b.nonce)?;
                let r = claimed(s, &b.pair, &b.claim)?;
                r.must_be("claimed")?;
                step(s, &r, "answered", "new_nonce", &b.nonce)?;
                Ok(json!({"pair": r.id, "state": "answered"}))
            })
        })
        .await?,
    ))
}

/// How the pairing stands for the new device; its session once approved.
async fn r_status(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<StatusB>) -> ApiResult {
    let kind = crate::sessions::Kind::of_request(&h, false);
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let r = claimed(s, &b.pair, &b.claim)?;
                new_view(s, &r, kind)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/pair", post(r_start))
        .route("/v1/pair/{id}", get(r_get))
        .route("/v1/pair/{id}/reveal", post(r_reveal))
        .route("/v1/pair/{id}/decide", post(r_decide))
        .route("/v1/signin/pair", post(r_claim))
        .route("/v1/signin/pair/nonce", post(r_nonce))
        .route("/v1/signin/pair/status", post(r_status))
}
