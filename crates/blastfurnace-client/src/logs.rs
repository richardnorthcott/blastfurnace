// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! This device's logs, kept as PLE1 segments (the format Butter, Syrup and
//! FrontierStack share): each segment has its own key, wrapped with X-Wing
//! (ML-KEM-768 + X25519) to this device's log key and to any FrontierStack
//! escrow holders, and closed with a hybrid Ed25519 + ML-DSA-65 signature.
//! The log key's private half lives in the encrypted library, so reading a
//! log needs the library unlocked; writing needs nothing secret.
//!
//! Agent runs on this machine are logged in full here (the prompt, all of
//! the output, the exit status and the files the run left in its working
//! folder), while the thread only gets the trimmed, firewalled answer.
//! Segments past the retention period are shredded.

use crate::Client;
use anyhow::{ensure, Context, Result};
use blastfurnace_proto::seclog::{self, EscrowCert, HybridKey, SegmentWriter, WriterKeys};
use blastfurnace_proto::{b64, unb64};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Days kept unless the person changes it.
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
/// Most bytes of working files sealed into a run's log.
const MAX_FILES: usize = 16 << 20;

impl Client {
    pub fn logs_dir(&self) -> PathBuf {
        self.dir().join("logs")
    }

    fn log_seed(&self) -> Result<Vec<u8>> {
        self.with_store(|s| match s.meta_get("log_seed")? {
            Some(k) => unb64(&k),
            None => {
                let (seed, _) = seclog::xwing_generate();
                s.meta_set("log_seed", &b64(&seed))?;
                Ok(seed)
            }
        })
    }

    pub(crate) fn escrow(&self) -> Result<Vec<EscrowCert>> {
        self.with_store(|s| {
            Ok(s.meta_get("log_escrow")?
                .and_then(|j| serde_json::from_str(&j).ok())
                .unwrap_or_default())
        })
    }

    fn writer_keys(&self) -> Result<WriterKeys> {
        let seed = self.log_seed()?;
        Ok(WriterKeys {
            app: "blastfurnace".into(),
            host: seclog::host_id(&self.device_key()?.public().id()),
            escrow: self.escrow()?,
            local: Some(seclog::xwing_public(&seed)?),
            signer: Some(HybridKey(self.device_key()?)),
        })
    }

    /// Writes one closed segment of records for `source` (say "run").
    pub fn write_log(&self, source: &str, records: &[Value]) -> Result<PathBuf> {
        ensure!(
            source
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "bad log source"
        );
        let day = chrono_day(blastfurnace_proto::now_ms());
        let dir = self.logs_dir().join(&day);
        let mut n = 1;
        let path = loop {
            let p = dir.join(format!("{source}-{n}.plog"));
            if !p.exists() {
                break p;
            }
            n += 1;
        };
        let mut w = SegmentWriter::create(&path, &self.writer_keys()?, source)?;
        for r in records {
            // A value a person gave the run is in none of its logs.
            match crate::secrets::scrubbed(self, r) {
                Some(r) => w.append(&r)?,
                None => w.append(r)?,
            }
        }
        w.close()?;
        Ok(path)
    }

    pub fn log_list(&self) -> Result<Value> {
        let base = self.logs_dir();
        let v: Vec<Value> = seclog::segments(&base)?
            .into_iter()
            .map(|(day, p)| {
                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                let header = std::fs::read(&p).ok().and_then(|b| seclog::read_header(&b).ok()).map(|(h, _)| h);
                json!({
                    "day": day,
                    "path": p.strip_prefix(&base).unwrap_or(&p).to_string_lossy(),
                    "source": header.as_ref().map(|h| h.source.clone()),
                    "opened": header.as_ref().map(|h| h.opened.clone()),
                    "escrow": header.as_ref().map(|h| h.wraps.iter().filter(|w| w.k == "escrow").count()).unwrap_or(0),
                    "bytes": size,
                })
            })
            .collect();
        Ok(json!(v))
    }

