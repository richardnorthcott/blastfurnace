// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single sign-on (feature `signin.sso`) and automatic account set-up
//! (feature `scim`).
//!
//! **Single sign-on** is OpenID Connect with the authorization code flow
//! and PKCE. A server admin lists the organization's identity providers
//! (Okta, Microsoft Entra ID, Google Workspace, Keycloak, WorkOS, …): an
//! issuer, a client id and secret, the mail domains it speaks for, and
//! whether it may make accounts. The app starts a sign-in with a `flow`
//! secret only it holds; the person signs in at the provider in a
//! browser, which comes back to the server's callback; the server checks
//! the ID token (signature from the provider's keys, issuer, audience,
//! expiry, nonce) and keeps a ticket for the flow; the app collects it and
//! signs in with the ticket alone. Unlike a mailed code, an SSO ticket
//! needs no password: the organization's provider is the authority, and
//! the admin chose to trust it.
//!
//! The ticket names the provider's subject (`sso:<provider>` as the
//! identity's host). An account is found by that, else (once) by the
//! verified mail address when its domain is one the provider speaks for;
//! else, when the provider may make accounts, one is made.
//!
//! **Automatic account set-up** is SCIM 2.0 (RFC 7643, 7644): the
//! provider makes, renames, switches off and on, and removes accounts at
//! `/scim/v2/Users` with a token a server admin made. A switched-off
//! account can't sign in and its sessions end. Removing switches it off;
//! nothing is deleted, so what the person wrote stays.

