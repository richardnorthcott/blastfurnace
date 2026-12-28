// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server as a remote MCP server, for Claude and ChatGPT connectors
//! (and any MCP client that speaks Streamable HTTP and OAuth 2.1).
//!
//! Add `<public URL>/mcp` as a connector, or `<public URL>/mcp?space=<id>`
//! for one workspace. The connector registers itself (RFC 7591), sends the
//! person here to sign in and allow it (PKCE, S256), and gets an access
//! token. The server then makes the connector a device of that person's
//! account, named after it ("Claude", say), with its own key, kept in the
//! encrypted database. Everything the connector does is signed by that
//! device and goes through the same tools as `blastfurnace mcp`: same
//! permissions, same prompt firewall. Signing the device out (from Devices,
//! or `disconnect_connector`) ends it at once.

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use axum::{Form, Json, Router};
use blastfurnace_client::capability::{Cap, Grants, Permission};
use blastfurnace_client::mcp::Access;
use blastfurnace_client::{Client, Session};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, DeviceKey};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_oauth_clients(
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    redirect_uris TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_oauth_codes(
    hash TEXT PRIMARY KEY,
    client TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    challenge TEXT NOT NULL,
    account TEXT NOT NULL,
    space TEXT,
    expires_at INTEGER NOT NULL,
    grants TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS srv_connectors(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    space TEXT,
    client TEXT NOT NULL,
    name TEXT NOT NULL,
    device TEXT NOT NULL,
    library_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used INTEGER,
    grants TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS srv_connector_tokens(
    hash TEXT PRIMARY KEY,
    connector TEXT NOT NULL,
    kind TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
"#;

/// Adds what tables made before permissions lack: a connector from then has
/// none beyond the defaults until its person gives them.
pub(crate) fn upgrade(s: &Store) -> Result<()> {
    for table in ["srv_oauth_codes", "srv_connectors"] {
        let has: i64 = s.conn().query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = 'grants'",
            [table],
            |r| r.get(0),
        )?;
        if has == 0 {
            s.conn().execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN grants TEXT NOT NULL DEFAULT ''"
            ))?;
        }
    }
    Ok(())
}

/// What a connector was given, as kept: names between commas. One that can
/// no longer be given is dropped.
fn grants_of(kept: &str) -> Grants {
    let known: Vec<&str> = Grants::grantable(false)
        .map(Cap::name)
        .filter(|n| kept.split(',').any(|k| k == *n))
        .collect();
    Grants::parse(known, false).unwrap_or_default()
}

/// An access token lasts an hour, used or not.
const ACCESS_TTL_MS: i64 = 3_600_000;

fn sha(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

fn base(srv: &crate::Server) -> String {
    srv.config.public_url.trim_end_matches('/').to_string()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The workspace a resource URL names (`…/mcp?space=s_…`).
fn space_of_resource(resource: &str) -> Option<String> {
    let q = resource.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix("space="))
        .map(|v| v.to_string())
        .filter(|v| !v.is_empty())
}

/// Clients started by this server, kept for the life of the process.
fn clients() -> &'static Mutex<HashMap<String, Arc<Client>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Client>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn library_dir(srv: &crate::Server, id: &str) -> std::path::PathBuf {
    match &srv.config.data_dir {
        Some(d) => d.join("connectors").join(id),
        None => std::env::temp_dir()
            .join(format!(
                "blastfurnace-connectors-{}",
                srv.bot.key.public().id()
            ))
            .join(id),
    }
}

pub(crate) fn self_url(srv: &crate::Server) -> String {
    srv.self_url
        .lock()
        .ok()
        .and_then(|u| u.clone())
        .unwrap_or_else(|| base(srv))
}

// MARK: discovery

async fn resource_meta(State(srv): State<Shared>, h: HeaderMap, uri: Uri) -> Json<Value> {
    let b = crate::reach::base_for(&srv, &h, &uri);
    Json(json!({
        "resource": format!("{b}/mcp"),
        "authorization_servers": [b],
        "bearer_methods_supported": ["header"],
        "resource_name": format!("Blastfurnace ({})", srv.config.name),
    }))
}

async fn auth_meta(State(srv): State<Shared>, h: HeaderMap, uri: Uri) -> Json<Value> {
    let b = crate::reach::base_for(&srv, &h, &uri);
    Json(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/oauth/authorize"),
        "token_endpoint": format!("{b}/oauth/token"),
        "registration_endpoint": format!("{b}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": std::iter::once("blastfurnace")
            .chain(Grants::grantable(false).map(Cap::name))
            .collect::<Vec<_>>(),
    }))
}

