// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Anchoring important threads on a blockchain (see blastfurnace_proto::anchor).
//!
//! Space admins and checkers mark a thread important; the host snapshots
//! it as a leaf. Every so often the waiting leaves become one batch, a
//! Merkle tree whose root the host's chain adapter writes on chain:
//!
//! - `command`: any program the host sets, given BLASTFURNACE_ANCHOR_HEX (the 45
//!   bytes to write) and BLASTFURNACE_ANCHOR_CHAIN; it prints the transaction id.
//!   For BCH, Electron Cash's `payto … --op_return` or a wallet's RPC.
//! - `none`: batches and proofs are kept, ready for when a chain is set.
//!
//! BCH is the default chain name; the host sets its own.

use crate::db;
use anyhow::{ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::anchor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_anchor_leaves(
    post TEXT NOT NULL,
    upto_seq INTEGER NOT NULL,
    space TEXT NOT NULL,
    thread TEXT NOT NULL,
    leaf TEXT NOT NULL,
    marked_by TEXT NOT NULL,
    marked_at INTEGER NOT NULL,
    batch TEXT,
    proof TEXT,
    PRIMARY KEY(post, upto_seq)
);
CREATE TABLE IF NOT EXISTS srv_anchor_batches(
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL,
    chain TEXT NOT NULL,
    txid TEXT,
    state TEXT NOT NULL,
    error TEXT,
    created_at INTEGER NOT NULL,
    anchored_at INTEGER
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// The chain's name, for people and explorers: bch, btc, eth…
    #[serde(default = "bch")]
    pub chain: String,
    /// The program that writes a root on chain; empty keeps batches waiting.
    #[serde(default)]
    pub command: String,
    /// Minutes between batches.
    #[serde(default = "hour")]
    pub every_minutes: u64,
    /// A transaction link, with {txid}.
    #[serde(default)]
    pub explorer: String,
}

fn bch() -> String {
    "bch".into()
}
fn hour() -> u64 {
    60
}

impl Default for Config {
    fn default() -> Self {
        Self {
            chain: bch(),
            command: String::new(),
            every_minutes: 60,
            explorer: String::new(),
        }
    }
}

impl Config {
    pub fn explorer_for(&self, txid: &str) -> String {
        let t = if !self.explorer.is_empty() {
            self.explorer.clone()
        } else {
            match self.chain.as_str() {
                "bch" => "https://blockchair.com/bitcoin-cash/transaction/{txid}".into(),
                "btc" => "https://mempool.space/tx/{txid}".into(),
                "eth" => "https://etherscan.io/tx/{txid}".into(),
                _ => String::new(),
            }
        };
        t.replace("{txid}", txid)
    }
}

pub fn config(s: &Store) -> Result<Config> {
    Ok(s.meta_get("anchor")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

pub fn set_config(s: &Store, c: &Config) -> Result<()> {
    ensure!(
        !c.chain.trim().is_empty() && c.chain.len() <= 32,
        "name the chain"
    );
    ensure!(c.every_minutes >= 1, "at least a minute between batches");
    s.meta_set("anchor", &serde_json::to_string(c)?)
}

fn can_mark(s: &Store, space: &str, account: &str) -> Result<bool> {
    if db::is_admin(s, account)? {
        return Ok(true);
    }
    let role = s
        .role(space, account)?
        .and_then(|r| serde_json::from_value::<blastfurnace_proto::Role>(json!(r)).ok());
    Ok(role.is_some_and(|r| r.can_manage() || r.can_check()))
}

/// Snapshots a thread for anchoring now.
pub fn mark(s: &Store, account: &str, post: &str) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row(
            "SELECT space FROM posts WHERE id = ?1 AND deleted = 0",
            [post],
            |r| r.get(0),
        )
        .map_err(|_| anyhow::anyhow!("not found"))?;
    ensure!(
        s.role(&space, account)?.is_some() || db::is_admin(s, account)?,
        "not found"
    );
    ensure!(
        can_mark(s, &space, account)?,
        "forbidden: space admins and checkers mark threads for anchoring"
    );
    let upto = s.last_seq()?;
    let ids = s.thread_events(post, upto)?;
    let th = anchor::thread_hash(&ids);
    let lf = anchor::leaf(post, upto, &th);
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![post, upto, space, hex::encode(th), hex::encode(lf), account, blastfurnace_proto::now_ms()],
    )?;
    db::audit(s, account, "anchor_marked", &format!("{post} at {upto}"))?;
    Ok(json!({ "post": post, "upto_seq": upto, "events": ids.len(), "thread": hex::encode(th) }))
}

/// Every snapshot of a thread, with its batch, proof and transaction.
pub fn proofs(s: &Store, account: &str, post: &str) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
            r.get(0)
        })
        .map_err(|_| anyhow::anyhow!("not found"))?;
    ensure!(
        s.role(&space, account)?.is_some() || db::is_admin(s, account)?,
        "not found"
    );
    let cfg = config(s)?;
    let mut q = s.conn().prepare(
        "SELECT l.upto_seq, l.thread, l.leaf, l.proof, l.marked_at, b.id, b.root, b.chain, b.txid, b.state, b.anchored_at, b.error
         FROM srv_anchor_leaves l LEFT JOIN srv_anchor_batches b ON b.id = l.batch WHERE l.post = ?1 ORDER BY l.upto_seq",
    )?;
    type R = (
        i64,
        String,
        String,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<String>,
    );
    let rows: Vec<R> = q
        .query_map([post], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(upto, thread, leaf, proof, marked_at, batch, root, chain, txid, state, anchored_at, error)| {
            json!({
                "upto_seq": upto, "thread": thread, "leaf": leaf, "marked_at": marked_at,
                "proof": proof.and_then(|p| serde_json::from_str::<Value>(&p).ok()),
                "batch": batch, "root": root, "chain": chain, "state": state.unwrap_or_else(|| "queued".into()),
                "txid": txid.clone(), "explorer": txid.map(|t| cfg.explorer_for(&t)), "anchored_at": anchored_at, "error": error,
            })
        })
        .collect();
    Ok(json!({ "anchors": out, "chain": cfg.chain }))
}