use crate::admin::admin;
use crate::onboarding;
use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_sso_providers(
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_secret TEXT NOT NULL,
    domains TEXT NOT NULL,
    provision INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_sso_flows(
    state TEXT PRIMARY KEY,
    flow TEXT NOT NULL,
    provider TEXT NOT NULL,
    verifier TEXT NOT NULL,
    nonce TEXT NOT NULL,
    ticket TEXT,
    until INTEGER,
    error TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_sso_flows_flow ON srv_sso_flows(flow);
CREATE TABLE IF NOT EXISTS srv_scim_tokens(
    hash TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used INTEGER
);
CREATE TABLE IF NOT EXISTS srv_scim_users(
    account TEXT PRIMARY KEY,
    external_id TEXT,
    created_at INTEGER NOT NULL
);
"#;

/// How long a sign-in at the provider may take.
const FLOW_TTL: i64 = 10 * 60_000;
/// The most a provider's answers may be.
const MAX_ANSWER: usize = 512 * 1024;

const SCIM_PREFIX: &str = "bfscim_";

/// An identity provider, as the admin set it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    #[serde(default, skip_serializing)]
    pub client_secret: String,
    /// Mail domains it speaks for: an address there may be linked to an
    /// account here by this provider's word. Empty: none.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Makes an account for someone it signs in who has none.
    #[serde(default)]
    pub provision: bool,
}

fn providers(s: &Store) -> Result<Vec<Provider>> {
    let mut q = s.conn().prepare(
        "SELECT id, name, issuer, client_id, client_secret, domains, provision FROM srv_sso_providers ORDER BY name",
    )?;
    let v = q
        .query_map([], |r| {
            Ok(Provider {
                id: r.get(0)?,
                name: r.get(1)?,
                issuer: r.get(2)?,
                client_id: r.get(3)?,
                client_secret: r.get(4)?,
                domains: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                provision: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(v)
}

fn provider(s: &Store, id: &str) -> Result<Provider> {
    providers(s)?
        .into_iter()
        .find(|p| p.id == id)
        .context("not found: no such sign-in provider")
}

/// `PUT /v1/admin/sso {providers: [...]}`: the whole list. A provider
/// given without `client_secret` keeps the one it had.
pub fn set_providers(srv: &crate::Server, s: &Store, actor: &str, b: &Value) -> Result<Value> {
    let list = b["providers"]
        .as_array()
        .context("invalid: providers is a list")?;
    ensure!(list.len() <= 20, "invalid: at most 20 providers");
    let old = providers(s)?;
    let mut new = vec![];
    for p in list {
        let id = p["id"].as_str().unwrap_or("").trim().to_lowercase();
        ensure!(
            !id.is_empty()
                && id.len() <= 40
                && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "invalid: a provider's id is 1 to 40 letters, digits or -"
        );
        let issuer = p["issuer"]
            .as_str()
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_string();
        crate::apps::check_outbound_url(s, &issuer)
            .with_context(|| format!("invalid: issuer {issuer:?}"))?;
        let secret = match p["client_secret"].as_str() {
            Some(x) => x.to_string(),
            None => old
                .iter()
                .find(|o| o.id == id)
                .map(|o| o.client_secret.clone())
                .unwrap_or_default(),
        };
        let domains: Vec<String> = p["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|d| d.trim().trim_start_matches('@').to_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        ensure!(
            domains.iter().all(|d| d.contains('.') && d.len() <= 200),
            "invalid: a domain is like example.com"
        );
        let client_id = p["client_id"].as_str().unwrap_or("").trim().to_string();
        ensure!(!client_id.is_empty(), "invalid: client_id is required");
        new.push(Provider {
            name: p["name"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(&id)
                .chars()
                .take(80)
                .collect(),
            id,
            issuer,
            client_id,
            client_secret: secret,
            domains,
            provision: p["provision"].as_bool().unwrap_or(false),
        });
    }
    let tx = s.conn().unchecked_transaction()?;
    s.conn().execute("DELETE FROM srv_sso_providers", [])?;
    for p in &new {
        s.conn().execute(
            "INSERT INTO srv_sso_providers(id, name, issuer, client_id, client_secret, domains, provision, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![p.id, p.name, p.issuer, p.client_id, p.client_secret, json!(p.domains).to_string(), p.provision, now_ms()],
        )?;
    }
    db::audit(
        s,
        actor,
        "sso_providers_set",
        &new.iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>()
            .join(","),
    )?;
    tx.commit()?;
    admin_json(srv, s)
}

fn callback_url(srv: &crate::Server) -> String {
    format!(
        "{}/v1/signin/sso/callback",
        srv.config.public_url.trim_end_matches('/')
    )
}

fn admin_json(srv: &crate::Server, s: &Store) -> Result<Value> {
    let list: Vec<Value> = providers(s)?
        .iter()
        .map(|p| {
            let mut v = json!(p);
            v["has_secret"] = json!(!p.client_secret.is_empty());
            v
        })
        .collect();
    Ok(json!({"providers": list, "redirect_uri": callback_url(srv)}))
}

// MARK: the provider's documents

async fn fetch_json(s_lan: &crate::outbound::Lan, url: &str) -> Result<Value> {
    let r = crate::outbound::get_following(url, None, s_lan, Duration::from_secs(15), 0).await?;
    let status = r.status().as_u16();
    let v = crate::outbound::json_capped(r, MAX_ANSWER).await;
    ensure!(status == 200, "the provider answered {status} for {url}");
    Ok(v)
}

/// The provider's discovery document.
async fn discover(lan: &crate::outbound::Lan, issuer: &str) -> Result<Value> {
    let d = fetch_json(lan, &format!("{issuer}/.well-known/openid-configuration")).await?;
    ensure!(
        d["issuer"].as_str().map(|i| i.trim_end_matches('/')) == Some(issuer),
        "the provider's discovery document names another issuer"
    );
    for k in ["authorization_endpoint", "token_endpoint", "jwks_uri"] {
        ensure!(
            d[k].is_string(),
            "the provider's discovery document has no {k}"
        );
    }
    Ok(d)
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn unb64(s: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .context("invalid base64url")
}

/// Checks a JWT's signature with the provider's keys; answers its claims.
pub fn verify_jwt(token: &str, jwks: &Value) -> Result<Value> {
    use aws_lc_rs::signature;
    let parts: Vec<&str> = token.split('.').collect();
    ensure!(parts.len() == 3, "the ID token isn't a JWT");
    let header: Value = serde_json::from_slice(&unb64(parts[0])?)?;
    let claims: Value = serde_json::from_slice(&unb64(parts[1])?)?;
    let sig = unb64(parts[2])?;
    let msg = format!("{}.{}", parts[0], parts[1]);
    let alg = header["alg"].as_str().unwrap_or("");
    let kid = header["kid"].as_str();
    let keys = jwks["keys"]
        .as_array()
        .context("the provider has no keys")?;
    let key = keys
        .iter()
        .find(|k| kid.is_none_or(|kid| k["kid"].as_str() == Some(kid)))
        .context("the provider has no key for the ID token")?;
    match alg {
        "RS256" => {
            ensure!(key["kty"] == "RSA", "the key isn't an RSA key");
            let n = unb64(key["n"].as_str().unwrap_or(""))?;
            let e = unb64(key["e"].as_str().unwrap_or(""))?;
            signature::RsaPublicKeyComponents { n: &n, e: &e }
                .verify(&signature::RSA_PKCS1_2048_8192_SHA256, msg.as_bytes(), &sig)
                .map_err(|_| anyhow::anyhow!("the ID token's signature is wrong"))?;
        }
        "ES256" => {
            ensure!(
                key["kty"] == "EC" && key["crv"] == "P-256",
                "the key isn't a P-256 key"
            );
            let mut point = vec![4u8];
            point.extend(unb64(key["x"].as_str().unwrap_or(""))?);
            point.extend(unb64(key["y"].as_str().unwrap_or(""))?);
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &point)
                .verify(msg.as_bytes(), &sig)
                .map_err(|_| anyhow::anyhow!("the ID token's signature is wrong"))?;
        }
        other => bail!("the ID token is signed with {other:?}; RS256 or ES256 only"),
    }
    Ok(claims)
}

/// The ID token's claims, checked: issuer, audience, time, nonce.
pub fn check_claims(c: &Value, p: &Provider, nonce: &str, now_s: i64) -> Result<()> {
    ensure!(
        c["iss"].as_str().map(|i| i.trim_end_matches('/')) == Some(p.issuer.as_str()),
        "the ID token is from another issuer"
    );
    let aud_ok = match &c["aud"] {
        Value::String(a) => a == &p.client_id,
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(&p.client_id)),
        _ => false,
    };
    ensure!(aud_ok, "the ID token is for another client");
    if let Value::Array(a) = &c["aud"] {
        if a.len() > 1 {
            ensure!(
                c["azp"].as_str() == Some(&p.client_id),
                "the ID token is for another client"
            );
        }
    }
    let exp = c["exp"].as_i64().context("the ID token has no expiry")?;
    ensure!(exp + 60 > now_s, "the ID token has expired");
    if let Some(iat) = c["iat"].as_i64() {
        ensure!(iat < now_s + 300, "the ID token is from the future");
    }
    ensure!(
        c["nonce"].as_str() == Some(nonce),
        "the ID token is for another sign-in"
    );
    ensure!(
        c["sub"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 255),
        "the ID token has no subject"
    );
    Ok(())
}

// MARK: the flow

fn api(e: ApiError) -> anyhow::Error {
    anyhow::anyhow!(e.1)
}

#[derive(Deserialize)]
struct StartReq {
    provider: String,
    flow: String,
}

/// `POST /v1/signin/sso/start {provider, flow}` → `{url, expires_at}`.
async fn r_start(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<StartReq>,
) -> ApiResult {
    if !srv.rate_ok("sso", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    if b.flow.len() < 16 || b.flow.len() > 200 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: flow is 16 to 200 characters".into(),
        ));
    }
    let s2 = srv.clone();
    let id = b.provider.clone();
    let (p, lan) =
        blocking(move || s2.with_store(|s| Ok((provider(s, &id)?, crate::outbound::Lan::of(s)))))
            .await?;
    let d = discover(&lan, &p.issuer).await?;
    let auth = d["authorization_endpoint"]
        .as_str()
        .unwrap_or("")
        .to_string();
    crate::outbound::check_url(&auth, cfg!(debug_assertions), &lan)?;
    let state = db::random_token();
    let nonce = db::random_token();
    let verifier = format!("{}{}", db::random_token(), db::random_token());
    let challenge = {
        use sha2::Digest;
        b64(&sha2::Sha256::digest(verifier.as_bytes()))
    };
    let mut url =
        reqwest::Url::parse(&auth).map_err(|_| anyhow::anyhow!("bad authorization_endpoint"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &p.client_id)
        .append_pair("redirect_uri", &callback_url(&srv))
        .append_pair("scope", "openid email profile")
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    let now = now_ms();
    let s2 = srv.clone();
    let flow = b.flow.clone();
    blocking(move || {
        s2.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_sso_flows WHERE created_at < ?1",
                [now - 86_400_000],
            )?;
            s.conn().execute(
                "INSERT INTO srv_sso_flows(state, flow, provider, verifier, nonce, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![onboarding::sha(&state), onboarding::sha(&flow), p.id, verifier, nonce, now],
            )?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(
        json!({"url": url.to_string(), "expires_at": now + FLOW_TTL}),
    ))
}

#[derive(Deserialize)]
struct CallbackQ {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

fn page(title: &str, text: &str) -> Response {
    let esc = |t: &str| {
        t.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    Html(format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{}</title>\
         <body style=\"font:16px -apple-system,system-ui,sans-serif;max-width:32em;margin:4em auto;padding:0 1em\">\
         <h1 style=\"font-size:1.4em\">{}</h1><p>{}</p>",
        esc(title),
        esc(title),
        esc(text)
    ))
    .into_response()
}

/// `GET /v1/signin/sso/callback?code&state`: where the provider sends the
/// browser back.
async fn r_callback(State(srv): State<Shared>, Query(q): Query<CallbackQ>) -> Response {
    let Some(state) = q.state.clone() else {
        return page(
            "Sign-in didn't work",
            "This page needs the provider's answer.",
        );
    };
    match callback(&srv, &state, &q).await {
        Ok(()) => page(
            "You're signed in",
            "Go back to the app; it carries on by itself. You can close this page.",
        ),
        Err(e) => {
            let why = e.to_string();
            let s2 = srv.clone();
            let w = why.clone();
            let _ = blocking(move || {
                s2.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_sso_flows SET error = ?2 WHERE state = ?1 AND ticket IS NULL",
                        params![onboarding::sha(&state), w],
                    )?;
                    Ok(())
                })
            })
            .await;
            page("Sign-in didn't work", &why)
        }
    }
}

async fn callback(srv: &Shared, state: &str, q: &CallbackQ) -> Result<()> {
    let s2 = srv.clone();
    let st = onboarding::sha(state);
    let row: Option<(String, String, String, i64, Option<String>)> = blocking(move || {
        s2.with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT provider, verifier, nonce, created_at, coalesce(ticket, error) FROM srv_sso_flows WHERE state = ?1",
                    [&st],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?)
        })
    })
    .await
    .map_err(api)?;
    let (pid, verifier, nonce, created, done) =
        row.context("this sign-in isn't known here; start again from the app")?;
    ensure!(done.is_none(), "this sign-in was already finished");
    ensure!(
        now_ms() - created < FLOW_TTL,
        "this sign-in took too long; start again from the app"
    );
    if let Some(e) = &q.error {
        bail!(
            "the provider said no: {}",
            q.error_description.as_deref().unwrap_or(e)
        );
    }
    let code = q.code.clone().context("the provider sent no code")?;
    let s2 = srv.clone();
    let (p, lan) =
        blocking(move || s2.with_store(|s| Ok((provider(s, &pid)?, crate::outbound::Lan::of(s)))))
            .await
            .map_err(api)?;
    let d = discover(&lan, &p.issuer).await?;
    let token_url = d["token_endpoint"].as_str().unwrap_or("");
    let parsed = crate::outbound::check_url(token_url, cfg!(debug_assertions), &lan)?;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", &callback_url(srv)),
        ("code_verifier", verifier.as_str()),
        ("client_id", p.client_id.as_str()),
    ];
    let body = serde_urlencoded::to_string(form)?;
    let r = crate::outbound::client(
        &parsed,
        cfg!(debug_assertions),
        &lan,
        Duration::from_secs(15),
    )
    .await?
    .post(parsed)
    .basic_auth(&p.client_id, Some(&p.client_secret))
    .header("content-type", "application/x-www-form-urlencoded")
    .header("accept", "application/json")
    .body(body)
    .send()
    .await?;
    let status = r.status().as_u16();
    let tok = crate::outbound::json_capped(r, MAX_ANSWER).await;
    ensure!(
        status == 200,
        "the provider wouldn't exchange the code ({status}: {})",
        tok["error"].as_str().unwrap_or("no reason")
    );
    let id_token = tok["id_token"]
        .as_str()
        .context("the provider sent no ID token")?;
    let jwks_url = d["jwks_uri"].as_str().unwrap_or("");
    let jwks = fetch_json(&lan, jwks_url).await?;
    let claims = verify_jwt(id_token, &jwks)?;
    check_claims(&claims, &p, &nonce, now_ms() / 1000)?;
    let s2 = srv.clone();
    let st = onboarding::sha(state);
    blocking(move || s2.with_store(|s| signed_in(&s2, s, &p, &claims, &st)))
        .await
        .map_err(api)?;
    Ok(())
}

