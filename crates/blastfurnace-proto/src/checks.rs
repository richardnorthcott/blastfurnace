// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Run checks (feature `run.checks`): what an agent run did to show its
//! work holds up (tests, builds, lints, UI walkthroughs), with evidence
//! such as screen recordings, screenshots and logs.
//!
//! A check is a signed `run_check` event by the run's agent, its worker
//! (the node's device) or who asked for the run, so every replica can
//! check who vouched for it. Evidence names uploaded files by id and
//! SHA-256, so the signature covers the exact bytes too.

use crate::{check_id, MAX_BODY, MAX_TITLE};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// What a check checked.
pub const CHECK_KINDS: &[&str] = &[
    "test",
    "build",
    "lint",
    "typecheck",
    "ui",
    "e2e",
    "manual",
    "ci",
    "other",
];

/// Where a check is: `running`, or one of the final states.
pub const CHECK_STATUSES: &[&str] = &["running", "pass", "fail", "skipped", "error"];

/// What evidence is.
pub const EVIDENCE_KINDS: &[&str] = &["video", "screenshot", "log", "file", "url", "trace"];

/// Evidence per check, markers per piece of evidence.
pub const MAX_EVIDENCE: usize = 20;
pub const MAX_MARKERS: usize = 500;
/// The longest command line a check records.
pub const MAX_COMMAND: usize = 4096;

/// Passed, failed and skipped counts (tests in a suite, say).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CheckCounts {
    #[serde(default)]
    pub passed: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub skipped: u64,
}

/// A moment in a recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceMarker {
    /// Milliseconds from the start.
    pub t_ms: u64,
    pub label: String,
    /// The run step it belongs to (an index into the run's steps, from 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// pass or fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// One piece of evidence: an uploaded file (by id and SHA-256) or a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckEvidence {
    /// video, screenshot, log, file, url or trace.
    pub kind: String,
    #[serde(default)]
    pub title: String,
    /// `f_…`, uploaded to the host first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// An http(s) link, instead of a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// A still for a video (`f_…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    /// SHA-256 of the file, 64 lower-case hex digits; required with `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<EvidenceMarker>,
    /// When it was captured (ms since 1970, the recorder's clock).
    #[serde(default)]
    pub captured_at: i64,
    /// What it was captured on ("iPhone 17 simulator", "macOS 27").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

fn hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl CheckEvidence {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            EVIDENCE_KINDS.contains(&self.kind.as_str()),
            "evidence is one of: {}",
            EVIDENCE_KINDS.join(", ")
        );
        ensure!(self.title.len() <= MAX_TITLE, "evidence title is too long");
        ensure!(
            self.file.is_some() != self.url.is_some(),
            "evidence has a file or a url, not both"
        );
        if let Some(f) = &self.file {
            check_id(f)?;
            ensure!(f.starts_with("f_"), "a file id starts with f_");
            ensure!(
                self.sha256.as_deref().is_some_and(hex64),
                "evidence with a file carries its sha256 (64 lower-case hex digits)"
            );
        }
        if let Some(s) = &self.sha256 {
            ensure!(hex64(s), "sha256 is 64 lower-case hex digits");
        }
        if let Some(u) = &self.url {
            ensure!(
                u.len() <= 2048 && (u.starts_with("https://") || u.starts_with("http://")),
                "evidence's url is an http(s) link"
            );
        }
        if let Some(p) = &self.poster {
            check_id(p)?;
            ensure!(p.starts_with("f_"), "a poster is a file id (f_…)");
        }
        if let Some(m) = &self.mime {
            ensure!(crate::files::mime_ok(m), "bad evidence type");
        }
        if let Some(s) = self.size {
            ensure!(s <= crate::files::MAX_SIZE, "evidence is too big");
        }
        if let Some(d) = &self.device {
            ensure!(d.len() <= 200, "device name is too long");
        }
        ensure!(self.markers.len() <= MAX_MARKERS, "too many markers");
        for m in &self.markers {
            ensure!(m.label.len() <= MAX_TITLE, "marker label is too long");
            if let Some(s) = &m.status {
                ensure!(
                    s == "pass" || s == "fail",
                    "a marker's status is pass or fail"
                );
            }
        }
        Ok(())
    }
}

