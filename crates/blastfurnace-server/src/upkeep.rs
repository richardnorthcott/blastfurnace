// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Looking after the server from the admin page (feature `upkeep`):
//! restarting it, putting settings back to their defaults, and knowing
//! when a newer Blastfurnace is out and how to update to it.
//!
//! **Restart** stops the server only where something will start it again:
//! Homebrew's service (launchd, `keep_alive`), or a service manager that
//! says so with `BLASTFURNACE_SUPERVISOR` (systemd with `Restart=always`,
//! Docker with a restart policy, Syrup). Anywhere else it says how to
//! restart and leaves the server running. It is a server admin's own act,
//! in person (not an admin key), with a fresh password, and audited. The
//! server finishes the answer, stops taking requests and exits with 75,
//! so `Restart=on-failure` brings it back too.
//!
//! **New versions**: with the `update_check` setting on, once a day, or
//! when an admin presses Check, the server asks GitHub for the latest
//! release of this project (a fixed address; nothing about the server is
//! sent). It never updates itself: the admin page shows the steps for how
//! this server was installed. Releases are signed; the steps check them.

use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Where releases are asked for and shown. Never taken from a request.
pub const LATEST: &str =
    "https://api.github.com/repos/richardnorthcott/blastfurnace/releases/latest";
pub const RELEASES: &str = "https://github.com/richardnorthcott/blastfurnace/releases";
/// The exit status that asks a service manager for a restart.
pub const RESTART_STATUS: i32 = 75;
const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);

static RESTARTING: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Whether the `update_check` setting is on (off unless an admin turns it on).
pub fn check_on(s: &Store) -> bool {
    crate::admin::saved(s)
        .get("update_check")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// MARK: how this server runs

/// How this copy of the server was installed, which decides the steps to
/// update it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    /// `head`: built from the main branch (`brew install --HEAD`).
    Homebrew {
        head: bool,
    },
    Docker,
    Syrup,
    Systemd,
    Other,
}

impl Install {
    pub fn name(self) -> &'static str {
        match self {
            Install::Homebrew { .. } => "homebrew",
            Install::Docker => "docker",
            Install::Syrup => "syrup",
            Install::Systemd => "systemd",
            Install::Other => "other",
        }
    }
}

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn set(env: Env, k: &str) -> Option<String> {
    env(k)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn install_of(exe: &Path, env: Env, in_docker: bool) -> Install {
    let path = exe.to_string_lossy();
    if set(env, "BLASTFURNACE_SUPERVISOR").as_deref() == Some("syrup")
        || path.contains("Syrup.app/")
    {
        Install::Syrup
    } else if let Some((_, rest)) = path.split_once("/Cellar/blastfurnace/") {
        Install::Homebrew {
            head: rest.starts_with("HEAD"),
        }
    } else if in_docker {
        Install::Docker
    } else if set(env, "INVOCATION_ID").is_some() {
        Install::Systemd
    } else {
        Install::Other
    }
}

/// What will start the server again if it exits, or `None`.
pub fn supervisor(env: Env) -> Option<&'static str> {
    match set(env, "BLASTFURNACE_SUPERVISOR").as_deref() {
        Some("homebrew") => return Some("homebrew"),
        Some("launchd") => return Some("launchd"),
        Some("systemd") => return Some("systemd"),
        Some("docker") => return Some("docker"),
        Some("syrup") => return Some("syrup"),
        // The main server, which runs this team (`hosting`).
        Some("host") => return Some("host"),
        Some(_) => return None,
        None => {}
    }
    // Homebrew's service keeps the server alive (`keep_alive true`).
    let label = set(env, "XPC_SERVICE_NAME").unwrap_or_default();
    (label.starts_with("homebrew.mxcl.") || label.starts_with("sh.brew.")).then_some("homebrew")
}

fn here() -> (Install, Option<&'static str>) {
    let env = |k: &str| std::env::var(k).ok();
    let exe = std::env::current_exe().unwrap_or_default();
    (
        install_of(&exe, &env, Path::new("/.dockerenv").exists()),
        supervisor(&env),
    )
}