/// Who the provider vouches for: finds, links or makes the account, and
/// keeps a ticket for the app.
fn signed_in(srv: &crate::Server, s: &Store, p: &Provider, c: &Value, state: &str) -> Result<()> {
    let sub = c["sub"].as_str().unwrap_or("").to_string();
    let host = format!("sso:{}", p.id);
    let name = c["name"]
        .as_str()
        .or(c["preferred_username"].as_str())
        .unwrap_or("")
        .chars()
        .take(80)
        .collect::<String>();
    let email = c["email"]
        .as_str()
        .filter(|_| c["email_verified"] != false)
        .map(|e| e.trim().to_lowercase());
    let domain_ok = |e: &str| {
        e.rsplit_once('@')
            .is_some_and(|(_, d)| p.domains.iter().any(|x| x == d))
    };
    if let Some(e) = &email {
        ensure!(
            p.domains.is_empty() || domain_ok(e),
            "{e} isn't an address this sign-in is for"
        );
    }
    let linked: Option<String> = s
        .conn()
        .query_row(
            "SELECT account FROM srv_git_identities WHERE host = ?1 AND user_id = ?2",
            params![host, sub],
            |r| r.get(0),
        )
        .optional()?;
    let account = match linked {
        Some(a) => Some(a),
        None => {
            // An account with the address, when the provider speaks for its domain.
            let by_mail: Option<String> = match email.as_deref().filter(|e| domain_ok(e)) {
                Some(e) => s
                    .conn()
                    .query_row(
                        "SELECT account FROM srv_account_emails WHERE email = ?1",
                        [e],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => None,
            };
            match by_mail {
                Some(a) => Some(a),
                None if p.provision && !crate::setup::needed(s)? => {
                    Some(provision(s, &host, &sub, &name, email.as_deref())?)
                }
                None => None,
            }
        }
    };
    let (ticket, until) = onboarding::issue_ticket(s, None, Some((&host, &sub, &name)), false)?;
    if let Some(a) = &account {
        let t = onboarding::ticket(s, &ticket)?;
        onboarding::link(s, &t, a)?;
        if let Some(e) = email.as_deref().filter(|e| domain_ok(e)) {
            s.conn().execute(
                "INSERT INTO srv_account_emails(account, email, verified_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(account) DO NOTHING",
                params![a, e, now_ms()],
            )?;
        }
        db::audit(s, a, "sso_sign_in", &format!("{} subject {sub}", p.id))?;
    } else {
        db::audit(s, "-", "sso_no_account", &format!("{} subject {sub}", p.id))?;
    }
    let _ = srv;
    s.conn().execute(
        "UPDATE srv_sso_flows SET ticket = ?2, until = ?3 WHERE state = ?1",
        params![state, ticket, until],
    )?;
    Ok(())
}

/// A free handle like the address's or the name's.
fn free_handle(s: &Store, want: &str) -> Result<String> {
    let base: String = want
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .chars()
        .take(32)
        .collect();
    let base = if base.len() < 2 {
        "member".to_string()
    } else {
        base
    };
    for i in 0..1000 {
        let h = if i == 0 {
            base.clone()
        } else {
            format!("{base}{}", i + 1)
        };
        if blastfurnace_engine::valid_handle(&h)
            && h != db::BOT_HANDLE
            && s.account_by_handle(&h)?.is_none()
            && !crate::chat::group_handle_taken(s, &h)?
        {
            return Ok(h);
        }
    }
    bail!("no free handle for {want:?}")
}

/// Makes an account for someone the provider signed in.
fn provision(s: &Store, host: &str, sub: &str, name: &str, email: Option<&str>) -> Result<String> {
    let want = email
        .and_then(|e| e.split('@').next())
        .filter(|l| !l.is_empty())
        .unwrap_or(if name.is_empty() { "member" } else { name });
    let handle = free_handle(s, want)?;
    let a = db::create_account(s, &handle, name, None, false, false)?;
    db::audit(
        s,
        &a.id,
        "sso_account_made",
        &format!("{host} subject {sub}"),
    )?;
    Ok(a.id)
}

/// Ticket, when it ends, error, when the flow began.
type FlowRow = (Option<String>, Option<i64>, Option<String>, i64);

#[derive(Deserialize)]
struct FinishReq {
    flow: String,
}

/// `POST /v1/signin/sso/finish {flow}`: `{pending: true}`, the ticket's
/// answer, or the error.
async fn r_finish(State(srv): State<Shared>, Json(b): Json<FinishReq>) -> ApiResult {
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let row: Option<FlowRow> = s
                    .conn()
                    .query_row(
                        "SELECT ticket, until, error, created_at FROM srv_sso_flows WHERE flow = ?1 ORDER BY created_at DESC LIMIT 1",
                        [onboarding::sha(&b.flow)],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let (ticket, until, error, created) =
                    row.context("forbidden: that sign-in has expired; start again")?;
                if let Some(e) = error {
                    bail!("forbidden: {e}");
                }
                let Some(ticket) = ticket else {
                    ensure!(
                        now_ms() - created < FLOW_TTL,
                        "forbidden: that sign-in has expired; start again"
                    );
                    return Ok(json!({"pending": true}));
                };
                // Handed over once.
                s.conn().execute(
                    "UPDATE srv_sso_flows SET ticket = NULL, error = 'already collected' WHERE flow = ?1",
                    [onboarding::sha(&b.flow)],
                )?;
                let mut v = onboarding::ticket_answer(&s2, s, &ticket, until.unwrap_or(0))?;
                v["sso"] = json!(true);
                Ok(v)
            })
        })
        .await?,
    ))
}

