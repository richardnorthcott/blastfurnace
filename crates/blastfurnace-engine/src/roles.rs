// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Custom roles and permissions, moderation, custom emoji and polls
//! (features `roles`, `moderation`, `emoji`, `polls`).
//!
//! [`Store::can`] is the one place a permission is decided. It reads only
//! the space's own signed events (its members, roles, overrides, role
//! holders, bans and timeouts), so every replica that holds the space
//! works out the same answer as the host. Apps and the server ask it;
//! `apply.rs` asks [`perms_of`] while applying events.

use crate::Store;
use anyhow::Result;
use blastfurnace_proto::perms::{self, ModAction, PollResults};
use blastfurnace_proto::{FileRef, Role};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeSet;

pub(crate) fn role_of(c: &Connection, space: &str, account: &str) -> Result<Option<Role>> {
    let r: Option<String> = c
        .query_row(
            "SELECT role FROM members WHERE space = ?1 AND account = ?2",
            params![space, account],
            |r| r.get(0),
        )
        .optional()?;
    Ok(r.and_then(|s| perms::builtin(&s)))
}

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

/// Whether the space has any role or override, which turns on the
/// replica-side permission checks for the protocol's older ops (spec §6.12).
pub(crate) fn role_enabled(c: &Connection, space: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM roles WHERE space = ?1)",
        [space],
        |r| r.get(0),
    )?)
}

/// What `account` may do in `space` by the signed log alone (timeouts
/// aside): `None` when it isn't a member.
pub(crate) fn perms_of(
    c: &Connection,
    space: &str,
    account: &str,
) -> Result<Option<BTreeSet<String>>> {
    let Some(role) = role_of(c, space, account)? else {
        return Ok(None);
    };
    let all = || perms::PERMS.iter().map(|(n, _)| n.to_string()).collect();
    if role == Role::Owner {
        return Ok(Some(all()));
    }
    let mut set: BTreeSet<String> = perms::defaults(role)
        .into_iter()
        .map(String::from)
        .collect();
    let layer = |set: &mut BTreeSet<String>, allow: &str, deny: &str| {
        for p in json_list(allow) {
            if p == "*" {
                *set = all();
            } else {
                set.insert(p);
            }
        }
        for p in json_list(deny) {
            set.remove(&p);
        }
    };
    let base_role = serde_json::to_value(role)?
        .as_str()
        .unwrap_or_default()
        .to_string();
    if let Some((a, d)) = c
        .query_row(
            "SELECT allow, deny FROM roles WHERE space = ?1 AND id = ?2",
            params![space, base_role],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        layer(&mut set, &a, &d);
    }
    let mut st = c.prepare(
        "SELECT r.allow, r.deny FROM role_members m JOIN roles r ON r.space = m.space AND r.id = m.role
         WHERE m.space = ?1 AND m.account = ?2 ORDER BY r.position, r.id",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map(params![space, account], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (a, d) in rows {
        layer(&mut set, &a, &d);
    }
    Ok(Some(set))
}

pub(crate) fn has(c: &Connection, space: &str, account: &str, perm: &str) -> Result<bool> {
    Ok(perms_of(c, space, account)?.is_some_and(|s| s.contains(perm)))
}

/// An account's place in the hierarchy: its built-in role's, or its
/// highest custom role's, whichever is higher. Not a member: none.
pub(crate) fn highest(c: &Connection, space: &str, account: &str) -> Result<Option<u32>> {
    let Some(role) = role_of(c, space, account)? else {
        return Ok(None);
    };
    let custom: Option<u32> = c.query_row(
        "SELECT max(r.position) FROM role_members m JOIN roles r ON r.space = m.space AND r.id = m.role
         WHERE m.space = ?1 AND m.account = ?2",
        params![space, account],
        |r| r.get(0),
    )?;
    Ok(Some(perms::builtin_position(role).max(custom.unwrap_or(0))))
}

