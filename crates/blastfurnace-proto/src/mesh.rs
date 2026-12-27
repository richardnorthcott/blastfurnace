// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sealed messages between two servers over another network than the
//! internet (spec §18), such as Reticulum or a satellite service.
//!
//! The network carries opaque bytes, and isn't trusted with more. Whatever
//! encryption it has of its own is seldom post-quantum, so nothing is given
//! to it that isn't sealed here first. Signing and sealing every request on its own,
//! as the hub's relay does, costs about 8 KB each time, which is a minute of
//! LoRa airtime. Two servers therefore open a **session** once:
//!
//! 1. **Hello**: the initiator seals a fresh X-Wing key and a secret to the
//!    other server's relay key, signed with its federation key.
//! 2. **Welcome**: the other server seals its own secret to that fresh key,
//!    signed with its federation key over the hello it answers.
//! 3. Both derive one AES-256-GCM key per direction from the two secrets
//!    and the whole exchange. A message then costs [`OVERHEAD`] bytes.
//!
//! Both sides prove their pinned federation key (hybrid Ed25519 +
//! ML-DSA-65). The fresh key is dropped after the welcome, so a relay or
//! federation key stolen later doesn't open recorded traffic.

use crate::hub::RELAY_KEY_LEN;
use crate::keys::{DeviceKey, PublicDeviceKey};
use crate::seclog::{xwing_generate, xwing_open, xwing_seal};
use crate::{b64, canonical, unb64};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{ensure, Context, Result};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

/// The federation key's signature on a hello.
pub const HELLO_CTX: &[u8] = b"blastfurnace-mesh-hello-v1";
/// The federation key's signature on a welcome.
pub const WELCOME_CTX: &[u8] = b"blastfurnace-mesh-welcome-v1";
/// The federation key's signature on a contact card.
pub const CARD_CTX: &[u8] = b"blastfurnace-mesh-card-v1";
/// HPKE `info` of a sealed hello and welcome.
pub const HELLO_INFO: &[u8] = b"blastfurnace-mesh-hello-v1";
pub const WELCOME_INFO: &[u8] = b"blastfurnace-mesh-welcome-v1";
/// HKDF `info` of a session's keys.
pub const KEYS_INFO: &[u8] = b"blastfurnace-mesh-keys-v1";

/// The first byte of each message.
pub const HELLO: u8 = 1;
pub const WELCOME: u8 = 2;
pub const DATA: u8 = 3;

const SID: usize = 16;
const HEAD: usize = 1 + SID + 8;
/// What sealing adds to a message in an open session.
pub const OVERHEAD: usize = HEAD + 16;
/// X-Wing's encapsulated key.
const ENC: usize = 1120;
/// A hello is refused when it is dated further than this from the reader's
/// clock. Generous, because servers without internet have no time source;
/// a reader remembers the hellos it answered for this long.
pub const MAX_SKEW_MS: i64 = 24 * 3600 * 1000;
/// Messages one session may send before a new one is needed.
pub const MAX_MESSAGES: u64 = 1 << 32;
/// How far behind the newest message an older one may arrive.
const WINDOW: u64 = 1024;

/// The most networks a card names, and the longest address on one.
pub const MAX_ADDRESSES: usize = 16;
pub const MAX_ADDRESS: usize = 256;

/// A carrier's name, which is also its network's: lower-case letters,
/// digits and dashes.
pub fn valid_carrier(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=32).contains(&b.len())
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// An address on a carrier's network. Only the carrier knows what it means.
pub fn valid_address(a: &str) -> bool {
    (1..=MAX_ADDRESS).contains(&a.len()) && a.bytes().all(|b| b.is_ascii_graphic())
}

/// Where a server is on other networks, signed by its federation key: its
/// address on each and the relay key hellos are sealed to. Published in the
/// server's well-known document, or handed over as a file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub v: u32,
    pub domain: String,
    /// The server's ordinary address, which its federation peer entry has.
    pub url: String,
    /// The federation public key, base64url.
    pub key: String,
    /// Where it receives, by carrier: `{"reticulum": "3f…"}`.
    pub addresses: BTreeMap<String, String>,
    /// The X-Wing relay key, base64url.
    pub relay_key: String,
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