/// Whether a ticket is one an identity provider gave; such a ticket signs
/// in to the account it leads to without a password.
pub fn is_sso(t: &onboarding::Ticket) -> bool {
    t.git
        .as_ref()
        .is_some_and(|(h, _, _)| h.starts_with("sso:"))
}

async fn r_public(State(srv): State<Shared>) -> ApiResult {
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                Ok(json!(providers(s)?
                    .iter()
                    .map(|p| json!({"id": p.id, "name": p.name}))
                    .collect::<Vec<_>>()))
            })
        })
        .await?,
    ))
}

async fn r_admin_get(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| admin_json(&s2, s))).await?,
    ))
}

async fn r_admin_put(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let actor = admin(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| set_providers(&s2, s, &actor, &b))).await?,
    ))
}

// MARK: SCIM

/// Handle, name, switched off, address, the provider's id for them.
type UserRow = (String, String, bool, Option<String>, Option<String>);

/// `POST /v1/admin/scim/tokens {name}`: a token for a provider's SCIM
/// client, shown once.
async fn r_scim_token(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let actor = admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let name: String = b["name"]
                    .as_str()
                    .unwrap_or("SCIM")
                    .trim()
                    .chars()
                    .take(80)
                    .collect();
                let token = format!("{SCIM_PREFIX}{}", db::random_token());
                s.conn().execute(
                    "INSERT INTO srv_scim_tokens(hash, name, created_by, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![onboarding::sha(&token), name, actor, now_ms()],
                )?;
                db::audit(s, &actor, "scim_token_made", &name)?;
                Ok(json!({"token": token, "name": name,
                          "base_url": format!("{}/scim/v2", s2_url(&srv))}))
            })
        })
        .await?,
    ))
}

