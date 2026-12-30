// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Several teams on one Blastfurnace (feature `hosting`).
//!
//! **Apart by construction.** Every team but the first is a server process
//! of its own, with its own folder (`teams/<id>/` in the data folder), and
//! so its own database, key, accounts, admins, settings, certificates and
//! logs. The main server starts these processes, watches them and starts
//! them again; it never opens their databases, and no request goes from one
//! team to another through it. A team tells the main server a line of
//! numbers now and then ([`Report`]), and nothing else.
//!
//! **Living and dying together.** The main server holds each team's
//! standard input. When the main server ends, however it ends, that input
//! closes and the team stops cleanly. A new version of the main server
//! starts the teams with the same new version. A team that fails to start
//! (a migration that goes wrong, a port someone took) is tried again,
//! slower each time, and says why; the others go on.
//!
//! **Addresses.** A team is an origin of its own: a port of its own on the
//! main server's name, or a web name of its own. With `--https-listen`,
//! names share that port: the main server reads which name a TLS
//! connection asks for and hands the connection over unopened
//! ([`crate::tls::share`]), so the team holds its own certificate and the
//! main server can't read what passes.
//!
//! **Who.** Admins of the first team run the host: they list, make, back
//! up, pause and remove teams. A team's own admins run that team and don't
//! see the others. Teams share one machine and one system account, so what
//! would let a team's admin reach the machine is off in them
//! ([`refuse`], [`LOCKED`]). Whoever owns the machine can read all of it.

use crate::{blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use blastfurnace_proto::{new_id, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::watch;

/// A team's own description, in its folder, so the folder can be moved.
const FILE: &str = "team.json";
/// What a team's report lines start with, on its standard output.
const REPORT: &str = "BLASTFURNACE-TEAM ";
const REPORT_EVERY: Duration = Duration::from_secs(30);
/// Teams on one server, the first one aside.
const MAX_TEAMS: usize = 50;
/// How long a team has to stop by itself.
const STOP_WITHIN: Duration = Duration::from_secs(15);
/// How long the link for a team's first admin lasts.
pub const LINK_DAYS: i64 = 7;

// MARK: a team's own process

static HOSTED: AtomicBool = AtomicBool::new(false);

/// Settings that whoever runs the host decides, not a team's admin: where
/// it listens, and what of the machine's own network it may reach.
pub const LOCKED: &[&str] = &[
    "public_url",
    "tailscale",
    "tailscale_port",
    "bonjour",
    "https_listen",
    "pq_only",
    "dht_peers",
    "signpost",
    crate::outbound::LAN_SETTING,
];

/// Whether this process is one of several teams on a host.
pub fn hosted() -> bool {
    HOSTED.load(Ordering::Relaxed)
}

/// Marks this process as a team's; before anything is served.
pub fn set_hosted() {
    HOSTED.store(true, Ordering::Relaxed);
}

/// Refuses, in a hosted team, what would reach the machine it shares.
pub fn refuse(what: &str) -> Result<()> {
    ensure!(
        !hosted(),
        "forbidden: {what} works on the machine this team shares with others, so only a server of its own can use it"
    );
    Ok(())
}

/// Folders in the main server's data folder that belong to other teams.
pub const FOLDERS: &[&str] = &["teams", "teams-removed", "team-backups", "team-backup-keys"];

/// Whether a setting is the host's to decide.
pub fn locked(key: &str) -> bool {
    hosted() && LOCKED.contains(&key)
}

pub const LOCKED_WHY: &str =
    "forbidden: whoever runs the server this team is on decides that, for every team on it";

/// Refuses, in a hosted team, an address inside the host's own network
/// (nothing, or an empty address, is fine).
pub fn guard_url(u: &str) -> Result<()> {
    if hosted() && !u.trim().is_empty() {
        crate::outbound::check_url(u, cfg!(debug_assertions), &Default::default())?;
    }
    Ok(())
}

/// Finds only addresses on the internet.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|a| crate::outbound::allowed_ip(a.ip(), cfg!(debug_assertions)))
                .collect();
            if found.is_empty() {
                return Err("that name leads into the server's own network".into());
            }
            let found: reqwest::dns::Addrs = Box::new(found.into_iter());
            Ok(found)
        })
    }
}

/// In a hosted team, keeps a client out of the host's own network, also
/// after redirects.
pub fn fence(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    if !hosted() {
        return b;
    }
    b.dns_resolver(Arc::new(PublicOnly))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() > 5 || guard_url(a.url().as_str()).is_err() {
                a.stop()
            } else {
                a.follow()
            }
        }))
}

/// What a team tells the main server about itself. Numbers and names of
/// the team itself; never anything people wrote.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub name: String,
    pub url: String,
    pub health: String,
    pub people: i64,
    pub database_bytes: Option<u64>,
    pub data_bytes: Option<u64>,
    pub memory_bytes: Option<u64>,
    /// No admin yet: its first-admin link hasn't been used.
    pub needs_admin: bool,
    /// Its admin hid it (`unlisted`), so it isn't named to anyone.
    #[serde(default)]
    pub hidden: bool,
    /// The loopback port that takes connections handed over by the main server.
    #[serde(default)]
    pub shared_port: Option<u16>,
}

