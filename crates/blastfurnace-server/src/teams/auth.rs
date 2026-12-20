// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Who Microsoft is, and how we talk to it: checking that a webhook came
//! from Microsoft's Bot Connector, the addresses a token may be sent to,
//! our own access tokens, and one request with its failures sorted.
//!
//! A webhook carries a signed token (a JWT). [`verify`] takes it only when
//! it is RS256, signed by a key in Microsoft's published list that is
//! endorsed for Teams, issued by `https://api.botframework.com`, meant for
//! this app and in date (five minutes' leeway); the caller then compares
//! its `serviceUrl` with the activity's. The service URL an activity names
//! is where replies and our token would go, so it must also be one of the
//! few hosts Microsoft documents ([`service_ok`]).

use crate::outbound;
use anyhow::{anyhow, bail, ensure, Context, Result};
use aws_lc_rs::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const ISSUER: &str = "https://api.botframework.com";
/// Seconds our clock and Microsoft's may differ.
pub const SKEW: i64 = 300;
/// Keys are read again after this long, and never used past a day.
const KEYS_FRESH: Duration = Duration::from_secs(12 * 3_600);
const KEYS_MAX: Duration = Duration::from_secs(24 * 3_600);
/// An unknown key makes us read the list again, this often at most.
const KEYS_RETRY: Duration = Duration::from_secs(60);
const MAX_ANSWER: usize = 8 * 1024 * 1024;

const LOGIN: &str = "https://login.microsoftonline.com";
const OPENID: &str = "https://login.botframework.com/v1/.well-known/openidconfiguration";
const GRAPH: &str = "https://graph.microsoft.com";
/// The Bot Connector's public hosts, as Microsoft's own SDK lists them.
const SERVICE_HOSTS: &[&str] = &[
    "smba.trafficmanager.net",
    "smba.onyx.prod.teams.trafficmanager.net",
    "smba.infra.gcc.teams.microsoft.com",
];

pub(crate) const BOT_SCOPE: &str = "https://api.botframework.com/.default";
pub(crate) const GRAPH_SCOPE: &str = "https://graph.microsoft.com/.default";

pub(crate) fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Where Microsoft is: the real one, or a test's stand-in on this machine
/// (debug builds only), which then plays every host.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cloud {
    base: String,
}

impl Cloud {
    /// `base` is empty, or `http://127.0.0.1:<port>` in a debug build.
    pub fn new(base: &str) -> Result<Cloud> {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            let port = base.strip_prefix("http://127.0.0.1:");
            ensure!(
                cfg!(debug_assertions) && port.is_some_and(|p| p.parse::<u16>().is_ok()),
                "invalid: base is only for tests"
            );
        }
        Ok(Cloud { base: base.into() })
    }

    fn at(&self, real: &str) -> String {
        if self.base.is_empty() {
            real.to_string()
        } else {
            self.base.clone()
        }
    }

    pub fn graph(&self, path: &str) -> String {
        format!("{}/v1.0{path}", self.at(GRAPH))
    }

    /// Whether a page address Graph gave is still Graph's.
    pub fn is_graph(&self, url: &str) -> bool {
        url.starts_with(&format!("{}/v1.0/", self.at(GRAPH)))
    }

    /// Whether `url` is an address of the Bot Connector our token may go
    /// to: https, one of Microsoft's hosts exactly, no user name, no other
    /// port, no query.
    pub fn service_ok(&self, url: &str) -> bool {
        if url.len() > 500 || url.bytes().any(|b| !b.is_ascii_graphic() || b == b'\\') {
            return false;
        }
        let Ok(u) = reqwest::Url::parse(url) else {
            return false;
        };
        if !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
        {
            return false;
        }
        if !self.base.is_empty() {
            return url == self.base || url.starts_with(&format!("{}/", self.base));
        }
        u.scheme() == "https"
            && u.port().is_none()
            && u.host_str().is_some_and(|h| SERVICE_HOSTS.contains(&h))
    }
}