fn s2_url(srv: &crate::Server) -> String {
    srv.config.public_url.trim_end_matches('/').to_string()
}

async fn r_scim_tokens(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    admin(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                let mut q = s.conn().prepare(
                    "SELECT substr(hash, 1, 12), name, created_by, created_at, last_used FROM srv_scim_tokens ORDER BY created_at",
                )?;
                let v: Vec<Value> = q
                    .query_map([], |r| {
                        Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                                  "created_by": r.get::<_, String>(2)?, "created_at": r.get::<_, i64>(3)?,
                                  "last_used": r.get::<_, Option<i64>>(4)?}))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(json!(v))
            })
        })
        .await?,
    ))
}

async fn r_scim_token_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let actor = admin(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            ensure!(
                id.len() == 12 && id.chars().all(|c| c.is_ascii_hexdigit()),
                "invalid: no such token"
            );
            let n = s.conn().execute(
                "DELETE FROM srv_scim_tokens WHERE substr(hash, 1, 12) = ?1",
                [&id],
            )?;
            ensure!(n > 0, "not found: no such token");
            db::audit(s, &actor, "scim_token_removed", &id)?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

/// A SCIM error, in SCIM's shape.
fn scim_err(status: StatusCode, detail: &str) -> Response {
    (
        status,
        [("content-type", "application/scim+json")],
        json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"],
               "status": status.as_u16().to_string(), "detail": detail})
        .to_string(),
    )
        .into_response()
}

fn scim_ok(status: StatusCode, v: Value) -> Response {
    (
        status,
        [("content-type", "application/scim+json")],
        v.to_string(),
    )
        .into_response()
}

async fn scim_auth(srv: &Shared, h: &HeaderMap) -> Result<(), Response> {
    let tok = crate::bearer(h).unwrap_or_default();
    if !tok.starts_with(SCIM_PREFIX) {
        return Err(scim_err(StatusCode::UNAUTHORIZED, "a SCIM token is needed"));
    }
    let s2 = srv.clone();
    let ok = blocking(move || {
        s2.with_store(|s| {
            let n = s.conn().execute(
                "UPDATE srv_scim_tokens SET last_used = ?2 WHERE hash = ?1",
                params![onboarding::sha(&tok), now_ms()],
            )?;
            Ok(n > 0)
        })
    })
    .await
    .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err(scim_err(
            StatusCode::UNAUTHORIZED,
            "that SCIM token isn't known",
        ))
    }
}

