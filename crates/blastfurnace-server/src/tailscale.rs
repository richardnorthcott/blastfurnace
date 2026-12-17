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

/// The Tailscale command line, if installed.
pub fn cli() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("tailscale"))
                .collect()
        })
        .unwrap_or_default();
    places.push("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());
    places.push("/opt/homebrew/bin/tailscale".into());
    places.push("/usr/local/bin/tailscale".into());
    places.push("/usr/bin/tailscale".into());
    places.into_iter().find(|p| p.is_file())
}

/// Reads `tailscale status --json`.
pub fn status(cli: &Path) -> Result<Node> {
    let out = Command::new(cli)
        .args(["status", "--json"])
        .output()
        .context("running tailscale")?;
    ensure!(out.status.success(), "tailscale status failed");
    let v: Value = serde_json::from_slice(&out.stdout)?;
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
pub fn fetch_cert(cli: &Path, dns: &str, dir: &Path) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let (cert, key) = (dir.join("tailscale.crt"), dir.join("tailscale.key"));
    let out = Command::new(cli)
        .arg("cert")
        .arg("--cert-file")
        .arg(&cert)
        .arg("--key-file")
        .arg(&key)
        .arg(dns)
        .output()
        .context("running tailscale cert")?;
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

/// Fetches the certificate again every day and swaps it in.
pub fn spawn_renewal(cli: PathBuf, dns: String, dir: PathBuf, live: Arc<crate::tls::Reloading>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            let (c, d, dir2) = (cli.clone(), dns.clone(), dir.clone());
            match tokio::task::spawn_blocking(move || fetch_cert(&c, &d, &dir2)).await {
                Ok(Ok((cert, key))) => {
                    if let Err(e) = live.reload(&cert, &key) {
                        eprintln!("Tailscale certificate: {e:#}");
                    }
                }
                Ok(Err(e)) => eprintln!("Tailscale certificate: {e:#}"),
                Err(_) => {}
            }
        }
    });
}
