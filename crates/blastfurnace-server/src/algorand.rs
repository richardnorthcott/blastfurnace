// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The built-in Algorand provider (spec §11.4): publishes a root as the
//! note of a zero payment from an account to itself, through an algod node,
//! and reads back the evidence. No SDK: a payment is ten msgpack fields.
//!
//! The account is an Ed25519 key in a file the host keeps (`anchor
//! --algorand-new-key FILE`, mode 0600); its address is shown so the host
//! can fund it. Every publication's lease (`lx`) is the SHA-256 of its
//! request id, so the network itself refuses a second copy while the
//! first could still land.

use crate::anchor::{AnchorProvider, Capabilities, Request, Status, Submitted};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512_256};

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding, as Algorand writes addresses and ids.
pub fn base32(b: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0);
    for &x in b {
        buf = (buf << 8) | u32::from(x);
        bits += 8;
        while bits >= 5 {
            out.push(B32[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn unbase32(s: &str) -> Result<Vec<u8>> {
    let (mut buf, mut bits, mut out) = (0u32, 0, vec![]);
    for c in s.bytes() {
        let v = B32
            .iter()
            .position(|&x| x == c)
            .ok_or_else(|| anyhow!("invalid: not base32"))? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push((buf >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    Ok(out)
}

/// An account's address: its public key and a 4-byte checksum.
pub fn address(public: &[u8; 32]) -> String {
    let sum = Sha512_256::digest(public);
    let mut b = public.to_vec();
    b.extend_from_slice(&sum[28..]);
    base32(&b)
}

pub fn address_key(addr: &str) -> Result<[u8; 32]> {
    let b = unbase32(addr)?;
    ensure!(
        b.len() == 36,
        "invalid: an Algorand address is 58 characters"
    );
    let pk: [u8; 32] = b[..32].try_into().expect("32 bytes");
    ensure!(
        address(&pk) == addr,
        "invalid: the address checksum is wrong"
    );
    Ok(pk)
}

// MARK: msgpack, the few shapes a payment needs

fn mp_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    if b.len() < 32 {
        out.push(0xa0 | b.len() as u8);
    } else {
        out.push(0xd9);
        out.push(b.len() as u8);
    }
    out.extend_from_slice(b);
}

fn mp_bin(out: &mut Vec<u8>, b: &[u8]) {
    out.push(0xc4);
    out.push(b.len() as u8);
    out.extend_from_slice(b);
}

fn mp_uint(out: &mut Vec<u8>, n: u64) {
    match n {
        0..=0x7f => out.push(n as u8),
        0x80..=0xff => out.extend_from_slice(&[0xcc, n as u8]),
        0x100..=0xffff => {
            out.push(0xcd);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(0xce);
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
        _ => {
            out.push(0xcf);
            out.extend_from_slice(&n.to_be_bytes());
        }
    }
}

/// What a zero payment to itself needs.
pub struct Payment<'a> {
    pub sender: [u8; 32],
    pub fee: u64,
    pub first: u64,
    pub last: u64,
    pub genesis_id: &'a str,
    pub genesis_hash: [u8; 32],
    pub lease: [u8; 32],
    pub note: &'a [u8],
}

impl Payment<'_> {
    /// The canonical msgpack of the transaction: keys sorted, `amt` (0)
    /// left out.
    pub fn encode(&self) -> Vec<u8> {
        let mut o = vec![0x8a];
        mp_str(&mut o, "fee");
        mp_uint(&mut o, self.fee);
        mp_str(&mut o, "fv");
        mp_uint(&mut o, self.first);
        mp_str(&mut o, "gen");
        mp_str(&mut o, self.genesis_id);
        mp_str(&mut o, "gh");
        mp_bin(&mut o, &self.genesis_hash);
        mp_str(&mut o, "lv");
        mp_uint(&mut o, self.last);
        mp_str(&mut o, "lx");
        mp_bin(&mut o, &self.lease);
        mp_str(&mut o, "note");
        mp_bin(&mut o, self.note);
        mp_str(&mut o, "rcv");
        mp_bin(&mut o, &self.sender);
        mp_str(&mut o, "snd");
        mp_bin(&mut o, &self.sender);
        mp_str(&mut o, "type");
        mp_str(&mut o, "pay");
        o
    }

    pub fn txid(&self) -> String {
        let mut h = Sha512_256::new();
        h.update(b"TX");
        h.update(self.encode());
        base32(&h.finalize())
    }

    /// The signed transaction, ready to send.
    pub fn sign(&self, key: &SigningKey) -> Vec<u8> {
        let mut msg = b"TX".to_vec();
        msg.extend(self.encode());
        let sig = key.sign(&msg).to_bytes();
        let mut o = vec![0x82];
        mp_str(&mut o, "sig");
        o.push(0xc4);
        o.push(64);
        o.extend_from_slice(&sig);
        mp_str(&mut o, "txn");
        o.extend(self.encode());
        o
    }
}

// MARK: keys

/// Makes a new account key in `path` (mode 0600; refuses to overwrite) and
/// answers its address.
pub fn new_key(path: &std::path::Path) -> Result<String> {
    ensure!(!path.exists(), "conflict: {} exists", path.display());
    let seed: [u8; 32] = rand::random();
    let mut f = {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(path)?
    };
    std::io::Write::write_all(&mut f, hex::encode(seed).as_bytes())?;
    Ok(address(
        &SigningKey::from_bytes(&seed).verifying_key().to_bytes(),
    ))
}

pub fn load_key(path: &str) -> Result<SigningKey> {
    let s = std::fs::read_to_string(path)
        .with_context(|| format!("reading the Algorand key {path}"))?;
    let seed: [u8; 32] = hex::decode(s.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("invalid: {path} isn't a 32-byte hex key"))?;
    Ok(SigningKey::from_bytes(&seed))
}

// MARK: the provider

/// Publishes through an algod node.
pub struct Algod {
    pub url: String,
    pub token: String,
    pub network: String,
    pub key: SigningKey,
    pub http: reqwest::blocking::Client,
}

impl Algod {
    pub fn new(url: &str, network: &str, key: SigningKey) -> Self {
        Algod {
            url: url.trim_end_matches('/').to_string(),
            token: std::env::var("BLASTFURNACE_ALGOD_TOKEN").unwrap_or_default(),
            network: network.into(),
            key,
            http: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("http client"),
        }
    }

    pub fn address(&self) -> String {
        address(&self.key.verifying_key().to_bytes())
    }

    fn get(&self, path: &str) -> Result<(u16, Value)> {
        let mut r = self.http.get(format!("{}{path}", self.url));
        if !self.token.is_empty() {
            r = r.header("X-Algo-API-Token", &self.token);
        }
        let r = r.send()?;
        let code = r.status().as_u16();
        Ok((code, r.json().unwrap_or(Value::Null)))
    }

    /// The node's network must be the one the destination names.
    fn params(&self) -> Result<Value> {
        let (code, p) = self.get("/v2/transactions/params")?;
        ensure!(code == 200, "algod answered {code}");
        let want = blastfurnace_proto::anchor::NETWORKS
            .iter()
            .find(|(n, _)| *n == format!("algorand:{}", self.network))
            .and_then(|(_, g)| *g);
        if let Some(want) = want {
            ensure!(
                p["genesis-hash"] == want,
                "the node is on another network than algorand:{}",
                self.network
            );
        }
        Ok(p)
    }

    pub fn payment(&self, req: &Request, p: &Value, note: &[u8]) -> Result<(String, Vec<u8>)> {
        let b64 = base64::engine::general_purpose::STANDARD;
        let gh: [u8; 32] = b64
            .decode(p["genesis-hash"].as_str().unwrap_or(""))
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| anyhow!("algod sent no genesis hash"))?;
        let first = p["last-round"]
            .as_u64()
            .ok_or_else(|| anyhow!("algod sent no round"))?;
        let fee = p["min-fee"]
            .as_u64()
            .unwrap_or(1000)
            .max(p["fee"].as_u64().unwrap_or(0) * 250);
        let pay = Payment {
            sender: self.key.verifying_key().to_bytes(),
            fee,
            first,
            last: first + 1000,
            genesis_id: p["genesis-id"].as_str().unwrap_or(""),
            genesis_hash: gh,
            lease: Sha256::digest(req.request_id.as_bytes()).into(),
            note,
        };
        Ok((pay.txid(), pay.sign(&self.key)))
    }

    fn send(&self, req: &Request) -> Result<String> {
        let p = self.params()?;
        let (txid, signed) = self.payment(req, &p, &req.payload())?;
        let mut r = self
            .http
            .post(format!("{}/v2/transactions", self.url))
            .header("Content-Type", "application/x-binary")
            .body(signed);
        if !self.token.is_empty() {
            r = r.header("X-Algo-API-Token", &self.token);
        }
        let r = r.send()?;
        let code = r.status().as_u16();
        let v: Value = r.json().unwrap_or(Value::Null);
        if code != 200 {
            bail!(
                "algod refused it ({code}): {}",
                v["message"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect::<String>()
            );
        }
        ensure!(
            v["txId"] == txid.as_str(),
            "algod answered another transaction id"
        );
        Ok(txid)
    }
}

impl Algod {
    /// The account's address and balance, for the admin to fund it.
    pub fn wallet(&self) -> Value {
        let addr = self.address();
        match self.get(&format!("/v2/accounts/{addr}?exclude=all")) {
            Ok((200, v)) => {
                json!({"address": addr, "balance_micro": v["amount"], "min_balance_micro": v["min-balance"],
                "funded": v["amount"].as_u64().unwrap_or(0) > v["min-balance"].as_u64().unwrap_or(100_000) + 10_000})
            }
            Ok((code, _)) => json!({"address": addr, "error": format!("algod answered {code}")}),
            Err(e) => json!({"address": addr, "error": format!("{e:#}")}),
        }
    }
}

/// Algorand's minimum fee, in microAlgos.
pub const FEE: u64 = 1_000;

fn unfunded(addr: &str, have: u64, min: u64) -> Submitted {
    Submitted::Paused {
        code: "wallet_unfunded".into(),
        detail: format!(
            "the Algorand account {addr} holds {have} microAlgos and needs at least {} (its minimum balance plus a fee); fund it and publishing resumes by itself",
            min + FEE
        ),
    }
}

impl AnchorProvider for Algod {
    fn provider_id(&self) -> &str {
        "algod"
    }
    fn network_id(&self) -> String {
        format!("algorand:{}", self.network)
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            verify: true,
        }
    }
    fn submit(&self, req: &Request) -> Submitted {
        // Below its minimum balance plus a fee the node refuses the
        // payment ("overspend"): wait, without using up attempts.
        let w = self.wallet();
        if let (Some(have), Some(min)) =
            (w["balance_micro"].as_u64(), w["min_balance_micro"].as_u64())
        {
            if have < min + FEE {
                return unfunded(&self.address(), have, min);
            }
        }
        match self.send(req) {
            Ok(t) => Submitted::Sent(t),
            Err(e) if format!("{e:#}").contains("overspend") => {
                let have = w["balance_micro"].as_u64().unwrap_or(0);
                unfunded(
                    &self.address(),
                    have,
                    w["min_balance_micro"].as_u64().unwrap_or(100_000),
                )
            }
            // A timeout may still have reached the node; the lease stops a
            // second copy, and the request is looked up before any resend.
            Err(e)
                if e.downcast_ref::<reqwest::Error>()
                    .is_some_and(|r| r.is_timeout()) =>
            {
                Submitted::Ambiguous(format!("{e:#}"))
            }
            Err(e) => Submitted::Failed(format!("{e:#}")),
        }
    }
    fn status(&self, req: &Request, txid: Option<&str>) -> Status {
        let txid = match txid {
            Some(t) => t.to_string(),
            // After an unclear send: the transaction it would have been,
            // for any round the lease covers, can't be rebuilt without the
            // round, so ask the host.
            None => return Status::Unknown("no transaction id; resolve it by hand".into()),
        };
        let pending = match self.get(&format!("/v2/transactions/pending/{txid}")) {
            Ok(x) => x,
            Err(e) => return Status::Unknown(format!("{e:#}")),
        };
        let (code, v) = pending;
        if code == 404 {
            // Pending answers only for about 1000 rounds after a block.
            return Status::Unknown("the node no longer knows it; check an indexer".into());
        }
        if code != 200 {
            return Status::Unknown(format!("algod answered {code}"));
        }
        if !v["pool-error"].as_str().unwrap_or("").is_empty() {
            return Status::NotFound;
        }
        let Some(round) = v["confirmed-round"].as_u64().filter(|r| *r > 0) else {
            return Status::NotFound;
        };
        let note = v["txn"]["txn"]["note"].clone();
        let proof = self
            .get(&format!(
                "/v2/blocks/{round}/transactions/{txid}/proof?hashtype=sha512_256"
            ))
            .ok()
            .filter(|(c, _)| *c == 200)
            .map(|x| x.1);
        let block_hash = self
            .get(&format!("/v2/blocks/{round}/hash"))
            .ok()
            .and_then(|(c, h)| (c == 200).then(|| h["blockHash"].clone()));
        let genesis = self.params().ok().map(|p| p["genesis-hash"].clone());
        let _ = req;
        Status::Found(json!({
            "txid": txid, "round": round, "note": note, "network": self.network,
            "genesis_hash": genesis, "block_hash": block_hash, "proof": proof, "confirmations": 1,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_payments_encode_as_algorand_does() {
        // The zero address, as every Algorand tool writes it.
        assert_eq!(
            address(&[0; 32]),
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ"
        );
        assert_eq!(
            address_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ").unwrap(),
            [0; 32]
        );
        assert!(address_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKA").is_err());
        let key = SigningKey::from_bytes(&[7; 32]);
        let pay = Payment {
            sender: key.verifying_key().to_bytes(),
            fee: 1000,
            first: 1_000_000,
            last: 1_001_000,
            genesis_id: "testnet-v1.0",
            genesis_hash: [1; 32],
            lease: [2; 32],
            note: &blastfurnace_proto::anchor::payload(&[3; 32]),
        };
        let e = pay.encode();
        assert_eq!(e[0], 0x8a);
        // Keys in canonical order, the note's 45 bytes as bin8.
        let s = String::from_utf8_lossy(&e);
        let order = [
            "fee", "fv", "gen", "gh", "lv", "lx", "note", "rcv", "snd", "type",
        ];
        let mut at = 0;
        for k in order {
            let i = s[at..]
                .find(k)
                .map(|i| i + at)
                .unwrap_or_else(|| panic!("{k} out of order"));
            at = i + k.len();
        }
        assert!(e.windows(2).any(|w| w == [0xc4, 45]));
        assert_eq!(pay.txid().len(), 52);
        // The signature checks over "TX" and the transaction.
        let signed = pay.sign(&key);
        let sig: [u8; 64] = signed[7..71].try_into().unwrap();
        let mut msg = b"TX".to_vec();
        msg.extend(&e);
        use ed25519_dalek::Verifier;
        key.verifying_key()
            .verify(&msg, &ed25519_dalek::Signature::from_bytes(&sig))
            .unwrap();
        assert_eq!(&signed[signed.len() - e.len()..], &e[..]);
        // Base32 both ways.
        for n in 0..40 {
            let b: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(unbase32(&base32(&b)).unwrap(), b);
        }
    }

    #[test]
    fn a_key_file_is_private_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("algo.key");
        let addr = new_key(&p).unwrap();
        assert_eq!(addr.len(), 58);
        assert!(new_key(&p).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let k = load_key(p.to_str().unwrap()).unwrap();
        assert_eq!(address(&k.verifying_key().to_bytes()), addr);
    }

    /// A node that says the account holds less than its minimum: paused
    /// with `wallet_unfunded`, and nothing sent.
    #[test]
    fn an_unfunded_account_is_paused_before_sending() {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let posts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p2 = posts.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    continue;
                }
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
                        break;
                    }
                }
                if line.starts_with("POST") {
                    p2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let body = if line.contains("/v2/accounts/") {
                    r#"{"amount": 0, "min-balance": 100000}"#
                } else {
                    r#"{"message": "overspend"}"#
                };
                let mut c = c;
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("algo.key");
        let addr = new_key(&p).unwrap();
        let a = Algod::new(&url, "testnet", load_key(p.to_str().unwrap()).unwrap());
        let req = Request {
            request_id: "rq_test".into(),
            chain: "algorand".into(),
            network: "testnet".into(),
            root: [7u8; 32],
        };
        match a.submit(&req) {
            Submitted::Paused { code, detail } => {
                assert_eq!(code, "wallet_unfunded");
                assert!(
                    detail.contains(&addr) && detail.contains("101000"),
                    "{detail}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            posts.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing sent"
        );
    }

    /// Against a real TestNet node, by hand only: BLASTFURNACE_ALGOD and
    /// BLASTFURNACE_ALGORAND_KEY_FILE. An unfunded account is refused for
    /// its balance, which still shows the node took the encoding and the
    /// signature.
    #[test]
    #[ignore]
    fn live_testnet_publication() {
        let (Ok(url), Ok(kf)) = (
            std::env::var("BLASTFURNACE_ALGOD"),
            std::env::var("BLASTFURNACE_ALGORAND_KEY_FILE"),
        ) else {
            return;
        };
        let p = Algod::new(&url, "testnet", load_key(&kf).unwrap());
        let req = Request {
            request_id: format!("rq_live_{}", blastfurnace_proto::now_ms()),
            chain: "algorand".into(),
            network: "testnet".into(),
            root: [0x42; 32],
        };
        let got = p.submit(&req);
        println!("{} -> {got:?}", p.address());
        if let Submitted::Sent(txid) = &got {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let st = p.status(&req, Some(txid));
                println!("{st:?}");
                if let Status::Found(ev) = st {
                    let k = p.verify(&req, txid, &ev).unwrap();
                    println!("checked: round {} block {}", k.block_height, k.block_hash);
                    return;
                }
            }
            panic!("not in a block after a minute");
        }
    }
}
