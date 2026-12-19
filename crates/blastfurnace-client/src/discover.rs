// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Finding a team's server before you have an account (`find_server`).
//!
//! By domain: the `_blastfurnace.DOMAIN` TXT record (asked of the system's
//! own DNS servers, never a third-party resolver), then the usual addresses
//! (`https://DOMAIN`, `https://blastfurnace.DOMAIN`, `https://smithy.DOMAIN`)
//! at `/.well-known/blastfurnace`. A server is *verified* when the company
//! id in the domain's TXT record matches the server's own signed company
//! record (`/v1/company`).
//!
//! Nearby: servers announced on the local network (Bonjour/mDNS,
//! `_blastfurnace._tcp`) and machines on your Tailscale network answering
//! on port 8640. An empty query lists these; a name query includes the
//! ones whose name matches.
//!
//! By company name: through the discovery table (feature
//! `discovery.names`), starting from servers the caller names (`via`),
//! the servers this library already knows, and `BLASTFURNACE_SEEDS`. Every
//! record found is checked against its company key, but anyone can file a
//! record under any name, so a name match is only verified when the
//! server's own domain has a TXT record naming the same company.

use anyhow::{Context, Result};
use blastfurnace_proto::dht::{self, CompanyRecord, Contact, Message, Reply, Request};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

/// One server found.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Found {
    pub name: String,
    pub url: String,
    pub company: Option<String>,
    pub software: Option<String>,
    /// dns, well_known, dht_name, local (Bonjour/mDNS), tailnet, or repo
    /// (named by a Git repository's `.blastfurnace.json`).
    pub how: &'static str,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// TXT lookups, replaceable in tests.
pub trait Txt {
    fn txt(&self, name: &str) -> Vec<String>;
}

/// The system's DNS servers, from /etc/resolv.conf.
pub struct SystemDns;

impl Txt for SystemDns {
    fn txt(&self, name: &str) -> Vec<String> {
        let servers: Vec<SocketAddr> = std::fs::read_to_string("/etc/resolv.conf")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver"))
            .filter_map(|a| a.trim().split('%').next()?.parse::<std::net::IpAddr>().ok())
            .map(|ip| SocketAddr::new(ip, 53))
            .collect();
        for s in servers.iter().take(3) {
            if let Ok(v) = txt_query(*s, name) {
                return v;
            }
        }
        vec![]
    }
}

fn dns_query(name: &str, id: u16) -> Result<Vec<u8>> {
    dns_query_type(name, id, 16)
}

fn dns_query_type(name: &str, id: u16, qtype: u16) -> Result<Vec<u8>> {
    let mut q = Vec::with_capacity(32 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in name.trim_end_matches('.').split('.') {
        anyhow::ensure!(!label.is_empty() && label.len() < 64, "bad domain");
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&[0, 1]); // IN
    Ok(q)
}

/// One SRV record (RFC 2782).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Srv {
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    pub target: String,
}

/// A domain name at `i`, following compression pointers; and the index
/// after it.
fn read_name(b: &[u8], mut i: usize) -> Result<(String, usize)> {
    let (mut labels, mut end, mut jumps) = (Vec::new(), None, 0);
    loop {
        let l = *b.get(i).context("short answer")? as usize;
        if l == 0 {
            return Ok((labels.join("."), end.unwrap_or(i + 1)));
        }
        if l & 0xc0 == 0xc0 {
            let p = ((l & 0x3f) << 8) | *b.get(i + 1).context("short answer")? as usize;
            end.get_or_insert(i + 2);
            jumps += 1;
            anyhow::ensure!(jumps < 32, "bad name");
            i = p;
            continue;
        }
        let label = b.get(i + 1..i + 1 + l).context("short answer")?;
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        i += 1 + l;
    }
}

