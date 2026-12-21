// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A host filter for `network: "ai_only"` or named hosts: an HTTP CONNECT
//! proxy on 127.0.0.1 that opens tunnels only to the allowed hosts. The
//! sandbox lets the agent connect to this port and nothing else, so a
//! program that ignores the proxy setting reaches nothing (it fails
//! closed). Name lookups happen here, outside the sandbox.

use anyhow::Result;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The most a request's head may be.
const MAX_HEAD: usize = 8192;

pub struct Proxy {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    /// Listens on a free port; `hosts` are names, or `*.example.com` for
    /// any name under it, optionally with `:port` (443 otherwise).
    pub fn start(hosts: Vec<String>) -> Result<Self> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        let port = l.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let hosts = Arc::new(hosts);
        std::thread::spawn(move || {
            for conn in l.incoming() {
                if s2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let hosts = hosts.clone();
                std::thread::spawn(move || {
                    let _ = serve(conn, &hosts);
                });
            }
        });
        Ok(Self { port, stop })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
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

fn serve(mut c: TcpStream, hosts: &[String]) -> Result<()> {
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
    let ok = target
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h.trim_matches(['[', ']']), p.parse::<u16>().ok()?)))
        .filter(|(h, p)| method == "CONNECT" && allowed(hosts, h, *p));
    let Some((host, port)) = ok else {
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