/// How this copy was installed.
pub fn installed() -> Install {
    here().0
}

/// A newer release this server has heard of from the project, if any.
pub fn known_newer(s: &Store) -> Result<Option<String>> {
    let known: Value = s
        .meta_get("upkeep_latest")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    Ok(known["version"]
        .as_str()
        .filter(|v| newer(v, version()))
        .map(str::to_string))
}

/// How to restart by hand, where the server can't restart itself.
fn restart_by_hand(install: Install) -> &'static str {
    match install {
        Install::Homebrew { .. } => "brew services restart blastfurnace",
        Install::Docker => "docker compose restart",
        Install::Syrup => "Restart it from Syrup's settings",
        Install::Systemd => "sudo systemctl restart blastfurnace",
        Install::Other => "Stop the server and start it again where it runs",
    }
}

/// The steps that update this server to `to` (a version such as 1.0.4).
pub fn steps(install: Install, to: &str) -> Vec<String> {
    let v = format!("v{to}");
    match install {
        Install::Homebrew { head: false } => vec![
            "brew update".into(),
            "brew upgrade blastfurnace".into(),
            "brew services restart blastfurnace".into(),
        ],
        Install::Homebrew { head: true } => vec![
            "brew upgrade --fetch-HEAD blastfurnace".into(),
            "brew services restart blastfurnace".into(),
        ],
        Install::Docker => vec![
            format!("In the Blastfurnace folder: git fetch --tags && git checkout {v}"),
            "docker compose up -d --build".into(),
        ],
        Install::Syrup => vec![
            "Update Syrup: its Blastfurnace server is updated with it.".into(),
        ],
        Install::Systemd | Install::Other => vec![
            format!("Download the archive for this computer, SHA256SUMS, SHA256SUMS.sig, provenance-{v}.json and its .sig from {RELEASES}/tag/{v}"),
            format!("Check them with the project's own script: scripts/verify-release.sh FOLDER {v}"),
            "Put the new blastfurnace-server in place of the old one".into(),
            restart_by_hand(install).into(),
        ],
    }
}

// MARK: restarting

/// Whether a restart was asked for: the listeners stop, and the process
/// exits with [`RESTART_STATUS`].
pub fn restarting() -> bool {
    RESTARTING.load(Ordering::SeqCst)
}

/// Ends when a restart or a stop is asked for. Listeners wait on this as
/// on Ctrl-C.
pub async fn stopping() {
    loop {
        let woken = WAKE.notified();
        let mut woken = std::pin::pin!(woken);
        // Counted as waiting before looking, so no wake is missed.
        woken.as_mut().enable();
        if restarting() || STOPPING.load(Ordering::SeqCst) {
            return;
        }
        woken.await;
    }
}

/// Stops the listeners, and so the server, for good.
pub(crate) fn stop() {
    STOPPING.store(true, Ordering::SeqCst);
    WAKE.notify_waiters();
}

/// Stops taking requests in a moment (so the answer gets out), and exits
/// if stopping takes too long.
fn begin_restart() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        RESTARTING.store(true, Ordering::SeqCst);
        WAKE.notify_waiters();
        tokio::time::sleep(Duration::from_secs(20)).await;
        crate::report!("restart: the server didn't stop in time; exiting");
        std::process::exit(RESTART_STATUS);
    });
}

// MARK: new versions

/// A release: its version (without the v) and its page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Latest {
    pub version: String,
    pub url: String,
}

fn parts(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().trim_start_matches('v').split('.');
    let n = |x: Option<&str>| x.and_then(|x| x.parse().ok());
    let out = (n(it.next())?, n(it.next())?, n(it.next())?);
    it.next().is_none().then_some(out)
}

/// Whether `latest` is newer than `ours`.
pub fn newer(latest: &str, ours: &str) -> bool {
    matches!((parts(latest), parts(ours)), (Some(a), Some(b)) if a > b)
}

