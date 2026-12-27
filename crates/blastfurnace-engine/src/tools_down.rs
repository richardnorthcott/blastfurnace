// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Tools Down (feature `tools_down`): a server admin's order that stops all
//! agent and automated work on the server, and the notice everyone sees.
//!
//! The order is kept in the store, so a restart doesn't end it. While it
//! holds, the host refuses:
//!
//! - every event of an agent, except the server's own account (whose
//!   automations the server holds back itself) and what only keeps a device
//!   in step (its node offer, an encrypted space's group);
//! - every event of a device no person sits at: a connector, an
//!   integration, a space hook, a bot app;
//! - from anyone, a run that starts, goes on or ends. It can only be paused
//!   or stopped.
//!
//! People go on writing and working as before. Replicas don't repeat these
//! checks; they apply what the host took.

use crate::Store;
use anyhow::{bail, Result};
use blastfurnace_proto::{Op, RunState, Signed};
use serde::{Deserialize, Serialize};

/// The meta key: on a host the order, on a client what its server last said.
pub const TOOLS_DOWN_KEY: &str = "tools_down";

/// How a refusal reads; apps look for its first words.
pub const TOOLS_DOWN_REFUSAL: &str =
    "forbidden: tools down: an admin has paused all agents and automated work on this server";

/// The order as it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsDown {
    pub on: bool,
    /// Grows with every change, so a client knows whether it has the latest.
    #[serde(default)]
    pub rev: i64,
    /// Which order this is; a new one each time tools go down.
    #[serde(default)]
    pub order: String,
    /// The admin's own words; empty for the standard ones.
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub since: i64,
    #[serde(default)]
    pub edited_by: Option<String>,
    #[serde(default)]
    pub edited_at: Option<i64>,
    #[serde(default)]
    pub lifted_by: Option<String>,
    #[serde(default)]
    pub lifted_at: Option<i64>,
}

impl Store {
    /// The order. One that can't be read counts as holding.
    pub fn tools_down(&self) -> Result<ToolsDown> {
        Ok(match self.meta_get(TOOLS_DOWN_KEY)? {
            None => ToolsDown::default(),
            Some(v) => serde_json::from_str(&v).unwrap_or(ToolsDown {
                on: true,
                ..Default::default()
            }),
        })
    }

    /// Fails while tools are down: for whatever does automated work.
    pub fn tools_up(&self) -> Result<()> {
        if self.tools_down()?.on {
            bail!(TOOLS_DOWN_REFUSAL);
        }
        Ok(())
    }

    /// The host's rule for a new event (see the module comment).
    pub fn check_tools_down(&self, s: &Signed) -> Result<()> {
        if !self.tools_down()?.on {
            return Ok(());
        }
        let e = &s.event;
        let refuse = match &e.op {
            Op::RunSet { state, .. } => !matches!(state, RunState::Paused | RunState::Stopped),
            Op::NodeSet { .. } | Op::MlsCommit { .. } => false,
            _ => {
                let ours = self.meta_get(crate::INTEGRATION_KEY)?.as_deref() == Some(&e.author);
                !ours
                    && (self.account(&e.author)?.is_some_and(|a| a.agent)
                        || self.signed_by_a_server_device(&e.device)?)
            }
        };
        if refuse {
            bail!(TOOLS_DOWN_REFUSAL);
        }
        Ok(())
    }

    /// The runs that haven't ended and aren't paused: (run, space, state).
    pub fn runs_under_way(&self) -> Result<Vec<(String, String, String)>> {
        let mut q = self.conn.prepare(
            "SELECT id, space, state FROM runs
             WHERE state IN ('queued', 'running', 'needs_approval') ORDER BY created_at",
        )?;
        let v = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Whether a run follows a thread in T3 Code, and so stops only there.
    pub fn run_follows_t3(&self, run: &str) -> Result<bool> {
        crate::commissions::mirrors_t3(&self.conn, run)
    }

    fn signed_by_a_server_device(&self, device: &str) -> Result<bool> {
        let Some(v) = self.meta_get(crate::DEVICE_VIA_KEY)? else {
            return Ok(false);
        };
        let v: serde_json::Value = serde_json::from_str(&v).unwrap_or_default();
        Ok(v.get(device).is_some())
    }
}
