// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Blastfurnace reference server.
//!
//! It hosts spaces: it checks and orders every event, keeps the encrypted
//! log, and hands each member's devices the events of their spaces with a
//! long-poll. It never needs to read a device's secret key, and clients
//! check every event's signature, so the server can't put words in anyone's
//! mouth.

pub mod acme;
pub mod admin;
pub mod ai;
pub mod ai_lend;
pub mod algorand;
pub mod anchor;
pub mod apps;
pub mod areas;
pub mod attachments;
pub mod automod;
pub mod avatars;
pub mod backup;
pub mod basecamp;
pub mod bellows;
mod body;
pub mod bonjour;
pub mod bookings;
mod bridge;
pub mod budgets;
pub mod calendar;
pub mod changes;
pub mod chat;
pub mod client_approvals;
pub mod coderabbit;
pub mod commissions;
pub mod community;
pub mod connect;
pub mod daily_reports;
pub mod dashboard;
pub mod db;
pub mod desk;
pub mod device_logs;
pub mod dht;
pub mod directory;
pub mod e2ee;
pub mod errors;
pub mod everyday;
pub mod federation;
pub mod files;
pub mod floor;
pub mod flux;
pub mod forge;
pub mod forge_flow;
pub mod forge_gitcafe;
pub mod forge_heat;
pub mod forge_prs;
pub mod forge_queue;
pub mod forge_releases;
pub mod forge_stacks;
pub mod forge_tasks;
pub mod forge_write;
pub mod forms;
pub mod guard;
pub mod hidden;
mod hook_dash0;
mod hook_frontierstack;
pub mod hosting;
pub mod hub;
pub mod integration_events;
pub mod integrations;
pub mod isolation;
pub mod jobs;
pub mod keys;
pub mod library;
pub mod logs;
pub mod machines;
pub mod mail;
pub mod mail_asks;
pub mod mcp;
mod mcp_changes;
pub mod meetings;
pub mod mesh;
pub mod mfa;
pub mod needs;
pub mod onboarding;
pub mod outbound;
pub mod outside;
pub mod passkey;
pub mod perms;
pub mod portfolios;
pub mod proof_switch;
pub mod quotas;
pub mod radicle;
pub mod reach;
pub mod readstate;
pub mod roles;
pub mod routing;
pub mod sandboxes;
pub mod scheduled;
pub mod search;
pub mod secrets;
pub mod sessions;
pub mod setup;
mod signin_code;
mod signoffs;
pub mod signpost;
pub mod skills;
pub mod slack;
pub mod smelter;
pub mod spend;
pub mod sprint_auto;
pub mod sso;
pub mod standing;
pub mod still_here;
pub(crate) mod t3_groups;
pub mod t3code;
pub mod tailscale;
pub mod teams;
pub mod terminals;
pub mod tls;
pub mod tongs;
pub mod tools;
pub mod tools_down;
pub mod tuyeres;
pub mod unfurl;
pub mod unlisted;
pub mod upkeep;
pub mod voice;
pub mod web;
pub mod weld;
pub mod workflow;
pub mod workload;

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::capabilities::Capabilities;
use blastfurnace_proto::Signed;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub struct Config {
    pub name: String,
    /// Anyone may create an account (otherwise: the first account, or an invite).
    pub open_registration: bool,
    /// Public base URL, used in webhook URLs.
    pub public_url: String,
    /// Keep the team's memory as plain Markdown files here (an Obsidian
    /// vault, say) instead of in the encrypted database.
    pub memory_vault: Option<std::path::PathBuf>,
    /// Keep the Library as plain Markdown files here instead of in the database.
    pub library_vault: Option<std::path::PathBuf>,
    /// Publish a signpost to this server on BitTorrent's public DHT.
    pub signpost: bool,
    /// Signpost keys (hex) to find Blastfurnace nodes through.
    pub signpost_keys: Vec<String>,
    /// Where the server keeps its files (encrypted logs go in logs/).
    pub data_dir: Option<std::path::PathBuf>,
    /// Blastfurnace nodes to join the discovery table through.
    pub dht_peers: Vec<String>,
}

/// Requests counted by what they are and where from: since when, how many.
type Buckets = HashMap<(&'static str, IpAddr), (Instant, u32)>;

pub struct Server {
    store: Mutex<Store>,
    pub(crate) bot: db::Bot,
    /// The log's newest entry, for clients waiting for news.
    seq: watch::Sender<i64>,
    /// Something was done, in the log or beside it (a queued workflow
    /// trigger, a sandbox to start): wakes this server's own work.
    pub(crate) stir: watch::Sender<()>,
    pub config: Config,
    limiter: Mutex<Buckets>,
    pub(crate) dht: Mutex<Option<dht::State>>,
    /// Whether anyone may make an account now: `open_registration` at start,
    /// then the admin's setting.
    open: std::sync::atomic::AtomicBool,
    /// Whether the server is hidden (`unlisted`).
    hidden: watch::Sender<bool>,
    /// What this server speaks, sent at `/.well-known/blastfurnace`.
    pub capabilities: Capabilities,
    /// A plain-HTTP address of this server on this machine, for clients the
    /// server runs itself (connectors).
    pub(crate) self_url: Mutex<Option<String>>,
    /// Who is in which voice room, and their signalling.
    pub(crate) voice: voice::Live,
    /// The dashboard's links, sessions and remembered measurements.
    pub(crate) dash: dashboard::Live,
    /// How the server stands on its Tailscale network.
    pub(crate) tailnet: Mutex<reach::Tailnet>,
    /// What goes on over other networks than the internet.
    pub(crate) mesh: mesh::Mesh,
    /// Whether the server has its first admin (`setup`).
    setup: watch::Sender<bool>,
    /// The accounts limited to areas (`areas`).
    pub(crate) limits: watch::Sender<areas::Limits>,
    /// The other teams this server runs (`hosting`); never set in a team's
    /// own process, or where the server is part of another program.
    pub(crate) hosting: std::sync::OnceLock<Arc<hosting::Teams>>,
}

pub type Shared = Arc<Server>;

impl Server {
    pub fn new(mut store: Store, config: Config) -> Result<Shared> {
        db::migrate(&store)?;
        let bot = db::bot(&store)?;
        admin::mark_start();
        admin::load_limits(&store);
        sessions::load(&store);
        let (setup, _) = watch::channel(!setup::needed(&store)?);
        let limits = watch::channel(areas::load(&store)?).0;
        let last = store.last_seq()?;
        let _ = &mut store;
        let hidden = watch::channel(unlisted::saved(&store)).0;
        let open = config.open_registration.into();
        let (seq, _) = watch::channel(last);
        let capabilities = server_capabilities(&config);
        let srv = Arc::new(Self {
            store: Mutex::new(store),
            bot,
            seq,
            stir: watch::channel(()).0,
            config,
            limiter: Mutex::new(HashMap::new()),
            dht: Mutex::new(None),
            open,
            hidden,
            capabilities,
            self_url: Mutex::new(None),
            voice: voice::Live::default(),
            dash: dashboard::Live::default(),
            tailnet: Mutex::default(),
            mesh: mesh::Mesh::default(),
            setup,
            hosting: std::sync::OnceLock::new(),
            limits,
        });
        areas::settle(&srv)?;
        Ok(srv)
    }

    /// Whether the server still waits for its first admin (`setup`).
    pub fn setup_needed(&self) -> bool {
        !*self.setup.borrow()
    }

    /// Whether anyone may make an account, without an invite.
    pub fn open_registration(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_open_registration(&self, on: bool) {
        self.open.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the server is hidden (`unlisted`).
    pub fn hidden(&self) -> bool {
        *self.hidden.borrow()
    }

    pub fn set_hidden(&self, on: bool) {
        self.hidden
            .send_if_modified(|v| std::mem::replace(v, on) != on);
    }

    /// Tells of changes to [`Self::hidden`].
    pub fn watch_hidden(&self) -> watch::Receiver<bool> {
        self.hidden.subscribe()
    }

    /// Lets this server run other teams beside its own (`hosting`).
    pub fn set_hosting(&self, t: Arc<hosting::Teams>) {
        let _ = self.hosting.set(t);
    }

    /// Starts those teams.
    pub fn start_hosting(&self) {
        if let Some(t) = self.hosting.get() {
            t.start();
        }
    }

    /// The first admin exists: the setup token and its file go, and the
    /// listeners that waited start.
    /// Takes the store's lock: never call it inside [`Self::with_store`].
    pub fn mark_setup_done(&self) {
        let _ = self.with_store(|s| setup::finish(s, self.config.data_dir.as_deref()));
        self.setup.send_replace(true);
    }

    /// Returns once the server has its first admin, made here or by
    /// `blastfurnace-server admin create` beside it (looked for every
    /// two seconds).
    pub async fn setup_finished(&self) {
        let mut rx = self.setup.subscribe();
        loop {
            if *rx.borrow_and_update() {
                return;
            }
            if self.with_store(|s| setup::needed(s)).ok() == Some(false) {
                self.mark_setup_done();
                return;
            }
            tokio::select! {
                _ = rx.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    }

    pub fn with_store<T>(&self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let mut s = self
            .store
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        f(&mut s)
    }

    pub(crate) fn notify_pub(&self) {
        self.notify();
    }

    /// Wakes every waiting client, news in the log or not.
    pub(crate) fn wake_all(&self) {
        self.notify();
        self.seq.send_modify(|_| ());
    }

    fn notify(&self) {
        self.stir.send_replace(());
        if let Ok(last) = self.with_store(|s| s.last_seq()) {
            // Only news wakes the waiting clients; each wake makes all of
            // them read the log.
            self.seq
                .send_if_modified(|v| std::mem::replace(v, last) != last);
        }
    }

    /// Sign-in attempts per network per 5 minutes (20 unless an admin
    /// changed it), counted apart for each kind of request, so using up
    /// one leaves the others. Behind a proxy on this machine the network
    /// is the one the proxy saw ([`onboarding::network`]).
    pub(crate) fn rate_ok(&self, what: &'static str, addr: &SocketAddr, h: &HeaderMap) -> bool {
        let mut m = self
            .limiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        m.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(300));
        let e = m
            .entry((what, onboarding::network(addr, h)))
            .or_insert((now, 0));
        e.1 += 1;
        e.1 <= admin::sign_in_attempts()
    }
}

// ---- Errors ----

pub struct ApiError(pub(crate) StatusCode, pub(crate) String);

/// A stable reason for a refused file, beside `error`, for programs that
/// act on it (spec §5.14). The words in `error` may change; these don't.
pub(crate) fn file_reason(msg: &str) -> Option<&'static str> {
    const REASONS: &[(&str, &str)] = &[
        ("but it is a web page, SVG or XML", "file_disguised"),
        ("this file says it is", "file_type_mismatch"),
        ("SHA-256 is", "file_hash_mismatch"),
        ("SHA-256 isn't", "file_hash_mismatch"),
        ("too big: ", "file_too_large"),
        ("uploads open", "too_many_uploads"),
        ("uploaded but not attached", "unattached_limit"),
        ("disk is almost full", "server_disk_full"),
        ("e2ee: files can't be attached", "encrypted_space"),
        ("quota: ", "quota_exceeded"),
    ];
    REASONS
        .iter()
        .find(|(m, _)| msg.contains(m))
        .map(|(_, c)| *c)
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.0 == StatusCode::TOO_MANY_REQUESTS {
            // Every limit here counts over minutes; a minute is a fair wait.
            let mut body = json!({ "error": self.1 });
            if let Some(c) = file_reason(&self.1) {
                body["code"] = json!(c);
            }
            return (
                self.0,
                [(axum::http::header::RETRY_AFTER, "60")],
                Json(body),
            )
                .into_response();
        }
        // Refusals a client acts on carry a code: sign in again with the
        // password (`reauth_required`), or finish setup (`setup_required`).
        let msg = self.1.trim_start_matches("forbidden: ");
        for code in [
            "reauth_required",
            "mfa_setup_required",
            "mfa_required",
            "setup_required",
            areas::REFUSED,
        ] {
            if msg.starts_with(code) {
                return (self.0, Json(json!({ "error": self.1, "code": code }))).into_response();
            }
        }
        if let Some(code) =
            file_reason(msg).filter(|_| self.0.is_client_error() || self.0.is_server_error())
        {
            return (self.0, Json(json!({ "error": self.1, "code": code }))).into_response();
        }
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let msg = e.to_string();
        let code = if msg.starts_with("forbidden")
            || msg.starts_with("reauth_required")
            || msg.starts_with("mfa_setup_required")
        {
            StatusCode::FORBIDDEN
        } else if msg.starts_with("not found") || msg.starts_with("no such") {
            StatusCode::NOT_FOUND
        } else if msg.starts_with("unauthorized") || msg.starts_with("mfa_required") {
            StatusCode::UNAUTHORIZED
        } else if msg.starts_with("too large: quota") {
            StatusCode::PAYLOAD_TOO_LARGE
        } else if msg.starts_with("slow down") {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::BAD_REQUEST
        };
        ApiError(code, msg)
    }
}

pub(crate) type ApiResult = Result<Json<Value>, ApiError>;

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()))?
        .map_err(ApiError::from)
}