impl Card {
    fn bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("card serialises");
        v["sig"] = serde_json::Value::String(String::new());
        canonical::to_vec(&v)
    }

    pub fn sign(mut self, fed: &DeviceKey) -> Self {
        self.key = fed.public().to_b64();
        self.sig = b64(&fed.sign(CARD_CTX, &self.bytes()));
        self
    }

    /// The shape, and the signature by the key the card names. Whether that
    /// key is the domain's is for the caller to check.
    pub fn verify(&self) -> Result<PublicDeviceKey> {
        ensure!(self.v == 1, "invalid: unknown card version");
        ensure!(
            crate::federation::valid_domain(&self.domain),
            "invalid: bad domain in the card"
        );
        ensure!(
            self.url.starts_with("https://") || self.url.starts_with("http://"),
            "invalid: bad address in the card"
        );
        ensure!(
            (1..=MAX_ADDRESSES).contains(&self.addresses.len())
                && self
                    .addresses
                    .iter()
                    .all(|(n, a)| valid_carrier(n) && valid_address(a)),
            "invalid: bad carrier address in the card"
        );
        ensure!(
            unb64(&self.relay_key)?.len() == RELAY_KEY_LEN,
            "invalid: bad relay key in the card"
        );
        let k = PublicDeviceKey::from_b64(&self.key).context("invalid: bad key in the card")?;
        k.verify(CARD_CTX, &self.bytes(), &unb64(&self.sig)?)
            .context("forbidden: the card isn't signed by the key it names")?;
        Ok(k)
    }
}

fn put(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(b);
}

fn take<'a>(b: &mut &'a [u8]) -> Result<&'a [u8]> {
    ensure!(b.len() >= 2, "invalid: short mesh message");
    let n = u16::from_be_bytes([b[0], b[1]]) as usize;
    ensure!(b.len() >= 2 + n, "invalid: short mesh message");
    let (f, rest) = b[2..].split_at(n);
    *b = rest;
    Ok(f)
}

fn text(b: &[u8]) -> Result<String> {
    String::from_utf8(b.to_vec()).context("invalid: bad text in a mesh message")
}

fn sha(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// HKDF-SHA-256 (RFC 5869) to the initiator's and the responder's sending
/// keys.
fn derive(
    secret_i: &[u8],
    secret_r: &[u8],
    hello: &[u8],
    welcome: &[u8],
) -> [Zeroizing<[u8; 32]>; 2] {
    let salt = sha(&[sha(hello), sha(welcome)].concat());
    let ikm = Zeroizing::new([secret_i, secret_r].concat());
    let prk = Zeroizing::new(hmac(&salt, &[&ikm]));
    let a = Zeroizing::new(hmac(&*prk, &[KEYS_INFO, &[1]]));
    let b = Zeroizing::new(hmac(&*prk, &[&*a, KEYS_INFO, &[2]]));
    [a, b]
}

/// A hello waiting for its welcome.
pub struct Pending {
    peer: String,
    me: String,
    sid: [u8; SID],
    fresh: Zeroizing<Vec<u8>>,
    secret: Zeroizing<[u8; 32]>,
    hello: Vec<u8>,
}

/// Start a session with `peer`, whose relay key is `relay_key`: the hello to
/// send.
pub fn hello(
    fed: &DeviceKey,
    me: &str,
    peer: &str,
    relay_key: &str,
    now: i64,
) -> Result<(Pending, Vec<u8>)> {
    let rk = unb64(relay_key)?;
    ensure!(rk.len() == RELAY_KEY_LEN, "invalid: bad relay key");
    let (fresh, fresh_pub) = xwing_generate();
    let mut sid = [0u8; SID];
    let mut secret = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut sid);
    rand::rngs::OsRng.fill_bytes(&mut *secret);
    let mut body = Zeroizing::new(vec![]);
    put(&mut body, me.as_bytes());
    put(&mut body, peer.as_bytes());
    put(&mut body, &now.to_be_bytes());
    put(&mut body, &sid);
    put(&mut body, &*secret);
    put(&mut body, &fresh_pub);
    // Bound to the key it is sealed to, so the receiver can't pass it on.
    let sig = fed.sign(HELLO_CTX, &[&body[..], &sha(&rk)].concat());
    put(&mut body, &sig);
    let (enc, ct) = xwing_seal(&rk, HELLO_INFO, &[HELLO], &body)?;
    let blob = [&[HELLO][..], &enc, &ct].concat();
    let p = Pending {
        peer: peer.to_string(),
        me: me.to_string(),
        sid,
        fresh: Zeroizing::new(fresh),
        secret,
        hello: blob.clone(),
    };
    Ok((p, blob))
}

