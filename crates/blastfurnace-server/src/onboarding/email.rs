// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Proving an email address (feature `signin.email`): a code is mailed to
//! it, and typing the code gives a ticket ([`super::Ticket`]).
//!
//! `start` does the same work for every address: it doesn't look for an
//! account, and the mail goes out after the answer, so neither the answer
//! nor how long it takes says whether the address is known here. What the
//! address leads to (accounts, invites) is only in `verify`'s answer.
//!
//! Each start has its own code, tied by a secret (`flow`) to the app that
//! asked, so someone guessing codes for an address can't use up, or try,
//! a code its owner asked for. Codes have eight digits, live ten minutes
//! and allow five tries; an address is sent at most three in 15 minutes
//! and ten a day, whoever asks.

use super::*;
use crate::mail::{clean_email, label_mac, mail_key};
use crate::tuyeres::email::{Email, MailOut};
use crate::tuyeres::same;
use axum::extract::ConnectInfo;
use axum::routing::post;
use rand::Rng;
use std::time::Duration;

pub const CODE_DIGITS: usize = 8;
const CODE_TTL: i64 = 10 * 60_000;
const TRIES: i64 = 5;
/// Codes for one address: in 15 minutes, and in a day.
const PER_ADDRESS: (i64, i64) = (3, 10);
/// Starts from one network in 15 minutes.
const PER_NETWORK: u32 = 10;
/// Codes the whole server mails in an hour.
const PER_SERVER: i64 = 300;

/// Whether the server can mail codes: the email channel is on and has a
/// relay and a from address.
pub fn ready(srv: &crate::Server, s: &Store) -> Result<bool> {
    Ok(channel(srv, s)?.is_some())
}

/// The email channel, when it can send.
pub(super) fn channel(srv: &crate::Server, s: &Store) -> Result<Option<Email>> {
    Ok(crate::tuyeres::email_channel(srv, s)?
        .map(|(e, _)| e)
        .filter(|e| e.0.c("from").contains('@') && !e.0.base.is_empty()))
}

fn code_mac(s: &Store, flow: &str, email: &str, code: &str) -> Result<String> {
    Ok(label_mac(
        &mail_key(s)?,
        "blastfurnace-signin-code-v1",
        flow,
        &format!("{email}\0{code}"),
    ))
}

struct Started {
    flow: String,
    expires_at: i64,
    /// The mail to send; None when mail to the address bounced or was
    /// called spam (the answer is the same).
    mail: Option<(Email, MailOut)>,
}

fn start(srv: &crate::Server, s: &Store, email: &str) -> Result<Started> {
    let chan = channel(srv, s)?.context("not found: this server doesn't sign in by email")?;
    let email = clean_email(email)?;
    tidy(s)?;
    let now = now_ms();
    let sent = |since: i64| -> Result<i64> {
        Ok(s.conn().query_row(
            "SELECT count(*) FROM srv_signin_codes WHERE email = ?1 AND created_at > ?2",
            params![email, now - since],
            |r| r.get(0),
        )?)
    };
    // Counted for every address alike, so this says nothing of accounts.
    ensure!(
        sent(15 * 60_000)? < PER_ADDRESS.0 && sent(86_400_000)? < PER_ADDRESS.1,
        "slow down: that address was sent several codes already; try again later"
    );
    let all: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_signin_codes WHERE created_at > ?1",
        [now - 3_600_000],
        |r| r.get(0),
    )?;
    ensure!(
        all < PER_SERVER,
        "slow down: this server has sent many codes; try again later, or sign in with your password"
    );
    let n: u32 = rand::rngs::OsRng.gen_range(0..100_000_000);
    let code = format!("{n:08}");
    let flow = db::random_token();
    let expires_at = now + CODE_TTL;
    s.conn().execute(
        "INSERT INTO srv_signin_codes(flow, email, code, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![sha(&flow), email, code_mac(s, &flow, &email, &code)?, now, expires_at],
    )?;
    let blocked = matches!(
        invites::suppressed(s, &email)?.as_deref(),
        Some("bounced" | "complained")
    );
    let server = &srv.config.name;
    let from = chan.0.c("from").to_string();
    let domain = from.rsplit('@').next().unwrap_or("").trim_end_matches('>');
    let mail = MailOut {
        from_name: server.clone(),
        to: email,
        subject: format!("Your code for {server}")
            .chars()
            .take(200)
            .collect(),
        text: format!(
            "Your code to sign in to {server} is:\n\n    {} {}\n\n\
             Type it in the app where you asked for it. It works once, for {} minutes.\n\
             Nobody from {server} will ever ask you for this code.\n\n\
             If you didn't ask for it, ignore this mail: nothing happens without the code.\n\n{}\n",
            &code[..4],
            &code[4..],
            CODE_TTL / 60_000,
            srv.config.public_url.trim_end_matches('/'),
        ),
        message_id: format!("<{}@{domain}>", blastfurnace_proto::new_id("mc")),
        reply_to: from.clone(),
        ..Default::default()
    };
    Ok(Started {
        flow,
        expires_at,
        mail: (!blocked).then_some((chan, mail)),
    })
}