pub(crate) struct Authed {
    pub(crate) account: String,
    pub(crate) device: String,
}

/// The bearer token of a request, exactly as [`auth`] and the token
/// handlers read it. The middleware that fences each kind of token to its
/// routes must read it the same way, or a token written a little
/// differently (`Bearer  bfadm_…`) slips past the fence and still signs in.
pub(crate) fn bearer(h: &HeaderMap) -> Option<String> {
    h.get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(|s| s.trim().to_string())
}

pub(crate) async fn auth(srv: &Shared, h: &HeaderMap) -> Result<Authed, ApiError> {
    let token = bearer(h)
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "unauthorized: sign in".into()))?;
    let srv = srv.clone();
    if token.starts_with(admin::KEY_PREFIX) {
        // A supervisor's admin key: it acts as the admin who made it, and the
        // router lets it reach /v1/admin/ only.
        let r = blocking(move || srv.with_store(|s| admin::key_account(s, &token))).await?;
        return r
            .map(|account| Authed {
                account,
                device: "admin-key".into(),
            })
            .ok_or_else(|| {
                ApiError(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized: that admin key was revoked".into(),
                )
            });
    }
    let r = blocking(move || srv.with_store(|s| db::authenticate(s, &token))).await?;
    r.map(|(account, device)| Authed { account, device })
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "unauthorized: your session has ended; sign in again".into(),
            )
        })
}

// ---- Router ----

pub fn router(srv: Shared) -> Router {
    let upload_limit = srv
        .with_store(|s| Ok(admin::upload_limit_bytes(s)))
        .unwrap_or(4 * 1024 * 1024);
    Router::new()
        .route("/.well-known/blastfurnace", get(well_known))
        .route("/v1/register", post(register))
        .route("/v1/login", post(login))
        .route("/v1/logout", post(logout))
        .route("/v1/me", get(me))
        .route("/v1/password", post(change_password))
        .route("/v1/devices/{id}/revoke", post(revoke))
        .route("/v1/directory", get(directory))
        .route("/v1/events", get(get_events).post(post_events))
        .route("/v1/spaces/joinable", get(joinable))
        .route("/v1/spaces/{id}/events", get(space_events))
        .route("/v1/spaces/{id}/hooks", post(create_hook))
        .route("/v1/hooks", get(list_hooks))
        .route("/v1/hooks/{id}", axum::routing::delete(delete_hook))
        .route("/v1/admin/invites", post(create_invite))
        .route("/v1/admin/audit", get(audit))
        .route("/v1/admin/ai", get(get_ai).put(put_ai))
        .route("/v1/admin/ai/models", get(get_ai_models))
        .route("/v1/ai/providers", get(ai_providers))
        .route("/v1/ai/complete", post(ai_complete))
        .route("/v1/memory", get(memory_list))
        .route("/v1/library", get(library_list))
        .route("/v1/firewall", get(get_firewall))
        .route("/v1/search", get(team_search))
        .route("/v1/dht", post(dht_message))
        .route("/v1/company", get(get_company))
        .route("/v1/resolve", get(resolve_company))
        .route("/v1/anchor", get(get_anchor).post(post_anchor))
        .route("/v1/anchor/export", get(get_anchor_export))
        .route("/v1/anchor/settings", get(get_anchor_settings))
        .route("/v1/server/identity", get(get_server_identity))
        .route(
            "/v1/admin/anchor",
            get(get_anchor_config).put(put_anchor_config),
        )
        .route("/v1/admin/firewall", get(get_firewall).put(put_firewall))
        .route("/v1/admin/ai/providers", get(ai_providers))
        .route("/v1/calendar", get(cal_list))
        .route(
            "/v1/calendar/events",
            post(cal_add).put(cal_change).delete(cal_delete),
        )
        .route(
            "/v1/calendar/feeds",
            get(cal_feeds).post(cal_add_feed).delete(cal_remove_feed),
        )
        .route("/v1/calendar/link", get(cal_link))
        .route("/v1/calendar.ics", get(cal_ics))
        .route(
            "/v1/library/doc",
            get(library_read).put(library_write).delete(library_delete),
        )
        .route("/v1/admin/maesters", get(get_maesters).put(put_maester))
        .route("/v1/admin/certificate", get(get_certificate))
        .route(
            "/v1/memory/note",
            get(memory_read).put(memory_write).delete(memory_delete),
        )
        .route("/hooks/{id}", post(webhook))
        .merge(desk::routes(srv.clone()))
        .merge(spend::routes())
        .merge(budgets::routes())
        .merge(ai_lend::routes())
        .merge(workflow::routes())
        .merge(standing::routes())
        .merge(daily_reports::routes())
        .merge(tools_down::routes())
        .merge(hidden::routes())
        .merge(routing::routes())
        .merge(reach::routes())
        .merge(forms::routes())
        .merge(client_approvals::routes())
        .merge(files::routes())
        .merge(attachments::routes())
        .merge(avatars::routes())
        .merge(roles::routes())
        .merge(automod::routes())
        .merge(calendar::community_routes())
        .merge(tools::routes())
        .merge(skills::routes())
        .merge(sandboxes::routes())
        .merge(isolation::routes())
        .merge(bellows::routes())
        .merge(forge_write::routes())
        .merge(coderabbit::routes())
        .merge(forge_tasks::routes())
        .merge(outside::routes())
        .merge(forge_gitcafe::routes())
        .merge(forge_prs::routes())
        .merge(forge_flow::routes())
        .merge(readstate::routes())
        .merge(chat::routes())
        .merge(everyday::routes())
        .merge(scheduled::routes())
        .merge(still_here::routes())
        .merge(unfurl::routes())
        .merge(changes::routes())
        .merge(mcp::routes())
        .merge(basecamp::routes())
        .merge(tongs::routes())
        .merge(slack::routes())
        .merge(teams::routes())
        .merge(smelter::routes())
        .merge(flux::routes())
        .merge(connect::routes())
        .merge(integrations::routes())
        .merge(integration_events::routes())
        .merge(apps::routes())
        .merge(community::routes())
        .merge(directory::routes())
        .merge(admin::routes())
        .merge(sessions::routes())
        .merge(mfa::routes())
        .merge(passkey::routes())
        .merge(quotas::routes())
        .merge(dashboard::routes())
        .merge(upkeep::routes())
        .merge(needs::routes())
        .merge(meetings::routes())
        .merge(onboarding::routes())
        .merge(sso::routes())
        .merge(device_logs::routes())
        .merge(bookings::routes())
        .merge(terminals::routes())
        .merge(jobs::routes())
        .merge(machines::routes())
        .merge(secrets::routes())
        .merge(portfolios::routes())
        .merge(workload::routes())
        .merge(commissions::routes())
        .merge(floor::routes())
        .merge(tuyeres::routes())
        .merge(radicle::routes())
        .merge(federation::routes::routes())
        .merge(e2ee::routes())
        .merge(hosting::routes())
        .merge(hub::routes::routes())
        .merge(mesh::routes::routes())
        .merge(t3code::routes())
        .merge(weld::routes::routes())
        .merge(mail::routes())
        .merge(mail_asks::routes())
        .merge(voice::routes(srv.clone()))
        .merge(web::routes())
        .merge(areas::routes())
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "not found".into()) })
        .layer(axum::middleware::from_fn({
            let srv = srv.clone();
            move |req, next| body::limits(srv.clone(), upload_limit, req, next)
        }))
        .layer(axum::middleware::from_fn_with_state(
            srv.clone(),
            sessions::fresh_for_sensitive,
        ))
        .layer(axum::middleware::from_fn_with_state(
            srv.clone(),
            tools_down::tokens_only_read,
        ))
        .layer(axum::middleware::from_fn_with_state(
            srv.clone(),
            areas::only_open_areas,
        ))
        .layer(axum::middleware::from_fn(admin::keys_only_for_admin))
        .layer(axum::middleware::from_fn(
            dashboard::sessions_only_for_dashboard,
        ))
        .layer(axum::middleware::from_fn(
            integrations::tokens_only_where_allowed,
        ))
        .layer(axum::middleware::from_fn(apps::tokens_only_where_allowed))
        .layer(axum::middleware::from_fn(anonymous_limit))
        .layer(axum::middleware::from_fn_with_state(
            srv.clone(),
            unlisted::guard,
        ))
        .layer(axum::middleware::from_fn(errors::json_errors))
        .with_state(srv)
}

