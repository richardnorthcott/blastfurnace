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

use crate::{admin::set_status, Shared};
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde_json::json;

pub const SERVICE: &str = "_blastfurnace._tcp.local.";

/// Starts announcing, until [`Announced::stop`].
pub fn announce(name: &str, url: &str, company: &str, port: u16) -> Result<Announced> {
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
    let name = info.get_fullname().to_string();
    mdns.register(info)?;
    Ok(Announced { mdns, name })
}

/// A running announcement.
pub struct Announced {
    mdns: ServiceDaemon,
    name: String,
}

impl Announced {
    /// Says goodbye, so apps nearby drop the server at once.
    pub fn stop(self) {
        if let Ok(done) = self.mdns.unregister(&self.name) {
            let _ = done.recv_timeout(std::time::Duration::from_secs(2));
        }
        let _ = self.mdns.shutdown();
    }
}

/// Announces the server for as long as it runs and isn't hidden
/// (`unlisted`).
pub fn spawn(srv: Shared, url: String, company: String, port: u16) {
    tokio::spawn(async move {
        let mut rx = srv.watch_hidden();
        let mut on: Option<Announced> = None;
        loop {
            if *rx.borrow_and_update() {
                if let Some(a) = on.take() {
                    let _ = tokio::task::spawn_blocking(move || a.stop()).await;
                }
                set_status("bonjour", json!({"on": false, "detail": "hidden"}));
            } else if on.is_none() {
                match announce(&srv.config.name, &url, &company, port) {
                    Ok(a) => {
                        on = Some(a);
                        set_status("bonjour", json!({"on": true, "detail": SERVICE}));
                        crate::report!("Announced on the local network as {SERVICE}");
                    }
                    Err(e) => {
                        set_status("bonjour", json!({"on": false, "detail": format!("{e}")}));
                        crate::report!("Not announced on the local network: {e}");
                    }
                }
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    });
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