/// Size and shape checks for a `run_check` op.
#[allow(clippy::too_many_arguments)]
pub fn validate_check(
    run: &str,
    check: &str,
    name: &str,
    kind: &str,
    status: &str,
    summary: Option<&str>,
    command: Option<&str>,
    times: (Option<i64>, Option<i64>),
    evidence: &[CheckEvidence],
) -> Result<()> {
    check_id(run)?;
    check_id(check)?;
    ensure!(
        !name.trim().is_empty() && name.len() <= MAX_TITLE,
        "a check has a name of at most {MAX_TITLE} bytes"
    );
    ensure!(
        CHECK_KINDS.contains(&kind),
        "a check's kind is one of: {}",
        CHECK_KINDS.join(", ")
    );
    ensure!(
        CHECK_STATUSES.contains(&status),
        "a check's status is one of: {}",
        CHECK_STATUSES.join(", ")
    );
    ensure!(
        summary.unwrap_or("").len() <= MAX_BODY,
        "summary is too long"
    );
    ensure!(
        command.unwrap_or("").len() <= MAX_COMMAND,
        "command is too long"
    );
    if let (Some(a), Some(b)) = times {
        ensure!(b >= a, "a check finishes after it starts");
    }
    ensure!(
        evidence.len() <= MAX_EVIDENCE,
        "at most {MAX_EVIDENCE} pieces of evidence a check"
    );
    evidence.iter().try_for_each(CheckEvidence::validate)
}

/// The verdict on a run's checks: `none` with no checks; `fail` if any
/// failed or errored; `partial` if any is still running, or every one was
/// skipped; else `pass` (skipped checks alongside passing ones still pass).
pub fn verdict<'a>(statuses: impl IntoIterator<Item = &'a str>) -> &'static str {
    let (mut any, mut fail, mut running, mut pass) = (false, false, false, false);
    for s in statuses {
        any = true;
        match s {
            "fail" | "error" => fail = true,
            "running" => running = true,
            "pass" => pass = true,
            _ => {}
        }
    }
    if !any {
        "none"
    } else if fail {
        "fail"
    } else if running || !pass {
        "partial"
    } else {
        "pass"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        assert_eq!(verdict([]), "none");
        assert_eq!(verdict(["pass", "pass"]), "pass");
        assert_eq!(verdict(["pass", "skipped"]), "pass");
        assert_eq!(verdict(["skipped", "skipped"]), "partial");
        assert_eq!(verdict(["pass", "running"]), "partial");
        assert_eq!(verdict(["pass", "running", "error"]), "fail");
        assert_eq!(verdict(["fail", "pass"]), "fail");
    }

    #[test]
    fn evidence_rules() {
        let mut e = CheckEvidence {
            kind: "video".into(),
            title: "Sign in".into(),
            file: Some("f_abc".into()),
            url: None,
            mime: Some("video/mp4".into()),
            size: Some(10),
            duration_ms: Some(1000),
            poster: None,
            sha256: Some("a".repeat(64)),
            markers: vec![EvidenceMarker {
                t_ms: 10,
                label: "Tap".into(),
                step: Some(0),
                status: Some("pass".into()),
            }],
            captured_at: 1,
            device: None,
        };
        e.validate().unwrap();
        e.sha256 = None;
        assert!(e.validate().is_err());
        e.sha256 = Some("a".repeat(64));
        e.url = Some("https://example.com".into());
        assert!(e.validate().is_err());
        e.file = None;
        e.validate().unwrap();
        e.url = Some("javascript:alert(1)".into());
        assert!(e.validate().is_err());
        e.url = Some("https://example.com".into());
        e.markers[0].status = Some("maybe".into());
        assert!(e.validate().is_err());
    }
}
