// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Anchoring important threads on a blockchain, for tamper evidence.
//!
//! A thread's state is the list of ids of the signed events that make it up
//! (every id is a hash of its event), up to a sequence number. The host
//! batches the threads marked important into a Merkle tree and writes only
//! the root to a chain (BCH by default: 45 bytes, the 13-byte tag and the
//! 32-byte root, in an OP_RETURN output, or whatever chain the host sets). Each thread keeps its proof: the path from
//! its leaf to the root. Anyone holding the thread can recompute the leaf
//! and check it against the root on the chain. No content leaves the team.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What goes on the chain: a tag and the root.
pub const TAG: &[u8; 13] = b"BLASTFURNACE1";

/// The hash of a thread: its event ids in host order.
pub fn thread_hash(event_ids: &[String]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"blastfurnace-thread-v1\0");
    for id in event_ids {
        h.update(id.as_bytes());
        h.update([0]);
    }
    h.finalize().into()
}

/// One leaf: a thread as it stood at `upto_seq`.
pub fn leaf(post: &str, upto_seq: i64, thread: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([0u8]);
    h.update(post.as_bytes());
    h.update([0]);
    h.update(upto_seq.to_be_bytes());
    h.update(thread);
    h.finalize().into()
}

fn node(l: &[u8; 32], r: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([1u8]);
    h.update(l);
    h.update(r);
    h.finalize().into()
}

/// One step of a proof: the sibling's hash and whether it sits on the left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub left: bool,
    pub hash: String,
}

/// The root of a set of leaves, and each leaf's proof. An odd node out is
/// carried up a level unchanged.
pub fn tree(leaves: &[[u8; 32]]) -> ([u8; 32], Vec<Vec<Step>>) {
    if leaves.is_empty() {
        return ([0; 32], vec![]);
    }
    let mut proofs: Vec<Vec<Step>> = vec![vec![]; leaves.len()];
    // Which current-level node each leaf is under.
    let mut at: Vec<usize> = (0..leaves.len()).collect();
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            next.push(if pair.len() == 2 {
                node(&pair[0], &pair[1])
            } else {
                pair[0]
            });
        }
        for (i, pos) in at.iter_mut().enumerate() {
            let sib = *pos ^ 1;
            if sib < level.len() {
                proofs[i].push(Step {
                    left: sib < *pos,
                    hash: hex::encode(level[sib]),
                });
            }
            *pos /= 2;
        }
        level = next;
    }
    (level[0], proofs)
}

/// Walks a proof from a leaf; true when it reaches `root`.
pub fn verify(leaf: &[u8; 32], proof: &[Step], root: &[u8; 32]) -> bool {
    let mut cur = *leaf;
    for s in proof {
        let Ok(b) = hex::decode(&s.hash) else {
            return false;
        };
        let Ok(sib): Result<[u8; 32], _> = b.try_into() else {
            return false;
        };
        cur = if s.left {
            node(&sib, &cur)
        } else {
            node(&cur, &sib)
        };
    }
    &cur == root
}

/// The bytes to write on the chain.
pub fn payload(root: &[u8; 32]) -> Vec<u8> {
    let mut v = TAG.to_vec();
    v.extend_from_slice(root);
    v
}

/// Where an anchor stands (spec §16.4): `queued` (a snapshot waiting
/// for a batch), `batched` (in a batch not yet written on this chain),
/// `submitted` (the chain adapter answered with a transaction id),
/// `confirmed` (the server saw the transaction in a block and checked it),
/// `finalized` (past the chain's finality rule) and `failed` (the adapter
/// failed, or the transaction was never seen in a block).
pub const STATES: [&str; 6] = [
    "queued",
    "batched",
    "submitted",
    "confirmed",
    "finalized",
    "failed",
];

/// How far along a state is, for picking a snapshot's best anchor.
pub fn rank(state: &str) -> u8 {
    match state {
        "finalized" => 5,
        "confirmed" => 4,
        "submitted" => 3,
        "batched" => 2,
        "queued" => 1,
        _ => 0,
    }
}

/// Which family of chain: `bitcoin` (BCH, BTC and other forks with
/// Bitcoin's block format) or `algorand`; `None` for others, whose
/// evidence is kept but not checked.
pub fn family(chain: &str) -> Option<&'static str> {
    match chain.to_ascii_lowercase().as_str() {
        "bch" | "btc" | "bsv" | "ltc" | "xec" | "bitcoin" | "bitcoin-cash" => Some("bitcoin"),
        "algorand" | "algo" => Some("algorand"),
        _ => None,
    }
}

/// Confirmations after which a chain's anchor counts as final, unless the
/// host sets its own: 6 blocks on Bitcoin's family, 1 on Algorand (final
/// as soon as it is in a block).
pub fn default_finality(chain: &str) -> u32 {
    match family(chain) {
        Some("algorand") => 1,
        _ => 6,
    }
}

