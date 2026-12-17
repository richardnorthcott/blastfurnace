// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Named permissions in a space: the one place the server asks whether
//! someone may do something (features `roles`, `moderation`).
//!
//! Server features ask [`can`] with a permission string rather than
//! matching role names themselves. The answer comes from the roles system:
//! the engine's `Store::can` works it out from the space's signed log
//! (the built-in role's defaults, the space's override of that role, then
//! custom roles by position, and moderation timeouts), so every replica
//! agrees; this function adds what only the host decides (auto-mod
//! timeouts). PROTOCOL.md, "Roles, moderation, auto-mod…", has the model.
//!
//! Permission strings are `area.verb`, listed with what each allows in
//! [`blastfurnace_proto::perms::PERMS`]. Unknown strings are refused, so a
//! typo fails closed. Add a new one there (with its defaults) rather than
//! checking role names by hand.
//!
//! The built-in roles' defaults for voice (before any override or custom
//! role):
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
use blastfurnace_proto::perms as p;
use blastfurnace_proto::Role;

/// Whether `account` holds `perm` in `space` now.
pub fn can(s: &Store, account: &str, space: &str, perm: &str) -> Result<bool> {
    if !p::is_perm(perm) || !s.can(account, space, perm)? {
        return Ok(false);
    }
    if p::TIMEOUT_BLOCKS.contains(&perm) && crate::automod::timed_out(s, space, account)?.is_some()
    {
        return Ok(false);
    }
    Ok(true)
}

/// What a built-in role grants by default (before a space's override or
/// custom roles).
pub fn builtin(role: &str, perm: &str) -> bool {
    p::is_perm(perm)
        && serde_json::from_value::<Role>(serde_json::Value::String(role.into()))
            .is_ok_and(|r| p::defaults(r).contains(&perm))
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
        assert!(builtin("reviewer", "members.moderate"));
        assert!(!builtin("member", "invite.create"));
    }
}
