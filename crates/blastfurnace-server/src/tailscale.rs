// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Serving on a Tailscale network.
//!
//! When the machine is on a tailnet with HTTPS certificates turned on, the
//! server also listens on its Tailscale address with a real certificate
//! for its `*.ts.net` name (from `tailscale cert`, Let's Encrypt), so every
//! device on the tailnet reaches it at `https://NAME.TAILNET.ts.net:PORT`
//! with no proxy and no self-signed certificate. The certificate is fetched
//! again every day and swapped in without a restart; Tailscale renews it
//! when it nears expiry.
//!
//! [`keep`] looks after it while the server runs: Tailscale may start after
//! the server (a machine that just booted), get another address or name, or
//! be installed later, and none of these needs a restart.

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// This machine on its tailnet.
#[derive(Debug, Clone)]
pub struct Node {
    /// `m2mini.tail2e3a19.ts.net`, without the trailing dot.
    pub dns: String,
    pub ip: IpAddr,
    /// HTTPS certificates are turned on for the tailnet.
    pub certs: bool,
}

/// How to talk to Tailscale on this machine.
#[derive(Debug, Clone)]
pub enum Api {
    /// The Mac app's local API: a loopback port and a token that only
    /// administrators of the Mac can read (`/Library/Tailscale`). Works for
    /// background services, where the app's command line doesn't.
    Local { port: u16, token: String },
    /// The `tailscale` command line (Linux, or anything else).
    Cli(PathBuf),
}

/// Tailscale on this machine, if installed.
pub fn find() -> Option<Api> {
    local_api().or_else(|| cli().map(Api::Cli))
}

fn local_api() -> Option<Api> {
    let dir = Path::new("/Library/Tailscale");
    let port: u16 = std::fs::read_link(dir.join("ipnport"))
        .ok()?
        .to_str()?
        .parse()
        .ok()?;
    let token = std::fs::read_to_string(dir.join(format!("sameuserproof-{port}")))
        .ok()?
        .trim()
        .to_string();
    (!token.is_empty()).then_some(Api::Local { port, token })
}

/// A GET to the local API.
fn get(port: u16, token: &str, path: &str, secs: u64) -> Result<Vec<u8>> {
    use base64::Engine as _;
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let t = std::time::Duration::from_secs(secs);
    let mut s = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3))
        .context("Tailscale isn't running")?;
    s.set_read_timeout(Some(t))?;
    s.set_write_timeout(Some(t))?;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!(":{token}"));
    write!(
        s,
        "GET {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nAuthorization: Basic {auth}\r\nSec-Tailscale: localapi\r\nConnection: close\r\n\r\n"
    )?;
    let mut buf = vec![];
    s.read_to_end(&mut buf)?;
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("bad answer from Tailscale")?;
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let body = buf[split + 4..].to_vec();
    let code = head.split_whitespace().nth(1).unwrap_or("");
    ensure!(
        code == "200",
        "Tailscale answered {code}: {}",
        String::from_utf8_lossy(&body).trim()
    );
    Ok(body)
}

/// The Tailscale command line, if installed.
pub fn cli() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("tailscale"))
                .collect()
        })
        .unwrap_or_default();
    // The app's binary acts as the command line only when called by its
    // lower-case name; as `Tailscale`, without a terminal, it starts the app.
    places.push("/Applications/Tailscale.app/Contents/MacOS/tailscale".into());
    places.push("/opt/homebrew/bin/tailscale".into());
    places.push("/usr/local/bin/tailscale".into());
    places.push("/usr/bin/tailscale".into());
    places.into_iter().find(|p| p.is_file())
}

