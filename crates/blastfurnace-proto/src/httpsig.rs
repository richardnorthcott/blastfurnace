// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! HTTP Message Signatures (RFC 9421), the subset servers use to sign the
//! requests they send each other (spec §14.3).
//!
//! One signature, labelled `bf`, covers `@method`, `@target-uri`,
//! `content-digest` (RFC 9530, SHA-256 of the body, also for an empty
//! body) and `blastfurnace-from` (the sending server's federation domain),
//! with the parameters `created`, `expires`, `nonce`, `keyid` and `tag`.
//! The signature is the hybrid Ed25519 + ML-DSA-65 signature of
//! [`crate::keys`] over the RFC 9421 signature base, with context
//! [`CTX`]. Only the shape and time are checked here; finding the key for
//! `keyid` and remembering nonces are the receiver's job.

use crate::keys::{DeviceKey, PublicDeviceKey};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use sha2::{Digest, Sha256};

/// The signature context of a request signature.
pub const CTX: &[u8] = b"blastfurnace-federation-http-v1";
/// The label of the signature in `Signature-Input` and `Signature`.
pub const LABEL: &str = "bf";
/// The `tag` parameter: says what the signature is for (RFC 9421 §2.3).
pub const TAG: &str = "blastfurnace-federation-v1";
/// The header naming the sending server's federation domain.
pub const FROM_HEADER: &str = "blastfurnace-from";
/// The components every signature covers, in this order.
pub const COVERED: [&str; 4] = ["@method", "@target-uri", "content-digest", FROM_HEADER];
/// How long a signature is valid: `expires` at most this long after `created`.
pub const MAX_LIFETIME_S: i64 = 300;
/// How far a `created` may be ahead of the receiver's clock.
pub const MAX_SKEW_S: i64 = 300;
/// The tag of a request that travels through a hub's relay (spec §16.5):
/// it may wait there for days, so it may live up to
/// [`MAX_RELAY_LIFETIME_S`]. A receiver accepts it only when it took it
/// from the relay, never when it arrives directly.
pub const RELAY_TAG: &str = "blastfurnace-federation-relay-v1";
/// A relayed request lives at most 7 days, the relay's retention.
pub const MAX_RELAY_LIFETIME_S: i64 = 7 * 24 * 3600;
/// The tag of a request a server sends a hub (spec §16.2).
pub const HUB_TAG: &str = "blastfurnace-hub-v1";

fn std_b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// `Content-Digest` of a body (RFC 9530): `sha-256=:<base64>:`.
pub fn content_digest(body: &[u8]) -> String {
    format!("sha-256=:{}:", std_b64(&Sha256::digest(body)))
}

/// The headers that carry a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headers {
    pub signature_input: String,
    pub signature: String,
    pub content_digest: String,
    pub from: String,
}

/// The parameters of a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    pub covered: Vec<String>,
    pub created: i64,
    pub expires: i64,
    pub nonce: String,
    pub keyid: String,
    pub tag: String,
}

impl Params {
    /// The serialized inner list with its parameters (RFC 9421 §2.3), as it
    /// appears in `Signature-Input` and as `@signature-params`.
    pub fn serialize(&self) -> String {
        let items: Vec<String> = self.covered.iter().map(|c| format!("\"{c}\"")).collect();
        format!(
            "({});created={};expires={};nonce=\"{}\";keyid=\"{}\";tag=\"{}\"",
            items.join(" "),
            self.created,
            self.expires,
            self.nonce,
            self.keyid,
            self.tag
        )
    }
}

/// The signature base (RFC 9421 §2.5) of a request.
pub fn base(
    p: &Params,
    method: &str,
    target_uri: &str,
    content_digest: &str,
    from: &str,
) -> Result<String> {
    let mut lines = Vec::new();
    for c in &p.covered {
        let v = match c.as_str() {
            "@method" => method.to_ascii_uppercase(),
            "@target-uri" => target_uri.to_string(),
            "content-digest" => content_digest.trim().to_string(),
            FROM_HEADER => from.trim().to_string(),
            other => bail!("unsigned: component {other} isn't supported"),
        };
        ensure!(
            !v.contains('\n') && !v.contains('\r'),
            "unsigned: a component holds a line break"
        );
        lines.push(format!("\"{c}\": {v}"));
    }
    lines.push(format!("\"@signature-params\": {}", p.serialize()));
    Ok(lines.join("\n"))
}

