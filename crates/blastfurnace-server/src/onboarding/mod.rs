// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Getting people onto a server: sign-in with an email address
//! (`signin.email`), invites (`invites` 2), pairing a new device
//! (`pairing`) and signup with a Git account (`signup.git`).
//! docs/protocol/onboarding.md has the flows.
//!
//! Rules every part keeps:
//!
//! - **A ticket proves an address or a forge account, nothing more.** It
//!   stands in for an invite when making an account. To sign in to an
//!   existing account the password is still needed (or pairing, approved
//!   on a device already signed in), so taking over a mailbox doesn't open
//!   the account, nor any encrypted space. An address is linked to an
//!   account only by the account: when it is made with the ticket, or
//!   later from a signed-in device or with the password.
//! - **Nothing tells a stranger who has an account** until they have
//!   typed a code that was mailed to the address. `email_start` never even
//!   looks, so its answer and timing can't differ.
//! - **People only.** Agents, connectors, integrations and admin keys are
//!   refused here ([`person`]), whatever their client allows.
//! - Codes and tickets are kept hashed, live for minutes, work once and
//!   allow few tries.

use crate::{auth, blocking, db, ApiError, ApiResult, Authed, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

pub mod email;
pub mod git;
pub mod invites;
pub mod pairing;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_signin_codes(
    flow TEXT PRIMARY KEY,
    email TEXT NOT NULL,
    code TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    used INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_signin_codes_email ON srv_signin_codes(email, created_at);
CREATE TABLE IF NOT EXISTS srv_signin_tickets(
    hash TEXT PRIMARY KEY,
    email TEXT,
    host TEXT,
    user_id TEXT,
    login TEXT,
    allowed INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    used INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_account_emails(
    account TEXT PRIMARY KEY,
    email TEXT NOT NULL,
    verified_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_account_emails_email ON srv_account_emails(email);
CREATE TABLE IF NOT EXISTS srv_git_identities(
    host TEXT NOT NULL,
    user_id TEXT NOT NULL,
    account TEXT NOT NULL,
    login TEXT NOT NULL,
    linked_at INTEGER NOT NULL,
    PRIMARY KEY(host, user_id)
);
CREATE INDEX IF NOT EXISTS srv_git_identities_account ON srv_git_identities(account);
CREATE TABLE IF NOT EXISTS srv_invite_uses(
    invite TEXT NOT NULL,
    account TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(invite, account)
);
CREATE TABLE IF NOT EXISTS srv_mail_suppressed(
    email TEXT PRIMARY KEY,
    reason TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_pairs(
    id TEXT PRIMARY KEY,
    code TEXT NOT NULL UNIQUE,
    account TEXT NOT NULL,
    old_device TEXT NOT NULL,
    commitment TEXT NOT NULL,
    state TEXT NOT NULL,
    claim TEXT,
    new_public TEXT,
    new_name TEXT,
    new_nonce TEXT,
    old_nonce TEXT,
    approval TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
"#;

/// How long a ticket works.
const TICKET_TTL: i64 = 15 * 60_000;
/// Wrong passwords a ticket allows at sign-in.
const TICKET_TRIES: i64 = 5;
const SETTINGS: &str = "signup_settings";

// MARK: settings

/// Who may make an account without an invite (server admins).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Mail domains whose addresses may register. Empty: none.
    pub domains: Vec<String>,
    /// Forges whose accounts may sign in, each with who may register.
    pub git: Vec<git::Host>,
}

pub fn settings(s: &Store) -> Settings {
    s.meta_get(SETTINGS)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn set_settings(s: &Store, actor: &str, b: &SettingsB) -> Result<()> {
    let mut st = settings(s);
    if let Some(d) = &b.domains {
        ensure!(d.len() <= 50, "invalid: list at most 50 domains");
        let mut out: Vec<String> = vec![];
        for d in d {
            let d = d
                .trim()
                .trim_start_matches('@')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            ensure!(
                crate::mail::valid_domain(&d),
                "invalid: {d:?} isn't a mail domain such as example.com"
            );
            if !out.contains(&d) {
                out.push(d);
            }
        }
        st.domains = out;
    }
    if let Some(g) = &b.git {
        ensure!(g.len() <= 20, "invalid: list at most 20 Git hosts");
        let lan = crate::outbound::Lan::of(s);
        let mut out: Vec<git::Host> = vec![];
        for h in g {
            let h = h.checked(&lan)?;
            ensure!(
                !out.iter().any(|x| x.host == h.host),
                "invalid: {} is listed twice",
                h.host
            );
            out.push(h);
        }
        st.git = out;
    }
    s.meta_set(SETTINGS, &serde_json::to_string(&st)?)?;
    db::audit(
        s,
        actor,
        "signup_settings",
        &format!(
            "domains={} git={}",
            st.domains.join(","),
            st.git
                .iter()
                .map(|h| h.host.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ),
    )
}

/// Features this server offers only while they can be used, so apps don't
/// show a way in that leads nowhere.
pub fn unusable(s: &Store) -> Result<Vec<&'static str>> {
    let mut out = vec![];
    if !email::ready(s)? {
        out.push("signin.email");
    }
    if settings(s).git.is_empty() {
        out.push("signup.git");
    }
    Ok(out)
}

/// The ways in, for `/.well-known/blastfurnace`: apps need them before
/// anyone has signed in. Says nothing of who may register.
pub fn well_known(s: &Store) -> Result<Value> {
    Ok(json!({
        "email": email::ready(s)?,
        "pairing": true,
        "invite_links": true,
        "git": settings(s).git.iter().map(git::Host::public).collect::<Vec<_>>(),
    }))
}

// MARK: who and how often

/// The signed-in person. Agents, and devices the server signs for
/// (connectors, integrations, space hooks, apps), are refused, as are
/// admin keys: letting people in is a person's own act.
pub(crate) async fn in_person(srv: &Shared, h: &HeaderMap) -> Result<Authed, ApiError> {
    let a = auth(srv, h).await?;
    let (s2, account, device) = (srv.clone(), a.account.clone(), a.device.clone());
    let ok = blocking(move || {
        s2.with_store(|s| {
            Ok(s.device(&device)?.is_some()
                && s.account(&account)?.is_some_and(|x| !x.agent)
                && !crate::integrations::is_via(s, &device)?)
        })
    })
    .await?;
    if !ok {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: only a person, on their own device, can do that".into(),
        ));
    }
    Ok(a)
}

/// One network: an IPv4 address, or an IPv6 /64 (one line has a whole /64
/// to pick addresses from).
pub(crate) fn network(addr: &SocketAddr, h: &HeaderMap) -> IpAddr {
    match crate::desk::ip_key(addr, h) {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => {
            let mut o = v6.octets();
            o[8..].fill(0);
            IpAddr::V6(Ipv6Addr::from(o))
        }
        ip => ip,
    }
}

/// Counts one use of `what` from this network; an error past `n` in
/// `minutes`. Kept per server (tests run several in one process).
fn limit_network(
    srv: &Shared,
    what: &str,
    addr: &SocketAddr,
    h: &HeaderMap,
    n: u32,
    minutes: i64,
) -> Result<()> {
    limit(srv, what, &network(addr, h).to_string(), n, minutes)
}

fn limit(srv: &Shared, what: &str, who: &str, n: u32, minutes: i64) -> Result<()> {
    crate::desk::limit(
        &format!("onboarding:{:p}:{what}:{who}", std::sync::Arc::as_ptr(srv)),
        n,
        minutes * 60_000,
    )
}

pub(crate) fn sha(t: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(t.as_bytes()))
}

/// Forgets codes, tickets and pairings a day after they end (rows are
/// counted for the limits until then).
fn tidy(s: &Store) -> Result<()> {
    let old = now_ms() - 86_400_000;
    for t in ["srv_signin_codes", "srv_signin_tickets", "srv_pairs"] {
        s.conn()
            .execute(&format!("DELETE FROM {t} WHERE created_at < ?1"), [old])?;
    }
    Ok(())
}

// MARK: tickets

/// What a ticket proves.
#[derive(Debug, Clone)]
pub struct Ticket {
    hash: String,
    /// A mail address (from a code mailed to it).
    pub email: Option<String>,
    /// A forge account: host, stable user id, and its name now.
    pub git: Option<(String, String, String)>,
    /// The forge account met the admin's rule for registering.
    allowed: bool,
}

/// Makes a ticket; answers the ticket and when it ends.
pub(crate) fn issue_ticket(
    s: &Store,
    email: Option<&str>,
    git: Option<(&str, &str, &str)>,
    allowed: bool,
) -> Result<(String, i64)> {
    let t = db::random_token();
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_signin_tickets(hash, email, host, user_id, login, allowed, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![sha(&t), email, git.map(|g| g.0), git.map(|g| g.1), git.map(|g| g.2), allowed, now, now + TICKET_TTL],
    )?;
    Ok((t, now + TICKET_TTL))
}

/// A live ticket, not yet used.
pub fn ticket(s: &Store, t: &str) -> Result<Ticket> {
    let hash = sha(t.trim());
    s.conn()
        .query_row(
            "SELECT email, host, user_id, login, allowed FROM srv_signin_tickets
             WHERE hash = ?1 AND used = 0 AND expires_at > ?2 AND attempts < ?3",
            params![hash, now_ms(), TICKET_TRIES],
            |r| {
                let host: Option<String> = r.get(1)?;
                let id: Option<String> = r.get(2)?;
                Ok(Ticket {
                    hash: hash.clone(),
                    email: r.get(0)?,
                    git: host
                        .zip(id)
                        .map(|(h, i)| Ok::<_, rusqlite::Error>((h, i, r.get(3)?)))
                        .transpose()?,
                    allowed: r.get(4)?,
                })
            },
        )
        .optional()?
        .context("forbidden: that sign-in has expired; start again")
}

/// Uses a ticket up. Fails if something else used it first.
pub fn use_ticket(s: &Store, t: &Ticket) -> Result<()> {
    let n = s.conn().execute(
        "UPDATE srv_signin_tickets SET used = 1 WHERE hash = ?1 AND used = 0",
        [&t.hash],
    )?;
    ensure!(n == 1, "forbidden: that sign-in has expired; start again");
    Ok(())
}

/// Counts a wrong password against the ticket it came with.
pub fn ticket_failed(s: &Store, t: &Ticket) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_signin_tickets SET attempts = attempts + 1 WHERE hash = ?1",
        [&t.hash],
    )?;
    Ok(())
}

/// Whether the admin's rule lets the ticket's holder make an account: an
/// address at an allowed domain, or a forge account in a listed
/// organization or repository. One address or forge account makes one
/// account this way.
pub fn by_rule(s: &Store, t: &Ticket) -> Result<bool> {
    let st = settings(s);
    let ok = match (&t.email, &t.git) {
        (Some(e), _) => {
            let domain = e.rsplit('@').next().unwrap_or("");
            st.domains.iter().any(|d| d == domain)
        }
        // The host is looked for again, in case the admin took it off the
        // list since.
        (None, Some((h, _, _))) => t.allowed && st.git.iter().any(|x| x.host == *h),
        _ => false,
    };
    Ok(ok && accounts(s, t)?.is_empty())
}

/// [`by_rule`], or a live invite mailed to the address.
pub fn may_register(s: &Store, t: &Ticket) -> Result<bool> {
    if let Some(e) = &t.email {
        if !invites::open_for(s, e)?.is_empty() {
            return Ok(true);
        }
    }
    by_rule(s, t)
}

/// The accounts the ticket's holder linked to the address or forge
/// account themselves: (id, handle, name). People's accounts only, and
/// not switched-off ones.
pub fn accounts(s: &Store, t: &Ticket) -> Result<Vec<(String, String, String)>> {
    let (sql, a, b): (&str, &str, &str) = match (&t.email, &t.git) {
        // An address linked on the email channel was proved by its owner too.
        (Some(e), _) => (
            "SELECT account FROM srv_account_emails WHERE email = ?1 AND ?2 = ''
             UNION SELECT account FROM srv_tuyere_identities WHERE kind = 'email' AND external = ?1",
            e,
            "",
        ),
        (None, Some((h, i, _))) => (
            "SELECT account FROM srv_git_identities WHERE host = ?1 AND user_id = ?2",
            h,
            i,
        ),
        _ => return Ok(vec![]),
    };
    let mut q = s.conn().prepare(&format!(
        "SELECT a.id, a.handle, a.name FROM accounts a JOIN srv_accounts x ON x.id = a.id
         WHERE x.disabled = 0 AND a.agent = 0 AND a.id IN ({sql}) ORDER BY a.handle"
    ))?;
    let v = q
        .query_map(params![a, b], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<(String, String, String)>>>()?;
    // Their owner is asking, so a hidden one goes by its own handle.
    v.into_iter()
        .map(|(id, handle, name)| {
            Ok(match crate::hidden::own(s, &id)? {
                Some(a) => (id, a.handle, a.name),
                None => (id, handle, name),
            })
        })
        .collect()
}

/// Links what the ticket proves to an account. Called only with the
/// account's own say: it was just made with the ticket, or the person gave
/// its password or is signed in to it.
pub fn link(s: &Store, t: &Ticket, account: &str) -> Result<()> {
    if let Some(e) = &t.email {
        s.conn().execute(
            "INSERT INTO srv_account_emails(account, email, verified_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(account) DO UPDATE SET email = excluded.email, verified_at = excluded.verified_at",
            params![account, e, now_ms()],
        )?;
        db::audit(s, account, "account_email_linked", "")?;
    }
    if let Some((host, id, login)) = &t.git {
        let other: Option<String> = s
            .conn()
            .query_row(
                "SELECT account FROM srv_git_identities WHERE host = ?1 AND user_id = ?2",
                [host, id],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            other.is_none_or(|o| o == account),
            "invalid: that {host} account is linked to another account here"
        );
        s.conn().execute(
            "INSERT INTO srv_git_identities(host, user_id, account, login, linked_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(host, user_id) DO UPDATE SET login = excluded.login, linked_at = excluded.linked_at",
            params![host, id, account, login, now_ms()],
        )?;
        db::audit(s, account, "account_git_linked", &format!("{host} id {id}"))?;
    }
    Ok(())
}

/// What a proven address or forge account leads to: the answer of
/// `email_verify` and `git_verify`.
pub(crate) fn ticket_answer(
    srv: &crate::Server,
    s: &Store,
    ticket: &str,
    until: i64,
) -> Result<Value> {
    let t = self::ticket(s, ticket)?;
    // Before setup nobody registers without the setup token.
    let setup = crate::setup::needed(s)?;
    let invites = match &t.email {
        Some(e) => invites::open_for(s, e)?
            .iter()
            .map(|i| i.shown(s, true))
            .collect::<Result<Vec<_>>>()?,
        None => vec![],
    };
    Ok(json!({
        "ticket": ticket,
        "expires_at": until,
        "accounts": accounts(s, &t)?.into_iter()
            .map(|(_, handle, name)| json!({"handle": handle, "name": name}))
            .collect::<Vec<_>>(),
        "invites": invites,
        "may_register": !setup && (srv.config.open_registration || may_register(s, &t)?),
        "setup_needed": setup,
    }))
}

// MARK: sign-in with a ticket

/// Which account a ticket and (perhaps) a handle mean at sign-in. The
/// password is still checked by the caller.
pub fn sign_in_handle(s: &Store, t: &Ticket, handle: &str) -> Result<String> {
    if !handle.trim().is_empty() {
        return Ok(handle.to_string());
    }
    let mut all = accounts(s, t)?;
    match all.len() {
        1 => Ok(all.remove(0).1),
        0 => bail!("invalid: no account here uses that; give its handle"),
        _ => bail!("invalid: several accounts use that; give the handle of one"),
    }
}

// MARK: HTTP

#[derive(Debug, Default, Deserialize)]
struct SettingsB {
    #[serde(default)]
    domains: Option<Vec<String>>,
    #[serde(default)]
    git: Option<Vec<git::Host>>,
}

/// A server admin in person: an admin key doesn't decide who gets in.
async fn admin(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = in_person(srv, h).await?;
    let (s2, account) = (srv.clone(), a.account.clone());
    if !blocking(move || s2.with_store(|s| db::is_admin(s, &account))).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

/// Who may register without an invite: allowed mail domains and Git hosts.
async fn r_settings(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| Ok(json!(settings(s))))).await?,
    ))
}

