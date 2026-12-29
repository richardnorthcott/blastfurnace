// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Things an integration brings from another tool: whose they were, and
//! when. The signer is the integration; apps show the person the
//! [`Origin`] names. Someone without an account here is kept as `name:`
//! and their name, which [`crate::Store::person`] reads.

use anyhow::{ensure, Result};
use blastfurnace_proto::origin::Origin;
use serde::{Deserialize, Serialize};

/// Only an integration (the role `agent` in the space) says that something
/// was someone else's. `strict`: this store checks permissions (the host, or
/// a replica of a space with roles).
pub(crate) fn may_bring(from: Option<&Origin>, agent: bool, strict: bool) -> Result<()> {
    ensure!(
        from.is_none() || agent || !strict,
        "forbidden: only an integration brings things from elsewhere"
    );
    Ok(())
}

/// Whose something is: the author's, or as its origin says.
pub(crate) fn whose(me: &str, from: Option<&Origin>) -> String {
    match from {
        None => me.to_string(),
        Some(Origin {
            person: Some(p), ..
        }) => p.clone(),
        Some(o) => format!("name:{}", o.name.trim()),
    }
}

/// What is kept of an origin: the link back, and who brought it.
pub(crate) fn origin_json(me: &str, from: Option<&Origin>) -> Option<String> {
    from.map(|o| serde_json::json!({"url": o.url, "by": me}).to_string())
}

/// Where something brought from another tool came from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Brought {
    #[serde(default)]
    pub url: Option<String>,
    /// The integration's account.
    pub by: String,
}

pub(crate) fn brought(v: Option<String>) -> Option<Brought> {
    v.and_then(|j| serde_json::from_str(&j).ok())
}