    /// Opens a segment with this device's log key.
    pub fn log_read(&self, rel: &str) -> Result<Value> {
        ensure!(!rel.contains("..") && !rel.starts_with('/'), "bad path");
        let p = self.logs_dir().join(rel);
        let bytes = std::fs::read(&p).with_context(|| format!("not found: {rel}"))?;
        let (h, _) = seclog::read_header(&bytes)?;
        let sk = seclog::unwrap_local(&h, &self.log_seed()?)?;
        let me = self.device_key()?.public();
        let seg = seclog::open_segment(&bytes, &sk, Some(me.as_bytes()))?;
        Ok(
            json!({ "source": h.source, "opened": h.opened, "ending": format!("{:?}", seg.ending), "records": seg.lines }),
        )
    }

    /// Shreds segments older than `keep_days` days (all of them for 0).
    pub fn log_wipe(&self, keep_days: i64) -> Result<usize> {
        let keep = if keep_days <= 0 {
            None
        } else {
            blastfurnace_proto::time::parse_ymd(&chrono_day(
                blastfurnace_proto::now_ms() - keep_days * 86_400_000,
            ))
        };
        seclog::wipe(&self.logs_dir(), keep, &[])
    }

    pub fn retention_days(&self) -> i64 {
        self.with_store(|s| {
            Ok(s.meta_get("log_retention_days")?
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_RETENTION_DAYS))
        })
        .unwrap_or(DEFAULT_RETENTION_DAYS)
    }

    pub fn add_escrow(&self, cert_json: &str) -> Result<Value> {
        let cert = EscrowCert::parse(cert_json)?;
        let mut all = self.escrow()?;
        all.retain(|c| c.fingerprint() != cert.fingerprint());
        ensure!(
            all.len() < seclog::MAX_ESCROW,
            "at most {} escrow holders",
            seclog::MAX_ESCROW
        );
        all.push(cert.clone());
        self.with_store(|s| s.meta_set("log_escrow", &serde_json::to_string(&all)?))?;
        Ok(json!({ "holder": cert.holder_name, "fingerprint": cert.fingerprint() }))
    }

    /// Stops sealing new log segments to an escrow holder. Segments already
    /// sealed to them stay readable by them.
    pub fn remove_escrow(&self, fingerprint: &str) -> Result<Value> {
        let mut all = self.escrow()?;
        let before = all.len();
        all.retain(|c| c.fingerprint() != fingerprint.trim());
        ensure!(all.len() < before, "no escrow holder with that fingerprint");
        self.with_store(|s| s.meta_set("log_escrow", &serde_json::to_string(&all)?))?;
        Ok(json!({ "removed": fingerprint.trim(), "holders": all.len() }))
    }
}

/// Shreds a run's private folder when dropped, if it is still there: a run
/// that failed or was stopped leaves nothing readable behind either.
pub struct Leftovers(pub std::path::PathBuf);

impl Drop for Leftovers {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = seal_workdir(&self.0);
        }
    }
}

/// Seals a run's working folder into log records, then shreds the files.
pub fn seal_workdir(dir: &Path) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    let mut files = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)?.flatten() {
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                files.push(e.path());
            }
        }
    }
    files.sort();
    for p in &files {
        let rel = p
            .strip_prefix(dir)
            .unwrap_or(p)
            .to_string_lossy()
            .to_string();
        let size = std::fs::metadata(p).map_or(0, |m| m.len()) as usize;
        let bytes = match total.saturating_add(size) <= MAX_FILES {
            true => std::fs::read(p).unwrap_or_default(),
            false => vec![],
        };
        if bytes.len() == size && total + size <= MAX_FILES {
            total += bytes.len();
            out.push(
                json!({ "kind": "file", "name": rel, "bytes": bytes.len(), "data": b64(&bytes) }),
            );
        } else {
            out.push(json!({ "kind": "file", "name": rel, "bytes": size, "data": null, "note": "too big to keep" }));
        }
        seclog::shred(p)?;
    }
    let _ = std::fs::remove_dir_all(dir);
    Ok(out)
}

/// YYYY-MM-DD (UTC) for a time in ms.
pub fn chrono_day(ms: i64) -> String {
    blastfurnace_proto::time::day(ms).unwrap_or_else(|| "1970-01-01".into())
}