// MARK: requests

/// Why a request to Microsoft failed, sorted by what to do about it.
#[derive(Debug)]
pub(crate) enum Fail {
    /// Worth trying again, after this long if they said.
    Later(Option<Duration>, String),
    /// The app's id or secret was refused.
    SignIn(String),
    /// The app isn't in that team (any more).
    Removed(String),
    /// Not allowed, or gone; trying again won't help.
    No(u16, String),
}

impl Fail {
    pub fn text(&self) -> &str {
        match self {
            Fail::Later(_, m) | Fail::SignIn(m) | Fail::Removed(m) | Fail::No(_, m) => m,
        }
    }
}

impl From<Fail> for anyhow::Error {
    fn from(f: Fail) -> Self {
        anyhow!("{}", f.text())
    }
}

/// Sorts an answer. Microsoft documents 412, 429 and 502 to 504 as worth
/// another try, and `BotNotInConversationRoster` as the app being gone.
pub(crate) fn sort(status: u16, wait: Option<Duration>, v: &Value) -> Result<Value, Fail> {
    if (200..300).contains(&status) {
        return Ok(v.clone());
    }
    let code = v["error"]["code"]
        .as_str()
        .or(v["error"].as_str())
        .unwrap_or("");
    let code: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_-.".contains(*c))
        .take(80)
        .collect();
    let said = if code.is_empty() {
        format!("Microsoft answered {status}")
    } else {
        format!("Microsoft answered {status} ({code})")
    };
    Err(match status {
        429 => Fail::Later(wait, format!("{said}: too many messages; waiting")),
        401 => Fail::SignIn(said),
        403 if code == "BotNotInConversationRoster" || code == "BotDisabledByAdmin" => {
            Fail::Removed(format!("{said}: the app isn't in that team"))
        }
        412 | 408 | 500..=599 => Fail::Later(wait, said),
        _ => Fail::No(status, said),
    })
}

/// One request to an address we chose or checked. Errors never carry the
/// token, the secret or the address.
pub(crate) async fn request(
    method: reqwest::Method,
    url: &str,
    token: Option<&str>,
    body: Body<'_>,
) -> Result<Value, Fail> {
    let dev = cfg!(debug_assertions);
    let lan = outbound::Lan::default();
    let lost = |e: anyhow::Error| Fail::Later(None, format!("Microsoft can't be reached: {e:#}"));
    let parsed = outbound::check_url(url, dev, &lan)
        .map_err(|_| Fail::No(0, "that address isn't Microsoft's".into()))?;
    let client = outbound::client(&parsed, dev, &lan, Duration::from_secs(30))
        .await
        .map_err(lost)?;
    let mut req = client.request(method, parsed);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    req = match body {
        Body::None => req,
        Body::Json(v) => req.json(v),
        Body::Form(f) => req
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                f.iter()
                    .map(|(k, v)| format!("{k}={}", enc(v)))
                    .collect::<Vec<_>>()
                    .join("&"),
            ),
    };
    let r = req
        .send()
        .await
        .map_err(|e| lost(anyhow!(e.without_url())))?;
    let status = r.status().as_u16();
    let wait = r
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| Duration::from_secs(s.min(3_600)));
    let v = outbound::json_capped(r, MAX_ANSWER).await;
    sort(status, wait, &v)
}

pub(crate) enum Body<'a> {
    None,
    Json(&'a Value),
    Form(&'a [(&'a str, &'a str)]),
}

// MARK: our tokens

/// The app's own identity at Microsoft.
#[derive(Clone)]
pub(crate) struct App {
    pub cloud: Cloud,
    pub tenant: String,
    pub client_id: String,
    pub secret: String,
}

type Tokens = Mutex<HashMap<(String, String, String), (String, Instant)>>;

fn tokens() -> &'static Tokens {
    static T: LazyLock<Tokens> = LazyLock::new(Default::default);
    &T
}