/// What the server or anyone with an export checked of an anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    pub block_height: i64,
    /// Block hash, in the form explorers show (hex, Bitcoin's byte order;
    /// Algorand's base32 block hash as its node gave it).
    pub block_hash: String,
    pub confirmations: i64,
    /// True when the inclusion proof itself was checked (the transaction
    /// carries the payload, hashes to its id and reaches the block
    /// header's Merkle root); false when a node's word was taken.
    pub proof_checked: bool,
}

fn sha256d(b: &[u8]) -> [u8; 32] {
    Sha256::digest(Sha256::digest(b)).into()
}

fn rev_hex(b: &[u8]) -> String {
    let mut v = b.to_vec();
    v.reverse();
    hex::encode(v)
}

fn from_rev_hex(s: &str) -> Option<[u8; 32]> {
    let mut v = hex::decode(s.trim()).ok()?;
    v.reverse();
    v.try_into().ok()
}

/// True when `tx` has an OP_RETURN output pushing exactly `payload`.
fn has_op_return(tx: &[u8], payload: &[u8]) -> bool {
    let mut pats: Vec<Vec<u8>> = vec![];
    if payload.len() <= 75 {
        let mut p = vec![0x6a, payload.len() as u8];
        p.extend_from_slice(payload);
        pats.push(p);
    }
    if payload.len() <= 255 {
        let mut p = vec![0x6a, 0x4c, payload.len() as u8];
        p.extend_from_slice(payload);
        pats.push(p);
    }
    pats.iter()
        .any(|p| tx.windows(p.len()).any(|w| w == p.as_slice()))
}

/// Checks evidence that `txid` carrying `payload` is in a block.
///
/// Bitcoin's family: `{raw_tx, header, branch: [hex], pos, height?,
/// confirmations}`, as an Electrum server answers
/// `blockchain.transaction.get` (raw), `blockchain.transaction.get_merkle`
/// (branch, pos, height) and `blockchain.block.header`. Everything is
/// checked except that the header is on the chain people agree on: compare
/// `block_hash` at `block_height` with any explorer or node.
///
/// Algorand: `{round, block_hash?, note (base64), confirmations?, proof?}`
/// from algod (`/v2/transactions/pending/{txid}` or the indexer, and
/// `/v2/blocks/{round}/transactions/{txid}/proof`); the note must be the
/// payload. The proof is kept, not checked here (`proof_checked: false`).
pub fn check_evidence(
    chain: &str,
    txid: &str,
    payload: &[u8],
    ev: &serde_json::Value,
) -> Result<Checked, String> {
    match family(chain) {
        Some("bitcoin") => {
            let raw = hex::decode(ev["raw_tx"].as_str().unwrap_or("").trim())
                .map_err(|_| "raw_tx isn't hex".to_string())?;
            if rev_hex(&sha256d(&raw)) != txid.trim().to_ascii_lowercase() {
                return Err("the transaction doesn't hash to its id".into());
            }
            if !has_op_return(&raw, payload) {
                return Err("the transaction doesn't carry the anchor".into());
            }
            let header = hex::decode(ev["header"].as_str().unwrap_or("").trim())
                .map_err(|_| "header isn't hex".to_string())?;
            if header.len() != 80 {
                return Err("a block header is 80 bytes".into());
            }
            let mut cur = sha256d(&raw);
            let mut pos = ev["pos"].as_u64().ok_or("pos is missing")?;
            for s in ev["branch"].as_array().ok_or("branch is missing")? {
                let sib = from_rev_hex(s.as_str().unwrap_or(""))
                    .ok_or("a branch hash isn't 32 bytes of hex")?;
                let mut b = Vec::with_capacity(64);
                if pos & 1 == 1 {
                    b.extend_from_slice(&sib);
                    b.extend_from_slice(&cur);
                } else {
                    b.extend_from_slice(&cur);
                    b.extend_from_slice(&sib);
                }
                cur = sha256d(&b);
                pos >>= 1;
            }
            if cur[..] != header[36..68] {
                return Err("the branch doesn't reach the block's Merkle root".into());
            }
            Ok(Checked {
                block_height: ev["height"].as_i64().unwrap_or(0),
                block_hash: rev_hex(&sha256d(&header)),
                confirmations: ev["confirmations"].as_i64().unwrap_or(0),
                proof_checked: true,
            })
        }
        Some("algorand") => {
            use base64::Engine;
            let note = base64::engine::general_purpose::STANDARD
                .decode(ev["note"].as_str().unwrap_or("").trim())
                .map_err(|_| "note isn't base64".to_string())?;
            if note != payload {
                return Err("the transaction's note isn't the anchor".into());
            }
            let round = ev["round"]
                .as_i64()
                .filter(|r| *r > 0)
                .ok_or("round is missing")?;
            Ok(Checked {
                block_height: round,
                block_hash: ev["block_hash"].as_str().unwrap_or("").to_string(),
                confirmations: ev["confirmations"].as_i64().unwrap_or(1).max(1),
                proof_checked: false,
            })
        }
        _ => Err(format!("no check for {chain} yet")),
    }
}