/// Requests with no credentials, from one network (an IPv4 address or an
/// IPv6 /64, as the proxy on this machine saw it), per minute. Signed-in
/// clients and this machine itself aren't counted here.
pub const ANONYMOUS_PER_MINUTE: u32 = 600;

async fn anonymous_limit(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let h = req.headers();
    let credentials = h.contains_key(axum::http::header::AUTHORIZATION)
        || h.contains_key(axum::http::header::COOKIE);
    let addr = req
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    if let (false, Some(addr)) = (credentials, addr) {
        let ip = desk::ip_key(&addr, h);
        if !ip.is_loopback() {
            let net = onboarding::network(&SocketAddr::new(ip, 0), &Default::default());
            if desk::limit(&format!("anon:{net}"), ANONYMOUS_PER_MINUTE, 60_000).is_err() {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, "60")],
                    Json(json!({"error": "slow down: too many requests without signing in; try again in a minute", "code": "rate_limited"})),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

/// Features this server offers, each with its version. Raise a feature's
/// number when it gains requests or fields (old requests must keep working);
/// add a name for something new. See `blastfurnace_proto::capabilities`.
pub const FEATURES: &[(&str, u32)] = &[
    ("access.areas", 1),
    ("accounts.hidden", 1),
    ("acp", 1),
    ("admin.health", 1),
    ("admin.keys", 1),
    ("admin.logs", 1),
    ("admin.settings", 1),
    ("admin.upkeep", 1),
    ("agent_transcripts", 1),
    ("agents.outside", 1),
    ("agents.secret_requests", 1),
    ("ai.complete", 1),
    ("ai.lend", 1),
    ("ai.providers", 1),
    ("anchoring", 1),
    ("anchoring.export", 1),
    ("anchoring.hierarchical", 1),
    ("anchoring.multi_provider", 1),
    ("anchoring.receipts", 1),
    ("anchoring.switches", 1),
    ("anchoring.verification", 1),
    ("approvals.clients", 1),
    ("apps", 1),
    ("apps.commands", 1),
    ("apps.mentions", 1),
    ("apps.queue", 1),
    ("audit", 1),
    ("automod", 1),
    ("avatars", 1),
    ("basecamp", 1),
    ("bellows", 1),
    ("bellows.digest", 1),
    ("bellows.when_build", 1),
    ("boosts", 1),
    ("branching", 1),
    ("budgets", 1),
    ("calendar", 1),
    ("calendar.bookings", 1),
    ("calendar.events", 1),
    ("calendar.free", 1),
    ("calendar.resources", 1),
    ("calendar.subjects", 1),
    ("cards", 1),
    ("cards.links", 1),
    ("carriers", 1),
    ("categories", 1),
    ("changes", 1),
    ("channels", 1),
    ("channels.inbound", 1),
    ("code_workspace", 1),
    ("coderabbit", 1),
    ("coderabbit.cli", 1),
    ("comments", 1),
    ("commissions", 1),
    ("community", 1),
    ("community.directory", 2),
    ("community.templates", 1),
    ("counter", 1),
    ("counter.mail", 1),
    ("counter.reports", 1),
    ("counter.sdk", 1),
    ("counter.sla", 1),
    ("counter.widget", 1),
    ("daily_reports", 1),
    ("daily_reports.basecamp", 1),
    ("dashboard", 1),
    ("devices.log", 1),
    ("devices.verify", 1),
    ("dht", 1),
    ("discovery.names", 1),
    ("docs", 1),
    ("e2ee", 1),
    ("e2ee.high_security", 1),
    ("emoji", 1),
    ("epics", 1),
    ("events.rsvp", 1),
    ("federation", 2),
    ("fields", 1),
    ("files", 1),
    ("files.attachments", 2),
    ("files.browse", 1),
    ("floor", 1),
    ("flux", 1),
    ("folders", 1),
    ("forecourt", 1),
    ("forge_webhooks", 1),
    ("forge.auto_merge", 1),
    ("forge.gitcafe", 1),
    ("forge.merge", 2),
    ("forge.priority", 1),
    ("forge.queue", 1),
    ("forge.radicle", 1),
    ("forge.releases", 1),
    ("forge.review", 1),
    ("forge.stacks", 1),
    ("forge.swarms", 1),
    ("forge.tasks", 1),
    ("forge.write", 1),
    ("forms", 1),
    ("gauges", 1),
    ("goals", 1),
    ("hills", 1),
    ("hosting", 1),
    ("hub", 2),
    ("integrations", 1),
    ("integrations.events", 1),
    ("invites", 2),
    ("isolation", 1),
    ("keywords", 1),
    ("library", 1),
    ("lists", 1),
    ("logs", 1),
    ("machines.jobs", 1),
    ("machines.search", 1),
    ("mail", 2),
    ("mail.asks", 1),
    ("mcp", 1),
    ("mcp.changes", 1),
    ("mcp.remote", 1),
    ("meetings", 1),
    ("memory", 1),
    ("moderation", 1),
    ("mute", 1),
    ("needs", 1),
    ("nodes", 1),
    ("noise", 1),
    ("pairing", 1),
    ("pins", 1),
    ("pins.mine", 1),
    ("polls", 1),
    ("portfolios", 1),
    ("posts", 1),
    ("quotas", 1),
    ("reach", 1),
    ("readstate", 1),
    ("receipts", 1),
    ("recurring", 1),
    ("reminders", 2),
    ("rest.writes", 1),
    ("roles", 1),
    ("routing", 1),
    ("run.chat", 1),
    ("run.checks", 1),
    ("run.diff", 1),
    ("runs", 1),
    ("sandboxes", 1),
    ("saved", 2),
    ("scheduled", 3),
    ("scheduled.repeat", 1),
    ("scim", 1),
    ("search", 2),
    ("server.hidden", 1),
    ("signin.code", 1),
    ("signin.email", 1),
    ("signin.mfa", 1),
    ("signin.passkey", 1),
    ("signin.sso", 1),
    ("signoffs", 1),
    ("signup.git", 1),
    ("skills", 1),
    ("slack", 1),
    ("smelter", 2),
    ("sms.send", 1),
    ("space_export", 1),
    ("space_hooks", 1),
    ("space_hooks.dash0", 1),
    ("space_hooks.frontierstack", 1),
    ("spend", 1),
    ("sprints", 1),
    ("sprints.schedule", 1),
    ("status", 1),
    ("t3code", 1),
    ("tasks", 1),
    ("tasks.dependencies", 1),
    ("tasks.lists", 1),
    ("tasks.numbers", 1),
    ("tasks.subtask_rules", 1),
    ("tasks.triage", 1),
    ("tasks.versions", 1),
    ("tasks.views", 1),
    ("teams", 1),
    ("terminals", 1),
    ("time", 2),
    ("tongs", 1),
    ("tongs.kintone", 1),
    ("tools", 1),
    ("tools_down", 1),
    ("translate", 2),
    ("unfurl", 1),
    ("usergroups", 1),
    ("view", 2),
    ("voice", 2),
    ("voice.sfu", 1),
    ("voice.stage", 1),
    ("weld", 1),
    ("workflows", 2),
    ("workflows.bellows", 1),
    ("workflows.forms", 1),
    ("workflows.owner_check", 1),
    ("workflows.simulate", 1),
    ("workflows.standing", 1),
    ("workload", 1),
    ("worktrees", 1),
];

/// This server's capabilities: the fixed features, plus those its host
/// switched on.
pub fn server_capabilities(config: &Config) -> Capabilities {
    let mut f: Vec<(&str, u32)> = FEATURES.to_vec();
    if config.signpost {
        f.push(("signpost", 1));
    }
    if config.open_registration {
        f.push(("open_registration", 1));
    }
    Capabilities::new(
        concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")),
        f,
    )
}

/// The capabilities as they stand: without the ways to sign in that this
/// server can't offer now (no mail set up, no Git hosts listed).
fn capabilities_now(srv: &Server) -> Capabilities {
    let mut off = srv
        .with_store(|s| onboarding::unusable(s))
        .unwrap_or_else(|_| vec!["signin.email", "signup.git"]);
    if srv.hosting.get().is_none() {
        off.push("hosting");
    }
    // As the setting stands, which may have changed since the start.
    let open = srv.open_registration();
    if !open {
        off.push("open_registration");
    }
    if off.is_empty() && srv.config.open_registration {
        return srv.capabilities.clone();
    }
    let f = srv
        .capabilities
        .features
        .iter()
        .filter(|(k, _)| !off.contains(&k.as_str()))
        .map(|(k, v)| (k.as_str(), *v))
        .chain(open.then_some(("open_registration", 1)));
    Capabilities::new(&srv.capabilities.software, f)
}

async fn well_known(State(srv): State<Shared>) -> Json<Value> {
    let caps = capabilities_now(&srv);
    let mut v = serde_json::to_value(&caps).unwrap_or_else(|_| json!({}));
    // Outside the digest: both follow from the features and the software.
    v["needs"] = blastfurnace_proto::features::for_apps(&caps);
    v["off"] = json!(blastfurnace_proto::features::off(&caps));
    if let Ok(o) = srv.with_store(|s| onboarding::well_known(s)) {
        v["onboarding"] = o;
    }
    v["server"] = json!(srv.config.name);
    v["registration"] = json!(if srv.open_registration() {
        "open"
    } else {
        "invite"
    });
    v["setup"] = setup::well_known(srv.setup_needed());
    v["bot"] = json!(srv.bot.account);
    v["signatures"] = json!("ed25519+ml-dsa-65");
    if let Ok(l) = srv.with_store(|s| Ok(integrations::link_schemes(s))) {
        v["link_schemes"] = json!(l);
    }
    if let Ok(Some(f)) = srv.with_store(|s| Ok(federation::well_known(s))) {
        v["federation"] = f;
        if let Ok(Some(c)) = srv.with_store(|s| Ok(mesh::card(&srv, s))) {
            v["federation"]["carriers"] = json!(c);
        }
    }
    if let Ok(Some(w)) = srv.with_store(|s| Ok(weld::well_known(&srv, s))) {
        v["weld"] = w;
    }
    Json(v)
}

#[derive(Deserialize)]
struct DeviceReg {
    public: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RegisterReq {
    handle: String,
    #[serde(default)]
    name: String,
    password: String,
    #[serde(default)]
    invite: Option<String>,
    /// From `signin/email/verify` or `signin/git`, in place of an invite.
    #[serde(default)]
    ticket: Option<String>,
    #[serde(default)]
    agent: bool,
    /// The setup token (`setup`): makes this account the first admin.
    #[serde(default)]
    setup_token: Option<String>,
    device: DeviceReg,
}

async fn register(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(req): Json<RegisterReq>,
) -> ApiResult {
    if !srv.rate_ok("register", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    let kind = sessions::Kind::of_request(&h, req.agent);
    let s2 = srv.clone();
    let out = blocking(move || {
        let out = s2.with_store(|s| {
            // Before setup only the setup token registers, and makes the
            // first admin; after it the token means nothing. Apps from
            // before setup existed send it as the invite.
            let is_setup = |t: &String| t.trim().starts_with(setup::TOKEN_PREFIX);
            let setup_token = req
                .setup_token
                .clone()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| req.invite.clone().filter(is_setup));
            let invite_code = req.invite.clone().filter(|t| !is_setup(t));
            let first = setup::needed(s)?;
            if first {
                anyhow::ensure!(setup_token.is_some(), "forbidden: {}", setup::REFUSED);
                anyhow::ensure!(
                    !req.agent,
                    "forbidden: setup_required: the first admin is a person, not an agent"
                );
            }
            let invite = match &invite_code {
                Some(code) => onboarding::invites::by_code(s, code)?,
                None => None,
            };
            let link = match &invite_code {
                Some(code) if invite.is_none() => community::link_valid(s, code)?,
                _ => false,
            };
            let ticket = match &req.ticket {
                Some(t) => Some(onboarding::ticket(s, t)?),
                None => None,
            };
            // The admin's rule (domain or Git host), or an invite mailed to
            // the address.
            let (by_rule, proved) = match &ticket {
                Some(t) => (onboarding::by_rule(s, t)?, onboarding::may_register(s, t)?),
                None => (false, false),
            };
            if !(first || s2.open_registration() || invite.is_some() || link || proved) {
                anyhow::bail!("forbidden: you need an invite to join this server");
            }
            anyhow::ensure!(
                ticket.is_none() || !req.agent,
                "forbidden: an agent can't register with a person's address or Git account"
            );
            // Every invite used: the one in hand, and those mailed to the
            // address the ticket proves.
            let mut invites: Vec<_> = invite.into_iter().collect();
            if let Some(e) = ticket.as_ref().and_then(|t| t.email.as_deref()) {
                for i in onboarding::invites::open_for(s, e)? {
                    if !invites.iter().any(|x| x.same(&i)) {
                        invites.push(i);
                    }
                }
            }
            let tx = s.conn().unchecked_transaction()?;
            if first {
                // Used up with the account, or not at all.
                setup::take_at(s, setup_token.as_deref().unwrap_or(""), blastfurnace_proto::now_ms())?;
            }
            let a = db::create_account(
                s,
                &req.handle,
                &req.name,
                Some(&req.password),
                first,
                req.agent,
            )?;
            for i in &invites {
                onboarding::invites::take(s, i, &a.id)?;
            }
            let limited = onboarding::invites::limit_registered(s, &invites, &a.id)?;
            if let Some(t) = &ticket {
                onboarding::use_ticket(s, t)?;
                onboarding::link(s, t, &a.id)?;
            }
            if let (true, Some(code)) = (link, &invite_code) {
                // A community's join link: a lightweight account.
                community::note_registered(s, &a.id, code)?;
            } else if !(first || s2.open_registration() || by_rule) {
                onboarding::invites::note_registered(s, &invites, &a.id)?;
            }
            let device = db::register_device(s, &a.id, &req.device.public, &req.device.name)?;
            let token = sessions::issue(s, &a.id, &device, kind, true)?;
            db::audit(
                s,
                &a.id,
                "register",
                &format!("{} from {}", a.handle, addr.ip()),
            )?;
            if first {
                db::audit(s, &a.id, "setup_done", &format!("first admin {} from {}", a.handle, addr.ip()))?;
            }
            tx.commit()?;
            if limited {
                areas::publish(&s2, s)?;
            }
            let spaces = onboarding::invites::enter(&s2, s, &a.id, &invites)?;
            let session = session_json(s, &token)?;
            Ok(json!({ "token": token, "account": a, "device": device, "admin": first, "spaces": spaces, "session": session }))
        })?;
        if out["admin"] == true {
            // Outside `with_store`: it takes the store's lock itself.
            s2.mark_setup_done();
        }
        Ok(out)
    })
    .await?;
    srv.notify();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct LoginReq {
    /// May be left out with a ticket that leads to one account.
    #[serde(default)]
    handle: String,
    /// Not needed with a ticket from single sign-on (`signin.sso`).
    #[serde(default)]
    password: String,
    /// Says who is signing in; the password is still needed, unless an
    /// identity provider the admin trusts gave the ticket.
    #[serde(default)]
    ticket: Option<String>,
    /// Links what the ticket proves to the account, once the password was
    /// right.
    #[serde(default)]
    link: bool,
    /// The second factor's code (feature `signin.mfa`), when the account
    /// has one on.
    #[serde(default)]
    code: Option<String>,
    /// Or a passkey's answer (`signin.passkey`).
    #[serde(default)]
    passkey: Option<Value>,
    device: DeviceReg,
}

async fn login(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(req): Json<LoginReq>,
) -> ApiResult {
    if !srv.rate_ok("login", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    let s2 = srv.clone();
    let out = blocking(move || {
        if let Some(t) = req.ticket.as_deref() {
            let sso = s2.with_store(|s| Ok(sso::is_sso(&onboarding::ticket(s, t)?)))?;
            if sso {
                return s2.with_store(|s| sso_login(&s2, s, &req, &h, &addr));
            }
        }
        let ahead = db::Ahead::of(&s2, &req.password, |s| {
            Ok(match &req.ticket {
                Some(t) => {
                    let t = onboarding::ticket(s, t)?;
                    onboarding::sign_in_handle(s, &t, &req.handle)?
                }
                None => req.handle.clone(),
            })
        });
        s2.with_store(|s| {
            let ticket = match &req.ticket {
                Some(t) => Some(onboarding::ticket(s, t)?),
                None => None,
            };
            let handle = match &ticket {
                Some(t) => onboarding::sign_in_handle(s, t, &req.handle)?,
                None => req.handle.clone(),
            };
            let Some(account) = db::check_password_ahead(s, &handle, &req.password, &ahead)? else {
                if let Some(t) = &ticket {
                    onboarding::ticket_failed(s, t)?;
                }
                db::audit(s, "-", "login_failed", &format!("{} from {}", handle.chars().take(40).collect::<String>(), addr.ip()))?;
                anyhow::bail!("unauthorized: wrong handle or password");
            };
            let proof = mfa::Proof {
                code: req.code.as_deref(),
                passkey: req.passkey.as_ref(),
                public_url: &s2.config.public_url,
            };
            mfa::verify_for(s, &account, proof, &format!("sign-in from {}", addr.ip()))?;
            let tx = s.conn().unchecked_transaction()?;
            if let Some(t) = &ticket {
                onboarding::use_ticket(s, t)?;
                if req.link {
                    onboarding::link(s, t, &account)?;
                }
            }
            let device = db::register_device(s, &account, &req.device.public, &req.device.name)?;
            let a = hidden::own(s, &account)?.context("account vanished")?;
            let kind = sessions::Kind::of_request(&h, a.agent);
            let token = sessions::issue(s, &account, &device, kind, true)?;
            db::audit(s, &account, "login", &format!("device {device} ({}) from {}", kind.as_str(), addr.ip()))?;
            tx.commit()?;
            let session = session_json(s, &token)?;
            Ok(json!({ "token": token, "account": a, "device": device, "admin": db::is_admin(s, &account)?, "session": session }))
        })
    })
    .await?;
    Ok(Json(out))
}

/// Signs in with a ticket from single sign-on: the identity provider the
/// admin trusts vouched for the person, so no password is asked.
fn sso_login(
    srv: &Server,
    s: &Store,
    req: &LoginReq,
    h: &HeaderMap,
    addr: &SocketAddr,
) -> Result<Value> {
    let t = onboarding::ticket(s, req.ticket.as_deref().unwrap_or(""))?;
    let handle = onboarding::sign_in_handle(s, &t, &req.handle)?;
    let account = hidden::by_own_handle(s, &handle)?
        .context("unauthorized: no account here uses that sign-in")?;
    anyhow::ensure!(
        onboarding::accounts(s, &t)?
            .iter()
            .any(|(id, _, _)| *id == account.id),
        "unauthorized: that sign-in isn't linked to @{handle}"
    );
    let tx = s.conn().unchecked_transaction()?;
    onboarding::use_ticket(s, &t)?;
    let device = db::register_device(s, &account.id, &req.device.public, &req.device.name)?;
    let kind = sessions::Kind::of_request(h, account.agent);
    let token = sessions::issue(s, &account.id, &device, kind, true)?;
    db::audit(
        s,
        &account.id,
        "login",
        &format!(
            "device {device} ({}) by single sign-on from {}",
            kind.as_str(),
            addr.ip()
        ),
    )?;
    tx.commit()?;
    let _ = srv;
    let session = session_json(s, &token)?;
    Ok(
        json!({ "token": token, "account": account, "device": device, "admin": db::is_admin(s, &account.id)?, "session": session }),
    )
}

/// A new session's kind and limits, for the sign-in answer.
pub(crate) fn session_json(s: &Store, token: &str) -> Result<Value> {
    let now = blastfurnace_proto::now_ms();
    Ok(sessions::live_at(s, token, now)?
        .map(|r| sessions::info(&sessions::policy(), &r, now))
        .unwrap_or(Value::Null))
}

async fn logout(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let token = bearer(&h).unwrap_or_default();
    blocking(move || srv.with_store(|s| db::drop_token(s, &token))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn me(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let token = bearer(&h).unwrap_or_default();
    let out = blocking(move || {
        s2.with_store(|s| {
            Ok(json!({
                "account": hidden::own(s, &a.account)?,
                "device": a.device,
                "admin": db::is_admin(s, &a.account)?,
                "devices": s.devices_of(&a.account)?,
                "session": session_json(s, &token)?,
                "access": areas::view(s, &a.account)?,
            }))
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct PasswordReq {
    old: String,
    new: String,
}

async fn change_password(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(req): Json<PasswordReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    // Checking the old password is a sign-in attempt: same limit.
    if !srv.rate_ok("password", &addr, &h) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts; try again in a few minutes".into(),
        ));
    }
    blocking(move || {
        let ahead = db::Ahead::of(&srv, &req.old, |s| {
            Ok(hidden::own(s, &a.account)?
                .context("no such account")?
                .handle)
        });
        srv.with_store(|s| {
            let handle = hidden::own(s, &a.account)?
                .context("no such account")?
                .handle;
            if db::check_password_ahead(s, &handle, &req.old, &ahead)?.is_none() {
                // Not "unauthorized": the core reads that as a lost session and
                // signs this device out over a typo.
                anyhow::bail!("forbidden: the current password is wrong");
            }
            db::set_password(s, &a.account, &req.new)?;
            db::audit(s, &a.account, "password_changed", "")
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true, "signed_out": "all devices" })))
}

async fn revoke(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            db::revoke_device(s, &a.account, &id)?;
            db::audit(s, &a.account, "device_revoked", &id)
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn directory(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let who = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let mut accounts = s.accounts()?;
            let mut devices = Vec::new();
            for a in &accounts {
                devices.extend(s.devices_of(&a.id)?);
            }
            let hidden = hidden::directory(s, &who.account, &mut accounts, &mut devices)?;
            let mut devices = json!(devices);
            integrations::mark_via(s, &mut devices)?;
            // Each account's device log: its length and head (`devices.log`).
            let logs = device_logs::heads(s)?;
            Ok(json!({ "version": db::directory_version(s)?, "accounts": accounts, "devices": devices, "logs": logs, "hidden": hidden }))
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    since: i64,
    /// Seconds to wait for new events (long-poll), at most 55.
    #[serde(default)]
    wait: u64,
    #[serde(default)]
    limit: Option<i64>,
    /// The `tools_down.rev` the caller has: a newer one answers at once.
    #[serde(default)]
    tools_down: Option<i64>,
    /// The `access.rev` the caller has: another one answers at once.
    #[serde(default)]
    access: Option<i64>,
    /// The `directory_version` the caller has: another one answers at once.
    #[serde(default)]
    directory: Option<i64>,
}

async fn get_events(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let mut rx = srv.seq.subscribe();
    let limit = q.limit.unwrap_or(500).clamp(1, 2000);
    let deadline = Instant::now() + Duration::from_secs(q.wait.min(55));
    let _poll = Poll::take(&a.account)?;
    loop {
        let s2 = srv.clone();
        let account = a.account.clone();
        let (entries, last, dir, down, access, digest) = blocking(move || {
            let (entries, last, dir, down, access) = s2.with_store(|s| {
                Ok((
                    s.events_for(&account, q.since, limit)?,
                    s.last_seq()?,
                    db::directory_version(s)?,
                    tools_down::view(s, &account)?,
                    areas::view(s, &account)?,
                ))
            })?;
            Ok((
                entries,
                last,
                dir,
                down,
                access,
                capabilities_now(&s2).digest,
            ))
        })
        .await?;
        let news = q
            .tools_down
            .zip(down["rev"].as_i64())
            .is_some_and(|(has, now)| has != now)
            || q.access.is_some_and(|has| access["rev"] != has)
            || q.directory.is_some_and(|has| dir != has);
        if !entries.is_empty() || news || Instant::now() >= deadline {
            let next = entries.last().map(|e| e.seq).unwrap_or(last.max(q.since));
            return Ok(Json(json!({
                "entries": entries,
                "next": next,
                "more": entries.len() as i64 == limit,
                "directory_version": dir,
                "capabilities": digest,
                "tools_down": down,
                "access": access,
            })));
        }
        rx.borrow_and_update();
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(left, rx.changed()).await;
    }
}

/// One request waiting for news. Each piece of news makes every one of
/// them read the log, so an account has only so many (one per device in
/// ordinary use).
struct Poll(String);

const MAX_POLLS: u32 = 64;

static POLLS: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

impl Poll {
    fn take(account: &str) -> anyhow::Result<Poll> {
        let mut g = POLLS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = g
            .get_or_insert_default()
            .entry(account.to_string())
            .or_default();
        anyhow::ensure!(
            *n < MAX_POLLS,
            "slow down: this account has {MAX_POLLS} requests waiting for news already"
        );
        *n += 1;
        Ok(Poll(account.to_string()))
    }
}

impl Drop for Poll {
    fn drop(&mut self) {
        let mut g = POLLS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(m) = g.as_mut() {
            if let Some(n) = m.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    m.remove(&self.0);
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct PostEvents {
    /// Parsed one by one, so one malformed event is one refused result,
    /// not a failed batch.
    events: Vec<Value>,
}

async fn post_events(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(req): Json<PostEvents>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    if req.events.len() > 200 {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "send at most 200 events at a time".into(),
        ));
    }
    let events: Vec<Result<Signed, Value>> = req
        .events
        .into_iter()
        .map(|v| {
            serde_json::from_value::<Signed>(v.clone()).map_err(|e| {
                json!({ "id": v.get("id").and_then(Value::as_str), "error": format!("invalid: {e}") })
            })
        })
        .collect();
    let s2 = srv.clone();
    let (mut results, shared) = blocking(move || {
        s2.with_store(|s| {
            // The sender's budget of writes a minute (feature `quotas`).
            quotas::charge_writes(s, &a.account, events.len())?;
            let mut out = Vec::new();
            // Events of spaces another server hosts go to that host.
            let mut shared = Vec::new();
            for ev in &events {
                let ev = match ev {
                    Ok(ev) => ev,
                    Err(refused) => {
                        out.push(refused.clone());
                        continue;
                    }
                };
                let r = if ev.event.author != a.account || ev.event.device != a.device {
                    json!({ "id": ev.id, "error": "forbidden: a device can only send its own account's events" })
                } else if federation::replica_link(s, &ev.event.space)?.is_some() {
                    match tools_down::check_event(s, ev).and_then(|_| areas::check_event(s, ev)) {
                        Ok(()) => {
                            shared.push((out.len(), ev.clone()));
                            Value::Null
                        }
                        Err(e) => json!({ "id": ev.id, "error": e.to_string() }),
                    }
                } else if let Err(e) =
                    guard::check_event(s, ev)
                        .and_then(|_| federation::host_guard(s, ev))
                        .and_then(|_| community::check_event(s, ev))
                        .and_then(|_| e2ee::guard(s, ev, &s2.bot.account))
                        .and_then(|_| roles::check_event(s, ev))
                        .and_then(|_| signoffs::check_event(s, ev))
                        .and_then(|_| standing::check_event(s, ev))
                        .and_then(|_| tools_down::check_event(s, ev))
                        .and_then(|_| areas::check_event(s, ev))
                        .and_then(|_| quotas::check_event(s, ev))
                {
                    json!({ "id": ev.id, "error": e.to_string() })
                } else {
                    // Auto-mod reads the words before the host orders them.
                    let warning = match automod::screen(&s2, s, ev) {
                        Ok(w) => w,
                        Err(e) => {
                            out.push(json!({ "id": ev.id, "error": e.to_string() }));
                            continue;
                        }
                    };
                    match s.host_apply(ev) {
                        Ok(applied) => {
                            // A lender stopping a borrowed run tells the borrower.
                            still_here::wrote(&s2, s, &a.account, &ev.event.space)?;
                            if let Err(e) = ai_lend::after_event(&s2, s, ev) {
                                crate::report!("ai.lend: {e:#}");
                            }
                            match warning {
                            Some(w) => json!({ "id": ev.id, "seq": applied.seq, "warning": w }),
                            None => json!({ "id": ev.id, "seq": applied.seq }),
                            }
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            match msg.strip_prefix("duplicate:").and_then(|n| n.parse::<i64>().ok()) {
                                Some(seq) => json!({ "id": ev.id, "seq": seq, "duplicate": true }),
                                None => json!({ "id": ev.id, "error": msg }),
                            }
                        }
                    }
                };
                out.push(r);
            }
            Ok((out, shared))
        })
    })
    .await?;
    if !shared.is_empty() {
        for (i, r) in federation::from_clients(&srv, shared).await {
            results[i] = r;
        }
    }
    srv.notify();
    Ok(Json(json!({ "results": results })))
}

async fn space_events(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            if s.role(&id, &a.account)?.is_none() {
                anyhow::bail!("not found");
            }
            let limit = q.limit.unwrap_or(1000).clamp(1, 5000);
            let entries = s.space_events(&id, q.since, limit)?;
            Ok(json!({ "more": entries.len() as i64 == limit, "entries": entries }))
        })
    })
    .await?;
    Ok(Json(out))
}

async fn joinable(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| Ok(json!({ "spaces": s.joinable_spaces(&a.account)? })))
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct HookReq {
    /// gitea | forgejo | github | gitlab | gitcafe
    forge: String,
    /// The repository's web address, if known before the first delivery.
    #[serde(default)]
    repo_url: Option<String>,
}

/// "owner/name" from a repository's web address.
fn repo_name(url: &str) -> String {
    let path = url.split("://").nth(1).unwrap_or(url);
    path.split('/')
        .skip(1)
        .take(2)
        .collect::<Vec<_>>()
        .join("/")
}

/// Forge hooks in the spaces you belong to (never their secrets).
async fn list_hooks(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let mut st = s.conn().prepare(
                "SELECT h.id, h.space, h.forge, h.repo, h.repo_url, h.created_at, h.last_delivery_at, m.role, h.secret = ''
                 FROM srv_hooks h JOIN members m ON m.space = h.space AND m.account = ?1
                 ORDER BY h.created_at",
            )?;
            let rows = st
                .query_map([&a.account], |r| {
                    let role: String = r.get(7)?;
                    let mut v = json!({
                        "id": r.get::<_, String>(0)?,
                        "space": r.get::<_, String>(1)?,
                        "forge": r.get::<_, String>(2)?,
                        "repo": r.get::<_, Option<String>>(3)?,
                        "repo_url": r.get::<_, Option<String>>(4)?,
                        "created_at": r.get::<_, i64>(5)?,
                        "last_delivery_at": r.get::<_, Option<i64>>(6)?,
                        "can_manage": role == "owner" || role == "admin",
                    });
                    if v["forge"] == forge_gitcafe::FORGE {
                        v["needs_secret"] = json!(r.get::<_, bool>(8)?);
                    }
                    Ok(v)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(rows))
        })
    })
    .await?;
    Ok(Json(out))
}

async fn delete_hook(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            let space: String = s
                .conn()
                .query_row("SELECT space FROM srv_hooks WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .context("not found")?;
            let role = s.role(&space, &a.account)?.context("not found")?;
            anyhow::ensure!(
                role == "owner" || role == "admin",
                "forbidden: only space admins can disconnect a forge"
            );
            s.conn()
                .execute("DELETE FROM srv_hooks WHERE id = ?1", [&id])?;
            forge_gitcafe::forget(s, &id)?;
            db::audit(s, &a.account, "hook_deleted", &id)?;
            Ok(json!({ "deleted": id }))
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn create_hook(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Json(req): Json<HookReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let role = s.role(&space, &a.account)?.context("not found")?;
            anyhow::ensure!(role == "owner" || role == "admin", "forbidden: only space admins can connect a forge");
            e2ee::refuse(s, &space, "connecting a forge")?;
            anyhow::ensure!(matches!(req.forge.as_str(), "gitea" | "github" | "forgejo" | "gitlab" | "gitcafe"), "forge is gitea, forgejo, github, gitlab or gitcafe");
            anyhow::ensure!(
                s.role(&space, &s2.bot.account)?.is_some(),
                "add @furnace to the space as an agent first; it signs the forge's posts"
            );
            let repo_url = match req.repo_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                Some(u) => {
                    Some(forge_write::clean_repo_url(u)?)
                }
                None => None,
            };
            let gitcafe = req.forge == forge_gitcafe::FORGE;
            let (repo_url, repo) = if gitcafe {
                let (url, repo) = forge_gitcafe::checked_repo(repo_url.as_deref().unwrap_or(""))?;
                (Some(url), Some(repo))
            } else {
                let repo = repo_url.as_deref().map(repo_name);
                (repo_url, repo)
            };
            let id = blastfurnace_proto::new_id("h");
            // GitCafe makes the secret; until it is given to the server
            // (PUT /v1/hooks/{id}/secret) the connection takes nothing.
            let secret = if gitcafe { String::new() } else { db::random_token() };
            s.conn().execute(
                "INSERT INTO srv_hooks(id, space, forge, secret, created_by, created_at, repo, repo_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![id, space, req.forge, secret, a.account, blastfurnace_proto::now_ms(), repo, repo_url],
            )?;
            db::audit(s, &a.account, "hook_created", &format!("{id} {} for {space}", req.forge))?;
            if gitcafe {
                return Ok(json!({
                    "id": id,
                    "url": format!("{}/hooks/{id}", s2.config.public_url.trim_end_matches('/')),
                    "secret": null,
                    "needs_secret": true,
                    "content_type": "application/json",
                    "events": forge_gitcafe::EVENTS,
                    "secret_header": "GitCafe makes the signing secret and shows it once; paste it here (forge_hook_secret)",
                }));
            }
            Ok(json!({
                "id": id,
                "url": format!("{}/hooks/{id}", s2.config.public_url.trim_end_matches('/')),
                "secret": secret,
                "content_type": "application/json",
                "events": if req.forge == "gitlab" {
                    json!(["merge_requests", "issues", "confidential_issues", "note", "pipeline", "releases"])
                } else {
                    json!(["pull_request", "issues", "issue_comment", "pull_request_review", "status", "release"])
                },
                "secret_header": if req.forge == "gitlab" { "Secret token (sent as X-Gitlab-Token)" } else { "Secret (HMAC-SHA256 signature)" },
            }))
        })
    })
    .await?;
    Ok(Json(out))
}

async fn webhook(
    State(srv): State<Shared>,
    Path(id): Path<String>,
    h: HeaderMap,
    body: Bytes,
) -> ApiResult {
    if h.contains_key("x-gitcafe-event") {
        return forge_gitcafe::webhook(srv, id, h, body).await;
    }
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (event, forge) = match (
        hv("x-gitea-event").or(hv("x-forgejo-event")),
        hv("x-github-event"),
        hv("x-gitlab-event"),
    ) {
        (Some(e), _, _) => (e, "gitea"),
        (None, Some(e), _) => (e, "github"),
        (None, None, Some(e)) => (e, "gitlab"),
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "not a forge webhook".into(),
            ))
        }
    };
    let sig = hv("x-gitea-signature")
        .or(hv("x-forgejo-signature"))
        .or(hv("x-hub-signature-256"))
        .or(hv("x-gitlab-token"));
    let s2 = srv.clone();
    let hook_id = id.clone();
    let n = blocking(move || {
        let bot = &s2.bot;
        s2.with_store(|s| {
            let row: Option<(String, String, String)> = s
                .conn()
                .query_row("SELECT space, secret, forge FROM srv_hooks WHERE id = ?1", [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .ok();
            let (space, secret, kind) = row.context("not found")?;
            anyhow::ensure!(kind != forge_gitcafe::FORGE, "forbidden: that connection is for GitCafe");
            let d = forge::Delivery { event: &event, forge, signature: sig.as_deref(), body: &body };
            forge::verify(&secret, &d)?;
            let handled = forge::handle(s, bot, &id, &space, &d)?;
            if handled.woke > 0 {
                s2.fire_due_reminders(s)?;
            }
            let applied = handled.applied;
            if let Ok(p) = serde_json::from_slice::<serde_json::Value>(&body) {
                let (repo, url) = forge::repo_of(&p);
                let known: Option<String> = s.conn().query_row(
                    "SELECT repo_url FROM srv_hooks WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )?;
                let url = forge_write::delivered_url(known.as_deref(), url);
                s.conn().execute(
                    "UPDATE srv_hooks SET repo = coalesce(?2, repo), repo_url = coalesce(?3, repo_url), last_delivery_at = ?4 WHERE id = ?1",
                    rusqlite::params![id, repo, url, blastfurnace_proto::now_ms()],
                )?;
            }
            Ok(applied.len())
        })
    })
    .await?;
    srv.notify();
    // A check finishing (say) can let the merge queue move.
    forge_queue::kick(&srv, &hook_id);
    forge_prs::auto_tick(&srv);
    Ok(Json(json!({ "ok": true, "events": n })))
}

#[derive(Default, Deserialize)]
struct InviteB {
    /// The areas the new account is limited to (feature `access.areas`).
    #[serde(default)]
    areas: Option<Vec<String>>,
}

/// A one-time code for a new account. The body may be left out.
async fn create_invite(
    State(srv): State<Shared>,
    h: HeaderMap,
    body: Option<Json<InviteB>>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let b = body.map(|Json(b)| b).unwrap_or_default();
    let out = blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only server admins can invite"
            );
            let areas = b.areas.as_deref().map(areas::clean).transpose()?;
            let code = db::create_invite(s, &a.account, 7)?;
            if let Some(x) = &areas {
                onboarding::invites::set_areas(s, &code, x)?;
            }
            db::audit(
                s,
                &a.account,
                "invite_created",
                &areas
                    .as_ref()
                    .map_or(String::new(), |x| format!("areas {}", x.join(","))),
            )?;
            Ok(json!({ "code": code, "expires_in_days": 7, "areas": areas }))
        })
    })
    .await?;
    Ok(Json(out))
}

