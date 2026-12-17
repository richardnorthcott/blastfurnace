// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Just enough of a WebSocket client (RFC 6455) for Slack's Socket Mode
//! and Nostr relays (Flux): text frames in, masked text frames out, pings
//! answered, close honoured. `wss://` only, except `ws://127.0.0.1` in
//! debug builds for tests (and, for Flux, `ws://` to this machine).
//! [`Ws::recv`] is cancel-safe, so it can sit in a `select!`.

use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use rand::RngCore;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The largest message accepted (Slack's are far smaller).
const MAX: usize = 16 * 1024 * 1024;

pub struct Ws {
    io: Box<dyn Io>,
    buf: Vec<u8>,
    /// A fragmented message so far, kept here so `recv` is cancel-safe.
    msg: Vec<u8>,
    text: bool,
}

fn tls() -> Result<Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    Ok(Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_platform_verifier()?
            .with_no_client_auth(),
    ))
}

pub async fn connect(url: &str) -> Result<Ws> {
    open(url, false).await
}

/// `ws://localhost`, `ws://127.0.0.1` or `ws://[::1]`: a relay beside us.
pub fn loopback(url: &str) -> bool {
    let rest = url.strip_prefix("ws://").unwrap_or("");
    [
        "localhost:",
        "localhost/",
        "127.0.0.1:",
        "127.0.0.1/",
        "[::1]:",
        "[::1]/",
    ]
    .iter()
    .any(|p| rest.starts_with(p))
        || matches!(rest, "localhost" | "127.0.0.1" | "[::1]")
}

/// Connects; `plain_loopback` also allows `ws://` to this machine (a relay
/// running beside the server, as a Flux node does).
pub async fn open(url: &str, plain_loopback: bool) -> Result<Ws> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        ensure!(
            (cfg!(debug_assertions) && r.starts_with("127.0.0.1:"))
                || (plain_loopback && loopback(url)),
            "needs a wss:// address"
        );
        (false, r)
    } else {
        bail!("needs a wss:// address");
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().context("bad port")?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    ensure!(
        !host.is_empty() && !host.contains(['@', ' ']),
        "odd Socket Mode address"
    );
    let tcp = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    .context("the socket didn't answer")??;
    let io: Box<dyn Io> = if secure {
        let name = rustls::pki_types::ServerName::try_from(host.to_string())?;
        let s = tokio_rustls::TlsConnector::from(tls()?)
            .connect(name, tcp)
            .await?;
        Box::new(s)
    } else {
        Box::new(tcp)
    };
    let mut ws = Ws {
        io,
        buf: vec![],
        msg: vec![],
        text: false,
    };
    let mut key = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut key);
    let key = base64::engine::general_purpose::STANDARD.encode(key);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: Blastfurnace\r\n\r\n"
    );
    ws.io.write_all(req.as_bytes()).await?;
    // The answer's head; anything after it is the first frames.
    loop {
        if let Some(i) = ws.buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&ws.buf[..i]).to_string();
            ws.buf.drain(..i + 4);
            let status = head.lines().next().unwrap_or("");
            ensure!(
                status.split_whitespace().nth(1) == Some("101"),
                "the socket refused: {status}"
            );
            return Ok(ws);
        }
        ensure!(ws.buf.len() < 16 * 1024, "the socket answered oddly");
        ws.fill().await?;
    }
}

impl Ws {
    async fn fill(&mut self) -> Result<()> {
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk).await?;
        ensure!(n > 0, "the socket closed");
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    async fn need(&mut self, n: usize) -> Result<()> {
        while self.buf.len() < n {
            self.fill().await?;
        }
        Ok(())
    }