// MARK: registration

fn redirect_ok(u: &str) -> bool {
    // What people are shown is the host the browser goes to.
    let host = crate::forge_write::host_of(u);
    (u.starts_with("https://") && !host.is_empty())
        || (u.starts_with("http://")
            && matches!(host.split(':').next(), Some("localhost" | "127.0.0.1")))
}

async fn register(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    if !srv.rate_ok("oauth-register", &addr, &h) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "slow_down"})),
        )
            .into_response();
    }
    let uris: Vec<String> = b["redirect_uris"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_string))
        .collect();
    if uris.is_empty() || uris.len() > 10 || !uris.iter().all(|u| redirect_ok(u) && u.len() < 1000)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_redirect_uri", "error_description": "https redirect URIs only (or localhost)"})),
        )
            .into_response();
    }
    let name: String = b["client_name"]
        .as_str()
        .unwrap_or("An MCP client")
        .chars()
        .take(60)
        .collect();
    let id = new_id("oc");
    let (id2, name2, uris2) = (id.clone(), name.clone(), uris.clone());
    let r = blocking(move || {
        srv.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_oauth_clients(id, name, redirect_uris, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id2, name2, serde_json::to_string(&uris2)?, now_ms()],
            )?;
            Ok(())
        })
    })
    .await;
    if r.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": id, "client_name": name, "redirect_uris": uris,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        })),
    )
        .into_response()
}

// MARK: authorize

#[derive(Deserialize, Clone, Default)]
struct AuthQ {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    // The form's own fields.
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    space: Option<String>,
    /// The ticked boxes, `grant_<name>`.
    #[serde(flatten)]
    rest: HashMap<String, String>,
}

impl AuthQ {
    fn granted(&self) -> Grants {
        let names: Vec<&str> = Grants::grantable(false)
            .map(Cap::name)
            .filter(|n| self.rest.contains_key(&format!("grant_{n}")))
            .collect();
        Grants::parse(names, false).unwrap_or_default()
    }
}