fn user_json(srv: &crate::Server, s: &Store, account: &str) -> Result<Option<Value>> {
    let row: Option<UserRow> = s
        .conn()
        .query_row(
            "SELECT coalesce(d.handle, a.handle), coalesce(d.name, a.name), x.disabled, e.email, u.external_id
             FROM accounts a JOIN srv_accounts x ON x.id = a.id
             LEFT JOIN srv_hidden_accounts d ON d.account = a.id
             LEFT JOIN srv_account_emails e ON e.account = a.id
             LEFT JOIN srv_scim_users u ON u.account = a.id
             WHERE a.id = ?1 AND a.agent = 0",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    Ok(row.map(|(handle, name, disabled, email, ext)| {
        let mut v = json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
            "id": account,
            "userName": email.clone().unwrap_or(handle.clone()),
            "displayName": name,
            "name": {"formatted": name},
            "active": !disabled,
            "meta": {"resourceType": "User",
                     "location": format!("{}/scim/v2/Users/{account}", s2_url(srv))},
            "urn:blastfurnace:scim:user": {"handle": handle},
        });
        if let Some(e) = email {
            v["emails"] = json!([{"value": e, "primary": true, "type": "work"}]);
        }
        if let Some(x) = ext {
            v["externalId"] = json!(x);
        }
        v
    }))
}

/// The SCIM user's address: its primary work address, else the first,
/// else `userName` when it is one.
fn scim_email(b: &Value) -> Option<String> {
    let list = b["emails"].as_array();
    let pick = list
        .and_then(|l| l.iter().find(|e| e["primary"] == true).or(l.first()))
        .and_then(|e| e["value"].as_str());
    pick.or(b["userName"].as_str().filter(|u| u.contains('@')))
        .map(|e| e.trim().to_lowercase())
        .filter(|e| e.contains('@') && e.len() <= 254)
}

fn scim_name(b: &Value) -> String {
    b["displayName"]
        .as_str()
        .or(b["name"]["formatted"].as_str())
        .map(str::to_string)
        .or_else(|| {
            let g = b["name"]["givenName"].as_str().unwrap_or("");
            let f = b["name"]["familyName"].as_str().unwrap_or("");
            let n = format!("{g} {f}").trim().to_string();
            (!n.is_empty()).then_some(n)
        })
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect()
}

fn set_active(s: &Store, account: &str, active: bool) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_accounts SET disabled = ?2 WHERE id = ?1",
        params![account, !active],
    )?;
    if !active {
        db::drop_tokens_of(s, account)?;
    }
    db::audit(
        s,
        "scim",
        if active {
            "account_switched_on"
        } else {
            "account_switched_off"
        },
        account,
    )?;
    Ok(())
}

fn scim_create(srv: &crate::Server, s: &Store, b: &Value) -> Result<(StatusCode, Value)> {
    let email = scim_email(b);
    if let Some(e) = &email {
        let taken: Option<String> = s
            .conn()
            .query_row(
                "SELECT account FROM srv_account_emails WHERE email = ?1",
                [e],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Ok((
                StatusCode::CONFLICT,
                json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"], "status": "409",
                       "scimType": "uniqueness", "detail": "an account already has that address"}),
            ));
        }
    }
    let user_name = b["userName"].as_str().unwrap_or("").trim();
    ensure!(!user_name.is_empty(), "invalid: userName is required");
    let want = user_name.split('@').next().unwrap_or(user_name);
    let handle = free_handle(s, want)?;
    let name = scim_name(b);
    let tx = s.conn().unchecked_transaction()?;
    let a = db::create_account(s, &handle, &name, None, false, false)?;
    if let Some(e) = &email {
        s.conn().execute(
            "INSERT INTO srv_account_emails(account, email, verified_at) VALUES (?1, ?2, ?3)",
            params![a.id, e, now_ms()],
        )?;
    }
    s.conn().execute(
        "INSERT INTO srv_scim_users(account, external_id, created_at) VALUES (?1, ?2, ?3)",
        params![a.id, b["externalId"].as_str(), now_ms()],
    )?;
    if b["active"] == false {
        set_active(s, &a.id, false)?;
    }
    db::audit(s, "scim", "account_made", &format!("{} @{handle}", a.id))?;
    tx.commit()?;
    Ok((
        StatusCode::CREATED,
        user_json(srv, s, &a.id)?.context("account vanished")?,
    ))
}

