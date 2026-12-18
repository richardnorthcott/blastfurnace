// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Nostr events (NIP-01) and BIP-340 Schnorr keys on secp256k1.
//!
//! An event's id is the SHA-256 of the JSON array
//! `[0, pubkey, created_at, kind, tags, content]` with no whitespace and
//! JSON's usual string escapes (as `JSON.stringify` writes them); its `sig`
//! is a BIP-340 signature of those 32 bytes by `pubkey`, an x-only key.

use anyhow::{ensure, Context, Result};
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

/// Largest event accepted from a relay (bytes of content plus tags).
pub const MAX_EVENT: usize = 256 * 1024;

/// A Nostr secret key. The signing key zeroes itself when dropped.
#[derive(Clone)]
pub struct Keys {
    sk: SigningKey,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keys({})", self.public_hex())
    }
}

impl Keys {
    pub fn generate() -> Self {
        loop {
            let mut b = zeroize::Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(&mut b[..]);
            if let Ok(k) = Self::from_secret_bytes(&b[..]) {
                return k;
            }
        }
    }

    pub fn from_secret_bytes(b: &[u8]) -> Result<Self> {
        ensure!(b.len() == 32, "a Nostr secret key is 32 bytes");
        Ok(Self {
            sk: SigningKey::try_from(b).map_err(|_| anyhow::anyhow!("not a valid secret key"))?,
        })
    }

    pub fn from_secret_hex(h: &str) -> Result<Self> {
        let b = zeroize::Zeroizing::new(hex::decode(h.trim()).context("secret key isn't hex")?);
        Self::from_secret_bytes(&b)
    }

    pub fn secret_bytes(&self) -> zeroize::Zeroizing<Vec<u8>> {
        zeroize::Zeroizing::new(self.sk.to_bytes().to_vec())
    }

    /// The x-only public key, 64 lowercase hex digits.
    pub fn public_hex(&self) -> String {
        hex::encode(self.sk.verifying_key().to_bytes())
    }

    pub fn npub(&self) -> String {
        crate::bech32::npub(&self.public_hex())
    }

    /// A BIP-340 signature over a 32-byte message, with fresh auxiliary
    /// randomness.
    pub fn sign_hash(&self, msg: &[u8; 32]) -> [u8; 64] {
        let mut aux = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut aux);
        self.sign_hash_with_aux(msg, &aux)
    }

    /// Deterministic given `aux` (for test vectors).
    pub fn sign_hash_with_aux(&self, msg: &[u8; 32], aux: &[u8; 32]) -> [u8; 64] {
        self.sk
            .sign_raw(msg, aux)
            .expect("BIP-340 signs any 32-byte message")
            .to_bytes()
    }
}

/// Checks a BIP-340 signature by an x-only public key (hex) over `msg`.
pub fn verify_hash(pubkey_hex: &str, msg: &[u8], sig: &[u8]) -> Result<()> {
    let pk = hex::decode(pubkey_hex).context("public key isn't hex")?;
    ensure!(pk.len() == 32, "public key must be 32 bytes");
    let vk = VerifyingKey::try_from(pk.as_slice())
        .map_err(|_| anyhow::anyhow!("public key is not on the curve"))?;
    let sig = Signature::try_from(sig).map_err(|_| anyhow::anyhow!("malformed signature"))?;
    vk.verify_raw(msg, &sig)
        .map_err(|_| anyhow::anyhow!("signature does not verify"))
}

/// A signed Nostr event, as sent on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u32,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

/// The bytes an event's id hashes: NIP-01's serialization.
pub fn serialize(
    pubkey: &str,
    created_at: u64,
    kind: u32,
    tags: &[Vec<String>],
    content: &str,
) -> String {
    json!([0, pubkey, created_at, kind, tags, content]).to_string()
}

