// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server's side of the prompt firewall. Clients check before they sign;
//! the server checks again, because not every client is ours.

use anyhow::{bail, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::firewall::{self, Mode, Policy};
use blastfurnace_proto::Signed;
use rusqlite::OptionalExtension;

pub fn policy(s: &Store) -> Policy {
    s.meta_get("firewall")
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub fn set_policy(s: &Store, p: &Policy) -> Result<()> {
    s.meta_set("firewall", &serde_json::to_string(p)?)
}

/// A direct message between people only: no agent reads it, nothing sends it on.
pub fn exempt(s: &Store, p: &Policy, space: &str) -> Result<bool> {
    if !p.exempt_dms {
        return Ok(false);
    }
    let kind: Option<String> = s
        .conn()
        .query_row("SELECT kind FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?;
    if kind.as_deref() != Some("dm") {
        return Ok(false);
    }
    let agents: i64 = s.conn().query_row(
        "SELECT count(*) FROM members m JOIN accounts a ON a.id = m.account WHERE m.space = ?1 AND a.agent = 1",
        [space],
        |r| r.get(0),
    )?;
    Ok(agents == 0)
}

/// Refuses an event that would put a secret in a shared space.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    // An attached file must be the one uploaded (not a secret check, but
    // every way an event comes in passes here).
    crate::attachments::check_event(s, ev)?;
    let p = policy(s);
    if matches!(p.mode, Mode::Off | Mode::Warn) {
        return Ok(());
    }
    let found = ev.event.op.secrets();
    if found.is_empty() || exempt(s, &p, &ev.event.space)? {
        return Ok(());
    }
    bail!(
        "secret: this has {} in it; take it out, or keep it in a direct message",
        firewall::describe(&found)
    )
}

/// Text written to the Library, memory or the calendar.
pub fn clean(s: &Store, text: &str) -> Result<String> {
    let p = policy(s);
    match p.mode {
        Mode::Off | Mode::Warn => Ok(text.to_string()),
        Mode::Redact => Ok(firewall::redact(text).0),
        Mode::Block => {
            let found = firewall::scan(text);
            if found.is_empty() {
                Ok(text.to_string())
            } else {
                bail!(
                    "secret: this has {} in it; take it out first",
                    firewall::describe(&found)
                )
            }
        }
    }
}

/// Text leaving for an AI provider or another machine: always redacted,
/// whatever the mode (unless the firewall is off).
pub fn outbound(s: &Store, text: &str) -> String {
    if policy(s).mode == Mode::Off {
        return text.to_string();
    }
    firewall::redact(text).0
}

/// Text coming in from outside (an import, a bridge) on its way to posts
/// agents read: redacted unless the firewall is off or only warns.
pub fn inbound(s: &Store, text: &str) -> String {
    match policy(s).mode {
        Mode::Redact | Mode::Block => firewall::redact(text).0,
        Mode::Off | Mode::Warn => text.to_string(),
    }
}