/// GitHub's answer for the latest release. Only a plain vX.Y.Z tag counts,
/// and the page is always this project's own.
pub fn parse_latest(v: &Value) -> Result<Latest> {
    let tag = v["tag_name"]
        .as_str()
        .context("no tag in GitHub's answer")?;
    if parts(tag).is_none() || !tag.starts_with('v') {
        bail!("the latest release's tag isn't a version: {tag:.40}");
    }
    if v["draft"] == true || v["prerelease"] == true {
        bail!("the latest release is a draft or a pre-release");
    }
    Ok(Latest {
        version: tag.trim_start_matches('v').to_string(),
        url: format!("{RELEASES}/tag/{tag}"),
    })
}

/// Asks GitHub; remembers the answer and when it was asked.
async fn check(srv: &Shared) -> Result<Latest> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        // GitHub wants a User-Agent: the project's name, and nothing else.
        .user_agent("Blastfurnace")
        .build()?;
    let r = http
        .get(LATEST)
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("GitHub didn't answer")?;
    if !r.status().is_success() {
        bail!("GitHub answered {}", r.status().as_u16());
    }
    let latest = parse_latest(&r.json::<Value>().await?)?;
    let (s2, l) = (srv.clone(), latest.clone());
    blocking(move || {
        s2.with_store(|s| {
            s.meta_set(
                "upkeep_latest",
                &json!({"version": l.version, "url": l.url, "checked_at": now_ms()}).to_string(),
            )
        })
    })
    .await
    .map_err(|e| anyhow::anyhow!(e.1))?;
    Ok(latest)
}

/// Looks once a day while `update_check` is on.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        loop {
            let s2 = srv.clone();
            let on = blocking(move || s2.with_store(|s| Ok(check_on(s)))).await;
            if matches!(on, Ok(true)) {
                if let Err(e) = check(&srv).await {
                    crate::report!("upkeep: couldn't look for a new version: {e:#}");
                }
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// `GET /v1/admin/upkeep`: the version, whether the server can restart
/// itself, and what's known about newer versions.
pub fn state(s: &Store) -> Result<Value> {
    let (install, sup) = here();
    state_for(s, install, sup)
}

pub fn state_for(s: &Store, install: Install, sup: Option<&str>) -> Result<Value> {
    let known: Value = s
        .meta_get("upkeep_latest")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let latest = known["version"].as_str().unwrap_or("");
    let is_newer = newer(latest, version());
    Ok(json!({
        "version": version(),
        "install": install.name(),
        "restart": match sup {
            Some(by) => json!({"possible": true, "by": by}),
            None => json!({
                "possible": false,
                "why": "Nothing on this machine would start the server again, so it isn't stopped from here.",
                "by_hand": restart_by_hand(install),
            }),
        },
        // What people's apps have that this server is too old for.
        "needs": crate::needs::state(s)?,
        "update": {
            "check_on": check_on(s),
            "checked_at": known["checked_at"],
            "latest": if latest.is_empty() { Value::Null } else { json!(latest) },
            "newer": is_newer,
            "url": if is_newer { known["url"].clone() } else { Value::Null },
            "steps": if !is_newer {
                json!([])
            } else if crate::hosting::hosted() {
                json!(["Whoever runs this server updates it, for every team on it at once."])
            } else {
                json!(steps(install, latest))
            },
            "automatic": false,
        },
    }))
}

// MARK: HTTP

/// A server admin, in person: not an admin key, an agent or a device the
/// server signs for.
pub(crate) async fn admin_person(srv: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let a = crate::onboarding::in_person(srv, h).await?;
    let (s2, acct) = (srv.clone(), a.account.clone());
    if !blocking(move || s2.with_store(|s| db::is_admin(s, &acct))).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: server admins only".into(),
        ));
    }
    Ok(a.account)
}

