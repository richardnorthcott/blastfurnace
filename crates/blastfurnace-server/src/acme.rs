// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Automatic web certificates from Let's Encrypt (or any ACME CA, RFC 8555).
//!
//! Off unless the host names its domains (`serve --acme-domain`) and accepts
//! the CA's terms (`--acme-agree-tos`). The server proves it holds each name
//! with TLS-ALPN-01 (RFC 8737) on its own HTTPS listener, so only port 443
//! needs to be open, then keeps the certificate in its encrypted database
//! and serves it without a restart (`tls::Reloading`). It renews at two
//! thirds of the certificate's life, retries a failed attempt after 1, 2,
//! 4 … hours (at most 12), and tells server admins in a direct message from
//! @furnace when a renewal fails and again as expiry nears. Until the first
//! certificate arrives, HTTPS serves a self-signed stand-in.
//!
//! Not for a server behind a proxy (`--insecure-http`), one given its own
//! files (`--tls-cert`), or Syrup's, which keeps its own certificates.

use crate::tls::{certified_key, Reloading};
use crate::{Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, ChallengeType, HttpClient, Identifier,
    NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";
/// Where Let's Encrypt's subscriber agreement is published.
pub const LETS_ENCRYPT_TERMS: &str = "https://letsencrypt.org/repository/";

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// How often the server looks at whether a certificate is due.
const LOOK_EVERY: Duration = Duration::from_secs(600);

/// What the host asked for.
#[derive(Clone, Debug)]
pub struct Config {
    /// The names on the certificate, first one first (1 to 10, no wildcards).
    pub domains: Vec<String>,
    /// A contact address the CA may write to about the certificate.
    pub email: Option<String>,
    /// The CA's directory URL.
    pub directory: String,
    /// A PEM root to trust for the CA's own HTTPS (a test CA such as Pebble).
    pub root: Option<PathBuf>,
}

impl Config {
    /// Refuses names a CA won't issue for over TLS-ALPN-01.
    pub fn check(&self) -> Result<()> {
        ensure!(
            (1..=10).contains(&self.domains.len()),
            "give 1 to 10 names with --acme-domain"
        );
        for d in &self.domains {
            ensure!(
                d.len() <= 253
                    && d.contains('.')
                    && !d.starts_with('.')
                    && !d.ends_with('.')
                    && d.parse::<std::net::IpAddr>().is_err()
                    && d.split('.').all(|l| {
                        !l.is_empty()
                            && l.len() <= 63
                            && !l.starts_with('-')
                            && !l.ends_with('-')
                            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    }),
                "--acme-domain {d}: a domain name such as chat.example.com (no wildcards or addresses)"
            );
        }
        if let Some(e) = &self.email {
            ensure!(
                e.len() <= 254 && e.contains('@') && !e.contains(char::is_whitespace),
                "--acme-email {e}: an email address"
            );
        }
        ensure!(
            self.directory.starts_with("https://")
                || self.directory.starts_with("http://127.0.0.1"),
            "--acme-directory must be an https URL"
        );
        Ok(())
    }
}

/// Where the certificate stands, kept in the database (`acme_state`).
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct State {
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub not_before: Option<i64>,
    #[serde(default)]
    pub not_after: Option<i64>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub renewed_at: Option<i64>,
    #[serde(default)]
    pub last_attempt: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub next_attempt: Option<i64>,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub warned_at: Option<i64>,
    #[serde(default)]
    pub directory: String,
}

impl State {
    /// When a certificate is due to be renewed: two thirds into its life.
    pub fn renew_at(&self) -> Option<i64> {
        let (b, a) = (self.not_before?, self.not_after?);
        Some(b + (a - b) * 2 / 3)
    }

    /// Whether to ask the CA now for `want`.
    pub fn due(&self, want: &[String], directory: &str, now: i64) -> bool {
        if self.next_attempt.is_some_and(|t| now < t) {
            return false;
        }
        let same = sorted(&self.names) == sorted(want) && self.directory == directory;
        !same || self.renew_at().is_none_or(|t| now >= t)
    }

    /// How long to sleep before looking again: `every`, or less when the
    /// renewal or the next retry comes sooner (a short-lived certificate
    /// then doesn't run out between looks). At least 5 seconds.
    pub fn sleep_for(&self, now: i64, every: Duration) -> Duration {
        let every_ms = every.as_millis() as i64;
        let next = match self.next_attempt {
            Some(t) => t,
            None => self.renew_at().unwrap_or(now + every_ms),
        };
        Duration::from_millis((next - now).clamp(5_000, every_ms) as u64)
    }

    /// After a failed attempt: 1, 2, 4 … hours, at most 12.
    pub fn failed(&mut self, error: String, now: i64) {
        self.failures += 1;
        self.last_attempt = Some(now);
        self.last_error = Some(error);
        let wait = HOUR << (self.failures - 1).min(4);
        self.next_attempt = Some(now + wait.min(12 * HOUR));
    }

    /// Whether to tell the admins about a failure now: at the first one,
    /// then once 14 and once 7 days before the certificate runs out.
    pub fn should_warn(&self, now: i64) -> bool {
        if self.failures == 1 && self.warned_at.is_none() {
            return true;
        }
        let Some(left) = self.not_after.map(|a| a - now) else {
            return false;
        };
        [14 * DAY, 7 * DAY].iter().any(|&mark| {
            left <= mark
                && self
                    .warned_at
                    .is_none_or(|w| self.not_after.unwrap_or(0) - w > mark)
        })
    }
}

fn sorted(v: &[String]) -> Vec<String> {
    let mut v: Vec<String> = v.iter().map(|x| x.to_ascii_lowercase()).collect();
    v.sort();
    v
}

pub fn state(s: &Store) -> Result<State> {
    Ok(s.meta_get("acme_state")?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default())
}

fn set_state(s: &Store, st: &State) -> Result<()> {
    s.meta_set("acme_state", &serde_json::to_string(st)?)
}

/// The certificate to serve at start: the one kept, if it covers the names,
/// or a self-signed stand-in until the CA's arrives.
pub fn initial(s: &Store, cfg: &Config) -> Result<Arc<rustls::sign::CertifiedKey>> {
    let st = state(s)?;
    if sorted(&st.names) == sorted(&cfg.domains) {
        if let Some(c) = s.meta_get("acme_cert")? {
            let v: Value = serde_json::from_str(&c)?;
            if let (Some(chain), Some(key)) = (v["chain"].as_str(), v["key"].as_str()) {
                if let Ok(k) = certified_key(chain, key) {
                    return Ok(k);
                }
            }
        }
    }
    stand_in(&cfg.domains)
}

fn stand_in(names: &[String]) -> Result<Arc<rustls::sign::CertifiedKey>> {
    let key = rcgen::KeyPair::generate()?;
    let cert = rcgen::CertificateParams::new(names.to_vec())?.self_signed(&key)?;
    certified_key(&cert.pem(), &key.serialize_pem())
}

/// The answer to one TLS-ALPN-01 challenge: a self-signed certificate for
/// `name` carrying the key authorization's digest (RFC 8737 §3).
fn challenge_cert(name: &str, digest: &[u8]) -> Result<Arc<rustls::sign::CertifiedKey>> {
    let key = rcgen::KeyPair::generate()?;
    let mut p = rcgen::CertificateParams::new(vec![name.to_string()])?;
    p.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let cert = p.self_signed(&key)?;
    certified_key(&cert.pem(), &key.serialize_pem())
}

/// The validity and issuer of a PEM chain's first certificate.
fn validity(chain: &str) -> Result<(i64, i64, String)> {
    use rustls::pki_types::pem::PemObject;
    let der = rustls::pki_types::CertificateDer::pem_slice_iter(chain.as_bytes())
        .next()
        .ok_or_else(|| anyhow!("no certificate"))??;
    let (_, c) = x509_parser::parse_x509_certificate(&der).map_err(|e| anyhow!("{e}"))?;
    let v = c.validity();
    Ok((
        v.not_before.timestamp() * 1000,
        v.not_after.timestamp() * 1000,
        c.issuer().to_string(),
    ))
}

/// What the host configured, for the admin route.
static ACTIVE: Mutex<Option<Config>> = Mutex::new(None);

fn active() -> Option<Config> {
    ACTIVE.lock().ok().and_then(|g| g.clone())
}

/// The admin's view: `GET /v1/admin/certificate`.
pub fn status(s: &Store) -> Result<Value> {
    let Some(cfg) = active() else {
        return Ok(json!({"on": false}));
    };
    let st = state(s)?;
    Ok(json!({
        "on": true,
        "domains": cfg.domains,
        "directory": cfg.directory,
        "names": st.names,
        "issuer": st.issuer,
        "not_before": st.not_before,
        "not_after": st.not_after,
        "renew_at": st.renew_at(),
        "renewed_at": st.renewed_at,
        "last_attempt": st.last_attempt,
        "last_error": st.last_error,
        "next_attempt": st.next_attempt,
        "serving": if st.not_after.is_some() && sorted(&st.names) == sorted(&cfg.domains) { "issued" } else { "stand-in" },
    }))
}

async fn account(srv: &Server, cfg: &Config) -> Result<Account> {
    let kept: Option<Value> = srv.with_store(|s| {
        Ok(s.meta_get("acme_account")?
            .and_then(|j| serde_json::from_str(&j).ok()))
    })?;
    if let Some(k) = kept.filter(|k| k["directory"] == cfg.directory.as_str()) {
        let creds: AccountCredentials = serde_json::from_value(k["credentials"].clone())?;
        return Ok(builder(cfg)?.from_credentials(creds).await?);
    }
    let contact = cfg.email.as_ref().map(|e| format!("mailto:{e}"));
    let contacts: Vec<&str> = contact.iter().map(String::as_str).collect();
    let (acct, creds) = builder(cfg)?
        .create(
            &NewAccount {
                contact: &contacts,
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            cfg.directory.clone(),
            None,
        )
        .await
        .context("making an account with the CA")?;
    let keep = json!({"directory": cfg.directory, "credentials": creds});
    srv.with_store(|s| s.meta_set("acme_account", &keep.to_string()))?;
    Ok(acct)
}

/// How the CA is reached: the system's trusted roots, a test CA's root,
/// or plain HTTP to a stand-in CA on this machine (tests).
fn builder(cfg: &Config) -> Result<instant_acme::AccountBuilder> {
    if cfg.directory.starts_with("http://") {
        let c = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build_http::<instant_acme::BodyWrapper<bytes::Bytes>>();
        let c: Box<dyn HttpClient> = Box::new(c);
        return Ok(Account::builder_with_http(c));
    }
    Ok(match &cfg.root {
        Some(r) => Account::builder_with_root(r)?,
        None => Account::builder()?,
    })
}

/// Gets a certificate for `cfg.domains` and serves it.
pub async fn issue(srv: &Server, cfg: &Config, live: &Reloading) -> Result<()> {
    let acct = account(srv, cfg).await?;
    let ids: Vec<Identifier> = cfg
        .domains
        .iter()
        .map(|d| Identifier::Dns(d.clone()))
        .collect();
    let mut order = acct
        .new_order(&NewOrder::new(&ids))
        .await
        .context("asking the CA for a certificate")?;
    let mut answered = vec![];
    let r = async {
        let mut authz = order.authorizations();
        while let Some(a) = authz.next().await {
            let mut a = a?;
            match a.status {
                AuthorizationStatus::Pending => {}
                AuthorizationStatus::Valid => continue,
                other => bail!("the CA's authorization is {other:?}"),
            }
            let mut ch = a
                .challenge(ChallengeType::TlsAlpn01)
                .ok_or_else(|| anyhow!("the CA offers no TLS-ALPN-01 challenge"))?;
            let name = ch.identifier().to_string();
            let digest = ch.key_authorization().digest();
            live.set_challenge(&name, Some(challenge_cert(&name, digest.as_ref())?));
            answered.push(name);
            ch.set_ready().await?;
        }
        let policy = RetryPolicy::new()
            .initial_delay(Duration::from_secs(1))
            .timeout(Duration::from_secs(120));
        let st = order.poll_ready(&policy).await?;
        if st != OrderStatus::Ready {
            let why = order
                .state()
                .error
                .as_ref()
                .and_then(|p| p.detail.clone())
                .unwrap_or_default();
            bail!("the CA didn't accept the challenge ({st:?}) {why}");
        }
        let key = order.finalize().await?;
        let chain = order.poll_certificate(&policy).await?;
        Ok((chain, key))
    }
    .await;
    for n in &answered {
        live.set_challenge(n, None);
    }
    let (chain, key) = r?;
    let k = certified_key(&chain, &key)?;
    let (nb, na, issuer) = validity(&chain)?;
    srv.with_store(|s| {
        s.meta_set(
            "acme_cert",
            &json!({"chain": chain, "key": key}).to_string(),
        )?;
        let mut st = state(s)?;
        st = State {
            names: cfg.domains.clone(),
            not_before: Some(nb),
            not_after: Some(na),
            issuer: Some(issuer),
            renewed_at: Some(now_ms()),
            last_attempt: Some(now_ms()),
            directory: cfg.directory.clone(),
            ..std::mem::take(&mut st)
        };
        st.last_error = None;
        st.next_attempt = None;
        st.failures = 0;
        st.warned_at = None;
        set_state(s, &st)?;
        crate::db::audit(s, &srv.bot.account, "acme_renewed", &cfg.domains.join(","))
    })?;
    live.set(k)?;
    Ok(())
}

/// One look: renews when due, and records and reports a failure.
pub async fn tick(srv: &Shared, cfg: &Config, live: &Reloading) -> Result<bool> {
    let st = srv.with_store(|s| state(s))?;
    if !st.due(&cfg.domains, &cfg.directory, now_ms()) {
        return Ok(false);
    }
    match issue(srv, cfg, live).await {
        Ok(()) => {
            crate::report!("acme: certificate for {} renewed", cfg.domains.join(", "));
            Ok(true)
        }
        Err(e) => {
            let msg = format!("{e:#}");
            crate::report!(
                "acme: getting a certificate for {} failed: {msg}",
                cfg.domains.join(", ")
            );
            let warn = srv.with_store(|s| {
                let mut st = state(s)?;
                st.failed(msg.clone(), now_ms());
                let warn = st.should_warn(now_ms());
                if warn {
                    st.warned_at = Some(now_ms());
                }
                set_state(s, &st)?;
                crate::db::audit(s, &srv.bot.account, "acme_failed", &msg)?;
                Ok(warn.then_some(st))
            })?;
            if let Some(st) = warn {
                if let Err(e) = tell_admins(srv, cfg, &st) {
                    crate::report!("acme: couldn't tell the admins: {e:#}");
                }
            }
            Err(e)
        }
    }
}

/// A direct message from @furnace to each server admin.
fn tell_admins(srv: &Shared, cfg: &Config, st: &State) -> Result<()> {
    let left = st
        .not_after
        .map(|a| {
            format!(
                "The certificate in use runs out in {} days.",
                ((a - now_ms()) / DAY).max(0)
            )
        })
        .unwrap_or_else(|| {
            "The server is serving a self-signed stand-in until it gets one.".into()
        });
    let title = format!(
        "The web certificate for {} couldn't be renewed",
        cfg.domains[0]
    );
    let body = format!(
        "{left} The CA said: {}. The server tries again by itself; check that port 443 reaches this server and the names point at it.",
        st.last_error.as_deref().unwrap_or("nothing")
    );
    srv.with_store(|s| {
        let admins: Vec<String> = s
            .conn()
            .prepare("SELECT id FROM srv_accounts WHERE admin = 1")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for a in admins {
            let dm = srv.bot_dm(s, &a)?;
            srv.wf_apply(
                s,
                &dm,
                blastfurnace_proto::Op::PostCreate {
                    post: blastfurnace_proto::new_id("p"),
                    title: title.clone(),
                    body: body.clone(),
                    post_type: blastfurnace_proto::PostType::Discussion,
                    no_bump: false,
                    card: None,
                },
            )?;
        }
        Ok(())
    })?;
    srv.notify_pub();
    Ok(())
}

/// Looks every 10 minutes, the first time a few seconds after setup is
/// done (the HTTPS listener waits for setup, and the authority checks the
/// names there).
pub fn spawn(srv: Shared, cfg: Config, live: Arc<Reloading>) {
    if let Ok(mut g) = ACTIVE.lock() {
        *g = Some(cfg.clone());
    }
    tokio::spawn(async move {
        // A hosted team listens before it has an admin.
        if !crate::hosting::hosted() {
            srv.setup_finished().await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            let _ = tick(&srv, &cfg, &live).await;
            let wait = srv
                .with_store(|s| state(s))
                .map(|st| st.sleep_for(now_ms(), LOOK_EVERY))
                .unwrap_or(LOOK_EVERY);
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A short-lived certificate is looked at when it's due, not 10
    /// minutes later; a retry waits for its time; never a busy loop.
    #[test]
    fn looks_again_when_due() {
        let every = Duration::from_secs(600);
        let now = 1_000_000_000;
        let mut st = State {
            not_before: Some(now),
            not_after: Some(now + 300_000),
            ..Default::default()
        };
        assert_eq!(st.sleep_for(now, every), Duration::from_secs(200));
        assert_eq!(st.sleep_for(now + 199_000, every), Duration::from_secs(5));
        st.not_after = Some(now + 90 * DAY);
        assert_eq!(st.sleep_for(now, every), every);
        st.next_attempt = Some(now + 30_000);
        assert_eq!(st.sleep_for(now, every), Duration::from_secs(30));
        st.next_attempt = Some(now + HOUR);
        assert_eq!(st.sleep_for(now, every), every);
        assert_eq!(State::default().sleep_for(now, every), every);
    }

    #[test]
    fn names_are_checked() {
        let c = |d: &[&str]| Config {
            domains: d.iter().map(|x| x.to_string()).collect(),
            email: None,
            directory: LETS_ENCRYPT_STAGING.into(),
            root: None,
        };
        assert!(c(&["chat.example.com"]).check().is_ok());
        assert!(c(&["chat.example.com", "www.example.com"]).check().is_ok());
        for bad in [
            "*.example.com",
            "localhost",
            "203.0.113.4",
            "a..b.com",
            "-a.example.com",
            "a b.com",
        ] {
            assert!(c(&[bad]).check().is_err(), "{bad}");
        }
        assert!(c(&[]).check().is_err());
        let mut x = c(&["chat.example.com"]);
        x.directory = "http://ca.example.com/dir".into();
        assert!(x.check().is_err());
    }

    #[test]
    fn renewal_timing_and_backoff() {
        let names = vec!["chat.example.com".to_string()];
        let mut st = State {
            names: names.clone(),
            not_before: Some(0),
            not_after: Some(90 * DAY),
            directory: LETS_ENCRYPT.into(),
            ..Default::default()
        };
        assert_eq!(st.renew_at(), Some(60 * DAY));
        assert!(!st.due(&names, LETS_ENCRYPT, 59 * DAY));
        assert!(st.due(&names, LETS_ENCRYPT, 60 * DAY));
        // Other names or another CA: at once.
        assert!(st.due(&["x.example.com".into()], LETS_ENCRYPT, DAY));
        assert!(st.due(&names, LETS_ENCRYPT_STAGING, DAY));
        // Failures wait 1, 2, 4 … hours, at most 12.
        let now = 61 * DAY;
        let mut waits = vec![];
        for _ in 0..6 {
            st.failed("no".into(), now);
            waits.push((st.next_attempt.unwrap() - now) / HOUR);
        }
        assert_eq!(waits, vec![1, 2, 4, 8, 12, 12]);
        assert!(!st.due(&names, LETS_ENCRYPT, now + HOUR));
        assert!(st.due(&names, LETS_ENCRYPT, now + 12 * HOUR));
    }

    #[test]
    fn admins_are_told_at_the_first_failure_then_near_expiry() {
        let mut st = State {
            not_before: Some(0),
            not_after: Some(90 * DAY),
            ..Default::default()
        };
        st.failed("x".into(), 60 * DAY);
        assert!(st.should_warn(60 * DAY));
        st.warned_at = Some(60 * DAY);
        st.failed("x".into(), 61 * DAY);
        assert!(!st.should_warn(61 * DAY));
        assert!(st.should_warn(76 * DAY), "14 days left");
        st.warned_at = Some(76 * DAY);
        assert!(!st.should_warn(77 * DAY));
        assert!(st.should_warn(83 * DAY), "7 days left");
        st.warned_at = Some(83 * DAY);
        assert!(!st.should_warn(85 * DAY));
    }

    // MARK: A stand-in CA

    /// An ACME CA on loopback, enough of RFC 8555 for one account: it
    /// checks TLS-ALPN-01 against the server's real HTTPS listener and
    /// signs the CSR with its own root. It doesn't check JWS signatures.
    mod ca {
        use super::*;
        use axum::body::Bytes;
        use axum::extract::{Path as P, State as S};
        use axum::http::{header, HeaderMap, StatusCode};
        use axum::response::{IntoResponse, Response};
        use axum::routing::{get, post};
        use base64::Engine;
        use sha2::{Digest, Sha256};

        pub struct Ca {
            pub base: String,
            /// Where the server's HTTPS listener is, for the challenge.
            pub target: std::net::SocketAddr,
            pub refuse: bool,
            pub thumbprint: String,
            pub names: Vec<String>,
            pub valid: Vec<bool>,
            pub finalized: bool,
            pub chain: String,
            pub issued: usize,
            nonce: u64,
            issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
            root_pem: String,
        }

        pub type Shared = Arc<Mutex<Ca>>;

        fn b64(b: &[u8]) -> String {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
        }

        fn unb64(s: &str) -> Vec<u8> {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(s.trim_end_matches('='))
                .unwrap_or_default()
        }

        fn jws(body: &Bytes) -> (Value, Value) {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let prot: Value = serde_json::from_slice(&unb64(v["protected"].as_str().unwrap_or("")))
                .unwrap_or_default();
            let p = unb64(v["payload"].as_str().unwrap_or(""));
            let payload: Value = serde_json::from_slice(&p).unwrap_or(Value::Null);
            (prot, payload)
        }

        fn reply(
            ca: &Shared,
            status: StatusCode,
            location: Option<String>,
            body: Value,
        ) -> Response {
            let nonce = {
                let mut c = ca.lock().unwrap();
                c.nonce += 1;
                format!("n{}", c.nonce)
            };
            let mut h = HeaderMap::new();
            h.insert("replay-nonce", nonce.parse().unwrap());
            if let Some(l) = location {
                h.insert(header::LOCATION, l.parse().unwrap());
            }
            (status, h, axum::Json(body)).into_response()
        }

        fn order(c: &Ca) -> Value {
            let ready = c.valid.iter().all(|v| *v);
            json!({
                "status": if c.finalized { "valid" } else if ready { "ready" } else { "pending" },
                "identifiers": c.names.iter().map(|n| json!({"type": "dns", "value": n})).collect::<Vec<_>>(),
                "authorizations": (0..c.names.len()).map(|i| format!("{}/authz/{i}", c.base)).collect::<Vec<_>>(),
                "finalize": format!("{}/finalize", c.base),
                "certificate": c.finalized.then(|| format!("{}/cert", c.base)),
            })
        }

        fn token(i: usize) -> String {
            format!("tok{i}xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")
        }

        fn authz(c: &Ca, i: usize) -> Value {
            let st = if c.valid[i] { "valid" } else { "pending" };
            json!({
                "identifier": {"type": "dns", "value": c.names[i]},
                "status": st,
                "challenges": [{"type": "tls-alpn-01", "url": format!("{}/chal/{i}", c.base), "token": token(i), "status": st}],
            })
        }

        /// Connects as a validation server would: SNI, `acme-tls/1`, and
        /// the acmeIdentifier extension holding the key authorization's
        /// digest.
        async fn validate(target: std::net::SocketAddr, name: &str, key_auth: &str) -> Result<()> {
            #[derive(Debug)]
            struct Any;
            impl rustls::client::danger::ServerCertVerifier for Any {
                fn verify_server_cert(
                    &self,
                    _: &rustls::pki_types::CertificateDer<'_>,
                    _: &[rustls::pki_types::CertificateDer<'_>],
                    _: &rustls::pki_types::ServerName<'_>,
                    _: &[u8],
                    _: rustls::pki_types::UnixTime,
                ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error>
                {
                    Ok(rustls::client::danger::ServerCertVerified::assertion())
                }
                fn verify_tls12_signature(
                    &self,
                    _: &[u8],
                    _: &rustls::pki_types::CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
                }
                fn verify_tls13_signature(
                    &self,
                    _: &[u8],
                    _: &rustls::pki_types::CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
                {
                    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
                }
                fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                    rustls::crypto::aws_lc_rs::default_provider()
                        .signature_verification_algorithms
                        .supported_schemes()
                }
            }
            let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Any))
            .with_no_client_auth();
            cfg.alpn_protocols = vec![crate::tls::ACME_TLS_ALPN.to_vec()];
            let tcp = tokio::net::TcpStream::connect(target).await?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
                .connect(
                    rustls::pki_types::ServerName::try_from(name.to_string())?,
                    tcp,
                )
                .await?;
            let (_, conn) = tls.get_ref();
            ensure!(
                conn.alpn_protocol() == Some(crate::tls::ACME_TLS_ALPN),
                "no acme-tls/1"
            );
            let der = conn
                .peer_certificates()
                .and_then(|c| c.first())
                .ok_or_else(|| anyhow!("no certificate"))?;
            let (_, cert) = x509_parser::parse_x509_certificate(der).map_err(|e| anyhow!("{e}"))?;
            let oid = x509_parser::oid_registry::Oid::from(&[1, 3, 6, 1, 5, 5, 7, 1, 31]).unwrap();
            let ext = cert
                .get_extension_unique(&oid)
                .map_err(|e| anyhow!("{e}"))?
                .ok_or_else(|| anyhow!("no acmeIdentifier"))?;
            ensure!(ext.critical, "acmeIdentifier isn't critical");
            let mut want = vec![0x04, 0x20];
            want.extend_from_slice(&Sha256::digest(key_auth.as_bytes()));
            ensure!(ext.value == want.as_slice(), "wrong key authorization");
            ensure!(
                cert.subject_alternative_name().ok().flatten().is_some_and(|s| s.value.general_names.iter().any(|g| matches!(g, x509_parser::extensions::GeneralName::DNSName(d) if *d == name))),
                "wrong name"
            );
            Ok(())
        }

        pub async fn start(target: std::net::SocketAddr) -> Shared {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", l.local_addr().unwrap());
            let key = rcgen::KeyPair::generate().unwrap();
            let mut p = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
            p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            p.distinguished_name
                .push(rcgen::DnType::CommonName, "Stand-in ACME CA");
            let root = p.self_signed(&key).unwrap();
            let ca: Shared = Arc::new(Mutex::new(Ca {
                base: base.clone(),
                target,
                refuse: false,
                thumbprint: String::new(),
                names: vec![],
                valid: vec![],
                finalized: false,
                chain: String::new(),
                issued: 0,
                nonce: 0,
                issuer: rcgen::Issuer::new(p, key),
                root_pem: root.pem(),
            }));
            let app = axum::Router::new()
                .route(
                    "/dir",
                    get(|S(ca): S<Shared>| async move {
                        let b = ca.lock().unwrap().base.clone();
                        axum::Json(json!({"newNonce": format!("{b}/nonce"), "newAccount": format!("{b}/acct"), "newOrder": format!("{b}/order")}))
                    }),
                )
                .route("/nonce", get(|S(ca): S<Shared>| async move { reply(&ca, StatusCode::OK, None, json!({})) }))
                .route(
                    "/acct",
                    post(|S(ca): S<Shared>, body: Bytes| async move {
                        let (prot, _) = jws(&body);
                        let j = &prot["jwk"];
                        let canon = format!(
                            r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
                            j["crv"].as_str().unwrap_or(""), j["kty"].as_str().unwrap_or(""), j["x"].as_str().unwrap_or(""), j["y"].as_str().unwrap_or("")
                        );
                        let base = {
                            let mut c = ca.lock().unwrap();
                            c.thumbprint = b64(&Sha256::digest(canon.as_bytes()));
                            c.base.clone()
                        };
                        reply(&ca, StatusCode::CREATED, Some(format!("{base}/acct/1")), json!({"status": "valid"}))
                    }),
                )
                .route(
                    "/order",
                    post(|S(ca): S<Shared>, body: Bytes| async move {
                        let (_, payload) = jws(&body);
                        let (o, base) = {
                            let mut c = ca.lock().unwrap();
                            c.names = payload["identifiers"].as_array().into_iter().flatten().filter_map(|i| i["value"].as_str().map(String::from)).collect();
                            c.valid = vec![false; c.names.len()];
                            c.finalized = false;
                            (order(&c), c.base.clone())
                        };
                        reply(&ca, StatusCode::CREATED, Some(format!("{base}/order/1")), o)
                    }),
                )
                .route(
                    "/order/1",
                    post(|S(ca): S<Shared>| async move {
                        let o = order(&ca.lock().unwrap());
                        reply(&ca, StatusCode::OK, None, o)
                    }),
                )
                .route(
                    "/authz/{i}",
                    post(|S(ca): S<Shared>, P(i): P<usize>| async move {
                        let a = authz(&ca.lock().unwrap(), i);
                        reply(&ca, StatusCode::OK, None, a)
                    }),
                )
                .route(
                    "/chal/{i}",
                    post(|S(ca): S<Shared>, P(i): P<usize>| async move {
                        let (target, name, ka, refuse, base) = {
                            let c = ca.lock().unwrap();
                            (c.target, c.names[i].clone(), format!("{}.{}", token(i), c.thumbprint), c.refuse, c.base.clone())
                        };
                        let ok = !refuse && validate(target, &name, &ka).await.is_ok();
                        let st = if ok { "valid" } else { "invalid" };
                        if ok {
                            ca.lock().unwrap().valid[i] = true;
                        }
                        reply(&ca, StatusCode::OK, None, json!({"type": "tls-alpn-01", "url": format!("{base}/chal/{i}"), "token": token(i), "status": st,
                            "error": (!ok).then(|| json!({"type": "urn:ietf:params:acme:error:connection", "detail": "stand-in CA couldn't validate"}))}))
                    }),
                )
                .route(
                    "/finalize",
                    post(|S(ca): S<Shared>, body: Bytes| async move {
                        let (_, payload) = jws(&body);
                        let der = unb64(payload["csr"].as_str().unwrap_or(""));
                        let csr = rcgen::CertificateSigningRequestParams::from_der(&der.into()).unwrap();
                        let o = {
                            let mut c = ca.lock().unwrap();
                            let cert = csr.signed_by(&c.issuer).unwrap();
                            c.chain = format!("{}{}", cert.pem(), c.root_pem);
                            c.finalized = true;
                            c.issued += 1;
                            order(&c)
                        };
                        reply(&ca, StatusCode::OK, Some(format!("{}/order/1", ca.lock().unwrap().base)), o)
                    }),
                )
                .route(
                    "/cert",
                    post(|S(ca): S<Shared>| async move {
                        let chain = ca.lock().unwrap().chain.clone();
                        let mut h = HeaderMap::new();
                        h.insert("replay-nonce", "nc".parse().unwrap());
                        h.insert(header::CONTENT_TYPE, "application/pem-certificate-chain".parse().unwrap());
                        (StatusCode::OK, h, chain).into_response()
                    }),
                )
                .with_state(ca.clone());
            tokio::spawn(async move { axum::serve(l, app).await });
            ca
        }
    }

    /// The whole of it against the stand-in CA: a stand-in certificate at
    /// first, then the CA's, served without a restart; not renewed early;
    /// renewed when due; a failed renewal is kept, retried later and told
    /// to the admins; the admin route says where it stands.
    #[test]
    fn issues_serves_and_renews_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let srv = crate::anchor::tests::server(dir.path());
        let admin = srv
            .with_store(|s| {
                crate::db::create_account(
                    s,
                    "root",
                    "Root",
                    Some("correct horse battery"),
                    true,
                    false,
                )
            })
            .unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let https = l.local_addr().unwrap();
            let ca = ca::start(https).await;
            let cfg = Config {
                domains: vec!["chat.example.test".into(), "www.example.test".into()],
                email: Some("ops@example.test".into()),
                directory: format!("{}/dir", ca.lock().unwrap().base),
                root: None,
            };
            let live = srv
                .with_store(|s| initial(s, &cfg))
                .map(Reloading::new)
                .unwrap();
            let tls = crate::tls::config_acme(live.clone(), false).unwrap();
            let app = crate::router(srv.clone());
            tokio::spawn(crate::tls::serve_tls_until(
                l,
                app,
                tls,
                std::future::pending::<()>(),
            ));
            if let Ok(mut g) = ACTIVE.lock() {
                *g = Some(cfg.clone());
            }
            let issuer_now = || {
                let k = live.current().unwrap();
                let (_, c) = x509_parser::parse_x509_certificate(&k.cert[0]).unwrap();
                c.issuer().to_string()
            };
            assert!(
                !issuer_now().contains("Stand-in ACME CA"),
                "a self-signed stand-in first"
            );
            assert_eq!(
                srv.with_store(|s| status(s)).unwrap()["serving"],
                "stand-in"
            );

            // Issued and served.
            assert!(tick(&srv, &cfg, &live).await.unwrap());
            assert!(issuer_now().contains("Stand-in ACME CA"));
            let st = srv.with_store(|s| state(s)).unwrap();
            assert_eq!(st.failures, 0);
            assert!(st.not_after.is_some());
            let s = srv.with_store(|s| status(s)).unwrap();
            assert_eq!(s["serving"], "issued", "{s}");
            assert!(s["issuer"].as_str().unwrap().contains("Stand-in ACME CA"));
            // A normal client gets the CA's certificate, not a challenge.
            assert_eq!(ca.lock().unwrap().issued, 1);

            // Not due: nothing asked.
            assert!(!tick(&srv, &cfg, &live).await.unwrap());
            assert_eq!(ca.lock().unwrap().issued, 1);

            // Due, and the CA refuses: kept as it was, retried in an
            // hour, the admin told once.
            srv.with_store(|s| {
                let mut st = state(s)?;
                st.not_before = Some(now_ms() - 61 * DAY);
                st.not_after = Some(now_ms() + 29 * DAY);
                set_state(s, &st)
            })
            .unwrap();
            ca.lock().unwrap().refuse = true;
            assert!(tick(&srv, &cfg, &live).await.is_err());
            let st = srv.with_store(|s| state(s)).unwrap();
            assert_eq!(st.failures, 1);
            assert!(
                st.last_error
                    .as_deref()
                    .unwrap()
                    .contains("couldn't validate"),
                "{:?}",
                st.last_error
            );
            assert!(st.next_attempt.unwrap() > now_ms() + 59 * 60_000);
            assert!(st.warned_at.is_some());
            assert!(
                issuer_now().contains("Stand-in ACME CA"),
                "the old one stays"
            );
            let dms: i64 = srv
                .with_store(|s| {
                    Ok(s.conn().query_row(
                        "SELECT COUNT(*) FROM srv_bot_dm WHERE account = ?1",
                        [&admin.id],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(dms, 1, "the admin heard about it");
            // Too soon to try again.
            assert!(!tick(&srv, &cfg, &live).await.unwrap());

            // An hour on, the CA works again: renewed.
            srv.with_store(|s| {
                let mut st = state(s)?;
                st.next_attempt = Some(now_ms() - 1);
                set_state(s, &st)
            })
            .unwrap();
            ca.lock().unwrap().refuse = false;
            assert!(tick(&srv, &cfg, &live).await.unwrap());
            assert_eq!(ca.lock().unwrap().issued, 2);
            let st = srv.with_store(|s| state(s)).unwrap();
            assert_eq!(
                (st.failures, st.last_error.clone(), st.warned_at),
                (0, None, None)
            );

            // A restart serves the kept certificate at once.
            let again = srv.with_store(|s| initial(s, &cfg)).unwrap();
            assert_eq!(again.cert[0], live.current().unwrap().cert[0]);
        });
    }
}
