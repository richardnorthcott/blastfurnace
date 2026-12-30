// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Custom roles, permissions, moderation, custom emoji and polls (features
//! `roles`, `moderation`, `emoji`, `polls`): the shapes and the rules that
//! need no state. The rules that need a space's state are in the engine
//! (`Store::can`), which every replica runs.
//!
//! A permission is a dotted lower-case word such as `post.create`. Every
//! account in a space has a set of them, worked out from its built-in role
//! (the defaults below, changed per space by an override on that role) and
//! then each custom role it holds, lowest position first: a role adds its
//! `allow` and then takes away its `deny`, so the higher role wins. An
//! `owner` has every permission, always.

use crate::files::FileRef;
use crate::Role;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Every permission, in alphabetical order. `*` in a role's `allow` means
/// all of them.
pub const PERMS: &[(&str, &str)] = &[
    ("ai.borrow", "Ask for agent runs on AI a teammate lent (feature ai.lend)"),
    ("apps.manage", "Add, change and remove bot apps and slash commands"),
    ("apps.use", "Use bot apps and slash commands"),
    ("attach", "Attach files to your posts and comments, and add to and change Docs & Files"),
    ("comment.create", "Comment and reply"),
    ("community.manage", "Change a community's settings, export it, set its links' policy"),
    ("emoji.manage", "Add and remove the space's custom emoji and stickers"),
    ("events.create", "Schedule community events"),
    ("invite.create", "Make join links and invite people"),
    ("manage.members", "Add and remove members and change their built-in role"),
    ("manage.posts", "Edit, delete and take files off other people's posts and comments, and off Docs & Files; not slowed by slow mode"),
    ("manage.roles", "Make, change and hand out roles below your own highest"),
    ("manage.space", "Rename the space, change its topic, archive it, set slow mode"),
    ("members.moderate", "Use the community moderation tools: mute, time out and ban people who aren't moderators, reports, admitting"),
    ("mention.everyone", "Mention @everyone and @here"),
    ("moderate.automod", "Set the space's auto-mod rules and answer what it holds"),
    ("moderate.ban", "Ban people below your highest role, and delete their recent words"),
    ("moderate.kick", "Remove people below your highest role"),
    ("moderate.timeout", "Time out and warn people below your highest role"),
    ("polls.create", "Start polls"),
    ("polls.vote", "Vote in polls"),
    ("post.create", "Start posts and branch threads"),
    ("react", "Add reactions"),
    ("stage.moderate", "Run a stage: invite speakers, mute them, end it"),
    ("voice.connect", "Join voice rooms and huddles, start huddles"),
    ("voice.manage", "Create, change and delete voice rooms"),
    ("voice.moderate", "Mute, remove, ban and lock in voice rooms"),
    ("voice.screen", "Share a screen in a voice room"),
    ("voice.speak", "Speak in voice rooms"),
    ("voice.video", "Turn on a camera in a voice room"),
];

/// Permissions a timeout takes away until it ends.
pub const TIMEOUT_BLOCKS: &[&str] = &[
    "attach",
    "comment.create",
    "events.create",
    "invite.create",
    "mention.everyone",
    "polls.create",
    "polls.vote",
    "post.create",
    "react",
    "voice.screen",
    "voice.speak",
    "voice.video",
];

pub fn is_perm(p: &str) -> bool {
    PERMS.iter().any(|(n, _)| *n == p)
}

/// What a built-in role may do before any override. These keep the
/// protocol's rules from before roles: writers (`agent` and up) post and
/// attach, every member comments and reacts, managers do everything.
pub fn defaults(role: Role) -> Vec<&'static str> {
    const GUEST: &[&str] = &["apps.use", "comment.create", "polls.vote", "react"];
    const WRITER: &[&str] = &["attach", "mention.everyone", "polls.create", "post.create"];
    const MEMBER: &[&str] = &[
        "ai.borrow",
        "events.create",
        "voice.connect",
        "voice.screen",
        "voice.speak",
        "voice.video",
    ];
    let mut v: Vec<&str> = match role {
        Role::Admin | Role::Owner => return PERMS.iter().map(|(n, _)| *n).collect(),
        Role::Guest => GUEST.to_vec(),
        Role::Agent => [GUEST, WRITER].concat(),
        Role::Member => [GUEST, WRITER, MEMBER].concat(),
        Role::Reviewer => [GUEST, WRITER, MEMBER, &["members.moderate"]].concat(),
    };
    v.sort_unstable();
    v
}