// MARK: Team memory

pub(crate) fn notebook<'a>(
    srv: &Server,
    s: &'a Store,
) -> blastfurnace_engine::memory::Notebook<'a> {
    match &srv.config.memory_vault {
        Some(dir) => blastfurnace_engine::memory::Notebook::Folder(dir.clone()),
        None => {
            blastfurnace_engine::memory::Notebook::Encrypted(s, blastfurnace_engine::memory::MEMORY)
        }
    }
}

#[derive(Deserialize)]
struct NoteQ {
    path: String,
}

#[derive(Deserialize)]
struct NoteW {
    path: String,
    body: String,
}

async fn memory_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| Ok(json!({ "notes": notebook(&s2, s).list()?, "vault": s2.config.memory_vault.is_some() })))
    })
    .await?;
    Ok(Json(out))
}

async fn memory_read(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<NoteQ>) -> ApiResult {
    auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out =
        blocking(move || s2.with_store(|s| Ok(json!(notebook(&s2, s).read(&q.path)?)))).await?;
    Ok(Json(out))
}

/// Anyone on the server may add to the team's memory (agents included);
/// every change is in the audit log.
async fn memory_write(State(srv): State<Shared>, h: HeaderMap, Json(w): Json<NoteW>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let body = guard::clean(s, &w.body)?;
            anyhow::ensure!(
                !community::is_link_guest(s, &a.account)?,
                "forbidden: guests don't write the team's memory"
            );
            notebook(&s2, s).write(&w.path, &body, &a.account)?;
            db::audit(s, &a.account, "memory_written", &w.path)?;
            Ok(json!({ "ok": true }))
        })
    })
    .await?;
    Ok(Json(out))
}

