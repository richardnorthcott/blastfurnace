// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Announcing the server on the local network: Bonjour on macOS, the same
//! multicast DNS service discovery (mDNS/DNS-SD) that Avahi speaks on Linux
//! and Windows 10 and later speak natively.
//!
//! Service type `_blastfurnace._tcp`, on the port people reach the server
//! at, with TXT keys:
//!
//! - `v=1`
//! - `url=` the server's public address (use this, not the address the
//!   announcement came from: it may be an HTTPS name such as a `ts.net` one)
//! - `id=` the company id (`c_…`); check it against `GET /v1/company`
//! - `name=` the server's name
//!
//! Anyone on the network can announce anything, so an app shows these as
//! suggestions and the server's signed company record is what counts.

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceInfo};

pub const SERVICE: &str = "_blastfurnace._tcp.local.";

/// Starts announcing; keep the returned daemon alive for as long as the
/// announcement should stay up.
pub fn announce(name: &str, url: &str, company: &str, port: u16) -> Result<ServiceDaemon> {
    let mdns = ServiceDaemon::new()?;
    let host = hostname();
    // Instance names are shown to people; keep them short and unique per host.
    let instance: String = format!("{name} on {host}").chars().take(63).collect();
    let props = [("v", "1"), ("url", url), ("id", company), ("name", name)];
    let info = ServiceInfo::new(
        SERVICE,
        &instance,
        &format!("{host}.local."),
        "",
        port,
        &props[..],
    )?
    .enable_addr_auto();
    mdns.register(info)?;
    Ok(mdns)
}

fn hostname() -> String {
    let h = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "blastfurnace".into());
    h.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}