    /// One frame: (fin, opcode, payload).
    async fn frame(&mut self) -> Result<(bool, u8, Vec<u8>)> {
        self.need(2).await?;
        let (b0, b1) = (self.buf[0], self.buf[1]);
        let masked = b1 & 0x80 != 0;
        let mut len = (b1 & 0x7f) as usize;
        let mut at = 2;
        if len == 126 {
            self.need(4).await?;
            len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            at = 4;
        } else if len == 127 {
            self.need(10).await?;
            let mut b = [0u8; 8];
            b.copy_from_slice(&self.buf[2..10]);
            len = usize::try_from(u64::from_be_bytes(b)).unwrap_or(usize::MAX);
            at = 10;
        }
        ensure!(len <= MAX, "a socket message was too large");
        let mask_at = at;
        if masked {
            at += 4;
        }
        self.need(at + len).await?;
        let mut payload = self.buf[at..at + len].to_vec();
        if masked {
            let m = [
                self.buf[mask_at],
                self.buf[mask_at + 1],
                self.buf[mask_at + 2],
                self.buf[mask_at + 3],
            ];
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        self.buf.drain(..at + len);
        Ok((b0 & 0x80 != 0, b0 & 0x0f, payload))
    }

    /// The next text message; `None` when the other side closed.
    pub async fn recv(&mut self) -> Result<Option<String>> {
        loop {
            let (fin, op, payload) = self.frame().await?;
            match op {
                0x0..=0x2 => {
                    if op == 0x1 {
                        self.text = true;
                    }
                    ensure!(
                        self.msg.len() + payload.len() <= MAX,
                        "a socket message was too large"
                    );
                    self.msg.extend_from_slice(&payload);
                    if fin {
                        let msg = std::mem::take(&mut self.msg);
                        if std::mem::take(&mut self.text) {
                            return Ok(Some(String::from_utf8(msg)?));
                        }
                    }
                }
                0x8 => {
                    let _ = self.send(0x8, &payload).await;
                    return Ok(None);
                }
                0x9 => self.send(0xA, &payload).await?,
                _ => {}
            }
        }
    }

    pub async fn send_text(&mut self, text: &str) -> Result<()> {
        self.send(0x1, text.as_bytes()).await
    }

    async fn send(&mut self, op: u8, payload: &[u8]) -> Result<()> {
        let mut f = vec![0x80 | op];
        let n = payload.len();
        if n < 126 {
            f.push(0x80 | n as u8);
        } else if n <= u16::MAX as usize {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
        let mut m = [0u8; 4];
        rand::rngs::OsRng.fill_bytes(&mut m);
        f.extend_from_slice(&m);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ m[i % 4]));
        self.io.write_all(&f).await?;
        self.io.flush().await?;
        Ok(())
    }

    pub async fn close(&mut self) {
        let _ = self.send(0x8, &1000u16.to_be_bytes()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server frame: unmasked.
    fn frame(op: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![0x80 | op];
        if payload.len() < 126 {
            f.push(payload.len() as u8);
        } else {
            f.push(126);
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(payload);
        f
    }

    #[tokio::test]
    async fn talks_to_a_socket() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut head = vec![];
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                s.read_exact(&mut b).await.unwrap();
                head.push(b[0]);
            }
            let head = String::from_utf8(head).unwrap();
            assert!(head.starts_with("GET /link/?ticket=1 HTTP/1.1"), "{head}");
            assert!(head.contains("Sec-WebSocket-Key: "));
            let mut out = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n".to_vec();
            out.extend(frame(0x1, br#"{"type":"hello"}"#));
            out.extend(frame(0x9, b"hi"));
            let long = format!(r#"{{"envelope_id":"e1","pad":"{}"}}"#, "x".repeat(300));
            out.extend(frame(0x1, long.as_bytes()));
            s.write_all(&out).await.unwrap();
            // A pong, then the client's masked ack.
            let mut got = vec![];
            for _ in 0..2 {
                let mut h = [0u8; 2];
                s.read_exact(&mut h).await.unwrap();
                assert_eq!(h[1] & 0x80, 0x80, "client frames are masked");
                let len = (h[1] & 0x7f) as usize;
                let mut m = [0u8; 4];
                s.read_exact(&mut m).await.unwrap();
                let mut p = vec![0u8; len];
                s.read_exact(&mut p).await.unwrap();
                for (i, b) in p.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
                got.push((h[0] & 0x0f, String::from_utf8(p).unwrap()));
            }
            s.write_all(&frame(0x8, &[])).await.unwrap();
            got
        });
        let mut ws = connect(&format!("ws://{addr}/link/?ticket=1"))
            .await
            .unwrap();
        assert_eq!(ws.recv().await.unwrap().unwrap(), r#"{"type":"hello"}"#);
        let env = ws.recv().await.unwrap().unwrap();
        assert!(env.starts_with(r#"{"envelope_id":"e1""#));
        ws.send_text(r#"{"envelope_id":"e1"}"#).await.unwrap();
        assert_eq!(ws.recv().await.unwrap(), None);
        let got = server.await.unwrap();
        assert_eq!(got[0], (0xA, "hi".to_string()));
        assert_eq!(got[1], (0x1, r#"{"envelope_id":"e1"}"#.to_string()));
        assert!(connect("http://example.com/").await.is_err());
        assert!(connect("ws://example.com/").await.is_err());
    }
}
