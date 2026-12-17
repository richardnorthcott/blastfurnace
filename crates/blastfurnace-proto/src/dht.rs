// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Finding a company's Blastfurnace servers with no central directory.
//!
//! A company is named by a hash of its post-quantum key: `c_` and the hex of
//! SHA-256 over the hybrid (Ed25519 + ML-DSA-65) public key. Its record says
//! where its servers are and is signed with that key, so anyone can check a
//! record against the name alone; there is nothing to trust in between.
//!
//! Records live in Blastfurnace's own Kademlia table (the same design as
//! BitTorrent's): every server is a node, ids are 256 bits, distance is XOR,
//! and a record is kept by the K nodes closest to the company id. Records
//! have no size limit, so post-quantum signatures fit.
//!
//! The public BitTorrent DHT is only a signpost to get into Blastfurnace's table
//! (see [`Signpost`]): a BEP 44 mutable item listing some Blastfurnace nodes,
//! signed with plain Ed25519. It is never trusted for anything else: a
//! forged signpost can at worst point at nodes that don't help, because
//! every record found through them is checked against the company's
//! post-quantum key. DNS (`_blastfurnace.example.com TXT "v=blastfurnace1 id=c_… url=…"`)
//! and the peers each node meets (peer exchange) are the other ways in.

use crate::keys::{DeviceKey, PublicDeviceKey};
use crate::{b64, unb64};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const K: usize = 20;
pub const ALPHA: usize = 3;
const RECORD_CTX: &[u8] = b"blastfurnace-company-record-v1";
/// Records last a day unless republished.
pub const RECORD_TTL_MS: i64 = 24 * 3600 * 1000;

pub type NodeId = [u8; 32];

/// The company id for a public key.
pub fn company_id(public: &PublicDeviceKey) -> String {
    format!("c_{}", hex::encode(Sha256::digest(public.as_bytes())))
}

/// The table position of a company or node id ("c_…" or "n_…").
pub fn key_of(id: &str) -> Result<NodeId> {
    let h = id.split_once('_').map_or(id, |(_, h)| h);
    let b = hex::decode(h).context("bad id")?;
    b.try_into()
        .map_err(|_| anyhow::anyhow!("an id is 32 bytes"))
}

pub fn distance(a: &NodeId, b: &NodeId) -> NodeId {
    let mut d = [0u8; 32];
    for i in 0..32 {
        d[i] = a[i] ^ b[i];
    }
    d
}

/// Which bucket `b` falls in from `a`'s view: the number of leading bits
/// they share (0..=255), or None for the same id.
pub fn bucket(a: &NodeId, b: &NodeId) -> Option<usize> {
    let d = distance(a, b);
    for (i, byte) in d.iter().enumerate() {
        if *byte != 0 {
            return Some(i * 8 + byte.leading_zeros() as usize);
        }
    }
    None
}

/// A node: its id and where it answers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Contact {
    pub id: String,
    pub url: String,
}

/// Where a company's servers are, signed with its key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompanyRecord {
    pub id: String,
    pub name: String,
    /// Server URLs, best first.
    pub endpoints: Vec<String>,
    /// The hybrid public key, base64.
    pub key: String,
    /// Higher replaces lower.
    pub seq: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub sig: String,
}

impl CompanyRecord {
    fn signed_bytes(&self) -> Vec<u8> {
        let mut c = self.clone();
        c.sig = String::new();
        crate::canonical::to_vec(&serde_json::to_value(c).expect("record serialises"))
    }

    pub fn new(key: &DeviceKey, name: &str, endpoints: Vec<String>, seq: i64, now: i64) -> Self {
        let public = key.public();
        let mut r = CompanyRecord {
            id: company_id(&public),
            name: name.into(),
            endpoints,
            key: public.to_b64(),
            seq,
            expires_at: now + RECORD_TTL_MS,
            sig: String::new(),
        };
        r.sig = b64(&key.sign(RECORD_CTX, &r.signed_bytes()));
        r
    }

