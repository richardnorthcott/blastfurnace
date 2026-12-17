// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Link previews (feature `unfurl`): the title, description, site and image
//! of a web page, read from its Open Graph and Twitter card tags (or, for a
//! short list of known sites, their oEmbed answer), so an app can show a
//! card under a link.
//!
//! The server fetches the page, so it guards against being used to reach
//! what it shouldn't (server-side request forgery):
//!
//! - only `http` and `https` on ports 80 and 443, no user names in links;
//! - the host's every address must be public: never loopback, private,
//!   link-local, carrier-grade NAT, multicast, documentation or other
//!   reserved ranges (IPv4, IPv6, and IPv4 inside IPv6), and the connection
//!   goes to the address that was checked, so DNS can't change its answer
//!   in between;
//! - redirects are followed by hand, at most three, each checked again;
//! - five seconds in all, at most 512 KiB read, HTML (or oEmbed JSON) only;
//! - no cookies or credentials are sent, and the page's script never runs;
//! - answers (and failures) are cached, a day and an hour, so a link posted
//!   many times is fetched once;
//! - each person may make the server fetch at most `unfurls_per_hour`
//!   pages an hour (an admin setting, 120 unless changed); cached answers
//!   don't count.
//!
//! An end-to-end encrypted space never asks the server: its apps unfurl on
//! the device, or not at all, so the server never learns the link.

use crate::{auth, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_unfurls(
    url TEXT PRIMARY KEY,
    json TEXT NOT NULL,
    ok INTEGER NOT NULL,
    fetched_at INTEGER NOT NULL
);
"#;

const MAX_BYTES: usize = 512 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REDIRECTS: usize = 3;
const KEEP_OK: i64 = 24 * 3_600_000;
const KEEP_FAILED: i64 = 3_600_000;

/// Sites whose oEmbed answer is asked for instead of reading the page:
/// (host or a suffix of it, endpoint). Only title, author, provider and
/// thumbnail are kept from the answer, never its HTML.
const OEMBED: &[(&str, &str)] = &[
    ("youtube.com", "https://www.youtube.com/oembed"),
    ("youtu.be", "https://www.youtube.com/oembed"),
    ("vimeo.com", "https://vimeo.com/api/oembed.json"),
    ("soundcloud.com", "https://soundcloud.com/oembed"),
    ("open.spotify.com", "https://open.spotify.com/oembed"),
    ("flickr.com", "https://www.flickr.com/services/oembed/"),
    ("x.com", "https://publish.twitter.com/oembed"),
    ("twitter.com", "https://publish.twitter.com/oembed"),
];

/// Whether an address is one anyone on the internet could reach.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let seg = v6.segments();
            // NAT64 (64:ff9b::/96) carries an IPv4 address.
            if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
                let o = v6.octets();
                return public_v4(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local
                || (seg[0] & 0xffc0) == 0xfe80 // link-local
                || (seg[0] & 0xffc0) == 0xfec0 // site-local (old)
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
                || (seg[0] == 0x2001 && seg[1] < 0x0200) // Teredo, benchmarking, ORCHID
                || seg[0] == 0x2002 // 6to4 (carries an IPv4 address)
                || seg[0] == 0x0100 && seg[1..4] == [0, 0, 0] // discard
                || seg[..6] == [0, 0, 0, 0, 0, 0]) // IPv4-compatible (old)
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || (o[0] == 100 && (64..128).contains(&o[1])) // carrier-grade NAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        || o[0] >= 240) // reserved
}

#[cfg(debug_assertions)]
static TEST_PORTS: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Tests only: lets this loopback port through, as a stand-in web server.
#[cfg(debug_assertions)]
pub fn allow_loopback_port_for_tests(port: u16) {
    if let Ok(mut p) = TEST_PORTS.lock() {
        p.push(port);
    }
}

fn test_allowed(addr: &SocketAddr) -> bool {
    #[cfg(debug_assertions)]
    {
        addr.ip().is_loopback()
            && TEST_PORTS
                .lock()
                .map(|p| p.contains(&addr.port()))
                .unwrap_or(false)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = addr;
        false
    }
}

