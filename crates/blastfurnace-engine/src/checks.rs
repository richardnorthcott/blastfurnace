// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Run checks (feature `run.checks`): the checks recorded on a run, each
//! re-verified against the signed event that carried it whenever it is
//! read, the verdict over them, and the files their evidence names.
//!
//! `run_checks.record` is the op as applied; reading a check loads its
//! event from the log, checks the signature against the device directory
//! and that the event carries exactly that record (for a sealed event, its
//! sealed view). Either changed on disk, and the check reads
//! `signature_ok: false`.

use crate::{FloorPlan, Person, Store};
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::{
    checks::verdict, CheckCounts, CheckEvidence, Op, PublicDeviceKey, Signed,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// What `run_check` (and `POST /v1/runs/{id}/checks`) takes.
#[derive(Debug, Clone, Deserialize)]
pub struct CheckInput {
    /// The check's id, to change one; a new one is made when left out.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub counts: Option<CheckCounts>,
    #[serde(default)]
    pub evidence: Vec<CheckEvidence>,
}

/// One check as it is read.
#[derive(Debug, Clone, Serialize)]
pub struct CheckOut {
    pub id: String,
    pub run: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub summary: Option<String>,
    pub command: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub counts: Option<CheckCounts>,
    pub evidence: Vec<CheckEvidence>,
    /// Who signed the latest version, from which device, in which event.
    pub signed_by: Signer,
    pub event: String,
    /// The event's signature verifies against its device's key, the device
    /// belongs to the author, and the event carries this record.
    pub signature_ok: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Signer {
    pub account: Person,
    pub device: String,
    pub device_name: Option<String>,
    /// The device was revoked after (or before) it signed.
    pub device_revoked: bool,
}

/// A run's checks and what they add up to.
#[derive(Debug, Clone, Serialize)]
pub struct RunChecks {
    pub run: String,
    /// none, pass, fail or partial.
    pub verdict: String,
    pub checks: Vec<CheckOut>,
    pub evidence_total: usize,
    /// Everyone who signed a check, once each.
    pub signed_by: Vec<Signer>,
    /// Every check verified.
    pub signature_ok: bool,
}

/// The line `runs` and `review_inbox` show for a run's checks.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ChecksSummary {
    pub verdict: String,
    pub pass: u32,
    /// Failed or errored.
    pub fail: u32,
    pub skipped: u32,
    pub running: u32,
    /// Video evidence across the checks.
    pub videos: u32,
}

impl Store {
    /// The checks on a run the viewer can see, oldest first.
    pub fn run_checks(&self, viewer: &str, run: &str) -> Result<RunChecks> {
        let space: Option<String> = self
            .conn
            .query_row("SELECT space FROM runs WHERE id = ?1", [run], |r| r.get(0))
            .optional()?;
        let space = space.ok_or_else(|| anyhow!("not found: no such run"))?;
        ensure!(
            self.role(&space, viewer)?.is_some(),
            "not found: no such run"
        );
        let rows: Vec<(String, String, String, String, String, i64, i64)> = self
            .conn
            .prepare(
                "SELECT id, record, event, author, device, created_at, updated_at
                 FROM run_checks WHERE run = ?1 ORDER BY created_at, id",
            )?
            .query_map([run], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut checks = Vec::new();
        for (id, record, event, author, device, created_at, updated_at) in rows {
            let op: Option<Op> = serde_json::from_str(&record).ok();
            let signature_ok = op
                .as_ref()
                .is_some_and(|op| self.check_event_ok(&event, &author, &device, op));
            let dev = self.device(&device)?;
            let signed_by = Signer {
                account: self.person(&author)?,
                device: device.clone(),
                device_name: dev.as_ref().map(|d| d.name.clone()),
                device_revoked: dev.as_ref().is_some_and(|d| d.revoked),
            };
            let Some(Op::RunCheck {
                name,
                check_kind,
                status,
                summary,
                command,
                started_at,
                finished_at,
                counts,
                evidence,
                ..
            }) = op
            else {
                continue;
            };
            checks.push(CheckOut {
                id,
                run: run.to_string(),
                name,
                kind: check_kind,
                status,
                summary,
                command,
                started_at,
                finished_at,
                counts,
                evidence,
                signed_by,
                event,
                signature_ok,
                created_at,
                updated_at,
            });
        }
        let mut signers: Vec<Signer> = Vec::new();
        for c in &checks {
            if !signers.contains(&c.signed_by) {
                signers.push(c.signed_by.clone());
            }
        }
        Ok(RunChecks {
            run: run.to_string(),
            verdict: verdict(checks.iter().map(|c| c.status.as_str())).into(),
            evidence_total: checks.iter().map(|c| c.evidence.len()).sum(),
            signature_ok: checks.iter().all(|c| c.signature_ok),
            signed_by: signers,
            checks,
        })
    }

    /// Whether the logged event `id` is a valid signature by `device` of
    /// `author` over `op` (or, sealed, over its sealed view).
    fn check_event_ok(&self, id: &str, author: &str, device: &str, op: &Op) -> bool {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM events WHERE id = ?1 AND redacted = 0",
                [id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let Some(s) = json.and_then(|j| serde_json::from_str::<Signed>(&j).ok()) else {
            return false;
        };
        let carries = if s.event.e2ee.is_some() {
            s.event.op == op.seal_view()
        } else {
            s.event.op == *op
        };
        if !carries || s.id != id || s.event.author != author || s.event.device != device {
            return false;
        }
        // Signed when the device was good; a later revocation is shown,
        // not held against the signature.
        let Ok(Some(d)) = self.device(device) else {
            return false;
        };
        d.account == author
            && PublicDeviceKey::from_b64(&d.public)
                .and_then(|k| s.verify(&k))
                .is_ok()
    }

    /// Counts for the run's checks (from the table; [`Store::run_checks`]
    /// verifies).
    pub fn checks_summary(&self, run: &str) -> Result<ChecksSummary> {
        let rows: Vec<(String, String)> = self
            .conn
            .prepare("SELECT status, record FROM run_checks WHERE run = ?1")?
            .query_map([run], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = ChecksSummary {
            verdict: verdict(rows.iter().map(|r| r.0.as_str())).into(),
            ..Default::default()
        };
        for (status, record) in &rows {
            match status.as_str() {
                "pass" => out.pass += 1,
                "fail" | "error" => out.fail += 1,
                "skipped" => out.skipped += 1,
                _ => out.running += 1,
            }
            if let Ok(Op::RunCheck { evidence, .. }) = serde_json::from_str::<Op>(record) {
                out.videos += evidence.iter().filter(|e| e.kind == "video").count() as u32;
            }
        }
        Ok(out)
    }

    /// Whether `viewer` may record a check on the run from `device`: the
    /// run's agent, its node (device) or the node's owner, or who asked.
    /// The same rule `apply.rs` enforces, checked first for a clear error.
    pub fn may_record_check(&self, viewer: &str, device: &str, run: &str) -> Result<String> {
        let r: Option<(String, String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT space, agent, requested_by, node FROM runs WHERE id = ?1",
                [run],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)),
            )
            .optional()?;
        let (space, agent, by, node) = r.ok_or_else(|| anyhow!("not found: no such run"))?;
        ensure!(
            self.role(&space, viewer)?.is_some(),
            "not found: no such run"
        );
        let owner: Option<String> = match &node {
            Some(n) => self
                .conn
                .query_row(
                    "SELECT account FROM nodes WHERE space = ?1 AND device = ?2",
                    params![space, n],
                    |x| x.get(0),
                )
                .optional()?,
            None => None,
        };
        ensure!(
            viewer == agent
                || viewer == by
                || node.as_deref() == Some(device)
                || owner.as_deref() == Some(viewer),
            "forbidden: only the run's agent, its node or who asked for it can record a check on it"
        );
        Ok(space)
    }

    /// The op that records (or changes) a check on a run, from `device`.
    pub fn plan_run_check(
        &self,
        viewer: &str,
        device: &str,
        run: &str,
        input: CheckInput,
    ) -> Result<FloorPlan> {
        let space = self.may_record_check(viewer, device, run)?;
        let check = match input.id.filter(|i| !i.is_empty()) {
            Some(id) => {
                let on: Option<String> = self
                    .conn
                    .query_row("SELECT run FROM run_checks WHERE id = ?1", [&id], |r| {
                        r.get(0)
                    })
                    .optional()?;
                ensure!(
                    on.is_none_or(|r| r == run),
                    "invalid: check {id} is on another run"
                );
                id
            }
            None => blastfurnace_proto::new_id("k"),
        };
        let now = blastfurnace_proto::now_ms();
        let mut evidence = input.evidence;
        for e in &mut evidence {
            if e.captured_at == 0 {
                e.captured_at = now;
            }
            if let Some(h) = &mut e.sha256 {
                *h = h.to_ascii_lowercase();
            }
        }
        let finished_at = input
            .finished_at
            .or_else(|| (input.status != "running").then_some(now));
        let op = Op::RunCheck {
            run: run.to_string(),
            check: check.clone(),
            name: input.name.trim().to_string(),
            check_kind: input.kind,
            status: input.status.clone(),
            summary: input.summary.filter(|x| !x.is_empty()),
            command: input.command.filter(|x| !x.is_empty()),
            started_at: input.started_at,
            finished_at,
            counts: input.counts,
            evidence,
        };
        op.validate().map_err(|e| anyhow!("invalid: {e}"))?;
        Ok(FloorPlan {
            space,
            ops: vec![op],
            out: json!({"run": run, "check": check, "status": input.status}),
        })
    }

    /// Whether `account` may read a file because a check on a run in one
    /// of their spaces names it (on a post that wasn't deleted).
    pub fn check_file_readable(&self, account: &str, file: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_check_files f
                 JOIN members m ON m.space = f.space AND m.account = ?2
                 JOIN runs r ON r.id = f.run
                 JOIN posts p ON p.id = r.post AND p.deleted = 0
                 WHERE f.file = ?1)",
            params![file, account],
            |r| r.get(0),
        )?)
    }

    /// Whether a check on a live run holds the file.
    pub fn check_holds_file(&self, file: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_check_files f
                 JOIN runs r ON r.id = f.run
                 JOIN posts p ON p.id = r.post AND p.deleted = 0
                 WHERE f.file = ?1)",
            [file],
            |r| r.get(0),
        )?)
    }

    /// Whether any check ever named the file.
    pub fn check_ever_named_file(&self, file: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'run_check'
                 AND instr(json, ?1) > 0)",
            [format!("\"{file}\"")],
            |r| r.get(0),
        )?)
    }
}