async fn state_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    crate::admin::admin(&srv, &h).await?;
    Ok(Json(blocking(move || srv.with_store(|s| state(s))).await?))
}

#[derive(Deserialize, Default)]
struct ConfirmB {
    #[serde(default)]
    confirm: bool,
}

async fn restart_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    b: Option<Json<ConfirmB>>,
) -> ApiResult {
    let who = admin_person(&srv, &h).await?;
    let (install, sup) = here();
    let Some(by) = sup else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "conflict: nothing on this machine would start the server again, so it wasn't stopped. Restart it where it runs: {}",
                restart_by_hand(install)
            ),
        ));
    };
    if !b.is_some_and(|b| b.confirm) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: send confirm: true to restart the server".into(),
        ));
    }
    blocking(move || srv.with_store(|s| db::audit(s, &who, "server_restarted", by))).await?;
    crate::report!("restart: asked for by an admin; {by} starts the server again");
    begin_restart();
    Ok(Json(json!({"ok": true, "by": by})))
}

async fn check_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let who = crate::admin::admin(&srv, &h).await?;
    if let Err(e) = check(&srv).await {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            format!("unavailable: couldn't look for a new version: {e:#}"),
        ));
    }
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                db::audit(s, &who, "update_checked", "")?;
                state(s)
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct RestoreB {
    keys: Vec<String>,
    #[serde(default)]
    confirm: bool,
}