/// The checked address to connect to for a link, or why not.
async fn resolve(url: &reqwest::Url) -> Result<SocketAddr> {
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "invalid: only http and https links unfurl"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "invalid: links with a user name don't unfurl"
    );
    let host = url.host_str().context("invalid: no host")?;
    let port = url.port_or_known_default().unwrap_or(0);
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => {
            let h = bare.to_ascii_lowercase();
            ensure!(
                h.contains('.')
                    && !h.ends_with(".local")
                    && !h.ends_with(".localhost")
                    && !h.ends_with(".internal"),
                "forbidden: that host is on a private network"
            );
            let found = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((h.as_str(), port)),
            )
            .await
            .context("unreachable: the name didn't resolve in time")?
            .context("unreachable: the name didn't resolve")?;
            found.collect()
        }
    };
    ensure!(!addrs.is_empty(), "unreachable: the name has no address");
    for a in &addrs {
        if test_allowed(a) {
            continue;
        }
        ensure!(
            public_ip(a.ip()),
            "forbidden: that link points into a private network"
        );
        ensure!(
            matches!(a.port(), 80 | 443),
            "forbidden: only ports 80 and 443 unfurl"
        );
    }
    Ok(addrs[0])
}

/// Fetches a link safely; answers (final URL, content type, body).
async fn fetch(start: &str, accept: &str) -> Result<(reqwest::Url, String, Vec<u8>)> {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let mut url = reqwest::Url::parse(start).context("invalid: that isn't a link")?;
    for _ in 0..=MAX_REDIRECTS {
        let addr = resolve(&url).await?;
        let host = url.host_str().unwrap_or("").to_string();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, addr)
            .connect_timeout(Duration::from_secs(3))
            .timeout(TIMEOUT)
            .user_agent(concat!(
                "Blastfurnace-Unfurl/",
                env!("CARGO_PKG_VERSION"),
                " (link previews)"
            ))
            .build()?;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        ensure!(!left.is_zero(), "unreachable: the site took too long");
        let mut resp = tokio::time::timeout(
            left,
            client.get(url.clone()).header("accept", accept).send(),
        )
        .await
        .context("unreachable: the site took too long")?
        .context("unreachable: the site didn't answer")?;
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .context("unreachable: a redirect without a location")?;
            url = url.join(loc).context("invalid: a bad redirect")?;
            continue;
        }
        ensure!(
            resp.status().is_success(),
            "unreachable: the site answered {}",
            resp.status().as_u16()
        );
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        ensure!(
            [
                "text/html",
                "application/xhtml+xml",
                "application/json",
                "text/json"
            ]
            .iter()
            .any(|t| ctype.starts_with(t)),
            "invalid: not a web page"
        );
        let mut body = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let chunk = tokio::time::timeout(left, resp.chunk())
                .await
                .context("unreachable: the site took too long")??;
            let Some(c) = chunk else { break };
            body.extend_from_slice(&c);
            if body.len() >= MAX_BYTES {
                body.truncate(MAX_BYTES);
                break;
            }
            // The head is all a preview needs.
            if ctype.contains("html") && body.windows(7).any(|w| w.eq_ignore_ascii_case(b"</head>"))
            {
                break;
            }
        }
        return Ok((url, ctype, body));
    }
    bail!("unreachable: too many redirects")
}

fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|e| *e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

/// An attribute's value in a tag's text.
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        let before = lower[..at].chars().last();
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = lower[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let off = tag.len() - rest.len();
        let v = tag[off..].trim_start();
        let (q, v) = match v.chars().next() {
            Some(c @ ('"' | '\'')) => (Some(c), &v[1..]),
            _ => (None, v),
        };
        let end = match q {
            Some(c) => v.find(c).unwrap_or(v.len()),
            None => v
                .find(|c: char| c.is_whitespace() || c == '>')
                .unwrap_or(v.len()),
        };
        return Some(decode(&v[..end]));
    }
    None
}

