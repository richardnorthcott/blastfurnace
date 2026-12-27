// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Anchoring important threads on blockchains (spec §11, see
//! blastfurnace_proto::anchor).
//!
//! Two claims, stored and checked apart: a **proof** links a thread's
//! snapshot to a batch's fixed Merkle root, and a **receipt** records what
//! one witness (a provider on a network) did with that root.
//!
//! - A snapshot is `queued`, then in a batch: one immutable root with its
//!   format version (`proof_version` 1: spec §11.1 to §11.3).
//! - Each destination (a provider and network) the host uses publishes, on
//!   its own schedule, one root over every batch it hasn't published yet,
//!   through an extra Merkle level when there are several; each batch's
//!   receipt keeps that level. Nothing is published when nothing is new.
//! - A publication is `pending` (its provider, network and request id kept
//!   before anything is sent), `submitted` (the provider answered with a
//!   transaction id), `confirmed` (the server checked inclusion evidence
//!   itself), `finalized` (past the network's finality policy, whose
//!   version is recorded), `failed` or `orphaned` (it left its block).
//!   Attempts are recorded apart, so a retry never overwrites what was
//!   seen, and a submitted publication is never sent again.
//!
//! The 1.0 provider is the host's command (`CommandProvider`): given
//! BLASTFURNACE_ANCHOR_HEX (the 45 bytes), BLASTFURNACE_ANCHOR_ROOT, _CHAIN,
//! _NETWORK and _REQUEST_ID, it prints the transaction id; the check
//! command, given _TXID too, prints the evidence that it is in a block. If
//! a provider can't check, confirmation is reported as unknown.
//!
//! If every witness is offline, nothing else waits: people sign, post and
//! approve as usual, and publications wait, shown as pending.

use crate::db;
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::anchor;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The proof format this server writes (spec §11.1 to §11.3): SHA-256
/// thread hash and leaf, the `0x01` node rule with the odd node carried
/// up, and the 45-byte `BLASTFURNACE1` payload. Old versions are never
/// reinterpreted.
pub const PROOF_VERSION: i64 = 1;
/// The receipt format (spec §11.5).
pub const RECEIPT_VERSION: i64 = 1;
/// The algorithm of an extra proof level (spec §11.4).
pub const LEVEL_ALGORITHM: &str = "blastfurnace-merkle-v1";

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
CREATE TABLE IF NOT EXISTS srv_anchor_publications(
    request_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    chain TEXT NOT NULL,
    network TEXT NOT NULL,
    root TEXT NOT NULL,
    state TEXT NOT NULL,
    txid TEXT,
    block_height INTEGER,
    block_hash TEXT,
    confirmations INTEGER NOT NULL DEFAULT 0,
    evidence TEXT,
    proof_checked INTEGER NOT NULL DEFAULT 0,
    confirmation TEXT NOT NULL DEFAULT 'pending',
    finality_policy TEXT,
    review TEXT,
    error TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    submitted_at INTEGER,
    confirmed_at INTEGER,
    finalized_at INTEGER,
    orphaned_at INTEGER,
    checked_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_anchor_publications_dest ON srv_anchor_publications(chain, network, created_at);
CREATE TABLE IF NOT EXISTS srv_anchor_receipts(
    id TEXT PRIMARY KEY,
    batch TEXT NOT NULL,
    request_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    levels TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(batch, request_id)
);
CREATE INDEX IF NOT EXISTS srv_anchor_receipts_batch ON srv_anchor_receipts(batch);
CREATE TABLE IF NOT EXISTS srv_anchor_attempts(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    txid TEXT,
    detail TEXT
);
"#;

fn has_column(s: &Store, table: &str, col: &str) -> Result<bool> {
    let n: i64 = s.conn().query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, col],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Columns added to tables older servers made; the old ones keep their
/// values and meaning.
fn add_columns(s: &Store) -> Result<()> {
    for (t, c, ty) in [
        ("srv_anchor_batches", "format", "INTEGER NOT NULL DEFAULT 1"),
        ("srv_anchor_batches", "primary_chain", "TEXT"),
        ("srv_anchor_batches", "primary_network", "TEXT"),
        ("srv_anchor_leaves", "error", "TEXT"),
    ] {
        if !has_column(s, t, c)? {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {t} ADD COLUMN {c} {ty}"))?;
        }
    }
    Ok(())
}

/// The network a legacy batch was written to wasn't recorded.
pub const UNKNOWN_NETWORK: &str = "unknown";

/// Moves batches from before receipts into receipts, once, without
/// rewriting them: each legacy batch's destination and state becomes its
/// primary receipt (a transaction id it reported is `submitted`, never
/// more, as nothing confirmed it), with its ids, times, error and root.
/// Its network wasn't recorded, so the receipt is flagged for review. It
/// runs in one transaction and checks counts and roots before it commits;
/// the database is copied first (`<db>.pre-receipts`) when there is
/// anything to move. Running it again changes nothing.
pub fn upgrade(s: &Store) -> Result<()> {
    add_columns(s)?;
    let todo: i64 = s.conn().query_row(
        "SELECT COUNT(*) FROM srv_anchor_batches b WHERE NOT EXISTS (SELECT 1 FROM srv_anchor_receipts r WHERE r.batch = b.id)
         AND b.primary_chain IS NULL",
        [],
        |r| r.get(0),
    )?;
    if todo == 0 {
        return Ok(());
    }
    backup(s, "pre-receipts")?;
    let tx = s.conn().unchecked_transaction()?;
    let mut q = tx.prepare(
        "SELECT id, root, chain, txid, state, error, created_at, anchored_at FROM srv_anchor_batches
         WHERE primary_chain IS NULL ORDER BY created_at",
    )?;
    type Legacy = (
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        i64,
        Option<i64>,
    );
    let rows: Vec<Legacy> = q
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(q);
    for (id, root, chain, txid, state, error, created_at, anchored_at) in &rows {
        let request = format!("rq_legacy_{id}");
        let (st, review) = match (state.as_str(), txid) {
            ("anchored", Some(_)) => (
                "submitted",
                Some("legacy: the network wasn't recorded; confirm it"),
            ),
            ("failed", _) => ("failed", None),
            _ => (
                "pending",
                Some("legacy: the network wasn't recorded; confirm it before sending"),
            ),
        };
        tx.execute(
            "INSERT OR IGNORE INTO srv_anchor_publications(request_id, provider, chain, network, root, state, txid, confirmation,
                 review, error, attempts, created_at, submitted_at)
             VALUES (?1, 'command', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![request, chain, UNKNOWN_NETWORK, root, st, txid,
                    if st == "submitted" { "unknown" } else { "pending" }, review, error,
                    i64::from(txid.is_some() || st == "failed"), created_at,
                    if st == "submitted" { anchored_at.or(Some(*created_at)) } else { None }],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO srv_anchor_receipts(id, batch, request_id, version, levels, created_at)
             VALUES (?1, ?2, ?3, ?4, '[]', ?5)",
            params![format!("rc_legacy_{id}"), id, request, RECEIPT_VERSION, created_at],
        )?;
        tx.execute(
            "UPDATE srv_anchor_batches SET primary_chain = ?2, primary_network = ?3 WHERE id = ?1",
            params![id, chain, UNKNOWN_NETWORK],
        )?;
    }
    // Every legacy batch has one receipt, for the same root.
    let (n, same): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), SUM(p.root = b.root) FROM srv_anchor_batches b
         JOIN srv_anchor_receipts r ON r.id = 'rc_legacy_' || b.id
         JOIN srv_anchor_publications p ON p.request_id = r.request_id",
        [],
        |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))),
    )?;
    let legacy: i64 = tx.query_row(
        "SELECT COUNT(*) FROM srv_anchor_batches WHERE primary_network = ?1",
        [UNKNOWN_NETWORK],
        |r| r.get(0),
    )?;
    if n != legacy || same != n || (rows.len() as i64) > legacy {
        bail!("anchor upgrade: receipts don't match the batches ({n} receipts, {same} same roots, {legacy} batches); nothing changed");
    }
    tx.commit()?;
    Ok(())
}

/// Copies the database beside itself before a change to anchoring data.
fn backup(s: &Store, tag: &str) -> Result<()> {
    let file: Option<String> = s
        .conn()
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(file) = file.filter(|f| !f.is_empty()) else {
        return Ok(());
    };
    let to = format!("{file}.{tag}");
    if std::path::Path::new(&to).exists() {
        return Ok(());
    }
    s.conn().execute("VACUUM INTO ?1", [&to])?;
    Ok(())
}

/// One chain the host writes to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chain {
    /// bch, btc, algorand…
    pub chain: String,
    /// mainnet, testnet…
    #[serde(default = "mainnet")]
    pub network: String,
    /// The program that writes a root on chain; empty keeps batches waiting.
    #[serde(default)]
    pub command: String,
    /// The program that prints the evidence a transaction is in a block.
    #[serde(default)]
    pub check_command: String,
    /// Minutes between anchors.
    pub every_minutes: u64,
    /// A transaction link, with {txid}.
    #[serde(default)]
    pub explorer: String,
    /// Confirmations after which an anchor is final; 0 is the chain's default.
    #[serde(default)]
    pub finality: u32,
    /// Algorand: an algod node's address, for the built-in provider
    /// (set only on the server's machine).
    #[serde(default)]
    pub algod: String,
    /// Algorand: the file holding the account's key (0600).
    #[serde(default)]
    pub key_file: String,
}

impl Chain {
    /// Whether something is set that could write to it.
    pub fn ready(&self) -> bool {
        !self.command.trim().is_empty()
            || (self.chain == "algorand"
                && !self.algod.trim().is_empty()
                && !self.key_file.trim().is_empty())
    }