pub fn compute_id(
    pubkey: &str,
    created_at: u64,
    kind: u32,
    tags: &[Vec<String>],
    content: &str,
) -> [u8; 32] {
    Sha256::digest(serialize(pubkey, created_at, kind, tags, content).as_bytes()).into()
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Event {
    /// Checks the id is the hash of the event and `sig` is the author's
    /// BIP-340 signature of it. Anything else (a forged or altered event)
    /// is refused.
    pub fn verify(&self) -> Result<()> {
        ensure!(
            lower_hex(&self.id, 64),
            "event id must be 64 lowercase hex digits"
        );
        ensure!(
            lower_hex(&self.pubkey, 64),
            "pubkey must be 64 lowercase hex digits"
        );
        ensure!(
            lower_hex(&self.sig, 128),
            "sig must be 128 lowercase hex digits"
        );
        ensure!(
            self.content.len() + self.tags.iter().flatten().map(String::len).sum::<usize>()
                <= MAX_EVENT,
            "event too large"
        );
        let id = compute_id(
            &self.pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        );
        ensure!(
            hex::encode(id) == self.id,
            "event id does not match its contents"
        );
        verify_hash(&self.pubkey, &id, &hex::decode(&self.sig)?)
            .context("event signature does not verify")
    }

    /// The first value of the first tag with this name.
    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().map(String::as_str) == Some(name))
            .and_then(|t| t.get(1))
            .map(String::as_str)
    }

    /// Every tag with this name.
    pub fn tags_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Vec<String>> + 'a {
        self.tags
            .iter()
            .filter(move |t| t.first().map(String::as_str) == Some(name) && t.len() >= 2)
    }

    /// The values of every tag with this name.
    pub fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.tags_named(name).map(|t| t[1].as_str())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("events serialise")
    }
}

/// An event before it is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsigned {
    pub created_at: u64,
    pub kind: u32,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}

impl Unsigned {
    pub fn new(kind: u32, content: impl Into<String>, created_at: u64) -> Self {
        Self {
            created_at,
            kind,
            tags: vec![],
            content: content.into(),
        }
    }

    pub fn tag(mut self, parts: &[&str]) -> Self {
        self.tags
            .push(parts.iter().map(|s| s.to_string()).collect());
        self
    }

    pub fn sign(self, keys: &Keys) -> Event {
        let pubkey = keys.public_hex();
        let id = compute_id(
            &pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        );
        let sig = keys.sign_hash(&id);
        Event {
            id: hex::encode(id),
            pubkey,
            created_at: self.created_at,
            kind: self.kind,
            tags: self.tags,
            content: self.content,
            sig: hex::encode(sig),
        }
    }
}