/// A hello that opened and is addressed to this server, before its
/// signature is checked.
pub struct Opened {
    pub from: String,
    pub at: i64,
    /// Identifies the hello, to answer each only once.
    pub id: [u8; 32],
    sid: [u8; SID],
    secret: Zeroizing<[u8; 32]>,
    fresh_pub: Vec<u8>,
    signed: Zeroizing<Vec<u8>>,
    sig: Vec<u8>,
    hello: Vec<u8>,
}

/// Open a hello with this server's relay key seed.
pub fn open_hello(seed: &[u8], me: &str, blob: &[u8], now: i64) -> Result<Opened> {
    ensure!(
        blob.len() > 1 + ENC && blob[0] == HELLO,
        "invalid: not a mesh hello"
    );
    let body = Zeroizing::new(
        xwing_open(
            seed,
            HELLO_INFO,
            &[HELLO],
            &blob[1..1 + ENC],
            &blob[1 + ENC..],
        )
        .context("forbidden: the hello doesn't open with this server's relay key")?,
    );
    let mut b = &body[..];
    let from = text(take(&mut b)?)?;
    let to = text(take(&mut b)?)?;
    let at = i64::from_be_bytes(take(&mut b)?.try_into().context("invalid: bad hello")?);
    let sid = take(&mut b)?.try_into().context("invalid: bad hello")?;
    let secret = Zeroizing::new(take(&mut b)?.try_into().context("invalid: bad hello")?);
    let fresh_pub = take(&mut b)?.to_vec();
    let n = body.len() - b.len();
    let sig = take(&mut b)?.to_vec();
    ensure!(b.is_empty(), "invalid: bad hello");
    ensure!(to == me, "forbidden: a hello for {to}");
    ensure!(
        (at - now).abs() <= MAX_SKEW_MS,
        "forbidden: the hello's date is more than a day from this server's clock"
    );
    ensure!(fresh_pub.len() == RELAY_KEY_LEN, "invalid: bad hello");
    let rk = crate::seclog::xwing_public(seed)?;
    Ok(Opened {
        from,
        at,
        id: sha(blob),
        sid,
        secret,
        fresh_pub,
        signed: Zeroizing::new([&body[..n], &sha(&rk)].concat()),
        sig,
        hello: blob.to_vec(),
    })
}

impl Opened {
    /// Check the hello against `peer`, the pinned federation key of
    /// [`Opened::from`], and answer it: the session and the welcome to send.
    pub fn welcome(
        self,
        fed: &DeviceKey,
        me: &str,
        peer: &PublicDeviceKey,
    ) -> Result<(Session, Vec<u8>)> {
        peer.verify(HELLO_CTX, &self.signed, &self.sig)
            .with_context(|| {
                format!(
                    "forbidden: the hello isn't signed with {}'s pinned key",
                    self.from
                )
            })?;
        let mut secret = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(&mut *secret);
        let mut body = Zeroizing::new(vec![]);
        put(&mut body, me.as_bytes());
        put(&mut body, self.from.as_bytes());
        put(&mut body, &self.id);
        put(&mut body, &*secret);
        let sig = fed.sign(WELCOME_CTX, &body);
        put(&mut body, &sig);
        let head = [&[WELCOME][..], &self.sid].concat();
        let (enc, ct) = xwing_seal(&self.fresh_pub, WELCOME_INFO, &head, &body)?;
        let blob = [&head[..], &enc, &ct].concat();
        let [i, r] = derive(&*self.secret, &*secret, &self.hello, &blob);
        Ok((Session::new(self.from, self.sid, r, i), blob))
    }
}

