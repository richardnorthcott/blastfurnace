// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A team's server from its Git repository (`find_server`): the file
//! `.blastfurnace.json` at the root of the default branch,
//! `{"server": "https://blastfurnace.example.com"}`.
//!
//! Anyone who can write to a repository can put a server there, and
//! anyone can make a repository, so this is only a hint: results are never
//! `verified`, carry a warning, and nothing is joined. Fetching is kept
//! narrow: https only, 16 KiB at most, no redirects, no proxy, no
//! credentials, and only public addresses, looked up once and connected to
//! as checked (so a repository can't point the app, or a server running
//! this client, into a private network). Debug builds also reach this
//! machine, for tests.

use crate::discover::Found;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

const FILE: &str = ".blastfurnace.json";
const MAX: u64 = 16 * 1024;

/// A repository: `host` (with a port if given) and `owner/repo`, which may
/// be deeper on GitLab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub host: String,
    pub path: String,
}

fn clean(host: &str, path: &str) -> Option<Repo> {
    // `/-/` and what follows is a page of GitLab's, not the path.
    let path = path.split("/-/").next().unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = path.split('/').collect();
    let ok = |t: &str, extra: &str| {
        !t.is_empty()
            && t != "."
            && t != ".."
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    (ok(host, ".-:") && parts.len() >= 2 && parts.iter().all(|p| ok(p, "-_.~"))).then(|| Repo {
        host: host.to_ascii_lowercase(),
        path: path.to_string(),
    })
}

/// Reads `https://host/owner/repo(.git)`, `ssh://git@host/owner/repo`,
/// `git@host:owner/repo` or `host/owner/repo`; None for anything else.
pub fn parse(t: &str) -> Option<Repo> {
    let t = t.trim();
    if t.contains(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = t.split_once("://") {
        let (host, path) = rest.split_once('/')?;
        return match scheme {
            // Never with a password in it.
            "https" | "http" if !host.contains('@') => clean(host, path),
            // The web side of an ssh address has its own port.
            "ssh" | "git" | "git+ssh" => {
                let host = host.rsplit('@').next()?.split(':').next()?;
                clean(host, path)
            }
            _ => None,
        };
    }
    let (first, _) = t.split_once('/')?;
    if let Some((who, _)) = first.split_once(':') {
        if who.contains('@') {
            let (host, path) = t.split_once(':')?;
            return clean(host.rsplit('@').next()?, path);
        }
    }
    let (host, path) = t.split_once('/')?;
    host.contains('.').then(|| clean(host, path)).flatten()
}

/// Where each kind of forge serves a raw file of the default branch.
fn raw_urls(r: &Repo, scheme: &str) -> Vec<String> {
    let two = r.path.splitn(3, '/').take(2).collect::<Vec<_>>().join("/");
    let (h, p) = (&r.host, &r.path);
    let gitlab = format!("{scheme}://{h}/{p}/-/raw/HEAD/{FILE}");
    match h.as_str() {
        "github.com" => vec![format!(
            "https://raw.githubusercontent.com/{two}/HEAD/{FILE}"
        )],
        "gitlab.com" => vec![gitlab],
        _ => vec![
            format!("{scheme}://{h}/api/v1/repos/{two}/raw/{FILE}"),
            gitlab,
        ],
    }
}

fn may_reach(ip: IpAddr) -> bool {
    let loopback = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or(v6.is_loopback(), |v4| v4.is_loopback()),
        IpAddr::V4(v4) => v4.is_loopback(),
    };
    blastfurnace_proto::netaddr::public_ip(ip) || (cfg!(debug_assertions) && loopback)
}

/// A client that can only reach the public address `url`'s host has now.
fn client(url: &reqwest::Url) -> Result<reqwest::blocking::Client> {
    let host = url.host_str().context("invalid: no host")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = (bare, port)
        .to_socket_addrs()
        .with_context(|| format!("unreachable: {bare} has no address"))?
        .collect();
    let first = *addrs
        .first()
        .with_context(|| format!("unreachable: {bare} has no address"))?;
    ensure!(
        addrs.iter().all(|a| may_reach(a.ip())),
        "forbidden: {bare} is on a private network; ask for the server's address instead"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "invalid: an address with a user name in it"
    );
    ensure!(
        url.scheme() == "https"
            || (cfg!(debug_assertions) && url.scheme() == "http" && first.ip().is_loopback()),
        "invalid: only https:// addresses are used"
    );
    let mut b = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .user_agent(concat!("blastfurnace/", env!("CARGO_PKG_VERSION")));
    if bare.parse::<IpAddr>().is_err() {
        b = b.resolve_to_addrs(host, &addrs);
    }
    Ok(b.build()?)
}

/// GETs a small document; None when it isn't there.
fn get(url: &str) -> Result<Option<Vec<u8>>> {
    let u = reqwest::Url::parse(url).context("invalid: bad address")?;
    let r = client(&u)?
        .get(u)
        .send()
        .map_err(|_| anyhow::anyhow!("unreachable: the Git host didn't answer"))?;
    if r.status().as_u16() != 200 {
        return Ok(None);
    }
    read_small(r).map(Some)
}

fn read_small(r: impl Read) -> Result<Vec<u8>> {
    let mut v = vec![];
    r.take(MAX + 1).read_to_end(&mut v)?;
    ensure!(v.len() as u64 <= MAX, "too large: {FILE} is at most 16 KiB");
    Ok(v)
}

/// The server a `.blastfurnace.json` names.
fn named(file: &[u8]) -> Result<String> {
    let v: Value =
        serde_json::from_slice(file).with_context(|| format!("invalid: {FILE} isn't JSON"))?;
    let t = v["server"]
        .as_str()
        .with_context(|| format!("invalid: {FILE} has no \"server\""))?;
    let u = reqwest::Url::parse(t.trim())
        .with_context(|| format!("invalid: the server in {FILE} isn't an address"))?;
    Ok(u.origin().ascii_serialization())
}

/// Checks that the named address is a server, under the same limits.
fn found(server: &str, from: &str) -> Result<Found> {
    let u = reqwest::Url::parse(server)?;
    let http = client(&u)?;
    let (wk, rec) = crate::discover::probe(&http, server).with_context(|| {
        format!("not found: {from} names {server}, but no Blastfurnace server answers there")
    })?;
    let name: String = wk["server"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    Ok(Found {
        name,
        url: server.to_string(),
        company: rec.map(|r| r.id),
        software: None,
        how: "repo",
        verified: false,
        note: Some(format!(
            "named by {from}: anyone who can change that repository can name any server, so check the address with your team"
        )),
    })
}

/// The server a repository on a Git host names.
pub fn from_repo(r: &Repo) -> Result<Found> {
    let local = cfg!(debug_assertions)
        && (r.host.starts_with("127.0.0.1") || r.host.starts_with("localhost"));
    let mut last = None;
    for u in raw_urls(r, if local { "http" } else { "https" }) {
        match get(&u) {
            Ok(Some(f)) => {
                return found(&named(&f)?, &format!("{FILE} in {}/{}", r.host, r.path));
            }
            Ok(None) => {}
            Err(e) => last = last.or(Some(e)),
        }
    }
    match last {
        Some(e) => Err(e),
        None => bail!(
            "not found: {}/{} has no public {FILE}; for a private repository, give the path of your checkout",
            r.host,
            r.path
        ),
    }
}

/// The server a checkout on this machine names.
pub fn from_checkout(dir: &str) -> Result<Found> {
    let mut at = std::path::absolute(Path::new(dir))?;
    loop {
        let f = at.join(FILE);
        // A link could lead to any file; only its own file is read.
        if std::fs::symlink_metadata(&f).is_ok_and(|m| m.is_file()) {
            return found(
                &named(&read_small(std::fs::File::open(&f)?)?)?,
                &format!("{FILE} in {}", at.display()),
            );
        }
        // Not above the repository's own root.
        if at.join(".git").exists() || !at.pop() {
            bail!("not found: no {FILE} in that checkout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_addresses() {
        let r = |h: &str, p: &str| {
            Some(Repo {
                host: h.into(),
                path: p.into(),
            })
        };
        for (t, want) in [
            ("https://github.com/acme/app", r("github.com", "acme/app")),
            (
                "https://github.com/acme/app.git",
                r("github.com", "acme/app"),
            ),
            ("git@github.com:acme/app.git", r("github.com", "acme/app")),
            (
                "ssh://git@git.example.com:2222/acme/app.git",
                r("git.example.com", "acme/app"),
            ),
            (
                "https://gitlab.com/acme/team/app/-/tree/main",
                r("gitlab.com", "acme/team/app"),
            ),
            (
                "git.example.com:3000/acme/app",
                r("git.example.com:3000", "acme/app"),
            ),
            ("example.com", None),
            ("https://example.com/", None),
            ("https://example.com/join", None),
            ("Acme Ltd", None),
            ("https://me:pw@example.com/acme/app", None),
            ("https://example.com/../etc/passwd", None),
            ("acme/app", None),
            ("file:///etc/passwd", None),
        ] {
            assert_eq!(parse(t), want, "{t}");
        }
    }

    #[test]
    fn only_public_https_servers() {
        for bad in [
            "https://10.0.0.1",
            "https://169.254.169.254",
            "https://[fd00::1]",
            "http://93.184.215.14",
            "https://me:pw@93.184.215.14",
        ] {
            assert!(client(&reqwest::Url::parse(bad).unwrap()).is_err(), "{bad}");
        }
        assert!(client(&reqwest::Url::parse("https://93.184.215.14").unwrap()).is_ok());
        assert_eq!(
            named(br#"{"server":"https://bf.example.com/x?y"}"#).unwrap(),
            "https://bf.example.com"
        );
        assert!(named(b"{}").is_err());
        assert!(named(b"<html>").is_err());
        assert!(read_small(&vec![b' '; 20_000][..]).is_err());
    }
}