/// Sign a request. `now` is in seconds.
#[allow(clippy::too_many_arguments)]
pub fn sign(
    key: &DeviceKey,
    keyid: &str,
    method: &str,
    target_uri: &str,
    from: &str,
    body: &[u8],
    now: i64,
    nonce: &str,
) -> Headers {
    sign_tagged(
        key,
        keyid,
        method,
        target_uri,
        from,
        body,
        now,
        nonce,
        TAG,
        MAX_LIFETIME_S,
    )
}

/// Sign a request with another tag and lifetime ([`RELAY_TAG`],
/// [`HUB_TAG`]). `now` and `lifetime` are in seconds.
#[allow(clippy::too_many_arguments)]
pub fn sign_tagged(
    key: &DeviceKey,
    keyid: &str,
    method: &str,
    target_uri: &str,
    from: &str,
    body: &[u8],
    now: i64,
    nonce: &str,
    tag: &str,
    lifetime: i64,
) -> Headers {
    let p = Params {
        covered: COVERED.iter().map(|s| s.to_string()).collect(),
        created: now,
        expires: now + lifetime,
        nonce: nonce.to_string(),
        keyid: keyid.to_string(),
        tag: tag.to_string(),
    };
    let digest = content_digest(body);
    let b = base(&p, method, target_uri, &digest, from).expect("our own components");
    let sig = key.sign(CTX, b.as_bytes());
    Headers {
        signature_input: format!("{LABEL}={}", p.serialize()),
        signature: format!("{LABEL}=:{}:", std_b64(&sig)),
        content_digest: digest,
        from: from.to_string(),
    }
}