/// Whether `actor` outranks `target` (an owner outranks everyone but
/// another owner; nobody outranks themselves).
pub(crate) fn outranks(c: &Connection, space: &str, actor: &str, target: &str) -> Result<bool> {
    if actor == target {
        return Ok(false);
    }
    let a = highest(c, space, actor)?.unwrap_or(0);
    let t = highest(c, space, target)?.unwrap_or(0);
    Ok(a > t)
}

/// When `account`'s timeout in `space` ends, if it is timed out at `now`.
pub(crate) fn timed_out(
    c: &Connection,
    space: &str,
    account: &str,
    now: i64,
) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT until FROM mod_timeouts WHERE space = ?1 AND account = ?2 AND until > ?3",
        params![space, account, now],
        |r| r.get(0),
    )
    .optional()?)
}

pub(crate) fn banned(c: &Connection, space: &str, account: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM mod_bans WHERE space = ?1 AND account = ?2)",
        params![space, account],
        |r| r.get(0),
    )?)
}

/// Seconds of slow mode in the space (0: off).
pub(crate) fn slow_mode(c: &Connection, space: &str) -> Result<i64> {
    Ok(
        c.query_row("SELECT slow_mode FROM spaces WHERE id = ?1", [space], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(0),
    )
}

/// A role as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct RoleInfo {
    pub id: String,
    pub name: String,
    pub color: Option<String>,
    /// None for a built-in role's override.
    pub position: Option<u32>,
    pub mentionable: bool,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub builtin: bool,
    /// Who holds it (custom roles).
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModEntry {
    pub seq: i64,
    pub actor: String,
    pub action: String,
    pub account: Option<String>,
    pub reason: Option<String>,
    pub until: Option<i64>,
    pub seconds: Option<u32>,
    pub delete_hours: Option<u32>,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmojiInfo {
    pub name: String,
    pub file: FileRef,
    pub sticker: bool,
    pub by: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PollInfo {
    pub id: String,
    pub space: String,
    pub post: String,
    pub author: String,
    pub question: String,
    pub options: Vec<String>,
    pub multi: bool,
    pub anonymous: bool,
    pub closes_at: Option<i64>,
    pub results: PollResults,
    pub closed: bool,
    /// Votes per option (signed polls; anonymous ones are tallied by the host).
    pub tally: Vec<i64>,
    pub voters: i64,
    /// The viewer's own choices.
    pub mine: Vec<u8>,
}

impl Store {
    /// May `account` do `perm` in `space` now? The one permission check:
    /// built-in role, the space's override of it, custom roles (highest
    /// wins), and an active timeout, which takes away
    /// [`perms::TIMEOUT_BLOCKS`]. Owners may do everything; non-members
    /// nothing. Unknown permissions are refused.
    pub fn can(&self, account: &str, space: &str, perm: &str) -> Result<bool> {
        self.can_at(account, space, perm, blastfurnace_proto::now_ms())
    }

    /// [`Store::can`] at a given time (for timeouts).
    pub fn can_at(&self, account: &str, space: &str, perm: &str, now: i64) -> Result<bool> {
        if !has(&self.conn, space, account, perm)? {
            return Ok(false);
        }
        if perms::TIMEOUT_BLOCKS.contains(&perm)
            && role_of(&self.conn, space, account)? != Some(Role::Owner)
            && timed_out(&self.conn, space, account, now)?.is_some()
        {
            return Ok(false);
        }
        Ok(true)
    }

    /// Everything `account` may do in `space` now, and its place in the
    /// hierarchy; `None` when it isn't a member.
    pub fn permissions(&self, account: &str, space: &str) -> Result<Option<serde_json::Value>> {
        let Some(set) = perms_of(&self.conn, space, account)? else {
            return Ok(None);
        };
        let now = blastfurnace_proto::now_ms();
        let until = if role_of(&self.conn, space, account)? == Some(Role::Owner) {
            None
        } else {
            timed_out(&self.conn, space, account, now)?
        };
        let list: Vec<&String> = set
            .iter()
            .filter(|p| until.is_none() || !perms::TIMEOUT_BLOCKS.contains(&p.as_str()))
            .collect();
        let roles: Vec<String> = self
            .conn
            .prepare(
                "SELECT role FROM role_members WHERE space = ?1 AND account = ?2 ORDER BY role",
            )?
            .query_map(params![space, account], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Some(serde_json::json!({
            "account": account,
            "space": space,
            "role": role_of(&self.conn, space, account)?,
            "roles": roles,
            "highest": highest(&self.conn, space, account)?,
            "permissions": list,
            "timed_out_until": until,
            "slow_mode": slow_mode(&self.conn, space)?,
        })))
    }

    /// The space's custom roles (highest first) and built-in overrides.
    pub fn roles(&self, space: &str) -> Result<Vec<RoleInfo>> {
        let mut st = self.conn.prepare(
            "SELECT id, name, color, position, mentionable, allow, deny FROM roles WHERE space = ?1
             ORDER BY position IS NULL, position DESC, id",
        )?;
        let rows: Vec<RoleInfo> = st
            .query_map([space], |r| {
                let id: String = r.get(0)?;
                Ok(RoleInfo {
                    builtin: perms::builtin(&id).is_some(),
                    id,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    position: r.get(3)?,
                    mentionable: r.get(4)?,
                    allow: json_list(&r.get::<_, String>(5)?),
                    deny: json_list(&r.get::<_, String>(6)?),
                    members: vec![],
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for mut ri in rows {
            ri.members = self
                .conn
                .prepare("SELECT account FROM role_members WHERE space = ?1 AND role = ?2 ORDER BY account")?
                .query_map(params![space, ri.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            out.push(ri);
        }
        Ok(out)
    }

    /// The space's moderation log, newest first.
    pub fn mod_log(&self, space: &str, limit: i64) -> Result<Vec<ModEntry>> {
        let mut st = self.conn.prepare(
            "SELECT seq, actor, action, account, reason, until, seconds, delete_hours, at FROM mod_log
             WHERE space = ?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let v = st
            .query_map(params![space, limit], |r| {
                Ok(ModEntry {
                    seq: r.get(0)?,
                    actor: r.get(1)?,
                    action: r.get(2)?,
                    account: r.get(3)?,
                    reason: r.get(4)?,
                    until: r.get(5)?,
                    seconds: r.get(6)?,
                    delete_hours: r.get(7)?,
                    at: r.get(8)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// When `account`'s timeout in `space` ends, if it is timed out now.
    pub fn timed_out_until(&self, space: &str, account: &str) -> Result<Option<i64>> {
        timed_out(&self.conn, space, account, blastfurnace_proto::now_ms())
    }

    /// Whether `account` is banned from `space`.
    pub fn is_banned(&self, space: &str, account: &str) -> Result<bool> {
        banned(&self.conn, space, account)
    }

    /// The space's slow mode in seconds (0: off).
    pub fn slow_mode(&self, space: &str) -> Result<i64> {
        slow_mode(&self.conn, space)
    }

    /// Who is banned from the space, and who is timed out now (with when it ends).
    pub fn mod_state(&self, space: &str) -> Result<serde_json::Value> {
        let bans: Vec<serde_json::Value> = self
            .conn
            .prepare("SELECT account, by, reason, seq FROM mod_bans WHERE space = ?1 ORDER BY seq")?
            .query_map([space], |r| {
                Ok(serde_json::json!({"account": r.get::<_, String>(0)?, "by": r.get::<_, String>(1)?,
                    "reason": r.get::<_, Option<String>>(2)?, "seq": r.get::<_, i64>(3)?}))
            })?
            .collect::<Result<_, _>>()?;
        let timeouts: Vec<serde_json::Value> = self
            .conn
            .prepare("SELECT account, until, by FROM mod_timeouts WHERE space = ?1 AND until > ?2 ORDER BY until")?
            .query_map(params![space, blastfurnace_proto::now_ms()], |r| {
                Ok(serde_json::json!({"account": r.get::<_, String>(0)?, "until": r.get::<_, i64>(1)?, "by": r.get::<_, String>(2)?}))
            })?
            .collect::<Result<_, _>>()?;
        Ok(
            serde_json::json!({ "bans": bans, "timeouts": timeouts, "slow_mode": slow_mode(&self.conn, space)? }),
        )
    }

    /// The space's custom emoji and stickers, by name.
    pub fn emoji(&self, space: &str) -> Result<Vec<EmojiInfo>> {
        let mut st = self
            .conn
            .prepare("SELECT name, file, sticker, by FROM emoji WHERE space = ?1 ORDER BY name")?;
        let v = st
            .query_map([space], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                ))
            })?
            .filter_map(|x| x.ok())
            .filter_map(|(name, f, sticker, by)| {
                Some(EmojiInfo {
                    name,
                    file: serde_json::from_str(&f).ok()?,
                    sticker,
                    by,
                })
            })
            .collect();
        Ok(v)
    }

    /// Whether a live custom emoji of a space `account` belongs to uses the file.
    pub fn emoji_file_readable(&self, account: &str, file: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM emoji e JOIN members m ON m.space = e.space
                 WHERE json_extract(e.file, '$.id') = ?1 AND m.account = ?2)",
            params![file, account],
            |r| r.get(0),
        )?)
    }

    /// Whether any live custom emoji uses the file.
    pub fn emoji_holds_file(&self, file: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM emoji WHERE json_extract(file, '$.id') = ?1)",
            [file],
            |r| r.get(0),
        )?)
    }

    /// A poll with its tally from the log (empty for an anonymous one).
    pub fn poll(&self, viewer: &str, poll: &str) -> Result<Option<PollInfo>> {
        let row = self
            .conn
            .query_row(
                "SELECT space, post, author, question, options, multi, anonymous, closes_at, results, closed
                 FROM polls WHERE id = ?1",
                [poll],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, bool>(5)?,
                        r.get::<_, bool>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, bool>(9)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            space,
            post,
            author,
            question,
            options,
            multi,
            anonymous,
            closes_at,
            results,
            closed,
        )) = row
        else {
            return Ok(None);
        };
        if role_of(&self.conn, &space, viewer)?.is_none() {
            return Ok(None);
        }
        let options: Vec<String> = json_list(&options);
        let mut tally = vec![0i64; options.len()];
        let mut voters = 0;
        let mut mine = vec![];
        let mut st = self
            .conn
            .prepare("SELECT account, choices FROM poll_votes WHERE poll = ?1")?;
        for row in st.query_map([poll], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (who, ch) = row?;
            let ch: Vec<u8> = serde_json::from_str(&ch).unwrap_or_default();
            if ch.is_empty() {
                continue;
            }
            voters += 1;
            for c in &ch {
                if let Some(t) = tally.get_mut(*c as usize) {
                    *t += 1;
                }
            }
            if who == viewer {
                mine = ch;
            }
        }
        Ok(Some(PollInfo {
            id: poll.to_string(),
            space,
            post,
            author,
            question,
            options,
            multi,
            anonymous,
            closes_at,
            results: serde_json::from_value(serde_json::Value::String(results)).unwrap_or_default(),
            closed,
            tally,
            voters,
            mine,
        }))
    }

    /// The polls on a post.
    pub fn polls_on(&self, viewer: &str, post: &str) -> Result<Vec<PollInfo>> {
        let ids: Vec<String> = self
            .conn
            .prepare("SELECT id FROM polls WHERE post = ?1 ORDER BY seq")?
            .query_map([post], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for id in ids {
            if let Some(p) = self.poll(viewer, &id)? {
                out.push(p);
            }
        }
        Ok(out)
    }
}

pub(crate) fn mod_action_name(a: ModAction) -> String {
    serde_json::to_value(a)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}