/// The SRV records in a DNS answer with the given id, best first
/// (lowest priority, then highest weight).
pub fn parse_srv_answer(b: &[u8], id: u16) -> Result<Vec<Srv>> {
    anyhow::ensure!(
        b.len() >= 12 && b[0..2] == id.to_be_bytes(),
        "not our answer"
    );
    let (qd, an) = (
        u16::from_be_bytes([b[4], b[5]]) as usize,
        u16::from_be_bytes([b[6], b[7]]) as usize,
    );
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(b, i)? + 4;
    }
    let mut out = vec![];
    for _ in 0..an {
        i = skip_name(b, i)?;
        let h = b.get(i..i + 10).context("short answer")?;
        let (ty, len) = (
            u16::from_be_bytes([h[0], h[1]]),
            u16::from_be_bytes([h[8], h[9]]) as usize,
        );
        i += 10;
        let rd = b.get(i..i + len).context("short answer")?;
        if ty == 33 && rd.len() >= 7 {
            let (target, _) = read_name(b, i + 6)?;
            if !target.is_empty() {
                out.push(Srv {
                    priority: u16::from_be_bytes([rd[0], rd[1]]),
                    weight: u16::from_be_bytes([rd[2], rd[3]]),
                    port: u16::from_be_bytes([rd[4], rd[5]]),
                    target,
                });
            }
        }
        i += len;
    }
    out.sort_by(|a, b| a.priority.cmp(&b.priority).then(b.weight.cmp(&a.weight)));
    Ok(out)
}

/// SRV records for `name` (such as `_blastfurnace._tcp.example.com`) from
/// the system's DNS servers, best first; none on any failure.
pub fn srv_lookup(name: &str) -> Vec<Srv> {
    for s in system_dns_servers().iter().take(3) {
        let id: u16 = rand::random();
        let Ok(q) = dns_query_type(name, id, 33) else {
            return vec![];
        };
        let Ok(sock) = UdpSocket::bind(if s.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }) else {
            continue;
        };
        let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
        if sock.send_to(&q, s).is_err() {
            continue;
        }
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from != *s {
                continue;
            }
            if let Ok(v) = parse_srv_answer(&buf[..n], id) {
                return v;
            }
            break;
        }
    }
    vec![]
}

fn system_dns_servers() -> Vec<SocketAddr> {
    std::fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|a| a.trim().split('%').next()?.parse::<std::net::IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .collect()
}

fn skip_name(b: &[u8], mut i: usize) -> Result<usize> {
    loop {
        let l = *b.get(i).context("short answer")? as usize;
        if l == 0 {
            return Ok(i + 1);
        }
        if l & 0xc0 == 0xc0 {
            return Ok(i + 2);
        }
        i += 1 + l;
    }
}

/// The TXT strings in a DNS answer with the given id.
pub fn parse_txt_answer(b: &[u8], id: u16) -> Result<(Vec<String>, bool)> {
    anyhow::ensure!(
        b.len() >= 12 && b[0..2] == id.to_be_bytes(),
        "not our answer"
    );
    let truncated = b[2] & 0x02 != 0;
    let (qd, an) = (
        u16::from_be_bytes([b[4], b[5]]) as usize,
        u16::from_be_bytes([b[6], b[7]]) as usize,
    );
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(b, i)? + 4;
    }
    let mut out = vec![];
    for _ in 0..an {
        i = skip_name(b, i)?;
        let h = b.get(i..i + 10).context("short answer")?;
        let (ty, len) = (
            u16::from_be_bytes([h[0], h[1]]),
            u16::from_be_bytes([h[8], h[9]]) as usize,
        );
        i += 10;
        let rdata = b.get(i..i + len).context("short answer")?;
        if ty == 16 {
            // One record may be split into several strings: join them.
            let (mut j, mut s) = (0, Vec::new());
            while j < rdata.len() {
                let l = rdata[j] as usize;
                s.extend_from_slice(rdata.get(j + 1..j + 1 + l).context("bad TXT")?);
                j += 1 + l;
            }
            out.push(String::from_utf8_lossy(&s).into_owned());
        }
        i += len;
    }
    Ok((out, truncated))
}