/// Networks a receipt may name (`chain:network`), with the genesis
/// hash an Algorand node reports for each.
pub const NETWORKS: &[(&str, Option<&str>)] = &[
    ("bch:mainnet", None),
    ("bch:testnet3", None),
    ("bch:testnet4", None),
    ("bch:chipnet", None),
    ("bch:regtest", None),
    ("btc:mainnet", None),
    ("btc:testnet4", None),
    ("btc:signet", None),
    ("btc:regtest", None),
    (
        "algorand:mainnet",
        Some("wGHE2Pwdvd7S12BL5FaOP20EGYesN73ktiC1qzkkit8="),
    ),
    (
        "algorand:testnet",
        Some("SGO1GKSzyE7IEPItTxCByw9x8FmnrCDexi9/cOUJOiI="),
    ),
    ("algorand:localnet", None),
];

/// Checks evidence for a receipt on `network_id` (`chain:network`): the
/// network must be one this version knows, the evidence mustn't name
/// another (`network`, or for Algorand `genesis_hash`), and then as
/// [`check_evidence`].
pub fn check_evidence_on(
    network_id: &str,
    txid: &str,
    payload: &[u8],
    ev: &serde_json::Value,
) -> Result<Checked, String> {
    let Some((chain, net)) = network_id.split_once(':') else {
        return Err(format!("{network_id} isn't chain:network"));
    };
    let Some((_, genesis)) = NETWORKS.iter().find(|(n, _)| *n == network_id) else {
        return Err(format!("unknown network {network_id}"));
    };
    if let Some(n) = ev["network"].as_str() {
        if n != net && n != network_id {
            return Err(format!("the evidence is from {n}, not {network_id}"));
        }
    }
    if let (Some(want), Some(got)) = (genesis, ev["genesis_hash"].as_str()) {
        if *want != got {
            return Err(format!(
                "the evidence is from another network than {network_id}"
            ));
        }
    }
    check_evidence(chain, txid, payload, ev)
}

fn b32(v: &serde_json::Value) -> Option<[u8; 32]> {
    v.as_str()
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| b.try_into().ok())
}

/// Checks one receipt against its batch's root, on its own: each proof
/// level from the batch root to the published root, the payload, the
/// network and the block evidence. What it couldn't check is said.
pub fn check_receipt(batch_root: Option<[u8; 32]>, r: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    let network_id = r["network_id"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{}:{}",
                r["chain"].as_str().unwrap_or(""),
                r["network"].as_str().unwrap_or("")
            )
        });
    let mut cur = batch_root;
    let mut levels_ok = batch_root.is_some();
    for l in r["levels"].as_array().into_iter().flatten() {
        let path: Vec<Step> = serde_json::from_value(l["path"].clone()).unwrap_or_default();
        let root = b32(&l["root"]);
        let ok = l["algorithm"] == "blastfurnace-merkle-v1"
            && b32(&l["input"]).is_some()
            && b32(&l["input"]) == cur
            && matches!((cur, root), (Some(c), Some(r)) if verify(&c, &path, &r));
        levels_ok &= ok;
        cur = root;
    }
    let root = b32(&r["root"]);
    let reaches = levels_ok && cur.is_some() && cur == root;
    let payload_ok = match (root, r["payload"].as_str()) {
        (Some(rt), Some(p)) => hex::encode(payload(&rt)) == p,
        (Some(_), None) => true,
        _ => false,
    };
    let known = NETWORKS.iter().any(|(n, _)| *n == network_id);
    let evidence = match (root, r["txid"].as_str(), r["evidence"].is_object()) {
        (Some(rt), Some(txid), true) => Some(check_evidence_on(
            &network_id,
            txid,
            &payload(&rt),
            &r["evidence"],
        )),
        _ => None,
    };
    let mut cannot = vec![];
    if !known {
        cannot.push(format!("{network_id} isn't a network this version knows"));
    }
    let checked = match &evidence {
        Some(Ok(c)) => {
            cannot.push(format!(
                "that block {} at height {} is on {network_id}: look it up on an explorer or your own node",
                c.block_hash, c.block_height
            ));
            if !c.proof_checked {
                cannot.push("the inclusion proof: the node's answer was taken (this chain's proofs aren't checked offline yet)".into());
            }
            json!({"ok": true, "proof_checked": c.proof_checked, "block_height": c.block_height, "block_hash": c.block_hash, "confirmations": c.confirmations})
        }
        Some(Err(e)) => json!({"ok": false, "error": e}),
        None => {
            cannot.push("inclusion: the receipt carries no block evidence".into());
            serde_json::Value::Null
        }
    };
    let good = reaches && payload_ok && known && matches!(evidence, Some(Ok(_)));
    json!({
        "network_id": network_id,
        // As in `GET /v1/anchor`'s receipts.
        "chain": network_id.split_once(':').map_or(network_id.as_str(), |(c, _)| c),
        "network": network_id.split_once(':').map_or("", |(_, n)| n),
        "state_claimed": r["state"], "txid": r["txid"],
        "reaches_root": reaches, "payload_ok": payload_ok, "evidence": checked,
        "verified": good, "cannot_check": cannot,
    })
}

