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
//! A server admin may let some private hosts through ([`Lan`], the
//! setting `outbound_lan_allow`): names, `host:port`s and address ranges
//! (CIDR) on the company's own network, such as a mailer or an automation
//! server. Those may also be plain `http://`. The list is empty unless an
//! admin fills it in. Federation discovery uses the same checks with the
//! hosts listed in its own `hosts` setting instead.
//!
//! Debug builds (tests, local development) also reach loopback addresses,
//! and plain `http://` to them.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// The admin setting that lists private hosts the server may send to.
pub const LAN_SETTING: &str = "outbound_lan_allow";

/// Private hosts and ranges a server admin lets requests reach. Empty
/// (nothing) unless an admin lists some.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lan {
    rules: Vec<LanRule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LanRule {
    /// A name or an address, on any port or on one.
    Host(String, Option<u16>),
    /// An address range.
    Net(IpAddr, u8),
}

/// An address as one family: IPv4 inside IPv6 is IPv4.
fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    match (plain(ip), net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(bits)).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// A host as written in a URL or a list: lower case, without brackets or
/// a trailing dot.
fn clean_host(h: &str) -> String {
    h.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

impl Lan {
    /// Reads a list: entries separated by commas or spaces, each a host
    /// name, an address, `host:port` (`[v6]:port`) or a range
    /// (`10.0.0.0/8`, `fd00::/8`).
    pub fn parse(text: &str) -> Result<Lan> {
        let mut rules = vec![];
        for e in text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|e| !e.is_empty())
        {
            let bad = || anyhow::anyhow!("invalid: {e:?} isn't a host, host:port or address range");
            ensure!(
                e.len() <= 260 && !e.contains("://") && !e.contains('@'),
                bad()
            );
            if let Some((a, b)) = e.split_once('/') {
                let ip: IpAddr = a.parse().map_err(|_| bad())?;
                let ip = plain(ip);
                let bits: u8 = b.parse().map_err(|_| bad())?;
                let (min, max) = if ip.is_ipv4() { (8, 32) } else { (7, 128) };
                ensure!(
                    (min..=max).contains(&bits),
                    "invalid: {e:?}: a range is at most /{min} wide"
                );
                rules.push(LanRule::Net(ip, bits));
                continue;
            }
            if let Ok(ip) = clean_host(e).parse::<IpAddr>() {
                if !e.starts_with('[') || e.ends_with(']') {
                    rules.push(LanRule::Host(plain(ip).to_string(), None));
                    continue;
                }
            }
            let (host, port) = match e.rsplit_once(':') {
                Some((h, p)) if !h.contains(':') || (h.starts_with('[') && h.ends_with(']')) => (
                    h,
                    Some(p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(bad)?),
                ),
                _ => (e, None),
            };
            let host = clean_host(host);
            let host = match host.parse::<IpAddr>() {
                Ok(ip) => plain(ip).to_string(),
                Err(_) => {
                    ensure!(
                        !host.is_empty()
                            && host.len() <= 253
                            && host
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)),
                        bad()
                    );
                    host
                }
            };
            rules.push(LanRule::Host(host, port));
        }
        ensure!(rules.len() <= 100, "invalid: list at most 100 hosts");
        rules.dedup();
        Ok(Lan { rules })
    }

    /// The list as the admin setting keeps it.
    pub fn to_text(&self) -> String {
        self.rules
            .iter()
            .map(|r| match r {
                LanRule::Net(ip, bits) => format!("{ip}/{bits}"),
                LanRule::Host(h, None) => h.clone(),
                LanRule::Host(h, Some(p)) if h.contains(':') => format!("[{h}]:{p}"),
                LanRule::Host(h, Some(p)) => format!("{h}:{p}"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The admin's list (setting `outbound_lan_allow`); empty when unset.
    pub fn of(s: &Store) -> Lan {
        crate::admin::saved(s)
            .get(LAN_SETTING)
            .and_then(|v| v.as_str())
            .and_then(|t| Lan::parse(t).ok())
            .unwrap_or_default()
    }

    /// This list and another's together.
    pub fn and(mut self, other: Lan) -> Lan {
        self.rules.extend(other.rules);
        self
    }

    /// Hosts listed by name or address only (federation's `hosts`: each
    /// partner's domain and the host and port of its address).
    pub fn from_urls<'a>(
        domains: impl IntoIterator<Item = &'a str>,
        urls: impl IntoIterator<Item = &'a str>,
    ) -> Lan {
        let mut rules = vec![];
        for d in domains {
            let d = clean_host(d);
            if !d.is_empty() {
                rules.push(LanRule::Host(d, None));
            }
        }
        for u in urls {
            if let Ok(url) = reqwest::Url::parse(u.trim()) {
                let h = clean_host(url.host_str().unwrap_or(""));
                let h = h
                    .parse::<IpAddr>()
                    .map(|ip| plain(ip).to_string())
                    .unwrap_or(h);
                if !h.is_empty() {
                    rules.push(LanRule::Host(h, url.port_or_known_default()));
                }
            }
        }
        Lan { rules }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether the host (a name or an address) and port are listed as
    /// such.
    fn names(&self, host: &str, port: u16) -> bool {
        let host = clean_host(host);
        let host = host
            .parse::<IpAddr>()
            .map(|ip| plain(ip).to_string())
            .unwrap_or(host);
        self.rules.iter().any(|r| match r {
            LanRule::Host(h, p) => *h == host && p.is_none_or(|p| p == port),
            LanRule::Net(..) => false,
        })
    }

    /// Whether this address (and port) is listed, as an address or in a
    /// range.
    fn covers(&self, ip: IpAddr, port: u16) -> bool {
        let ip = plain(ip);
        self.rules.iter().any(|r| match r {
            LanRule::Host(h, p) => {
                h.parse::<IpAddr>().is_ok_and(|a| a == ip) && p.is_none_or(|p| p == port)
            }
            LanRule::Net(n, bits) => in_net(ip, *n, *bits),
        })
    }
}

#[cfg(debug_assertions)]
static PRIVATE_TEST_PORTS: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Tests only (debug builds): treat this loopback port as a private
/// network, as a release build treats every loopback address, so tests can
/// see a refusal (and an admin's list letting it through).
#[cfg(debug_assertions)]
pub fn treat_loopback_port_as_private_for_tests(port: u16) {
    if let Ok(mut p) = PRIVATE_TEST_PORTS.lock() {
        p.push(port);
    }
}

fn private_for_tests(ip: IpAddr, port: u16) -> bool {
    #[cfg(debug_assertions)]
    {
        plain(ip).is_loopback()
            && PRIVATE_TEST_PORTS
                .lock()
                .map(|p| p.contains(&port))
                .unwrap_or(false)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = (ip, port);
        false
    }
}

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

/// [`allowed_ip`] for an address and port, or listed by the admin.
fn allowed_addr(ip: IpAddr, port: u16, dev: bool, lan: &Lan) -> bool {
    (allowed_ip(ip, dev) && !private_for_tests(ip, port)) || lan.covers(ip, port)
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
/// builds, also http and https to this machine; and whatever `lan`
/// lists, over http too). Answers it parsed.
pub fn check_url(u: &str, dev: bool, lan: &Lan) -> Result<reqwest::Url> {
    let bad = || anyhow::anyhow!("invalid: {u:?} must be an https:// address on the internet");
    let url = reqwest::Url::parse(u.trim()).map_err(|_| bad())?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "invalid: {u:?} must not carry a user name or password"
    );
    let host = clean_host(url.host_str().unwrap_or(""));
    ensure!(!host.is_empty(), bad());
    let port = url.port_or_known_default().unwrap_or(443);
    let listed = lan.names(&host, port);
    let local = match host.parse::<IpAddr>() {
        Ok(ip) => {
            if listed || lan.covers(ip, port) {
                true
            } else if !allowed_addr(ip, port, dev, lan) {
                bail!(bad());
            } else {
                !crate::unfurl::public_ip(ip)
            }
        }
        Err(_) if listed => true,
        Err(_) if dev && host == "localhost" => true,
        Err(_) if private_name(&host) => bail!(bad()),
        Err(_) => false,
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if local => Ok(url),
        _ => Err(bad()),
    }
}

/// The checked addresses to connect to for `url` (none to pin when it names
/// one itself), or why not.
pub async fn resolve(url: &reqwest::Url, dev: bool, lan: &Lan) -> Result<Vec<SocketAddr>> {
    let url = check_url(url.as_str(), dev, lan)?;
    let host = clean_host(url.host_str().unwrap_or(""));
    let port = url.port_or_known_default().unwrap_or(443);
    if host.parse::<IpAddr>().is_ok() {
        // Checked above; nothing to look up or pin.
        return Ok(vec![]);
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
    if !lan.names(&host, port) {
        for a in &found {
            ensure!(
                allowed_addr(a.ip(), port, dev, lan),
                "forbidden: that address points into a private network"
            );
        }
    }
    Ok(found)
}

/// Keeps a client to the checked addresses of `host`. All of them: where
/// IPv6 is offered but doesn't work, the first one answers nothing, and
/// the client goes on to the next.
pub(crate) fn pin(
    b: reqwest::ClientBuilder,
    host: &str,
    found: &[SocketAddr],
) -> reqwest::ClientBuilder {
    if found.is_empty() {
        return b;
    }
    b.resolve_to_addrs(host, found)
}

/// A client for one checked host: pinned to the addresses [`resolve`]
/// found, no redirects, no proxy.
pub async fn client(
    url: &reqwest::Url,
    dev: bool,
    lan: &Lan,
    timeout: Duration,
) -> Result<reqwest::Client> {
    let b = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout);
    let found = resolve(url, dev, lan).await?;
    Ok(pin(b, url.host_str().unwrap_or(""), &found).build()?)
}

/// [`client`] for an address someone gave the server, with the admin's
/// list of private hosts: for modules that build their own requests. It
/// is pinned to that host's addresses, so use it for that host only.
pub async fn client_to(
    srv: &crate::Shared,
    url: &str,
    timeout: Duration,
) -> Result<reqwest::Client> {
    let s2 = srv.clone();
    let lan = tokio::task::spawn_blocking(move || s2.with_store(|s| Ok(Lan::of(s)))).await??;
    client_for(url, &lan, timeout).await
}

/// [`client_to`] with a list read before.
pub async fn client_for(url: &str, lan: &Lan, timeout: Duration) -> Result<reqwest::Client> {
    let dev = cfg!(debug_assertions);
    client(&check_url(url, dev, lan)?, dev, lan, timeout)
        .await
        .map_err(private_hint)
}

/// Says what a server admin can do about a private address.
fn private_hint(e: anyhow::Error) -> anyhow::Error {
    let m = e.to_string();
    if m.starts_with("forbidden:") || m.starts_with("invalid:") {
        anyhow::anyhow!("{m}; for a server on your own network, a server admin lists it in the outbound_lan_allow setting")
    } else {
        e
    }
}

/// GETs an address, following at most `hops` redirects, each checked like
/// the first. `auth` (a name and value) goes only to the first address's
/// own origin.
pub async fn get_following(
    url: &str,
    auth: Option<(&str, &str)>,
    lan: &Lan,
    timeout: Duration,
    hops: usize,
) -> Result<reqwest::Response> {
    let mut at = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid: {url:?}"))?;
    let home = at.origin();
    for _ in 0..=hops {
        let mut req = client_for(at.as_str(), lan, timeout)
            .await?
            .get(at.clone())
            .header(
                "user-agent",
                concat!("blastfurnace-server/", env!("CARGO_PKG_VERSION")),
            );
        if let Some((k, v)) = auth.filter(|_| at.origin() == home) {
            req = req.header(k, v);
        }
        let r = req.send().await?;
        if !r.status().is_redirection() {
            return Ok(r);
        }
        let to = r
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .context("the server sent a redirect to nowhere")?;
        let next = at.join(to).context("the server sent a bad redirect")?;
        ensure!(
            next.scheme() == "https" || at.scheme() == "http",
            "forbidden: the server redirects to an address without encryption"
        );
        at = next;
    }
    bail!("the server redirects too many times")
}

/// POSTs `body` to an address someone gave the server, with these
/// headers; answers the HTTP status. `lan` is the admin's list
/// ([`Lan::of`]). See the module's notes.
pub async fn post(
    url: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
    timeout: Duration,
    lan: &Lan,
) -> Result<u16> {
    let dev = cfg!(debug_assertions);
    let parsed = check_url(url, dev, lan)?;
    let mut req = client(&parsed, dev, lan, timeout).await?.post(parsed);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let r = req.body(body).send().await?;
    Ok(r.status().as_u16())
}

/// GETs an address the server chose (a picture from Gravatar), with the
/// same checks as [`post`] and no private hosts; answers the status and
/// at most `max` bytes of the body (more is an error).
pub async fn get(url: &str, timeout: Duration, max: usize) -> Result<(u16, Vec<u8>)> {
    let dev = cfg!(debug_assertions);
    let lan = Lan::default();
    let parsed = check_url(url, dev, &lan)?;
    let r = client(&parsed, dev, &lan, timeout)
        .await?
        .get(parsed)
        .send()
        .await?;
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

    fn none() -> Lan {
        Lan::default()
    }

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
            assert!(check_url(bad, false, &none()).is_err(), "{bad}");
        }
        for good in [
            "https://hooks.example.com/x",
            "https://93.184.216.34:8443/x",
        ] {
            assert!(check_url(good, false, &none()).is_ok(), "{good}");
        }
    }

    #[test]
    fn debug_builds_reach_this_machine_only() {
        assert!(check_url("http://127.0.0.1:9000/x", true, &none()).is_ok());
        assert!(check_url("http://localhost:9000/x", true, &none()).is_ok());
        assert!(check_url("https://[::1]:9000/x", true, &none()).is_ok());
        assert!(check_url("http://10.0.0.5/x", true, &none()).is_err());
        assert!(check_url("https://192.168.1.1/x", true, &none()).is_err());
        assert!(check_url("http://example.com/x", true, &none()).is_err());
    }

    #[tokio::test]
    async fn a_trailing_dot_does_not_hide_a_name() {
        let u = reqwest::Url::parse("https://localhost.:9/").unwrap();
        assert!(resolve(&u, false, &none()).await.is_err());
        let u = reqwest::Url::parse("https://metadata.google.internal./").unwrap();
        assert!(resolve(&u, false, &none()).await.is_err());
    }

    /// A name whose first address refuses the connection, as every IPv6
    /// one does on a network where IPv6 doesn't work, is reached at another.
    #[tokio::test]
    async fn an_address_that_does_not_answer_is_not_the_end() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let _ = c.read(&mut [0u8; 1024]).await;
                let _ = c
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi",
                    )
                    .await;
            }
        });
        let v6 = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port));
        let v4 = SocketAddr::from(([127, 0, 0, 1], port));
        let get = |found: Vec<SocketAddr>| async move {
            pin(reqwest::Client::builder().no_proxy(), "two.example", &found)
                .build()
                .unwrap()
                .get(format!("http://two.example:{port}/"))
                .send()
                .await
        };
        assert!(get(vec![v6]).await.is_err());
        let r = get(vec![v6, v4]).await.unwrap();
        assert_eq!(r.text().await.unwrap(), "hi");
    }

    /// Every address of a name is kept, and one that isn't allowed refuses
    /// the name.
    #[tokio::test]
    async fn all_addresses_of_a_name_are_checked_and_kept() {
        let u = reqwest::Url::parse("http://localhost:9/").unwrap();
        let all: Vec<SocketAddr> = tokio::net::lookup_host(("localhost", 9))
            .await
            .unwrap()
            .collect();
        assert_eq!(resolve(&u, true, &none()).await.unwrap(), all);
        assert!(resolve(&u, false, &none()).await.is_err());
    }

    /// The admin's list (`outbound_lan_allow`) lets exactly what it names
    /// through, in release builds; everything else private stays refused.
    #[test]
    fn the_admin_list_lets_named_lan_hosts_through() {
        let lan = Lan::parse("10.1.0.0/16, n8n.lan:5678 192.168.1.20, [fd00::7]:8443").unwrap();
        assert_eq!(
            lan.to_text(),
            "10.1.0.0/16, n8n.lan:5678, 192.168.1.20, [fd00::7]:8443"
        );
        assert_eq!(Lan::parse(&lan.to_text()).unwrap(), lan);
        for good in [
            "https://10.1.2.3/hook",
            "http://10.1.2.3:8080/hook",
            "https://[::ffff:10.1.9.9]/hook",
            "http://n8n.lan:5678/webhook/x",
            "https://192.168.1.20/x",
            "http://192.168.1.20:9000/x",
            "https://[fd00::7]:8443/x",
            // Public addresses are as before.
            "https://hooks.example.com/x",
        ] {
            assert!(check_url(good, false, &lan).is_ok(), "{good}");
        }
        for bad in [
            // Off by default.
            "https://10.1.2.3/hook",
            "http://n8n.lan:5678/webhook/x",
        ] {
            assert!(check_url(bad, false, &none()).is_err(), "{bad}");
        }
        for bad in [
            // Not listed: other ranges, other ports, other names.
            "https://10.2.0.1/hook",
            "https://192.168.1.21/x",
            "http://n8n.lan:5679/webhook/x",
            "https://n8n.lan/webhook/x",
            "https://[fd00::7]/x",
            "https://127.0.0.1/x",
            "https://169.254.169.254/latest/meta-data/",
            "https://metadata.google.internal/",
            // Plain http stays for the internet's addresses refused.
            "http://hooks.example.com/x",
        ] {
            assert!(check_url(bad, false, &lan).is_err(), "{bad}");
        }
        for bad in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/7",
            "https://10.0.0.1/",
            "user@host",
            "host:0",
            "host:99999",
            "ho st/8",
            "a/b/c",
        ] {
            assert!(Lan::parse(bad).is_err(), "{bad}");
        }
        assert!(Lan::parse("").unwrap().is_empty());
    }

    /// A listed range reaches a name that resolves into it; a name that
    /// resolves to an unlisted private address is refused.
    #[tokio::test]
    async fn names_are_checked_against_the_list_when_sent() {
        // `localhost` resolves to loopback without DNS.
        let lan = Lan::parse("127.0.0.0/8, ::1/128").unwrap();
        let u = reqwest::Url::parse("https://127.0.0.1:9/").unwrap();
        assert!(resolve(&u, false, &lan).await.is_ok());
        assert!(resolve(&u, false, &none()).await.is_err());
        let named = Lan::parse("localhost:9").unwrap();
        let u = reqwest::Url::parse("http://localhost:9/").unwrap();
        assert!(resolve(&u, false, &named).await.is_ok());
        let u = reqwest::Url::parse("http://localhost:10/").unwrap();
        assert!(resolve(&u, false, &named).await.is_err());
    }

    /// Delivery: refused by default, sent when listed, and an unlisted
    /// private host is still refused. A loopback port marked private
    /// stands in for a release build's LAN host.
    #[tokio::test]
    async fn lan_webhooks_go_only_where_the_admin_lists() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        treat_loopback_port_as_private_for_tests(port);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut c, _)) = l.accept().await {
                let mut b = [0u8; 4096];
                let _ = c.read(&mut b).await;
                let _ = c
                    .write_all(b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
            }
        });
        let url = format!("http://127.0.0.1:{port}/hook");
        let send = |lan: Lan| {
            let url = url.clone();
            async move { post(&url, &[], b"{}".to_vec(), Duration::from_secs(5), &lan).await }
        };
        assert!(send(none()).await.is_err());
        assert!(
            send(Lan::parse(&format!("127.0.0.1:{}", port + 1)).unwrap())
                .await
                .is_err()
        );
        assert!(send(Lan::parse("10.0.0.0/8").unwrap()).await.is_err());
        assert_eq!(
            send(Lan::parse(&format!("127.0.0.1:{port}")).unwrap())
                .await
                .unwrap(),
            204
        );
        assert_eq!(send(Lan::parse("127.0.0.0/8").unwrap()).await.unwrap(), 204);
    }
}