/// Runs a Tailscale command, giving up after `secs`.
pub fn run(cmd: &mut Command, secs: u64) -> Result<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running tailscale")?;
    // Read while it runs, so a large answer can't fill the pipe and stall it.
    let read = |r: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut v);
            }
            v
        })
    };
    let out = read(child.stdout.take().map(|r| Box::new(r) as _));
    let err = read(child.stderr.take().map(|r| Box::new(r) as _));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            bail!("tailscale didn't answer in {secs} s");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    Ok(std::process::Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Reads `tailscale status --json`.
pub fn status(api: &Api) -> Result<Node> {
    let json = match api {
        Api::Local { port, token } => get(*port, token, "/localapi/v0/status", 10)?,
        Api::Cli(cli) => {
            let out = run(Command::new(cli).args(["status", "--json"]), 10)?;
            ensure!(out.status.success(), "tailscale status failed");
            out.stdout
        }
    };
    let v: Value = serde_json::from_slice(&json).context("reading Tailscale's status")?;
    ensure!(v["BackendState"] == "Running", "Tailscale isn't connected");
    let dns = v["Self"]["DNSName"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_string();
    ensure!(
        !dns.is_empty(),
        "this machine has no Tailscale name (turn on MagicDNS)"
    );
    let ip = v["Self"]["TailscaleIPs"]
        .as_array()
        .and_then(|a| {
            // A tailnet can have IPv4 addresses switched off.
            let all = || a.iter().filter_map(|i| i.as_str()?.parse::<IpAddr>().ok());
            all().find(IpAddr::is_ipv4).or_else(|| all().next())
        })
        .context("this machine has no Tailscale address")?;
    let certs = v["CertDomains"]
        .as_array()
        .is_some_and(|a| a.iter().any(|d| d.as_str() == Some(dns.as_str())));
    Ok(Node { dns, ip, certs })
}

/// Fetches (or refreshes) the certificate into `dir`.
pub fn fetch_cert(api: &Api, dns: &str, dir: &Path) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let (cert, key) = (dir.join("tailscale.crt"), dir.join("tailscale.key"));
    let cli = match api {
        Api::Local { port, token } => {
            ensure!(
                dns.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
                "odd Tailscale name"
            );
            // Key first, then the chain, in one PEM answer.
            let pair = get(
                *port,
                token,
                &format!("/localapi/v0/cert/{dns}?type=pair"),
                90,
            )?;
            let pem = String::from_utf8(pair).context("bad certificate from Tailscale")?;
            let at = pem
                .find("-----BEGIN CERTIFICATE-----")
                .context("no certificate from Tailscale")?;
            write_private(&key, &pem.as_bytes()[..at])?;
            std::fs::write(&cert, &pem[at..])?;
            return Ok((cert, key));
        }
        Api::Cli(cli) => cli,
    };
    let out = run(
        Command::new(cli)
            .arg("cert")
            .arg("--cert-file")
            .arg(&cert)
            .arg("--key-file")
            .arg(&key)
            .arg(dns),
        90,
    )?;
    if !out.status.success() {
        bail!(
            "tailscale cert failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok((cert, key))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    std::io::Write::write_all(&mut o.open(&tmp)?, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Why the server isn't on a tailnet: a state of [`crate::reach::Tailnet`]
/// and the reason in words.
#[derive(Debug)]
pub struct Why {
    pub state: &'static str,
    pub detail: String,
}

impl Why {
    fn new(state: &'static str, detail: impl std::fmt::Display) -> Self {
        Why {
            state,
            detail: detail.to_string(),
        }
    }
}

/// Everything a listener on the tailnet needs.
pub struct Ready {
    pub node: Node,
    api: Api,
    tls: Arc<rustls::ServerConfig>,
    live: Arc<crate::tls::Reloading>,
}

/// What [`ready`] and [`keep`] need to know of the server's options.
#[derive(Debug, Clone)]
pub struct Options {
    /// The port on the tailnet address.
    pub port: u16,
    /// Where the certificate is kept.
    pub dir: PathBuf,
    pub pq_only: bool,
}

fn node() -> std::result::Result<(Api, Node), Why> {
    let api = find().ok_or_else(|| Why::new("not_installed", "Tailscale isn't installed"))?;
    let node = status(&api).map_err(|e| {
        let text = format!("{e:#}");
        let state = if text.contains("no Tailscale name") {
            "no_name"
        } else {
            "not_connected"
        };
        Why::new(state, text)
    })?;
    if !node.certs {
        return Err(Why::new(
            "no_certificates",
            "HTTPS certificates are off for this tailnet (turn them on in Tailscale's admin console, DNS page)",
        ));
    }
    Ok((api, node))
}

/// Looks at Tailscale and fetches the certificate.
pub fn ready(o: &Options) -> std::result::Result<Ready, Why> {
    let (api, node) = node()?;
    let get = || -> Result<_> {
        let (cert, key) = fetch_cert(&api, &node.dns, &o.dir)?;
        crate::tls::config_reloading(&cert, &key, o.pq_only)
    };
    let (tls, live) = get().map_err(|e| Why::new("failed", format!("{e:#}")))?;
    Ok(Ready {
        node,
        api,
        tls,
        live,
    })
}

/// The server's address on the tailnet.
pub fn url(dns: &str, port: u16) -> String {
    if port == 443 {
        format!("https://{dns}")
    } else {
        format!("https://{dns}:{port}")
    }
}

const NAME: &str = "tailscale_name";

/// The name this server last had on a tailnet, for a public address while
/// Tailscale is still starting; `None` where Tailscale is gone.
pub fn last_name(s: &blastfurnace_engine::Store) -> Option<String> {
    find()?;
    s.meta_get(NAME).ok().flatten().filter(|n| !n.is_empty())
}

/// The listener now on the tailnet.
struct Serving {
    dns: String,
    ip: IpAddr,
    api: Api,
    live: Arc<crate::tls::Reloading>,
    cert_at: std::time::Instant,
    stop: tokio::sync::oneshot::Sender<()>,
    ended: tokio::task::JoinHandle<()>,
}

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// How long to wait before the next look. Certificates come from Let's
/// Encrypt, which limits how often one may be asked for, so a failure there
/// is tried again after 1, 2, 4 … minutes, at most every hour.
fn pause(state: &str, failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs(match state {
        "on" => 60,
        "failed" => (60u64 << failures.saturating_sub(1).min(6)).min(3600),
        "not_installed" => 300,
        _ => 15,
    })
}

fn say(
    srv: &crate::Shared,
    on: bool,
    wanted: bool,
    state: &str,
    url: Option<String>,
    detail: &str,
) {
    crate::admin::set_status(
        "tailscale",
        serde_json::json!({"on": on, "wanted": wanted && !on, "detail": detail}),
    );
    srv.set_tailnet(crate::reach::Tailnet {
        url,
        state: state.into(),
        detail: detail.into(),
    });
}

/// Serves on the tailnet for as long as the server runs, whatever Tailscale
/// does meanwhile. `first` is what the server found as it started; `wanted`
/// (`--tailscale on`) makes being away a fault rather than a state.
pub fn spawn(srv: crate::Shared, o: Options, first: std::result::Result<Ready, Why>, wanted: bool) {
    let mut had = first.is_ok();
    let mut found = first;
    tokio::spawn(async move {
        let mut serving: Option<Serving> = None;
        let mut failures = 0u32;
        let mut told = String::new();
        loop {
            let mut state = "on";
            match found {
                Ok(r) => {
                    failures = 0;
                    if let Some(old) = serving.take() {
                        // Another address or name: let go of the old one first.
                        let _ = old.stop.send(());
                        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), old.ended)
                            .await;
                    }
                    let at = std::net::SocketAddr::new(r.node.ip, o.port);
                    let u = url(&r.node.dns, o.port);
                    match tokio::net::TcpListener::bind(at).await {
                        Ok(l) => {
                            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
                            let (app, tls) = (crate::router(srv.clone()), r.tls.clone());
                            let ended = tokio::spawn(async move {
                                let stop: crate::Stop = Box::pin(async move {
                                    tokio::select! {
                                        _ = stopped => {}
                                        _ = tokio::signal::ctrl_c() => {}
                                    }
                                });
                                if let Err(e) = crate::serve_one(app, l, Some(tls), stop).await {
                                    crate::report!("Tailscale: the listener stopped: {e:#}");
                                }
                            });
                            crate::report!("Also on your tailnet at {u}");
                            let dns = r.node.dns.clone();
                            let _ = srv.with_store(|s| s.meta_set(NAME, &dns));
                            say(&srv, true, wanted, "on", Some(u.clone()), &u);
                            crate::admin::add_listener(&u, &o.dir.join("tailscale.crt"));
                            told = "on".into();
                            serving = Some(Serving {
                                dns: r.node.dns,
                                ip: r.node.ip,
                                api: r.api,
                                live: r.live,
                                cert_at: std::time::Instant::now(),
                                stop,
                                ended,
                            });
                        }
                        Err(e) => {
                            // Another program has the port, or the address
                            // is still coming up.
                            state = "failed";
                            failures += 1;
                            let d = format!("{at}: {e}");
                            say(&srv, false, true, state, None, &d);
                            if told != d {
                                crate::report!("Not serving on Tailscale ({d})");
                                told = d;
                            }
                        }
                    }
                }
                Err(w) => {
                    state = w.state;
                    if state == "failed" {
                        failures += 1;
                    }
                    say(&srv, false, wanted || had, state, None, &w.detail);
                    if told != w.detail {
                        crate::report!("Not serving on Tailscale: {}", w.detail);
                        told = w.detail;
                    }
                }
            }
            had |= serving.is_some();
            // Wait, then look again until something is different.
            found = loop {
                tokio::time::sleep(pause(state, failures)).await;
                let Some(sv) = &mut serving else {
                    let o2 = o.clone();
                    match tokio::task::spawn_blocking(move || ready(&o2)).await {
                        Ok(x) => break x,
                        Err(_) => continue,
                    }
                };
                let now = tokio::task::spawn_blocking(node).await;
                match now {
                    Ok(Ok((_, n)))
                        if n.dns == sv.dns && n.ip == sv.ip && !sv.ended.is_finished() =>
                    {
                        if state != "on" {
                            state = "on";
                            let u = url(&sv.dns, o.port);
                            say(&srv, true, wanted, "on", Some(u.clone()), &u);
                            crate::report!("Back on your tailnet at {u}");
                            told = "on".into();
                        }
                        if sv.cert_at.elapsed() > DAY {
                            sv.cert_at = std::time::Instant::now();
                            let (api, dns, dir) = (sv.api.clone(), sv.dns.clone(), o.dir.clone());
                            let got =
                                tokio::task::spawn_blocking(move || fetch_cert(&api, &dns, &dir))
                                    .await;
                            let r = match got {
                                Ok(Ok((cert, key))) => sv.live.reload(&cert, &key),
                                Ok(Err(e)) => Err(e),
                                Err(_) => Ok(()),
                            };
                            if let Err(e) = r {
                                crate::report!("Tailscale certificate: {e:#}");
                            }
                        }
                    }
                    Ok(Ok(_)) => {
                        let o2 = o.clone();
                        match tokio::task::spawn_blocking(move || ready(&o2)).await {
                            Ok(Ok(x)) => break Ok(x),
                            Ok(Err(w)) => {
                                // The old address is gone either way.
                                if let Some(old) = serving.take() {
                                    let _ = old.stop.send(());
                                }
                                break Err(w);
                            }
                            Err(_) => {}
                        }
                    }
                    // Tailscale is off for now: the listener stays, and
                    // answers again when the address is back.
                    Ok(Err(w)) if w.state != "no_certificates" => {
                        if state == "on" || told != w.detail {
                            say(&srv, false, true, w.state, None, &w.detail);
                            crate::report!("Off your tailnet: {}", w.detail);
                            told = w.detail;
                        }
                        state = "not_connected";
                    }
                    _ => {}
                }
            };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_are_asked_for_ever_more_rarely() {
        let s = |f| pause("failed", f).as_secs();
        assert_eq!([s(1), s(2), s(3), s(7), s(40)], [60, 120, 240, 3600, 3600]);
        assert_eq!(pause("not_connected", 9).as_secs(), 15);
    }

    #[test]
    fn the_default_port_is_left_out() {
        assert_eq!(url("a.b.ts.net", 443), "https://a.b.ts.net");
        assert_eq!(url("a.b.ts.net", 8640), "https://a.b.ts.net:8640");
    }
}
