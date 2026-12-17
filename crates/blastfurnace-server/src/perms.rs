// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Named permissions in a space: the single place a roles system plugs in.
//!
//! Server features ask [`can`] with a permission string rather than
//! matching role names themselves, so custom roles only need to change this
//! function. Today it maps the built-in roles; a custom-roles system should
//! look up the account's roles in the space here and answer from their
//! grants, falling back to [`builtin`].
//!
//! Permission strings are `area.verb`. Unknown strings are refused, so a
//! typo fails closed.
//!
//! | Permission | Owner, admin | Member, reviewer | Guest | Agent |
//! | --- | --- | --- | --- | --- |
//! | `voice.connect` (join voice rooms and huddles, start huddles) | yes | yes | no* | no* |
//! | `voice.speak` | yes | yes | no* | no |
//! | `voice.video` | yes | yes | no | no |
//! | `voice.screen` | yes | yes | no | no |
//! | `voice.manage` (create, change and delete voice rooms) | yes | no | no | no |
//! | `voice.moderate` (mute, kick, ban, lock in voice rooms) | yes | no | no | no |
//! | `stage.moderate` (invite to speak, move to audience, mute on stages) | yes | no | no | no |
//!
//! \* A room can let guests in to talk (`allow_guests`) and agents in to
//! listen (`allow_agents`); that is the room's setting, applied after this.

use anyhow::Result;
use blastfurnace_engine::Store;

/// Every permission this server knows.
pub const PERMISSIONS: &[&str] = &[
    "stage.moderate",
    "voice.connect",
    "voice.manage",
    "voice.moderate",
    "voice.screen",
    "voice.speak",
    "voice.video",
];

/// Whether `account` holds `perm` in `space`.
pub fn can(s: &Store, account: &str, space: &str, perm: &str) -> Result<bool> {
    let Some(role) = s.role(space, account)? else {
        return Ok(false);
    };
    Ok(builtin(&role, perm))
}

/// What the built-in roles grant.
pub fn builtin(role: &str, perm: &str) -> bool {
    if !PERMISSIONS.contains(&perm) {
        return false;
    }
    match role {
        "owner" | "admin" => true,
        "member" | "reviewer" => matches!(
            perm,
            "voice.connect" | "voice.speak" | "voice.video" | "voice.screen"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_roles() {
        assert!(builtin("owner", "stage.moderate"));
        assert!(builtin("member", "voice.screen"));
        assert!(!builtin("member", "voice.moderate"));
        assert!(!builtin("guest", "voice.connect"));
        assert!(!builtin("agent", "voice.connect"));
        assert!(!builtin("owner", "voice.typo"));
    }
}