/// Changes who may register without an invite; what's left out stays.
async fn r_set_settings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<SettingsB>,
) -> ApiResult {
    let a = admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                set_settings(s, &a, &b)?;
                Ok(json!(settings(s)))
            })
        })
        .await?,
    ))
}

/// The linked addresses and Git accounts of everyone, for server admins.
async fn r_admin_emails(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let mut q = s.conn().prepare(
                    "SELECT e.account, a.handle, e.email, e.verified_at FROM srv_account_emails e JOIN accounts a ON a.id = e.account ORDER BY a.handle",
                )?;
                let v = q
                    .query_map([], |r| {
                        Ok(json!({"account": r.get::<_, String>(0)?, "handle": r.get::<_, String>(1)?,
                            "email": r.get::<_, String>(2)?, "verified_at": r.get::<_, i64>(3)?}))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(json!({ "emails": v }))
            })
        })
        .await?,
    ))
}

fn identity(s: &Store, account: &str) -> Result<Value> {
    let email = s
        .conn()
        .query_row(
            "SELECT email, verified_at FROM srv_account_emails WHERE account = ?1",
            [account],
            |r| Ok(json!({"email": r.get::<_, String>(0)?, "verified_at": r.get::<_, i64>(1)?})),
        )
        .optional()?;
    let mut q = s.conn().prepare(
        "SELECT host, login, linked_at FROM srv_git_identities WHERE account = ?1 ORDER BY host",
    )?;
    let git = q
        .query_map([account], |r| {
            Ok(json!({"host": r.get::<_, String>(0)?, "login": r.get::<_, String>(1)?, "linked_at": r.get::<_, i64>(2)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"email": email, "git": git}))
}

/// Your own linked address and Git accounts. Nobody else but server admins sees them.
async fn r_identity(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| identity(s, &a.account))).await?,
    ))
}

