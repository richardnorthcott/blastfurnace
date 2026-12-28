// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! TLS with post-quantum key exchange.
//!
//! rustls with the aws-lc-rs provider: X25519MLKEM768 (hybrid ML-KEM, the
//! same group browsers and Apple's networking stack use) is offered first,
//! so traffic recorded today can't be decrypted by a future quantum
//! computer. `pq_only` refuses clients that can't do it.

use anyhow::{bail, Context, Result};
use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

type Pem = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn read_pem(cert: &Path, key: &Path) -> Result<Pem> {
    let certs = CertificateDer::pem_file_iter(cert)
        .with_context(|| format!("opening {}", cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .context("reading the certificate")?;
    if certs.is_empty() {
        bail!("no certificate in {}", cert.display());
    }
    let key = PrivateKeyDer::from_pem_file(key)
        .with_context(|| format!("reading the private key in {}", key.display()))?;
    Ok((certs, key))
}

/// A certificate that can be swapped while the server runs (one that is
/// renewed, such as Tailscale's).
#[derive(Debug)]
pub struct Reloading {
    current: std::sync::RwLock<Arc<rustls::sign::CertifiedKey>>,
    /// TLS-ALPN-01 answers (RFC 8737) while a certificate is being issued,
    /// by name; only a handshake that asks for `acme-tls/1` gets one.
    challenges:
        std::sync::RwLock<std::collections::HashMap<String, Arc<rustls::sign::CertifiedKey>>>,
}

/// The ALPN name of ACME's TLS challenge (RFC 8737).
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";

/// A certificate and key from PEM text.
pub fn certified_key(chain_pem: &str, key_pem: &str) -> Result<Arc<rustls::sign::CertifiedKey>> {
    let certs = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .context("reading the certificate")?;
    if certs.is_empty() {
        bail!("no certificate");
    }
    let key =
        PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).context("reading the private key")?;
    let signer = aws_lc_rs::sign::any_supported_type(&key).context("unsupported private key")?;
    Ok(Arc::new(rustls::sign::CertifiedKey::new(certs, signer)))
}

impl Reloading {
    fn load(cert: &Path, key: &Path) -> Result<Arc<rustls::sign::CertifiedKey>> {
        let (certs, key) = read_pem(cert, key)?;
        let signer =
            aws_lc_rs::sign::any_supported_type(&key).context("unsupported private key")?;
        Ok(Arc::new(rustls::sign::CertifiedKey::new(certs, signer)))
    }

    /// Starts with a certificate already in memory.
    pub fn new(k: Arc<rustls::sign::CertifiedKey>) -> Arc<Self> {
        Arc::new(Reloading {
            current: std::sync::RwLock::new(k),
            challenges: Default::default(),
        })
    }

    /// The next connection uses `k`.
    pub fn set(&self, k: Arc<rustls::sign::CertifiedKey>) -> Result<()> {
        *self
            .current
            .write()
            .map_err(|_| anyhow::anyhow!("certificate lock"))? = k;
        Ok(())
    }

    /// The certificate served now.
    pub fn current(&self) -> Option<Arc<rustls::sign::CertifiedKey>> {
        self.current.read().ok().map(|k| k.clone())
    }

    /// Answers ACME's TLS challenge for `name` with `k`, or stops (`None`).
    pub fn set_challenge(&self, name: &str, k: Option<Arc<rustls::sign::CertifiedKey>>) {
        if let Ok(mut m) = self.challenges.write() {
            match k {
                Some(k) => {
                    m.insert(name.to_ascii_lowercase(), k);
                }
                None => {
                    m.remove(&name.to_ascii_lowercase());
                }
            }
        }
    }

    /// Reads the files again; the next connection uses them.
    pub fn reload(&self, cert: &Path, key: &Path) -> Result<()> {
        let k = Self::load(cert, key)?;
        *self
            .current
            .write()
            .map_err(|_| anyhow::anyhow!("certificate lock"))? = k;
        Ok(())
    }
}

impl rustls::server::ResolvesServerCert for Reloading {
    fn resolve(
        &self,
        hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let acme = hello
            .alpn()
            .is_some_and(|mut a| a.any(|p| p == ACME_TLS_ALPN));
        if acme {
            // Only the challenge answer, never the real certificate.
            let name = hello.server_name()?.to_ascii_lowercase();
            return self.challenges.read().ok()?.get(&name).cloned();
        }
        self.current.read().ok().map(|k| k.clone())
    }
}

/// Like [`config`], with a certificate that can be reloaded.
pub fn config_reloading(
    cert: &Path,
    key: &Path,
    pq_only: bool,
) -> Result<(Arc<rustls::ServerConfig>, Arc<Reloading>)> {
    let r = Reloading::new(Reloading::load(cert, key)?);
    let mut cfg = builder(pq_only)?.with_cert_resolver(r.clone());
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok((Arc::new(cfg), r))
}

/// For a certificate that ACME keeps (`acme.rs`): reloadable, and
/// answering ACME's TLS challenge.
pub fn config_acme(r: Arc<Reloading>, pq_only: bool) -> Result<Arc<rustls::ServerConfig>> {
    let mut cfg = builder(pq_only)?.with_cert_resolver(r);
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ACME_TLS_ALPN.to_vec()];
    Ok(Arc::new(cfg))
}