/// Gathers the waiting leaves into a batch. Returns the batch id and the payload.
pub fn batch(s: &Store) -> Result<Option<(String, Vec<u8>)>> {
    let mut q = s.conn().prepare("SELECT post, upto_seq, leaf FROM srv_anchor_leaves WHERE batch IS NULL ORDER BY marked_at LIMIT 10000")?;
    let rows: Vec<(String, i64, String)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let leaves: Vec<[u8; 32]> = rows
        .iter()
        .map(|(_, _, l)| {
            hex::decode(l)
                .ok()
                .and_then(|b| b.try_into().ok())
                .unwrap_or([0; 32])
        })
        .collect();
    let (root, proofs) = anchor::tree(&leaves);
    let id = blastfurnace_proto::new_id("ab");
    let cfg = config(s)?;
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "INSERT INTO srv_anchor_batches(id, root, chain, state, created_at) VALUES (?1, ?2, ?3, 'waiting', ?4)",
        rusqlite::params![id, hex::encode(root), cfg.chain, blastfurnace_proto::now_ms()],
    )?;
    for ((post, upto, _), proof) in rows.iter().zip(proofs) {
        tx.execute(
            "UPDATE srv_anchor_leaves SET batch = ?3, proof = ?4 WHERE post = ?1 AND upto_seq = ?2",
            rusqlite::params![post, upto, id, serde_json::to_string(&proof)?],
        )?;
    }
    tx.commit()?;
    Ok(Some((id, anchor::payload(&root))))
}

/// Runs the host's adapter for batches still waiting.
pub fn send_waiting(srv: &crate::Server) -> Result<()> {
    let (cfg, waiting) = srv.with_store(|s| {
        let cfg = config(s)?;
        let mut q = s.conn().prepare("SELECT id, root FROM srv_anchor_batches WHERE state IN ('waiting', 'failed') ORDER BY created_at")?;
        let v: Vec<(String, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok((cfg, v))
    })?;
    if cfg.command.trim().is_empty() {
        return Ok(());
    }
    for (id, root) in waiting {
        let root: [u8; 32] = hex::decode(&root)
            .ok()
            .and_then(|b| b.try_into().ok())
            .unwrap_or([0; 32]);
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&cfg.command)
            .env(
                "BLASTFURNACE_ANCHOR_HEX",
                hex::encode(anchor::payload(&root)),
            )
            .env("BLASTFURNACE_ANCHOR_ROOT", hex::encode(root))
            .env("BLASTFURNACE_ANCHOR_CHAIN", &cfg.chain)
            .output();
        srv.with_store(|s| {
            match &out {
                Ok(o) if o.status.success() => {
                    let txid = String::from_utf8_lossy(&o.stdout).trim().lines().last().unwrap_or("").to_string();
                    ensure!(!txid.is_empty() && txid.len() <= 200, "the anchor command printed no transaction id");
                    s.conn().execute(
                        "UPDATE srv_anchor_batches SET state = 'anchored', txid = ?2, chain = ?3, anchored_at = ?4, error = NULL WHERE id = ?1",
                        rusqlite::params![id, txid, cfg.chain, blastfurnace_proto::now_ms()],
                    )?;
                }
                Ok(o) => {
                    let e = String::from_utf8_lossy(&o.stderr).chars().take(500).collect::<String>();
                    s.conn().execute("UPDATE srv_anchor_batches SET state = 'failed', error = ?2 WHERE id = ?1", rusqlite::params![id, e])?;
                }
                Err(e) => {
                    s.conn().execute("UPDATE srv_anchor_batches SET state = 'failed', error = ?2 WHERE id = ?1", rusqlite::params![id, e.to_string()])?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub fn spawn(srv: crate::Shared) {
    tokio::spawn(async move {
        loop {
            let every = srv
                .with_store(|s| config(s))
                .map(|c| c.every_minutes)
                .unwrap_or(60);
            tokio::time::sleep(std::time::Duration::from_secs(every * 60)).await;
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || {
                s2.with_store(|s| batch(s).map(|_| ()))?;
                send_waiting(&s2)
            })
            .await;
        }
    });
}