/// The client's name, once the request is known to be well formed.
fn check_request(s: &Store, q: &AuthQ) -> Result<String> {
    ensure!(q.response_type == "code", "response_type must be code");
    ensure!(
        q.code_challenge_method == "S256" && q.code_challenge.len() >= 43,
        "a PKCE code_challenge (S256) is required"
    );
    let (name, uris): (String, String) = s
        .conn()
        .query_row(
            "SELECT name, redirect_uris FROM srv_oauth_clients WHERE id = ?1",
            [&q.client_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("unknown client; add the connector again")?;
    let uris: Vec<String> = serde_json::from_str(&uris)?;
    ensure!(
        uris.contains(&q.redirect_uri),
        "that redirect_uri isn't registered"
    );
    Ok(name)
}

fn page(body: &str) -> Response {
    let html = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Blastfurnace</title>\
         <body style=\"font: 16px/1.5 system-ui; max-width: 26em; margin: 3em auto; padding: 0 1em\">{body}</body>"
    );
    (
        [
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        Html(html),
    )
        .into_response()
}

fn form(q: &AuthQ, client: &str, space: Option<(String, String)>, error: Option<&str>) -> Response {
    let hidden: String = [
        ("response_type", q.response_type.as_str()),
        ("client_id", &q.client_id),
        ("redirect_uri", &q.redirect_uri),
        ("code_challenge", &q.code_challenge),
        ("code_challenge_method", &q.code_challenge_method),
        ("state", q.state.as_deref().unwrap_or("")),
        ("resource", q.resource.as_deref().unwrap_or("")),
        ("scope", q.scope.as_deref().unwrap_or("")),
        ("space", space.as_ref().map(|s| s.0.as_str()).unwrap_or("")),
    ]
    .iter()
    .map(|(k, v)| format!("<input type=hidden name={k} value=\"{}\">", esc(v)))
    .collect();
    let where_ = match &space {
        Some((_, name)) => format!("the <b>{}</b> workspace", esc(name)),
        None => "all your workspaces".into(),
    };
    let err = error
        .map(|e| format!("<p style=\"color:#b00\">{}</p>", esc(e)))
        .unwrap_or_default();
    // Nothing is ticked for the person, whatever the client asked for.
    let asked: Vec<&str> = q.scope.as_deref().unwrap_or("").split(' ').collect();
    let ticked = q.granted();
    let boxes: String = Grants::grantable(false)
        .map(|c| {
            format!(
                "<label style=\"display:block\"><input type=checkbox name=grant_{n}{on}> {w}{a}</label>",
                n = c.name(),
                on = if ticked.has(c) { " checked" } else { "" },
                w = esc(c.words()),
                a = if asked.contains(&c.name()) { " <i>(asked for)</i>" } else { "" },
            )
        })
        .collect();
    page(&format!(
        "<h2>Connect {client}</h2>\
         <p><b>{client}</b> wants to work in {where_} as you: read and search, post and reply, write notes, and report on its own runs. \
         It gets its own device on your account, which you can sign out at any time.</p>\
         <p style=\"border:1px solid #b60;padding:.7em\">Access goes to <b>{to}</b>. Anyone can register an app under any name, \
         and this server hasn't checked this one. Go on only if you started this from {client} yourself.</p>{err}\
         <form method=post action=\"/oauth/authorize\">{hidden}\
         <p><label>Handle<br><input name=handle autocomplete=username required style=\"width:100%\"></label></p>\
         <p><label>Password<br><input name=password type=password autocomplete=current-password required style=\"width:100%\"></label></p>\
         <fieldset style=\"border:1px solid #8884; border-radius:6px\"><legend>Also let it</legend>{boxes}\
         <small>You can change these later. It can never use your password or keys, or change your account or this server's settings.</small></fieldset>\
         <p><button>Allow</button></p></form>",
        client = esc(client),
        to = esc(&goes_to(&q.redirect_uri))
    ))
}

/// Where the sign-in's answer goes, for the person to read.
fn goes_to(redirect: &str) -> String {
    match crate::forge_write::host_of(redirect) {
        h if h.is_empty() => "an unknown address".into(),
        h if matches!(h.split(':').next(), Some("localhost" | "127.0.0.1")) => {
            "a program on this computer".into()
        }
        h => h,
    }
}

fn space_named(s: &Store, id: &str) -> Result<Option<(String, String)>> {
    Ok(s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .map(|n| (id.to_string(), n)))
}

async fn authorize_page(State(srv): State<Shared>, Query(q): Query<AuthQ>) -> Response {
    let r = blocking(move || {
        srv.with_store(|s| {
            let client = check_request(s, &q)?;
            let space = match q.resource.as_deref().and_then(space_of_resource) {
                Some(sp) => Some(space_named(s, &sp)?.context("no such workspace on this server")?),
                None => None,
            };
            Ok(form(&q, &client, space, None))
        })
    })
    .await;
    match r {
        Ok(p) => p,
        Err(e) => page(&format!(
            "<p>This sign-in link doesn't work: {}</p>",
            esc(&e.1)
        )),
    }
}

async fn authorize_post(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Form(q): Form<AuthQ>,
) -> Response {
    if !srv.rate_ok("login", &addr, &h) {
        return page("<p>Too many attempts; try again in a few minutes.</p>");
    }
    let ip = addr.ip();
    let r = blocking(move || {
        let ahead = db::Ahead::of(&srv, q.password.as_deref().unwrap_or(""), |_| {
            Ok(q.handle.clone().unwrap_or_default())
        });
        srv.with_store(|s| {
            let client = check_request(s, &q)?;
            let space = match q.space.as_deref().filter(|v| !v.is_empty()) {
                Some(sp) => Some(space_named(s, sp)?.context("no such workspace")?),
                None => None,
            };
            let handle = q.handle.clone().unwrap_or_default();
            let Some(account) = db::check_password_ahead(s, handle.trim_start_matches('@'), q.password.as_deref().unwrap_or(""), &ahead)? else {
                db::audit(s, "-", "connector_login_failed", &format!("{} from {ip}", handle.chars().take(40).collect::<String>()))?;
                return Ok(Err(form(&q, &client, space, Some("Wrong handle or password."))));
            };
            if let Some((sp, _)) = &space {
                if s.role(sp, &account)?.is_none() {
                    return Ok(Err(form(&q, &client, space.clone(), Some("You're not in that workspace."))));
                }
            }
            let code = db::random_token();
            s.conn().execute(
                "INSERT INTO srv_oauth_codes(hash, client, redirect_uri, challenge, account, space, expires_at, grants) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![sha(&code), q.client_id, q.redirect_uri, q.code_challenge, account, space.as_ref().map(|x| x.0.clone()), now_ms() + 5 * 60_000, q.granted().names().join(",")],
            )?;
            let sep = if q.redirect_uri.contains('?') { '&' } else { '?' };
            let mut to = format!("{}{sep}code={}", q.redirect_uri, enc(&code));
            if let Some(st) = q.state.as_deref().filter(|v| !v.is_empty()) {
                to.push_str(&format!("&state={}", enc(st)));
            }
            Ok(Ok(to))
        })
    })
    .await;
    match r {
        Ok(Ok(to)) => Redirect::to(&to).into_response(),
        Ok(Err(p)) => p,
        Err(e) => page(&format!("<p>That didn't work: {}</p>", esc(&e.1))),
    }
}

// MARK: tokens

#[derive(Deserialize)]
struct TokenReq {
    grant_type: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    code_verifier: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn oauth_error(code: &str, desc: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error": code, "error_description": desc})),
    )
        .into_response()
}

/// A refresh token turns over at each use, so it lasts the app idle limit
/// (30 days) unused; the chain ends at the app absolute limit (90 days)
/// after the person allowed the connector, who then allows it again.
fn refresh_until(s: &Store, connector: &str, now: i64) -> Result<i64> {
    let p = crate::sessions::policy();
    let made: i64 = s.conn().query_row(
        "SELECT created_at FROM srv_connectors WHERE id = ?1",
        [connector],
        |r| r.get(0),
    )?;
    Ok((now + p.app_idle).min(made + p.app_absolute))
}

/// What a connector may reach, read afresh for every request.
fn access_of(s: &Store, id: &str) -> Result<Access> {
    Ok(s.conn().query_row(
        "SELECT space, grants FROM srv_connectors WHERE id = ?1",
        [id],
        |r| {
            Ok(Access {
                space: r.get(0)?,
                grants: grants_of(&r.get::<_, String>(1)?),
                only: None,
            })
        },
    )?)
}

fn issue_at(s: &Store, connector: &str, now: i64) -> Result<Value> {
    let access = db::random_token();
    let refresh = db::random_token();
    let until = refresh_until(s, connector, now)?;
    let scope = std::iter::once("blastfurnace")
        .chain(access_of(s, connector)?.grants.names())
        .collect::<Vec<_>>()
        .join(" ");
    s.conn().execute(
        "INSERT INTO srv_connector_tokens(hash, connector, kind, expires_at) VALUES (?1, ?2, 'access', ?3), (?4, ?2, 'refresh', ?5)",
        params![sha(&access), connector, (now + ACCESS_TTL_MS).min(until), sha(&refresh), until],
    )?;
    s.conn().execute(
        "DELETE FROM srv_connector_tokens WHERE expires_at < ?1",
        [now],
    )?;
    Ok(json!({
        "access_token": access, "token_type": "Bearer", "expires_in": ACCESS_TTL_MS / 1000,
        "refresh_token": refresh, "scope": scope,
    }))
}

/// Makes the connector a device of the account, with its own library.
fn create_connector(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    space: Option<&str>,
    client: &str,
    grants: &Grants,
) -> Result<String> {
    let client_name: String = s.conn().query_row(
        "SELECT name FROM srv_oauth_clients WHERE id = ?1",
        [client],
        |r| r.get(0),
    )?;
    let space_name = match space {
        Some(sp) => space_named(s, sp)?.map(|x| x.1),
        None => None,
    };
    let name = match &space_name {
        Some(n) => format!("{client_name} ({n})"),
        None => client_name.clone(),
    };
    let key = DeviceKey::generate();
    let device = db::register_device(s, account, &key.public().to_b64(), &name)?;
    let id = new_id("cn");
    let mut lib = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut lib);
    let a = s.account(account)?.context("no such account")?;
    let sess = Session {
        server: self_url(srv),
        token: crate::sessions::issue_internal(s, account, &device)?,
        account: account.into(),
        handle: a.handle,
        name: a.name,
        device: device.clone(),
        admin: false,
    };
    let c = Client::open(&library_dir(srv, &id), &lib)?;
    // The server keeps this library: it must never hold MLS keys, or the
    // server could read encrypted spaces through it.
    c.disable_e2ee()?;
    c.set_server_side();
    c.adopt(&sess, &key)?;
    clients()
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .insert(id.clone(), Arc::new(c));
    s.conn().execute(
        "INSERT INTO srv_connectors(id, account, space, client, name, device, library_key, created_at, grants) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, account, space, client, name, device, hex::encode(lib), now_ms(), grants.names().join(",")],
    )?;
    db::audit(
        s,
        account,
        "connector_added",
        &format!("{id} {name} device {device} may {}", may(grants)),
    )?;
    Ok(id)
}

fn may(g: &Grants) -> String {
    match g.names().as_slice() {
        [] => "(defaults only)".into(),
        n => n.join(","),
    }
}

async fn token(State(srv): State<Shared>, Form(t): Form<TokenReq>) -> Response {
    let r = blocking(move || {
        srv.with_store(|s| {
            match t.grant_type.as_str() {
                "authorization_code" => {
                    let code = t.code.clone().unwrap_or_default();
                    #[allow(clippy::type_complexity)]
                    let row: Option<(String, String, String, String, Option<String>, i64, String)> = s
                        .conn()
                        .query_row(
                            "SELECT client, redirect_uri, challenge, account, space, expires_at, grants FROM srv_oauth_codes WHERE hash = ?1",
                            [sha(&code)],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                        )
                        .optional()?;
                    // A code works once.
                    s.conn().execute("DELETE FROM srv_oauth_codes WHERE hash = ?1 OR expires_at < ?2", params![sha(&code), now_ms()])?;
                    let Some((client, redirect, challenge, account, space, exp, grants)) = row else {
                        return Ok(Err(("invalid_grant", "unknown or used code")));
                    };
                    if exp < now_ms()
                        || t.client_id.as_deref() != Some(client.as_str())
                        || t.redirect_uri.as_deref() != Some(redirect.as_str())
                    {
                        return Ok(Err(("invalid_grant", "that code is for another client or has expired")));
                    }
                    let verifier = t.code_verifier.clone().unwrap_or_default();
                    let got = base64::Engine::encode(
                        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                        Sha256::digest(verifier.as_bytes()),
                    );
                    if !bool::from(subtle::ConstantTimeEq::ct_eq(got.as_bytes(), challenge.as_bytes())) {
                        return Ok(Err(("invalid_grant", "PKCE check failed")));
                    }
                    let id = create_connector(&srv, s, &account, space.as_deref(), &client, &grants_of(&grants))?;
                    Ok(Ok(issue_at(s, &id, now_ms())?))
                }
                "refresh_token" => {
                    let rt = t.refresh_token.clone().unwrap_or_default();
                    let id: Option<String> = s
                        .conn()
                        .query_row(
                            "SELECT connector FROM srv_connector_tokens WHERE hash = ?1 AND kind = 'refresh' AND expires_at > ?2",
                            params![sha(&rt), now_ms()],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if id.is_none() {
                        used_again(s, &rt)?;
                    }
                    let Some(id) = id.filter(|id| live(s, id).unwrap_or(false)) else {
                        return Ok(Err(("invalid_grant", "sign in again")));
                    };
                    let client: String = s.conn().query_row(
                        "SELECT client FROM srv_connectors WHERE id = ?1",
                        [&id],
                        |r| r.get(0),
                    )?;
                    if t.client_id.as_deref().is_some_and(|c| c != client) {
                        return Ok(Err(("invalid_grant", "that token is another client's")));
                    }
                    if refresh_until(s, &id, now_ms())? <= now_ms() {
                        return Ok(Err(("invalid_grant", "allowed too long ago; sign in again")));
                    }
                    // Refresh tokens turn over each time; a used one is
                    // remembered (see `used_again`).
                    s.conn().execute(
                        "UPDATE srv_connector_tokens SET kind = 'used:' || ?2 WHERE hash = ?1",
                        params![sha(&rt), now_ms()],
                    )?;
                    Ok(Ok(issue_at(s, &id, now_ms())?))
                }
                _ => Ok(Err(("unsupported_grant_type", "authorization_code or refresh_token"))),
            }
        })
    })
    .await;
    match r {
        Ok(Ok(v)) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(),
        Ok(Err((c, d))) => oauth_error(c, d),
        Err(e) => oauth_error("server_error", &e.1),
    }
}

/// A refresh token that was already used, shown again: someone else has a
/// copy, and there is no telling who is the app, so both sign in again. An
/// app that asks twice at once, or tries again when an answer got lost, is
/// only refused.
fn used_again(s: &Store, token: &str) -> Result<()> {
    let row: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT connector, kind FROM srv_connector_tokens WHERE hash = ?1 AND kind LIKE 'used:%'",
            [sha(token)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((connector, kind)) = row {
        let at: i64 = kind[5..].parse().unwrap_or(0);
        if now_ms() - at > 60_000 {
            s.conn().execute(
                "DELETE FROM srv_connector_tokens WHERE connector = ?1",
                [connector],
            )?;
        }
    }
    Ok(())
}

/// The connector exists and its device isn't signed out.
fn live(s: &Store, id: &str) -> Result<bool> {
    let dev: Option<String> = s
        .conn()
        .query_row(
            "SELECT device FROM srv_connectors WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match dev {
        Some(d) => s.device(&d)?.is_some_and(|d| !d.revoked),
        None => false,
    })
}

/// A connector, found by one of its live access tokens: `(id, account,
/// device, client, what it may reach)`. Uploads and the REST writes take the same
/// token as `/mcp` (see `integrations`).
pub(crate) type Found = (String, String, String, Arc<Client>, Access);

/// The connector of an access token live at `now`.
fn access_at(s: &Store, tok: &str, now: i64) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT connector FROM srv_connector_tokens WHERE hash = ?1 AND kind = 'access' AND expires_at > ?2",
            params![sha(tok), now],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn by_access_token(srv: &crate::Server, s: &Store, tok: &str) -> Result<Option<Found>> {
    let id = access_at(s, tok, now_ms())?;
    let Some(id) = id.filter(|id| live(s, id).unwrap_or(false)) else {
        return Ok(None);
    };
    let (account, device): (String, String) = s.conn().query_row(
        "SELECT account, device FROM srv_connectors WHERE id = ?1",
        [&id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if crate::areas::limited(s, &account)? {
        return Ok(None);
    }
    s.conn().execute(
        "UPDATE srv_connectors SET last_used = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )?;
    let client = client_for(srv, s, &id)?;
    let access = access_of(s, &id)?;
    Ok(Some((id, account, device, client, access)))
}

// MARK: /mcp

fn unauthorized(srv: &crate::Server, h: &HeaderMap, uri: &Uri) -> Response {
    let meta = format!(
        "{}/.well-known/oauth-protected-resource",
        crate::reach::base_for(srv, h, uri)
    );
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!("Bearer resource_metadata=\"{meta}\""),
        )],
        Json(json!({"error": "invalid_token"})),
    )
        .into_response()
}

/// The connector's client, opened (and its session renewed) when needed.
fn client_for(srv: &crate::Server, s: &Store, id: &str) -> Result<Arc<Client>> {
    let (account, device, key): (String, String, String) = s.conn().query_row(
        "SELECT account, device, library_key FROM srv_connectors WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if let Some(c) = clients()
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .get(id)
    {
        return Ok(c.clone());
    }
    let lib: [u8; 32] = hex::decode(&key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("bad library key"))?;
    let c = Client::open(&library_dir(srv, id), &lib)?;
    c.disable_e2ee()?;
    c.set_server_side();
    // A fresh session token each time the server starts.
    let mut sess = c
        .session()?
        .context("the connector lost its session; add it again")?;
    sess.token = crate::sessions::issue_internal(s, &account, &device)?;
    sess.server = self_url(srv);
    c.adopt_session(&sess)?;
    let c = Arc::new(c);
    clients()
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .insert(id.to_string(), c.clone());
    Ok(c)
}

async fn mcp_post(State(srv): State<Shared>, h: HeaderMap, uri: Uri, body: String) -> Response {
    let Some(tok) = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string)
    else {
        return unauthorized(&srv, &h, &uri);
    };
    // An outside agent's own token: it acts as its bot (`apps::mcp_access`).
    let agent = tok
        .starts_with(crate::apps::APP_TOKEN_PREFIX)
        .then(|| tok.clone());
    let s2 = srv.clone();
    let found = blocking(move || {
        s2.with_store(|s| {
            if tok.starts_with(crate::apps::APP_TOKEN_PREFIX) {
                let Some((id, client, access)) = crate::apps::mcp_access(&s2, s, &tok)? else {
                    return Ok(None);
                };
                crate::desk::limit(&format!("am:{id}"), 120, 60_000)?;
                return Ok(Some((client, access)));
            }
            let id: Option<String> = s
                .conn()
                .query_row(
                    "SELECT connector FROM srv_connector_tokens WHERE hash = ?1 AND kind = 'access' AND expires_at > ?2",
                    params![sha(&tok), now_ms()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = id.filter(|id| live(s, id).unwrap_or(false)) else {
                return Ok(None);
            };
            s.conn().execute("UPDATE srv_connectors SET last_used = ?2 WHERE id = ?1", params![id, now_ms()])?;
            Ok(Some((client_for(&s2, s, &id)?, access_of(s, &id)?)))
        })
    })
    .await;
    let (client, access) = match found {
        Ok(Some(x)) => x,
        Ok(None) => return unauthorized(&srv, &h, &uri),
        Err(e) => {
            let code = match e.0 {
                StatusCode::TOO_MANY_REQUESTS => e.0,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            return (code, Json(json!({"error": e.1}))).into_response();
        }
    };
    let msg: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return Json(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}}))
                .into_response()
        }
    };
    let s2 = srv.clone();
    let out = tokio::task::spawn_blocking(move || {
        let calls = |m: &Value| m["method"] == "tools/call";
        let any_call = match &msg {
            Value::Array(a) => a.iter().any(calls),
            m => calls(m),
        };
        if any_call {
            let _ = client.call(&json!({"action": "sync"}));
        }
        let handle = |m: &Value| match &agent {
            Some(tok) => agent_handle(&s2, tok, &client, m, &access),
            None => blastfurnace_client::mcp::handle(&client, m, &access),
        };
        let out = match &msg {
            Value::Array(a) => {
                let r: Vec<Value> = a.iter().filter_map(handle).collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            m => handle(m),
        };
        if any_call {
            // Send what the tools queued.
            let _ = client.call(&json!({"action": "sync"}));
        }
        out
    })
    .await
    .unwrap_or(None);
    match out {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// One message from an outside agent: the usual tools, and one to answer
/// what woke it.
fn agent_handle(
    srv: &Shared,
    tok: &str,
    client: &Client,
    m: &Value,
    access: &Access,
) -> Option<Value> {
    use crate::apps::{answer_over_mcp, answer_tool, ANSWER_TOOL};
    let can_post = access
        .only
        .as_ref()
        .is_none_or(|o| o.contains(&Cap::PublishMessages));
    if can_post && m["method"] == "tools/call" && m["params"]["name"] == ANSWER_TOOL {
        let id = m.get("id").cloned()?;
        let r = answer_over_mcp(srv, tok, &m["params"]["arguments"]);
        srv.notify_pub();
        let (text, bad) = match r {
            Ok(v) => (v.to_string(), false),
            Err(e) => (e.to_string(), true),
        };
        return Some(json!({"jsonrpc": "2.0", "id": id,
            "result": {"content": [{"type": "text", "text": text}], "isError": bad}}));
    }
    let mut out = blastfurnace_client::mcp::handle(client, m, access)?;
    if can_post && m["method"] == "tools/list" {
        if let Some(t) = out["result"]["tools"].as_array_mut() {
            t.insert(0, answer_tool());
        }
    }
    Some(out)
}

async fn mcp_get() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

// MARK: managing connectors

pub fn list(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, space, name, device, created_at, last_used, grants FROM srv_connectors WHERE account = ?1 ORDER BY created_at",
    )?;
    let rows: Vec<Value> = q
        .query_map([account], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "space": r.get::<_, Option<String>>(1)?, "name": r.get::<_, String>(2)?,
                      "device": r.get::<_, String>(3)?, "created_at": r.get::<_, i64>(4)?, "last_used": r.get::<_, Option<i64>>(5)?,
                      "grants": grants_of(&r.get::<_, String>(6)?).names()}))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for mut v in rows {
        let dev = v["device"].as_str().unwrap_or("").to_string();
        v["live"] = json!(s.device(&dev)?.is_some_and(|d| !d.revoked));
        out.push(v);
    }
    Ok(json!(out))
}