/// A built-in role's place in the hierarchy. Custom roles sit at 1 to 999,
/// between `guest`/`agent`/`member`/`reviewer` (0) and `admin` (1000).
pub fn builtin_position(role: Role) -> u32 {
    match role {
        Role::Guest | Role::Agent | Role::Member | Role::Reviewer => 0,
        Role::Admin => 1000,
        Role::Owner => 1001,
    }
}

/// The built-in role a role id names, if it is one.
pub fn builtin(id: &str) -> Option<Role> {
    serde_json::from_value(serde_json::Value::String(id.into())).ok()
}

/// A role id: 1 to 32 of `a-z`, `0-9`, `_`, `-`. The built-in role names
/// are ids too, for overrides.
pub fn role_id_ok(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// `#rrggbb`.
pub fn color_ok(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_role_set(
    role: &str,
    name: &str,
    color: Option<&str>,
    position: Option<u32>,
    mentionable: bool,
    allow: &[String],
    deny: &[String],
    removed: bool,
) -> Result<()> {
    ensure!(role_id_ok(role), "bad role id");
    ensure!(
        allow.len() <= 64 && deny.len() <= 64,
        "too many permissions"
    );
    for p in allow {
        ensure!(p == "*" || is_perm(p), "unknown permission {p:?}");
    }
    for p in deny {
        ensure!(is_perm(p), "unknown permission {p:?}");
    }
    if let Some(c) = color {
        ensure!(color_ok(c), "a colour is #rrggbb");
    }
    match builtin(role) {
        Some(r) => {
            ensure!(
                r != Role::Owner,
                "an owner can do everything; it has no override"
            );
            ensure!(
                name.is_empty()
                    && color.is_none()
                    && position.is_none()
                    && !mentionable
                    && !removed,
                "an override of a built-in role has only allow and deny"
            );
        }
        None if removed => {}
        None => {
            ensure!(
                !name.trim().is_empty() && name.chars().count() <= 100,
                "a role needs a name of up to 100 characters"
            );
            ensure!(
                matches!(position, Some(1..=999)),
                "a custom role's position is 1 to 999"
            );
        }
    }
    Ok(())
}

/// What a `moderate` op does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModAction {
    /// Mute `account` until `until`.
    Timeout,
    /// End `account`'s timeout early.
    Untimeout,
    /// Say `account` is being removed, and why (the `member_remove` follows).
    Kick,
    /// Bar `account` from the space until unbanned (a `member_remove`
    /// follows if they're in it; `delete_hours` says how far back their
    /// words go too, by `delete` events that follow).
    Ban,
    Unban,
    /// A warning on the record.
    Warn,
    /// Each person may post or comment once every `seconds` (0: off).
    SlowMode,
}

/// The longest timeout: 366 days (Discord's is 28; a community's "mute"
/// is a timeout this long).
pub const MAX_TIMEOUT_MS: i64 = 366 * 86_400_000;
/// The longest slow mode: 6 hours.
pub const MAX_SLOW_MODE: u32 = 6 * 3600;
/// How far back a ban may delete someone's words: 7 days.
pub const MAX_DELETE_HOURS: u32 = 168;

pub(crate) fn check_moderate(
    action: ModAction,
    account: Option<&str>,
    until: Option<i64>,
    seconds: Option<u32>,
    reason: Option<&str>,
    delete_hours: Option<u32>,
) -> Result<()> {
    if let Some(a) = account {
        crate::check_id(a)?;
    }
    ensure!(
        reason.is_none_or(|r| r.chars().count() <= 1000),
        "keep a reason under 1000 characters"
    );
    match action {
        ModAction::SlowMode => ensure!(
            account.is_none()
                && until.is_none()
                && delete_hours.is_none()
                && seconds.is_some_and(|s| s <= MAX_SLOW_MODE),
            "slow_mode takes seconds (0 to {MAX_SLOW_MODE}) and nobody"
        ),
        ModAction::Timeout => ensure!(
            account.is_some() && until.is_some() && seconds.is_none() && delete_hours.is_none(),
            "timeout takes an account and until"
        ),
        ModAction::Ban => ensure!(
            account.is_some()
                && until.is_none()
                && seconds.is_none()
                && delete_hours.is_none_or(|h| h <= MAX_DELETE_HOURS),
            "ban takes an account, and delete_hours of at most {MAX_DELETE_HOURS}"
        ),
        _ => ensure!(
            account.is_some() && until.is_none() && seconds.is_none() && delete_hours.is_none(),
            "this takes only an account and a reason"
        ),
    }
    Ok(())
}

/// A custom emoji's or sticker's name: 2 to 32 of `a-z`, `0-9`, `_`.
/// Written `:name:` in text and reactions.
pub fn emoji_name_ok(n: &str) -> bool {
    (2..=32).contains(&n.len())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `:name:` as a custom emoji reference, if it is one.
pub fn custom_emoji(s: &str) -> Option<&str> {
    let n = s.strip_prefix(':')?.strip_suffix(':')?;
    emoji_name_ok(n).then_some(n)
}

/// Image types a custom emoji or sticker may be.
pub const EMOJI_TYPES: &[&str] = &["image/gif", "image/png", "image/webp"];
/// The biggest custom emoji: 256 KiB, at most 128 by 128 pixels when the
/// image says.
pub const EMOJI_MAX_BYTES: u64 = 256 * 1024;
pub const EMOJI_MAX_PX: u32 = 128;
/// The biggest sticker: 512 KiB, at most 320 by 320 pixels.
pub const STICKER_MAX_BYTES: u64 = 512 * 1024;
pub const STICKER_MAX_PX: u32 = 320;

pub fn check_emoji_file(f: &FileRef, sticker: bool) -> Result<()> {
    f.validate()?;
    ensure!(
        EMOJI_TYPES.contains(&f.mime.as_str()),
        "an emoji or sticker is a PNG, GIF or WebP image"
    );
    let (bytes, px) = if sticker {
        (STICKER_MAX_BYTES, STICKER_MAX_PX)
    } else {
        (EMOJI_MAX_BYTES, EMOJI_MAX_PX)
    };
    ensure!(
        f.size <= bytes,
        "too big: a {} is at most {} KiB",
        if sticker { "sticker" } else { "custom emoji" },
        bytes / 1024
    );
    for d in [f.width, f.height].into_iter().flatten() {
        ensure!(d <= px, "too big: at most {px} by {px} pixels");
    }
    Ok(())
}

/// Who sees a poll's results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PollResults {
    #[default]
    Always,
    AfterVote,
    AfterClose,
}

pub const MAX_POLL_OPTIONS: usize = 10;

pub(crate) fn check_poll(question: &str, options: &[String], closes_at: Option<i64>) -> Result<()> {
    ensure!(
        !question.trim().is_empty() && question.chars().count() <= 300,
        "a poll needs a question of up to 300 characters"
    );
    ensure!(
        (2..=MAX_POLL_OPTIONS).contains(&options.len()),
        "a poll has 2 to {MAX_POLL_OPTIONS} options"
    );
    for o in options {
        ensure!(
            !o.trim().is_empty() && o.chars().count() <= 100,
            "an option is 1 to 100 characters"
        );
    }
    ensure!(closes_at.is_none_or(|t| t > 0), "bad closing time");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perms_are_sorted_and_defaults_known() {
        let names: Vec<&str> = PERMS.iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for r in [
            Role::Guest,
            Role::Agent,
            Role::Member,
            Role::Reviewer,
            Role::Admin,
        ] {
            assert!(defaults(r).iter().all(|p| is_perm(p)));
        }
        assert!(TIMEOUT_BLOCKS.iter().all(|p| is_perm(p)));
        assert!(defaults(Role::Agent).contains(&"post.create"));
        assert!(!defaults(Role::Guest).contains(&"post.create"));
    }

    #[test]
    fn names_and_shapes() {
        assert_eq!(custom_emoji(":party_blob:"), Some("party_blob"));
        assert_eq!(custom_emoji(":A:"), None);
        assert_eq!(builtin("admin"), Some(Role::Admin));
        assert_eq!(builtin("mods"), None);
        assert!(check_role_set(
            "mods",
            "Mods",
            Some("#e67e22"),
            Some(10),
            true,
            &["moderate.timeout".into()],
            &[],
            false
        )
        .is_ok());
        assert!(check_role_set("mods", "Mods", None, Some(1000), false, &[], &[], false).is_err());
        assert!(check_role_set(
            "member",
            "",
            None,
            None,
            false,
            &[],
            &["mention.everyone".into()],
            false
        )
        .is_ok());
        assert!(check_role_set("member", "Member", None, None, false, &[], &[], false).is_err());
        assert!(
            check_role_set("x", "X", None, Some(5), false, &["fly".into()], &[], false).is_err()
        );
    }
}