/// The preview a page's head gives.
pub fn parse_html(base: &reqwest::Url, html: &str) -> Value {
    let lower = html.to_ascii_lowercase();
    let mut meta: Vec<(String, String)> = vec![];
    let mut i = 0;
    while let Some(j) = lower[i..].find("<meta") {
        let at = i + j;
        let end = lower[at..].find('>').map_or(lower.len(), |e| at + e);
        let tag = &html[at..end];
        let key = attr(tag, "property").or_else(|| attr(tag, "name"));
        if let (Some(k), Some(c)) = (key, attr(tag, "content")) {
            meta.push((k.to_ascii_lowercase(), c));
        }
        i = end.max(at + 5);
    }
    let get = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            meta.iter()
                .find(|(m, v)| m == k && !v.trim().is_empty())
                .map(|(_, v)| v.clone())
        })
    };
    let title_tag = lower.find("<title").and_then(|a| {
        let s = lower[a..].find('>')? + a + 1;
        let e = lower[s..].find("</title")? + s;
        Some(decode(&html[s..e]))
    });
    let title = get(&["og:title", "twitter:title"]).or(title_tag);
    let image = get(&[
        "og:image:secure_url",
        "og:image",
        "twitter:image",
        "twitter:image:src",
    ])
    .and_then(|u| base.join(&u).ok())
    .filter(|u| u.scheme() == "https")
    .map(|u| u.to_string());
    json!({
        "url": base.as_str(),
        "title": title.map(|t| clip(&t, 200)),
        "description": get(&["og:description", "twitter:description", "description"]).map(|t| clip(&t, 400)),
        "site_name": get(&["og:site_name", "application-name"]).map(|t| clip(&t, 80))
            .or_else(|| base.host_str().map(str::to_string)),
        "image": image,
        "type": get(&["og:type"]),
        "kind": "page",
    })
}

fn oembed_endpoint(url: &reqwest::Url) -> Option<&'static str> {
    let host = url.host_str()?.to_ascii_lowercase();
    OEMBED
        .iter()
        .find(|(h, _)| host == *h || host.ends_with(&format!(".{h}")))
        .map(|(_, e)| *e)
}

async fn unfurl_fresh(link: &str) -> Result<Value> {
    let url = reqwest::Url::parse(link).context("invalid: that isn't a link")?;
    if let Some(ep) = oembed_endpoint(&url) {
        let mut q = reqwest::Url::parse(ep)?;
        q.query_pairs_mut()
            .append_pair("url", url.as_str())
            .append_pair("format", "json");
        if let Ok((_, _, body)) = fetch(q.as_str(), "application/json").await {
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                let thumb = v["thumbnail_url"]
                    .as_str()
                    .filter(|t| t.starts_with("https://"));
                return Ok(json!({
                    "url": url.as_str(),
                    "title": v["title"].as_str().map(|t| clip(&decode(t), 200)),
                    "description": v["author_name"].as_str().map(|a| clip(&decode(a), 200)),
                    "site_name": v["provider_name"].as_str().map(|p| clip(&decode(p), 80)),
                    "image": thumb,
                    "type": v["type"].as_str(),
                    "kind": "oembed",
                }));
            }
        }
    }
    let (final_url, ctype, body) = fetch(url.as_str(), "text/html,application/xhtml+xml").await?;
    ensure!(ctype.contains("html"), "invalid: not a web page");
    let html = String::from_utf8_lossy(&body);
    Ok(parse_html(&final_url, &html))
}