/// The session id a welcome or a data message names.
pub fn sid_of(blob: &[u8]) -> Option<[u8; SID]> {
    match blob.first() {
        Some(&WELCOME) | Some(&DATA) => blob.get(1..1 + SID)?.try_into().ok(),
        _ => None,
    }
}

impl Pending {
    pub fn sid(&self) -> [u8; SID] {
        self.sid
    }

    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// Take the welcome, checked against the peer's pinned federation key.
    pub fn finish(&self, peer: &PublicDeviceKey, blob: &[u8]) -> Result<Session> {
        ensure!(
            blob.len() > 1 + SID + ENC && blob[0] == WELCOME && blob[1..1 + SID] == self.sid,
            "invalid: not the welcome to this hello"
        );
        let (head, rest) = blob.split_at(1 + SID);
        let body = Zeroizing::new(
            xwing_open(&self.fresh, WELCOME_INFO, head, &rest[..ENC], &rest[ENC..])
                .context("forbidden: the welcome doesn't open")?,
        );
        let mut b = &body[..];
        let from = text(take(&mut b)?)?;
        let to = text(take(&mut b)?)?;
        let id = take(&mut b)?;
        let secret = take(&mut b)?;
        let n = body.len() - b.len();
        let sig = take(&mut b)?;
        ensure!(
            b.is_empty() && secret.len() == 32 && from == self.peer && to == self.me,
            "invalid: bad welcome"
        );
        ensure!(
            id == sha(&self.hello),
            "forbidden: the welcome answers another hello"
        );
        peer.verify(WELCOME_CTX, &body[..n], sig).with_context(|| {
            format!(
                "forbidden: the welcome isn't signed with {}'s pinned key",
                self.peer
            )
        })?;
        let [i, r] = derive(&*self.secret, secret, &self.hello, blob);
        Ok(Session::new(self.peer.clone(), self.sid, i, r))
    }
}

/// An open session with a peer.
pub struct Session {
    pub peer: String,
    sid: [u8; SID],
    send: Aes256Gcm,
    recv: Aes256Gcm,
    next: u64,
    /// The newest counter received plus one, and which of the [`WINDOW`]
    /// before it were.
    top: u64,
    seen: std::collections::BTreeSet<u64>,
}

fn nonce(n: u64) -> [u8; 12] {
    let mut x = [0u8; 12];
    x[4..].copy_from_slice(&n.to_be_bytes());
    x
}

impl Session {
    fn new(
        peer: String,
        sid: [u8; SID],
        send: Zeroizing<[u8; 32]>,
        recv: Zeroizing<[u8; 32]>,
    ) -> Self {
        Session {
            peer,
            sid,
            send: Aes256Gcm::new_from_slice(&*send).expect("32-byte key"),
            recv: Aes256Gcm::new_from_slice(&*recv).expect("32-byte key"),
            next: 0,
            top: 0,
            seen: Default::default(),
        }
    }

    pub fn sid(&self) -> [u8; SID] {
        self.sid
    }

