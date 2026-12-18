// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Requests the server sends to addresses that people or apps gave it:
//! app webhooks, community and Counter `notify_url`s, workflow `call_url`
//! steps. Anyone can make a space, a community or an app, so these
//! addresses must never reach the server's own network.
//!
//! An address is checked twice. When it is saved, [`check_url`] refuses
//! what can never be on the internet (other schemes, user names, names
//! like `localhost` or `*.internal`, private and loopback addresses
//! written as numbers, including IPv4 inside IPv6). When a request goes,
//! [`post`] looks the name up once, refuses it if any address it has is
//! not public ([`crate::unfurl::public_ip`]), connects to that checked
//! address only (so a name can't change its answer in between), follows
//! no redirects, uses no proxy and gives up after a time.
//!
//! Debug builds (tests, local development) also reach loopback addresses,
//! and plain `http://` to them.

use anyhow::{bail, ensure, Context, Result};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Whether the server may send to this address.
pub fn allowed_ip(ip: IpAddr, dev: bool) -> bool {
    let loopback = match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    };
    crate::unfurl::public_ip(ip) || (dev && loopback)
}

/// A name that is never on the internet.
fn private_name(host: &str) -> bool {
    host == "localhost"
        || !host.contains('.')
        || [".local", ".localhost", ".internal", ".home.arpa", ".lan"]
            .iter()
            .any(|t| host.ends_with(t))
}

/// Checks an address before it is kept: https on the internet (in debug
/// builds, also http and https to this machine). Answers it parsed.
pub fn check_url(u: &str, dev: bool) -> Result<reqwest::Url> {
    let bad = || anyhow::anyhow!("invalid: {u:?} must be an https:// address on the internet");
    let url = reqwest::Url::parse(u.trim()).map_err(|_| bad())?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "invalid: {u:?} must not carry a user name or password"
    );
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    ensure!(!host.is_empty(), bad());
    let local = match host.parse::<IpAddr>() {
        Ok(ip) => {
            if !allowed_ip(ip, dev) {
                bail!(bad());
            }
            !crate::unfurl::public_ip(ip)
        }
        Err(_) if dev && host == "localhost" => true,
        Err(_) if private_name(&host) => bail!(bad()),
        Err(_) => false,
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if dev && local => Ok(url),
        _ => Err(bad()),
    }
}

/// The checked address to connect to for `url`, or why not.
pub async fn resolve(url: &reqwest::Url, dev: bool) -> Result<Option<SocketAddr>> {
    let url = check_url(url.as_str(), dev)?;
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    if host.parse::<IpAddr>().is_ok() {
        // Checked above; nothing to look up or pin.
        return Ok(None);
    }
    let found: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .context("unreachable: the name didn't resolve in time")?
    .context("unreachable: the name didn't resolve")?
    .collect();
    ensure!(!found.is_empty(), "unreachable: the name has no address");
    for a in &found {
        ensure!(
            allowed_ip(a.ip(), dev),
            "forbidden: that address points into a private network"
        );
    }
    Ok(Some(found[0]))
}

/// POSTs `body` to an address someone gave the server, with these
/// headers; answers the HTTP status. See the module's notes.
pub async fn post(
    url: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
    timeout: Duration,
) -> Result<u16> {
    let dev = cfg!(debug_assertions);
    let parsed = check_url(url, dev)?;
    let mut b = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout);
    if let Some(addr) = resolve(&parsed, dev).await? {
        b = b.resolve(parsed.host_str().unwrap_or(""), addr);
    }
    let mut req = b.build()?.post(parsed);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let r = req.body(body).send().await?;
    Ok(r.status().as_u16())
}

/// GETs an address the server chose (a picture from Gravatar), with the
/// same checks as [`post`]; answers the status and at most `max` bytes of
/// the body (more is an error).
pub async fn get(url: &str, timeout: Duration, max: usize) -> Result<(u16, Vec<u8>)> {
    let dev = cfg!(debug_assertions);
    let parsed = check_url(url, dev)?;
    let mut b = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout);
    if let Some(addr) = resolve(&parsed, dev).await? {
        b = b.resolve(parsed.host_str().unwrap_or(""), addr);
    }
    let r = b.build()?.get(parsed).send().await?;
    let status = r.status().as_u16();
    Ok((status, read_capped(r, max).await?))
}

/// Reads an answer's body, refusing one longer than `max` bytes before it
/// is all in memory (a peer, hub or directory could send gigabytes).
pub async fn read_capped(mut r: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if r.content_length().is_some_and(|n| n > max as u64) {
        bail!("too large: the answer is over {max} bytes");
    }
    let mut out = Vec::new();
    while let Some(c) = r.chunk().await? {
        ensure!(
            out.len() + c.len() <= max,
            "too large: the answer is over {max} bytes"
        );
        out.extend_from_slice(&c);
    }
    Ok(out)
}

/// [`read_capped`], as JSON (`null` when it isn't).
pub async fn json_capped(r: reqwest::Response, max: usize) -> serde_json::Value {
    read_capped(r, max)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_private_addresses_in_release() {
        for bad in [
            "http://example.com/hook",
            "ftp://example.com/",
            "https://localhost/hook",
            "https://127.0.0.1/hook",
            "https://[::1]/hook",
            // IPv4 written inside IPv6 is the same address.
            "https://[::ffff:127.0.0.1]/hook",
            "https://[::ffff:10.0.0.5]/hook",
            "https://[::ffff:169.254.169.254]/latest/meta-data/",
            "https://169.254.169.254/latest/meta-data/",
            "https://100.64.0.1/",
            "https://0.0.0.0/",
            "https://[fe80::1]/",
            "https://[fd00::1]/",
            "https://metadata.google.internal/",
            "https://printer.local/",
            "https://router.lan/",
            "https://intranet/",
            "https://user:pw@example.com/",
        ] {
            assert!(check_url(bad, false).is_err(), "{bad}");
        }
        for good in [
            "https://hooks.example.com/x",
            "https://93.184.216.34:8443/x",
        ] {
            assert!(check_url(good, false).is_ok(), "{good}");
        }
    }

    #[test]
    fn debug_builds_reach_this_machine_only() {
        assert!(check_url("http://127.0.0.1:9000/x", true).is_ok());
        assert!(check_url("http://localhost:9000/x", true).is_ok());
        assert!(check_url("https://[::1]:9000/x", true).is_ok());
        assert!(check_url("http://10.0.0.5/x", true).is_err());
        assert!(check_url("https://192.168.1.1/x", true).is_err());
        assert!(check_url("http://example.com/x", true).is_err());
    }

    #[tokio::test]
    async fn a_trailing_dot_does_not_hide_a_name() {
        let u = reqwest::Url::parse("https://localhost.:9/").unwrap();
        assert!(resolve(&u, false).await.is_err());
        let u = reqwest::Url::parse("https://metadata.google.internal./").unwrap();
        assert!(resolve(&u, false).await.is_err());
    }
}