fn txt_query(server: SocketAddr, name: &str) -> Result<Vec<String>> {
    let id: u16 = rand::random();
    let q = dns_query(name, id)?;
    let sock = UdpSocket::bind(if server.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    sock.send_to(&q, server)?;
    let mut buf = [0u8; 4096];
    loop {
        let (n, from) = sock.recv_from(&mut buf)?;
        if from != server {
            continue;
        }
        let (v, truncated) = parse_txt_answer(&buf[..n], id)?;
        if !truncated {
            return Ok(v);
        }
        // Too big for UDP: ask again over TCP.
        use std::io::{Read, Write};
        let mut t = std::net::TcpStream::connect_timeout(&server, Duration::from_secs(3))?;
        t.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut m = (q.len() as u16).to_be_bytes().to_vec();
        m.extend_from_slice(&q);
        t.write_all(&m)?;
        let mut len = [0u8; 2];
        t.read_exact(&mut len)?;
        let mut a = vec![0u8; u16::from_be_bytes(len) as usize];
        t.read_exact(&mut a)?;
        return Ok(parse_txt_answer(&a, id)?.0);
    }
}

/// The port servers listen on unless told otherwise.
pub const DEFAULT_PORT: u16 = 8640;

/// Servers announced on the local network (Bonjour, mDNS), listened for
/// for `wait`.
pub fn local_servers(wait: Duration) -> Vec<Found> {
    let Ok(mdns) = mdns_sd::ServiceDaemon::new() else {
        return vec![];
    };
    let Ok(rx) = mdns.browse("_blastfurnace._tcp.local.") else {
        return vec![];
    };
    let end = std::time::Instant::now() + wait;
    let mut urls: Vec<(String, String)> = vec![];
    while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => {
                if let Some(url) = info.get_property_val_str("url") {
                    if (url.starts_with("https://") || url.starts_with("http://"))
                        && !urls.iter().any(|(u, _)| u == url)
                    {
                        urls.push((
                            url.to_string(),
                            info.get_property_val_str("name")
                                .unwrap_or_default()
                                .to_string(),
                        ));
                    }
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = mdns.shutdown();
    let h = http();
    urls.into_iter()
        .take(16)
        .filter_map(|(url, name)| {
            let (wk, rec) = probe(&h, &url)?;
            Some(Found {
                name: wk["server"].as_str().map(str::to_string).unwrap_or(name),
                url: url.trim_end_matches('/').to_string(),
                company: rec.map(|r| r.id),
                software: wk["software"].as_str().map(str::to_string),
                how: "local",
                verified: false,
                note: Some("announced on your local network".into()),
            })
        })
        .collect()
}

fn tailscale_cli() -> Option<std::path::PathBuf> {
    let mut places: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("tailscale"))
                .collect()
        })
        .unwrap_or_default();
    // Lower case: as `Tailscale`, without a terminal, the binary starts the app.
    places.push("/Applications/Tailscale.app/Contents/MacOS/tailscale".into());
    places.into_iter().find(|p| p.is_file())
}

/// Machines on your Tailscale network that answer as Blastfurnace servers
/// on the default port (asked in parallel; none where Tailscale's command
/// line isn't available, as on iOS).
pub fn tailnet_servers() -> Vec<Found> {
    let Some(cli) = tailscale_cli() else {
        return vec![];
    };
    let Some(out) = run_briefly(std::process::Command::new(cli).args(["status", "--json"])) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return vec![];
    };
    let mut names: Vec<String> = v["Peer"]
        .as_object()
        .map(|m| {
            m.values()
                .filter(|p| p["Online"].as_bool().unwrap_or(false))
                .filter_map(|p| {
                    p["DNSName"]
                        .as_str()
                        .map(|d| d.trim_end_matches('.').to_string())
                })
                .filter(|d| !d.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if let Some(me) = v["Self"]["DNSName"].as_str() {
        names.push(me.trim_end_matches('.').to_string());
    }
    names.truncate(64);
    let handles: Vec<_> = names
        .into_iter()
        .map(|dns| {
            std::thread::spawn(move || {
                let h = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(3))
                    .build()
                    .ok()?;
                let url = format!("https://{dns}:{DEFAULT_PORT}");
                let (wk, rec) = probe(&h, &url)?;
                Some(Found {
                    name: wk["server"].as_str().unwrap_or_default().to_string(),
                    url,
                    company: rec.map(|r| r.id),
                    software: wk["software"].as_str().map(str::to_string),
                    how: "tailnet",
                    verified: false,
                    note: Some("on your Tailscale network".into()),
                })
            })
        })
        .collect();
    handles
        .into_iter()
        .filter_map(|h| h.join().ok().flatten())
        .collect()
}

/// Runs a command for up to 5 seconds.
fn run_briefly(cmd: &mut std::process::Command) -> Option<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Read while it runs, so a large answer can't fill the pipe and stall it.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = std::io::Read::read_to_end(&mut stdout, &mut v);
        v
    });
    let end = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().ok()? {
            break s;
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Some(std::process::Output {
        status,
        stdout: reader.join().ok()?,
        stderr: vec![],
    })
}

