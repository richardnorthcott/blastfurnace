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

#[cfg(test)]
mod tests {
    use super::*;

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