/// Split a structured-field dictionary into its top-level members, keeping
/// commas inside quotes and parentheses.
fn members(s: &str) -> Vec<(String, String)> {
    let (mut out, mut cur, mut depth, mut quoted) = (vec![], String::new(), 0, false);
    let mut prev = '\0';
    for ch in s.chars() {
        match ch {
            '"' if prev != '\\' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                out.push(std::mem::take(&mut cur));
                prev = ch;
                continue;
            }
            _ => {}
        }
        cur.push(ch);
        prev = ch;
    }
    out.push(cur);
    out.into_iter()
        .filter_map(|m| {
            let m = m.trim();
            let (k, v) = m.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

fn member(header: &str, label: &str) -> Result<String> {
    members(header)
        .into_iter()
        .find(|(k, _)| k == label)
        .map(|(_, v)| v)
        .with_context(|| format!("unsigned: no signature labelled {label}"))
}

fn sf_string(v: &str) -> Result<String> {
    let inner = v
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .context("unsigned: expected a quoted string")?;
    ensure!(
        !inner.contains('"') && !inner.contains('\\') && inner.is_ascii(),
        "unsigned: unsupported string"
    );
    Ok(inner.to_string())
}

/// Parse the `bf` member of `Signature-Input`.
pub fn parse_input(header: &str) -> Result<Params> {
    let v = member(header, LABEL)?;
    let close = v.find(')').context("unsigned: bad Signature-Input")?;
    let list = v
        .get(..close)
        .and_then(|l| l.strip_prefix('('))
        .context("unsigned: bad Signature-Input")?;
    let covered: Vec<String> = list
        .split_whitespace()
        .map(sf_string)
        .collect::<Result<_>>()?;
    let mut p = Params {
        covered,
        created: 0,
        expires: 0,
        nonce: String::new(),
        keyid: String::new(),
        tag: String::new(),
    };
    for param in v[close + 1..].split(';').filter(|x| !x.trim().is_empty()) {
        let (k, val) = param
            .trim()
            .split_once('=')
            .context("unsigned: bad parameter")?;
        match k {
            "created" => p.created = val.parse().context("unsigned: bad created")?,
            "expires" => p.expires = val.parse().context("unsigned: bad expires")?,
            "nonce" => p.nonce = sf_string(val)?,
            "keyid" => p.keyid = sf_string(val)?,
            "tag" => p.tag = sf_string(val)?,
            "alg" => bail!("unsigned: alg isn't used; the key decides the algorithm"),
            _ => {}
        }
    }
    Ok(p)
}

/// Parse the `bf` member of `Signature`: the signature bytes.
pub fn parse_signature(header: &str) -> Result<Vec<u8>> {
    let v = member(header, LABEL)?;
    let b = v
        .strip_prefix(':')
        .and_then(|v| v.strip_suffix(':'))
        .context("unsigned: bad Signature")?;
    base64::engine::general_purpose::STANDARD
        .decode(b)
        .context("unsigned: bad Signature")
}

/// A request's signature, checked for shape, time and body digest, ready
/// for the receiver to look up `params.keyid` and call [`Checked::verify`].
#[derive(Debug, Clone)]
pub struct Checked {
    pub params: Params,
    pub from: String,
    base: String,
    sig: Vec<u8>,
}

impl Checked {
    /// Verify the signature with the key `params.keyid` names.
    pub fn verify(&self, key: &PublicDeviceKey) -> Result<()> {
        key.verify(CTX, self.base.as_bytes(), &self.sig)
            .map_err(|e| anyhow::anyhow!("unsigned: the request signature doesn't verify ({e})"))
    }
}

/// Check a received request's signature headers: every required component
/// is covered, the tag is ours, `created` isn't in the future (beyond
/// [`MAX_SKEW_S`]), it hasn't expired, its lifetime is at most
/// [`MAX_LIFETIME_S`], it has a nonce and a keyid, and `Content-Digest`
/// matches the body. `now` is in seconds. Errors start `unsigned:`.
#[allow(clippy::too_many_arguments)]
pub fn check(
    method: &str,
    target_uri: &str,
    signature_input: Option<&str>,
    signature: Option<&str>,
    digest: Option<&str>,
    from: Option<&str>,
    body: &[u8],
    now: i64,
) -> Result<Checked> {
    check_tagged(
        method,
        target_uri,
        signature_input,
        signature,
        digest,
        from,
        body,
        now,
        &[(TAG, MAX_LIFETIME_S)],
    )
}

/// [`check`], accepting the tags in `tags`, each with the longest
/// lifetime allowed for it (seconds).
#[allow(clippy::too_many_arguments)]
pub fn check_tagged(
    method: &str,
    target_uri: &str,
    signature_input: Option<&str>,
    signature: Option<&str>,
    digest: Option<&str>,
    from: Option<&str>,
    body: &[u8],
    now: i64,
    tags: &[(&str, i64)],
) -> Result<Checked> {
    let (Some(si), Some(sg)) = (signature_input, signature) else {
        bail!("unsigned: this request needs an HTTP message signature");
    };
    let params = parse_input(si)?;
    for c in COVERED {
        ensure!(
            params.covered.iter().any(|x| x == c),
            "unsigned: the signature must cover {c}"
        );
    }
    let max_life = tags
        .iter()
        .find(|(t, _)| *t == params.tag)
        .map(|(_, l)| *l)
        .context("unsigned: wrong signature tag")?;
    ensure!(
        !params.nonce.is_empty() && params.nonce.len() <= 64,
        "unsigned: the signature needs a nonce"
    );
    ensure!(
        !params.keyid.is_empty() && params.keyid.len() <= 64,
        "unsigned: the signature needs a keyid"
    );
    ensure!(
        params.created <= now + MAX_SKEW_S,
        "unsigned: the signature is dated in the future"
    );
    ensure!(params.expires > now, "unsigned: the signature has expired");
    ensure!(
        params.expires > params.created && params.expires - params.created <= max_life,
        "unsigned: the signature lives too long"
    );
    let digest = digest.context("unsigned: the request needs a Content-Digest")?;
    ensure!(
        digest.trim() == content_digest(body),
        "unsigned: Content-Digest doesn't match the body"
    );
    let from = from
        .context("unsigned: the request needs Blastfurnace-From")?
        .trim()
        .to_string();
    let b = base(&params, method, target_uri, digest, &from)?;
    Ok(Checked {
        params,
        from,
        base: b,
        sig: parse_signature(sg)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(now: i64, body: &[u8]) -> (DeviceKey, Headers) {
        let k = DeviceKey::from_secret_bytes(&[5u8; 64]).unwrap();
        let h = sign(
            &k,
            "fk_test",
            "post",
            "https://beta.example/v1/federation/events",
            "alpha.example",
            body,
            now,
            "n1",
        );
        (k, h)
    }

    fn chk(h: &Headers, uri: &str, body: &[u8], now: i64) -> Result<Checked> {
        check(
            "POST",
            uri,
            Some(&h.signature_input),
            Some(&h.signature),
            Some(&h.content_digest),
            Some(&h.from),
            body,
            now,
        )
    }

    #[test]
    fn signs_and_verifies() {
        let uri = "https://beta.example/v1/federation/events";
        let (k, h) = signed(1_000, b"{}");
        assert_eq!(
            h.signature_input,
            "bf=(\"@method\" \"@target-uri\" \"content-digest\" \"blastfurnace-from\");created=1000;expires=1300;nonce=\"n1\";keyid=\"fk_test\";tag=\"blastfurnace-federation-v1\""
        );
        assert_eq!(
            h.content_digest,
            "sha-256=:RBNvo1WzZ4oRRq0W9+hknpT7T8If536DEMBg9hyq/4o=:"
        );
        let c = chk(&h, uri, b"{}", 1_010).unwrap();
        assert_eq!(c.params.keyid, "fk_test");
        assert_eq!(c.from, "alpha.example");
        c.verify(&k.public()).unwrap();
        // The base is RFC 9421's.
        assert!(c
            .base
            .starts_with("\"@method\": POST\n\"@target-uri\": https://beta.example/"));
        assert!(c.base.ends_with("tag=\"blastfurnace-federation-v1\""));
        // Another key doesn't verify it.
        assert!(c.verify(&DeviceKey::generate().public()).is_err());
    }

    #[test]
    fn refuses_tampering_and_old_signatures() {
        let uri = "https://beta.example/v1/federation/events";
        let (k, h) = signed(1_000, b"{}");
        // A changed body fails the digest.
        assert!(chk(&h, uri, b"{\"x\":1}", 1_010).is_err());
        // Another target fails the signature.
        let c = chk(&h, "https://beta.example/v1/federation/push", b"{}", 1_010).unwrap();
        assert!(c.verify(&k.public()).is_err());
        // Another sender fails the signature.
        let mut h2 = h.clone();
        h2.from = "evil.example".into();
        assert!(chk(&h2, uri, b"{}", 1_010)
            .unwrap()
            .verify(&k.public())
            .is_err());
        // Expired, and from the future.
        assert!(chk(&h, uri, b"{}", 1_300).is_err());
        assert!(chk(&h, uri, b"{}", 600).is_err());
        // Missing headers.
        assert!(check("POST", uri, None, None, None, None, b"{}", 1_010).is_err());
        let mut h3 = h.clone();
        h3.signature_input = h3.signature_input.replace(" \"blastfurnace-from\"", "");
        assert!(chk(&h3, uri, b"{}", 1_010).is_err());
        // A changed parameter changes the base, so the signature fails.
        let mut h4 = h.clone();
        h4.signature_input = h4.signature_input.replace("expires=1300", "expires=1299");
        assert!(chk(&h4, uri, b"{}", 1_010)
            .unwrap()
            .verify(&k.public())
            .is_err());
        // Too long a lifetime.
        let mut h5 = h.clone();
        h5.signature_input = h5.signature_input.replace("expires=1300", "expires=9999");
        assert!(chk(&h5, uri, b"{}", 1_010).is_err());
    }

    #[test]
    fn parses_dictionaries_with_other_members() {
        let p = parse_input(
            "sig1=(\"@method\");created=1, bf=(\"@method\" \"@target-uri\");created=5;expires=9;nonce=\"a,b\";keyid=\"k\";tag=\"t\"",
        )
        .unwrap();
        assert_eq!(p.covered, vec!["@method", "@target-uri"]);
        assert_eq!((p.created, p.expires), (5, 9));
        assert_eq!(p.nonce, "a,b");
        assert_eq!(parse_signature("x=:AA==:, bf=:AQI=:").unwrap(), vec![1, 2]);
    }
}
