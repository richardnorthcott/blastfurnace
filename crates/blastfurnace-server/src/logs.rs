// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's own encrypted logs (PLE1, as on devices): every AI call it
//! makes, with prompt and answer, so a Master Smith or a FrontierStack escrow
//! holder can audit what was sent. The log key is kept in the encrypted
//! database; segments past the retention period are shredded.

use anyhow::{ensure, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::seclog::{self, EscrowCert, HybridKey, SegmentWriter, WriterKeys};
use blastfurnace_proto::{b64, unb64};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn seed(s: &Store) -> Result<Vec<u8>> {
    match s.meta_get("log_seed")? {
        Some(k) => unb64(&k),
        None => {
            let (seed, _) = seclog::xwing_generate();
            s.meta_set("log_seed", &b64(&seed))?;
            Ok(seed)
        }
    }
}

pub fn escrow(s: &Store) -> Result<Vec<EscrowCert>> {
    Ok(s.meta_get("log_escrow")?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default())
}

pub fn add_escrow(s: &Store, cert_json: &str) -> Result<Value> {
    let cert = EscrowCert::parse(cert_json)?;
    let mut all = escrow(s)?;
    all.retain(|c| c.fingerprint() != cert.fingerprint());
    ensure!(
        all.len() < seclog::MAX_ESCROW,
        "at most {} escrow holders",
        seclog::MAX_ESCROW
    );
    all.push(cert.clone());
    s.meta_set("log_escrow", &serde_json::to_string(&all)?)?;
    Ok(json!({ "holder": cert.holder_name, "fingerprint": cert.fingerprint() }))
}

pub fn retention_days(s: &Store) -> i64 {
    s.meta_get("log_retention_days")
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(90)
}

fn day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

/// Writes one closed segment under `<data>/logs`.
pub fn write(
    dir: &Path,
    s: &Store,
    signer: &blastfurnace_proto::keys::DeviceKey,
    source: &str,
    records: &[Value],
) -> Result<PathBuf> {
    let base = dir.join("logs").join(day(blastfurnace_proto::now_ms()));
    let mut n = 1;
    let path = loop {
        let p = base.join(format!("{source}-{n}.plog"));
        if !p.exists() {
            break p;
        }
        n += 1;
    };
    let keys = WriterKeys {
        app: "blastfurnace-server".into(),
        host: seclog::host_id(&signer.public().id()),
        escrow: escrow(s)?,
        local: Some(seclog::xwing_public(&seed(s)?)?),
        signer: Some(HybridKey(signer.clone())),
    };
    let mut w = SegmentWriter::create(&path, &keys, source)?;
    for r in records {
        w.append(r)?;
    }
    w.close()?;
    Ok(path)
}

pub fn wipe(dir: &Path, keep_days: i64) -> Result<usize> {
    let keep = chrono::NaiveDate::parse_from_str(
        &day(blastfurnace_proto::now_ms() - keep_days.max(1) * 86_400_000),
        "%Y-%m-%d",
    )
    .ok();
    seclog::wipe(&dir.join("logs"), keep, &[])
}

/// Opens a segment with the server's log key.
pub fn read(
    dir: &Path,
    s: &Store,
    signer: &blastfurnace_proto::keys::DeviceKey,
    rel: &str,
) -> Result<Value> {
    ensure!(!rel.contains("..") && !rel.starts_with('/'), "bad path");
    let bytes = std::fs::read(dir.join("logs").join(rel))?;
    let (h, _) = seclog::read_header(&bytes)?;
    let sk = seclog::unwrap_local(&h, &seed(s)?)?;
    let seg = seclog::open_segment(&bytes, &sk, Some(signer.public().as_bytes()))?;
    Ok(
        json!({ "source": h.source, "opened": h.opened, "ending": format!("{:?}", seg.ending), "records": seg.lines }),
    )
}

pub fn list(dir: &Path) -> Result<Vec<String>> {
    let base = dir.join("logs");
    Ok(seclog::segments(&base)?
        .into_iter()
        .map(|(_, p)| {
            p.strip_prefix(&base)
                .unwrap_or(&p)
                .to_string_lossy()
                .into_owned()
        })
        .collect())
}