/// The memory this process uses now (resident; elsewhere than Linux and
/// macOS, the most it has used).
pub fn memory_now() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: proc_taskinfo is plain numbers; all zeros is a valid value.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
        let n = unsafe {
            libc::proc_pidinfo(
                std::process::id() as libc::c_int,
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        if n == size {
            return Some(info.pti_resident_size);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let t = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = t.split(' ').nth(1)?.parse().ok()?;
        // SAFETY: sysconf only reads a number.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Some(pages * u64::try_from(size).ok()?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::admin::usage().map(|u| u.0)
    }
}

/// This server's own report.
fn report(srv: &Shared) -> Result<Report> {
    let (health, people, sizes) = crate::dashboard::summary(srv)?;
    Ok(Report {
        name: srv.config.name.clone(),
        url: crate::reach::base(srv, None)?,
        health,
        people,
        database_bytes: sizes.database,
        data_bytes: sizes.data,
        memory_bytes: memory_now(),
        needs_admin: srv.setup_needed(),
        hidden: srv.hidden(),
        shared_port: crate::tls::behind().map(|a| a.port()),
    })
}

/// In a team's process: reports to the main server, and stops when the
/// main server closes the line or is gone.
pub fn follow_host(srv: Shared) {
    std::thread::spawn(|| {
        let mut b = [0u8; 64];
        loop {
            match std::io::Read::read(&mut std::io::stdin(), &mut b) {
                Ok(0) => break,
                Err(e) if e.kind() != std::io::ErrorKind::Interrupted => break,
                _ => {}
            }
        }
        crate::upkeep::stop();
        std::thread::sleep(Duration::from_secs(10));
        std::process::exit(0);
    });
    tokio::spawn(async move {
        let mut hidden = srv.watch_hidden();
        loop {
            hidden.borrow_and_update();
            let s2 = srv.clone();
            if let Ok(r) = blocking(move || report(&s2)).await {
                use std::io::Write;
                let line = serde_json::to_string(&r).unwrap_or_default();
                let mut o = std::io::stdout().lock();
                let _ = writeln!(o, "{REPORT}{line}").and_then(|()| o.flush());
            }
            // Sooner once the first admin exists, so the host shows it.
            if srv.setup_needed() {
                tokio::select! {
                    _ = tokio::time::sleep(REPORT_EVERY) => {}
                    _ = srv.setup_finished() => {}
                }
            } else {
                // And when it hides, so the host stops naming it.
                tokio::select! {
                    _ = tokio::time::sleep(REPORT_EVERY) => {}
                    _ = hidden.changed() => {}
                }
            }
        }
    });
}

// MARK: how the main server was started

/// The automatic certificate settings a team's own name uses too.
#[derive(Debug, Clone, Default)]
pub struct Acme {
    pub email: Option<String>,
    pub directory: Option<String>,
    pub root: Option<PathBuf>,
}

/// What the main server knows about its own addresses, from which each
/// team's are made.
#[derive(Debug, Clone)]
pub struct Plan {
    pub listen: SocketAddr,
    pub insecure_http: bool,
    /// The certificate files given at start.
    pub cert: Option<(PathBuf, PathBuf)>,
    /// The address `--https-listen` serves.
    pub https: Option<SocketAddr>,
    pub acme: Option<Acme>,
    /// `auto`, `on` or `off`.
    pub tailscale: String,
    pub pq_only: bool,
    pub bonjour: bool,
    /// The public address, if someone set one.
    pub public_url: Option<String>,
}

fn url_port(u: &reqwest::Url) -> u16 {
    u.port_or_known_default().unwrap_or(443)
}

impl Plan {
    /// Whether a new team can't have an address made up for it, and why.
    fn needs_address(&self) -> Option<&'static str> {
        if self.https.is_some() && self.acme.is_some() {
            return Some("Give the team a web name of its own, such as team.example.com, and point it at this server as you did for the main one. Its certificate is fetched by itself.");
        }
        let own = self
            .public_url
            .as_deref()
            .and_then(|u| reqwest::Url::parse(u).ok());
        match own {
            Some(u) if self.https.is_none() && url_port(&u) != self.listen.port() => Some("Something in front of this server passes requests on to it. Give the team a web name of its own there, and pass that name on to the address shown after the team is made."),
            _ => None,
        }
    }

    /// Whether this address is served on the shared HTTPS port.
    fn shares(&self, address: Option<&str>) -> bool {
        self.https.is_some_and(|h| {
            address
                .and_then(|a| reqwest::Url::parse(a).ok())
                .is_some_and(|u| {
                    u.scheme() == "https"
                        && (url_port(&u) == h.port() || url_port(&u) == 443)
                        && u.domain().is_some()
                })
        })
    }

    /// Where a team's own port is opened.
    fn listen_for(&self, t: &TeamFile) -> SocketAddr {
        let ip = if self.shares(t.address.as_deref()) {
            IpAddr::from([127, 0, 0, 1])
        } else {
            match (self.https, &self.cert) {
                // The main certificate, on a port of its own.
                (Some(h), Some(_)) => h.ip(),
                _ => self.listen.ip(),
            }
        };
        SocketAddr::new(ip, t.port)
    }

    /// Where a proxy in front should pass a team's requests on to.
    fn forward_to(&self, t: &TeamFile) -> Option<String> {
        (t.address.is_some() && !self.shares(t.address.as_deref())).then(|| {
            let mut a = self.listen_for(t);
            if a.ip().is_unspecified() {
                a.set_ip(IpAddr::from([127, 0, 0, 1]));
            }
            let scheme = if self.cert.is_some() { "https" } else { "http" };
            format!("{scheme}://{a}")
        })
    }

    /// The arguments a team's server is started with.
    fn args(&self, dir: &FsPath, t: &TeamFile) -> Vec<String> {
        let mut a: Vec<String> = vec![
            "--data".into(),
            dir.display().to_string(),
            "serve".into(),
            "--hosted".into(),
            "--first-name".into(),
            t.name.clone(),
        ];
        let mut add = |k: &str, v: String| a.extend([k.to_string(), v]);
        let cert = |add: &mut dyn FnMut(&str, String)| {
            if let Some((c, k)) = &self.cert {
                add("--tls-cert", c.display().to_string());
                add("--tls-key", k.display().to_string());
            }
        };
        let listen = self.listen_for(t);
        if self.shares(t.address.as_deref()) {
            // The main server hands its connections over on loopback.
            add("--https-listen", "127.0.0.1:0".into());
            if let (Some(c), Some(d)) = (&self.acme, t.host()) {
                add("--acme-domain", d);
                if let Some(e) = &c.email {
                    add("--acme-email", e.clone());
                }
                if let Some(d) = &c.directory {
                    add("--acme-directory", d.clone());
                }
                if let Some(r) = &c.root {
                    add("--acme-root", r.display().to_string());
                }
            } else {
                cert(&mut add);
            }
        } else {
            cert(&mut add);
        }
        if let Some(p) = t.address.clone().or_else(|| self.beside(t.port)) {
            add("--public-url", p);
        }
        // An address for every network covers the tailnet's as well.
        let tailscale = if listen.ip().is_unspecified() {
            "off".into()
        } else {
            self.tailscale.clone()
        };
        add("--listen", listen.to_string());
        add("--tailscale", tailscale);
        add("--tailscale-port", t.port.to_string());
        if self.acme.is_some() && self.shares(t.address.as_deref()) {
            a.push("--acme-agree-tos".into());
        }
        if self.pq_only {
            a.push("--pq-only".into());
        }
        if self.insecure_http && self.https.is_none() {
            a.push("--insecure-http".into());
        }
        if !self.bonjour || !t.listed {
            a.push("--no-bonjour".into());
        }
        a
    }

    /// The main server's own address, on a team's port. None where the
    /// team works its address out as the main server did.
    fn beside(&self, port: u16) -> Option<String> {
        let mut u = reqwest::Url::parse(self.public_url.as_deref()?).ok()?;
        u.set_port(Some(port)).ok()?;
        Some(u.as_str().trim_end_matches('/').to_string())
    }
}