/// Forgetting a note: whoever last wrote it, or a server admin.
async fn memory_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<NoteQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let nb = notebook(&s2, s);
            let n = nb.read(&q.path)?;
            anyhow::ensure!(
                db::is_admin(s, &a.account)? || n.updated_by.as_deref() == Some(a.account.as_str()),
                "forbidden: only whoever wrote it last or a server admin can forget a note"
            );
            nb.delete(&q.path)?;
            db::audit(s, &a.account, "memory_deleted", &q.path)?;
            Ok(json!({ "ok": true }))
        })
    })
    .await?;
    Ok(Json(out))
}

// MARK: Discovery

async fn dht_message(
    State(srv): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(m): Json<blastfurnace_proto::dht::Message>,
) -> ApiResult {
    let r = blocking(move || srv.with_store(|s| dht::handle(&srv, s, addr.ip(), m))).await?;
    Ok(Json(serde_json::to_value(r).unwrap_or_default()))
}

/// This company's id and signed record (no sign-in: it's public by design).
async fn get_company(State(srv): State<Shared>) -> ApiResult {
    let r = blocking(move || {
        srv.with_store(|s| {
        let id = dht::company_id(s)?;
        let signpost = (srv.config.signpost && !srv.hidden()).then(|| signpost::key_for(s).ok()).flatten();
        Ok(json!({ "id": id, "record": dht::own_record(&srv, s).ok(), "signpost_key": signpost, "flux": flux::public_record(s) }))
    })
    })
    .await?;
    Ok(Json(r))
}