    /// Whether the session has sent as much as it may.
    pub fn spent(&self) -> bool {
        self.next >= MAX_MESSAGES
    }

    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>> {
        ensure!(!self.spent(), "invalid: this mesh session is used up");
        let n = self.next;
        self.next += 1;
        let mut out = Vec::with_capacity(plain.len() + OVERHEAD);
        out.push(DATA);
        out.extend_from_slice(&self.sid);
        out.extend_from_slice(&n.to_be_bytes());
        let ct = self
            .send
            .encrypt(
                Nonce::from_slice(&nonce(n)),
                Payload {
                    msg: plain,
                    aad: &out,
                },
            )
            .map_err(|_| anyhow::anyhow!("sealing failed"))?;
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Open a message: authentic, for this session, and not seen before.
    pub fn open(&mut self, blob: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            blob.len() >= OVERHEAD && sid_of(blob) == Some(self.sid) && blob[0] == DATA,
            "invalid: not a message of this session"
        );
        let n = u64::from_be_bytes(blob[1 + SID..HEAD].try_into().expect("8 bytes"));
        ensure!(
            n < MAX_MESSAGES && n + WINDOW >= self.top && !self.seen.contains(&n),
            "forbidden: replayed mesh message"
        );
        let plain = self
            .recv
            .decrypt(
                Nonce::from_slice(&nonce(n)),
                Payload {
                    msg: &blob[HEAD..],
                    aad: &blob[..HEAD],
                },
            )
            .map_err(|_| anyhow::anyhow!("forbidden: a mesh message that doesn't open"))?;
        self.seen.insert(n);
        self.top = self.top.max(n + 1);
        let floor = self.top.saturating_sub(WINDOW);
        self.seen = self.seen.split_off(&floor);
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::relay_keypair;

    const NOW: i64 = 1_798_174_800_000;

    struct Side {
        fed: DeviceKey,
        seed: Vec<u8>,
        relay: String,
    }
    fn side() -> Side {
        let (seed, relay) = relay_keypair();
        Side {
            fed: DeviceKey::generate(),
            seed,
            relay,
        }
    }

    fn open(a: &Side, b: &Side) -> (Session, Session, Vec<u8>, Vec<u8>) {
        let (p, h) = hello(&a.fed, "alpha.example", "beta.example", &b.relay, NOW).unwrap();
        let o = open_hello(&b.seed, "beta.example", &h, NOW).unwrap();
        assert_eq!(o.from, "alpha.example");
        let (sb, w) = o.welcome(&b.fed, "beta.example", &a.fed.public()).unwrap();
        let sa = p.finish(&b.fed.public(), &w).unwrap();
        (sa, sb, h, w)
    }

    #[test]
    fn a_session_carries_messages_both_ways() {
        let (a, b) = (side(), side());
        let (mut sa, mut sb, h, w) = open(&a, &b);
        println!("hello {} bytes, welcome {} bytes", h.len(), w.len());
        // Nothing about who is talking shows.
        for blob in [&h, &w] {
            assert!(!blob.windows(5).any(|x| x == b"alpha" || x == b".exam"));
        }
        let m = sa.seal(b"launch plans").unwrap();
        assert_eq!(m.len(), 12 + OVERHEAD);
        assert!(!m.windows(6).any(|x| x == b"launch"));
        assert_eq!(sb.open(&m).unwrap(), b"launch plans");
        assert_eq!(sa.open(&sb.seal(b"ok").unwrap()).unwrap(), b"ok");
        // A side can't be fed its own message, or the same one twice.
        assert!(sa.open(&m).is_err());
        assert!(sb.open(&m).unwrap_err().to_string().contains("replayed"));
        // Any change is refused, and out of order is fine.
        let (m1, m2) = (sa.seal(b"1").unwrap(), sa.seal(b"2").unwrap());
        for i in 0..m1.len() {
            let mut t = m1.clone();
            t[i] ^= 1;
            assert!(sb.open(&t).is_err(), "byte {i}");
        }
        assert_eq!(sb.open(&m2).unwrap(), b"2");
        assert_eq!(sb.open(&m1).unwrap(), b"1");
        // Too far behind is a replay.
        let old = sa.seal(b"old").unwrap();
        for _ in 0..WINDOW + 1 {
            sb.open(&sa.seal(b"x").unwrap()).unwrap();
        }
        assert!(sb.open(&old).is_err());
        assert!(sb.seen.len() <= WINDOW as usize);
        // A forged counter at the very top is refused, not a crash.
        let mut top = sa.seal(b"y").unwrap();
        top[1 + SID..HEAD].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(sb.open(&top).unwrap_err().to_string().contains("replayed"));
    }

    #[test]
    fn only_the_pinned_servers_open_a_session() {
        let (a, b, c) = (side(), side(), side());
        let (p, h) = hello(&a.fed, "alpha.example", "beta.example", &b.relay, NOW).unwrap();
        // Sealed to Beta: nobody else opens it, and Beta only as itself.
        assert!(open_hello(&c.seed, "beta.example", &h, NOW).is_err());
        assert!(open_hello(&b.seed, "gamma.example", &h, NOW).is_err());
        assert!(open_hello(&b.seed, "beta.example", &h, NOW + MAX_SKEW_MS + 1).is_err());
        let open = || open_hello(&b.seed, "beta.example", &h, NOW).unwrap();
        // Signed with another key than the one pinned for Alpha.
        assert!(open()
            .welcome(&b.fed, "beta.example", &c.fed.public())
            .is_err());
        // A welcome from someone who isn't Beta, for another hello, or
        // changed on the way.
        let (_, fake) = open()
            .welcome(&c.fed, "beta.example", &a.fed.public())
            .unwrap();
        assert!(p.finish(&b.fed.public(), &fake).is_err());
        let (_, w) = open()
            .welcome(&b.fed, "beta.example", &a.fed.public())
            .unwrap();
        let (other, _) = hello(&a.fed, "alpha.example", "beta.example", &b.relay, NOW).unwrap();
        assert!(other.finish(&b.fed.public(), &w).is_err());
        for i in [0, 5, 40, w.len() - 1] {
            let mut t = w.clone();
            t[i] ^= 1;
            assert!(p.finish(&b.fed.public(), &t).is_err());
        }
        // Beta can't pass Alpha's hello on to Gamma as Alpha's.
        let o = open();
        let body = [&o.signed[..o.signed.len() - 32], &{
            let mut s = vec![];
            put(&mut s, &o.sig);
            s
        }]
        .concat();
        let (enc, ct) = xwing_seal(&unb64(&c.relay).unwrap(), HELLO_INFO, &[HELLO], &body).unwrap();
        let moved = [&[HELLO][..], &enc, &ct].concat();
        let o = open_hello(&c.seed, "beta.example", &moved, NOW).unwrap();
        assert!(o.welcome(&c.fed, "beta.example", &a.fed.public()).is_err());
        // Garbage of any length is an error, never a panic.
        for n in [0, 1, 20, 200, 1121, 1137, 1200, 3000] {
            for kind in [HELLO, WELCOME, DATA, 9] {
                let g = vec![kind; n];
                assert!(open_hello(&b.seed, "beta.example", &g, NOW).is_err());
                assert!(p.finish(&b.fed.public(), &g).is_err());
            }
        }
        p.finish(&b.fed.public(), &w).unwrap();
    }

    #[test]
    fn cards_are_signed() {
        let a = side();
        let c = Card {
            v: 1,
            domain: "alpha.example".into(),
            url: "https://alpha.example".into(),
            key: String::new(),
            addresses: [("reticulum".into(), "0123456789abcdef".into())].into(),
            relay_key: a.relay.clone(),
            at: NOW,
            sig: String::new(),
        }
        .sign(&a.fed);
        assert_eq!(c.verify().unwrap(), a.fed.public());
        let mut t = c.clone();
        t.addresses.insert("sat".into(), "12".into());
        assert!(t.verify().is_err());
        for (name, address) in [("", "1"), ("A", "1"), ("-a", "1"), ("a", ""), ("a", "b c")] {
            let mut t = c.clone();
            t.addresses.insert(name.into(), address.into());
            assert!(t.sign(&a.fed).verify().is_err(), "{name:?} {address:?}");
        }
        let mut t = c.clone();
        t.key = side().fed.public().to_b64();
        assert!(t.verify().is_err());
    }
}
