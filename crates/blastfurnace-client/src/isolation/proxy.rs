// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A host filter for `network: "ai_only"` or named hosts: an HTTP CONNECT
//! proxy on 127.0.0.1 that opens tunnels only to the allowed hosts. The
//! sandbox lets the agent connect to this port and nothing else, so a
//! program that ignores the proxy setting reaches nothing (it fails
//! closed). Name lookups happen here, outside the sandbox.
//!
//! The same port can answer for the run itself ([`Relay`]): the MCP servers
//! granted to its agent are reached this way, since it can reach no other.

use anyhow::Result;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most a request's head may be.
const MAX_HEAD: usize = 8192;

/// A request to the port itself, not to a host through it.
pub struct Asked {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Asked {
    /// A header by its name in small letters.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The answer to one.
pub struct Told {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Told {
    pub fn plain(status: u16) -> Self {
        Told {
            status,
            headers: vec![],
            body: vec![],
        }
    }
}

type Answer = dyn Fn(&Asked) -> Option<Told> + Send + Sync;

/// What answers requests to the port itself; `None` for an address it
/// doesn't know.
#[derive(Clone)]
pub struct Relay {
    max_body: usize,
    answer: Arc<Answer>,
}

impl Relay {
    pub fn new(
        max_body: usize,
        answer: impl Fn(&Asked) -> Option<Told> + Send + Sync + 'static,
    ) -> Self {
        Relay {
            max_body,
            answer: Arc::new(answer),
        }
    }
}

type Slot = Arc<Mutex<Option<Relay>>>;

pub struct Proxy {
    relay: Slot,
    port: u16,
    stop: Arc<AtomicBool>,
    refused: Refused,
}

/// Hosts the agent asked for and may not reach, each once.
type Refused = Arc<Mutex<Vec<String>>>;

impl Proxy {
    /// Listens on a free port; `hosts` are names, or `*.example.com` for
    /// any name under it, optionally with `:port` (443 otherwise).
    pub fn start(hosts: Vec<String>) -> Result<Self> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        let port = l.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let hosts = Arc::new(hosts);
        let refused = Refused::default();
        let r2 = refused.clone();
        let relay = Slot::default();
        let slot = relay.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                if s2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let hosts = hosts.clone();
                let refused = r2.clone();
                let slot = slot.clone();
                std::thread::spawn(move || {
                    let _ = serve(conn, &hosts, &refused, &slot, port);
                });
            }
        });
        Ok(Self {
            relay,
            port,
            stop,
            refused,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Has the port answer for the run too, until the proxy is dropped.
    pub fn relay(&self, r: Relay) {
        *self.relay.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    }

    /// The hosts it refused, for whoever wonders why the agent failed.
    pub fn refused(&self) -> Vec<String> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Connections still open have nothing to ask any more.
        *self.relay.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Wake the accept loop so it sees the stop.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Whether `host:port` is allowed.
pub fn allowed(hosts: &[String], host: &str, port: u16) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    hosts.iter().any(|h| {
        let (name, p) = match h.rsplit_once(':') {
            Some((n, p)) => (n, p.parse::<u16>().ok()),
            None => (h.as_str(), None),
        };
        let name = name.to_ascii_lowercase();
        let port_ok = p.map_or(port == 443, |p| p == port);
        let name_ok = match name.strip_prefix("*.") {
            Some(suffix) => host.ends_with(&format!(".{suffix}")),
            None => host == name,
        };
        port_ok && name_ok
    })
}

/// Remembers a refused host. The agent chose the name, so only one that
/// could be a host's is kept, and no more than a few.
fn note(refused: &Refused, target: &str) {
    let host = match target.rsplit_once(':') {
        Some((h, "443")) => h,
        _ => target,
    }
    .to_ascii_lowercase();
    let fine = (1..=100).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    let mut v = refused.lock().unwrap_or_else(|e| e.into_inner());
    if fine && v.len() < 10 && !v.contains(&host) {
        v.push(host);
    }
}

/// The path of a request to the port itself: named alone, or in full by a
/// program that uses the port as its proxy.
fn own_path(target: &str, port: u16) -> Option<&str> {
    if target.starts_with('/') {
        return Some(target);
    }
    let rest = target.strip_prefix("http://")?;
    let (host, _) = rest.split_once('/')?;
    let ours = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
    ours.then(|| &rest[host.len()..])
}

/// A request's body, by its length or in chunks; `None` when it is longer
/// than `max` or isn't as it says.
fn read_body(c: &mut TcpStream, headers: &[(String, String)], max: usize) -> Option<Vec<u8>> {
    let get = |k: &str| {
        headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    let mut out = vec![];
    if let Some(te) = get("transfer-encoding") {
        if !te.eq_ignore_ascii_case("chunked") {
            return None;
        }
        let line = |c: &mut TcpStream| -> Option<String> {
            let (mut l, mut b) = (vec![], [0u8; 1]);
            while !l.ends_with(b"\r\n") {
                if l.len() > 200 || c.read(&mut b).ok()? == 0 {
                    return None;
                }
                l.push(b[0]);
            }
            Some(String::from_utf8_lossy(&l).trim().to_string())
        };
        loop {
            let l = line(c)?;
            let n = usize::from_str_radix(l.split(';').next()?.trim(), 16).ok()?;
            if n == 0 {
                // Trailers, if any, up to the empty line.
                while !line(c)?.is_empty() {}
                return Some(out);
            }
            if n > max - out.len() {
                return None;
            }
            let at = out.len();
            out.resize(at + n, 0);
            c.read_exact(&mut out[at..]).ok()?;
            if !line(c)?.is_empty() {
                return None;
            }
        }
    }
    let n: usize = match get("content-length") {
        Some(n) => n.trim().parse().ok()?,
        None => 0,
    };
    if n > max {
        return None;
    }
    out.resize(n, 0);
    c.read_exact(&mut out).ok()?;
    Some(out)
}

/// Answers one request to the port itself.
fn own(c: &mut TcpStream, head: &str, method: &str, path: &str, r: &Relay) -> Result<()> {
    let headers: Vec<(String, String)> = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    // curl and others wait to be told before they send a longer one.
    if headers
        .iter()
        .any(|(k, v)| k == "expect" && v.eq_ignore_ascii_case("100-continue"))
    {
        c.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let told = match read_body(c, &headers, r.max_body) {
        None => Told::plain(400),
        Some(body) => (r.answer)(&Asked {
            method: method.to_string(),
            path: path.split('?').next().unwrap_or("").to_string(),
            headers,
            body,
        })
        .unwrap_or_else(|| Told::plain(404)),
    };
    let mut out = format!("HTTP/1.1 {} -\r\n", told.status);
    for (k, v) in &told.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        told.body.len()
    ));
    c.write_all(out.as_bytes())?;
    c.write_all(&told.body)?;
    Ok(())
}

fn serve(
    mut c: TcpStream,
    hosts: &[String],
    refused: &Refused,
    relay: &Slot,
    own_port: u16,
) -> Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD || c.read(&mut b)? == 0 {
            return Ok(());
        }
        head.push(b[0]);
    }
    let line = String::from_utf8_lossy(&head);
    let first = line.lines().next().unwrap_or("");
    let mut parts = first.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let r = relay.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let (Some(r), Some(path), true) = (r, own_path(target, own_port), method != "CONNECT") {
        return own(&mut c, &line, method, path, &r);
    }
    let ok = target
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h.trim_matches(['[', ']']), p.parse::<u16>().ok()?)))
        .filter(|(h, p)| method == "CONNECT" && allowed(hosts, h, *p));
    let Some((host, port)) = ok else {
        // Plain HTTP names the whole address.
        note(
            refused,
            match target.strip_prefix("http://") {
                Some(t) => t.split('/').next().unwrap_or(""),
                None => target,
            },
        );
        c.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    };
    let up = match TcpStream::connect((host, port)) {
        Ok(u) => u,
        Err(_) => {
            c.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Ok(());
        }
    };
    c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    c.set_read_timeout(None)?;
    let (mut c2, mut up2) = (c.try_clone()?, up.try_clone()?);
    let mut up = up;
    let t = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c2, &mut up2);
        let _ = up2.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut up, &mut c);
    let _ = c.shutdown(Shutdown::Write);
    let _ = t.join();
    Ok(())
}