    /// Checks the name is the key's hash and the key signed the record.
    pub fn verify(&self, now: i64) -> Result<()> {
        let public = PublicDeviceKey::from_b64(&self.key)?;
        ensure!(
            company_id(&public) == self.id,
            "the record's key doesn't match its company id"
        );
        ensure!(self.expires_at > now, "the record has expired");
        ensure!(
            self.expires_at <= now + 2 * RECORD_TTL_MS,
            "the record claims to last too long"
        );
        ensure!(
            !self.endpoints.is_empty() && self.endpoints.len() <= 16,
            "a record lists 1 to 16 servers"
        );
        ensure!(
            self.endpoints
                .iter()
                .all(|e| (e.starts_with("https://") || e.starts_with("http://")) && e.len() <= 300),
            "bad server address"
        );
        ensure!(self.name.len() <= 200, "name too long");
        public
            .verify(RECORD_CTX, &self.signed_bytes(), &unb64(&self.sig)?)
            .context("bad record signature")
    }
}

/// The routing table: up to K contacts in each of 256 buckets.
#[derive(Debug, Clone)]
pub struct Table {
    pub me: NodeId,
    buckets: Vec<Vec<Contact>>,
}

impl Table {
    pub fn new(me: NodeId) -> Self {
        Table {
            me,
            buckets: vec![Vec::new(); 256],
        }
    }

    /// Notes a contact we heard from; the newest goes to the end. A full
    /// bucket keeps its old contacts (they have proven they stay up).
    pub fn saw(&mut self, c: Contact) {
        let Ok(id) = key_of(&c.id) else { return };
        let Some(b) = bucket(&self.me, &id) else {
            return;
        };
        let list = &mut self.buckets[b];
        if let Some(i) = list.iter().position(|x| x.id == c.id) {
            let x = list.remove(i);
            list.push(Contact { url: c.url, ..x });
        } else if list.len() < K {
            list.push(c);
        }
    }

    pub fn forget(&mut self, id: &str) {
        for b in &mut self.buckets {
            b.retain(|c| c.id != id);
        }
    }

    pub fn len(&self) -> usize {
        self.buckets.iter().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn all(&self) -> Vec<Contact> {
        self.buckets.iter().flatten().cloned().collect()
    }

    /// The n contacts closest to a target.
    pub fn closest(&self, target: &NodeId, n: usize) -> Vec<Contact> {
        let mut v = self.all();
        v.sort_by_key(|c| {
            key_of(&c.id)
                .map(|k| distance(&k, target))
                .unwrap_or([0xff; 32])
        });
        v.truncate(n);
        v
    }
}

/// What one node asks another.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    FindNode {
        target: String,
    },
    FindValue {
        target: String,
    },
    Store {
        record: CompanyRecord,
    },
    /// Records filed under a name key ([`name_key`]), and closer nodes.
    /// Feature `discovery.names`.
    FindName {
        target: String,
    },
    /// File a record under the key of its own (signed) name.
    StoreName {
        record: CompanyRecord,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    /// The asker, so the answerer can add it to its table (peer exchange).
    #[serde(default)]
    pub from: Option<Contact>,
    #[serde(flatten)]
    pub req: Request,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reply {
    pub node: Option<Contact>,
    #[serde(default)]
    pub closer: Vec<Contact>,
    #[serde(default)]
    pub record: Option<CompanyRecord>,
    /// Answers to FindName.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<CompanyRecord>,
}

/// The signpost kept on the public BitTorrent DHT (BEP 44 mutable item under
/// a well-known Ed25519 key and salt): a few Blastfurnace nodes to start from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Signpost {
    pub v: u32,
    pub nodes: Vec<String>,
}

pub const SIGNPOST_SALT: &[u8] = b"blastfurnace-bootstrap-v1";

impl Signpost {
    /// Compact enough for BEP 44's 1000-byte value limit.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let b = serde_json::to_vec(self)?;
        ensure!(b.len() <= 1000, "a signpost holds under 1000 bytes");
        Ok(b)
    }
}

