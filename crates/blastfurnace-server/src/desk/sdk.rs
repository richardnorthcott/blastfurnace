// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Counter's public API for customers' apps (feature `counter.sdk`).
//!
//! Customers have no accounts. Two kinds of token stand in:
//!
//! - **A ticket token** comes back when a ticket is opened (and is in the
//!   ticket's link, `/desk/{slug}#t=<token>`). It reads that ticket and adds
//!   to it, and nothing else.
//! - **A customer token** proves an email address: ask for a link with
//!   `POST …/link {email}`, and the desk mails one (`/desk/{slug}#c=<token>`)
//!   that works for 30 days. It lists that address's tickets in this desk,
//!   each with its ticket token, and makes votes count once per person.
//!
//! Both go in a header (`X-Counter-Token`, `X-Counter-Customer`), or the
//! request, never a cookie. Every write needs a proof-of-work stamp.

use super::{
    check_pow, desk_by_slug, ip_key, limit, open_ticket_as, pow_key, valid_email, DeskConfig,
    NewTicket,
};
use crate::{blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::HeaderMap;
use axum::Json;
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use std::net::SocketAddr;

/// How long a customer token works.
const CUSTOMER_TTL: i64 = 30 * 86_400_000;
const ID_LEN: usize = 16;
const MAC_LEN: usize = 24;

fn mac(s: &Store, id: &str, space: &str, email: &str) -> Result<String> {
    let mut m = Hmac::<Sha256>::new_from_slice(&pow_key(s)?)?;
    m.update(format!("blastfurnace-counter-customer-v1\0{id}\0{space}\0{email}").as_bytes());
    Ok(hex::encode(m.finalize().into_bytes())[..MAC_LEN].to_string())
}

/// A customer token for an address at a desk: a stored id (so it can be
/// revoked and expires) and an HMAC over the id, desk and address.
pub fn issue_customer(s: &Store, space: &str, email: &str) -> Result<String> {
    let id: String = db::random_token()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(ID_LEN)
        .collect::<String>()
        .to_ascii_lowercase();
    ensure!(id.len() == ID_LEN, "couldn't make a token");
    let now = now_ms();
    s.conn().execute(
        "DELETE FROM srv_desk_customers WHERE expires_at < ?1",
        [now],
    )?;
    s.conn().execute(
        "INSERT INTO srv_desk_customers(id, space, email, expires_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, space, email, now + CUSTOMER_TTL, now],
    )?;
    Ok(format!("{id}{}", mac(s, &id, space, email)?))
}

/// The address a customer token proves, if it's good for this desk.
pub fn check_customer(s: &Store, space: &str, token: &str) -> Result<Option<String>> {
    let token = token.trim().to_ascii_lowercase();
    if token.len() != ID_LEN + MAC_LEN || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(None);
    }
    let (id, m) = token.split_at(ID_LEN);
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT email, expires_at FROM srv_desk_customers WHERE id = ?1 AND space = ?2",
            params![id, space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((email, exp)) = row else {
        return Ok(None);
    };
    let want = mac(s, id, space, &email)?;
    if exp < now_ms() || !crate::tuyeres::same(want.as_bytes(), m.as_bytes()) {
        return Ok(None);
    }
    Ok(Some(email))
}

fn customer_header(h: &HeaderMap) -> String {
    h.get("x-counter-customer")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// The link a customer follows, with a token in the fragment (never sent
/// to servers).
pub fn follow_url(base: &str, slug: &str, key: &str, token: &str) -> String {
    format!("{}/desk/{slug}#{key}={token}", base.trim_end_matches('/'))
}

// MARK: Tickets

#[derive(Deserialize)]
pub struct PubNewTicket {
    #[serde(flatten)]
    pub t: NewTicket,
    /// Ask for it on The Forecourt too.
    #[serde(default)]
    pub public: bool,
}

/// Opens a ticket from the page, the widget or an app.
pub async fn pub_new_ticket(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(b): Json<PubNewTicket>,
) -> ApiResult {
    new_ticket(srv, addr, h, slug, b, false).await
}

/// Starts a Forecourt topic: a ticket the customer asks to have public.
pub async fn pub_forum_post(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(mut b): Json<PubNewTicket>,
) -> ApiResult {
    b.public = true;
    new_ticket(srv, addr, h, slug, b, true).await
}

async fn new_ticket(
    srv: Shared,
    addr: SocketAddr,
    h: HeaderMap,
    slug: String,
    b: PubNewTicket,
    forum: bool,
) -> ApiResult {
    let ip = ip_key(&addr, &h);
    limit(&format!("w:{ip}"), 10, 3_600_000)?;
    limit(
        &format!("e:{}", b.t.email.trim().to_lowercase()),
        20,
        86_400_000,
    )?;
    if !b.t.website.is_empty() {
        // Look accepted, keep nothing.
        return Ok(Json(json!({ "number": 0, "token": "" })));
    }
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let (space, c) = desk_by_slug(s, &slug)?;
            let posting = if c.forum {
                c.forum_posting.as_str()
            } else {
                "off"
            };
            if forum {
                ensure!(
                    posting != "off",
                    "forbidden: this Counter doesn't take new Forecourt topics"
                );
                ensure!(
                    matches!(b.t.kind.as_str(), "question" | "suggestion"),
                    "invalid: a Forecourt topic is a question or a suggestion"
                );
            }
            check_pow(s, &slug, &b.t.stamp, &b.t.nonce, c.pow_bits)?;
            let wants = b.public && posting != "off";
            let source = if forum { "forum" } else { "web" };
            let r = open_ticket_as(&s2, s, &space, &b.t, "the web", source, wants)?;
            let public = wants && posting == "open";
            if public {
                s.conn().execute(
                    "UPDATE srv_tickets SET public = 1 WHERE id = ?1",
                    [r["ticket"].as_str().unwrap_or("")],
                )?;
            }
            db::audit(
                s,
                "public",
                "ticket_opened",
                &format!("#{} from {ip}", r["number"]),
            )?;
            let token = r["token"].as_str().unwrap_or("");
            Ok(json!({
                "number": r["number"], "token": token, "public": public, "review": wants && !public,
                "follow": follow_url(&s2.config.public_url, &slug, "t", token),
            }))
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(r))
}

// MARK: Customers

#[derive(Deserialize)]
pub struct LinkReq {
    pub email: String,
    #[serde(default)]
    pub stamp: String,
    #[serde(default)]
    pub nonce: String,
}

/// Mails a customer a link to all their tickets at this desk. Answers the
/// same whether or not the address has any, so it tells nobody which do.
pub async fn pub_link(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(b): Json<LinkReq>,
) -> ApiResult {
    let ip = ip_key(&addr, &h);
    limit(&format!("w:{ip}"), 10, 3_600_000)?;
    let email = b.email.trim().to_lowercase();
    limit(&format!("l:{email}"), 5, 3_600_000)?;
    let s2 = srv.clone();
    let r = blocking(move || {
        ensure!(valid_email(&email), "give the email address you wrote from");
        s2.with_store(|s| {
            let (space, c) = desk_by_slug(s, &slug)?;
            check_pow(s, &slug, &b.stamp, &b.nonce, c.pow_bits)?;
            let has: bool = s.conn().query_row(
                "SELECT EXISTS(SELECT 1 FROM srv_tickets WHERE space = ?1 AND email = ?2)",
                params![space, email],
                |r| r.get(0),
            )?;
            if has {
                let token = issue_customer(s, &space, &email)?;
                let url = follow_url(&s2.config.public_url, &slug, "c", &token);
                send_link(&s2, s, &slug, &space, &c, &email, &url)?;
            }
            Ok(json!({ "ok": true, "sent_if_known": email }))
        })
    })
    .await?;
    crate::mail::wake();
    Ok(Json(r))
}

/// Sends the link: through the desk's notify address (Syrup turns it into
/// mail) or project mail.
fn send_link(
    srv: &crate::Server,
    s: &Store,
    slug: &str,
    space: &str,
    c: &DeskConfig,
    email: &str,
    url: &str,
) -> Result<()> {
    if !c.notify_url.is_empty() {
        super::notify(
            s,
            c,
            json!({ "event": "customer_link", "to": email, "link": url }),
        );
        return Ok(());
    }
    let text = format!(
        "Here is the link to your tickets at {}:\n\n{url}\n\nIt works for 30 days. If you didn't ask for it, you can ignore this message.",
        c.name
    );
    super::inbox::send(
        srv,
        s,
        space,
        slug,
        None,
        email,
        &c.name,
        &format!("Your tickets at {}", c.name),
        &text,
        None,
        "counter_link",
    )
    .context("invalid: this Counter can't send mail; follow each ticket by its own link")?;
    Ok(())
}

/// A customer's tickets at this desk, newest first, each with its token.
pub async fn pub_mine(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
) -> ApiResult {
    limit(&format!("r:{}", ip_key(&addr, &h)), 120, 60_000)?;
    let token = customer_header(&h);
    let r = blocking(move || {
        srv.with_store(|s| {
            let (space, _) = desk_by_slug(s, &slug)?;
            let email = check_customer(s, &space, &token)?
                .context("unauthorized: that link has expired or isn't for this desk; ask for a new one")?;
            let mut q = s.conn().prepare(
                "SELECT number, subject, status, kind, created_at, updated_at, id, public FROM srv_tickets
                 WHERE space = ?1 AND email = ?2 ORDER BY created_at DESC LIMIT 200",
            )?;
            let mut v: Vec<Value> = q
                .query_map(params![space, email], |r| {
                    Ok(json!({ "number": r.get::<_, i64>(0)?, "subject": r.get::<_, String>(1)?, "status": r.get::<_, String>(2)?,
                               "kind": r.get::<_, String>(3)?, "created_at": r.get::<_, i64>(4)?, "updated_at": r.get::<_, i64>(5)?,
                               "token": r.get::<_, String>(6)?, "public": r.get::<_, bool>(7)? }))
                })?
                .collect::<Result<_, _>>()?;
            // Each ticket's token is made again from its id; only its hash is kept.
            for t in &mut v {
                let id = t["token"].as_str().unwrap_or("").to_string();
                t["token"] = json!(super::ticket_token_of(s, &id)?);
            }
            Ok(json!({ "email": email, "tickets": v }))
        })
    })
    .await?;
    Ok(Json(r))
}

// MARK: Votes

#[derive(Deserialize)]
pub struct VoteReq {
    pub number: i64,
    /// false takes a vote back.
    #[serde(default = "up")]
    pub up: bool,
    #[serde(default)]
    pub stamp: String,
    #[serde(default)]
    pub nonce: String,
}

fn up() -> bool {
    true
}

/// A vote for a Forecourt topic: once per customer (by their customer
/// token) or, without one, once per network address. Voters are kept only
/// as a keyed hash.
pub async fn pub_vote(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(slug): Path<String>,
    Json(b): Json<VoteReq>,
) -> ApiResult {
    let ip = ip_key(&addr, &h);
    limit(&format!("v:{ip}"), 60, 3_600_000)?;
    let token = customer_header(&h);
    let s2 = srv.clone();
    let r = blocking(move || {
        s2.with_store(|s| {
            let (space, c) = desk_by_slug(s, &slug)?;
            ensure!(c.forum, "not found");
            check_pow(s, &slug, &b.stamp, &b.nonce, c.pow_bits)?;
            let ticket: String = s
                .conn()
                .query_row(
                    "SELECT id FROM srv_tickets WHERE space = ?1 AND number = ?2 AND public = 1",
                    params![space, b.number],
                    |r| r.get(0),
                )
                .optional()?
                .context("not found: no such topic")?;
            let who = match check_customer(s, &space, &token)? {
                Some(e) => format!("email:{e}"),
                None if !token.is_empty() => {
                    anyhow::bail!("unauthorized: that link has expired or isn't for this desk")
                }
                None => format!("ip:{ip}"),
            };
            let mut m = Hmac::<Sha256>::new_from_slice(&pow_key(s)?)?;
            m.update(format!("vote\0{space}\0{who}").as_bytes());
            let voter = hex::encode(&m.finalize().into_bytes()[..16]);
            if b.up {
                s.conn().execute(
                    "INSERT OR IGNORE INTO srv_forum_votes(ticket, voter, at) VALUES (?1, ?2, ?3)",
                    params![ticket, voter, now_ms()],
                )?;
            } else {
                s.conn().execute(
                    "DELETE FROM srv_forum_votes WHERE ticket = ?1 AND voter = ?2",
                    params![ticket, voter],
                )?;
            }
            let votes: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_forum_votes WHERE ticket = ?1",
                [&ticket],
                |r| r.get(0),
            )?;
            Ok(json!({ "number": b.number, "votes": votes, "voted": b.up }))
        })
    })
    .await?;
    Ok(Json(r))
}