/// Local and tailnet servers, at once.
fn nearby() -> Vec<Found> {
    let t = std::thread::spawn(tailnet_servers);
    let mut v = local_servers(Duration::from_millis(1500));
    for f in t.join().unwrap_or_default() {
        if !v.iter().any(|x| x.url == f.url) {
            v.push(f);
        }
    }
    v
}

fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent(concat!("blastfurnace/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

/// A server's well-known document and signed company record, if it is one.
pub(crate) fn probe(
    h: &reqwest::blocking::Client,
    url: &str,
) -> Option<(Value, Option<CompanyRecord>)> {
    let url = url.trim_end_matches('/');
    let wk: Value = h
        .get(format!("{url}/.well-known/blastfurnace"))
        .send()
        .ok()?
        .json()
        .ok()?;
    if wk["protocol"] != "blastfurnace" {
        return None;
    }
    let rec = h
        .get(format!("{url}/v1/company"))
        .send()
        .ok()
        .and_then(|r| r.json::<Value>().ok())
        .and_then(|v| serde_json::from_value::<CompanyRecord>(v["record"].clone()).ok())
        .filter(|r| r.verify(blastfurnace_proto::now_ms()).is_ok());
    Some((wk, rec))
}

/// The company ids and addresses a domain's `_blastfurnace` TXT records give.
fn dns_ids(dns: &dyn Txt, domain: &str) -> Vec<(String, Vec<String>)> {
    dns.txt(&format!("_blastfurnace.{domain}"))
        .iter()
        .filter_map(|t| dht::parse_dns(t))
        .collect()
}

fn by_domain(dns: &dyn Txt, domain: &str, scheme: &str) -> Vec<Found> {
    let h = http();
    let ids = dns_ids(dns, domain);
    let mut urls: Vec<(String, bool)> = ids
        .iter()
        .flat_map(|(_, u)| u.iter().map(|u| (u.clone(), true)))
        .collect();
    for prefix in ["", "blastfurnace.", "smithy."] {
        urls.push((format!("{scheme}://{prefix}{domain}"), false));
        if !domain.contains(':') {
            urls.push((format!("{scheme}://{prefix}{domain}:{DEFAULT_PORT}"), false));
        }
    }
    let mut seen = HashSet::new();
    let mut out = vec![];
    for (url, from_dns) in urls {
        let url = url.trim_end_matches('/').to_string();
        if !seen.insert(url.clone()) {
            continue;
        }
        let Some((wk, rec)) = probe(&h, &url) else {
            continue;
        };
        let company = rec.as_ref().map(|r| r.id.clone());
        let verified = company
            .as_ref()
            .is_some_and(|c| ids.iter().any(|(id, _)| id == c));
        let note = if verified {
            None
        } else if !ids.is_empty() {
            Some(format!(
                "{domain}'s DNS names a different company than this server's own record"
            ))
        } else {
            Some(format!(
                "{domain} has no _blastfurnace DNS record vouching for this server"
            ))
        };
        out.push(Found {
            name: wk["server"]
                .as_str()
                .map(str::to_string)
                .or_else(|| rec.as_ref().map(|r| r.name.clone()))
                .unwrap_or_default(),
            url,
            company,
            software: wk["software"].as_str().map(str::to_string),
            how: if from_dns { "dns" } else { "well_known" },
            verified,
            note,
        });
    }
    out
}

fn ask(h: &reqwest::blocking::Client, url: &str, req: Request) -> Option<Reply> {
    h.post(format!("{}/v1/dht", url.trim_end_matches('/')))
        .json(&Message { from: None, req })
        .send()
        .ok()
        .filter(|r| r.status().is_success())?
        .json()
        .ok()
}

/// The host of an address, and its parent domains (`a.b.example.com`,
/// `b.example.com`, `example.com`).
fn domains_of(url: &str) -> Vec<String> {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let parts: Vec<&str> = host.split('.').collect();
    (0..parts.len().saturating_sub(1))
        .map(|i| parts[i..].join("."))
        .collect()
}

fn by_name(dns: &dyn Txt, name: &str, seeds: &[String]) -> Vec<Found> {
    let target = dht::name_key(name);
    let h = http();
    let mut queue: Vec<String> = seeds.to_vec();
    let mut asked = HashSet::new();
    let mut records: Vec<CompanyRecord> = vec![];
    // Breadth-first over the closer nodes each one names, up to 24 asks.
    while let Some(url) = queue.pop() {
        if asked.len() >= 24 || !asked.insert(url.trim_end_matches('/').to_string()) {
            continue;
        }
        let Some(r) = ask(
            &h,
            &url,
            Request::FindName {
                target: target.clone(),
            },
        ) else {
            continue;
        };
        for rec in r.records {
            if rec.verify(blastfurnace_proto::now_ms()).is_ok()
                && dht::name_key(&rec.name) == target
                && !records.iter().any(|x| x.id == rec.id)
            {
                records.push(rec);
            }
        }
        let closer: Vec<Contact> = r.closer;
        queue.splice(0..0, closer.into_iter().map(|c| c.url));
    }
    records
        .into_iter()
        .map(|r| {
            let url = r.endpoints[0].trim_end_matches('/').to_string();
            let vouched = domains_of(&url)
                .iter()
                .find(|d| dns_ids(dns, d).iter().any(|(id, _)| *id == r.id))
                .cloned();
            Found {
                name: r.name.clone(),
                url,
                company: Some(r.id.clone()),
                software: None,
                how: "dht_name",
                verified: vouched.is_some(),
                note: Some(match vouched {
                    Some(d) => format!("{d}'s DNS confirms this company"),
                    None => "anyone can claim a name: check the address with your team".into(),
                }),
            }
        })
        .collect()
}

/// Finds servers for `query` (a domain, an address or a company name).
/// `via` and `known` are servers to start a name search from.
pub fn find(dns: &dyn Txt, query: &str, via: &[String], known: &[String]) -> Vec<Found> {
    find_with_hub(dns, query, via, known, None)
}

/// Asks an optional hub's directory (spec §16.3) for a domain or a name:
/// `hub` is its address and the key the caller pinned for it. The answer
/// must be signed by that key, and every profile by its own server's
/// federation key; a hub's word is still only a hint, so these are listed
/// after everything DNS, well-known documents and the discovery table
/// found, and called verified only when the domain's DNS names the company.
pub fn by_hub(dns: &dyn Txt, hub: (&str, &str), query: &str) -> Vec<Found> {
    use blastfurnace_proto::hub as wire;
    let Ok(key) = blastfurnace_proto::PublicDeviceKey::from_b64(hub.1) else {
        return vec![];
    };
    let q = query.trim().trim_end_matches('.').to_ascii_lowercase();
    let is_domain = blastfurnace_proto::federation::valid_domain(&q);
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let enc: String = query
        .trim()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let url = format!(
        "{}{}/directory?{}={}&nonce={nonce}",
        hub.0.trim_end_matches('/'),
        wire::PREFIX,
        if is_domain { "domain" } else { "name" },
        if is_domain { q.clone() } else { enc }
    );
    let Some(v) = http()
        .get(url)
        .send()
        .ok()
        .filter(|r| r.status().is_success())
        .and_then(|r| r.json::<Value>().ok())
    else {
        return vec![];
    };
    let Ok(body) = wire::open_answer(&key, &nonce, &v, blastfurnace_proto::now_ms()) else {
        return vec![];
    };
    let want = dht::normalize_name(query);
    let mut out = vec![];
    for hit in body["results"].as_array().cloned().unwrap_or_default() {
        let Ok(p) = serde_json::from_value::<wire::Profile>(hit["profile"].clone()) else {
            continue;
        };
        if p.verify(blastfurnace_proto::now_ms()).is_err()
            || (is_domain && p.domain != q)
            || (!is_domain && dht::normalize_name(&p.name) != want)
        {
            continue;
        }
        let company = p.company();
        let vouched = company
            .as_ref()
            .is_some_and(|c| dns_ids(dns, &p.domain).iter().any(|(id, _)| id == c));
        let hub_verified = hit["verified"].as_bool().unwrap_or(false);
        out.push(Found {
            name: p.name.clone(),
            url: p.base_url(),
            company,
            software: None,
            how: "hub",
            verified: vouched,
            note: Some(if hub_verified {
                format!("found through the hub, which checked {}'s DNS", p.domain)
            } else {
                "found through the hub; anyone can list a name: check the address with your team"
                    .into()
            }),
        });
    }
    out
}

/// [`find`], then an optional hub's directory last.
pub fn find_with_hub(
    dns: &dyn Txt,
    query: &str,
    via: &[String],
    known: &[String],
    hub: Option<(&str, &str)>,
) -> Vec<Found> {
    let q = query.trim();
    if q.is_empty() {
        return nearby();
    }
    let mut out = if let Some(rest) = q
        .strip_prefix("https://")
        .or_else(|| q.strip_prefix("http://"))
    {
        // An address: that server, checked against its domain's DNS.
        let scheme = if q.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let host = rest.split('/').next().unwrap_or(rest);
        let url = format!("{scheme}://{host}");
        let h = http();
        match probe(&h, &url) {
            Some((wk, rec)) => {
                let company = rec.as_ref().map(|r| r.id.clone());
                let vouched = company.as_ref().and_then(|c| {
                    domains_of(&url)
                        .into_iter()
                        .find(|d| dns_ids(dns, d).iter().any(|(id, _)| id == c))
                });
                vec![Found {
                    name: wk["server"].as_str().unwrap_or_default().to_string(),
                    url,
                    company,
                    software: wk["software"].as_str().map(str::to_string),
                    how: "well_known",
                    verified: vouched.is_some(),
                    note: None,
                }]
            }
            None => vec![],
        }
    } else if q.contains('.') && !q.contains(char::is_whitespace) {
        let domain = q.trim_end_matches('.').to_ascii_lowercase();
        let scheme = if domain.starts_with("localhost") || domain.starts_with("127.") {
            "http"
        } else {
            "https"
        };
        by_domain(dns, &domain, scheme)
    } else {
        let mut seeds: Vec<String> = via.to_vec();
        seeds.extend(known.iter().cloned());
        if let Ok(env) = std::env::var("BLASTFURNACE_SEEDS") {
            seeds.extend(
                env.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            );
        }
        let mut found = by_name(dns, q, &seeds);
        // Nearby servers whose name matches too.
        let want = dht::normalize_name(q);
        for f in nearby() {
            let have = dht::normalize_name(&f.name);
            let host = f
                .url
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split(['.', ':'])
                .next()
                .unwrap_or("")
                .to_lowercase();
            if (!want.is_empty() && (have.contains(&want) || host == want))
                && !found.iter().any(|x| x.url == f.url)
            {
                found.push(f);
            }
        }
        found
    };
    if let Some(h) = hub.filter(|_| !q.is_empty()) {
        for f in by_hub(dns, h, q) {
            if !out.iter().any(|x| x.url == f.url) {
                out.push(f);
            }
        }
    }
    // Verified first, then DNS, well-known, name, and the hub last.
    out.sort_by_key(|f| {
        (
            !f.verified,
            match f.how {
                "dns" => 0,
                "well_known" => 1,
                "tailnet" => 2,
                "local" => 3,
                "hub" => 5,
                _ => 4,
            },
        )
    });
    out
}

/// The `find_server` action.
pub fn action(r: &Value, known: &[String]) -> Result<Value> {
    let q = r["query"].as_str().unwrap_or("");
    // A repository asked for as one: say why when it names no server.
    if let Some(p) = r["path"].as_str() {
        return Ok(json!([crate::git_server::from_checkout(p)?]));
    }
    if let Some(t) = r["repo"].as_str() {
        let repo = crate::git_server::parse(t)
            .context("invalid: repo is a Git address such as https://git.example.com/team/app")?;
        return Ok(json!([crate::git_server::from_repo(&repo)?]));
    }
    let via: Vec<String> = r["via"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let hub = match (r["hub"]["url"].as_str(), r["hub"]["key"].as_str()) {
        (Some(u), Some(k)) => Some((u, k)),
        (None, None) => None,
        _ => anyhow::bail!("invalid: hub is {{url, key}}"),
    };
    let repo = crate::git_server::parse(q);
    // An https address with a path may be a page of a server as well.
    let mut out = match &repo {
        Some(_) if !q.trim().starts_with("http") => vec![],
        _ => find_with_hub(&SystemDns, q, &via, known, hub),
    };
    if let Some(f) = repo.and_then(|x| crate::git_server::from_repo(&x).ok()) {
        if !out.iter().any(|x| x.url == f.url) {
            out.push(f);
        }
    }
    Ok(json!(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_srv_answers() {
        let q = dns_query_type("_blastfurnace._tcp.example.com", 0x4242, 33).unwrap();
        assert_eq!(&q[q.len() - 4..], &[0, 33, 0, 1]);
        let mut a = q.clone();
        a[2] |= 0x80;
        a[7] = 2; // two answers
        let rr = |prio: u16, weight: u16, port: u16, target: &[u8]| {
            let mut r = vec![0xc0, 12, 0, 33, 0, 1, 0, 0, 0, 60];
            let mut rd = vec![];
            rd.extend_from_slice(&prio.to_be_bytes());
            rd.extend_from_slice(&weight.to_be_bytes());
            rd.extend_from_slice(&port.to_be_bytes());
            rd.extend_from_slice(target);
            r.extend_from_slice(&(rd.len() as u16).to_be_bytes());
            r.extend_from_slice(&rd);
            r
        };
        a.extend(rr(20, 0, 8640, b"\x06backup\x07example\x03com\x00"));
        // The second target ends in a pointer to "example.com" in the question.
        let off = 12 + 1 + "_blastfurnace".len() + 1 + "_tcp".len();
        a.extend(rr(
            10,
            5,
            443,
            &[4, b'f', b'u', b'r', b'n', 0xc0, off as u8],
        ));
        let v = parse_srv_answer(&a, 0x4242).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].target.as_str(), v[0].port), ("furn.example.com", 443));
        assert_eq!(
            (v[1].target.as_str(), v[1].port),
            ("backup.example.com", 8640)
        );
        assert!(parse_srv_answer(&a, 0x1111).is_err());
    }

    #[test]
    fn reads_txt_answers() {
        // An answer for _blastfurnace.example.com with one TXT split in two.
        let q = dns_query("_blastfurnace.example.com", 0x1234).unwrap();
        let mut a = q.clone();
        a[2] = 0x81;
        a[3] = 0x80;
        a[7] = 1; // one answer
        let txt = ["v=blastfurnace1 id=c_ab", " url=https://x.example.com"];
        let mut rdata = vec![];
        for t in txt {
            rdata.push(t.len() as u8);
            rdata.extend_from_slice(t.as_bytes());
        }
        a.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60]);
        a.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        a.extend_from_slice(&rdata);
        let (v, truncated) = parse_txt_answer(&a, 0x1234).unwrap();
        assert!(!truncated);
        assert_eq!(v, ["v=blastfurnace1 id=c_ab url=https://x.example.com"]);
        assert_eq!(
            dht::parse_dns(&v[0]),
            Some((
                "c_ab".to_string(),
                vec!["https://x.example.com".to_string()]
            ))
        );
        assert!(parse_txt_answer(&a, 0x9999).is_err());
        assert_eq!(
            domains_of("https://a.b.example.com:8443/x"),
            ["a.b.example.com", "b.example.com", "example.com"]
        );
    }
}