impl App {
    fn slot(&self, scope: &str) -> (String, String, String) {
        (
            format!("{}|{}", self.cloud.base, self.tenant),
            self.client_id.clone(),
            scope.to_string(),
        )
    }

    /// Forgets its tokens (refused, or the secret changed).
    pub fn forget(&self) {
        if let Ok(mut t) = tokens().lock() {
            for s in [BOT_SCOPE, GRAPH_SCOPE] {
                t.remove(&self.slot(s));
            }
        }
    }

    /// An access token, kept in memory until shortly before it ends.
    pub async fn token(&self, scope: &str) -> Result<String, Fail> {
        let slot = self.slot(scope);
        if let Ok(t) = tokens().lock() {
            if let Some((tok, until)) = t.get(&slot) {
                if Instant::now() < *until {
                    return Ok(tok.clone());
                }
            }
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.cloud.at(LOGIN),
            enc(&self.tenant)
        );
        let v = match request(
            reqwest::Method::POST,
            &url,
            None,
            Body::Form(&[
                ("grant_type", "client_credentials"),
                ("client_id", &self.client_id),
                ("client_secret", &self.secret),
                ("scope", scope),
            ]),
        )
        .await
        {
            // Entra answers 400 or 401 for a wrong tenant, id or secret.
            Err(Fail::No(_, m) | Fail::SignIn(m)) => {
                return Err(Fail::SignIn(format!(
                    "{m}: check the tenant, client_id and client_secret (a secret runs out on the date set in Entra)"
                )))
            }
            r => r?,
        };
        let tok = v["access_token"]
            .as_str()
            .filter(|t| {
                !t.is_empty() && t.len() < 16_384 && t.bytes().all(|b| b.is_ascii_graphic())
            })
            .ok_or_else(|| Fail::Later(None, "Microsoft gave no token".into()))?
            .to_string();
        let secs = v["expires_in"].as_u64().unwrap_or(600).min(86_400);
        if let Ok(mut t) = tokens().lock() {
            let until = Instant::now() + Duration::from_secs(secs.saturating_sub(300));
            t.insert(slot, (tok.clone(), until));
        }
        Ok(tok)
    }