#[derive(Deserialize)]
struct ResolveQ {
    id: String,
}

async fn resolve_company(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ResolveQ>,
) -> ApiResult {
    auth(&srv, &h).await?;
    let r = dht::resolve(&srv, &q.id)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "record": r })))
}

// MARK: Anchoring

#[derive(Deserialize)]
struct PostQ {
    post: String,
}

async fn get_anchor(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<PostQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| anchor::proofs(s, &a.account, &q.post))).await?,
    ))
}

#[derive(Deserialize)]
struct ExportQ {
    post: String,
    upto_seq: i64,
    #[serde(default)]
    events: bool,
}

#[derive(Deserialize)]
struct AnchorSpaceQ {
    space: String,
}

/// A space's blockchain proofs switches (spec §11.9).
async fn get_anchor_settings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<AnchorSpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| proof_switch::settings(s, &a.account, &q.space)))
            .await?,
    ))
}

/// A `.bfproof` package for one snapshot (spec §11.7).
async fn get_anchor_export(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<ExportQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| anchor::export(s, &a.account, &q.post, q.upto_seq, q.events))
        })
        .await?,
    ))
}

/// The server's signed identity record (spec §11.8); public.
async fn get_server_identity(State(srv): State<Shared>) -> ApiResult {
    Ok(Json(
        blocking(move || srv.with_store(|s| federation::identity(s))).await?,
    ))
}