/// Sets what a connector may do beyond the defaults; it counts from its
/// next request. Only the person, at a device of their own: never the
/// connector, another one, or an agent's account.
fn set_grants(s: &Store, a: &crate::Authed, id: &str, names: &[String]) -> Result<Value> {
    ensure!(
        !crate::integrations::is_server_device(s, &a.device)?
            && !s.account(&a.account)?.is_some_and(|x| x.agent),
        "forbidden: only a person, in the app, says what a connector may do"
    );
    let g = Grants::parse(names.iter().map(String::as_str), false)?;
    let n = s.conn().execute(
        "UPDATE srv_connectors SET grants = ?3 WHERE id = ?1 AND account = ?2",
        params![id, a.account, g.names().join(",")],
    )?;
    ensure!(n > 0, "not found: no such connector");
    db::audit(
        s,
        &a.account,
        "connector_grants",
        &format!("{id} may {}", may(&g)),
    )?;
    Ok(json!({"id": id, "grants": g.names()}))
}

pub fn remove(srv: &crate::Server, s: &Store, account: &str, id: &str) -> Result<()> {
    let dev: String = s
        .conn()
        .query_row(
            "SELECT device FROM srv_connectors WHERE id = ?1 AND account = ?2",
            params![id, account],
            |r| r.get(0),
        )
        .optional()?
        .context("no such connector")?;
    if s.device(&dev)?.is_some_and(|d| !d.revoked) {
        db::revoke_device(s, account, &dev)?;
    }
    s.conn().execute(
        "DELETE FROM srv_connector_tokens WHERE connector = ?1",
        [id],
    )?;
    s.conn()
        .execute("DELETE FROM srv_connectors WHERE id = ?1", [id])?;
    if let Ok(mut c) = clients().lock() {
        if let Some(c) = c.remove(id) {
            // Its blocking HTTP client can't be dropped on the async runtime.
            std::thread::spawn(move || drop(c));
        }
    }
    let _ = std::fs::remove_dir_all(library_dir(srv, id));
    db::audit(s, account, "connector_removed", id)?;
    Ok(())
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account))).await?,
    ))
}