fn cached(s: &Store, url: &str) -> Result<Option<(Value, bool)>> {
    let row: Option<(String, bool, i64)> = s
        .conn()
        .query_row(
            "SELECT json, ok, fetched_at FROM srv_unfurls WHERE url = ?1",
            [url],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let now = now_ms();
    Ok(row.and_then(|(j, ok, at)| {
        let keep = if ok { KEEP_OK } else { KEEP_FAILED };
        (now - at < keep).then(|| (serde_json::from_str(&j).unwrap_or(Value::Null), ok))
    }))
}

/// A link's preview, from the cache or fetched. `space`, when given, must
/// be one the person is in and not end-to-end encrypted.
pub async fn unfurl(srv: &Shared, account: &str, link: &str, space: Option<&str>) -> Result<Value> {
    let link = link.trim();
    ensure!(link.len() <= 2_000, "invalid: that link is too long");
    let url = reqwest::Url::parse(link).context("invalid: that isn't a link")?;
    let key = {
        let mut u = url.clone();
        u.set_fragment(None);
        u.to_string()
    };
    let (acct, sp) = (account.to_string(), space.map(str::to_string));
    let k2 = key.clone();
    let hit = srv.with_store(move |s| {
        if let Some(sp) = &sp {
            ensure!(s.role(sp, &acct)?.is_some(), "not found: no such space");
            let e2ee: bool = s
                .conn()
                .query_row("SELECT e2ee FROM spaces WHERE id = ?1", [sp], |r| r.get(0))
                .optional()?
                .unwrap_or(false);
            ensure!(
                !e2ee,
                "invalid: links in an end-to-end encrypted space unfurl on your device, not the server"
            );
        }
        cached(s, &k2)
    })?;
    if let Some((v, ok)) = hit {
        if ok {
            let mut v = v;
            v["cached"] = json!(true);
            return Ok(v);
        }
        bail!(
            "{}",
            v["error"].as_str().unwrap_or("unreachable: no preview")
        );
    }
    ensure!(
        within_limit(account),
        "slow down: link previews are {} fetches an hour each; ones already fetched don't count",
        crate::admin::unfurls_per_hour()
    );
    let r = unfurl_fresh(&key).await;
    let (stored, ok) = match &r {
        Ok(v) => (v.clone(), true),
        Err(e) => (json!({"error": e.to_string()}), false),
    };
    let k3 = key.clone();
    srv.with_store(move |s| {
        s.conn().execute(
            "INSERT INTO srv_unfurls(url, json, ok, fetched_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET json = excluded.json, ok = excluded.ok, fetched_at = excluded.fetched_at",
            params![k3, stored.to_string(), ok, now_ms()],
        )?;
        s.conn().execute(
            "DELETE FROM srv_unfurls WHERE fetched_at < ?1",
            [now_ms() - KEEP_OK],
        )?;
        Ok(())
    })?;
    let mut v = r?;
    v["cached"] = json!(false);
    Ok(v)
}

/// Fresh fetches per account in the last hour, within the admin's limit
/// (`unfurls_per_hour`): one person can't make the server fetch pages
/// without end. Cached answers don't count.
fn within_limit(account: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashMap<String, Vec<i64>>>> = OnceLock::new();
    let now = now_ms();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    seen.retain(|_, t| t.last().is_some_and(|l| now - l < 3_600_000));
    let times = seen.entry(account.to_string()).or_default();
    times.retain(|t| now - t < 3_600_000);
    if times.len() >= crate::admin::unfurls_per_hour() {
        return false;
    }
    times.push(now);
    true
}

#[derive(Deserialize)]
struct UnfurlReq {
    url: String,
    #[serde(default)]
    space: Option<String>,
}

async fn unfurl_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<UnfurlReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        unfurl(&srv, &a.account, &b.url, b.space.as_deref()).await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/unfurl", post(unfurl_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses() {
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
            "192.0.2.1",
            "240.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(!public_ip(bad.parse().unwrap()), "{bad}");
        }
        for good in [
            "93.184.216.34",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(public_ip(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn reads_open_graph_tags() {
        let base = reqwest::Url::parse("https://news.example/story/1").unwrap();
        let html = r#"<html><head><title>Fallback &amp; title</title>
            <meta property="og:title" content="Rust &quot;2026&quot; ships">
            <meta name='description' content='A plain description'>
            <meta property="og:description" content="Big &#x26; small changes">
            <meta property="og:image" content="/img/cover.png">
            <meta property="og:site_name" content="Example News"></head><body>"#;
        let v = parse_html(&base, html);
        assert_eq!(v["title"], "Rust \"2026\" ships");
        assert_eq!(v["description"], "Big & small changes");
        assert_eq!(v["image"], "https://news.example/img/cover.png");
        assert_eq!(v["site_name"], "Example News");
        let v = parse_html(&base, "<title>Only &lt;this&gt;</title>");
        assert_eq!(v["title"], "Only <this>");
        assert_eq!(v["site_name"], "news.example");
        assert!(v["image"].is_null());
    }

    #[tokio::test]
    async fn refuses_private_and_odd_links() {
        for bad in [
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/",
            "http://localhost/",
            "http://printer.local/",
            "http://intranet/",
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "http://8.8.8.8:22/",
        ] {
            let u = reqwest::Url::parse(bad).unwrap();
            assert!(resolve(&u).await.is_err(), "{bad}");
        }
    }
}