/// Seconds since 1970, as Nostr counts time.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BIP-340's own test vectors (bitcoin/bips, bip-0340/test-vectors.csv):
    /// index, secret key, public key, aux_rand, message, signature, valid.
    const VECTORS: &[(&str, &str, &str, &str, &str, &str, bool)] = &[
        ("0", "0000000000000000000000000000000000000000000000000000000000000003", "F9308A019258C31049344F85F89D5229B531C845836F99B08601F113BCE036F9", "0000000000000000000000000000000000000000000000000000000000000000", "0000000000000000000000000000000000000000000000000000000000000000", "E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA821525F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0", true),
        ("1", "B7E151628AED2A6ABF7158809CF4F3C762E7160F38B4DA56A784D9045190CFEF", "DFF1D77F2A671C5F36183726DB2341BE58FEAE1DA2DECED843240F7B502BA659", "0000000000000000000000000000000000000000000000000000000000000001", "243F6A8885A308D313198A2E03707344A4093822299F31D0082EFA98EC4E6C89", "6896BD60EEAE296DB48A229FF71DFE071BDE413E6D43F917DC8DCF8C78DE33418906D11AC976ABCCB20B091292BFF4EA897EFCB639EA871CFA95F6DE339E4B0A", true),
        ("2", "C90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B14E5C9", "DD308AFEC5777E13121FA72B9CC1B7CC0139715309B086C960E18FD969774EB8", "C87AA53824B4D7AE2EB035A2B5BBBCCC080E76CDC6D1692C4B0B62D798E6D906", "7E2D58D8B3BCDF1ABADEC7829054F90DDA9805AAB56C77333024B9D0A508B75C", "5831AAEED7B44BB74E5EAB94BA9D4294C49BCF2A60728D8B4C200F50DD313C1BAB745879A5AD954A72C45A91C3A51D3C7ADEA98D82F8481E0E1E03674A6F3FB7", true),
        ("3", "0B432B2677937381AEF05BB02A66ECD012773062CF3FA2549E44F58ED2401710", "25D1DFF95105F5253C4022F628A996AD3A0D95FBF21D468A1B33F8C160D8F517", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF", "7EB0509757E246F19449885651611CB965ECC1A187DD51B64FDA1EDC9637D5EC97582B9CB13DB3933705B32BA982AF5AF25FD78881EBB32771FC5922EFC66EA3", true),
        ("4", "", "D69C3509BB99E412E68B0FE8544E72837DFA30746D8BE2AA65975F29D22DC7B9", "", "4DF3C3F68FCC83B27E9D42C90431A72499F17875C81A599B566C9889B9696703", "00000000000000000000003B78CE563F89A0ED9414F5AA28AD0D96D6795F9C6376AFB1548AF603B3EB45C9F8207DEE1060CB71C04E80F593060B07D28308D7F4", true),
        ("5", "", "EEFDEA4CDB677750A420FEE807EACF21EB9898AE79B9768766E4FAA04A2D4A34", "", "243F6A8885A308D313198A2E03707344A4093822299F31D0082EFA98EC4E6C89", "6CFF5C3BA86C69EA4B7376F31A9BCB4F74C1976089B2D9963DA2E5543E17776969E89B4C5564D00349106B8497785DD7D1D713A8AE82B32FA79D5F7FC407D39B", false),
        ("6", "", "DFF1D77F2A671C5F36183726DB2341BE58FEAE1DA2DECED843240F7B502BA659", "", "243F6A8885A308D313198A2E03707344A4093822299F31D0082EFA98EC4E6C89", "FFF97BD5755EEEA420453A14355235D382F6472F8568A18B2F057A14602975563CC27944640AC607CD107AE10923D9EF7A73C643E166BE5EBEAFA34B1AC553E2", false),
    ];

    #[test]
    fn bip340_vectors() {
        for (i, sk, pk, aux, msg, sig, valid) in VECTORS {
            let pk = pk.to_ascii_lowercase();
            let m = hex::decode(msg).unwrap();
            let s = hex::decode(sig).unwrap();
            if !sk.is_empty() {
                let k = Keys::from_secret_hex(sk).unwrap();
                assert_eq!(k.public_hex(), pk, "vector {i}: public key");
                let a: [u8; 32] = hex::decode(aux).unwrap().try_into().unwrap();
                let mm: [u8; 32] = m.clone().try_into().unwrap();
                assert_eq!(
                    hex::encode(k.sign_hash_with_aux(&mm, &a)),
                    sig.to_ascii_lowercase(),
                    "vector {i}: signature"
                );
            }
            assert_eq!(verify_hash(&pk, &m, &s).is_ok(), *valid, "vector {i}");
        }
    }

    #[test]
    fn event_ids_and_signatures() {
        // NIP-01's serialization, checked against an independent
        // implementation (Python's json.dumps with separators=(",", ":"),
        // ensure_ascii=False) for the escapes NIP-01 lists.
        let pk = "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
        let tags = vec![
            vec!["h".to_string(), "c0ffee".to_string()],
            vec![
                "e".to_string(),
                "ab".repeat(32),
                String::new(),
                "reply".to_string(),
            ],
        ];
        let content = "Line one\nTab\there \"quoted\" back\\slash é 日本 \u{8}\u{c}\r";
        assert_eq!(
            serialize(pk, 1_700_000_000, 9, &tags, content),
            format!(
                "[0,\"{pk}\",1700000000,9,[[\"h\",\"c0ffee\"],[\"e\",\"{}\",\"\",\"reply\"]],\"Line one\\nTab\\there \\\"quoted\\\" back\\\\slash é 日本 \\b\\f\\r\"]",
                "ab".repeat(32)
            )
        );
        assert_eq!(
            hex::encode(compute_id(pk, 1_700_000_000, 9, &tags, content)),
            "4be6923dcd85bf69c1573a9dedbb2d1ac241f7affc161df4dac0f4c8f05cc1b1"
        );

        // Signed with BIP-340's vector-0 key (secret key 3): verifies, and any
        // change to it does not.
        let keys = Keys::from_secret_hex(
            "0000000000000000000000000000000000000000000000000000000000000003",
        )
        .unwrap();
        let mut u = Unsigned::new(9, content, 1_700_000_000);
        u.tags = tags;
        let ev = u.sign(&keys);
        assert_eq!(ev.pubkey, pk);
        ev.verify().unwrap();
        let round: Event = serde_json::from_str(&ev.to_json()).unwrap();
        round.verify().unwrap();
        let mut forged = ev.clone();
        forged.content.push('!');
        assert!(forged.verify().is_err(), "altered content");
        let mut forged = ev.clone();
        forged.id = hex::encode(compute_id(pk, 1_700_000_000, 9, &forged.tags, "other"));
        forged.content = "other".into();
        assert!(forged.verify().is_err(), "re-hashed but not re-signed");
        let mut forged = ev.clone();
        forged.sig = "00".repeat(64);
        assert!(forged.verify().is_err(), "zero signature");
        let mut upper = ev;
        upper.id = upper.id.to_ascii_uppercase();
        assert!(upper.verify().is_err(), "ids are lowercase");
    }
}
