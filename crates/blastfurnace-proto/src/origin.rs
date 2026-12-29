// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What an op says of something brought here from another tool.

use crate::check_id;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Whose something was, and when, before it was brought here from another
/// tool. Only agents (integrations) say so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// Their account here, when they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// Their name there; empty when the account says it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// When it was made there (ms).
    pub at: i64,
    /// Where it still is, there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Origin {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.name.len() <= 200, "a name is at most 200 bytes");
        ensure!(self.at > 0, "bad time");
        self.person.as_deref().map(check_id).transpose()?;
        ensure!(
            self.person.is_some() || !self.name.trim().is_empty(),
            "say whose it was"
        );
        if let Some(u) = &self.url {
            ensure!(
                u.starts_with("https://") && u.len() <= 500 && !u.contains(char::is_whitespace),
                "a link back is an https address"
            );
        }
        Ok(())
    }
}