// MARK: a team's file

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LastBackup {
    pub at: i64,
    pub ok: bool,
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TeamFile {
    pub id: String,
    pub name: String,
    pub port: u16,
    /// A web address of its own (`https://team.example.com`).
    #[serde(default)]
    pub address: Option<String>,
    /// Shown to people who ask which teams are here.
    #[serde(default)]
    pub listed: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub backup: Option<LastBackup>,
}

impl TeamFile {
    fn host(&self) -> Option<String> {
        reqwest::Url::parse(self.address.as_deref()?)
            .ok()?
            .host_str()
            .map(str::to_ascii_lowercase)
    }

    fn save(&self, dir: &FsPath) -> Result<()> {
        let tmp = dir.join(format!(".{FILE}.new"));
        let _ = std::fs::remove_file(&tmp);
        crate::keys::write_private(&tmp, &serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, dir.join(FILE))?;
        Ok(())
    }
}

/// A web address as an admin types it: a name, or `https://name[:port]`.
fn clean_address(t: &str) -> Result<Option<String>> {
    let t = t.trim().trim_end_matches('/');
    if t.is_empty() {
        return Ok(None);
    }
    let full = if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    let u = reqwest::Url::parse(&full)
        .map_err(|_| anyhow::anyhow!("invalid: an address is a name such as team.example.com"))?;
    ensure!(
        u.scheme() == "https"
            && u.domain().is_some_and(|d| d.contains('.'))
            && matches!(u.path(), "" | "/")
            && u.query().is_none()
            && u.fragment().is_none()
            && u.username().is_empty()
            && u.password().is_none(),
        "invalid: an address is a web name of the team's own, such as team.example.com, without a path"
    );
    Ok(Some(u.as_str().trim_end_matches('/').to_string()))
}

fn clean_name(t: &str) -> Result<String> {
    let n = t
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(
        !n.is_empty() && n.chars().count() <= 60 && !n.starts_with('-'),
        "invalid: a team's name is 1 to 60 characters"
    );
    Ok(n)
}

// MARK: the teams, in the main server

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Want {
    run: bool,
    /// Counts restarts asked for.
    turn: u64,
    gone: bool,
}

#[derive(Debug, Clone, Default)]
struct Now {
    state: &'static str,
    reason: Option<String>,
    report: Option<Report>,
    backing_up: bool,
    /// A removal is on its way: nothing else may start.
    leaving: bool,
}

struct Team {
    file: TeamFile,
    now: Now,
    want: watch::Sender<Want>,
    /// Goes up whenever `now` changes.
    seen: watch::Sender<u64>,
}

/// The teams a main server runs.
pub struct Teams {
    data: PathBuf,
    exe: PathBuf,
    plan: Plan,
    main_url: String,
    /// Where the main database's key is: a team's goes to the same kind
    /// of place.
    key: crate::keys::Place,
    list: Mutex<BTreeMap<String, Team>>,
    main_backup: Mutex<(bool, Option<LastBackup>)>,
    /// One making or removing at a time.
    turn: tokio::sync::Mutex<()>,
}

type Host = Arc<Teams>;

/// What a team's process may see of the main server's environment: never
/// its keys, tokens or other settings.
const ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TZ",
    "TZDIR",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SystemRoot",
    "SYSTEMROOT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    // How the machine reaches the internet.
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "BLASTFURNACE_WEB_DIR",
];