/// Legal-form words left out when comparing company names.
const LEGAL_FORMS: &[&str] = &[
    "inc",
    "incorporated",
    "ltd",
    "limited",
    "llc",
    "llp",
    "co",
    "corp",
    "corporation",
    "company",
    "gmbh",
    "ag",
    "sa",
    "sarl",
    "bv",
    "nv",
    "plc",
    "pty",
    "kk",
    "株式会社",
    "有限会社",
    "合同会社",
];

/// A company name as it's compared: Unicode lower case, letters and digits
/// only, without legal forms ("Enfour, Inc." and "enfour" are the same).
pub fn normalize_name(name: &str) -> String {
    let mut t = name.to_lowercase();
    for f in ["株式会社", "有限会社", "合同会社"] {
        t = t.replace(f, " ");
    }
    t.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !LEGAL_FORMS.contains(w))
        .collect::<Vec<_>>()
        .concat()
}

/// Where records for a company name are filed in the table: "nm_" and the
/// hex of SHA-256 over the normalized name. Anyone can file a record under
/// any name, so a name match says nothing about who runs the server; check
/// it against DNS or ask the people involved.
pub fn name_key(name: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"blastfurnace-name-v1\0");
    h.update(normalize_name(name).as_bytes());
    format!("nm_{}", hex::encode(h.finalize()))
}

/// A `_blastfurnace` DNS TXT record: "v=blastfurnace1 id=c_… url=https://…".
pub fn parse_dns(txt: &str) -> Option<(String, Vec<String>)> {
    let mut parts = txt.split_whitespace();
    if parts.next()? != "v=blastfurnace1" {
        return None;
    }
    let (mut id, mut urls) = (None, vec![]);
    for p in parts {
        if let Some(x) = p.strip_prefix("id=") {
            id = Some(x.to_string());
        } else if let Some(x) = p.strip_prefix("url=") {
            urls.push(x.to_string());
        }
    }
    Some((id?, urls))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_compare_without_case_punctuation_or_legal_form() {
        assert_eq!(normalize_name("Enfour, Inc."), "enfour");
        assert_eq!(normalize_name("ENFOUR"), "enfour");
        assert_eq!(normalize_name("株式会社エンフォー"), "エンフォー");
        assert_eq!(normalize_name("Blue Kiln Co. Ltd"), "bluekiln");
        assert_eq!(name_key("Enfour Inc"), name_key("enfour"));
        assert_ne!(name_key("Enfour"), name_key("Enfour Labs"));
        assert!(key_of(&name_key("x")).is_ok());
    }

    #[test]
    fn records_check_against_the_name() {
        let k = DeviceKey::generate();
        let r = CompanyRecord::new(
            &k,
            "Enfour",
            vec!["https://blastfurnace.example.com".into()],
            1,
            1_000,
        );
        assert!(r.id.starts_with("c_") && r.id.len() == 66);
        r.verify(2_000).unwrap();
        let mut forged = r.clone();
        forged.endpoints = vec!["https://evil.example".into()];
        assert!(forged.verify(2_000).is_err());
        // Another key can't sign for this name.
        let other = CompanyRecord::new(
            &DeviceKey::generate(),
            "Enfour",
            vec!["https://evil.example".into()],
            9,
            1_000,
        );
        let mut swapped = other.clone();
        swapped.id = r.id.clone();
        assert!(swapped.verify(2_000).is_err());
        assert!(r.verify(1_000 + RECORD_TTL_MS + 1).is_err(), "expired");
        assert_eq!(
            parse_dns("v=blastfurnace1 id=c_ab url=https://x"),
            Some(("c_ab".into(), vec!["https://x".into()]))
        );
    }

    #[test]
    fn table_keeps_the_closest() {
        let me = [0u8; 32];
        let mut t = Table::new(me);
        for i in 0..100u8 {
            let mut id = [0u8; 32];
            id[0] = i;
            id[31] = i;
            t.saw(Contact {
                id: format!("n_{}", hex::encode(id)),
                url: format!("http://n{i}"),
            });
        }
        let mut target = [0u8; 32];
        target[0] = 5;
        target[31] = 5;
        assert_eq!(t.closest(&target, 1)[0].url, "http://n5");
        assert!(t.len() <= 100);
        assert_eq!(bucket(&me, &me), None);
    }
}