async fn restore_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<RestoreB>,
) -> Result<Response, ApiError> {
    let who = crate::admin::admin(&srv, &h).await?;
    // As for changing them: a key never shortens or lengthens sign-ins.
    if crate::admin::bearer_is_key(&h)
        && b.keys.iter().any(|k| crate::sessions::setting(k).is_some())
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "forbidden: an admin key can't change how long sessions, keys and tokens last".into(),
        ));
    }
    if b.keys.is_empty() || b.keys.len() > 100 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid: name the settings in keys".into(),
        ));
    }
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            let mut warnings = vec![];
            for k in &b.keys {
                if let Some(why) = crate::admin::restore_warning(&s2, s, k, &host)? {
                    warnings.push(json!({"key": k, "why": why}));
                }
            }
            if !warnings.is_empty() && !b.confirm {
                return Ok(Err(warnings));
            }
            let mut r = crate::admin::restore(&s2, s, &who, &b.keys)?;
            r["warnings"] = json!(warnings);
            Ok(Ok(r))
        })
    })
    .await?;
    Ok(match out {
        Ok(v) => Json(v).into_response(),
        Err(warnings) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "confirm_needed: look at the warnings, then send confirm: true",
                "code": "confirm_needed",
                "warnings": warnings,
            })),
        )
            .into_response(),
    })
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/admin/upkeep", get(state_route))
        .route("/v1/admin/restart", post(restart_route))
        .route("/v1/admin/update/check", post(check_route))
        .route("/v1/admin/settings/restore", post(restore_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string())
    }

    #[test]
    fn only_a_service_manager_restarts() {
        assert_eq!(supervisor(&env(&[])), None);
        assert_eq!(
            supervisor(&env(&[("XPC_SERVICE_NAME", "homebrew.mxcl.blastfurnace")])),
            Some("homebrew")
        );
        assert_eq!(
            supervisor(&env(&[("XPC_SERVICE_NAME", "sh.brew.blastfurnace")])),
            Some("homebrew")
        );
        // A launchd job of someone else's, which may not keep it alive.
        assert_eq!(
            supervisor(&env(&[("XPC_SERVICE_NAME", "com.example.thing")])),
            None
        );
        // systemd alone doesn't restart: the unit says so.
        assert_eq!(supervisor(&env(&[("INVOCATION_ID", "abc")])), None);
        assert_eq!(
            supervisor(&env(&[("BLASTFURNACE_SUPERVISOR", "systemd")])),
            Some("systemd")
        );
        assert_eq!(
            supervisor(&env(&[("BLASTFURNACE_SUPERVISOR", "docker")])),
            Some("docker")
        );
        // none wins, and an unknown name is no promise.
        assert_eq!(
            supervisor(&env(&[
                ("BLASTFURNACE_SUPERVISOR", "none"),
                ("XPC_SERVICE_NAME", "sh.brew.x")
            ])),
            None
        );
        assert_eq!(
            supervisor(&env(&[("BLASTFURNACE_SUPERVISOR", "rm -rf")])),
            None
        );
    }

    #[test]
    fn how_it_was_installed() {
        let none = env(&[]);
        let p = |s: &str| std::path::PathBuf::from(s);
        assert_eq!(
            install_of(
                &p("/opt/homebrew/Cellar/blastfurnace/1.0.3/bin/blastfurnace-server"),
                &none,
                false
            ),
            Install::Homebrew { head: false }
        );
        assert_eq!(
            install_of(
                &p("/opt/homebrew/Cellar/blastfurnace/HEAD-358d60f/bin/blastfurnace-server"),
                &none,
                false
            ),
            Install::Homebrew { head: true }
        );
        assert_eq!(
            install_of(&p("/usr/local/bin/blastfurnace-server"), &none, true),
            Install::Docker
        );
        assert_eq!(
            install_of(
                &p("/Applications/Syrup.app/Contents/MacOS/blastfurnace-server"),
                &none,
                false
            ),
            Install::Syrup
        );
        assert_eq!(
            install_of(
                &p("/usr/bin/blastfurnace-server"),
                &env(&[("INVOCATION_ID", "x")]),
                false
            ),
            Install::Systemd
        );
        assert_eq!(
            install_of(&p("/usr/bin/blastfurnace-server"), &none, false),
            Install::Other
        );
        assert!(steps(Install::Homebrew { head: true }, "1.0.4")[0].contains("--fetch-HEAD"));
        assert!(steps(Install::Other, "1.0.4")
            .iter()
            .any(|s| s.contains("verify-release.sh FOLDER v1.0.4")));
    }

    #[test]
    fn only_a_plain_newer_release_counts() {
        assert!(newer("1.0.4", "1.0.3"));
        assert!(newer("1.1.0", "1.0.9"));
        assert!(!newer("1.0.3", "1.0.3"));
        assert!(!newer("1.0.2", "1.0.3"));
        assert!(!newer("1.0", "0.9.0"));
        assert!(!newer("2.0.0-rc1", "1.0.0"));
        let l = parse_latest(&json!({"tag_name": "v1.0.4", "html_url": "https://evil.example/x"}))
            .unwrap();
        // The page is always the project's own, whatever the answer says.
        assert_eq!(
            l,
            Latest {
                version: "1.0.4".into(),
                url: format!("{RELEASES}/tag/v1.0.4")
            }
        );
        assert!(parse_latest(&json!({"tag_name": "1.0.4"})).is_err());
        assert!(parse_latest(&json!({"tag_name": "v1.0.4; curl x"})).is_err());
        assert!(parse_latest(&json!({"tag_name": "v1.0.4", "prerelease": true})).is_err());
        assert!(parse_latest(&json!({})).is_err());
    }

    #[test]
    fn the_state_shows_steps_only_for_a_newer_version() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db"), &[1u8; 32]).unwrap();
        let v = state_for(&s, Install::Other, None).unwrap();
        assert_eq!(v["restart"]["possible"], false);
        assert_eq!(v["update"]["newer"], false);
        assert_eq!(v["update"]["check_on"], false);
        s.meta_set("upkeep_latest", &json!({"version": "999.0.0", "url": format!("{RELEASES}/tag/v999.0.0"), "checked_at": 1}).to_string()).unwrap();
        let v = state_for(&s, Install::Homebrew { head: false }, Some("homebrew")).unwrap();
        assert_eq!(v["restart"]["by"], "homebrew");
        assert_eq!(v["update"]["newer"], true);
        assert_eq!(v["update"]["steps"][1], "brew upgrade blastfurnace");
    }
}