impl Teams {
    /// Reads the teams in the data folder. Nothing runs yet.
    pub fn load(
        data: &FsPath,
        plan: Plan,
        main_url: &str,
        key: crate::keys::Place,
    ) -> Result<Host> {
        let data = std::path::absolute(data)?;
        let mut list = BTreeMap::new();
        if let Ok(rd) = std::fs::read_dir(data.join("teams")) {
            for e in rd.flatten() {
                let Ok(b) = std::fs::read(e.path().join(FILE)) else {
                    continue;
                };
                let id = e.file_name().to_string_lossy().into_owned();
                match serde_json::from_slice::<TeamFile>(&b) {
                    Ok(f) if f.id == id && valid_id(&id) => {
                        list.insert(id, Team::new(f));
                    }
                    Ok(_) => {
                        crate::report!("teams: {id} isn't the folder its {FILE} names; left alone")
                    }
                    Err(e) => crate::report!("teams: {id}: {FILE} can't be read: {e}"),
                }
            }
        }
        Ok(Arc::new(Teams {
            data,
            exe: std::env::current_exe().context("which program this is")?,
            plan,
            key,
            main_url: main_url.trim_end_matches('/').to_string(),
            list: Mutex::new(list),
            main_backup: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    fn all(&self) -> MutexGuard<'_, BTreeMap<String, Team>> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.data.join("teams").join(id)
    }

    /// Starts every team that isn't paused, and keeps them running.
    pub fn start(self: &Arc<Self>) {
        let ids: Vec<String> = self.all().keys().cloned().collect();
        for id in ids {
            self.watch(&id);
        }
    }

    /// Stops every team, and waits until they have.
    pub async fn stop(&self) {
        let ids: Vec<String> = {
            let l = self.all();
            for t in l.values() {
                t.want.send_modify(|w| w.gone = true);
            }
            l.keys().cloned().collect()
        };
        let _ = tokio::time::timeout(STOP_WITHIN + Duration::from_secs(2), async {
            for id in ids {
                let Some(mut seen) = self.all().get(&id).map(|t| t.seen.subscribe()) else {
                    continue;
                };
                while self
                    .all()
                    .get(&id)
                    .is_some_and(|t| t.now.state != "stopped")
                {
                    if seen.changed().await.is_err() {
                        break;
                    }
                }
            }
        })
        .await;
    }

    fn watch(self: &Arc<Self>, id: &str) {
        let Some(want) = self.all().get(id).map(|t| t.want.subscribe()) else {
            return;
        };
        tokio::spawn(keep(self.clone(), id.to_string(), want));
    }

    /// Changes what is known of a team, and wakes whoever waits for it.
    fn note(&self, id: &str, f: impl FnOnce(&mut Team)) {
        let mut l = self.all();
        if let Some(t) = l.get_mut(id) {
            f(t);
            let host = t
                .file
                .host()
                .filter(|_| self.plan.shares(t.file.address.as_deref()));
            if let Some(h) = host {
                // Known even while the team is away, so its name never
                // leads to the main team.
                let port = t
                    .now
                    .report
                    .as_ref()
                    .filter(|_| t.now.state == "running")
                    .and_then(|r| r.shared_port);
                crate::tls::share(&h, Some(port.unwrap_or(0)));
            }
            t.seen.send_modify(|n| *n += 1);
        }
    }

    fn command(&self, args: &[String]) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(&self.exe);
        c.args(args)
            .env_clear()
            .envs(ENV.iter().filter_map(|k| Some((k, std::env::var_os(k)?))))
            // The host starts it again when it asks for a restart.
            .env("BLASTFURNACE_SUPERVISOR", "host")
            .kill_on_drop(true);
        c
    }

    /// Runs one `blastfurnace-server` command on a folder and returns what
    /// it printed.
    async fn tool(&self, dir: &FsPath, args: &[&str]) -> Result<String> {
        let mut all = vec!["--data".to_string(), dir.display().to_string()];
        all.extend(args.iter().map(|a| a.to_string()));
        let out = self
            .command(&all)
            .stdin(Stdio::null())
            .output()
            .await
            .context("couldn't start blastfurnace-server")?;
        if !out.status.success() {
            bail!("{}", last_words(&String::from_utf8_lossy(&out.stderr)));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

/// The last line of what a program said, short.
fn last_words(t: &str) -> String {
    let l = t
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it gave no reason");
    crate::forge::clip(l.trim_start_matches("Error: "), 300)
        .trim_end_matches('.')
        .to_string()
}

impl Team {
    fn new(file: TeamFile) -> Team {
        let run = !file.paused;
        Team {
            now: Now {
                state: if run { "starting" } else { "paused" },
                ..Default::default()
            },
            want: watch::channel(Want {
                run,
                turn: 0,
                gone: false,
            })
            .0,
            seen: watch::channel(0).0,
            file,
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("tm_").is_some_and(|x| {
        x.len() == 24
            && x.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

/// Seconds before a team that keeps failing is tried again.
fn wait_after(failures: u32) -> u64 {
    (1u64 << failures.min(9)).min(300)
}

/// Keeps one team running for as long as it is wanted.
async fn keep(host: Host, id: String, mut want: watch::Receiver<Want>) {
    let mut failures = 0u32;
    loop {
        let w = *want.borrow_and_update();
        if w.gone {
            host.note(&id, |t| t.now.state = "stopped");
            return;
        }
        if !w.run {
            host.note(&id, |t| {
                t.now = Now {
                    state: "paused",
                    backing_up: t.now.backing_up,
                    leaving: t.now.leaving,
                    ..Default::default()
                }
            });
            if want.changed().await.is_err() {
                return;
            }
            failures = 0;
            continue;
        }
        host.note(&id, |t| {
            t.now.state = "starting";
            t.now.report = None;
        });
        let began = Instant::now();
        let why = match run_once(&host, &id, &mut want, w).await {
            // Stopped because something else is wanted now, or it asked
            // for a restart itself.
            Ok(()) => {
                failures = 0;
                continue;
            }
            Err(e) => format!("{e:#}"),
        };
        if began.elapsed() > Duration::from_secs(120) {
            failures = 0;
        }
        failures += 1;
        let secs = wait_after(failures);
        let name = host
            .all()
            .get(&id)
            .map(|t| t.file.name.clone())
            .unwrap_or_default();
        crate::admin::log(
            "error",
            format!("teams: {name}: {why} Trying again in {secs} s."),
        );
        host.note(&id, |t| {
            t.now.state = "failed";
            t.now.reason = Some(why);
            t.now.report = None;
        });
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
            r = want.changed() => {
                if r.is_err() {
                    return;
                }
                failures = 0;
            }
        }
    }
}

/// Runs a team's server once. Ok when it was asked to stop.
async fn run_once(
    host: &Host,
    id: &str,
    want: &mut watch::Receiver<Want>,
    was: Want,
) -> Result<()> {
    let dir = host.dir(id);
    let file = host
        .all()
        .get(id)
        .map(|t| t.file.clone())
        .context("no such team")?;
    let mut child = host
        .command(&host.plan.args(&dir, &file))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("The team's server couldn't be started: {e}."))?;
    let line = child.stdin.take();
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        bail!("couldn't start the team's server");
    };
    // What it says goes to the main server's console with the team's name,
    // and its last line is the reason if it fails.
    let name = file.name.clone();
    let said = tokio::spawn(async move {
        let mut last = String::new();
        let mut lines = BufReader::new(err).split(b'\n');
        while let Ok(Some(l)) = lines.next_segment().await {
            let l = String::from_utf8_lossy(&l).trim_end().to_string();
            // Its first-admin token is only in its folder.
            if l.contains(crate::setup::TOKEN_PREFIX) {
                continue;
            }
            eprintln!("[{name}] {l}");
            if !l.trim().is_empty() {
                last = l;
            }
        }
        last
    });
    let (h2, i2) = (host.clone(), id.to_string());
    tokio::spawn(async move {
        // Bounded: a line is a few hundred bytes.
        let mut lines = BufReader::new(out.take(u64::MAX)).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let Some(r) = l
                .strip_prefix(REPORT)
                .and_then(|r| serde_json::from_str::<Report>(r).ok())
            else {
                continue;
            };
            let dir = h2.dir(&i2);
            h2.note(&i2, |t| {
                // Its admins may have renamed it.
                if let Ok(n) = clean_name(&r.name) {
                    if n != t.file.name {
                        t.file.name = n;
                        let _ = t.file.save(&dir);
                    }
                }
                t.now.state = "running";
                t.now.reason = None;
                t.now.report = Some(r);
            });
        }
    });
    let status = loop {
        tokio::select! {
            s = child.wait() => break s?,
            r = want.changed() => {
                if r.is_ok() && *want.borrow() == was {
                    continue;
                }
                drop(line);
                if tokio::time::timeout(STOP_WITHIN, child.wait()).await.is_err() {
                    crate::report!("teams: {} didn't stop in time; ended", file.name);
                    let _ = child.kill().await;
                }
                return Ok(());
            }
        }
    };
    if status.code() == Some(crate::upkeep::RESTART_STATUS) {
        return Ok(());
    }
    let last = tokio::time::timeout(Duration::from_secs(2), said)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    bail!("The team's server stopped: {}.", last_words(&last))
}

// MARK: refusals with a code

/// A refusal a program can act on.
#[derive(Debug)]
struct Refused(StatusCode, &'static str, String);

impl From<Refused> for Response {
    fn from(r: Refused) -> Response {
        (r.0, Json(json!({"error": r.2, "code": r.1}))).into_response()
    }
}

fn taken(code: &'static str, msg: impl Into<String>) -> Refused {
    Refused(StatusCode::CONFLICT, code, msg.into())
}

fn invalid(e: impl std::fmt::Display) -> Refused {
    Refused(StatusCode::BAD_REQUEST, "invalid", e.to_string())
}

type Answer = Result<Response, Response>;

// MARK: making, changing, removing

impl Teams {
    /// Checks a new team against the others and gives it a port.
    fn plan_team(
        &self,
        name: &str,
        address: Option<&str>,
        listed: Option<bool>,
    ) -> Result<TeamFile, Refused> {
        let name = clean_name(name).map_err(invalid)?;
        let address = clean_address(address.unwrap_or("")).map_err(invalid)?;
        let l = self.all();
        if l.len() >= MAX_TEAMS {
            return Err(invalid(format!(
                "invalid: at most {MAX_TEAMS} teams beside the first"
            )));
        }
        if l.values()
            .any(|t| t.file.name.to_lowercase() == name.to_lowercase())
        {
            return Err(taken(
                "name_taken",
                "There is a team with that name here already.",
            ));
        }
        match &address {
            None => {
                if let Some(why) = self.plan.needs_address() {
                    return Err(Refused(
                        StatusCode::BAD_REQUEST,
                        "address_needed",
                        why.into(),
                    ));
                }
            }
            Some(a) => {
                let host = |u: &str| {
                    reqwest::Url::parse(u)
                        .ok()
                        .and_then(|u| Some((u.host_str()?.to_ascii_lowercase(), url_port(&u))))
                };
                let used = |u: &str| host(u) == host(a);
                if used(&self.main_url)
                    || l.values()
                        .any(|t| t.file.address.as_deref().is_some_and(used))
                {
                    return Err(taken(
                        "address_taken",
                        "Another team here has that address.",
                    ));
                }
            }
        }
        let ip = self.plan.https.map_or(self.plan.listen.ip(), |h| h.ip());
        let free = |p: u16| {
            !l.values().any(|t| t.file.port == p)
                && std::net::TcpListener::bind((ip, p)).is_ok()
                && std::net::TcpListener::bind((IpAddr::from([127, 0, 0, 1]), p)).is_ok()
        };
        let first = self.plan.listen.port().saturating_add(1).max(1024);
        let port = (first..first.saturating_add(500))
            .find(|p| free(*p))
            .ok_or_else(|| invalid("invalid: no free port near the main server's"))?;
        Ok(TeamFile {
            id: new_id("tm"),
            name,
            port,
            address,
            listed: listed.unwrap_or_else(|| self.lists_new()),
            created_at: now_ms(),
            ..Default::default()
        })
    }

    /// Strangers on the internet aren't told who is here unless someone
    /// says so.
    fn lists_new(&self) -> bool {
        crate::reach::scope(&self.main_url) != "internet"
    }

    /// Makes a team's folder and starts it.
    fn add(self: &Arc<Self>, f: TeamFile) -> Result<String> {
        let id = f.id.clone();
        let dir = self.dir(&id);
        std::fs::create_dir_all(&dir)?;
        private(&self.data.join("teams"))?;
        private(&dir)?;
        // Its key goes in the Keychain if the main one is there; otherwise
        // in its own folder. Never the same key.
        if matches!(self.key, crate::keys::Place::Keychain(_)) {
            crate::keys::remember(&dir, &self.key)?;
        }
        f.save(&dir)?;
        self.all().insert(id.clone(), Team::new(f));
        self.watch(&id);
        Ok(id)
    }

    /// Waits until a team has said it runs, or has failed.
    async fn settled(&self, id: &str, within: Duration) {
        let Some(mut seen) = self.all().get(id).map(|t| t.seen.subscribe()) else {
            return;
        };
        let _ = tokio::time::timeout(within, async {
            loop {
                let state = self.all().get(id).map_or("", |t| t.now.state);
                if !matches!(state, "starting" | "stopping") || seen.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;
    }

    /// Changes what is wanted of a team.
    fn ask(&self, id: &str, f: impl FnOnce(&mut Want)) {
        let mut l = self.all();
        if let Some(t) = l.get_mut(id) {
            t.now.state = "stopping";
            t.want.send_modify(f);
        }
    }

    /// A link that makes its holder the first admin of a team without one.
    async fn first_admin_link(&self, id: &str, fresh: bool) -> Result<Value> {
        let url = {
            let l = self.all();
            let t = l.get(id).context("not found: no such team")?;
            let r = t
                .now
                .report
                .as_ref()
                .context("invalid: the team isn't running")?;
            ensure!(
                r.needs_admin,
                "invalid: the team has an admin already; its admins invite people"
            );
            r.url.clone()
        };
        let dir = self.dir(id);
        let token = match std::fs::read_to_string(crate::setup::file(&dir)) {
            Ok(t) if !fresh && !t.trim().is_empty() => t.trim().to_string(),
            _ => {
                self.tool(&dir, &["setup-token", "--days", &LINK_DAYS.to_string()])
                    .await?
            }
        };
        let (link, app) = crate::onboarding::invites::links(&url, &token);
        Ok(json!({"setup_link": link, "app_link": app, "days": LINK_DAYS}))
    }

    /// Where backups go, and where their keys are.
    fn backup_places(&self, id: &str) -> (PathBuf, String, bool) {
        let set = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let to = set("BLASTFURNACE_BACKUP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data.join("team-backups"));
        match set("BLASTFURNACE_BACKUP_KEY_PLACE") {
            Some(k) => (to.join(id), k, false),
            None => {
                let k = self.data.join("team-backup-keys").join(format!("{id}.key"));
                (to.join(id), format!("file:{}", k.display()), true)
            }
        }
    }

    /// Whether the main team can be backed up from here: only to a folder
    /// that isn't inside its own, and with a key place of its own. A key
    /// made for it here would be in its data folder, which the backup
    /// refuses, or next to the backups, where whoever copies that folder
    /// would have both; so none is made.
    fn main_can_back_up(&self) -> bool {
        let set = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        set("BLASTFURNACE_BACKUP_KEY_PLACE").is_some()
            && set("BLASTFURNACE_BACKUP_DIR").is_some_and(|d| {
                FsPath::new(&d).is_absolute() && !FsPath::new(&d).starts_with(&self.data)
            })
    }

    /// Makes a backup of a team and checks that it can be restored.
    async fn back_up(&self, id: &str) -> LastBackup {
        let (to, key, own) = self.backup_places(id);
        let dir = if id == MAIN {
            self.data.clone()
        } else {
            self.dir(id)
        };
        let r: Result<String> = async {
            std::fs::create_dir_all(&to)?;
            private(&to)?;
            if own && !FsPath::new(key.trim_start_matches("file:")).exists() {
                let keys = self.data.join("team-backup-keys");
                std::fs::create_dir_all(&keys)?;
                private(&keys)?;
                self.tool(&dir, &["backup", "new-key", "--key", &key])
                    .await?;
            }
            let to = to.display().to_string();
            let mut a = vec!["backup", "make", "--to", &to, "--key", &key];
            if own {
                a.push("--same-disk");
            }
            let folder = self.tool(&dir, &a).await?;
            self.tool(&dir, &["backup", "verify", &folder, "--key", &key])
                .await
                .context("the backup was made but can't be restored")?;
            Ok(folder)
        }
        .await;
        match r {
            Ok(folder) => LastBackup {
                at: now_ms(),
                ok: true,
                checked: true,
                folder: Some(folder),
                error: None,
            },
            Err(e) => LastBackup {
                at: now_ms(),
                error: Some(crate::forge::clip(&format!("{e:#}"), 300)),
                ..Default::default()
            },
        }
    }

    fn keep_backup(&self, id: &str, b: LastBackup) {
        if id == MAIN {
            *self
                .main_backup
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = (false, Some(b));
            return;
        }
        let dir = self.dir(id);
        self.note(id, |t| {
            t.now.backing_up = false;
            t.file.backup = Some(b);
            if let Err(e) = t.file.save(&dir) {
                crate::report!("teams: couldn't note the backup of {}: {e:#}", t.file.name);
            }
        });
    }

    /// Marks a backup as running; false if one is already.
    fn begin_backup(&self, id: &str) -> Result<bool> {
        if id == MAIN {
            let mut m = self
                .main_backup
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            return Ok(!std::mem::replace(&mut m.0, true));
        }
        let mut l = self.all();
        let t = l.get_mut(id).context("not found: no such team")?;
        ensure!(!t.now.leaving, "invalid: the team is being removed");
        Ok(!std::mem::replace(&mut t.now.backing_up, true))
    }

    /// Stops a team, backs it up, and puts its folder aside. If the backup
    /// fails, the team stays as it was.
    async fn remove(&self, id: &str) -> Result<Value> {
        self.ask(id, |w| w.run = false);
        self.settled(id, STOP_WITHIN * 2).await;
        // One that never got as far as a database has nothing to keep.
        let b = if self.dir(id).join(crate::keys::DB).exists() {
            self.back_up(id).await
        } else {
            LastBackup {
                at: now_ms(),
                ok: true,
                ..Default::default()
            }
        };
        let paused = {
            let l = self.all();
            l.get(id).context("not found: no such team")?.file.paused
        };
        let moved: Result<PathBuf> = (|| {
            ensure!(
                b.ok,
                "the backup failed, so the team wasn't removed: {}",
                b.error.as_deref().unwrap_or("")
            );
            let aside = self.data.join("teams-removed");
            std::fs::create_dir_all(&aside)?;
            private(&aside)?;
            let to = aside.join(format!("{id}-{}", now_ms() / 1000));
            std::fs::rename(self.dir(id), &to)?;
            Ok(to)
        })();
        let to = match moved {
            Ok(t) => t,
            Err(e) => {
                self.note(id, |t| t.now.leaving = false);
                self.keep_backup(id, b);
                self.ask(id, |w| w.run = !paused);
                return Err(e);
            }
        };
        let gone = self.all().remove(id);
        if let Some(t) = gone {
            t.want.send_modify(|w| w.gone = true);
            if let Some(h) = t.file.host() {
                crate::tls::share(&h, None);
            }
        }
        Ok(json!({"ok": true, "backup": b.folder, "folder": to.display().to_string()}))
    }
}

fn private(p: &FsPath) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = p;
    Ok(())
}

// MARK: HTTP

/// The first team's id in the list.
const MAIN: &str = "main";

/// The teams, on a main server; elsewhere there is nothing here.
fn host(srv: &Shared) -> Result<Host, ApiError> {
    srv.hosting
        .get()
        .cloned()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "not found".into()))
}

/// The host and the admin asking.
async fn host_admin(srv: &Shared, h: &HeaderMap) -> Result<(Host, String), ApiError> {
    let t = host(srv)?;
    let who = crate::admin::admin(srv, h).await?;
    Ok((t, who))
}

async fn audit(
    srv: &Shared,
    who: &str,
    what: &'static str,
    detail: String,
) -> Result<(), ApiError> {
    let (s2, who) = (srv.clone(), who.to_string());
    blocking(move || s2.with_store(|s| db::audit(s, &who, what, &detail))).await
}

fn shown(host: &Teams, t: &Team, person: bool) -> Value {
    let r = t.now.report.clone().unwrap_or_default();
    let here = t.now.report.is_some();
    let mut can: Vec<&str> = match t.now.state {
        _ if t.now.leaving => vec![],
        "paused" => vec!["resume", "backup"],
        "stopping" => vec![],
        _ => vec!["pause", "restart", "backup"],
    };
    if t.now.backing_up {
        can.retain(|c| *c != "backup");
    }
    if here && r.needs_admin {
        can.push("setup-link");
    }
    if !can.is_empty() {
        can.push("listed");
        if person && !t.now.backing_up {
            can.push("remove");
        }
    }
    let url = if here {
        Some(r.url)
    } else {
        t.file.address.clone()
    };
    json!({
        "id": t.file.id, "main": false, "name": t.file.name, "url": url,
        "state": if t.now.leaving { "removing" } else { t.now.state },
        "reason": t.now.reason,
        "health": here.then_some(r.health),
        "people": here.then_some(r.people),
        "database_bytes": r.database_bytes, "data_bytes": r.data_bytes,
        "memory_bytes": r.memory_bytes,
        "listed": t.file.listed,
        "hidden": here && r.hidden,
        "needs_admin": here && r.needs_admin,
        "forward_to": host.plan.forward_to(&t.file),
        "created_at": t.file.created_at,
        "backup": backup_shown(t.now.backing_up, t.file.backup.as_ref()),
        "next_backup": null,
        "can": can,
    })
}

fn backup_shown(running: bool, b: Option<&LastBackup>) -> Value {
    json!({
        "running": running, "at": b.map(|b| b.at), "ok": b.map(|b| b.ok),
        "checked": b.is_some_and(|b| b.checked),
        "folder": b.and_then(|b| b.folder.clone()),
        "error": b.and_then(|b| b.error.clone()),
    })
}

fn listing(srv: &Shared, host: &Teams, person: bool) -> Result<Value> {
    let r = report(srv)?;
    let (running, last) = host
        .main_backup
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut teams = vec![json!({
        "id": MAIN, "main": true, "name": r.name, "url": r.url, "state": "running",
        "reason": null, "health": r.health, "people": r.people,
        "database_bytes": r.database_bytes, "data_bytes": r.data_bytes,
        "memory_bytes": r.memory_bytes, "listed": true, "hidden": r.hidden, "needs_admin": false,
        "forward_to": null, "created_at": null,
        "backup": backup_shown(running, last.as_ref()), "next_backup": null,
        "can": if host.main_can_back_up() && !running { json!(["backup"]) } else { json!([]) },
    })];
    let l = host.all();
    let mut rest: Vec<&Team> = l.values().collect();
    rest.sort_by_key(|t| t.file.name.to_lowercase());
    teams.extend(rest.iter().map(|t| shown(host, t, person)));
    let own_memory: Vec<u64> = rest
        .iter()
        .filter_map(|t| t.now.report.as_ref()?.memory_bytes)
        .collect();
    let help = host.plan.needs_address();
    let (backups, _, same_disk) = host.backup_places("");
    Ok(json!({
        "teams": teams,
        "address": {"needed": help.is_some(), "help": help,
            // Where a name given to a team is served.
            "shared_port": host.plan.https.map(|h| h.port())},
        "memory": {
            "teams": own_memory.len(),
            "teams_bytes": own_memory.iter().sum::<u64>(),
            "each_bytes": (!own_memory.is_empty())
                .then(|| own_memory.iter().sum::<u64>() / own_memory.len() as u64),
        },
        "backups": {"folder": backups.display().to_string().trim_end_matches('/'), "key_on_same_disk": same_disk},
        // Whether a new team is shown to people signing in unless said.
        "new_listed": host.lists_new(),
        "most": MAX_TEAMS,
    }))
}

async fn r_list(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let (t, _) = host_admin(&srv, &h).await?;
    let person = !crate::admin::bearer_is_key(&h);
    Ok(Json(blocking(move || listing(&srv, &t, person)).await?))
}

/// The teams here that want to be found, for someone choosing which to
/// sign in to. Only names and addresses.
async fn r_public(State(srv): State<Shared>) -> ApiResult {
    let t = host(&srv)?;
    let main = json!({"name": srv.config.name, "url": crate::reach::base(&srv, None)?});
    let l = t.all();
    let mut rest: Vec<(&str, &str)> = l
        .values()
        .filter(|t| t.file.listed && t.now.state == "running")
        .filter_map(|t| {
            let r = t.now.report.as_ref().filter(|r| !r.hidden)?;
            Some((t.file.name.as_str(), r.url.as_str()))
        })
        .collect();
    rest.sort_by_key(|(n, _)| n.to_lowercase());
    let mut teams = if srv.hidden() { vec![] } else { vec![main] };
    teams.extend(rest.iter().map(|(n, u)| json!({"name": n, "url": u})));
    Ok(Json(json!({ "teams": teams })))
}

#[derive(Deserialize)]
struct NewB {
    name: String,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    listed: Option<bool>,
}

fn words(e: impl IntoResponse) -> Response {
    e.into_response()
}

async fn r_new(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<NewB>) -> Answer {
    let (t, who) = host_admin(&srv, &h).await.map_err(words)?;
    let _one = t.turn.lock().await;
    let f = t.plan_team(&b.name, b.address.as_deref(), b.listed)?;
    if f.name.to_lowercase() == srv.config.name.to_lowercase() {
        return Err(taken("name_taken", "The first team here has that name.").into());
    }
    audit(&srv, &who, "team_made", format!("{} {}", f.id, f.name))
        .await
        .map_err(words)?;
    let id = t.add(f).map_err(|e| words(ApiError::from(e)))?;
    t.settled(&id, Duration::from_secs(30)).await;
    let mut out = match t.first_admin_link(&id, false).await {
        Ok(v) => v,
        // It is made all the same; the list says how it is, and gives the
        // link once it runs.
        Err(_) => json!({"setup_link": null, "app_link": null}),
    };
    out["team"] = t
        .all()
        .get(&id)
        .map(|x| shown(&t, x, !crate::admin::bearer_is_key(&h)))
        .unwrap_or(Value::Null);
    Ok(Json(out).into_response())
}

#[derive(Deserialize)]
struct ChangeB {
    listed: bool,
}

async fn r_change(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ChangeB>,
) -> ApiResult {
    let (t, who) = host_admin(&srv, &h).await?;
    {
        let mut l = t.all();
        let x = l.get_mut(&id).context("not found: no such team")?;
        x.file.listed = b.listed;
        x.file.save(&t.dir(&id))?;
    }
    audit(
        &srv,
        &who,
        "team_changed",
        format!("{id} listed {}", b.listed),
    )
    .await?;
    Ok(Json(json!({"ok": true})))
}

async fn r_do(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path((id, what)): Path<(String, String)>,
) -> ApiResult {
    let (t, who) = host_admin(&srv, &h).await?;
    let known = id == MAIN || t.all().contains_key(&id);
    if !known {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "not found: no such team".into(),
        ));
    }
    let busy = || -> Result<()> {
        let l = t.all();
        let leaving = l.get(&id).is_some_and(|x| x.now.leaving);
        ensure!(!leaving, "invalid: the team is being removed");
        Ok(())
    };
    match what.as_str() {
        "backup" => {
            if id == MAIN && !t.main_can_back_up() {
                return Err(anyhow::anyhow!("invalid: to back the first team up from here, start the server with BLASTFURNACE_BACKUP_DIR set to a folder outside its data folder and BLASTFURNACE_BACKUP_KEY_PLACE set to where its backup key is kept (keychain, or a file on another disk)").into());
            }
            if !t.begin_backup(&id)? {
                return Ok(Json(json!({"ok": true, "running": true})));
            }
            audit(&srv, &who, "team_backup", id.clone()).await?;
            tokio::spawn(async move {
                let b = t.back_up(&id).await;
                if let Some(e) = &b.error {
                    crate::admin::log("error", format!("teams: a backup failed: {e}"));
                }
                t.keep_backup(&id, b);
            });
            Ok(Json(json!({"ok": true, "running": true})))
        }
        _ if id == MAIN => Err(anyhow::anyhow!(
            "invalid: the first team is this server itself; restart it under Version and restart"
        )
        .into()),
        "pause" | "resume" => {
            busy()?;
            let run = what == "resume";
            audit(
                &srv,
                &who,
                if run { "team_resumed" } else { "team_paused" },
                id.clone(),
            )
            .await?;
            {
                let mut l = t.all();
                let x = l.get_mut(&id).context("not found: no such team")?;
                if x.file.paused != run {
                    return Ok(Json(json!({"ok": true})));
                }
                x.file.paused = !run;
                x.file.save(&t.dir(&id))?;
                x.now.state = if run { "starting" } else { "stopping" };
                x.want.send_modify(|w| w.run = run);
            }
            t.settled(&id, STOP_WITHIN).await;
            Ok(Json(json!({"ok": true})))
        }
        "restart" => {
            busy()?;
            audit(&srv, &who, "team_restarted", id.clone()).await?;
            {
                let l = t.all();
                let x = l.get(&id).context("not found: no such team")?;
                if x.file.paused {
                    return Err(anyhow::anyhow!("invalid: the team is paused; resume it").into());
                }
                x.want.send_modify(|w| w.turn += 1);
            }
            Ok(Json(json!({"ok": true})))
        }
        "setup-link" => {
            busy()?;
            let v = t.first_admin_link(&id, true).await?;
            audit(&srv, &who, "team_setup_link", id).await?;
            Ok(Json(v))
        }
        _ => Err(ApiError(StatusCode::NOT_FOUND, "not found".into())),
    }
}

#[derive(Deserialize)]
struct RemoveB {
    /// The team's name, typed by the person.
    confirm: String,
}

/// Removes a team: an admin in person, with a fresh password
/// (`sessions::SENSITIVE`), typing its name.
async fn r_remove(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<RemoveB>,
) -> Answer {
    let (t, _) = host_admin(&srv, &h).await.map_err(words)?;
    let who = crate::upkeep::admin_person(&srv, &h).await.map_err(words)?;
    let _one = t.turn.lock().await;
    let fail = |e: anyhow::Error| words(ApiError::from(e));
    let name = {
        let mut l = t.all();
        let x = l
            .get_mut(&id)
            .ok_or_else(|| fail(anyhow::anyhow!("not found: no such team")))?;
        if b.confirm.trim() != x.file.name {
            return Err(Refused(
                StatusCode::CONFLICT,
                "confirm_needed",
                format!("Type the team's name, {}, to remove it.", x.file.name),
            )
            .into());
        }
        if x.now.backing_up {
            return Err(taken(
                "busy",
                "A backup of the team is running; wait for it to finish.",
            )
            .into());
        }
        x.now.leaving = true;
        x.file.name.clone()
    };
    audit(&srv, &who, "team_removing", format!("{id} {name}"))
        .await
        .map_err(words)?;
    // It goes on if the person's app gives up waiting.
    let (t2, i2) = (t.clone(), id.clone());
    let r = tokio::spawn(async move { t2.remove(&i2).await })
        .await
        .map_err(|_| fail(anyhow::anyhow!("removing the team stopped halfway")))?;
    let v = r.map_err(|e| {
        Response::from(Refused(
            StatusCode::CONFLICT,
            "backup_failed",
            format!("{e:#}"),
        ))
    })?;
    audit(&srv, &who, "team_removed", format!("{id} {name}"))
        .await
        .map_err(words)?;
    Ok(Json(v).into_response())
}

impl From<Refused> for ApiError {
    fn from(r: Refused) -> ApiError {
        ApiError(r.0, r.2)
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/public/teams", get(r_public))
        .route("/v1/admin/teams", get(r_list).post(r_new))
        .route("/v1/admin/teams/{id}", put(r_change))
        .route("/v1/admin/teams/{id}/remove", post(r_remove))
        .route("/v1/admin/teams/{id}/{what}", post(r_do))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a Mac, "now" is what the process holds now, not its peak: it
    /// goes down again after a large block is given back.
    #[cfg(target_os = "macos")]
    #[test]
    fn memory_now_is_not_the_peak_on_a_mac() {
        const LEN: usize = 256 << 20;
        let before = memory_now().unwrap();
        // SAFETY: an anonymous private mapping, written within its length
        // and unmapped once.
        unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            std::ptr::write_bytes(p.cast::<u8>(), 1, LEN);
            let during = memory_now().unwrap();
            assert!(during > before + (LEN as u64 / 2), "{before} {during}");
            libc::munmap(p, LEN);
            let after = memory_now().unwrap();
            assert!(after + (LEN as u64 / 2) < during, "{during} {after}");
        }
    }

    fn plan() -> Plan {
        Plan {
            listen: "127.0.0.1:8640".parse().unwrap(),
            insecure_http: false,
            cert: None,
            https: None,
            acme: None,
            tailscale: "auto".into(),
            pq_only: false,
            bonjour: true,
            public_url: None,
        }
    }

    fn team(address: Option<&str>) -> TeamFile {
        TeamFile {
            id: new_id("tm"),
            name: "Kitchen".into(),
            port: 8641,
            address: address.map(str::to_string),
            listed: true,
            ..Default::default()
        }
    }

    fn flag(a: &[String], k: &str) -> Option<String> {
        a.iter().position(|x| x == k).map(|i| a[i + 1].clone())
    }

    #[test]
    fn a_team_gets_an_address_that_works() {
        let dir = FsPath::new("/data/teams/x");
        // As it comes: a port of its own, also on the tailnet.
        let p = plan();
        let a = p.args(dir, &team(None));
        assert_eq!(flag(&a, "--listen").unwrap(), "127.0.0.1:8641");
        assert_eq!(flag(&a, "--tailscale-port").unwrap(), "8641");
        assert_eq!(flag(&a, "--public-url"), None);
        assert!(p.needs_address().is_none());

        // Its own certificate on every address.
        let p = Plan {
            listen: "0.0.0.0:8640".parse().unwrap(),
            cert: Some(("/c.pem".into(), "/k.pem".into())),
            public_url: Some("https://bf.example.com:8640".into()),
            ..plan()
        };
        let a = p.args(dir, &team(None));
        assert!(p.needs_address().is_none());
        assert_eq!(
            flag(&a, "--public-url").unwrap(),
            "https://bf.example.com:8641"
        );
        assert_eq!(flag(&a, "--tls-key").unwrap(), "/k.pem");
        assert_eq!(flag(&a, "--tailscale").unwrap(), "off");

        // Behind a proxy a name is needed, and the proxy passes it on.
        let p = Plan {
            public_url: Some("https://bf.example.com".into()),
            ..plan()
        };
        assert!(p.needs_address().is_some());
        let t = team(Some("https://kitchen.example.com"));
        assert_eq!(p.forward_to(&t).unwrap(), "http://127.0.0.1:8641");
        assert!(!p.shares(t.address.as_deref()));

        // With the server's own web certificates, names share port 443.
        let p = Plan {
            https: Some("0.0.0.0:443".parse().unwrap()),
            acme: Some(Acme::default()),
            public_url: Some("https://bf.example.com".into()),
            ..plan()
        };
        assert!(p.needs_address().is_some());
        let a = p.args(dir, &t);
        assert_eq!(flag(&a, "--acme-domain").unwrap(), "kitchen.example.com");
        assert_eq!(flag(&a, "--https-listen").unwrap(), "127.0.0.1:0");
        assert_eq!(p.forward_to(&t), None);
        // On another port something else serves it.
        let t = team(Some("https://kitchen.example.com:8443"));
        assert_eq!(p.forward_to(&t).unwrap(), "http://127.0.0.1:8641");
        assert_eq!(flag(&p.args(dir, &t), "--https-listen"), None);
    }

    #[test]
    fn names_and_addresses_are_checked() {
        assert_eq!(clean_name("  The \n Kitchen ").unwrap(), "The Kitchen");
        for bad in ["", " ", "--data", &"x".repeat(61)] {
            assert!(clean_name(bad).is_err(), "{bad}");
        }
        let ok = |a: &str| clean_address(a).unwrap();
        assert_eq!(ok(""), None);
        assert_eq!(
            ok("Team.Example.com/").as_deref(),
            Some("https://team.example.com")
        );
        for bad in [
            "http://team.example.com",
            "https://team.example.com/kitchen",
            "https://a@team.example.com",
            "https://10.0.0.1",
            "team",
            "team.example.com?x=1",
        ] {
            assert!(clean_address(bad).is_err(), "{bad}");
        }
        assert!(valid_id(&new_id("tm")));
        for bad in ["", "tm_", "tm_../../etc", "main"] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn failures_wait_longer_and_say_why() {
        let w: Vec<u64> = (1..12).map(wait_after).collect();
        assert_eq!(w[..4], [2, 4, 8, 16]);
        assert_eq!(w[10], 300);
        assert_eq!(
            last_words(
                "starting\nError: it broke\n\nCaused by:\n    Address in use (os error 98)\n"
            ),
            "Address in use (os error 98)"
        );
    }
}
