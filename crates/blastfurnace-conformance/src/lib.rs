// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A black-box conformance suite for Blastfurnace servers.
//!
//! It talks to a server only over HTTP, as any client would, and checks what
//! the protocol spec (docs/spec/blastfurnace-protocol-1.0.md) says a server
//! must do. Each check names the spec section it tests. Checks of optional
//! features run only when the server advertises the feature.
//!
//! The suite makes accounts, spaces and posts on the server it is pointed at,
//! so run it against a test server: one with open registration, or give it
//! invite codes.

mod checks;
pub mod openapi;
pub mod openapi_diff;
pub mod openapi_live;
pub mod vectors;

use serde_json::{json, Value};
use std::time::Duration;

/// What to run against.
#[derive(Debug, Clone)]
pub struct Options {
    /// The server's base URL, such as `http://127.0.0.1:8640`.
    pub server: String,
    /// Invite codes for servers without open registration. The suite needs
    /// two accounts for its permission checks and a third (an agent) for the
    /// skills check; with fewer, those are skipped.
    pub invites: Vec<String>,
    /// How long one HTTP request may take.
    pub timeout: Duration,
    /// Also check the sign-in rate limit. This uses up the limit for the
    /// suite's address for some minutes, so it is off unless asked for.
    pub rate_limits: bool,
    /// A second server, for the federation checks (spec §14). They run
    /// when both advertise `federation`; with admin accounts on both (fresh
    /// servers) the suite turns federation on with `.test` domains.
    pub peer: Option<String>,
    /// A fresh server's setup token (the file `setup-token` in its data
    /// folder): the suite's first account registers with it and becomes
    /// the server admin. Without it, a server that needs setup skips the
    /// account checks.
    pub setup_token: Option<String>,
    /// The same for `peer`.
    pub peer_setup_token: Option<String>,
}

impl Options {
    pub fn new(server: &str) -> Self {
        Self {
            server: server.trim_end_matches('/').to_string(),
            invites: Vec::new(),
            timeout: Duration::from_secs(30),
            rate_limits: false,
            peer: None,
            setup_token: None,
            peer_setup_token: None,
        }
    }
}

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The server did what the spec says.
    Pass,
    /// The server broke a MUST.
    Fail,
    /// The server didn't follow a SHOULD; not a failure.
    Warn,
    /// Not run: the feature isn't advertised, or something it needs failed.
    Skip,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::Warn => "warn",
            Status::Skip => "skip",
        }
    }
}

/// One check's result.
#[derive(Debug, Clone)]
pub struct CheckResult {
    /// A stable name, such as `sync.bad-signature`.
    pub id: String,
    /// The spec section it tests, such as `4.5`.
    pub section: String,
    pub title: String,
    /// The feature it needs, if it is optional.
    pub feature: Option<String>,
    pub status: Status,
    pub detail: String,
}

/// Everything the suite found.
#[derive(Debug, Clone)]
pub struct Report {
    pub server: String,
    pub software: Option<String>,
    pub checks: Vec<CheckResult>,
}

impl Report {
    pub fn count(&self, s: Status) -> usize {
        self.checks.iter().filter(|c| c.status == s).count()
    }

    /// True when no check failed.
    pub fn passed(&self) -> bool {
        self.count(Status::Fail) == 0
    }

    pub fn to_json(&self) -> Value {
        json!({
            "suite": concat!("blastfurnace-conformance/", env!("CARGO_PKG_VERSION")),
            "spec": SPEC,
            "server": self.server,
            "software": self.software,
            "summary": {
                "pass": self.count(Status::Pass),
                "fail": self.count(Status::Fail),
                "warn": self.count(Status::Warn),
                "skip": self.count(Status::Skip),
            },
            "passed": self.passed(),
            "checks": self.checks.iter().map(|c| json!({
                "id": c.id,
                "section": c.section,
                "title": c.title,
                "feature": c.feature,
                "status": c.status.as_str(),
                "detail": c.detail,
            })).collect::<Vec<_>>(),
        })
    }

    /// A report for people: one line per check, then a summary.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "Blastfurnace conformance: {} ({})\nSpec: {SPEC}\n\n",
            self.server,
            self.software.as_deref().unwrap_or("unknown software")
        );
        for c in &self.checks {
            let mark = match c.status {
                Status::Pass => "PASS",
                Status::Fail => "FAIL",
                Status::Warn => "WARN",
                Status::Skip => "skip",
            };
            out.push_str(&format!(
                "{mark}  §{:<5} {:<34} {}",
                c.section, c.id, c.title
            ));
            if !c.detail.is_empty() && c.status != Status::Pass {
                out.push_str(&format!("\n             {}", c.detail));
            }
            out.push('\n');
        }
        out.push_str(&format!(
            "\n{} passed, {} failed, {} warnings, {} skipped\n",
            self.count(Status::Pass),
            self.count(Status::Fail),
            self.count(Status::Warn),
            self.count(Status::Skip)
        ));
        out
    }
}

/// The spec this suite checks against.
pub const SPEC: &str = "Blastfurnace Protocol 1.0 draft (docs/spec/blastfurnace-protocol-1.0.md)";

/// Run every check against a server.
pub fn run(opts: &Options) -> Report {
    checks::run(opts)
}
