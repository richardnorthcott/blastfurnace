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
            a.iter()
                .filter_map(|i| i.as_str()?.parse::<IpAddr>().ok())
                .find(IpAddr::is_ipv4)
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

/// Fetches the certificate again every day and swaps it in.
pub fn spawn_renewal(cli: Api, dns: String, dir: PathBuf, live: Arc<crate::tls::Reloading>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            let (c, d, dir2) = (cli.clone(), dns.clone(), dir.clone());
            match tokio::task::spawn_blocking(move || fetch_cert(&c, &d, &dir2)).await {
                Ok(Ok((cert, key))) => {
                    if let Err(e) = live.reload(&cert, &key) {
                        crate::report!("Tailscale certificate: {e:#}");
                    }
                }
                Ok(Err(e)) => crate::report!("Tailscale certificate: {e:#}"),
                Err(_) => {}
            }
        }
    });
}