async fn post_anchor(State(srv): State<Shared>, h: HeaderMap, Json(q): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let post = q["post"].as_str().unwrap_or("").to_string();
    Ok(Json(
        blocking(move || srv.with_store(|s| anchor::mark(s, &a.account, &post))).await?,
    ))
}

async fn get_anchor_config(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let c = blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: server admins only"
            );
            anchor::config(s)
        })
    })
    .await?;
    // The balance comes from the network, outside the store's lock.
    let out = blocking(move || {
        let w = anchor::wallets(&c);
        let mut v = serde_json::to_value(&c)?;
        // The key file's place stays on the server's machine.
        v["key_file"] = json!(!c.key_file.is_empty());
        if let Some(s) = v.get_mut("second").filter(|s| s.is_object()) {
            s["key_file"] = json!(s["key_file"].as_str().is_some_and(|k| !k.is_empty()));
        }
        v["wallets"] = json!(w);
        Ok(v)
    })
    .await?;
    Ok(Json(out))
}

async fn put_anchor_config(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(mut v): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    // What GET added, sent back as it came: the machine's own settings are
    // kept below whatever is sent.
    if let Some(o) = v.as_object_mut() {
        o.remove("wallets");
        o.remove("key_file");
        o.remove("algod");
        if let Some(s) = o.get_mut("second").and_then(Value::as_object_mut) {
            s.remove("key_file");
            s.remove("algod");
        }
    }
    let c: anchor::Config =
        serde_json::from_value(v).map_err(|e| anyhow::anyhow!("invalid: {e}"))?;
    blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only a server admin can set the chain"
            );
            // The program that writes to the chain runs on the server's
            // machine, so it's only set there (blastfurnace-server anchor).
            let mut c = c;
            let was = anchor::config(s)?;
            c.command = was.command;
            c.check_command = was.check_command;
            c.algod = was.algod;
            c.key_file = was.key_file;
            if let Some(x) = c.second.as_mut() {
                let old = was.second.unwrap_or_else(anchor::algorand);
                x.command = old.command;
                x.check_command = old.check_command;
                x.algod = old.algod;
                x.key_file = old.key_file;
            }
            anchor::set_config(s, &c)?;
            db::audit(
                s,
                &a.account,
                "anchor_config",
                &format!("chain {}", c.chain),
            )
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

// MARK: Search

#[derive(Deserialize)]
struct SearchQ {
    q: String,
    limit: Option<usize>,
}

async fn team_search(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SearchQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            search::search(
                &s2,
                s,
                &a.account,
                &q.q,
                q.limit.unwrap_or(30).clamp(1, 100),
            )
        })
    })
    .await?;
    Ok(Json(out))
}

// MARK: Prompt firewall

async fn get_firewall(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    let p = blocking(move || srv.with_store(|s| Ok(guard::policy(s)))).await?;
    Ok(Json(json!(p)))
}

/// Server admins (Master Smiths) set the policy for everyone.
async fn put_firewall(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(p): Json<blastfurnace_proto::firewall::Policy>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only a server admin can change the firewall"
            );
            guard::set_policy(s, &p)?;
            db::audit(
                s,
                &a.account,
                "firewall_changed",
                &serde_json::to_string(&p)?,
            )
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

// MARK: Calendar

#[derive(Deserialize)]
struct CalQ {
    from: Option<String>,
    days: Option<i64>,
    space: Option<String>,
}

#[derive(Deserialize)]
struct IdQ {
    id: String,
}

#[derive(Deserialize)]
struct KeyQ {
    key: String,
}

async fn cal_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<CalQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let from = match q.from.as_deref() {
        Some(f) => {
            blastfurnace_engine::ical::Civil::parse(f)
                .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "invalid: from".into()))?
                .day
        }
        None => blastfurnace_proto::now_ms().div_euclid(86_400_000),
    };
    let out = blocking(move || {
        srv.with_store(|s| {
            calendar::list(
                s,
                &srv,
                &a.account,
                from,
                q.days.unwrap_or(14),
                q.space.as_deref(),
            )
        })
    })
    .await?;
    Ok(Json(out))
}

async fn cal_add(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(e): Json<calendar::NewEvent>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || srv.with_store(|s| calendar::add(s, &a.account, e))).await?;
    Ok(Json(out))
}

/// Which event, and whether only one time of it.
#[derive(Deserialize)]
struct CalEventQ {
    id: String,
    #[serde(default)]
    only: bool,
}

async fn cal_change(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<CalEventQ>,
    Json(e): Json<calendar::NewEvent>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out =
        blocking(move || srv.with_store(|s| calendar::change(s, &a.account, &q.id, q.only, &e)))
            .await?;
    Ok(Json(out))
}

async fn cal_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<CalEventQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| calendar::delete(s, &a.account, &q.id, q.only))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn cal_feeds(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| calendar::feeds(s, &a.account))).await?,
    ))
}

async fn cal_add_feed(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(f): Json<calendar::NewFeed>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let id = blocking(move || s2.with_store(|s| calendar::add_feed(s, &a.account, f))).await?;
    // Fetch it now, so the person sees it work (or why not).
    calendar::refresh(&srv, Some(id.clone())).await;
    let s3 = srv.clone();
    let out = blocking(move || {
        s3.with_store(|s| {
            let (when, err): (Option<i64>, Option<String>) = s.conn().query_row(
                "SELECT last_fetch, error FROM srv_cal_feeds WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let n: i64 = s.conn().query_row(
                "SELECT count(*) FROM srv_cal_cache WHERE feed = ?1",
                [&id],
                |r| r.get(0),
            )?;
            Ok(json!({ "id": id, "events": n, "last_fetch": when, "error": err }))
        })
    })
    .await?;
    Ok(Json(out))
}

async fn cal_remove_feed(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<IdQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| calendar::remove_feed(s, &a.account, &q.id))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn cal_link(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let url = blocking(move || s2.with_store(|s| calendar::link(&s2, s, &a.account))).await?;
    let webcal = url
        .replacen("https://", "webcal://", 1)
        .replacen("http://", "webcal://", 1);
    Ok(Json(json!({ "url": url, "webcal": webcal })))
}

/// The subscription feed: the key in the link is the only credential, as
/// calendar apps can't send a bearer token.
async fn cal_ics(State(srv): State<Shared>, Query(q): Query<KeyQ>) -> Response {
    let s2 = srv.clone();
    match blocking(move || s2.with_store(|s| calendar::feed_for(&s2, s, &q.key))).await {
        Ok(body) => (
            [(
                axum::http::header::CONTENT_TYPE,
                "text/calendar; charset=utf-8",
            )],
            body,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

// MARK: The Library

async fn library_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| library::list(&s2, s, &a.account))).await?,
    ))
}

async fn library_read(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<NoteQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| library::read(&s2, s, &a.account, &q.path))).await?,
    ))
}

async fn library_write(State(srv): State<Shared>, h: HeaderMap, Json(w): Json<NoteW>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| library::write(&s2, s, &a.account, &w.path, &w.body)))
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn library_delete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<NoteQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| library::delete(&s2, s, &a.account, &q.path))).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Server admins: the web certificate the server keeps itself (`acme`):
/// its names, issuer, validity, when it renews and the last error.
async fn get_certificate(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: server admins only"
            );
            acme::status(s)
        })
    })
    .await?;
    Ok(Json(out))
}

async fn get_maesters(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            let people: Vec<Value> = library::maesters(s)?
                .into_iter()
                .filter_map(|id| {
                    s.account(&id)
                        .ok()
                        .flatten()
                        .map(|a| json!({"id": a.id, "handle": a.handle, "name": a.name}))
                })
                .collect();
            Ok(json!(people))
        })
    })
    .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct MaesterReq {
    handle: String,
    on: bool,
}