#[derive(Deserialize)]
struct LinkB {
    ticket: String,
}

/// Links the address or Git account a ticket proves to your account.
async fn r_link(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LinkB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let t = ticket(s, &b.ticket)?;
                let tx = s.conn().unchecked_transaction()?;
                use_ticket(s, &t)?;
                link(s, &t, &a.account)?;
                tx.commit()?;
                identity(s, &a.account)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct UnlinkB {
    /// A Git host to unlink; left out, the address goes.
    #[serde(default)]
    host: Option<String>,
}

/// Unlinks your address, or the Git account at `host`.
async fn r_unlink(State(srv): State<Shared>, h: HeaderMap, Query(b): Query<UnlinkB>) -> ApiResult {
    let a = in_person(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                match &b.host {
                    Some(host) => s.conn().execute(
                        "DELETE FROM srv_git_identities WHERE account = ?1 AND host = ?2",
                        params![a.account, host.trim().to_ascii_lowercase()],
                    )?,
                    None => s.conn().execute(
                        "DELETE FROM srv_account_emails WHERE account = ?1",
                        [&a.account],
                    )?,
                };
                db::audit(s, &a.account, "account_identity_unlinked", "")?;
                identity(s, &a.account)
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/signup", get(r_settings).put(r_set_settings))
        .route("/v1/admin/emails", get(r_admin_emails))
        .route(
            "/v1/account/identity",
            get(r_identity).post(r_link).delete(r_unlink),
        )
        .merge(email::routes())
        .merge(invites::routes())
        .merge(pairing::routes())
        .merge(git::routes())
}