/// Applies a whole user (PUT) or the changes in it.
fn scim_apply(s: &Store, account: &str, b: &Value) -> Result<()> {
    let name = scim_name(b);
    if !name.is_empty() {
        crate::hidden::set_name(s, account, &name)?;
    }
    if let Some(e) = scim_email(b) {
        let other: Option<String> = s
            .conn()
            .query_row(
                "SELECT account FROM srv_account_emails WHERE email = ?1 AND account != ?2",
                params![e, account],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(other.is_none(), "invalid: another account has that address");
        s.conn().execute(
            "INSERT INTO srv_account_emails(account, email, verified_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(account) DO UPDATE SET email = excluded.email, verified_at = excluded.verified_at",
            params![account, e, now_ms()],
        )?;
    }
    if let Some(x) = b["externalId"].as_str() {
        s.conn().execute(
            "INSERT INTO srv_scim_users(account, external_id, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(account) DO UPDATE SET external_id = excluded.external_id",
            params![account, x, now_ms()],
        )?;
    }
    if let Some(a) = b["active"].as_bool() {
        set_active(s, account, a)?;
    }
    Ok(())
}

/// A PATCH's operations as the fields of a user.
fn patch_to_user(b: &Value) -> Result<Value> {
    let mut out = json!({});
    for op in b["Operations"]
        .as_array()
        .context("invalid: Operations is a list")?
    {
        let kind = op["op"].as_str().unwrap_or("").to_lowercase();
        ensure!(
            kind == "replace" || kind == "add",
            "invalid: only add and replace are supported"
        );
        match op["path"].as_str() {
            None => {
                if let Some(m) = op["value"].as_object() {
                    for (k, v) in m {
                        out[k] = v.clone();
                    }
                }
            }
            Some("active") => out["active"] = op["value"].clone(),
            Some("displayName") => out["displayName"] = op["value"].clone(),
            Some("name.formatted") => out["name"]["formatted"] = op["value"].clone(),
            Some("name.givenName") => out["name"]["givenName"] = op["value"].clone(),
            Some("name.familyName") => out["name"]["familyName"] = op["value"].clone(),
            Some("externalId") => out["externalId"] = op["value"].clone(),
            Some("userName") => out["userName"] = op["value"].clone(),
            Some(p) if p.starts_with("emails") => {
                let v = match &op["value"] {
                    Value::Array(a) => a.clone(),
                    Value::String(e) => vec![json!({"value": e, "primary": true})],
                    other => vec![other.clone()],
                };
                out["emails"] = json!(v);
            }
            Some(_) => {}
        }
    }
    // Azure sends "True"/"False".
    if let Some(a) = out["active"].as_str() {
        out["active"] = json!(a.eq_ignore_ascii_case("true"));
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
struct ListQ {
    #[serde(default)]
    filter: Option<String>,
    #[serde(default, rename = "startIndex")]
    start_index: Option<i64>,
    #[serde(default)]
    count: Option<i64>,
}

async fn scim_users(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> Response {
    if let Err(r) = scim_auth(&srv, &h).await {
        return r;
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            // `userName eq "x"`, `externalId eq "x"` or `emails.value eq "x"`.
            let mut where_ = String::from("a.agent = 0 AND a.id != 'a_furnace'");
            let mut arg = String::new();
            if let Some(f) = q.filter.as_deref() {
                let (attr, val) = f
                    .split_once(" eq ")
                    .map(|(a, v)| (a.trim(), v.trim().trim_matches('"').to_string()))
                    .context("invalid: only `attr eq \"value\"` filters")?;
                arg = val.to_lowercase();
                where_.push_str(match attr {
                    "userName" => " AND (lower(e.email) = ?1 OR coalesce(d.handle, a.handle) = ?1)",
                    "emails.value" | "emails[type eq \"work\"].value" => " AND lower(e.email) = ?1",
                    "externalId" => " AND lower(u.external_id) = ?1",
                    _ => bail!("invalid: filter on userName, emails.value or externalId"),
                });
            }
            let sql = format!(
                "SELECT a.id FROM accounts a JOIN srv_accounts x ON x.id = a.id
                 LEFT JOIN srv_hidden_accounts d ON d.account = a.id
                 LEFT JOIN srv_account_emails e ON e.account = a.id
                 LEFT JOIN srv_scim_users u ON u.account = a.id
                 WHERE {where_} {} ORDER BY a.handle",
                if arg.is_empty() { "AND ?1 = ''" } else { "" }
            );
            let mut st = s.conn().prepare(&sql)?;
            let ids: Vec<String> = st
                .query_map([&arg], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let start = q.start_index.unwrap_or(1).max(1);
            let count = q.count.unwrap_or(100).clamp(0, 500);
            let page: Vec<Value> = ids
                .iter()
                .skip((start - 1) as usize)
                .take(count as usize)
                .filter_map(|id| user_json(&s2, s, id).ok().flatten())
                .collect();
            Ok(
                json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
                      "totalResults": ids.len(), "startIndex": start, "itemsPerPage": page.len(),
                      "Resources": page}),
            )
        })
    })
    .await;
    match out {
        Ok(v) => scim_ok(StatusCode::OK, v),
        Err(e) => scim_err(StatusCode::BAD_REQUEST, &e.1),
    }
}

async fn scim_user(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = scim_auth(&srv, &h).await {
        return r;
    }
    let s2 = srv.clone();
    match blocking(move || s2.with_store(|s| user_json(&s2, s, &id))).await {
        Ok(Some(v)) => scim_ok(StatusCode::OK, v),
        Ok(None) => scim_err(StatusCode::NOT_FOUND, "no such user"),
        Err(e) => scim_err(StatusCode::BAD_REQUEST, &e.1),
    }
}

async fn scim_create_r(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    if let Err(r) = scim_auth(&srv, &h).await {
        return r;
    }
    let s2 = srv.clone();
    match blocking(move || s2.with_store(|s| scim_create(&s2, s, &b))).await {
        Ok((st, v)) if st == StatusCode::CONFLICT => scim_ok(st, v),
        Ok((st, v)) => scim_ok(st, v),
        Err(e) => scim_err(StatusCode::BAD_REQUEST, &e.1),
    }
}