/// Sends a code straight away, not through the outbox, so it is never
/// kept in the clear. Three tries; a code doesn't outlive a longer wait.
async fn send(chan: Email, mail: MailOut) {
    for wait in [2, 10, 0] {
        match chan.send_mail(&mail).await {
            Ok(_) => return,
            Err(e) if wait > 0 && e.to_string().starts_with("retry:") => {
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            Err(e) => {
                crate::report!("sign-in mail: {e:#}");
                return;
            }
        }
    }
}

fn verify(srv: &crate::Server, s: &Store, email: &str, code: &str, flow: &str) -> Result<Value> {
    const WRONG: &str = "forbidden: that code is wrong or has expired";
    let email = clean_email(email)?;
    let key = sha(flow.trim());
    // The try is counted before the code is looked at.
    let n = s.conn().execute(
        "UPDATE srv_signin_codes SET attempts = attempts + 1
         WHERE flow = ?1 AND email = ?2 AND used = 0 AND attempts < ?3 AND expires_at > ?4",
        params![key, email, TRIES, now_ms()],
    )?;
    ensure!(n == 1, WRONG);
    let want: String = s.conn().query_row(
        "SELECT code FROM srv_signin_codes WHERE flow = ?1",
        [&key],
        |r| r.get(0),
    )?;
    let typed = blastfurnace_proto::pairing::digits(code);
    let got = code_mac(s, flow.trim(), &email, &typed)?;
    ensure!(
        typed.len() == CODE_DIGITS && same(want.as_bytes(), got.as_bytes()),
        WRONG
    );
    s.conn().execute(
        "UPDATE srv_signin_codes SET used = 1 WHERE flow = ?1",
        [&key],
    )?;
    let (ticket, until) = issue_ticket(s, Some(&email), None, false)?;
    let mut v = ticket_answer(srv, s, &ticket, until)?;
    v["email"] = json!(email);
    Ok(v)
}

#[derive(Deserialize)]
struct StartB {
    email: String,
}

/// Mails a sign-in code; the answer is the same for every address.
async fn r_start(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<StartB>,
) -> ApiResult {
    limit_network(&srv, "email-start", &addr, &h, PER_NETWORK, 15)?;
    let s2 = srv.clone();
    let st = blocking(move || s2.with_store(|s| start(&s2, s, &b.email))).await?;
    if let Some((chan, mail)) = st.mail {
        tokio::spawn(send(chan, mail));
    }
    Ok(Json(
        json!({"sent": true, "flow": st.flow, "digits": CODE_DIGITS, "expires_at": st.expires_at}),
    ))
}

#[derive(Deserialize)]
struct VerifyB {
    email: String,
    code: String,
    flow: String,
}

/// Trades a mailed code for a ticket, and says which accounts and invites the address has.
async fn r_verify(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<VerifyB>,
) -> ApiResult {
    limit_network(&srv, "email-verify", &addr, &h, 30, 15)?;
    Ok(Json(
        blocking(move || srv.with_store(|s| verify(&srv, s, &b.email, &b.code, &b.flow))).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/signin/email", post(r_start))
        .route("/v1/signin/email/verify", post(r_verify))
}