    /// A request with our token; a refused token is made anew once.
    async fn call(
        &self,
        scope: &str,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Value, Fail> {
        for again in [true, false] {
            let t = self.token(scope).await?;
            let b = body.map_or(Body::None, Body::Json);
            match request(method.clone(), url, Some(&t), b).await {
                Err(Fail::SignIn(_)) if again => self.forget(),
                r => return r,
            }
        }
        Err(Fail::SignIn("Microsoft refused the app's token".into()))
    }

    /// The Bot Connector at `service`, an address an activity gave.
    pub async fn bot(
        &self,
        service: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Fail> {
        if !self.cloud.service_ok(service) {
            return Err(Fail::No(0, "that service address isn't Microsoft's".into()));
        }
        let url = format!("{}/v3{path}", service.trim_end_matches('/'));
        self.call(BOT_SCOPE, method, &url, body).await
    }

    /// Microsoft Graph, reading only. Waits out a short limit.
    pub async fn graph(&self, url: &str) -> Result<Value, Fail> {
        if !self.cloud.is_graph(url) {
            return Err(Fail::No(0, "that address isn't Graph's".into()));
        }
        let mut tries = 0u32;
        loop {
            match self
                .call(GRAPH_SCOPE, reqwest::Method::GET, url, None)
                .await
            {
                Err(Fail::Later(wait, m)) if tries < 3 => {
                    let w = wait.unwrap_or(Duration::from_secs(1 << tries));
                    if w > Duration::from_secs(60) {
                        return Err(Fail::Later(Some(w), m));
                    }
                    tokio::time::sleep(w).await;
                    tries += 1;
                }
                r => return r,
            }
        }
    }
}

/// A tenant's id, from its id or one of its domain names (which the
/// tenant's public OpenID document says the id of).
pub(crate) async fn tenant_id(cloud: &Cloud, tenant: &str) -> Result<String> {
    if is_guid(tenant) {
        return Ok(tenant.to_ascii_lowercase());
    }
    let ok = tenant.contains('.')
        && tenant.len() <= 253
        && tenant
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    ensure!(
        ok,
        "invalid: tenant is the Directory (tenant) ID from Entra, or a domain of it such as example.onmicrosoft.com"
    );
    let url = format!(
        "{}/{}/v2.0/.well-known/openid-configuration",
        cloud.at(LOGIN),
        enc(tenant)
    );
    let v = request(reqwest::Method::GET, &url, None, Body::None)
        .await
        .map_err(|f| anyhow!("invalid: Microsoft doesn't know {tenant}: {}", f.text()))?;
    v["issuer"]
        .as_str()
        .and_then(|i| i.split('/').find(|p| is_guid(p)))
        .map(str::to_ascii_lowercase)
        .with_context(|| format!("invalid: Microsoft didn't say the id of {tenant}"))
}

pub(crate) fn is_guid(t: &str) -> bool {
    t.len() == 36
        && t.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

// MARK: webhook tokens

/// One of Microsoft's signing keys.
#[derive(Clone, Debug)]
pub struct Key {
    n: Vec<u8>,
    e: Vec<u8>,
    endorsed: Vec<String>,
}

pub type Keys = HashMap<String, Key>;

/// Reads a JWKS document; keys that aren't RSA are left out.
pub fn read_keys(v: &Value) -> Keys {
    let b64 = |v: &Value| {
        URL_SAFE_NO_PAD
            .decode(v.as_str().unwrap_or("").trim_end_matches('='))
            .ok()
            .filter(|b| !b.is_empty())
    };
    v["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| k["kty"] == "RSA")
        .filter_map(|k| {
            let key = Key {
                n: b64(&k["n"])?,
                e: b64(&k["e"])?,
                endorsed: k["endorsements"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.as_str().map(str::to_string))
                    .collect(),
            };
            Some((k["kid"].as_str()?.to_string(), key))
        })
        .collect()
}

fn part(p: &str) -> Result<Value> {
    URL_SAFE_NO_PAD
        .decode(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .context("unauthorized: not a token")
}

/// The token of an `Authorization` header and, unchecked, the app it says
/// it is for and the key that signed it: only to find what to check with.
pub fn peek(authorization: &str) -> Result<(&str, String, String)> {
    let (scheme, token) = authorization.trim().split_once(' ').unwrap_or(("", ""));
    let token = token.trim();
    ensure!(
        scheme.eq_ignore_ascii_case("bearer") && token.len() <= 16_384,
        "unauthorized: no token from Microsoft"
    );
    let mut p = token.split('.');
    let (Some(h), Some(c), Some(_), None) = (p.next(), p.next(), p.next(), p.next()) else {
        bail!("unauthorized: not a token");
    };
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    Ok((token, text(&part(c)?["aud"]), text(&part(h)?["kid"])))
}

/// Checks a webhook's token fully; answers its claims. `now` in seconds.
pub fn verify(token: &str, keys: &Keys, app: &str, now: i64) -> Result<Value> {
    let (signed, sig) = token
        .rsplit_once('.')
        .context("unauthorized: not a token")?;
    let (head, claims) = signed
        .split_once('.')
        .context("unauthorized: not a token")?;
    let head = part(head)?;
    ensure!(
        head["alg"] == "RS256",
        "unauthorized: the token isn't signed with RS256"
    );
    let key = head["kid"]
        .as_str()
        .and_then(|k| keys.get(k))
        .context("unauthorized: the token's key isn't Microsoft's")?;
    let sig = URL_SAFE_NO_PAD
        .decode(sig)
        .map_err(|_| anyhow!("unauthorized: not a token"))?;
    RsaPublicKeyComponents {
        n: &key.n,
        e: &key.e,
    }
    .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &sig)
    .map_err(|_| anyhow!("unauthorized: the token's signature is wrong"))?;
    ensure!(
        key.endorsed.iter().any(|e| e == "msteams"),
        "forbidden: that key isn't endorsed for Teams"
    );
    let c = part(claims)?;
    ensure!(
        c["iss"] == ISSUER,
        "unauthorized: the token is from someone else"
    );
    ensure!(
        !app.is_empty() && c["aud"] == app,
        "unauthorized: the token is for another app"
    );
    let exp = c["exp"]
        .as_i64()
        .context("unauthorized: the token has no end")?;
    ensure!(
        now <= exp.saturating_add(SKEW),
        "unauthorized: the token is out of date"
    );
    if let Some(nbf) = c["nbf"].as_i64() {
        ensure!(
            now >= nbf.saturating_sub(SKEW),
            "unauthorized: the token isn't valid yet"
        );
    }
    Ok(c)
}

/// The service address a checked token names. Microsoft's documents spell
/// the claim `serviceUrl`, and its tokens `serviceurl`.
pub fn claimed_service(claims: &Value) -> Option<&str> {
    claims["serviceurl"]
        .as_str()
        .or(claims["serviceUrl"].as_str())
        .filter(|u| !u.is_empty())
}

#[derive(Clone)]
struct Kept {
    keys: Arc<Keys>,
    at: Instant,
}

type Cache = tokio::sync::Mutex<HashMap<String, (Option<Kept>, Option<Instant>)>>;

/// Microsoft's signing keys, kept for half a day; read again early when
/// `kid` is one we don't have (Microsoft changed its keys).
pub(crate) async fn keys(cloud: &Cloud, kid: &str) -> Result<Arc<Keys>> {
    static CACHE: LazyLock<Cache> = LazyLock::new(Default::default);
    let mut c = CACHE.lock().await;
    let (kept, tried) = c.entry(cloud.base.clone()).or_default();
    let usable = kept.clone().filter(|k| k.at.elapsed() < KEYS_MAX).map(|k| {
        (
            k.keys.contains_key(kid) && k.at.elapsed() < KEYS_FRESH,
            k.keys,
        )
    });
    if let Some((true, k)) = &usable {
        return Ok(k.clone());
    }
    if tried.is_none_or(|t| t.elapsed() >= KEYS_RETRY) {
        *tried = Some(Instant::now());
        match fetch_keys(cloud).await {
            Ok(k) => {
                let k = Arc::new(k);
                *kept = Some(Kept {
                    keys: k.clone(),
                    at: Instant::now(),
                });
                return Ok(k);
            }
            Err(e) => crate::report!("teams: Microsoft's keys can't be read: {e:#}"),
        }
    }
    usable
        .map(|(_, k)| k)
        .context("Microsoft's signing keys can't be read now")
}

async fn fetch_keys(cloud: &Cloud) -> Result<Keys> {
    let doc_url = if cloud.base.is_empty() {
        OPENID.to_string()
    } else {
        format!("{}/v1/.well-known/openidconfiguration", cloud.base)
    };
    let doc = request(reqwest::Method::GET, &doc_url, None, Body::None).await?;
    ensure!(doc["issuer"] == ISSUER, "the document names another issuer");
    let uri = doc["jwks_uri"].as_str().context("no jwks_uri")?;
    let home = if cloud.base.is_empty() {
        "https://login.botframework.com/".to_string()
    } else {
        format!("{}/", cloud.base)
    };
    ensure!(uri.starts_with(&home), "the keys are at another host");
    let keys = read_keys(&request(reqwest::Method::GET, uri, None, Body::None).await?);
    ensure!(!keys.is_empty(), "no keys");
    Ok(keys)
}

/// A signing key of a stand-in for Microsoft, for tests: its JWKS and
/// tokens signed with it. Debug builds only.
#[cfg(debug_assertions)]
pub struct TestKey {
    pair: aws_lc_rs::rsa::KeyPair,
    kid: String,
}

#[cfg(debug_assertions)]
impl TestKey {
    /// A new key, made now.
    pub fn new(kid: &str) -> TestKey {
        TestKey {
            pair: aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048)
                .expect("a key"),
            kid: kid.into(),
        }
    }

    pub fn jwks(&self, endorsements: &[&str]) -> Value {
        use aws_lc_rs::signature::KeyPair;
        // The DER of a 2048-bit key: the modulus after nine bytes, and the
        // exponent, 65537, last.
        let der = self.pair.public_key().as_ref();
        let b = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
        json!({"keys": [{"kty": "RSA", "use": "sig", "kid": self.kid, "x5t": self.kid,
            "n": b(&der[9..265]),
            "e": b(&der[der.len() - 3..]),
            "endorsements": endorsements}]})
    }

    pub fn sign(&self, claims: &Value) -> String {
        self.sign_as("RS256", claims)
    }

    pub fn sign_as(&self, alg: &str, claims: &Value) -> String {
        let head = json!({"typ": "JWT", "alg": alg, "kid": self.kid});
        let b = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let t = format!("{}.{}", b(&head), b(claims));
        let mut sig = vec![0; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &aws_lc_rs::signature::RSA_PKCS1_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                t.as_bytes(),
                &mut sig,
            )
            .expect("signed");
        format!("{t}.{}", URL_SAFE_NO_PAD.encode(sig))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "11111111-2222-4333-8444-555555555555";
    const NOW: i64 = 1_800_000_000;

    fn claims() -> Value {
        json!({"iss": ISSUER, "aud": APP, "nbf": NOW - 10, "exp": NOW + 3_600,
            "serviceurl": "https://smba.trafficmanager.net/emea/"})
    }

    #[test]
    fn tokens_are_checked() {
        let k = TestKey::new("k1");
        let keys = read_keys(&k.jwks(&["msteams", "webchat"]));
        let ok = |c: &Value, now| verify(&k.sign(c), &keys, APP, now);
        let no = |r: Result<Value>| r.unwrap_err().to_string();
        let c = ok(&claims(), NOW).unwrap();
        assert_eq!(
            claimed_service(&c),
            Some("https://smba.trafficmanager.net/emea/")
        );
        let with = |f: &str, v: Value| {
            let mut c = claims();
            c[f] = v;
            c
        };
        assert!(no(ok(&with("aud", json!("other")), NOW)).contains("another app"));
        assert!(no(ok(&with("aud", json!([APP])), NOW)).contains("another app"));
        assert!(
            no(verify(&k.sign(&with("aud", json!(""))), &keys, "", NOW)).contains("another app")
        );
        assert!(
            no(ok(&with("iss", json!("https://sts.windows.net/x/")), NOW)).contains("someone else")
        );
        assert!(no(ok(&with("exp", Value::Null), NOW)).contains("no end"));
        assert!(ok(&claims(), NOW + 3_600 + SKEW).is_ok());
        assert!(no(ok(&claims(), NOW + 3_601 + SKEW)).contains("out of date"));
        assert!(ok(&claims(), NOW - 10 - SKEW).is_ok());
        assert!(no(ok(&claims(), NOW - 11 - SKEW)).contains("yet"));
        // Another key of the same name, a key we don't know, no endorsement.
        let other = TestKey::new("k1");
        assert!(no(verify(&other.sign(&claims()), &keys, APP, NOW)).contains("signature"));
        let stranger = TestKey::new("k2");
        assert!(
            no(verify(&stranger.sign(&claims()), &keys, APP, NOW)).contains("isn't Microsoft's")
        );
        let weak = read_keys(&k.jwks(&["webchat"]));
        assert!(no(verify(&k.sign(&claims()), &weak, APP, NOW)).starts_with("forbidden"));
        // Other algorithms, and a changed body.
        for alg in ["none", "HS256", "RS512", "PS256"] {
            assert!(no(verify(&k.sign_as(alg, &claims()), &keys, APP, NOW)).contains("RS256"));
        }
        let t = k.sign(&claims());
        let mut p: Vec<&str> = t.split('.').collect();
        let forged = URL_SAFE_NO_PAD.encode(with("exp", json!(NOW + 9_999_999)).to_string());
        p[1] = &forged;
        assert!(no(verify(&p.join("."), &keys, APP, NOW)).contains("signature"));
        for bad in ["", "a", "a.b", "a.b.c", "..", "e30.e30."] {
            assert!(verify(bad, &keys, APP, NOW).is_err(), "{bad}");
        }
        let h = format!("Bearer {t}");
        let (_, aud, kid) = peek(&h).unwrap();
        assert_eq!((aud.as_str(), kid.as_str()), (APP, "k1"));
        for bad in ["", "Basic x", "Bearer", "Bearer x", "Bearer a.b.c.d"] {
            assert!(no(peek(bad).map(|_| Value::Null)).starts_with("unauthorized"));
        }
    }

    #[test]
    fn tokens_go_to_microsoft_only() {
        let c = Cloud::default();
        for good in [
            "https://smba.trafficmanager.net/emea/",
            "https://smba.trafficmanager.net/jp/0f0f0f0f-0000-4000-8000-000000000000/",
            "https://smba.infra.gcc.teams.microsoft.com/teams",
        ] {
            assert!(c.service_ok(good), "{good}");
        }
        for bad in [
            "http://smba.trafficmanager.net/emea/",
            "https://smba.trafficmanager.net.evil.example.com/",
            "https://evil.trafficmanager.net/",
            "https://smba.trafficmanager.net@evil.example.com/",
            "https://u:p@smba.trafficmanager.net/",
            "https://smba.trafficmanager.net:8443/",
            "https://smba.trafficmanager.net/?x=https://a",
            "https://smba.trafficmanager.net/#x",
            "https://smba.trafficmanager.net\\@evil.example.com/",
            "https://evil.example.com/smba.trafficmanager.net",
            "http://127.0.0.1:9000/",
            "",
        ] {
            assert!(!c.service_ok(bad), "{bad}");
        }
        assert!(c.is_graph("https://graph.microsoft.com/v1.0/teams/x"));
        assert!(!c.is_graph("https://graph.microsoft.com.example.com/v1.0/teams/x"));
        let t = Cloud::new("http://127.0.0.1:9000/").unwrap();
        assert!(t.service_ok("http://127.0.0.1:9000/emea/"));
        assert!(!t.service_ok("http://127.0.0.1:90001/"));
        assert!(!t.service_ok("https://smba.trafficmanager.net/emea/"));
        for bad in [
            "http://127.0.0.1:9000/x",
            "http://127.0.0.1:9@evil.example.com",
            "http://localhost:9000",
            "https://example.com",
        ] {
            assert!(Cloud::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers_are_sorted() {
        let e = |c: &str| json!({"error": {"code": c, "message": "x"}});
        let w = Some(Duration::from_secs(7));
        assert!(sort(201, None, &json!({"id": "1"})).is_ok());
        assert!(
            matches!(sort(429, w, &Value::Null), Err(Fail::Later(Some(d), _)) if d.as_secs() == 7)
        );
        for s in [412, 500, 502, 503, 504] {
            assert!(matches!(
                sort(s, None, &Value::Null),
                Err(Fail::Later(None, _))
            ));
        }
        assert!(matches!(
            sort(403, None, &e("BotNotInConversationRoster")),
            Err(Fail::Removed(_))
        ));
        assert!(matches!(
            sort(403, None, &e("Forbidden")),
            Err(Fail::No(403, _))
        ));
        assert!(matches!(
            sort(404, None, &Value::Null),
            Err(Fail::No(404, _))
        ));
        assert!(matches!(
            sort(401, None, &Value::Null),
            Err(Fail::SignIn(_))
        ));
        assert!(is_guid(APP) && !is_guid("11111111-2222-4333-8444-55555555555"));
    }
}