pub fn config(cert: &Path, key: &Path, pq_only: bool) -> Result<Arc<rustls::ServerConfig>> {
    let (certs, key) = read_pem(cert, key)?;
    let mut cfg = builder(pq_only)?.with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

fn builder(
    pq_only: bool,
) -> Result<rustls::ConfigBuilder<rustls::ServerConfig, rustls::server::WantsServerCert>> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = if pq_only {
        vec![aws_lc_rs::kx_group::X25519MLKEM768]
    } else {
        vec![
            aws_lc_rs::kx_group::X25519MLKEM768,
            aws_lc_rs::kx_group::X25519,
            aws_lc_rs::kx_group::SECP256R1,
        ]
    };
    static TLS13_ONLY: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];
    Ok(
        rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(if pq_only {
                TLS13_ONLY
            } else {
                rustls::DEFAULT_VERSIONS
            })?
            .with_no_client_auth(),
    )
}

pub async fn serve_tls(
    listener: tokio::net::TcpListener,
    app: Router,
    cfg: Arc<rustls::ServerConfig>,
) -> Result<()> {
    serve_tls_until(listener, app, cfg, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

/// Connections open at once: in all, and from one network (an IPv4
/// address or an IPv6 /64; a proxy on this machine carries everyone's).
const MAX_OPEN: usize = 4_000;
const MAX_OPEN_EACH: usize = 256;

#[derive(Default, Clone)]
struct Connections(Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>>);

/// One open connection; dropping it makes room.
struct Held(Connections, std::net::IpAddr);

impl Connections {
    fn take(&self, ip: std::net::IpAddr) -> Option<Held> {
        let net = crate::onboarding::network(&SocketAddr::new(ip, 0), &Default::default());
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let all: usize = m.values().sum();
        let mine = m.get(&net).copied().unwrap_or(0);
        if all >= MAX_OPEN || (mine >= MAX_OPEN_EACH && !ip.is_loopback()) {
            return None;
        }
        m.insert(net, mine + 1);
        Some(Held(self.clone(), net))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut m = self
            .0
             .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

// MARK: several teams on one HTTPS port (`hosting`)

/// The names of other teams, and the loopback port each one's own server
/// takes connections on (0 while it is away).
static SHARED: std::sync::RwLock<std::collections::BTreeMap<String, u16>> =
    std::sync::RwLock::new(std::collections::BTreeMap::new());
/// In a team's server: the listener whose connections the main server hands
/// over, and the name they are for.
static BEHIND: std::sync::OnceLock<(SocketAddr, String)> = std::sync::OnceLock::new();

/// Connections that ask for `name` go to the server on that loopback port,
/// still encrypted; 0 closes them; None: `name` is no team's.
pub(crate) fn share(name: &str, port: Option<u16>) {
    let mut m = SHARED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match port {
        Some(p) => m.insert(name.to_ascii_lowercase(), p),
        None => m.remove(&name.to_ascii_lowercase()),
    };
}

fn shared(name: &str) -> Option<u16> {
    SHARED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&name.to_ascii_lowercase())
        .copied()
}

fn sharing() -> bool {
    !SHARED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty()
}

/// Marks the listener the main server hands connections to.
pub fn set_behind(listener: SocketAddr, name: &str) {
    let _ = BEHIND.set((listener, name.to_ascii_lowercase()));
}

pub(crate) fn behind() -> Option<SocketAddr> {
    BEHIND.get().map(|b| b.0)
}

/// The name a TLS connection asks for, read without taking anything from
/// the connection. None: it names none, or isn't TLS.
async fn asks_for(tcp: &tokio::net::TcpStream) -> Option<String> {
    let mut buf = vec![0u8; 18_000];
    let mut had = 0;
    loop {
        let n = tcp.peek(&mut buf).await.ok().filter(|n| *n > 0)?;
        if n > had {
            had = n;
            let mut a = rustls::server::Acceptor::default();
            a.read_tls(&mut &buf[..n]).ok()?;
            match a.accept() {
                Ok(Some(hello)) => return hello.client_hello().server_name().map(str::to_string),
                Ok(None) if n < buf.len() => {}
                _ => return None,
            }
        }
        // The rest of a long hello is on its way.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Passes a connection on to a team's own server, unopened, saying first
/// who it is from (as HAProxy's PROXY protocol does).
async fn hand_over(mut tcp: tokio::net::TcpStream, from: SocketAddr, port: u16) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let to = tcp.local_addr()?;
    let mut inner = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    let (a, b) = (from.ip().to_canonical(), to.ip().to_canonical());
    let kind = if a.is_ipv4() && b.is_ipv4() {
        "TCP4"
    } else {
        "TCP6"
    };
    let line = format!("PROXY {kind} {a} {b} {} {}\r\n", from.port(), to.port());
    inner.write_all(line.as_bytes()).await?;
    inner.set_nodelay(true)?;
    tcp.set_nodelay(true)?;
    tokio::io::copy_bidirectional(&mut tcp, &mut inner).await?;
    Ok(())
}

/// Who a connection handed over by the main server is from.
async fn handed_from(tcp: &mut tokio::net::TcpStream) -> Option<SocketAddr> {
    use tokio::io::AsyncReadExt;
    let mut line = vec![];
    // The longest such line is 107 bytes.
    while !line.ends_with(b"\r\n") {
        if line.len() >= 107 {
            return None;
        }
        line.push(tcp.read_u8().await.ok()?);
    }
    from_line(std::str::from_utf8(&line).ok()?)
}

fn from_line(line: &str) -> Option<SocketAddr> {
    let p: Vec<&str> = line.trim_end().split(' ').collect();
    match p[..] {
        ["PROXY", "TCP4" | "TCP6", from, _, port, _] => {
            Some(SocketAddr::new(from.parse().ok()?, port.parse().ok()?))
        }
        _ => None,
    }
}

/// Whether a request on an HTTPS connection is for another team than this
/// one. Browsers send requests for several names over one connection when a
/// certificate covers them all; told so (421), they open another.
fn misdirected<B>(req: &hyper::Request<B>, own: Option<&str>) -> bool {
    let host = req
        .uri()
        .authority()
        .map(|a| a.host().to_string())
        .or_else(|| {
            let h = req.headers().get("host")?.to_str().ok()?;
            Some(h.parse::<hyper::http::uri::Authority>().ok()?.host().into())
        })
        .unwrap_or_default();
    match own {
        Some(own) => !host.eq_ignore_ascii_case(own),
        None => shared(&host).is_some(),
    }
}

/// [`serve_tls`] until `stop`; the listener closes then, and connections
/// already open finish on their own.
pub async fn serve_tls_until(
    listener: tokio::net::TcpListener,
    app: Router,
    cfg: Arc<rustls::ServerConfig>,
    stop: impl std::future::Future<Output = ()>,
) -> Result<()> {
    serve_until(listener, app, Some(TlsAcceptor::from(cfg)), stop).await
}

/// Plain HTTP with the same limits as HTTPS: open connections capped in
/// all and per network, and 30 seconds to send a request's headers.
pub async fn serve_plain_until(
    listener: tokio::net::TcpListener,
    app: Router,
    stop: impl std::future::Future<Output = ()>,
) -> Result<()> {
    serve_until(listener, app, None, stop).await
}

async fn serve_until(
    listener: tokio::net::TcpListener,
    app: Router,
    acceptor: Option<TlsAcceptor>,
    stop: impl std::future::Future<Output = ()>,
) -> Result<()> {
    let mut stop = std::pin::pin!(stop);
    let open = Connections::default();
    let own: Option<&'static str> = BEHIND
        .get()
        .filter(|b| listener.local_addr().is_ok_and(|a| a == b.0))
        .map(|b| b.1.as_str());
    loop {
        let (tcp, addr): (_, SocketAddr) = tokio::select! {
            r = listener.accept() => match r {
                Ok(c) => c,
                // One connection that failed, or no file descriptors left
                // for now: neither ends the server.
                Err(e) => {
                    eprintln!("couldn't take a connection: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    continue;
                }
            },
            _ = &mut stop => return Ok(()),
        };
        // Past the limits it is closed at once.
        let Some(held) = open.take(addr.ip()) else {
            continue;
        };
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let _held = held;
            let (mut tcp, mut addr) = (tcp, addr);
            match acceptor {
                Some(acceptor) => {
                    let wait = std::time::Duration::from_secs(15);
                    if own.is_some() {
                        match tokio::time::timeout(wait, handed_from(&mut tcp)).await {
                            Ok(Some(a)) => addr = a,
                            _ => return,
                        }
                    } else if sharing() {
                        let Ok(name) = tokio::time::timeout(wait, asks_for(&tcp)).await else {
                            return;
                        };
                        match name.and_then(|n| shared(&n)) {
                            Some(0) => return,
                            Some(port) => {
                                let _ = hand_over(tcp, addr, port).await;
                                return;
                            }
                            None => {}
                        }
                    }
                    let Ok(Ok(stream)) = tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        acceptor.accept(tcp),
                    )
                    .await
                    else {
                        return;
                    };
                    // ACME's TLS challenge ends with the handshake.
                    if stream.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN) {
                        return;
                    }
                    serve_connection(stream, app, addr, own).await;
                }
                None => serve_connection(tcp, app, addr, None).await,
            }
        });
    }
}

async fn serve_connection<S>(stream: S, app: Router, addr: SocketAddr, own: Option<&'static str>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
        let wrong = misdirected(&req, own);
        let app = app.clone();
        async move {
            if wrong {
                return Ok(axum::response::IntoResponse::into_response(
                    hyper::StatusCode::MISDIRECTED_REQUEST,
                ));
            }
            app.oneshot(req.map(axum::body::Body::new)).await
        }
    });
    // A client gets 30 seconds to send a request's headers, so slow,
    // half-sent requests can't hold connections open.
    let mut http = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    http.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(std::time::Duration::from_secs(30));
    let _ = http
        .serve_connection_with_upgrades(TokioIo::new(stream), svc)
        .await;
}

#[cfg(test)]
mod sharing_tests {
    use super::*;

    #[test]
    fn the_line_that_says_who_is_connecting() {
        let from = |l| from_line(l).map(|a| a.to_string());
        assert_eq!(
            from("PROXY TCP4 203.0.113.9 10.0.0.1 5511 443\r\n").as_deref(),
            Some("203.0.113.9:5511")
        );
        assert_eq!(
            from("PROXY TCP6 2001:db8::1 2001:db8::2 5511 443\r\n").as_deref(),
            Some("[2001:db8::1]:5511")
        );
        for bad in [
            "",
            "GET / HTTP/1.1\r\n",
            "PROXY UNKNOWN\r\n",
            "PROXY TCP4 x y 1 2\r\n",
        ] {
            assert_eq!(from(bad), None, "{bad:?}");
        }
    }
}