#[derive(Deserialize)]
struct GrantsReq {
    grants: Vec<String>,
}

async fn grants_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<GrantsReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_grants(s, &a, &id, &b.grants))).await?,
    ))
}

/// What a person can give a connector, with words to show beside each.
async fn grantable_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    let list = |p: Permission| -> Vec<Value> {
        Cap::ALL
            .iter()
            // A connector has nothing of a person's own computer, so what
            // agents there always have isn't its to be told about.
            .filter(|c| c.permission() == p && !(p == Permission::Scoped && c.local()))
            .map(|c| json!({"name": c.name(), "words": c.words()}))
            .collect()
    };
    Ok(Json(json!({
        "always": list(Permission::Scoped),
        "grantable": list(Permission::Grant),
        "never": list(Permission::Denied),
    })))
}

async fn remove_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| remove(&s2, s, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource_meta))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_meta),
        )
        .route("/.well-known/oauth-authorization-server", get(auth_meta))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize_page).post(authorize_post))
        .route("/oauth/token", post(token))
        .route("/mcp", post(mcp_post).get(mcp_get))
        .route("/v1/connectors", get(list_route))
        .route("/v1/connectors/permissions", get(grantable_route))
        .route("/v1/connectors/{id}", delete(remove_route))
        .route("/v1/connectors/{id}/grants", put(grants_route))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{DAY, HOUR};

    /// A database from before permissions: its connectors keep working with
    /// nothing given, and a grant that can't be given counts for nothing.
    #[test]
    fn connectors_from_before_grants_have_none() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("t.db"), &[1u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        for t in ["srv_oauth_codes", "srv_connectors"] {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {t} DROP COLUMN grants"))
                .unwrap();
        }
        let add = "INSERT INTO srv_connectors(id, account, client, name, device, library_key, created_at) VALUES (?1, 'a', 'c', 'Claude', 'd', 'k', 1)";
        s.conn().execute(add, ["old"]).unwrap();
        upgrade(&s).unwrap();
        upgrade(&s).unwrap();
        assert_eq!(access_of(&s, "old").unwrap().grants, Grants::default());
        s.conn()
            .execute(
                "UPDATE srv_connectors SET grants = 'tasks,read_files,credentials,gone'",
                [],
            )
            .unwrap();
        assert_eq!(access_of(&s, "old").unwrap().grants.names(), ["tasks"]);
    }

    #[test]
    fn access_lasts_an_hour_and_the_chain_ninety_days() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("t.db"), &[1u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        let t0 = 1_000_000;
        s.conn()
            .execute(
                "INSERT INTO srv_connectors(id, account, client, name, device, library_key, created_at)
                 VALUES ('cn_1', 'a_1', 'c', 'n', 'd_1', '', ?1)",
                [t0],
            )
            .unwrap();
        let live = |t: &Value, now| {
            access_at(&s, t["access_token"].as_str().unwrap(), now)
                .unwrap()
                .is_some()
        };
        let t = issue_at(&s, "cn_1", t0).unwrap();
        assert!(live(&t, t0 + HOUR - 1));
        assert!(!live(&t, t0 + HOUR));
        // Refreshing: 30 days unused, never past 90 from the start.
        assert_eq!(refresh_until(&s, "cn_1", t0).unwrap(), t0 + 30 * DAY);
        let end = t0 + 90 * DAY;
        assert_eq!(refresh_until(&s, "cn_1", end - DAY).unwrap(), end);
        let last = issue_at(&s, "cn_1", end - 60_000).unwrap();
        assert!(live(&last, end - 1));
        assert!(!live(&last, end), "not past the chain's end");
    }
}