async fn scim_change(srv: Shared, h: HeaderMap, id: String, b: Value, patch: bool) -> Response {
    if let Err(r) = scim_auth(&srv, &h).await {
        return r;
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            if user_json(&s2, s, &id)?.is_none() {
                return Ok(None);
            }
            let fields = if patch { patch_to_user(&b)? } else { b.clone() };
            scim_apply(s, &id, &fields)?;
            user_json(&s2, s, &id)
        })
    })
    .await;
    match out {
        Ok(Some(v)) => scim_ok(StatusCode::OK, v),
        Ok(None) => scim_err(StatusCode::NOT_FOUND, "no such user"),
        Err(e) => scim_err(StatusCode::BAD_REQUEST, &e.1),
    }
}

async fn scim_put(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> Response {
    scim_change(srv, h, id, b, false).await
}

async fn scim_patch(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> Response {
    scim_change(srv, h, id, b, true).await
}

/// Removing a user switches the account off; what they wrote stays.
async fn scim_delete(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = scim_auth(&srv, &h).await {
        return r;
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            if user_json(&s2, s, &id)?.is_none() {
                return Ok(false);
            }
            set_active(s, &id, false)?;
            Ok(true)
        })
    })
    .await;
    match out {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => scim_err(StatusCode::NOT_FOUND, "no such user"),
        Err(e) => scim_err(StatusCode::BAD_REQUEST, &e.1),
    }
}

async fn scim_config(State(srv): State<Shared>) -> Response {
    let _ = srv;
    scim_ok(
        StatusCode::OK,
        json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
            "patch": {"supported": true},
            "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
            "filter": {"supported": true, "maxResults": 500},
            "changePassword": {"supported": false},
            "sort": {"supported": false},
            "etag": {"supported": false},
            "authenticationSchemes": [{"type": "oauthbearertoken", "name": "Bearer token",
                "description": "A token a server admin made (POST /v1/admin/scim/tokens)"}],
        }),
    )
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/signin/sso/providers", get(r_public))
        .route("/v1/signin/sso/start", post(r_start))
        .route("/v1/signin/sso/callback", get(r_callback))
        .route("/v1/signin/sso/finish", post(r_finish))
        .route("/v1/admin/sso", get(r_admin_get).put(r_admin_put))
        .route(
            "/v1/admin/scim/tokens",
            get(r_scim_tokens).post(r_scim_token),
        )
        .route(
            "/v1/admin/scim/tokens/{id}",
            axum::routing::delete(r_scim_token_delete),
        )
        .route("/scim/v2/ServiceProviderConfig", get(scim_config))
        .route("/scim/v2/Users", get(scim_users).post(scim_create_r))
        .route(
            "/scim/v2/Users/{id}",
            get(scim_user)
                .put(scim_put)
                .patch(scim_patch)
                .delete(scim_delete),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> Provider {
        Provider {
            id: "okta".into(),
            name: "Okta".into(),
            issuer: "https://id.example.com".into(),
            client_id: "client".into(),
            client_secret: String::new(),
            domains: vec!["example.com".into()],
            provision: false,
        }
    }

    #[test]
    fn claims_are_checked() {
        let now = 1_800_000_000;
        let good = json!({"iss": "https://id.example.com", "aud": "client", "exp": now + 60,
                          "iat": now, "nonce": "n1", "sub": "u1"});
        check_claims(&good, &p(), "n1", now).unwrap();
        for (k, v) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!("other")),
            ("exp", json!(now - 120)),
            ("nonce", json!("n2")),
            ("sub", json!("")),
        ] {
            let mut c = good.clone();
            c[k] = v;
            assert!(check_claims(&c, &p(), "n1", now).is_err(), "{k}");
        }
        let mut c = good.clone();
        c["aud"] = json!(["client", "other"]);
        assert!(check_claims(&c, &p(), "n1", now).is_err());
        c["azp"] = json!("client");
        check_claims(&c, &p(), "n1", now).unwrap();
    }

    #[test]
    fn es256_tokens_are_verified() {
        use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
        let rng = aws_lc_rs::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let _ = &pkcs8;
        let kp =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
        let pubk = kp.public_key().as_ref();
        let jwks = json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": "k1",
            "x": b64(&pubk[1..33]), "y": b64(&pubk[33..65])}]});
        let head = b64(br#"{"alg":"ES256","kid":"k1"}"#);
        let body = b64(br#"{"sub":"u1"}"#);
        let sig = kp.sign(&rng, format!("{head}.{body}").as_bytes()).unwrap();
        let jwt = format!("{head}.{body}.{}", b64(sig.as_ref()));
        assert_eq!(verify_jwt(&jwt, &jwks).unwrap()["sub"], "u1");
        let forged = format!("{head}.{}.{}", b64(br#"{"sub":"u2"}"#), b64(sig.as_ref()));
        assert!(verify_jwt(&forged, &jwks).is_err());
        let none = format!("{}.{body}.", b64(br#"{"alg":"none"}"#));
        assert!(verify_jwt(&none, &jwks).is_err());
    }

    #[test]
    fn patches_become_fields() {
        let b = json!({"Operations": [
            {"op": "Replace", "path": "active", "value": "False"},
            {"op": "replace", "value": {"displayName": "Aiko T"}},
        ]});
        let u = patch_to_user(&b).unwrap();
        assert_eq!(u["active"], false);
        assert_eq!(u["displayName"], "Aiko T");
        assert!(patch_to_user(&json!({"Operations": [{"op": "remove", "path": "x"}]})).is_err());
    }
}