/// Checks one snapshot of `GET /v1/anchor` (with `receipts`), each
/// receipt on its own. `leaf_given` is the leaf a device recomputed from
/// its own copy of the thread.
pub fn check_snapshot(snap: &serde_json::Value, leaf_given: Option<[u8; 32]>) -> serde_json::Value {
    use serde_json::json;
    let thread = b32(&snap["thread"]);
    let lf = leaf_given.or_else(|| {
        thread.map(|th| {
            leaf(
                snap["post"].as_str().unwrap_or(""),
                snap["upto_seq"].as_i64().unwrap_or(0),
                &th,
            )
        })
    });
    let leaf_ok = lf.is_some() && lf == b32(&snap["leaf"]);
    let proof: Vec<Step> = serde_json::from_value(snap["proof"].clone()).unwrap_or_default();
    let batch_root = b32(&snap["root"]);
    let proof_ok = matches!((lf, batch_root), (Some(l), Some(r)) if verify(&l, &proof, &r));
    let receipts: Vec<serde_json::Value> = snap["receipts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| check_receipt(batch_root, r))
        .collect();
    let verified: Vec<&serde_json::Value> =
        receipts.iter().filter(|r| r["verified"] == true).collect();
    let summary = if !leaf_ok {
        "The snapshot's leaf doesn't match its thread.".to_string()
    } else if batch_root.is_none() {
        "Matches; waiting for the next batch.".to_string()
    } else if !proof_ok {
        "The proof doesn't reach the batch's root.".to_string()
    } else if verified.is_empty() {
        "Matches the batch's root; no receipt with checked block evidence yet.".to_string()
    } else {
        let c: Vec<String> = verified
            .iter()
            .map(|r| {
                format!(
                    "{} block {} at height {}",
                    r["network_id"].as_str().unwrap_or(""),
                    r["evidence"]["block_hash"].as_str().unwrap_or(""),
                    r["evidence"]["block_height"]
                )
            })
            .collect();
        format!("Matches, and block evidence checks out on {} receipt(s). Look up {} on an explorer or your own node: an export can't prove a block is on the chain.", verified.len(), c.join("; "))
    };
    json!({"leaf_matches": leaf_ok, "proof_reaches_root": proof_ok, "receipts": receipts,
           "verified_receipts": verified.len(), "summary": summary})
}

/// Signs a server's identity record (spec §11.8).
pub const IDENTITY_CTX: &[u8] = b"blastfurnace-server-identity-v1";

/// A server id: `srv_` and the hex of its first federation key's id, so it
/// survives domain changes, restores from backup and key rotations.
pub fn server_id_of(first_key_id: &str) -> String {
    format!("srv_{}", first_key_id.trim_start_matches("fk_"))
}

/// The bytes an identity record is signed over: its canonical JSON with
/// `sig` empty.
pub fn identity_bytes(v: &serde_json::Value) -> Vec<u8> {
    let mut v = v.clone();
    v["sig"] = serde_json::Value::String(String::new());
    crate::canonical::to_vec(&v)
}

/// A key id a server has used, and when it was revoked if it was.
pub type KeyUse = (String, Option<i64>);

/// Checks a server identity record on its own: its id comes from its first
/// key, its rotations lead from that key to the current one, and the
/// current key signed it. Answers the server id and every key id it has
/// used, with when each was revoked if it was.
pub fn check_identity(v: &serde_json::Value) -> Result<(String, Vec<KeyUse>), String> {
    use crate::federation::{key_id, Rotation};
    if v["v"] != 1 {
        return Err("unknown identity version".into());
    }
    let id = v["server_id"].as_str().unwrap_or("");
    let first = v["first_key"].as_str().unwrap_or("");
    let first_key =
        crate::PublicDeviceKey::from_b64(first).map_err(|e| format!("first key: {e}"))?;
    if server_id_of(&key_id(&first_key)) != id {
        return Err("the server id doesn't come from its first key".into());
    }
    let rotations: Vec<Rotation> =
        serde_json::from_value(v["rotations"].clone()).map_err(|e| format!("rotations: {e}"))?;
    let mut cur = first_key;
    let mut keys = vec![key_id(&cur)];
    for r in &rotations {
        cur = r
            .verify(&cur)
            .map_err(|e| format!("rotation at {}: {e}", r.at))?;
        keys.push(key_id(&cur));
    }
    if v["key_id"].as_str() != Some(&key_id(&cur)) || v["key"].as_str() != Some(&cur.to_b64()) {
        return Err("the rotations don't lead to the current key".into());
    }
    let sig =
        crate::unb64(v["sig"].as_str().unwrap_or("")).map_err(|_| "no signature".to_string())?;
    cur.verify(IDENTITY_CTX, &identity_bytes(v), &sig)
        .map_err(|_| "not signed by the current key".to_string())?;
    let revoked: std::collections::HashMap<String, i64> = v["revocations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["key_id"].as_str()?.to_string(), r["at"].as_i64()?)))
        .collect();
    Ok((
        id.to_string(),
        keys.into_iter()
            .map(|k| {
                let at = revoked.get(&k).copied();
                (k, at)
            })
            .collect(),
    ))
}

/// The redaction note every `.bfproof` carries and the checker repeats.
pub const REDACTION_NOTE: &str = "A deleted post's or comment's words are erased from the log, so its event no longer hashes to its id; it comes with the signed delete that erased it. Its id still counts in the thread hash, but what it said, and that its author signed that, can't be checked.";

/// Checks a `.bfproof` package (spec §11.7) without its server: the event
/// ids against the thread hash, the leaf, the proof, every receipt on its
/// own, and, when the package carries them, each signed event against the
/// device keys it lists. It says what it relies on and couldn't check.
/// Authorship is reported only from signatures that check, never from a
/// root.
pub fn check_bfproof(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    let mut problems: Vec<String> = vec![];
    let mut cannot: Vec<String> = vec![];
    if v["bfproof"] != 1 {
        problems.push(format!(
            "not a .bfproof this version reads (bfproof {})",
            v["bfproof"]
        ));
    }
    if v["manifest"]["proof_version"] != 1 {
        problems.push(format!(
            "proof_version {} isn't one this version knows",
            v["manifest"]["proof_version"]
        ));
    }
    let snap = &v["snapshot"];
    let ids: Vec<String> = snap["event_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    let th = thread_hash(&ids);
    let thread_ok = !ids.is_empty() && Some(th) == b32(&snap["thread"]);
    if !thread_ok {
        problems.push("the event ids don't hash to the snapshot's thread hash".into());
    }
    let lf = leaf(
        snap["post"].as_str().unwrap_or(""),
        snap["upto_seq"].as_i64().unwrap_or(0),
        &th,
    );
    let leaf_ok = Some(lf) == b32(&snap["leaf"]);
    if !leaf_ok {
        problems.push("the leaf doesn't match the post, boundary and thread".into());
    }
    let proof: Vec<Step> = serde_json::from_value(v["proof"].clone()).unwrap_or_default();
    let batch_root = b32(&v["batch"]["root"]);
    let proof_ok = matches!(batch_root, Some(r) if verify(&lf, &proof, &r));
    if !proof_ok {
        problems.push("the proof doesn't reach the batch's root".into());
    }
    let receipts: Vec<serde_json::Value> = v["receipts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| check_receipt(batch_root, r))
        .collect();
    for r in &receipts {
        for c in r["cannot_check"].as_array().into_iter().flatten() {
            cannot.push(c.as_str().unwrap_or("").to_string());
        }
    }
    // Signed events, when included.
    let mut events_report = serde_json::Value::Null;
    if let Some(evs) = v["events"].as_array() {
        let keys = &v["keys"];
        let mut by_id = std::collections::HashMap::new();
        for e in evs {
            if let Some(id) = e["id"].as_str() {
                by_id.insert(id.to_string(), e.clone());
            }
        }
        let deleted: std::collections::HashSet<String> = evs
            .iter()
            .filter(|e| {
                e["event"]["op"]["kind"]
                    .as_str()
                    .is_some_and(|t| t.ends_with("delete"))
            })
            .filter_map(|e| {
                e["event"]["op"]["comment"]
                    .as_str()
                    .or(e["event"]["op"]["post"].as_str())
                    .or(e["event"]["op"]["target"].as_str())
                    .map(str::to_string)
            })
            .collect();
        let (mut signed, mut redacted, mut bad, mut missing) = (0, 0, vec![], 0);
        let mut authors = std::collections::BTreeSet::new();
        for id in &ids {
            let Some(e) = by_id.get(id) else {
                missing += 1;
                continue;
            };
            let parsed: Result<crate::Signed, _> = serde_json::from_value(e.clone());
            let key = e["event"]["device"]
                .as_str()
                .and_then(|d| keys[d]["public"].as_str())
                .and_then(|k| crate::PublicDeviceKey::from_b64(k).ok());
            match (parsed, key) {
                (Ok(sg), Some(k)) => match sg.verify(&k) {
                    Ok(()) if keys[&sg.event.device]["account"] == sg.event.author => {
                        signed += 1;
                        authors.insert(sg.event.author.clone());
                    }
                    Ok(()) => bad.push(format!("{id}: its device belongs to another account")),
                    Err(_)
                        if deleted.iter().any(|d| {
                            e["event"]["op"]["comment"].as_str() == Some(d)
                                || e["event"]["op"]["post"].as_str() == Some(d)
                        }) =>
                    {
                        redacted += 1
                    }
                    Err(err) => bad.push(format!("{id}: {err}")),
                },
                (Ok(_), None) => bad.push(format!("{id}: its device key isn't in the package")),
                (Err(err), _) => bad.push(format!("{id}: {err}")),
            }
        }
        if !bad.is_empty() {
            problems.push(format!(
                "{} event(s) don't check: {}",
                bad.len(),
                bad.join("; ")
            ));
        }
        if missing > 0 {
            cannot.push(format!(
                "{missing} event(s) named in the thread aren't in the package"
            ));
        }
        if redacted > 0 {
            cannot.push(format!("{redacted} redacted event(s): {REDACTION_NOTE}"));
        }
        cannot.push("that the listed device keys were the authors' at the time: they come from the origin server's directory".into());
        events_report = json!({"signed_ok": signed, "redacted": redacted, "missing": missing, "bad": bad,
                               "authors_by_signature": authors.into_iter().collect::<Vec<_>>()});
    } else {
        cannot.push("who wrote the thread: the package has no signed events, and a root says nothing about authorship".into());
    }
    let origin = match check_identity(&v["origin"]) {
        Ok((id, keys)) => {
            cannot.push(
                "that the origin's key history is complete: it is the origin's own record".into(),
            );
            json!({"server_id": id, "checked": true, "keys": keys.iter().map(|(k, r)| json!({"key_id": k, "revoked_at": r})).collect::<Vec<_>>()})
        }
        Err(e) => {
            cannot.push(format!("the origin server's identity: {e}"));
            json!({"server_id": v["origin"]["server_id"], "checked": false, "error": e})
        }
    };
    let switches = check_switches(&v["switches"], &mut problems, &mut cannot);
    let verified = receipts.iter().filter(|r| r["verified"] == true).count();
    json!({
        "ok": problems.is_empty() && verified > 0,
        "thread_matches": thread_ok, "leaf_matches": leaf_ok, "proof_reaches_root": proof_ok,
        "receipts": receipts, "verified_receipts": verified, "events": events_report,
        "problems": problems, "cannot_check": cannot, "origin": origin, "switches": switches,
    })
}

/// The proofs switches a `.bfproof` carries (spec §11.9): each of the
/// space's changes checked against the key that signed it, then the
/// server's own record, oldest first. Null for a package without them.
fn check_switches(
    w: &serde_json::Value,
    problems: &mut Vec<String>,
    cannot: &mut Vec<String>,
) -> serde_json::Value {
    use serde_json::json;
    if !w.is_object() {
        return serde_json::Value::Null;
    }
    let mut out = vec![];
    for e in w["signed"].as_array().into_iter().flatten() {
        let id = e["id"].as_str().unwrap_or("");
        let checked = serde_json::from_value::<crate::Signed>(e.clone())
            .ok()
            .and_then(|sg| {
                let k = &w["keys"][&sg.event.device];
                let key = crate::PublicDeviceKey::from_b64(k["public"].as_str()?).ok()?;
                sg.verify(&key).ok()?;
                (k["account"] == sg.event.author && w["space"] == sg.event.space).then_some(sg)
            });
        let Some(sg) = checked else {
            problems.push(format!(
                "the change of the proofs switch {id} doesn't check"
            ));
            continue;
        };
        let crate::Op::AnchoringSet {
            section,
            mode,
            note,
        } = &sg.event.op
        else {
            problems.push(format!("{id} isn't a change of the proofs switch"));
            continue;
        };
        out.push(
            json!({"on": section.map_or("space", crate::ProofSection::as_str),
            "mode": mode.map_or("default", crate::ProofMode::as_str), "note": note,
            "by": sg.event.author, "at": sg.event.ts, "signed": true}),
        );
    }
    let server = w["server"].as_array().cloned().unwrap_or_default();
    if !server.is_empty() {
        cannot.push(
            "when the server's default for proofs changed: it is the origin's own record".into(),
        );
    }
    out.extend(server.into_iter().map(|d| {
        json!({"on": "server", "mode": d["mode"], "note": "", "by": d["by"], "at": d["at"], "signed": false})
    }));
    out.sort_by_key(|x| x["at"].as_i64().unwrap_or(0));
    json!(out)
}

/// For tests: a made-up block with a transaction carrying `payload` at
/// position 2 of 3, and its evidence. Returns the txid and the evidence.
#[doc(hidden)]
pub fn bitcoin_example(payload: &[u8]) -> (String, serde_json::Value) {
    let mut raw = hex::decode("0100000001").unwrap();
    raw.extend_from_slice(&[0xab; 36]);
    raw.extend_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0x01]);
    raw.extend_from_slice(&[0; 8]);
    raw.push((payload.len() + 2) as u8);
    raw.extend_from_slice(&[0x6a, payload.len() as u8]);
    raw.extend_from_slice(payload);
    raw.extend_from_slice(&[0; 4]);
    let me = sha256d(&raw);
    let (a, b) = ([1u8; 32], [2u8; 32]);
    // Level 0: a, b, me (me duplicated as Bitcoin does).
    let ab = sha256d(&[a, b].concat());
    let mm = sha256d(&[me, me].concat());
    let root = sha256d(&[ab, mm].concat());
    let mut header = vec![0u8; 80];
    header[36..68].copy_from_slice(&root);
    let ev = serde_json::json!({
        "raw_tx": hex::encode(&raw), "header": hex::encode(&header),
        "branch": [rev_hex(&me), rev_hex(&ab)], "pos": 2, "height": 900_000, "confirmations": 3,
    });
    (rev_hex(&me), ev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitcoin_evidence_is_checked_end_to_end() {
        let p = payload(&[7; 32]);
        let (txid, ev) = bitcoin_example(&p);
        let c = check_evidence("bch", &txid, &p, &ev).unwrap();
        assert!(c.proof_checked && c.confirmations == 3 && c.block_height == 900_000);
        assert_eq!(c.block_hash.len(), 64);
        // Another root, a wrong txid, a broken branch: refused.
        assert!(check_evidence("bch", &txid, &payload(&[8; 32]), &ev).is_err());
        assert!(check_evidence("bch", &"00".repeat(32), &p, &ev).is_err());
        let mut bad = ev.clone();
        bad["pos"] = serde_json::json!(0);
        assert!(check_evidence("bch", &txid, &p, &bad).is_err());
        let mut bad = ev.clone();
        bad["header"] = serde_json::json!("00".repeat(80));
        assert!(check_evidence("bch", &txid, &p, &bad).is_err());
    }

    /// Acceptance test 03 (the offline half): two receipts, each reported
    /// on its own; altered events, wrong networks and invalid paths refused.
    #[test]
    fn a_bfproof_is_checked_without_its_server() {
        use serde_json::json;
        let key = crate::DeviceKey::generate();
        let dev = key.public().id();
        let sign = |name: &str| {
            let op: crate::Op =
                serde_json::from_value(json!({"kind": "space_update", "name": name})).unwrap();
            serde_json::to_value(crate::Event::new("s_1", "a_1", &dev, op).sign(&key)).unwrap()
        };
        let (e1, e2) = (sign("one"), sign("two"));
        // The origin: a first key, one rotation, signed by the current key.
        let k1 = crate::DeviceKey::generate();
        let k2 = crate::DeviceKey::generate();
        let rot = crate::federation::Rotation::new("old.example", &k1, &k2.public(), 5);
        let mut ident = json!({"v": 1, "server_id": server_id_of(&crate::federation::key_id(&k1.public())),
            "first_key": k1.public().to_b64(), "key": k2.public().to_b64(), "key_id": crate::federation::key_id(&k2.public()),
            "rotations": [rot], "revocations": [{"key_id": crate::federation::key_id(&k1.public()), "at": 6, "reason": "rotated"}],
            "domain": "new.example", "sig": ""});
        ident["sig"] = json!(crate::b64(&k2.sign(IDENTITY_CTX, &identity_bytes(&ident))));
        let ids = vec![
            e1["id"].as_str().unwrap().to_string(),
            e2["id"].as_str().unwrap().to_string(),
        ];
        let th = thread_hash(&ids);
        let l = leaf("p_1", 9, &th);
        let other = leaf("p_2", 9, &th);
        let (root, proofs) = tree(&[l, other]);
        let (top, paths) = tree(&[[5; 32], root]);
        let (txid, mut ev) = bitcoin_example(&payload(&top));
        ev["network"] = json!("mainnet");
        let note = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(payload(&root))
        };
        let pkg = json!({
            "bfproof": 1,
            "manifest": {"version": 1, "proof_version": 1, "receipt_version": 1},
            "origin": ident.clone(),
            "snapshot": {"post": "p_1", "upto_seq": 9, "thread": hex::encode(th), "leaf": hex::encode(l), "event_ids": ids},
            "batch": {"id": "ab_1", "root": hex::encode(root), "format": 1},
            "proof": proofs[0],
            "receipts": [
                {"network_id": "bch:mainnet", "state": "finalized", "txid": txid, "root": hex::encode(top),
                 "payload": hex::encode(payload(&top)),
                 "levels": [{"algorithm": "blastfurnace-merkle-v1", "input": hex::encode(root), "path": paths[1], "root": hex::encode(top)}],
                 "evidence": ev},
                {"network_id": "algorand:testnet", "state": "finalized", "txid": "ALGOTX", "root": hex::encode(root), "levels": [],
                 "evidence": {"round": 77, "note": note, "genesis_hash": "SGO1GKSzyE7IEPItTxCByw9x8FmnrCDexi9/cOUJOiI="}},
            ],
            "events": [e1, e2],
            "keys": {dev.clone(): {"account": "a_1", "public": key.public().to_b64(), "revoked": false}},
        });
        let r = check_bfproof(&pkg);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["verified_receipts"], 2);
        assert_eq!(r["receipts"][0]["evidence"]["proof_checked"], true);
        assert_eq!(
            (&r["receipts"][1]["chain"], &r["receipts"][1]["network"]),
            (&json!("algorand"), &json!("testnet"))
        );
        assert_eq!(r["receipts"][1]["evidence"]["proof_checked"], false);
        assert_eq!(r["events"]["signed_ok"], 2);
        assert_eq!(r["events"]["authors_by_signature"], json!(["a_1"]));
        assert!(r["cannot_check"].to_string().contains("look it up"));
        assert_eq!(r["origin"]["checked"], true, "{r}");
        assert_eq!(r["origin"]["keys"][0]["revoked_at"], 6);
        // A forged identity: renamed to another server.
        let mut bad = pkg.clone();
        bad["origin"]["server_id"] = json!("srv_00");
        assert_eq!(check_bfproof(&bad)["origin"]["checked"], false);
        let mut bad = pkg.clone();
        bad["origin"]["domain"] = json!("evil.example");
        assert_eq!(check_bfproof(&bad)["origin"]["checked"], false);

        // An altered event: its signature and the thread hash both fail.
        let mut bad = pkg.clone();
        bad["events"][0]["event"]["ts"] = json!(1);
        let r = check_bfproof(&bad);
        assert_eq!(r["ok"], false);
        assert_eq!(r["events"]["bad"].as_array().unwrap().len(), 1, "{r}");
        let mut bad = pkg.clone();
        bad["snapshot"]["event_ids"][1] = json!("e_other");
        assert_eq!(check_bfproof(&bad)["thread_matches"], false);
        // A wrong network: one receipt fails, the other stands on its own.
        let mut bad = pkg.clone();
        bad["receipts"][1]["evidence"]["genesis_hash"] =
            json!("wGHE2Pwdvd7S12BL5FaOP20EGYesN73ktiC1qzkkit8=");
        let r = check_bfproof(&bad);
        assert_eq!(r["receipts"][1]["verified"], false);
        assert_eq!(r["receipts"][0]["verified"], true);
        let mut bad = pkg.clone();
        bad["receipts"][0]["network_id"] = json!("bch:moonnet");
        assert_eq!(check_bfproof(&bad)["receipts"][0]["verified"], false);
        // An invalid path.
        let mut bad = pkg.clone();
        bad["receipts"][0]["levels"][0]["path"] = json!(paths[0]);
        assert_eq!(check_bfproof(&bad)["receipts"][0]["reaches_root"], false);
        let mut bad = pkg.clone();
        bad["proof"] = json!(proofs[1]);
        assert_eq!(check_bfproof(&bad)["proof_reaches_root"], false);
    }

    #[test]
    fn algorand_notes_must_be_the_anchor() {
        use base64::Engine;
        let p = payload(&[7; 32]);
        let note = base64::engine::general_purpose::STANDARD.encode(&p);
        let c = check_evidence(
            "algorand",
            "TX",
            &p,
            &serde_json::json!({"round": 5, "note": note}),
        )
        .unwrap();
        assert!(!c.proof_checked && c.block_height == 5);
        let other = base64::engine::general_purpose::STANDARD.encode(payload(&[1; 32]));
        assert!(check_evidence(
            "algorand",
            "TX",
            &p,
            &serde_json::json!({"round": 5, "note": other})
        )
        .is_err());
        assert_eq!(default_finality("algorand"), 1);
        assert_eq!(default_finality("bch"), 6);
    }

    #[test]
    fn proofs_check_out() {
        for n in 1..=9 {
            let leaves: Vec<[u8; 32]> = (0..n)
                .map(|i| leaf(&format!("p_{i}"), i, &thread_hash(&[format!("e_{i}")])))
                .collect();
            let (root, proofs) = tree(&leaves);
            for (l, p) in leaves.iter().zip(&proofs) {
                assert!(verify(l, p, &root), "n={n}");
            }
            let mut wrong = leaves[0];
            wrong[0] ^= 1;
            assert!(!verify(&wrong, &proofs[0], &root) || n == 0);
        }
        assert_eq!(payload(&[7; 32]).len(), 45);
    }
}