/// Server admins choose the Maesters.
async fn put_maester(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(r): Json<MaesterReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only a server admin can choose Maesters"
            );
            let who = s
                .account_by_handle(r.handle.trim_start_matches('@'))?
                .ok_or_else(|| anyhow::anyhow!("not found: no @{}", r.handle))?;
            library::set_maester(s, &who.id, r.on)?;
            db::audit(
                s,
                &a.account,
                if r.on {
                    "maester_added"
                } else {
                    "maester_removed"
                },
                &who.handle,
            )
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_ai(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only server admins can see the server's AI"
            );
            ai::public(s)
        })
    })
    .await?;
    Ok(Json(out))
}

/// The models the configured provider offers (OpenAI-compatible and
/// VibeProxy), so an app can offer a list instead of a text field.
async fn ai_providers(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    auth(&srv, &h).await?;
    Ok(Json(ai::providers()))
}

async fn ai_complete(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(req): Json<ai::AskReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(ai::answer(&srv, &a.account, req).await?))
}

async fn get_ai_models(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let (cfg, key) = blocking(move || {
        s2.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only server admins can see the server's AI"
            );
            Ok((ai::get(s)?, s.meta_get("ai_key")?.unwrap_or_default()))
        })
    })
    .await?;
    let models = ai::configured_models(&cfg, &key).await?;
    Ok(Json(json!({ "provider": cfg.provider, "models": models })))
}

#[derive(Deserialize)]
struct AiReq {
    #[serde(flatten)]
    cfg: ai::AiConfig,
    /// Leave out to keep the key; "" forgets it.
    key: Option<String>,
}

async fn put_ai(State(srv): State<Shared>, h: HeaderMap, Json(req): Json<AiReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            anyhow::ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: only server admins can change the server's AI"
            );
            ai::set(s, &a.account, &req.cfg, req.key.as_deref())?;
            ai::public(s)
        })
    })
    .await?;
    srv.notify();
    Ok(Json(out))
}

async fn audit(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            anyhow::ensure!(db::is_admin(s, &a.account)?, "forbidden: only server admins can read the audit log");
            Ok(json!({ "verified_entries": db::verify_audit(s)?, "entries": db::audit_tail(s, 200)? }))
        })
    })
    .await?;
    Ok(Json(out))
}

/// Serve on `listener`. With `tls`, every connection is TLS 1.3/1.2 with
/// hybrid post-quantum key exchange preferred (see `tls`).
pub async fn serve(
    srv: Shared,
    listener: tokio::net::TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
) -> Result<()> {
    serve_all(srv, vec![(listener, tls)]).await
}

/// One address the server answers on, with TLS or without.
pub type Listener = (tokio::net::TcpListener, Option<Arc<rustls::ServerConfig>>);

/// Listeners that wait for setup, made once it's done (see `setup`).
pub type Later = std::pin::Pin<Box<dyn std::future::Future<Output = Vec<Listener>> + Send>>;

pub(crate) type Stop = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

fn on_ctrl_c() -> Stop {
    Box::pin(async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = upkeep::stopping() => {}
        }
    })
}

/// Serves on several listeners at once (say, plain HTTP on loopback and
/// HTTPS on the tailnet); returns when any of them stops.
pub async fn serve_all(srv: Shared, listeners: Vec<Listener>) -> Result<()> {
    serve_staged(srv, listeners, vec![], None).await
}

/// Serves `now` at once; `stand_in` (loopback, while setup waits) until
/// setup is done; then the listeners `later` makes. Returns when one of
/// the lasting listeners stops.
pub async fn serve_staged(
    srv: Shared,
    now: Vec<Listener>,
    stand_in: Vec<Listener>,
    later: Option<Later>,
) -> Result<()> {
    calendar::spawn(srv.clone());
    anchor::spawn(srv.clone());
    dht::spawn(srv.clone());
    unlisted::spawn(srv.clone());
    tools_down::spawn(srv.clone());
    workflow::spawn(srv.clone());
    daily_reports::spawn(srv.clone());
    client_approvals::spawn(srv.clone());
    integration_events::spawn(srv.clone());
    routing::spawn(srv.clone());
    files::spawn(srv.clone());
    attachments::spawn(srv.clone());
    avatars::spawn(srv.clone());
    basecamp::spawn(srv.clone());
    radicle::spawn(srv.clone());
    forge_queue::spawn(srv.clone());
    forge_gitcafe::spawn(srv.clone());
    tongs::spawn(srv.clone());
    t3code::spawn(srv.clone());
    slack::spawn(srv.clone());
    teams::spawn(srv.clone());
    smelter::spawn(srv.clone());
    scheduled::spawn(srv.clone());
    flux::spawn(srv.clone());
    meetings::spawn(srv.clone());
    signpost::spawn(srv.clone());
    bellows::spawn(srv.clone());
    ai::spawn(srv.clone());
    sandboxes::manager::spawn(srv.clone());
    tuyeres::spawn(srv.clone());
    apps::spawn_mentions(srv.clone());
    federation::spawn(srv.clone());
    hub::spawn(srv.clone());
    mesh::spawn(srv.clone());
    weld::spawn(srv.clone());
    mail::spawn(srv.clone());
    desk::sla::spawn(srv.clone());
    dashboard::spawn(srv.clone());
    upkeep::spawn(srv.clone());
    for (l, tls) in now.iter().chain(&stand_in) {
        if let (None, Ok(a)) = (tls, l.local_addr()) {
            let ip = if a.ip().is_unspecified() {
                "127.0.0.1".to_string()
            } else if a.is_ipv6() {
                format!("[{}]", a.ip())
            } else {
                a.ip().to_string()
            };
            if let Ok(mut u) = srv.self_url.lock() {
                if u.as_deref().is_none_or(|x| !x.contains("127.0.0.1")) {
                    *u = Some(format!("http://{ip}:{}", a.port()));
                }
            }
        }
    }
    let app = router(srv.clone());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<()>>();
    let run =
        |app: &Router, (l, tls): Listener, tx: &tokio::sync::mpsc::UnboundedSender<Result<()>>| {
            let (app, tx) = (app.clone(), tx.clone());
            tokio::spawn(async move {
                let _ = tx.send(serve_one(app, l, tls, on_ctrl_c()).await);
            });
        };
    for l in now {
        run(&app, l, &tx);
    }
    for (l, tls) in stand_in {
        let (app, s) = (app.clone(), srv.clone());
        tokio::spawn(async move {
            let stop: Stop = Box::pin(async move {
                tokio::select! {
                    _ = s.setup_finished() => {}
                    _ = tokio::signal::ctrl_c() => {}
                    _ = upkeep::stopping() => {}
                }
            });
            if let Err(e) = serve_one(app, l, tls, stop).await {
                crate::report!("setup: the loopback listener stopped: {e:#}");
            }
        });
    }
    if let Some(later) = later {
        let (app, s, tx) = (app.clone(), srv.clone(), tx.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = s.setup_finished() => {}
                _ = tokio::signal::ctrl_c() => {
                    let _ = tx.send(Ok(()));
                    return;
                }
                _ = upkeep::stopping() => {
                    let _ = tx.send(Ok(()));
                    return;
                }
            }
            for l in later.await {
                // A loopback stand-in has stopped: point the server's own
                // clients at a plain listener that took its place.
                if let (None, Ok(a)) = (&l.1, l.0.local_addr()) {
                    if !a.ip().is_unspecified() && !a.ip().is_loopback() {
                        if let Ok(mut u) = s.self_url.lock() {
                            *u = Some(format!("http://{a}"));
                        }
                    }
                }
                run(&app, l, &tx);
            }
        });
    }
    drop(tx);
    let r = rx.recv().await.unwrap_or(Ok(()));
    if let Some(t) = srv.hosting.get() {
        // The teams stop with this server, each cleanly.
        t.stop().await;
    }
    if upkeep::restarting() {
        // An admin asked for a restart: the service manager starts it again.
        crate::report!("restart: stopped; starting again");
        std::process::exit(upkeep::RESTART_STATUS);
    }
    r
}

/// Serves one listener until `stop`.
pub(crate) async fn serve_one(
    app: Router,
    listener: tokio::net::TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    stop: Stop,
) -> Result<()> {
    match tls {
        None => tls::serve_plain_until(listener, app, stop).await,
        Some(cfg) => tls::serve_tls_until(listener, app, cfg, stop).await,
    }
}

#[cfg(test)]
mod limit_tests {
    use tower::ServiceExt;

    fn req(ip: &str, auth: bool) -> axum::http::Request<axum::body::Body> {
        let mut r = axum::http::Request::get("/.well-known/blastfurnace");
        if auth {
            r = r.header("Authorization", "Bearer not-a-real-token");
        }
        let mut r = r.body(axum::body::Body::empty()).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo(
            format!("{ip}:5000")
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        ));
        r
    }

    /// Requests without credentials are limited per network; this machine
    /// and signed requests aren't.
    #[test]
    fn anonymous_requests_are_limited_per_network() {
        let dir = tempfile::tempdir().unwrap();
        let srv = crate::anchor::tests::server(dir.path());
        let app = crate::router(srv);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut last = 0;
            for _ in 0..=super::ANONYMOUS_PER_MINUTE {
                last = app
                    .clone()
                    .oneshot(req("198.51.100.7", false))
                    .await
                    .unwrap()
                    .status()
                    .as_u16();
            }
            assert_eq!(last, 429);
            // The same /64 counts as one network; another doesn't.
            let other = app
                .clone()
                .oneshot(req("198.51.100.8", false))
                .await
                .unwrap()
                .status()
                .as_u16();
            assert_ne!(other, 429);
            assert_ne!(
                app.clone()
                    .oneshot(req("198.51.100.7", true))
                    .await
                    .unwrap()
                    .status()
                    .as_u16(),
                429
            );
            for _ in 0..=super::ANONYMOUS_PER_MINUTE {
                assert_ne!(
                    app.clone()
                        .oneshot(req("127.0.0.1", false))
                        .await
                        .unwrap()
                        .status()
                        .as_u16(),
                    429
                );
            }
        });
    }
}