    pub fn finality(&self) -> i64 {
        i64::from(if self.finality > 0 {
            self.finality
        } else {
            anchor::default_finality(&self.chain)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// The main chain's name, for people and explorers: bch, btc, algorand…
    #[serde(default = "bch")]
    pub chain: String,
    #[serde(default = "mainnet")]
    pub network: String,
    /// The program that writes a root on chain; empty keeps batches waiting.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub check_command: String,
    /// Minutes between anchors on the main chain.
    #[serde(default = "hour")]
    pub every_minutes: u64,
    /// A transaction link, with {txid}.
    #[serde(default)]
    pub explorer: String,
    #[serde(default)]
    pub finality: u32,
    /// Algorand: an algod node's address, for the built-in provider
    /// (set only on the server's machine).
    #[serde(default)]
    pub algod: String,
    /// Algorand: the file holding the account's key (0600).
    #[serde(default)]
    pub key_file: String,
    /// Writes to a second chain as well (off by default).
    #[serde(default)]
    pub multi_chain: bool,
    /// The second chain; Algorand every 5 minutes unless set.
    #[serde(default)]
    pub second: Option<Chain>,
}

fn bch() -> String {
    "bch".into()
}
fn mainnet() -> String {
    "mainnet".into()
}
fn hour() -> u64 {
    60
}

impl Default for Config {
    fn default() -> Self {
        Self {
            chain: bch(),
            network: mainnet(),
            command: String::new(),
            check_command: String::new(),
            every_minutes: 60,
            explorer: String::new(),
            finality: 0,
            algod: String::new(),
            key_file: String::new(),
            multi_chain: false,
            second: None,
        }
    }
}

/// The fast chain offered second: Algorand, every 5 minutes.
pub fn algorand() -> Chain {
    Chain {
        chain: "algorand".into(),
        network: mainnet(),
        command: String::new(),
        check_command: String::new(),
        every_minutes: 5,
        explorer: String::new(),
        finality: 0,
        algod: String::new(),
        key_file: String::new(),
    }
}

impl Config {
    pub fn main(&self) -> Chain {
        Chain {
            chain: self.chain.clone(),
            network: self.network.clone(),
            command: self.command.clone(),
            check_command: self.check_command.clone(),
            every_minutes: self.every_minutes,
            explorer: self.explorer.clone(),
            finality: self.finality,
            algod: self.algod.clone(),
            key_file: self.key_file.clone(),
        }
    }

    /// The chains written to, main first.
    pub fn chains(&self) -> Vec<Chain> {
        let mut v = vec![self.main()];
        if self.multi_chain {
            let second = self.second.clone().unwrap_or_else(algorand);
            if second.chain != self.chain {
                v.push(second);
            }
        }
        v
    }

    pub fn chain(&self, name: &str) -> Option<Chain> {
        self.chains().into_iter().find(|c| c.chain == name)
    }

    pub fn explorer_for(&self, txid: &str) -> String {
        explorer_for(&self.main(), txid)
    }
}

pub fn explorer_for(c: &Chain, txid: &str) -> String {
    let t = if !c.explorer.is_empty() {
        c.explorer.clone()
    } else {
        match (c.chain.as_str(), c.network.as_str()) {
            ("bch", "mainnet") => "https://blockchair.com/bitcoin-cash/transaction/{txid}".into(),
            ("btc", "mainnet") => "https://mempool.space/tx/{txid}".into(),
            ("eth", "mainnet") => "https://etherscan.io/tx/{txid}".into(),
            ("algorand", "mainnet") => "https://allo.info/tx/{txid}".into(),
            ("algorand", "testnet") => "https://testnet.explorer.perawallet.app/tx/{txid}".into(),
            _ => String::new(),
        }
    };
    t.replace("{txid}", txid)
}

pub fn config(s: &Store) -> Result<Config> {
    Ok(s.meta_get("anchor")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn check_chain(c: &Chain) -> Result<()> {
    ensure!(
        !c.chain.trim().is_empty() && c.chain.len() <= 32,
        "name the chain"
    );
    ensure!(c.network.len() <= 32, "invalid: network");
    // A chain proofs are checked on: only networks a checker knows, so a
    // .bfproof never names one it can't place (bch "testnet" could be
    // testnet3, testnet4 or chipnet).
    let known: Vec<&str> = anchor::NETWORKS
        .iter()
        .filter_map(|(n, _)| n.strip_prefix(&format!("{}:", c.chain)))
        .collect();
    if !known.is_empty() {
        ensure!(
            known.contains(&c.network.as_str()),
            "invalid: {} has no network {:?} here; use one of {}",
            c.chain,
            c.network,
            known.join(", ")
        );
    }
    ensure!(c.every_minutes >= 1, "at least a minute between anchors");
    Ok(())
}

pub fn set_config(s: &Store, c: &Config) -> Result<()> {
    check_chain(&c.main())?;
    if let Some(x) = &c.second {
        check_chain(x)?;
    }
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
    crate::proof_switch::ensure_on(s, &space, post)?;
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

/// A 32-byte hash from hex, or why not.
pub fn hash32(hexs: &str) -> Result<[u8; 32]> {
    let b = hex::decode(hexs.trim()).map_err(|_| anyhow!("invalid: not hex"))?;
    b.try_into()
        .map_err(|b: Vec<u8>| anyhow!("invalid: {} bytes, not 32", b.len()))
}

// MARK: providers

/// What a provider can do besides submitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// It can say whether a transaction is in a block (with evidence).
    pub status: bool,
    /// The server can check its evidence (`anchor::check_evidence`).
    pub verify: bool,
}

/// One submission to send.
#[derive(Debug, Clone)]
pub struct Request {
    pub request_id: String,
    pub chain: String,
    pub network: String,
    pub root: [u8; 32],
}

impl Request {
    pub fn payload(&self) -> Vec<u8> {
        anchor::payload(&self.root)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Submitted {
    /// The provider answered with a transaction id.
    Sent(String),
    /// It refused or failed; worth retrying later.
    Failed(String),
    /// No clear answer (a timeout): it may have been sent.
    Ambiguous(String),
    /// Not sent, and no point trying until someone acts (an unfunded
    /// wallet): waits without using up attempts. `code` is a stable
    /// error code (`wallet_unfunded`), `detail` says what to do.
    Paused { code: String, detail: String },
}

/// How long a paused destination waits before looking again.
pub const PAUSED_RETRY_MS: i64 = 10 * 60_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// In a block: the evidence, for the server to check.
    Found(Value),
    NotFound,
    /// The provider couldn't tell.
    Unknown(String),
}

/// A witness for roots: the host's command today, a test adapter, or a
/// network of Blastfurnace's own later.
pub trait AnchorProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    /// `chain:network`, as `bch:mainnet` or `algorand:testnet`.
    fn network_id(&self) -> String;
    fn capabilities(&self) -> Capabilities;
    fn submit(&self, req: &Request) -> Submitted;
    /// Whether `txid` (or, after an ambiguous submit, the request) is in a
    /// block.
    fn status(&self, req: &Request, txid: Option<&str>) -> Status;
    /// Checks evidence without the provider's word.
    fn verify(
        &self,
        req: &Request,
        txid: &str,
        evidence: &Value,
    ) -> Result<anchor::Checked, String> {
        anchor::check_evidence_on(&self.network_id(), txid, &req.payload(), evidence)
    }
}

/// How long the host's command may run.
pub const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The host's own programs (`command`, `check_command`).
pub struct CommandProvider {
    pub chain: Chain,
}

fn run_command(
    cmd: &str,
    envs: &[(&str, String)],
) -> std::result::Result<std::process::Output, String> {
    use std::io::Read;
    let mut p = std::process::Command::new("/bin/sh");
    p.arg("-c")
        .arg(cmd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in envs {
        p.env(k, v);
    }
    let mut child = p.spawn().map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let (mut out, mut err) = (vec![], vec![]);
                if let Some(mut o) = child.stdout.take() {
                    let _ = o.read_to_end(&mut out);
                }
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.read_to_end(&mut err);
                }
                return Ok(std::process::Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            Ok(None) if started.elapsed() > COMMAND_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timeout".into());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

impl CommandProvider {
    fn envs(&self, req: &Request) -> Vec<(&'static str, String)> {
        vec![
            ("BLASTFURNACE_ANCHOR_HEX", hex::encode(req.payload())),
            ("BLASTFURNACE_ANCHOR_ROOT", hex::encode(req.root)),
            ("BLASTFURNACE_ANCHOR_CHAIN", req.chain.clone()),
            ("BLASTFURNACE_ANCHOR_NETWORK", req.network.clone()),
            ("BLASTFURNACE_ANCHOR_REQUEST_ID", req.request_id.clone()),
        ]
    }
}

impl AnchorProvider for CommandProvider {
    fn provider_id(&self) -> &str {
        "command"
    }
    fn network_id(&self) -> String {
        format!("{}:{}", self.chain.chain, self.chain.network)
    }
    fn capabilities(&self) -> Capabilities {
        let status = !self.chain.check_command.trim().is_empty();
        Capabilities {
            status,
            verify: status && anchor::family(&self.chain.chain).is_some(),
        }
    }
    fn submit(&self, req: &Request) -> Submitted {
        match run_command(&self.chain.command, &self.envs(req)) {
            Ok(o) if o.status.success() => {
                let txid = String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if txid.is_empty() || txid.len() > 200 || txid.chars().any(char::is_whitespace) {
                    Submitted::Ambiguous("the anchor command printed no transaction id".into())
                } else {
                    Submitted::Sent(txid)
                }
            }
            Ok(o) => Submitted::Failed(
                String::from_utf8_lossy(&o.stderr)
                    .chars()
                    .take(500)
                    .collect(),
            ),
            Err(e) if e == "timeout" => Submitted::Ambiguous(format!(
                "the anchor command ran over {} s",
                COMMAND_TIMEOUT.as_secs()
            )),
            Err(e) => Submitted::Failed(e),
        }
    }
    fn status(&self, req: &Request, txid: Option<&str>) -> Status {
        if self.chain.check_command.trim().is_empty() {
            return Status::Unknown("no check command".into());
        }
        let mut envs = self.envs(req);
        envs.push(("BLASTFURNACE_ANCHOR_TXID", txid.unwrap_or("").to_string()));
        match run_command(&self.chain.check_command, &envs) {
            Ok(o) if o.status.success() => match serde_json::from_slice::<Value>(&o.stdout) {
                Ok(v) if v["found"] == false => Status::NotFound,
                Ok(v) => Status::Found(v),
                Err(_) => Status::Unknown("the check command printed no JSON".into()),
            },
            // Exit 1: not in a block; 2 (or anything else): can't tell.
            Ok(o) if o.status.code() == Some(1) => Status::NotFound,
            Ok(o) => Status::Unknown(
                String::from_utf8_lossy(&o.stderr)
                    .chars()
                    .take(300)
                    .collect(),
            ),
            Err(e) => Status::Unknown(e),
        }
    }
}

/// The providers for the configured destinations.
pub type Providers = dyn Fn(&Chain) -> Option<Box<dyn AnchorProvider>> + Send + Sync;

/// The host's commands: a destination without a command has no provider,
/// and its batches wait.
pub fn command_providers(c: &Chain) -> Option<Box<dyn AnchorProvider>> {
    if c.chain == "algorand" && !c.algod.trim().is_empty() && !c.key_file.trim().is_empty() {
        return match crate::algorand::load_key(&c.key_file) {
            Ok(k) => Some(Box::new(crate::algorand::Algod::new(
                &c.algod, &c.network, k,
            ))),
            Err(e) => {
                crate::admin::log("warning", format!("anchoring: {e:#}"));
                None
            }
        };
    }
    if c.command.trim().is_empty() {
        None
    } else {
        Some(Box::new(CommandProvider { chain: c.clone() }))
    }
}

/// Each destination's account, where the server holds it: the address
/// to fund and its balance (`GET /v1/admin/anchor`'s `wallets`). Programs
/// the host runs keep their own wallets and aren't shown.
pub fn wallets(cfg: &Config) -> Vec<Value> {
    cfg.chains()
        .into_iter()
        .filter(|c| c.chain == "algorand" && !c.algod.is_empty() && !c.key_file.is_empty())
        .map(|c| {
            let mut w = match crate::algorand::load_key(&c.key_file) {
                Ok(k) => crate::algorand::Algod::new(&c.algod, &c.network, k).wallet(),
                Err(e) => json!({"error": format!("{e:#}")}),
            };
            w["network_id"] = json!(format!("{}:{}", c.chain, c.network));
            w
        })
        .collect()
}

// MARK: batching

/// Gathers the waiting leaves into a batch. A malformed leaf is refused
/// (kept out, with its error) rather than replaced. A thread whose proofs
/// were turned off since keeps waiting, and goes on if they are turned on
/// again. Returns the batch id and the payload.
pub fn batch(s: &Store) -> Result<Option<(String, Vec<u8>)>> {
    let mut q = s.conn().prepare(
        "SELECT post, upto_seq, leaf, space FROM srv_anchor_leaves WHERE batch IS NULL AND error IS NULL ORDER BY marked_at",
    )?;
    let rows: Vec<(String, i64, String, String)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut look = crate::proof_switch::Lookup::new(s)?;
    let mut good = vec![];
    for (post, upto, leaf, space) in rows {
        if good.len() == 10_000 {
            break;
        }
        if look.mode(s, &space, &post)? == blastfurnace_proto::ProofMode::Off {
            continue;
        }
        match hash32(&leaf) {
            Ok(l) => good.push((post, upto, l)),
            Err(e) => {
                s.conn().execute(
                    "UPDATE srv_anchor_leaves SET error = ?3 WHERE post = ?1 AND upto_seq = ?2",
                    params![post, upto, format!("leaf refused: {e}")],
                )?;
                crate::admin::log(
                    "warning",
                    format!("anchoring: refused the leaf of {post} at {upto}: {e}"),
                );
            }
        }
    }
    if good.is_empty() {
        return Ok(None);
    }
    let leaves: Vec<[u8; 32]> = good.iter().map(|g| g.2).collect();
    let (root, proofs) = anchor::tree(&leaves);
    let id = blastfurnace_proto::new_id("ab");
    let main = config(s)?.main();
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "INSERT INTO srv_anchor_batches(id, root, chain, state, created_at, format, primary_chain, primary_network)
         VALUES (?1, ?2, ?3, 'batched', ?4, ?5, ?3, ?6)",
        params![id, hex::encode(root), main.chain, now_ms(), PROOF_VERSION, main.network],
    )?;
    for ((post, upto, _), proof) in good.iter().zip(proofs) {
        tx.execute(
            "UPDATE srv_anchor_leaves SET batch = ?3, proof = ?4 WHERE post = ?1 AND upto_seq = ?2",
            params![post, upto, id, serde_json::to_string(&proof)?],
        )?;
    }
    tx.commit()?;
    Ok(Some((id, anchor::payload(&root))))
}

/// Makes this destination's next publication over every batch it hasn't
/// published (or has only failed to), when it is due or `now`. Its
/// provider, network and request id are kept before anything is sent.
/// `None` when nothing is new or one is still pending.
pub fn plan(s: &Store, c: &Chain, now: bool) -> Result<Option<String>> {
    if !due(s, c, now)? {
        return Ok(None);
    }
    let mut q = s.conn().prepare(
        "SELECT id, root FROM srv_anchor_batches b WHERE format = ?3 AND NOT EXISTS (
            SELECT 1 FROM srv_anchor_receipts r JOIN srv_anchor_publications p ON p.request_id = r.request_id
            WHERE r.batch = b.id AND ((p.chain = ?1 AND p.network = ?2) OR (p.chain = ?1 AND p.network = ?4))
              AND p.state != 'failed')
         ORDER BY created_at LIMIT 10000",
    )?;
    let rows: Vec<(String, String)> = q
        .query_map(
            params![c.chain, c.network, PROOF_VERSION, UNKNOWN_NETWORK],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_, _>>()?;
    let mut good = vec![];
    for (b, r) in rows {
        match hash32(&r) {
            Ok(h) => good.push((b, h)),
            Err(e) => crate::admin::log(
                "warning",
                format!("anchoring: batch {b} has a malformed root ({e}); not published"),
            ),
        }
    }
    if good.is_empty() {
        return Ok(None);
    }
    let roots: Vec<[u8; 32]> = good.iter().map(|g| g.1).collect();
    let (root, paths) = anchor::tree(&roots);
    let request = blastfurnace_proto::new_id("rq");
    let t = now_ms();
    let tx = s.conn().unchecked_transaction()?;
    tx.execute(
        "INSERT INTO srv_anchor_publications(request_id, provider, chain, network, root, state, created_at)
         VALUES (?1, 'command', ?2, ?3, ?4, 'pending', ?5)",
        params![request, c.chain, c.network, hex::encode(root), t],
    )?;
    for ((b, broot), path) in good.iter().zip(paths) {
        let levels = if good.len() == 1 {
            json!([])
        } else {
            json!([{"algorithm": LEVEL_ALGORITHM, "input": hex::encode(broot), "path": path, "root": hex::encode(root)}])
        };
        tx.execute(
            "INSERT INTO srv_anchor_receipts(id, batch, request_id, version, levels, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![blastfurnace_proto::new_id("rc"), b, request, RECEIPT_VERSION, levels.to_string(), t],
        )?;
    }
    tx.commit()?;
    Ok(Some(request))
}

/// Whether a destination may publish: nothing of its is still pending, and
/// its time has come (or `now`).
fn due(s: &Store, c: &Chain, now: bool) -> Result<bool> {
    let pending: Option<String> = s
        .conn()
        .query_row(
            "SELECT request_id FROM srv_anchor_publications WHERE chain = ?1 AND network = ?2 AND state = 'pending'",
            params![c.chain, c.network],
            |r| r.get(0),
        )
        .optional()?;
    if pending.is_some() {
        return Ok(false);
    }
    let last: Option<i64> = s
        .conn()
        .query_row(
            "SELECT MAX(created_at) FROM srv_anchor_publications WHERE chain = ?1 AND network = ?2",
            params![c.chain, c.network],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(now || last.is_none_or(|l| now_ms() - l >= c.every_minutes as i64 * 60_000))
}

fn attempt(
    s: &Store,
    request: &str,
    kind: &str,
    outcome: &str,
    txid: Option<&str>,
    detail: &str,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_anchor_attempts(request_id, kind, at, outcome, txid, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![request, kind, now_ms(), outcome, txid, detail.chars().take(500).collect::<String>()],
    )?;
    Ok(())
}

/// Where anchoring reads and writes: the running server (whose lock isn't
/// held while a provider is called) or a store opened on its own.
pub trait Db {
    fn with<R>(&self, f: impl FnOnce(&Store) -> Result<R>) -> Result<R>;
}

impl Db for crate::Server {
    fn with<R>(&self, f: impl FnOnce(&Store) -> Result<R>) -> Result<R> {
        self.with_store(|s| f(s))
    }
}

impl<T: Db> Db for std::sync::Arc<T> {
    fn with<R>(&self, f: impl FnOnce(&Store) -> Result<R>) -> Result<R> {
        (**self).with(f)
    }
}

impl Db for Store {
    fn with<R>(&self, f: impl FnOnce(&Store) -> Result<R>) -> Result<R> {
        f(self)
    }
}

/// Retries a failed send after 1, 2, 4… minutes, up to an hour; after
/// this many it is `failed`, and its batches go into the next publication.
pub const MAX_ATTEMPTS: i64 = 8;

/// Sends this destination's pending publications that are due.
pub fn submit_due(srv: &impl Db, c: &Chain, p: &dyn AnchorProvider) -> Result<()> {
    let due: Vec<(String, String, i64)> = srv.with(|s| {
        let mut q = s.conn().prepare(
            "SELECT request_id, root, attempts FROM srv_anchor_publications
             WHERE chain = ?1 AND network = ?2 AND state = 'pending' AND review IS NULL AND next_try <= ?3",
        )?;
        let v = q
            .query_map(params![c.chain, c.network, now_ms()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    for (request, root, attempts) in due {
        let root = match hash32(&root) {
            Ok(r) => r,
            Err(e) => {
                srv.with(|s| {
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET state = 'failed', error = ?2 WHERE request_id = ?1",
                        params![request, format!("root refused: {e}")],
                    )?;
                    attempt(s, &request, "submit", "refused", None, &format!("root refused: {e}"))
                })?;
                continue;
            }
        };
        let req = Request {
            request_id: request.clone(),
            chain: c.chain.clone(),
            network: c.network.clone(),
            root,
        };
        let got = p.submit(&req);
        srv.with(|s| {
            let now = now_ms();
            match &got {
                Submitted::Sent(txid) => {
                    attempt(s, &request, "submit", "sent", Some(txid), "")?;
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET state = 'submitted', provider = ?2, txid = ?3, submitted_at = ?4,
                         attempts = attempts + 1, error = NULL,
                         confirmation = CASE WHEN ?5 THEN 'pending' ELSE 'unknown' END
                         WHERE request_id = ?1 AND state = 'pending'",
                        params![request, p.provider_id(), txid, now, p.capabilities().status],
                    )?;
                }
                Submitted::Failed(e) => {
                    attempt(s, &request, "submit", "failed", None, e)?;
                    let n = attempts + 1;
                    let wait = (60_000i64 << (n - 1).min(6)).min(3_600_000);
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET attempts = ?2, error = ?3, next_try = ?4,
                         state = CASE WHEN ?2 >= ?5 THEN 'failed' ELSE state END
                         WHERE request_id = ?1 AND state = 'pending'",
                        params![request, n, e.chars().take(500).collect::<String>(), now + wait, MAX_ATTEMPTS],
                    )?;
                }
                Submitted::Paused { code, detail } => {
                    let e = format!("{code}: {detail}");
                    attempt(s, &request, "submit", "paused", None, &e)?;
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET error = ?2, next_try = ?3 WHERE request_id = ?1 AND state = 'pending'",
                        params![request, e.chars().take(500).collect::<String>(), now + PAUSED_RETRY_MS],
                    )?;
                }
                Submitted::Ambiguous(e) => {
                    attempt(s, &request, "submit", "ambiguous", None, e)?;
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET attempts = attempts + 1, error = ?2,
                         review = 'ambiguous: it may have been sent; looked up by request id before any resend'
                         WHERE request_id = ?1 AND state = 'pending'",
                        params![request, e],
                    )?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// The stable code at the front of a publication's error, if it has one.
pub fn error_code(e: Option<&str>) -> Option<&'static str> {
    const CODES: &[&str] = &["wallet_unfunded"];
    let e = e?;
    CODES
        .iter()
        .copied()
        .find(|c| e.starts_with(&format!("{c}:")))
}

/// How long a submitted or orphaned transaction may go unseen in a block
/// before it counts as failed (its batches are then published again).
pub const DROPPED_AFTER_MS: i64 = 24 * 3_600_000;

/// The finality policy applied, recorded with each finalized receipt.
pub fn finality_policy(c: &Chain) -> String {
    match anchor::family(&c.chain) {
        Some("algorand") => format!("algorand-final-in-block/{}/v1", c.finality()),
        Some(f) => format!("{f}-confirmations/{}/v1", c.finality()),
        None => format!("confirmations/{}/v1", c.finality()),
    }
}

/// Applies what a status check found to one publication.
pub fn record_status(
    s: &Store,
    c: &Chain,
    p: &dyn AnchorProvider,
    request: &str,
    got: &Status,
) -> Result<String> {
    type Row = (
        Option<String>,
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
    );
    let (txid, root, state, since, old_hash, review): Row = s.conn().query_row(
        "SELECT txid, root, state, COALESCE(orphaned_at, submitted_at, created_at), block_hash, review FROM srv_anchor_publications WHERE request_id = ?1",
        [request],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    let now = now_ms();
    let req = Request {
        request_id: request.into(),
        chain: c.chain.clone(),
        network: c.network.clone(),
        root: hash32(&root)?,
    };
    match got {
        Status::Found(ev) => {
            // After an ambiguous send, the provider may name the txid.
            let txid = txid.or_else(|| ev["txid"].as_str().map(str::to_string));
            let Some(txid) = txid else {
                attempt(
                    s,
                    request,
                    "status",
                    "refused",
                    None,
                    "evidence without a transaction id",
                )?;
                return Ok(state);
            };
            match p.verify(&req, &txid, ev) {
                Ok(k) => {
                    let next = if k.confirmations >= c.finality() {
                        "finalized"
                    } else {
                        "confirmed"
                    };
                    let moved = old_hash.as_deref().is_some_and(|h| h != k.block_hash);
                    attempt(
                        s,
                        request,
                        "status",
                        next,
                        Some(&txid),
                        &format!("block {} at {}", k.block_hash, k.block_height),
                    )?;
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET state = ?2, txid = ?3, block_height = ?4, block_hash = ?5, confirmations = ?6,
                         evidence = ?7, proof_checked = ?8, confirmation = CASE WHEN ?8 THEN 'checked' ELSE 'node' END, checked_at = ?9,
                         submitted_at = COALESCE(submitted_at, ?9), orphaned_at = NULL,
                         review = CASE WHEN review LIKE 'ambiguous%' THEN NULL ELSE review END,
                         error = CASE WHEN ?10 THEN 'moved to another block (a reorganisation)' ELSE NULL END,
                         confirmed_at = CASE WHEN confirmed_at IS NULL OR ?10 THEN ?9 ELSE confirmed_at END,
                         finalized_at = CASE WHEN ?2 = 'finalized' THEN COALESCE(CASE WHEN ?10 THEN NULL ELSE finalized_at END, ?9) ELSE NULL END,
                         finality_policy = CASE WHEN ?2 = 'finalized' THEN ?11 ELSE finality_policy END
                         WHERE request_id = ?1",
                        params![request, next, txid, k.block_height, k.block_hash, k.confirmations, ev.to_string(),
                                k.proof_checked, now, moved, finality_policy(c)],
                    )?;
                    let _ = review;
                    Ok(next.to_string())
                }
                Err(e) => {
                    attempt(s, request, "status", "refused", Some(&txid), &e)?;
                    s.conn().execute(
                        "UPDATE srv_anchor_publications SET error = ?2, checked_at = ?3 WHERE request_id = ?1",
                        params![request, format!("evidence refused: {e}"), now],
                    )?;
                    Ok(state)
                }
            }
        }
        Status::NotFound => {
            let next = match state.as_str() {
                // Inclusion lost: orphaned, and checked again before any resend.
                "confirmed" | "finalized" => "orphaned",
                "submitted" | "orphaned" if now - since > DROPPED_AFTER_MS => "failed",
                other => other,
            };
            attempt(
                s,
                request,
                "status",
                if next == state { "not_found" } else { next },
                txid.as_deref(),
                "",
            )?;
            s.conn().execute(
                "UPDATE srv_anchor_publications SET state = ?2, checked_at = ?3,
                 orphaned_at = CASE WHEN ?2 = 'orphaned' AND orphaned_at IS NULL THEN ?3 WHEN ?2 = 'orphaned' THEN orphaned_at ELSE NULL END,
                 error = CASE ?2 WHEN 'orphaned' THEN 'left its block (a reorganisation); checking again' WHEN 'failed' THEN 'not seen in a block for a day' ELSE error END
                 WHERE request_id = ?1",
                params![request, next, now],
            )?;
            Ok(next.to_string())
        }
        Status::Unknown(e) => {
            attempt(s, request, "status", "unknown", txid.as_deref(), e)?;
            s.conn().execute(
                "UPDATE srv_anchor_publications SET checked_at = ?2,
                 confirmation = CASE WHEN confirmation IN ('pending', 'unknown') THEN 'unknown' ELSE confirmation END
                 WHERE request_id = ?1",
                params![request, now],
            )?;
            Ok(state)
        }
    }
}

/// Checks this destination's publications still settling, and looks up
/// ambiguous sends by request id.
pub fn check_due(srv: &impl Db, c: &Chain, p: &dyn AnchorProvider) -> Result<()> {
    if !p.capabilities().status {
        return Ok(());
    }
    let due: Vec<(String, Option<String>, String)> = srv.with(|s| {
        let mut q = s.conn().prepare(
            "SELECT request_id, txid, root FROM srv_anchor_publications WHERE chain = ?1 AND network = ?2
             AND (state IN ('submitted', 'confirmed', 'orphaned') OR (state = 'pending' AND review LIKE 'ambiguous%'))
             AND (checked_at IS NULL OR checked_at < ?3) ORDER BY created_at LIMIT 50",
        )?;
        let v = q
            .query_map(params![c.chain, c.network, now_ms() - 60_000], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    for (request, txid, root) in due {
        let Ok(root) = hash32(&root) else { continue };
        let req = Request {
            request_id: request.clone(),
            chain: c.chain.clone(),
            network: c.network.clone(),
            root,
        };
        let got = p.status(&req, txid.as_deref());
        srv.with(|s| record_status(s, c, p, &request, &got).map(|_| ()))?;
    }
    Ok(())
}

/// One round: batch what's waiting, then for each destination plan, send
/// what's due and check what's settling. `now` publishes even when a
/// destination isn't due.
pub fn tick_with(srv: &impl Db, providers: &Providers, now: bool) -> Result<Vec<String>> {
    let cfg = srv.with(config)?;
    // No provider: batches and proofs wait for one.
    let dests: Vec<(Chain, Box<dyn AnchorProvider>)> = cfg
        .chains()
        .into_iter()
        .filter_map(|c| providers(&c).map(|p| (c, p)))
        .collect();
    // Where proofs are on for every thread, snapshot what changed, once
    // something is about to be published.
    if srv.with(|s| {
        for (c, _) in &dests {
            if due(s, c, now)? {
                return Ok(true);
            }
        }
        Ok(false)
    })? {
        crate::proof_switch::auto_mark(srv)?;
    }
    srv.with(|s| batch(s).map(|_| ()))?;
    let mut made = vec![];
    for (c, p) in dests {
        if let Some(id) = srv.with(|s| plan(s, &c, now))? {
            made.push(format!("{} {id}", p.network_id()));
        }
        submit_due(srv, &c, p.as_ref())?;
        check_due(srv, &c, p.as_ref())?;
    }
    // Destinations no longer configured keep what they had: shown, not
    // dropped (a later configuration change leaves them intact).
    Ok(made)
}

pub fn tick(srv: &crate::Server, now: bool) -> Result<Vec<String>> {
    tick_with(srv, &command_providers, now)
}

/// Kept for callers before receipts: batch and publish now.
pub fn send_waiting(srv: &crate::Server) -> Result<()> {
    tick(srv, true).map(|_| ())
}

/// Lets a publication flagged after an ambiguous send go again (`resend`)
/// or takes the transaction id the host found (`txid`).
pub fn resolve(s: &Store, request: &str, txid: Option<&str>) -> Result<()> {
    let n = match txid {
        Some(t) => s.conn().execute(
            "UPDATE srv_anchor_publications SET state = 'submitted', txid = ?2, submitted_at = ?3, review = NULL
             WHERE request_id = ?1 AND state = 'pending'",
            params![request, t, now_ms()],
        )?,
        None => s.conn().execute(
            "UPDATE srv_anchor_publications SET review = NULL, next_try = 0 WHERE request_id = ?1 AND state = 'pending'",
            [request],
        )?,
    };
    ensure!(n == 1, "not found: no pending publication {request}");
    attempt(
        s,
        request,
        "resolve",
        if txid.is_some() { "txid" } else { "resend" },
        txid,
        "by the host",
    )
}

pub fn spawn(srv: crate::Shared) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || tick(&s2, false)).await;
        }
    });
}

// MARK: answers

/// Legacy state of a batch's primary receipt, as `GET /v1/anchor` gave it
/// before receipts: `anchored` means only that the provider reported
/// success (independent confirmation is in `receipts`).
fn legacy_state(state: &str) -> &'static str {
    match state {
        "pending" => "waiting",
        "failed" => "failed",
        _ => "anchored",
    }
}

fn receipts_of(s: &Store, cfg: &Config, batch: &str) -> Result<Vec<Value>> {
    let mut q = s.conn().prepare(
        "SELECT r.id, r.version, r.levels, p.request_id, p.provider, p.chain, p.network, p.root, p.state, p.txid,
                p.block_height, p.block_hash, p.confirmations, p.evidence, p.proof_checked, p.confirmation, p.finality_policy,
                p.review, p.error, p.attempts, p.created_at, p.submitted_at, p.confirmed_at, p.finalized_at, p.orphaned_at
         FROM srv_anchor_receipts r JOIN srv_anchor_publications p ON p.request_id = r.request_id
         WHERE r.batch = ?1 ORDER BY r.created_at, r.id",
    )?;
    let v = q
        .query_map([batch], |r| {
            let chain: String = r.get(5)?;
            let network: String = r.get(6)?;
            let txid: Option<String> = r.get(9)?;
            let root: String = r.get(7)?;
            let dest = cfg.chain(&chain).unwrap_or(Chain { chain: chain.clone(), network: network.clone(), ..algorand() });
            Ok(json!({
                "id": r.get::<_, String>(0)?, "receipt_version": r.get::<_, i64>(1)?,
                "levels": serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap_or(json!([])),
                "request_id": r.get::<_, String>(3)?, "provider": r.get::<_, String>(4)?,
                "chain": chain, "network": network.clone(), "network_id": format!("{chain}:{network}"),
                "root": root, "payload": hash32(&root).ok().map(|b| hex::encode(anchor::payload(&b))),
                "state": r.get::<_, String>(8)?, "txid": txid.clone(),
                "explorer": txid.filter(|_| network != UNKNOWN_NETWORK).map(|t| explorer_for(&dest, &t)),
                "block_height": r.get::<_, Option<i64>>(10)?, "block_hash": r.get::<_, Option<String>>(11)?,
                "confirmations": r.get::<_, i64>(12)?,
                "evidence": r.get::<_, Option<String>>(13)?.and_then(|e| serde_json::from_str::<Value>(&e).ok()),
                "proof_checked": r.get::<_, bool>(14)?, "confirmation": r.get::<_, String>(15)?,
                "finality_policy": r.get::<_, Option<String>>(16)?, "review": r.get::<_, Option<String>>(17)?,
                "error": r.get::<_, Option<String>>(18)?,
                "error_code": error_code(r.get::<_, Option<String>>(18)?.as_deref()),
                "attempts": r.get::<_, i64>(19)?,
                "created_at": r.get::<_, i64>(20)?, "submitted_at": r.get::<_, Option<i64>>(21)?,
                "confirmed_at": r.get::<_, Option<i64>>(22)?, "finalized_at": r.get::<_, Option<i64>>(23)?,
                "orphaned_at": r.get::<_, Option<i64>>(24)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

/// Every snapshot of a thread (spec §11.6): the fields from before
/// receipts, taken from the batch's pinned primary destination, then
/// `proof_version` and every receipt.
pub fn proofs(s: &Store, account: &str, post: &str) -> Result<Value> {
    let space: String = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
            r.get(0)
        })
        .map_err(|_| anyhow!("not found"))?;
    ensure!(
        s.role(&space, account)?.is_some() || db::is_admin(s, account)?,
        "not found"
    );
    let cfg = config(s)?;
    let mut q = s.conn().prepare(
        "SELECT l.upto_seq, l.thread, l.leaf, l.proof, l.marked_at, b.id, b.root, b.format, b.primary_chain, b.primary_network, b.chain, l.error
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
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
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
    let mut out = vec![];
    for (
        upto,
        thread,
        leaf,
        proof,
        marked_at,
        batch,
        root,
        format,
        pchain,
        pnet,
        bchain,
        leaf_error,
    ) in rows
    {
        let receipts = match &batch {
            Some(b) => receipts_of(s, &cfg, b)?,
            None => vec![],
        };
        // The pinned primary destination's latest receipt.
        let primary = receipts.iter().rev().find(|r| {
            Some(r["chain"].as_str().unwrap_or("")) == pchain.as_deref()
                && (Some(r["network"].as_str().unwrap_or("")) == pnet.as_deref()
                    || pnet.as_deref() == Some(UNKNOWN_NETWORK)
                    || r["network"] == UNKNOWN_NETWORK)
        });
        let (state, chain, txid, anchored_at, error) = match (&batch, primary) {
            (None, _) => (
                "queued",
                Value::Null,
                Value::Null,
                Value::Null,
                leaf_error.map(Value::from).unwrap_or(Value::Null),
            ),
            (Some(_), None) => (
                "waiting",
                json!(bchain.or(pchain)),
                Value::Null,
                Value::Null,
                Value::Null,
            ),
            (Some(_), Some(p)) => {
                let st = legacy_state(p["state"].as_str().unwrap_or(""));
                (
                    st,
                    p["chain"].clone(),
                    p["txid"].clone(),
                    if st == "anchored" {
                        p["submitted_at"].clone()
                    } else {
                        Value::Null
                    },
                    p["error"].clone(),
                )
            }
        };
        let explorer = txid.as_str().map(|t| cfg.explorer_for(t));
        out.push(json!({
            "upto_seq": upto, "thread": thread, "leaf": leaf, "marked_at": marked_at,
            "proof": proof.and_then(|p| serde_json::from_str::<Value>(&p).ok()),
            "batch": batch, "root": root, "chain": chain, "state": state,
            "txid": txid, "explorer": explorer, "anchored_at": anchored_at, "error": error,
            "post": post, "proof_version": format.unwrap_or(PROOF_VERSION), "receipts": receipts,
        }));
    }
    let (now, switches) = crate::proof_switch::for_post(s, &space, post)?;
    if now["mode"] == "off" {
        // Waiting for the switch, not for a chain.
        for a in out.iter_mut().filter(|a| a["batch"].is_null()) {
            a["held"] = json!(true);
        }
    }
    Ok(json!({ "anchors": out, "chain": cfg.chain, "proofs": now, "switches": switches }))
}

/// A `.bfproof` package (spec §11.7) for one snapshot of a thread: what an
/// outside party needs to check it after this server is gone. Members and
/// server admins only. With `events`, it carries the thread's signed
/// events and the device keys that signed them; deleted words stay erased
/// (`redactions` says which).
pub fn export(s: &Store, account: &str, post: &str, upto: i64, events: bool) -> Result<Value> {
    let all = proofs(s, account, post)?;
    let space: String =
        s.conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
                r.get(0)
            })?;
    let snap = all["anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["upto_seq"] == upto)
        .cloned()
        .ok_or_else(|| {
            let why = crate::proof_switch::of_post(s, &space, post)
                .ok()
                .filter(|e| e.mode == blastfurnace_proto::ProofMode::Off)
                .map(|e| format!(" ({})", e.why_off(s)))
                .unwrap_or_default();
            anyhow!("not found: no snapshot of {post} at {upto}{why}")
        })?;
    ensure!(
        snap["batch"].is_string(),
        "conflict: the snapshot isn't in a batch yet"
    );
    let ids = s.thread_events(post, upto)?;
    let th = anchor::thread_hash(&ids);
    ensure!(
        Some(hex::encode(th).as_str()) == snap["thread"].as_str(),
        "conflict: the thread's events no longer hash to the snapshot ({post} at {upto})"
    );
    let mut out = json!({
        "bfproof": 1,
        "manifest": {
            "version": 1, "proof_version": snap["proof_version"], "receipt_version": RECEIPT_VERSION,
            "algorithms": {"thread": "sha256 over event ids", "leaf": "sha256(0x00 | post | upto_seq | thread)",
                           "node": "sha256(0x01 | left | right), odd node carried up", "payload": "BLASTFURNACE1 | root (45 bytes)",
                           "level": LEVEL_ALGORITHM},
            "made_at": now_ms(),
            "not_included": ["files and attachments", "encrypted words (end-to-end spaces)", "events after the boundary"],
        },
        "origin": crate::federation::identity(s)?,
        "snapshot": {"post": post, "upto_seq": upto, "thread": snap["thread"], "leaf": snap["leaf"],
                     "event_ids": ids, "boundary": {"upto_seq": upto, "marked_at": snap["marked_at"]}},
        "batch": {"id": snap["batch"], "root": snap["root"], "format": snap["proof_version"]},
        "proof": snap["proof"],
        "receipts": snap["receipts"],
        "switches": crate::proof_switch::for_export(s, &space, post)?,
    });
    if events {
        let mut evs = vec![];
        let mut keys = serde_json::Map::new();
        let mut redactions = vec![];
        for id in out["snapshot"]["event_ids"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let id = id.as_str().unwrap_or("").to_string();
            let j: Option<String> = s
                .conn()
                .query_row("SELECT json FROM events WHERE id = ?1", [&id], |r| r.get(0))
                .optional()?;
            let Some(j) = j else { continue };
            let v: Value = serde_json::from_str(&j)?;
            if let Some(dev) = v["event"]["device"].as_str() {
                if !keys.contains_key(dev) {
                    if let Some(d) = s.device(dev)? {
                        keys.insert(
                            dev.to_string(),
                            json!({"account": d.account, "public": d.public, "revoked": d.revoked}),
                        );
                    }
                }
            }
            if let Ok(sg) = serde_json::from_value::<blastfurnace_proto::Signed>(v.clone()) {
                if sg.id != sg.event.id() {
                    redactions.push(json!({"event": id, "note": anchor::REDACTION_NOTE}));
                }
            }
            evs.push(v);
        }
        out["events"] = json!(evs);
        out["keys"] = Value::Object(keys);
        out["redactions"] = json!(redactions);
    }
    db::audit(s, account, "anchor_exported", &format!("{post} at {upto}"))?;
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    pub(crate) fn server(dir: &std::path::Path) -> crate::Shared {
        let store = Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
        crate::Server::new(
            store,
            crate::Config {
                name: "anchors".into(),
                open_registration: true,
                public_url: "http://127.0.0.1".into(),
                memory_vault: None,
                library_vault: None,
                dht_peers: vec![],
                data_dir: None,
                signpost: false,
                signpost_keys: vec![],
            },
        )
        .unwrap()
    }

    pub(crate) fn snapshot(s: &Store, post: &str) {
        let th = anchor::thread_hash(&[format!("e_{post}")]);
        let lf = anchor::leaf(post, 1, &th);
        s.conn()
            .execute(
                "INSERT INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at) VALUES (?1, 1, 's', ?2, ?3, 'a', ?4)",
                params![post, hex::encode(th), hex::encode(lf), now_ms()],
            )
            .unwrap();
    }

    /// What a test adapter published: transaction ids and payloads.
    pub(crate) type Sent = Vec<(String, Vec<u8>)>;

    /// A test adapter: answers as told, counts calls, and keeps what it
    /// published so it can answer status with real Bitcoin-style evidence.
    pub(crate) struct Mock {
        pub chain: String,
        pub network: String,
        pub up: Arc<Mutex<bool>>,
        pub calls: Arc<AtomicUsize>,
        pub sent: Arc<Mutex<Sent>>,
        pub confirmations: Arc<Mutex<i64>>,
    }

    impl Mock {
        pub fn new(chain: &str, network: &str) -> Self {
            Mock {
                chain: chain.into(),
                network: network.into(),
                up: Arc::new(Mutex::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
                sent: Arc::new(Mutex::new(vec![])),
                confirmations: Arc::new(Mutex::new(1)),
            }
        }
        pub fn share(&self) -> Mock {
            Mock {
                chain: self.chain.clone(),
                network: self.network.clone(),
                up: self.up.clone(),
                calls: self.calls.clone(),
                sent: self.sent.clone(),
                confirmations: self.confirmations.clone(),
            }
        }
    }

    impl AnchorProvider for Mock {
        fn provider_id(&self) -> &str {
            "test"
        }
        fn network_id(&self) -> String {
            format!("{}:{}", self.chain, self.network)
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                status: true,
                verify: true,
            }
        }
        fn submit(&self, req: &Request) -> Submitted {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !*self.up.lock().unwrap() {
                return Submitted::Failed("the network is down".into());
            }
            let (txid, _) = anchor::bitcoin_example(&req.payload());
            self.sent
                .lock()
                .unwrap()
                .push((txid.clone(), req.payload()));
            Submitted::Sent(txid)
        }
        fn status(&self, _req: &Request, txid: Option<&str>) -> Status {
            let sent = self.sent.lock().unwrap();
            match sent.iter().find(|(t, _)| Some(t.as_str()) == txid) {
                Some((_, p)) if self.chain == "algorand" => {
                    use base64::Engine;
                    Status::Found(json!({"round": 7, "network": self.network,
                        "note": base64::engine::general_purpose::STANDARD.encode(p)}))
                }
                Some((_, p)) => {
                    let (_, mut ev) = anchor::bitcoin_example(p);
                    ev["confirmations"] = json!(*self.confirmations.lock().unwrap());
                    ev["network"] = json!(self.network);
                    Status::Found(ev)
                }
                None => Status::NotFound,
            }
        }
    }

    fn states(s: &Store, chain: &str) -> Vec<String> {
        let mut q = s
            .conn()
            .prepare("SELECT state FROM srv_anchor_publications WHERE chain = ?1 ORDER BY created_at, request_id")
            .unwrap();
        q.query_map([chain], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn two_chains(srv: &crate::Server) {
        let cfg = Config {
            command: "unused".into(),
            multi_chain: true,
            second: Some(Chain {
                command: "unused".into(),
                network: "testnet".into(),
                ..algorand()
            }),
            ..Config::default()
        };
        srv.with_store(|s| set_config(s, &cfg)).unwrap();
    }

    #[test]
    fn each_chain_on_its_own_schedule_with_checked_states() {
        let dir = tempfile::tempdir().unwrap();
        let srv = server(dir.path());
        two_chains(&srv);
        let (bch, algo) = (
            Mock::new("bch", "mainnet"),
            Mock::new("algorand", "testnet"),
        );
        let (b2, a2) = (bch.share(), algo.share());
        let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
            Some(if c.chain == "bch" {
                Box::new(b2.share())
            } else {
                Box::new(a2.share())
            })
        };
        // Nothing marked: nothing published.
        assert!(tick_with(&srv, &providers, false).unwrap().is_empty());
        srv.with_store(|s| {
            snapshot(s, "p_1");
            Ok(())
        })
        .unwrap();
        assert_eq!(tick_with(&srv, &providers, false).unwrap().len(), 2);
        srv.with_store(|s| {
            snapshot(s, "p_2");
            Ok(())
        })
        .unwrap();
        assert!(tick_with(&srv, &providers, false).unwrap().is_empty());
        // Algorand's 5 minutes pass, BCH's hour doesn't.
        srv.with_store(|s| {
            s.conn().execute("UPDATE srv_anchor_publications SET created_at = created_at - 6 * 60000, checked_at = NULL", [])?;
            Ok(())
        })
        .unwrap();
        let made = tick_with(&srv, &providers, false).unwrap();
        assert_eq!(made.len(), 1, "{made:?}");
        assert!(made[0].starts_with("algorand:testnet"));
        // BCH's hour: one publication over the batch it hasn't published.
        srv.with_store(|s| {
            s.conn().execute("UPDATE srv_anchor_publications SET created_at = created_at - 61 * 60000, checked_at = NULL", [])?;
            Ok(())
        })
        .unwrap();
        let made = tick_with(&srv, &providers, false).unwrap();
        assert!(
            made.len() == 1 && made[0].starts_with("bch:mainnet"),
            "{made:?}"
        );
        assert_eq!(bch.calls.load(Ordering::SeqCst), 2);
        assert_eq!(algo.calls.load(Ordering::SeqCst), 2);
        let recheck = |srv: &crate::Server| {
            srv.with_store(|s| {
                s.conn()
                    .execute("UPDATE srv_anchor_publications SET checked_at = NULL", [])?;
                Ok(())
            })
            .unwrap();
            tick_with(srv, &providers, false).unwrap();
        };
        srv.with_store(|s| {
            // Checked as soon as sent: confirmed with 1 confirmation on
            // BCH, final at once on Algorand.
            assert_eq!(states(s, "bch"), vec!["confirmed", "confirmed"]);
            assert_eq!(states(s, "algorand"), vec!["finalized", "finalized"]);
            Ok(())
        })
        .unwrap();
        // Inclusion lost: orphaned, prior evidence kept, checked again.
        let sent = bch.sent.lock().unwrap().clone();
        bch.sent.lock().unwrap().clear();
        recheck(&srv);
        srv.with_store(|s| {
            assert_eq!(states(s, "bch"), vec!["orphaned", "orphaned"]);
            let ev: Option<String> = s.conn().query_row(
                "SELECT evidence FROM srv_anchor_publications WHERE chain = 'bch' LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            assert!(ev.is_some(), "prior evidence kept");
            Ok(())
        })
        .unwrap();
        // Back in a block: confirmed again; six confirmations: final, with
        // the policy recorded; final ones aren't checked again.
        *bch.sent.lock().unwrap() = sent;
        recheck(&srv);
        *bch.confirmations.lock().unwrap() = 6;
        recheck(&srv);
        bch.sent.lock().unwrap().clear();
        recheck(&srv);
        srv.with_store(|s| {
            assert_eq!(states(s, "bch"), vec!["finalized", "finalized"]);
            let p: String = s.conn().query_row(
                "SELECT finality_policy FROM srv_anchor_publications WHERE chain = 'bch' LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(p, "bitcoin-confirmations/6/v1");
            // An orphaned one unseen for a day: failed, and its batch goes
            // into a new publication (once BCH's hour has passed: request
            // ids aren't in time order, so every publication moves back).
            s.conn().execute(
                "UPDATE srv_anchor_publications SET state = 'orphaned', orphaned_at = ?1
                 WHERE chain = 'bch' AND request_id = (SELECT MAX(request_id) FROM srv_anchor_publications WHERE chain = 'bch')",
                [now_ms() - DROPPED_AFTER_MS - 1],
            )?;
            s.conn().execute(
                "UPDATE srv_anchor_publications SET created_at = created_at - 7200000 WHERE chain = 'bch'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        recheck(&srv);
        recheck(&srv);
        srv.with_store(|s| {
            let st = states(s, "bch");
            assert_eq!(st.iter().filter(|x| *x == "failed").count(), 1, "{st:?}");
            assert_eq!(st.len(), 3, "{st:?}");
            Ok(())
        })
        .unwrap();
        // Each batch's root reaches its receipts' roots through their levels.
        srv.with_store(|s| {
            let mut q = s.conn().prepare(
                "SELECT b.root, p.root, r.levels FROM srv_anchor_receipts r JOIN srv_anchor_batches b ON b.id = r.batch
                 JOIN srv_anchor_publications p ON p.request_id = r.request_id",
            )?;
            let rows: Vec<(String, String, String)> =
                q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
            assert!(rows.len() >= 5);
            for (b, p, levels) in rows {
                let levels: Value = serde_json::from_str(&levels)?;
                let mut cur = hash32(&b)?;
                for l in levels.as_array().unwrap() {
                    assert_eq!(l["algorithm"], LEVEL_ALGORITHM);
                    let path: Vec<anchor::Step> = serde_json::from_value(l["path"].clone())?;
                    let root = hash32(l["root"].as_str().unwrap())?;
                    assert!(anchor::verify(&cur, &path, &root));
                    cur = root;
                }
                assert_eq!(hex::encode(cur), p);
            }
            Ok(())
        })
        .unwrap();
    }

    /// Acceptance test 02: one provider up, one down; messaging goes on,
    /// and after a restart only the failed submission is sent again.
    /// An unfunded wallet waits: no attempts used, a stable error code,
    /// a look again in 10 minutes, and sent once it's funded.
    #[test]
    fn an_unfunded_wallet_pauses_without_using_up_attempts() {
        struct Broke(Arc<Mutex<bool>>, Mock);
        impl AnchorProvider for Broke {
            fn provider_id(&self) -> &str {
                "test"
            }
            fn network_id(&self) -> String {
                self.1.network_id()
            }
            fn capabilities(&self) -> Capabilities {
                self.1.capabilities()
            }
            fn submit(&self, req: &Request) -> Submitted {
                if *self.0.lock().unwrap() {
                    return Submitted::Paused {
                        code: "wallet_unfunded".into(),
                        detail: "fund it".into(),
                    };
                }
                self.1.submit(req)
            }
            fn status(&self, req: &Request, txid: Option<&str>) -> Status {
                self.1.status(req, txid)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let srv = server(dir.path());
        two_chains(&srv);
        let (broke, algo) = (Arc::new(Mutex::new(true)), Mock::new("algorand", "testnet"));
        let (b2, a2, m2) = (broke.clone(), algo.share(), Mock::new("bch", "mainnet"));
        let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
            Some(if c.chain == "bch" {
                Box::new(m2.share())
            } else {
                Box::new(Broke(b2.clone(), a2.share()))
            })
        };
        srv.with_store(|s| {
            snapshot(s, "p_1");
            Ok(())
        })
        .unwrap();
        for _ in 0..3 {
            tick_with(&srv, &providers, false).unwrap();
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_anchor_publications SET next_try = 0 WHERE chain = 'algorand'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        }
        srv.with_store(|s| {
            let (state, attempts, error, next): (String, i64, String, i64) = s.conn().query_row(
                "SELECT state, attempts, error, next_try FROM srv_anchor_publications WHERE chain = 'algorand'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!((state.as_str(), attempts), ("pending", 0));
            assert_eq!(error_code(Some(&error)), Some("wallet_unfunded"));
            assert_eq!(next, 0, "reset by the test; paused ones wait PAUSED_RETRY_MS");
            Ok(())
        })
        .unwrap();
        // Waits 10 minutes.
        tick_with(&srv, &providers, false).unwrap();
        let next: i64 = srv
            .with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT next_try FROM srv_anchor_publications WHERE chain = 'algorand'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert!(next >= now_ms() + PAUSED_RETRY_MS - 5_000);
        // Funded: sent on the next look.
        *broke.lock().unwrap() = false;
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_anchor_publications SET next_try = 0 WHERE chain = 'algorand'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        tick_with(&srv, &providers, false).unwrap();
        srv.with_store(|s| {
            assert_eq!(states(s, "algorand"), vec!["finalized"]);
            Ok(())
        })
        .unwrap();
    }

    /// A chain proofs are checked on takes only networks a checker knows.
    #[test]
    fn only_networks_a_checker_knows() {
        let c = |chain: &str, network: &str| Chain {
            chain: chain.into(),
            network: network.into(),
            ..algorand()
        };
        assert!(check_chain(&c("bch", "testnet"))
            .unwrap_err()
            .to_string()
            .contains("testnet4"));
        assert!(check_chain(&c("bch", "chipnet")).is_ok());
        assert!(check_chain(&c("algorand", "testnet")).is_ok());
        assert!(check_chain(&c("algorand", "betanet")).is_err());
        // A chain of the host's own: any network.
        assert!(check_chain(&c("acme-ledger", "anything")).is_ok());
    }

    #[test]
    fn a_partial_outage_recovers_only_what_failed() {
        let dir = tempfile::tempdir().unwrap();
        let (bch, algo) = (
            Mock::new("bch", "mainnet"),
            Mock::new("algorand", "testnet"),
        );
        *algo.up.lock().unwrap() = false;
        {
            let srv = server(dir.path());
            two_chains(&srv);
            let (b2, a2) = (bch.share(), algo.share());
            let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
                Some(if c.chain == "bch" {
                    Box::new(b2.share())
                } else {
                    Box::new(a2.share())
                })
            };
            srv.with_store(|s| {
                snapshot(s, "p_1");
                Ok(())
            })
            .unwrap();
            tick_with(&srv, &providers, false).unwrap();
            srv.with_store(|s| {
                // Sent and checked in the same round.
                assert_eq!(states(s, "bch"), vec!["confirmed"]);
                assert_eq!(states(s, "algorand"), vec!["pending"]);
                // Messaging isn't held up: the store takes other writes.
                s.meta_set("still_working", "yes")?;
                Ok(())
            })
            .unwrap();
        }
        // Restart: a new server on the same database, the provider back.
        *algo.up.lock().unwrap() = true;
        let srv = server(dir.path());
        let (b2, a2) = (bch.share(), algo.share());
        let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
            Some(if c.chain == "bch" {
                Box::new(b2.share())
            } else {
                Box::new(a2.share())
            })
        };
        srv.with_store(|s| {
            s.conn()
                .execute("UPDATE srv_anchor_publications SET next_try = 0", [])?;
            Ok(())
        })
        .unwrap();
        tick_with(&srv, &providers, false).unwrap();
        assert_eq!(
            bch.calls.load(Ordering::SeqCst),
            1,
            "the sent one isn't sent again"
        );
        assert_eq!(algo.calls.load(Ordering::SeqCst), 2);
        srv.with_store(|s| {
            assert_eq!(states(s, "algorand"), vec!["finalized"]);
            let attempts: Vec<String> = {
                let mut q = s.conn().prepare(
                    "SELECT a.outcome FROM srv_anchor_attempts a JOIN srv_anchor_publications p ON p.request_id = a.request_id
                     WHERE p.chain = 'algorand' AND a.kind = 'submit' ORDER BY a.id",
                )?;
                let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                v
            };
            assert_eq!(attempts, vec!["failed", "sent"]);
            Ok(())
        })
        .unwrap();
    }

    /// A server's id survives domain changes, a restore and 20 rotations;
    /// every key stays listed, and a revoked one is marked.
    #[test]
    fn the_server_identity_outlives_its_keys_and_domains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        let s = Store::open(&path, &[9u8; 32]).unwrap();
        crate::db::migrate(&s).unwrap();
        let first = crate::federation::identity(&s).unwrap();
        let id = first["server_id"].as_str().unwrap().to_string();
        assert_eq!(anchor::check_identity(&first).unwrap().0, id);
        for i in 0..20 {
            s.meta_set("fed_settings", &json!({"enabled": true, "domain": format!("d{}.example", i % 3), "url": "https://x.example"}).to_string())
                .unwrap();
            crate::federation::rotate(&s).unwrap();
        }
        let old_key = first["key_id"].as_str().unwrap();
        crate::federation::revoke_key(&s, old_key, "compromised").unwrap();
        assert!(crate::federation::revoke_key(&s, old_key, "again").is_err());
        let cur = crate::federation::identity(&s).unwrap();
        assert!(crate::federation::revoke_key(&s, cur["key_id"].as_str().unwrap(), "x").is_err());
        drop(s);
        // A restore: the database copied elsewhere and opened again.
        let copy = dir.path().join("restored.db");
        std::fs::copy(&path, &copy).unwrap();
        let s = Store::open(&copy, &[9u8; 32]).unwrap();
        let now = crate::federation::identity(&s).unwrap();
        let (got, keys) = anchor::check_identity(&now).unwrap();
        assert_eq!(got, id);
        assert_eq!(keys.len(), 21);
        assert_eq!(keys[0], (old_key.to_string(), keys[0].1));
        assert!(keys[0].1.is_some(), "revoked");
        assert!(keys[1..].iter().all(|k| k.1.is_none()));
        // Peers still get the latest 16.
        assert_eq!(crate::federation::recent_rotations(&s).len(), 16);
    }

    /// Acceptance test 04: malformed hashes are refused before batching or
    /// sending, never replaced, and no provider is called.
    #[test]
    fn malformed_hashes_never_reach_a_provider() {
        let dir = tempfile::tempdir().unwrap();
        let srv = server(dir.path());
        two_chains(&srv);
        let (bch, algo) = (
            Mock::new("bch", "mainnet"),
            Mock::new("algorand", "testnet"),
        );
        let (b2, a2) = (bch.share(), algo.share());
        let providers = move |c: &Chain| -> Option<Box<dyn AnchorProvider>> {
            Some(if c.chain == "bch" {
                Box::new(b2.share())
            } else {
                Box::new(a2.share())
            })
        };
        srv.with_store(|s| {
            for (p, leaf) in [("p_bad", "zz"), ("p_short", "abcd"), ("p_long", &"00".repeat(33)[..])] {
                s.conn().execute(
                    "INSERT INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at) VALUES (?1, 1, 's', 't', ?2, 'a', 1)",
                    params![p, leaf],
                )?;
            }
            // A batch with a malformed root (from a damaged database).
            s.conn().execute(
                "INSERT INTO srv_anchor_batches(id, root, chain, state, created_at, format, primary_chain, primary_network)
                 VALUES ('ab_bad', 'not-a-root', 'bch', 'batched', 1, 1, 'bch', 'mainnet')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(tick_with(&srv, &providers, true).unwrap().is_empty());
        assert_eq!(
            bch.calls.load(Ordering::SeqCst) + algo.calls.load(Ordering::SeqCst),
            0
        );
        srv.with_store(|s| {
            let n: i64 = s.conn().query_row(
                "SELECT COUNT(*) FROM srv_anchor_leaves WHERE error LIKE 'leaf refused%' AND batch IS NULL",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(n, 3);
            let zero: i64 = s.conn().query_row(
                "SELECT COUNT(*) FROM srv_anchor_publications WHERE root = ?1",
                [hex::encode([0u8; 32])],
                |r| r.get(0),
            )?;
            assert_eq!(zero, 0);
            assert!(hash32("zz").is_err() && hash32(&"0".repeat(64)).is_ok());
            Ok(())
        })
        .unwrap();
    }

    /// Acceptance test 01: the upgrade, run twice on a copy, keeps roots,
    /// makes one receipt per legacy destination and leaves the legacy
    /// answer unchanged.
    #[test]
    fn the_upgrade_keeps_legacy_answers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        // A database as 0.9.x left it.
        {
            let s = Store::open(&path, &[9u8; 32]).unwrap();
            crate::db::migrate(&s).unwrap();
            s.conn()
                .execute_batch(
                    "DELETE FROM srv_anchor_receipts; DELETE FROM srv_anchor_publications;",
                )
                .unwrap();
            for (id, root, txid, state, error, anchored_at) in [
                (
                    "ab_1",
                    [1u8; 32],
                    Some("tx-one"),
                    "anchored",
                    None,
                    Some(5_000i64),
                ),
                ("ab_2", [2u8; 32], None, "waiting", None, None),
                (
                    "ab_3",
                    [3u8; 32],
                    None,
                    "failed",
                    Some("wallet empty"),
                    None,
                ),
            ] {
                s.conn().execute(
                    "INSERT INTO srv_anchor_batches(id, root, chain, txid, state, error, created_at, anchored_at) VALUES (?1, ?2, 'bch', ?3, ?4, ?5, 1000, ?6)",
                    params![id, hex::encode(root), txid, state, error, anchored_at],
                ).unwrap();
                s.conn().execute(
                    "INSERT INTO srv_anchor_leaves(post, upto_seq, space, thread, leaf, marked_by, marked_at, batch, proof) VALUES ('p_1', ?1, 's', 't', ?2, 'a', 900, ?3, '[]')",
                    params![id.as_bytes()[3] as i64, hex::encode(root), id],
                ).unwrap();
            }
            s.conn().execute("UPDATE srv_anchor_batches SET format = 1, primary_chain = NULL, primary_network = NULL", []).unwrap();
        }
        let legacy = |s: &Store| -> Value {
            // The 0.9.x answer, computed as 0.9.x did.
            let mut q = s.conn().prepare(
                "SELECT l.upto_seq, b.id, b.root, b.chain, b.txid, b.state, b.anchored_at, b.error FROM srv_anchor_leaves l
                 JOIN srv_anchor_batches b ON b.id = l.batch ORDER BY l.upto_seq",
            ).unwrap();
            let v: Vec<Value> = q.query_map([], |r| {
                let txid: Option<String> = r.get(4)?;
                Ok(json!({"upto_seq": r.get::<_, i64>(0)?, "batch": r.get::<_, String>(1)?, "root": r.get::<_, String>(2)?,
                    "chain": r.get::<_, String>(3)?, "txid": txid.clone(), "state": r.get::<_, String>(5)?,
                    "anchored_at": r.get::<_, Option<i64>>(6)?, "error": r.get::<_, Option<String>>(7)?,
                    "explorer": txid.map(|t| Config::default().explorer_for(&t))}))
            }).unwrap().collect::<Result<_, _>>().unwrap();
            json!(v)
        };
        let before = legacy(&Store::open(&path, &[9u8; 32]).unwrap());
        // Upgrade a copy, twice.
        let copy = dir.path().join("copy.db");
        std::fs::copy(&path, &copy).unwrap();
        let s = Store::open(&copy, &[9u8; 32]).unwrap();
        upgrade(&s).unwrap();
        upgrade(&s).unwrap();
        let n: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM srv_anchor_receipts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3, "one receipt per legacy destination");
        assert_eq!(legacy(&s), before, "legacy columns untouched");
        assert!(std::path::Path::new(&format!("{}.pre-receipts", copy.display())).exists());
        // The legacy fields of the new answer match the old answer.
        s.conn().execute("INSERT INTO posts(id, space, author, created_seq, title, body, kind, state, deleted) VALUES ('p_1', 's', 'a', 1, '', '', 'post', 'open', 0)", []).ok();
        s.conn()
            .execute(
                "INSERT OR IGNORE INTO members(space, account, role) VALUES ('s', 'a', 'owner')",
                [],
            )
            .ok();
        let st: Vec<(String, String, Option<String>)> = {
            let mut q = s.conn().prepare("SELECT state, network, review FROM srv_anchor_publications ORDER BY request_id").unwrap();
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            st.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["submitted", "pending", "failed"]
        );
        assert!(st.iter().all(|x| x.1 == UNKNOWN_NETWORK));
        assert!(st[0].2.is_some(), "unknown network flagged for review");
        // The new answer's legacy fields, built the way proofs() builds them.
        let cfg = Config::default();
        for b in before.as_array().unwrap() {
            let receipts = receipts_of(&s, &cfg, b["batch"].as_str().unwrap()).unwrap();
            assert_eq!(receipts.len(), 1);
            let r = &receipts[0];
            assert_eq!(r["root"], b["root"]);
            let st = legacy_state(r["state"].as_str().unwrap());
            assert_eq!(st, b["state"].as_str().unwrap());
            assert_eq!(r["txid"], b["txid"]);
            assert_eq!(r["error"], b["error"]);
            if st == "anchored" {
                assert_eq!(r["submitted_at"], b["anchored_at"]);
            }
        }
    }
}
