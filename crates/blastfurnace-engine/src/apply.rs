// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Applying events: the rules of the protocol.
//!
//! The host checks every rule and assigns the sequence number. Replicas check
//! signatures and apply the host's events in order; the rules that only the
//! host can judge (membership of spaces the replica can't see) are the host's
//! job, which is what the design calls "the host orders and checks".

use crate::commissions;
use crate::roles::{self, banned, outranks, perms_of, timed_out};
use crate::{LogEntry, Store};
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_proto::perms::{self, ModAction};
use blastfurnace_proto::{
    derived_id,
    e2ee::{Sealed, SEALED_URL, UNREADABLE},
    text, BranchMode, CommentKind, Event, Op, PostState, PostType, ReviewVerdict, Role,
    RunArtifact, RunState, Signed, SpaceKind, TaskDep,
};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// This store is the host of the space: check everything, assign seq.
    Host,
    /// A copy of the host's log: verify signatures, apply in host order.
    Replica,
}

/// What applying an event changed, for notifications and push.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Applied {
    pub seq: i64,
    pub id: String,
    pub space: String,
    pub post: Option<String>,
    /// Handles mentioned by this event.
    pub mentions: Vec<String>,
    /// Accounts this event is a direct reply to.
    pub reply_to: Option<String>,
}

/// Clock skew we accept from an author's device (the host's own time wins for ordering).
const MAX_FUTURE_MS: i64 = 5 * 60 * 1000;

const SEG: usize = 6;

/// What a redacted entry's title and body become (spec §4.6).
pub const REDACTED: &str = "[deleted]";

fn seg(n: i64) -> String {
    format!("{n:0SEG$}")
}

fn role_of(c: &Connection, space: &str, account: &str) -> Result<Option<Role>> {
    roles::role_of(c, space, account)
}

/// Whether the text mentions @everyone or @here.
fn mentions_everyone(text: &str) -> bool {
    text::mentions(text)
        .iter()
        .any(|h| h == "everyone" || h == "here")
}

/// The most different people one post or comment may mention.
pub const MAX_MENTIONS: usize = 100;
/// How deep replies go.
const MAX_DEPTH: i64 = 100;
/// The most a branch copies: replies, and bytes of their words.
const MAX_BRANCH_REPLIES: usize = 500;
const MAX_BRANCH_BYTES: usize = 2 * 1024 * 1024;

/// Whether a post or a comment has this id. The two share one set of ids
/// (spec §2.4): `delete`, reactions and files name either.
fn id_taken(c: &Connection, id: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM posts WHERE id = ?1) OR EXISTS(SELECT 1 FROM comments WHERE id = ?1)",
        [id],
        |r| r.get(0),
    )?)
}

/// The role someone else last gave the account in this space, from the log:
/// what they had before they left.
fn last_role_given(c: &Connection, space: &str, account: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT json_extract(json, '$.event.op.role') FROM events
         WHERE kind IN ('member_set', 'member_remove') AND kind = 'member_set'
           AND json_extract(json, '$.event.op.account') = ?1
           AND space = ?2 AND author != ?1
         ORDER BY seq DESC LIMIT 1",
        [account, space],
        |r| r.get(0),
    )
    .optional()?)
}

fn enum_str<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

struct PostRow {
    space: String,
    author: String,
    deleted: bool,
    no_bump: bool,
}

fn post_row(c: &Connection, id: &str) -> Result<Option<PostRow>> {
    Ok(c.query_row(
        "SELECT space, author, deleted, no_bump FROM posts WHERE id = ?1",
        [id],
        |r| {
            Ok(PostRow {
                space: r.get(0)?,
                author: r.get(1)?,
                deleted: r.get(2)?,
                no_bump: r.get(3)?,
            })
        },
    )
    .optional()?)
}

struct CommentRow {
    post: String,
    path: String,
    depth: i64,
    author: String,
    deleted: i64,
    body: String,
}

fn comment_row(c: &Connection, id: &str) -> Result<Option<CommentRow>> {
    Ok(c.query_row(
        "SELECT post, path, depth, author, deleted, body FROM comments WHERE id = ?1",
        [id],
        |r| {
            Ok(CommentRow {
                post: r.get(0)?,
                path: r.get(1)?,
                depth: r.get(2)?,
                author: r.get(3)?,
                deleted: r.get(4)?,
                body: r.get(5)?,
            })
        },
    )
    .optional()?)
}

/// Takes a post's or comment's words out of the search index. By row id:
/// `target` isn't indexed there, so looking for it reads the whole index.
pub(crate) fn fts_drop(c: &Connection, target: &str) -> Result<()> {
    c.execute(
        "DELETE FROM fts WHERE rowid = (SELECT row FROM fts_rows WHERE target = ?1)",
        [target],
    )?;
    c.execute("DELETE FROM fts_rows WHERE target = ?1", [target])?;
    Ok(())
}

pub(crate) fn fts_set(
    c: &Connection,
    target: &str,
    post: &str,
    space: &str,
    title: &str,
    body: &str,
) -> Result<()> {
    fts_drop(c, target)?;
    if !(title.is_empty() && body.is_empty()) {
        c.execute(
            "INSERT INTO fts(target, post, space, title, body) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![target, post, space, title, body],
        )?;
        c.execute(
            "INSERT INTO fts_rows(target, space, row) VALUES (?1, ?2, ?3)",
            params![target, space, c.last_insert_rowid()],
        )?;
    }
    Ok(())
}

pub(crate) fn set_mentions(
    c: &Connection,
    source: &str,
    post: &str,
    author: &str,
    seq: i64,
    body: &str,
) -> Result<Vec<String>> {
    c.execute("DELETE FROM mentions WHERE source = ?1", [source])?;
    let found = text::mentions(body);
    for h in &found {
        c.execute(
            "INSERT OR IGNORE INTO mentions(source, post, handle, author, seq) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![source, post, h, author, seq],
        )?;
    }
    Ok(found)
}

fn participate(c: &Connection, post: &str, account: &str) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO participants(post, account) VALUES (?1, ?2)",
        params![post, account],
    )?;
    Ok(())
}

/// Whether `me` wrote the message a run of automatic routing was started
/// on: @furnace asked for it (`by`), and the request comment is `me`'s.
pub(crate) fn routed_for(c: &Connection, run: &str, by: &str, me: &str) -> Result<bool> {
    let furnace: bool = c
        .query_row(
            "SELECT handle = 'furnace' AND agent = 1 FROM accounts WHERE id = ?1",
            [by],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    if !furnace || me == by {
        return Ok(false);
    }
    // The message is the request comment, or the post itself when routing
    // answered a new post.
    Ok(c.query_row(
        "SELECT coalesce((SELECT author FROM comments WHERE id = r.request_comment),
                         (SELECT author FROM posts WHERE id = r.post)) = ?2
         FROM runs r WHERE r.id = ?1",
        params![run, me],
        |r| r.get::<_, bool>(0),
    )
    .optional()?
    .unwrap_or(false))
}

/// The account that offered `node` (a device) in the space.
fn node_owner(c: &Connection, space: &str, node: Option<&str>) -> Result<Option<String>> {
    let Some(n) = node else { return Ok(None) };
    Ok(c.query_row(
        "SELECT account FROM nodes WHERE space = ?1 AND device = ?2",
        params![space, n],
        |r| r.get(0),
    )
    .optional()?)
}

struct RunRec {
    space: String,
    post: String,
    agent: String,
    requested_by: String,
    state: String,
    result_comment: Option<String>,
    node: Option<String>,
    artifacts: String,
}

fn run_row(c: &Connection, run: &str) -> Result<Option<RunRec>> {
    Ok(c.query_row(
        "SELECT space, post, agent, requested_by, state, result_comment, node, artifacts FROM runs WHERE id = ?1",
        [run],
        |r| {
            Ok(RunRec {
                space: r.get(0)?,
                post: r.get(1)?,
                agent: r.get(2)?,
                requested_by: r.get(3)?,
                state: r.get(4)?,
                result_comment: r.get(5)?,
                node: r.get(6)?,
                artifacts: r.get(7)?,
            })
        },
    )
    .optional()?)
}

fn bump(
    c: &Connection,
    post: &str,
    seq: i64,
    ts: i64,
    kind: &str,
    author: &str,
    comment: Option<&str>,
) -> Result<()> {
    c.execute(
        "UPDATE posts SET activity_seq = ?2, activity_at = max(activity_at, ?3), bump_kind = ?4,
                bump_author = ?5, bump_comment = ?6
         WHERE id = ?1 AND no_bump = 0",
        params![post, seq, ts, kind, author, comment],
    )?;
    Ok(())
}

impl Store {
    /// Apply an event as the host: verify it, check every rule, give it the
    /// next sequence number. A duplicate (same id) returns an error starting
    /// "duplicate:" followed by its seq, so a client resending after a lost
    /// reply can treat it as success.
    pub fn host_apply(&mut self, s: &Signed) -> Result<Applied> {
        if let Some(seq) = self
            .conn
            .query_row("SELECT seq FROM events WHERE id = ?1", [&s.id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
        {
            bail!("duplicate:{seq}");
        }
        self.verify(s)?;
        // Rules for new events only; replicas don't repeat them, so events
        // signed before a rule keep applying.
        s.event.op.check_new()?;
        ensure!(
            s.event.ts <= blastfurnace_proto::now_ms() + MAX_FUTURE_MS,
            "event is dated in the future"
        );
        self.check_tools_down(s)?;
        let seq = self.last_seq()? + 1;
        self.apply_at(seq, s, Mode::Host, None, None)
    }

    /// Order a pause of a run, or a resume, signed by the server's own
    /// account (feature `tools_down`), or its removal of someone whose
    /// account an admin limited (feature `access.areas`): in a space it
    /// isn't a member of too, so without the host's membership checks,
    /// which replicas don't repeat.
    pub fn host_apply_own(&mut self, s: &Signed) -> Result<Applied> {
        self.verify(s)?;
        ensure!(
            self.meta_get(crate::INTEGRATION_KEY)?.as_deref() == Some(&s.event.author)
                && matches!(
                    &s.event.op,
                    Op::RunSet {
                        state: RunState::Paused | RunState::Queued,
                        ..
                    } | Op::MemberRemove { .. }
                ),
            "forbidden: only the server pausing or resuming a run, or taking a limited account out"
        );
        self.check_tools_down(s)?;
        let seq = self.last_seq()? + 1;
        self.apply_at(seq, s, Mode::Replica, None, None)
    }

    /// Apply a log entry received from the host, at the host's sequence
    /// number. Already-applied events are skipped.
    ///
    /// A redacted entry (its words erased after a later delete) no longer
    /// verifies, so it must carry the signed `delete` that redacted it, which
    /// is checked instead ([`Store::check_redacted`]); the delete itself
    /// arrives later in the log and is checked again then.
    pub fn replica_apply(&mut self, e: &LogEntry) -> Result<Option<Applied>> {
        self.replica_apply_opened(e, None)
    }

    /// [`Store::replica_apply`] for a device of an end-to-end encrypted
    /// space: `opened` is the sealed event's op as decrypted (or, when it
    /// can't be, with its words set to [`blastfurnace_proto::e2ee::UNREADABLE`]).
    /// Its words are applied; the log keeps the event as sealed. With its
    /// words taken out it must equal the event's op.
    pub fn replica_apply_opened(
        &mut self,
        e: &LogEntry,
        opened: Option<&Op>,
    ) -> Result<Option<Applied>> {
        let s = &e.event;
        if self.has_event(&s.id)? {
            return Ok(None);
        }
        let by = if e.redacted {
            Some(self.check_redacted(e)?)
        } else {
            self.verify(s)?;
            None
        };
        let applied = self.apply_at(e.seq, s, Mode::Replica, by.as_deref(), opened)?;
        Ok(Some(applied))
    }

    /// Apply an entry from the queue of kept ones ([`crate::kept`]), which
    /// was verified when it came. Its signature is checked again, but its
    /// device may have been revoked since. `own`: it is one of this
    /// replica's own events, so one redacted before replicas kept the
    /// delete behind it is taken without.
    pub fn replica_reapply(
        &mut self,
        e: &LogEntry,
        opened: Option<&Op>,
        own: bool,
    ) -> Result<Option<Applied>> {
        let s = &e.event;
        if self.has_event(&s.id)? {
            return Ok(None);
        }
        let by = match &e.redaction {
            None if e.redacted && own => {
                let a = self.apply_at(e.seq, s, Mode::Replica, None, opened)?;
                self.conn
                    .execute("UPDATE events SET redacted = 1 WHERE id = ?1", [&s.id])?;
                return Ok(Some(a));
            }
            _ if e.redacted => Some(self.check_redacted_by(e, true)?),
            _ => {
                self.verify_by(s, true)?;
                None
            }
        };
        let applied = self.apply_at(e.seq, s, Mode::Replica, by.as_deref(), opened)?;
        Ok(Some(applied))
    }

    /// Apply a log entry received from another server's host, as the next
    /// entry of this store's own log (spec §14.6): a federation partner
    /// keeps the host's order but numbers entries in its own log, which
    /// holds its own spaces too. Checks are those of [`Store::replica_apply`].
    pub fn replica_apply_next(&mut self, e: &LogEntry) -> Result<Option<Applied>> {
        let s = &e.event;
        if self.has_event(&s.id)? {
            return Ok(None);
        }
        let by = if e.redacted {
            Some(self.check_redacted(e)?)
        } else {
            self.verify(s)?;
            None
        };
        let seq = self.last_seq()? + 1;
        let applied = self.apply_at(seq, s, Mode::Replica, by.as_deref(), None)?;
        Ok(Some(applied))
    }

    /// Checks a redacted entry (spec §4.6) and returns the id of the delete
    /// that backs it. A redacted entry is accepted only when:
    ///
    /// - it carries `redaction`, a `delete` that verifies like any event,
    ///   in the same space;
    /// - the delete names the entry's post or comment, or the post a
    ///   redacted comment is on, or its doc or version of one;
    /// - it is a `post_create`, `post_edit`, `comment_create`,
    ///   `comment_edit`, `attach`, `doc_set` or `doc_version` (the only
    ///   kinds a delete redacts) whose words (an attached file's name) are
    ///   exactly `[deleted]` and that has no card (a doc: no note, folder
    ///   or address), so the host can't put words in it;
    /// - its id, author and device are well formed, and the device is the
    ///   author's and isn't revoked.
    ///
    /// Whether the delete's author was allowed to delete it is checked when
    /// the delete is applied, in log order (see `Op::Delete`).
    pub fn check_redacted(&self, e: &LogEntry) -> Result<String> {
        self.check_redacted_by(e, false)
    }

    /// [`Store::check_redacted`]; `revoked`: devices revoked since will do.
    fn check_redacted_by(&self, e: &LogEntry, revoked: bool) -> Result<String> {
        let s = &e.event;
        let d = e.redaction.as_ref().ok_or_else(|| {
            anyhow!(
                "unverified: redacted entry {} carries no signed delete",
                s.id
            )
        })?;
        self.verify_by(d, revoked)?;
        let Op::Delete { target } = &d.event.op else {
            bail!("unverified: the redaction of {} isn't a delete", s.id);
        };
        ensure!(
            d.event.space == s.event.space && d.id != s.id,
            "unverified: the delete backing {} is of another space",
            s.id
        );
        ensure!(
            s.event.e2ee.is_none(),
            "unverified: redacted entry {} still has sealed words",
            s.id
        );
        let deleted = |t: &Option<String>| t.as_deref().is_none_or(|t| t == REDACTED);
        let names: Vec<String> = match &s.event.op {
            Op::PostCreate {
                post,
                title,
                body,
                card,
                ..
            } => {
                ensure!(
                    title == REDACTED && body == REDACTED && card.is_none(),
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                vec![post.clone()]
            }
            Op::PostEdit {
                post,
                title,
                body,
                card,
            } => {
                ensure!(
                    deleted(title) && deleted(body) && card.is_none(),
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                vec![post.clone()]
            }
            Op::CommentCreate {
                comment,
                post,
                body,
                card,
                ..
            } => {
                ensure!(
                    body == REDACTED && card.is_none(),
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                vec![comment.clone(), post.clone()]
            }
            Op::Attach { target, .. } | Op::BoostAdd { target, .. } => {
                let words = match &s.event.op {
                    Op::Attach { file, .. } => &file.name,
                    Op::BoostAdd { text, .. } => text,
                    _ => unreachable!(),
                };
                ensure!(
                    words == REDACTED,
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                let post: Option<String> = self
                    .conn
                    .query_row("SELECT post FROM comments WHERE id = ?1", [target], |r| {
                        r.get(0)
                    })
                    .optional()?;
                std::iter::once(target.clone()).chain(post).collect()
            }
            Op::DocSet {
                doc,
                name,
                url,
                note,
                folder,
                from,
                ..
            } => {
                ensure!(
                    name == REDACTED
                        && from.is_none()
                        && note.is_empty()
                        && folder.is_empty()
                        && url.as_deref().is_none_or(|u| u == SEALED_URL),
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                vec![doc.clone()]
            }
            Op::DocVersion {
                doc,
                version,
                file,
                note,
                from,
                ..
            } => {
                ensure!(
                    file.name == REDACTED && note.is_empty() && from.is_none(),
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                vec![version.clone(), doc.clone()]
            }
            Op::CommentEdit { comment, body } => {
                ensure!(
                    body == REDACTED,
                    "unverified: redacted entry {} still has words",
                    s.id
                );
                let post: Option<String> = self
                    .conn
                    .query_row("SELECT post FROM comments WHERE id = ?1", [comment], |r| {
                        r.get(0)
                    })
                    .optional()?;
                std::iter::once(comment.clone()).chain(post).collect()
            }
            _ => bail!(
                "unverified: a {} entry can't be redacted",
                s.event.op.name()
            ),
        };
        ensure!(
            names.contains(target),
            "unverified: the delete backing {} names something else",
            s.id
        );
        ensure!(
            s.event.v == blastfurnace_proto::PROTOCOL_VERSION
                && s.id.starts_with("e_")
                && blastfurnace_proto::check_id(&s.event.space).is_ok()
                && blastfurnace_proto::check_id(&s.event.author).is_ok(),
            "unverified: redacted entry {} is malformed",
            s.id
        );
        let Some(dev) = self.device(&s.event.device)? else {
            bail!("unknown device {}", s.event.device);
        };
        ensure!(
            dev.account == s.event.author,
            "device does not belong to the author"
        );
        ensure!(revoked || !dev.revoked, "device has been revoked");
        Ok(d.id.clone())
    }

    /// Redacted entries whose delete hasn't been applied here. Once a
    /// replica has caught up with the host this should be none: the delete
    /// always comes later in the log than what it redacted.
    pub fn unconfirmed_redactions(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT id FROM events e WHERE redacted_by IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM events d WHERE d.id = e.redacted_by)
             ORDER BY seq",
        )?;
        let ids = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(ids)
    }

    fn apply_at(
        &mut self,
        seq: i64,
        s: &Signed,
        mode: Mode,
        redacted_by: Option<&str>,
        opened: Option<&Op>,
    ) -> Result<Applied> {
        let tx = self.conn.transaction()?;
        let sealed = s.event.e2ee.as_ref();
        let inner;
        let effective = match opened {
            Some(op) => {
                ensure!(sealed.is_some(), "only a sealed event can be opened");
                ensure!(
                    op.seal_view() == s.event.op,
                    "e2ee: the decrypted words don't belong to this event"
                );
                inner = Signed {
                    id: s.id.clone(),
                    sig: s.sig.clone(),
                    event: Event {
                        op: op.clone(),
                        e2ee: None,
                        ..s.event.clone()
                    },
                };
                &inner
            }
            None => s,
        };
        let applied = apply(&tx, seq, effective, mode, sealed)?;
        tx.execute(
            "INSERT INTO events(seq, id, space, author, kind, json, received, redacted, redacted_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                seq,
                s.id,
                s.event.space,
                s.event.author,
                s.event.op.name(),
                serde_json::to_string(s)?,
                blastfurnace_proto::now_ms(),
                redacted_by.is_some(),
                redacted_by
            ],
        )?;
        // What people signed off is a post as it stood: see signoffs.rs.
        if let (Op::PostEdit { .. } | Op::Attach { .. } | Op::Delete { .. }, Some(post)) =
            (&s.event.op, &applied.post)
        {
            crate::signoffs::after(&tx, seq, post, &s.event.author, s.event.ts)?;
        }
        // Keys of an encrypted space don't last: what was opened is kept, to
        // make the space again from its log (kept.rs).
        if let Some(op) = opened {
            if mode == Mode::Replica && *op != s.event.op.fill_texts(UNREADABLE) {
                tx.execute(
                    "INSERT OR REPLACE INTO opened(id, space, op) VALUES (?1, ?2, ?3)",
                    params![s.id, s.event.space, serde_json::to_string(op)?],
                )?;
            }
        }
        tx.commit()?;
        Ok(applied)
    }
}

/// A comment row read for a branch copy: id, parent, path, depth, author,
/// body, kind, anchor, created_at, edited_at, next_child.
type CopiedComment = (
    String,
    Option<String>,
    String,
    i64,
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<i64>,
    i64,
);

fn in_roster(c: &Connection, space: &str, device: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM mls_roster WHERE space = ?1 AND device = ?2)",
        params![space, device],
        |r| r.get(0),
    )?)
}

/// Devices still in an encrypted space's group that shouldn't be: their
/// account left the space, or the device was revoked.
pub(crate) fn roster_leftovers(c: &Connection, space: &str) -> Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT r.device FROM mls_roster r LEFT JOIN devices d ON d.id = r.device
         WHERE r.space = ?1 AND (coalesce(d.revoked, 0) = 1 OR NOT EXISTS
             (SELECT 1 FROM members m WHERE m.space = r.space AND m.account = r.account))
         ORDER BY r.device",
    )?;
    let rows = st
        .query_map([space], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Devices in a high-security space's group that a host must see removed
/// (`e2ee.high_security`): their account's device log doesn't approve them
/// (as the host's `device_trust` mirrors it), or no admin vouched for that
/// log's current generation (the space's creator needs nobody's). Only a
/// host fills `device_trust`, so only a host asks.
pub(crate) fn high_security_leftovers(c: &Connection, space: &str) -> Result<Vec<String>> {
    let hs: bool = c
        .query_row(
            "SELECT high_security FROM spaces WHERE id = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    if !hs {
        return Ok(vec![]);
    }
    let mut st = c.prepare(
        "SELECT r.device FROM mls_roster r
         WHERE r.space = ?1 AND NOT EXISTS (
             SELECT 1 FROM device_trust t WHERE t.device = r.device AND t.account = r.account AND (
                 r.account = (SELECT created_by FROM spaces WHERE id = r.space)
                 OR EXISTS (SELECT 1 FROM member_keys k WHERE k.space = r.space
                            AND k.account = r.account AND k.gen = t.gen)))
         ORDER BY r.device",
    )?;
    let rows = st
        .query_map([space], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Every device a host wants out of a space's group.
fn host_leftovers(c: &Connection, space: &str) -> Result<Vec<String>> {
    let mut v = roster_leftovers(c, space)?;
    for d in high_security_leftovers(c, space)? {
        if !v.contains(&d) {
            v.push(d);
        }
    }
    Ok(v)
}

/// `sealed` is the event's sealed words, when it has them; `s` is then the
/// event as opened (or still sealed, on a server).
fn apply(
    c: &Connection,
    seq: i64,
    s: &Signed,
    mode: Mode,
    sealed: Option<&Sealed>,
) -> Result<Applied> {
    let ev = &s.event;
    let host = mode == Mode::Host;
    let me = ev.author.as_str();
    let space = ev.space.as_str();
    let ts = ev.ts;
    let mut out = Applied {
        seq,
        id: s.id.clone(),
        space: space.to_string(),
        ..Default::default()
    };
    if ev.e2ee.is_some() {
        ev.op.validate_sealed()?;
    } else {
        ev.op.validate()?;
    }

    let space_exists: bool =
        c.query_row("SELECT count(*) FROM spaces WHERE id = ?1", [space], |r| {
            r.get::<_, i64>(0)
        })? > 0;
    if !matches!(ev.op, Op::SpaceCreate { .. }) {
        ensure!(space_exists, "no such space");
    }
    let my_role = role_of(c, space, me)?;
    // Rule check that only the host enforces (see the module comment).
    let need = |ok: bool, msg: &str| -> Result<()> {
        if host && !ok {
            Err(anyhow!("forbidden: {msg}"))
        } else {
            Ok(())
        }
    };
    let member = my_role.is_some();
    let can_write = matches!(my_role, Some(r) if r >= Role::Agent);
    let can_manage = matches!(my_role, Some(r) if r.can_manage());
    let can_check = matches!(my_role, Some(r) if r.can_check());
    // Permissions (spec §6.12): what the author may do by the space's
    // signed roles. The host checks them on every op; replicas check them
    // on the role ops, and on the older ops too once the space has roles.
    let my_perms = if space_exists {
        perms_of(c, space, me)?.unwrap_or_default()
    } else {
        Default::default()
    };
    let may = |p: &str| my_perms.contains(p);
    let enabled = space_exists && roles::role_enabled(c, space)?;
    let chk = |ok: bool, msg: &str| -> Result<()> {
        if (host || enabled) && !ok {
            Err(anyhow!("forbidden: {msg}"))
        } else {
            Ok(())
        }
    };
    // A rule every replica checks.
    let all = |ok: bool, msg: &str| -> Result<()> {
        if ok {
            Ok(())
        } else {
            Err(anyhow!("forbidden: {msg}"))
        }
    };
    let my_highest = if space_exists {
        roles::highest(c, space, me)?.unwrap_or(0)
    } else {
        0
    };
    // Timeouts and slow mode go by the host's clock, so only the host
    // checks them.
    let muted = |perm: &str| -> Result<()> {
        if host && perms::TIMEOUT_BLOCKS.contains(&perm) && my_role != Some(Role::Owner) {
            if let Some(until) = timed_out(c, space, me, blastfurnace_proto::now_ms())? {
                bail!("forbidden: you're timed out in this space until {until}");
            }
        }
        Ok(())
    };
    let slowed = || -> Result<()> {
        if !host
            || may("manage.posts")
            || may("moderate.timeout")
            || may("members.moderate")
            || my_role == Some(Role::Agent)
        {
            return Ok(());
        }
        let secs = roles::slow_mode(c, space)?;
        if secs <= 0 {
            return Ok(());
        }
        // Only writes since slow mode was turned on count, as on Discord.
        let last: Option<i64> = c.query_row(
            "SELECT max(received) FROM events WHERE space = ?1 AND author = ?2
             AND kind IN ('post_create', 'comment_create', 'branch')
             AND seq > coalesce((SELECT max(seq) FROM mod_log WHERE space = ?1 AND action = 'slow_mode'), 0)",
            params![space, me],
            |r| r.get(0),
        )?;
        if let Some(last) = last {
            let wait = last + secs * 1000 - blastfurnace_proto::now_ms();
            if wait > 0 {
                bail!(
                    "forbidden: slow mode: wait {}s before posting again",
                    (wait + 999) / 1000
                );
            }
        }
        Ok(())
    };
    // Mentions are looked up and stored one by one, on every replica.
    let few_mentions = |text: &str| -> Result<()> {
        ensure!(
            !host || text::mentions(text).len() <= MAX_MENTIONS,
            "invalid: one post or comment can mention at most {MAX_MENTIONS} people"
        );
        Ok(())
    };
    let (e2ee, epoch): (bool, i64) = if space_exists {
        c.query_row(
            "SELECT e2ee, mls_epoch FROM spaces WHERE id = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    } else {
        (false, 0)
    };
    // The server's own account brings things too, whatever its role: it owns
    // the spaces an import makes.
    let brings = my_role == Some(Role::Agent) || crate::commissions::is_integration(c, me)?;
    let author_of_progress = || crate::progress::Author {
        me,
        host,
        strict: host || enabled,
        write: can_write,
        agent: brings,
        posts: may("manage.posts"),
        space: may("manage.space"),
        e2ee,
    };
    // End-to-end encrypted spaces (spec §17): words travel sealed, in the
    // group's current epoch, from a device in the group.
    if ev.op.sealable() {
        match sealed {
            Some(sd) => {
                ensure!(e2ee, "e2ee: this space isn't end-to-end encrypted");
                ensure!(
                    sd.epoch as i64 == epoch,
                    "e2ee_stale: sealed in epoch {}, but the space's group is at epoch {epoch}",
                    sd.epoch
                );
                ensure!(
                    in_roster(c, space, &ev.device)?,
                    "e2ee: this device isn't in the space's encrypted group yet"
                );
                if host {
                    let left = host_leftovers(c, space)?;
                    ensure!(
                        left.is_empty(),
                        "e2ee_stale: {} device(s) must be removed from the encrypted group first",
                        left.len()
                    );
                }
            }
            None => ensure!(
                !e2ee,
                "e2ee: this space is end-to-end encrypted; its words must be sealed on a member's device (the server, bridges and connectors can't write here)"
            ),
        }
    }

    match &ev.op {
        Op::SpaceCreate {
            name,
            topic,
            space_kind,
            project,
            e2ee: encrypted,
        } => {
            ensure!(!space_exists, "space already exists");
            c.execute(
                "INSERT INTO spaces(id, name, topic, kind, project, created_by, created_at, seq, e2ee)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    space,
                    name,
                    topic,
                    enum_str(space_kind),
                    project,
                    me,
                    ts,
                    seq,
                    encrypted
                ],
            )?;
            if *encrypted {
                // The creating device makes the group, at epoch 0.
                c.execute(
                    "INSERT INTO mls_roster(space, device, account, seq) VALUES (?1, ?2, ?3, ?4)",
                    params![space, ev.device, me, seq],
                )?;
            }
            c.execute(
                "INSERT INTO members(space, account, role, seq) VALUES (?1, ?2, 'owner', ?3)",
                params![space, me, seq],
            )?;
        }
        Op::SpaceUpdate {
            name,
            topic,
            archived,
            task_prefix,
        } => {
            chk(
                may("manage.space"),
                "only space admins can change the space",
            )?;
            if let Some(n) = name {
                c.execute(
                    "UPDATE spaces SET name = ?2 WHERE id = ?1",
                    params![space, n],
                )?;
            }
            if let Some(t) = topic {
                c.execute(
                    "UPDATE spaces SET topic = ?2 WHERE id = ?1",
                    params![space, t],
                )?;
            }
            if let Some(a) = archived {
                c.execute(
                    "UPDATE spaces SET archived = ?2 WHERE id = ?1",
                    params![space, a],
                )?;
            }
            if let Some(p) = task_prefix {
                c.execute(
                    "UPDATE spaces SET task_prefix = ?2 WHERE id = ?1",
                    params![space, Some(p.as_str()).filter(|p| !p.is_empty())],
                )?;
            }
        }
        Op::MemberSet { account, role } => {
            let kind: String =
                c.query_row("SELECT kind FROM spaces WHERE id = ?1", [space], |r| {
                    r.get(0)
                })?;
            let current = role_of(c, space, account)?;
            let self_join =
                account == me && current.is_none() && *role == Role::Member && kind == "open";
            all(
                !banned(c, space, account)?,
                "that account is banned from this space",
            )?;
            let manager = may("manage.members");
            chk(manager || self_join, "only space admins can add people")?;
            // Leaving and coming back doesn't make a guest a member.
            if host && self_join && !manager {
                need(
                    last_role_given(c, space, account)?.as_deref() != Some("guest"),
                    "you were a guest here; ask a space admin to add you",
                )?;
            }
            // Someone who manages members through a custom role works
            // below their own highest role.
            if manager && !can_manage && !self_join {
                chk(
                    perms::builtin_position(*role) < my_highest
                        && (current.is_none() || outranks(c, space, me, account)?),
                    "you can only manage people and roles below your highest role",
                )?;
            }
            need(
                !(*role == Role::Owner || current == Some(Role::Owner))
                    || my_role == Some(Role::Owner),
                "only an owner can make or change an owner",
            )?;
            if current == Some(Role::Owner) && *role != Role::Owner {
                let owners: i64 = c.query_row(
                    "SELECT count(*) FROM members WHERE space = ?1 AND role = 'owner'",
                    [space],
                    |r| r.get(0),
                )?;
                need(owners > 1, "a space needs an owner")?;
            }
            c.execute(
                "INSERT INTO members(space, account, role, seq) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(space, account) DO UPDATE SET role = excluded.role",
                params![space, account, enum_str(role), seq],
            )?;
        }
        Op::MemberRemove { account } => {
            let current = role_of(c, space, account)?;
            ensure!(current.is_some(), "not a member");
            let below = outranks(c, space, me, account)?;
            // The server takes out an account an admin limited, also where
            // it isn't a member (`host_apply_own`); replicas follow it.
            let server = !host && crate::commissions::is_integration(c, me)?;
            chk(
                account == me
                    || server
                    || (may("manage.members") && (can_manage || below))
                    || ((may("moderate.kick") || may("moderate.ban")) && below),
                "only space admins and moderators above them can remove people",
            )?;
            if current == Some(Role::Owner) {
                let owners: i64 = c.query_row(
                    "SELECT count(*) FROM members WHERE space = ?1 AND role = 'owner'",
                    [space],
                    |r| r.get(0),
                )?;
                need(owners > 1, "a space needs an owner")?;
                need(
                    my_role == Some(Role::Owner),
                    "only an owner can remove an owner",
                )?;
            }
            c.execute(
                "DELETE FROM members WHERE space = ?1 AND account = ?2",
                params![space, account],
            )?;
            c.execute(
                "DELETE FROM role_members WHERE space = ?1 AND account = ?2",
                params![space, account],
            )?;
        }
        Op::PostCreate {
            post,
            title,
            body,
            post_type,
            no_bump,
            card,
        } => {
            chk(may("post.create"), "you can't post in this space")?;
            muted("post.create")?;
            slowed()?;
            if mentions_everyone(&format!("{title}\n{body}")) {
                chk(may("mention.everyone"), "you can't mention @everyone here")?;
            }
            few_mentions(&format!("{title}\n{body}"))?;
            ensure!(post_row(c, post)?.is_none(), "post already exists");
            need(!id_taken(c, post)?, "that id is already used")?;
            let card_json = card.as_ref().map(serde_json::to_string).transpose()?;
            c.execute(
                "INSERT INTO posts(id, space, author, title, body, post_type, no_bump, created_at, seq,
                                   activity_at, activity_seq, bump_kind, bump_author, card)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8, ?9, 'new', ?3, ?10)",
                params![post, space, me, title, body, enum_str(post_type), no_bump, ts, seq, card_json],
            )?;
            participate(c, post, me)?;
            out.mentions = set_mentions(c, post, post, me, seq, &format!("{title}\n{body}"))?;
            fts_set(c, post, post, space, title, body)?;
            out.post = Some(post.clone());
        }
        Op::PostEdit {
            post,
            title,
            body,
            card,
        } => {
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            need(member, "you're not a member of this space")?;
            chk(
                p.author == me || may("manage.posts"),
                "only the author can edit a post",
            )?;
            muted("post.create")?;
            if let Some(card) = card {
                c.execute(
                    "UPDATE posts SET card = ?2 WHERE id = ?1",
                    params![post, serde_json::to_string(card)?],
                )?;
            }
            // A card-only edit isn't an edit of the text.
            if title.is_some() || body.is_some() {
                let (old_title, old_body): (String, String) =
                    c.query_row("SELECT title, body FROM posts WHERE id = ?1", [post], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
                c.execute(
                    "INSERT OR IGNORE INTO versions(target, seq, title, body, at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![post, seq, old_title, old_body, ts],
                )?;
                let had = mentions_everyone(&format!("{old_title}\n{old_body}"));
                let t = title.clone().unwrap_or(old_title);
                let b = body.clone().unwrap_or(old_body);
                let words = format!("{t}\n{b}");
                few_mentions(&words)?;
                need(
                    had || may("mention.everyone") || !mentions_everyone(&words),
                    "you can't mention @everyone here",
                )?;
                c.execute(
                    "UPDATE posts SET title = ?2, body = ?3, edited_at = ?4 WHERE id = ?1",
                    params![post, t, b, ts],
                )?;
                out.mentions = set_mentions(c, post, post, me, seq, &format!("{t}\n{b}"))?;
                fts_set(c, post, post, space, &t, &b)?;
            }
            out.post = Some(post.clone());
        }
        Op::PostSetState {
            post,
            state,
            answer,
        } => {
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            need(member, "you're not a member of this space")?;
            need(
                p.author == me || can_check,
                "only the author or a reviewer can resolve a post",
            )?;
            if let Some(a) = answer {
                let cr = comment_row(c, a)?.ok_or_else(|| anyhow!("no such comment"))?;
                ensure!(
                    cr.post == *post,
                    "the answer must be a comment on this post"
                );
            }
            c.execute(
                "UPDATE posts SET state = ?2, answer = ?3 WHERE id = ?1",
                params![
                    post,
                    enum_str(state),
                    if *state == PostState::Resolved {
                        answer.clone()
                    } else {
                        None
                    }
                ],
            )?;
            if *state == PostState::Resolved {
                bump(c, post, seq, ts, "answer", me, answer.as_deref())?;
            }
            out.post = Some(post.clone());
        }
        Op::CommentCreate {
            comment,
            post,
            parent,
            body,
            comment_kind,
            anchor,
            card,
        } => {
            need(member, "you're not a member of this space")?;
            chk(may("comment.create"), "you can't comment in this space")?;
            muted("comment.create")?;
            slowed()?;
            if mentions_everyone(body) {
                chk(may("mention.everyone"), "you can't mention @everyone here")?;
            }
            ensure!(
                !matches!(comment_kind, CommentKind::Moved)
                    && (host_or_system_ok(comment_kind, my_role) || !host),
                "forbidden: this kind of comment is for agents and integrations"
            );
            few_mentions(body)?;
            ensure!(comment_row(c, comment)?.is_none(), "comment already exists");
            need(!id_taken(c, comment)?, "that id is already used")?;
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            let (path, depth, parent_author) = match parent {
                None => {
                    let n: i64 = c.query_row(
                        "UPDATE posts SET next_child = next_child + 1 WHERE id = ?1 RETURNING next_child",
                        [post],
                        |r| r.get(0),
                    )?;
                    (seg(n), 0, None)
                }
                Some(pid) => {
                    let pr =
                        comment_row(c, pid)?.ok_or_else(|| anyhow!("no such parent comment"))?;
                    ensure!(pr.post == *post, "parent is on another post");
                    ensure!(pr.deleted != 2, "that branch was moved to another post");
                    need(
                        pr.depth + 1 < MAX_DEPTH,
                        "these replies are nested too deep; reply further up or branch",
                    )?;
                    let n: i64 = c.query_row(
                        "UPDATE comments SET next_child = next_child + 1 WHERE id = ?1 RETURNING next_child",
                        [pid],
                        |r| r.get(0),
                    )?;
                    (
                        format!("{}.{}", pr.path, seg(n)),
                        pr.depth + 1,
                        Some(pr.author),
                    )
                }
            };
            let anchor_json = anchor.as_ref().map(serde_json::to_string).transpose()?;
            let card_json = card.as_ref().map(serde_json::to_string).transpose()?;
            c.execute(
                "INSERT INTO comments(id, post, parent, path, depth, author, body, kind, anchor, created_at, seq, card)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![comment, post, parent, path, depth, me, body, enum_str(comment_kind), anchor_json, ts, seq, card_json],
            )?;
            c.execute(
                "UPDATE posts SET comment_count = comment_count + 1 WHERE id = ?1",
                [post],
            )?;
            // What the team did itself on a client approval is news to nobody.
            let quiet = matches!(comment_kind, CommentKind::System)
                && card.as_ref().is_some_and(|x| x.kind == "client_approval");
            if !p.no_bump && !quiet {
                bump(c, post, seq, ts, "reply", me, Some(comment))?;
            }
            participate(c, post, me)?;
            out.mentions = set_mentions(c, comment, post, me, seq, body)?;
            fts_set(c, comment, post, space, "", body)?;
            out.post = Some(post.clone());
            out.reply_to = parent_author
                .filter(|a| a != me)
                .or_else(|| (p.author != me).then(|| p.author.clone()));
        }
        Op::CommentEdit { comment, body } => {
            let cr = comment_row(c, comment)?.ok_or_else(|| anyhow!("no such comment"))?;
            let p = post_row(c, &cr.post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && cr.deleted == 0, "no such comment");
            need(member, "you're not a member of this space")?;
            need(cr.author == me, "only the author can edit a comment")?;
            muted("comment.create")?;
            few_mentions(body)?;
            need(
                may("mention.everyone") || !mentions_everyone(body) || mentions_everyone(&cr.body),
                "you can't mention @everyone here",
            )?;
            c.execute(
                "INSERT OR IGNORE INTO versions(target, seq, body, at) VALUES (?1, ?2, ?3, ?4)",
                params![comment, seq, cr.body, ts],
            )?;
            c.execute(
                "UPDATE comments SET body = ?2, edited_at = ?3 WHERE id = ?1",
                params![comment, body, ts],
            )?;
            out.mentions = set_mentions(c, comment, &cr.post, me, seq, body)?;
            fts_set(c, comment, &cr.post, space, "", body)?;
            out.post = Some(cr.post);
        }
        Op::Branch {
            new_post,
            from_post,
            from_comment,
            title,
            mode: bmode,
        } => {
            chk(may("post.create"), "you can't post in this space")?;
            muted("post.create")?;
            slowed()?;
            ensure!(post_row(c, new_post)?.is_none(), "post already exists");
            need(!id_taken(c, new_post)?, "that id is already used")?;
            let src = post_row(c, from_post)?;
            let from = comment_row(c, from_comment)?;
            if host {
                let src = src.as_ref().ok_or_else(|| anyhow!("no such post"))?;
                ensure!(!src.deleted, "no such post");
                let src_role = role_of(c, &src.space, me)?;
                need(
                    src_role.is_some(),
                    "you're not a member of the source space",
                )?;
                if *bmode == BranchMode::Move {
                    need(
                        matches!(src_role, Some(r) if r.can_manage()) || src.author == me
                            || from.as_ref().is_some_and(|f| f.author == me),
                        "only the comment's author, the post's author or an admin can move a branch",
                    )?;
                    // Moving to another space takes other people's replies
                    // out of this one, whose members aren't told.
                    if src.space != space {
                        need(
                            perms_of(c, &src.space, me)?
                                .unwrap_or_default()
                                .contains("manage.posts"),
                            "only someone who manages posts there can move a branch to another space; copy it instead",
                        )?;
                    }
                }
                let f = from.as_ref().ok_or_else(|| anyhow!("no such comment"))?;
                ensure!(f.post == *from_post && f.deleted == 0, "no such comment");
            }
            let body = from.as_ref().map(|f| f.body.clone()).unwrap_or_default();
            c.execute(
                "INSERT INTO posts(id, space, author, title, body, post_type, created_at, seq, activity_at,
                                   activity_seq, bump_kind, bump_author, branched_from_post, branched_from_comment)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'discussion', ?6, ?7, ?6, ?7, 'branch', ?3, ?8, ?9)",
                params![new_post, space, me, title, body, ts, seq, from_post, from_comment],
            )?;
            participate(c, new_post, me)?;
            fts_set(c, new_post, new_post, space, title, &body)?;
            if let Some(f) = &from {
                if let Some(fa) = Some(&f.author) {
                    participate(c, new_post, fa)?;
                }
                // Copy the replies as they stood when this event was ordered.
                let prefix = format!("{}.", f.path);
                let mut st = c.prepare(
                    "SELECT id, parent, path, depth, author, body, kind, anchor, created_at, edited_at, next_child
                     FROM comments WHERE post = ?1 AND substr(path, 1, length(?2)) = ?2 AND seq < ?3 AND deleted = 0
                     ORDER BY path",
                )?;
                let rows: Vec<CopiedComment> = st
                    .query_map(params![from_post, prefix, seq], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                            r.get(10)?,
                        ))
                    })?
                    .collect::<Result<_, _>>()?;
                // Every replica copies these too.
                need(
                    rows.len() <= MAX_BRANCH_REPLIES
                        && rows.iter().map(|r| r.5.len()).sum::<usize>() <= MAX_BRANCH_BYTES,
                    "that branch has too many replies to copy (500, or 2 MB)",
                )?;
                let mut top = 0i64;
                for (
                    id,
                    parent,
                    path,
                    depth,
                    author,
                    body,
                    kind,
                    anchor,
                    created,
                    edited,
                    next_child,
                ) in &rows
                {
                    let new_id = derived_id("c", &[new_post, id]);
                    need(!id_taken(c, &new_id)?, "that id is already used")?;
                    let new_parent = parent
                        .as_ref()
                        .filter(|p| *p != from_comment)
                        .map(|p| derived_id("c", &[new_post, p]));
                    let new_path = path[prefix.len()..].to_string();
                    if new_parent.is_none() {
                        top = top.max(new_path.parse().unwrap_or(0));
                    }
                    c.execute(
                        "INSERT INTO comments(id, post, parent, path, depth, author, body, kind, anchor, created_at,
                                              edited_at, seq, next_child, copied_from)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                        params![
                            new_id, new_post, new_parent, new_path, depth - f.depth - 1, author, body, kind, anchor,
                            created, edited, seq, next_child, id
                        ],
                    )?;
                    participate(c, new_post, author)?;
                    fts_set(c, &new_id, new_post, space, "", body)?;
                }
                c.execute(
                    "UPDATE posts SET next_child = ?2, comment_count = ?3 WHERE id = ?1",
                    params![new_post, top, rows.len() as i64],
                )?;
                if *bmode == BranchMode::Move {
                    for (id, ..) in &rows {
                        c.execute(
                            "UPDATE comments SET deleted = 2, body = '', card = NULL WHERE id = ?1",
                            [id],
                        )?;
                        fts_drop(c, id)?;
                        c.execute("DELETE FROM mentions WHERE source = ?1", [id])?;
                    }
                    c.execute(
                        "UPDATE comments SET deleted = 2, kind = 'moved', body = ?2 WHERE id = ?1",
                        params![from_comment, title],
                    )?;
                    fts_drop(c, from_comment)?;
                    c.execute(
                        "UPDATE posts SET comment_count = max(0, comment_count - ?2) WHERE id = ?1",
                        params![from_post, rows.len() as i64],
                    )?;
                }
            }
            c.execute(
                "INSERT OR REPLACE INTO branches(from_post, from_comment, new_post, mode, seq) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![from_post, from_comment, new_post, enum_str(bmode), seq],
            )?;
            out.post = Some(new_post.clone());
        }
        Op::TaskSet {
            task,
            post,
            comment,
            title,
            owner,
            due,
            status,
            priority,
            labels,
            start,
            milestone,
            depends_on,
            clear,
            estimate_minutes,
            work,
        } => {
            need(can_write, "you can't make tasks in this space")?;
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            if let Some(cid) = comment {
                let cr = comment_row(c, cid)?.ok_or_else(|| anyhow!("no such comment"))?;
                ensure!(cr.post == *post, "the comment is on another post");
            }
            if let Some(o) = owner {
                need(
                    role_of(c, space, o)?.is_some(),
                    "the owner must be a member of the space",
                )?;
            }
            let existing: Option<String> = c
                .query_row("SELECT space FROM tasks WHERE id = ?1", [task], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(s) = &existing {
                ensure!(s == space, "task belongs to another space");
            }
            // The next occurrence of a repeating task is only ever made:
            // when another device made it first, this one changes nothing.
            let made = work.occurrence.is_some() && existing.is_some();
            if let (Some(of), false) = (&work.repeat_of, made) {
                let os: Option<String> = c
                    .query_row("SELECT space FROM tasks WHERE id = ?1", [of], |r| r.get(0))
                    .optional()?;
                ensure!(
                    os.as_deref() == Some(space),
                    "invalid: repeat_of is a task in the same space"
                );
            }
            // A new task takes the space's next number (`tasks.numbers`):
            // events apply in the host's order, so every copy agrees.
            let is_new = existing.is_none() && !made;
            if is_new {
                let n: i64 = c.query_row(
                    "UPDATE spaces SET task_next = task_next + 1 WHERE id = ?1 RETURNING task_next - 1",
                    [space],
                    |r| r.get(0),
                )?;
                c.execute(
                    "INSERT INTO tasks(id, space, post, title, status, created_by, created_at, updated_at, seq, number)
                     VALUES (?1, ?2, ?3, '', 'todo', ?4, ?5, ?5, ?6, ?7)",
                    params![task, space, post, me, ts, seq, n],
                )?;
            }
            if !made {
                c.execute(
                "INSERT INTO tasks(id, space, post, comment, title, owner, due, status, priority, labels,
                                   created_by, created_at, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET post = excluded.post, comment = excluded.comment,
                   title = excluded.title, owner = excluded.owner, due = excluded.due, status = excluded.status,
                   priority = excluded.priority, labels = excluded.labels, updated_at = excluded.updated_at,
                   seq = excluded.seq",
                params![
                    task, space, post, comment, title, owner, due, enum_str(status), priority,
                    serde_json::to_string(labels)?, me, ts, seq
                ],
            )?;
                set_task_plan(
                    c,
                    task,
                    space,
                    *due,
                    *start,
                    *milestone,
                    depends_on.as_deref(),
                    clear,
                )?;
                // The estimate (feature `workload`): left out keeps it.
                if clear.iter().any(|f| f == "estimate_minutes") {
                    c.execute(
                        "UPDATE tasks SET estimate_minutes = NULL WHERE id = ?1",
                        [task],
                    )?;
                } else if let Some(m) = estimate_minutes {
                    c.execute(
                        "UPDATE tasks SET estimate_minutes = ?2 WHERE id = ?1",
                        params![task, m],
                    )?;
                }
                crate::projects::apply_task_work(c, task, space, work, clear, e2ee)?;
                if is_new {
                    triage_arrival(c, space, me, my_role, task, title, labels)?;
                }
                subtask_rules(c, space, task, ts, seq)?;
                if let Some(cid) = comment {
                    c.execute(
                        "UPDATE comments SET kind = 'task' WHERE id = ?1 AND kind = 'comment'",
                        [cid],
                    )?;
                }
            }
            out.post = Some(post.clone());
            out.reply_to = owner.clone().filter(|o| o != me);
        }
        Op::SprintSet {
            sprint,
            name,
            start,
            end,
            goal,
            closed,
            move_open_to,
            archived,
        } => {
            // Space admins, and agents (integrations bringing a tool's
            // sprints), like system comments.
            chk(
                may("manage.space") || my_role == Some(Role::Agent),
                "only space admins manage sprints",
            )?;
            ensure!(
                !e2ee,
                "e2ee: sprints aren't available in end-to-end encrypted spaces yet"
            );
            crate::projects::apply_sprint(
                c,
                seq,
                me,
                space,
                ts,
                sprint,
                name,
                *start,
                *end,
                goal,
                *closed,
                move_open_to.as_deref(),
                *archived,
            )?;
        }
        Op::VersionSet {
            version,
            name,
            note,
            epic,
            target,
            started,
            released,
            move_open_to,
            unset_open,
            archived,
        } => {
            // As sprints: space admins, and integrations.
            chk(
                may("manage.space") || my_role == Some(Role::Agent),
                "only space admins manage versions",
            )?;
            ensure!(
                !e2ee,
                "e2ee: versions aren't available in end-to-end encrypted spaces yet"
            );
            crate::versions::apply_version(
                c,
                seq,
                me,
                space,
                ts,
                &crate::versions::VersionSet {
                    version,
                    name,
                    note,
                    epic: epic.as_deref(),
                    target: *target,
                    started: *started,
                    released: *released,
                    move_open_to: move_open_to.as_deref(),
                    unset_open: *unset_open,
                    archived: *archived,
                    host,
                },
            )?;
        }
        Op::DocSet {
            doc,
            doc_kind,
            name,
            url,
            note,
            folder,
            post,
            from,
        } => {
            // The server's own account owns the spaces an import makes.
            let agent = my_role == Some(Role::Agent) || commissions::is_integration(c, me)?;
            crate::origin::may_bring(from.as_ref(), agent, host || enabled)?;
            ensure!(
                !e2ee || from.is_none(),
                "e2ee: nothing is brought into an end-to-end encrypted space"
            );
            if let (true, Some(p)) = (host, post) {
                ensure!(
                    crate::docs::may_point_at(c, space, doc, p)?,
                    "not found: no such post in this space"
                );
            }
            ensure!(
                !e2ee || *doc_kind == blastfurnace_proto::docs::DocKind::Link,
                "e2ee: an end-to-end encrypted space keeps links, not files yet (the server would hold them readable)"
            );
            need(member, "you're not a member of this space")?;
            chk(may("attach"), "you can't add files or links in this space")?;
            muted("attach")?;
            crate::docs::apply_doc(
                c,
                seq,
                me,
                space,
                ts,
                &crate::docs::DocSet {
                    doc,
                    kind: *doc_kind,
                    name,
                    url: url.as_deref(),
                    note,
                    folder,
                    post: post.as_deref(),
                    from: from.as_ref(),
                },
            )?;
        }
        Op::DocVersion {
            doc,
            version,
            file,
            note,
            restores,
            from,
        } => {
            // The server's own account owns the spaces an import makes.
            let agent = my_role == Some(Role::Agent) || commissions::is_integration(c, me)?;
            crate::origin::may_bring(from.as_ref(), agent, host || enabled)?;
            ensure!(
                !e2ee,
                "e2ee: files can't be kept in an end-to-end encrypted space yet (the server would hold them readable)"
            );
            need(member, "you're not a member of this space")?;
            chk(may("attach"), "you can't add files or links in this space")?;
            muted("attach")?;
            crate::docs::apply_doc_version(
                c,
                seq,
                me,
                space,
                ts,
                &crate::docs::DocVersionSet {
                    doc,
                    version,
                    file,
                    note,
                    restores: restores.as_deref(),
                    from: from.as_ref(),
                    host,
                },
            )?;
        }
        Op::FieldDefSet {
            field,
            name,
            field_type,
            options,
            archived,
            removed,
        } => {
            chk(
                may("manage.space") || my_role == Some(Role::Agent),
                "only space admins manage custom fields",
            )?;
            ensure!(
                !e2ee,
                "e2ee: custom fields aren't available in end-to-end encrypted spaces yet"
            );
            crate::projects::apply_field_def(
                c,
                seq,
                space,
                ts,
                field,
                name,
                *field_type,
                options,
                *archived,
                *removed,
            )?;
        }
        Op::StatusDefSet {
            status,
            name,
            category,
            color,
            position,
            archived,
        } => {
            chk(
                may("manage.space") || my_role == Some(Role::Agent),
                "only space admins manage statuses",
            )?;
            ensure!(
                !e2ee,
                "e2ee: custom statuses aren't available in end-to-end encrypted spaces yet"
            );
            crate::projects::apply_status_def(
                c,
                seq,
                space,
                ts,
                status,
                name,
                &enum_str(category),
                color,
                *position,
                *archived,
            )?;
        }
        Op::GoalSet {
            goal,
            title,
            description,
            target,
            owner,
            status,
            progress,
            archived,
        } => {
            need(can_write, "you can't set goals in this space")?;
            if let Some(o) = owner {
                need(
                    role_of(c, space, o)?.is_some(),
                    "the owner must be a member of the space",
                )?;
            }
            let existing: Option<String> = c
                .query_row("SELECT space FROM goals WHERE id = ?1", [goal], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(s) = &existing {
                ensure!(s == space, "the goal belongs to another space");
            }
            c.execute(
                "INSERT INTO goals(id, space, title, description, target, owner, status, progress, archived,
                                   created_by, created_at, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12)
                 ON CONFLICT(id) DO UPDATE SET title = excluded.title, description = excluded.description,
                   target = excluded.target, owner = excluded.owner, status = excluded.status,
                   progress = excluded.progress, archived = excluded.archived,
                   updated_at = excluded.updated_at, seq = excluded.seq",
                params![
                    goal, space, title, description, target, owner, enum_str(status), progress,
                    archived, me, ts, seq
                ],
            )?;
            out.reply_to = owner.clone().filter(|o| o != me);
        }
        Op::CommissionSet {
            commission,
            title,
            brief,
            owner,
            post,
            archived,
            stopped,
        } => {
            let old = commissions::row(c, commission)?;
            ensure!(
                old.as_ref().is_none_or(|o| o.space == space),
                "no such commission"
            );
            let old = old.filter(|o| o.seq > 0);
            // The server's own account brings in groups from other tools. It
            // makes and renames its own commissions, and nothing more.
            let bot = host && commissions::is_integration(c, me)?;
            match &old {
                None => need(
                    bot || (my_role.is_some_and(|r| r >= Role::Member)
                        && !commissions::is_agent(c, space, me)?),
                    "only a person who can write here can make a commission",
                )?,
                Some(o) => need(
                    (bot && o.created_by == me) || commissions::may_manage(c, o, me)?,
                    "only who made the commission, its owner or a space admin can change it",
                )?,
            }
            if let Some(stop) = stopped {
                need(
                    !bot,
                    "only a person can stop a commission or start it again",
                )?;
                if let Some(o) = &old {
                    // What an admin stopped, only an admin (or who stopped
                    // it) starts again, or stops in their own name.
                    need(
                        commissions::may_resume(c, o, me)?,
                        if *stop {
                            "a space admin has stopped this commission already"
                        } else {
                            "a space admin stopped this commission, so only a space admin can start it again"
                        },
                    )?;
                }
            }
            if let Some(o) = owner {
                need(
                    role_of(c, space, o)?.is_some() && !commissions::is_agent(c, space, o)?,
                    "the owner must be a person in the space",
                )?;
            }
            if let Some(p) = post {
                need(
                    post_row(c, p)?.is_some_and(|r| r.space == space && !r.deleted),
                    "no such post in this space",
                )?;
            }
            let at = commissions::At {
                space,
                me,
                admin: can_manage,
                ts,
                seq,
            };
            commissions::put_set(
                c,
                commission,
                &at,
                &commissions::Fields {
                    title,
                    brief,
                    owner: owner.as_deref(),
                    post: post.as_deref(),
                    archived: *archived,
                    stopped: *stopped,
                },
            )?;
            out.reply_to = owner.clone().filter(|o| o != me);
        }
        Op::CommissionRun {
            commission,
            run,
            on,
        } => {
            let cm = commissions::row(c, commission)?;
            ensure!(
                cm.as_ref().is_none_or(|o| o.space == space),
                "no such commission"
            );
            if host {
                let cm = cm.filter(|o| o.seq > 0);
                need(cm.is_some(), "no such commission in this space")?;
                let bot = commissions::is_integration(c, me)?;
                need(
                    my_role.is_some_and(|r| r >= Role::Agent)
                        && (bot || !commissions::is_agent(c, space, me)?),
                    "an agent can't put runs in a commission or take them out",
                )?;
                if bot {
                    need(
                        cm.as_ref().is_some_and(|o| o.created_by == me),
                        "only a commission it made itself",
                    )?;
                }
                if *on {
                    need(
                        cm.is_some_and(|o| !o.archived),
                        "the commission is archived",
                    )?;
                }
                // A run in another space is the same as one nobody has seen.
                match run_row(c, run)?.filter(|r| r.space == space) {
                    Some(r) => need(
                        r.requested_by == me || can_manage,
                        "only who asked for the run, or a space admin, can put it in a commission or take it out",
                    )?,
                    // The run comes next. Nobody else may name it meanwhile:
                    // that could take it back out.
                    None => {
                        let other: bool = c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM commission_runs WHERE run = ?1 AND space = ?2 AND added_by != ?3)",
                            params![run, space, me],
                            |r| r.get(0),
                        )?;
                        need(*on && !other, "no such run in this space")?;
                    }
                }
                if *on {
                    let n: i64 = c.query_row(
                        "SELECT count(*) FROM commission_runs WHERE commission = ?1 AND on_seq > off_seq AND run != ?2",
                        params![commission, run],
                        |r| r.get(0),
                    )?;
                    need(
                        n < commissions::MAX_COMMISSION_RUNS,
                        "a commission holds at most 200 runs",
                    )?;
                }
            }
            let at = commissions::At {
                space,
                me,
                admin: can_manage,
                ts,
                seq,
            };
            commissions::put_run(c, commission, run, *on, &at)?;
            out.post = run_row(c, run)?
                .filter(|r| r.space == space)
                .map(|r| r.post);
        }
        Op::CommissionReview {
            commission,
            verdict,
            note,
        } => {
            // Checked on every copy: an agent's word never counts as a review.
            all(
                !commissions::is_agent(c, space, me)?,
                "an agent can't review a commission",
            )?;
            let cm = commissions::row(c, commission)?;
            ensure!(
                cm.as_ref().is_none_or(|o| o.space == space),
                "no such commission"
            );
            if host {
                let cm = cm
                    .filter(|o| o.seq > 0)
                    .ok_or_else(|| anyhow!("no such commission"))?;
                need(
                    commissions::may_review(c, &cm, me)?,
                    "only the commission's owner, or a space admin, can review it",
                )?;
                match verdict {
                    ReviewVerdict::Accepted => {
                        let (active, any) = commissions::activity(c, commission)?;
                        ensure!(any, "the commission has no runs to accept");
                        ensure!(!active, "some of its runs aren't finished yet");
                    }
                    ReviewVerdict::SentBack => {
                        ensure!(!cm.stopped, "the commission is stopped; resume it first")
                    }
                }
                out.reply_to = Some(cm.created_by).filter(|b| b != me);
            }
            let at = commissions::At {
                space,
                me,
                admin: can_manage,
                ts,
                seq,
            };
            commissions::put_review(c, commission, &enum_str(verdict), note.as_deref(), &at)?;
        }
        Op::GoalLink { goal, target, on } => {
            need(can_write, "you can't link work to goals in this space")?;
            let gs: Option<String> = c
                .query_row("SELECT space FROM goals WHERE id = ?1", [goal], |r| {
                    r.get(0)
                })
                .optional()?;
            ensure!(gs.as_deref() == Some(space), "no such goal");
            if *on {
                let task_space: Option<String> = c
                    .query_row("SELECT space FROM tasks WHERE id = ?1", [target], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let version_space: Option<String> = c
                    .query_row(
                        "SELECT space FROM project_versions WHERE id = ?1",
                        [target],
                        |r| r.get(0),
                    )
                    .optional()?;
                let kind = match task_space {
                    Some(task_sp) => {
                        ensure!(task_sp == space, "the task is in another space");
                        "task"
                    }
                    None if version_space.is_some() => {
                        ensure!(
                            version_space.as_deref() == Some(space),
                            "the version is in another space"
                        );
                        "version"
                    }
                    None => {
                        let p = post_row(c, target)?
                            .ok_or_else(|| anyhow!("link a task, a post or a version"))?;
                        ensure!(
                            p.space == space && !p.deleted,
                            "the post is in another space"
                        );
                        out.post = Some(target.clone());
                        "post"
                    }
                };
                c.execute(
                    "INSERT OR IGNORE INTO goal_links(goal, target, kind, seq) VALUES (?1, ?2, ?3, ?4)",
                    params![goal, target, kind, seq],
                )?;
            } else {
                c.execute(
                    "DELETE FROM goal_links WHERE goal = ?1 AND target = ?2",
                    params![goal, target],
                )?;
            }
        }
        Op::ListSet {
            list,
            name,
            columns,
            view,
            group_by,
            pinned,
            archived,
        } => {
            need(can_write, "you can't make lists in this space")?;
            let existing: Option<String> = c
                .query_row("SELECT space FROM lists WHERE id = ?1", [list], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(s) = &existing {
                ensure!(s == space, "the list belongs to another space");
            }
            let view = if view.is_empty() {
                "table"
            } else {
                view.as_str()
            };
            c.execute(
                "INSERT INTO lists(id, space, name, columns, view, group_by, pinned, archived, created_by, created_at, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, columns = excluded.columns, view = excluded.view,
                   group_by = excluded.group_by, pinned = excluded.pinned, archived = excluded.archived,
                   updated_at = excluded.updated_at, seq = excluded.seq",
                params![list, space, name, serde_json::to_string(columns)?, view, group_by, serde_json::to_string(pinned)?, archived, me, ts, seq],
            )?;
            c.execute("DELETE FROM list_pins WHERE list = ?1", [list])?;
            for p in pinned {
                c.execute(
                    "INSERT OR IGNORE INTO list_pins(list, target) VALUES (?1, ?2)",
                    params![list, p],
                )?;
            }
        }
        Op::ListItemSet {
            item,
            list,
            values,
            position,
            removed,
        } => {
            need(can_write, "you can't change lists in this space")?;
            let ls: Option<String> = c
                .query_row("SELECT space FROM lists WHERE id = ?1", [list], |r| {
                    r.get(0)
                })
                .optional()?;
            ensure!(ls.as_deref() == Some(space), "no such list");
            let old: Option<(String, String, i64)> = c
                .query_row(
                    "SELECT list, vals, position FROM list_items WHERE id = ?1",
                    [item],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (mut vals, pos) = match &old {
                Some((l, v, p)) => {
                    ensure!(l == list, "the item is in another list");
                    (
                        serde_json::from_str::<std::collections::BTreeMap<String, String>>(v)
                            .unwrap_or_default(),
                        *p,
                    )
                }
                None => {
                    let max: i64 = c.query_row(
                        "SELECT coalesce(max(position), 0) FROM list_items WHERE list = ?1",
                        [list],
                        |r| r.get(0),
                    )?;
                    (Default::default(), max + 1024)
                }
            };
            for (k, v) in values {
                if v.is_empty() {
                    vals.remove(k);
                } else {
                    vals.insert(k.clone(), v.clone());
                }
            }
            c.execute(
                "INSERT INTO list_items(id, list, vals, position, removed, created_by, created_at, updated_by, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET vals = excluded.vals, position = excluded.position, removed = excluded.removed,
                   updated_by = excluded.updated_by, updated_at = excluded.updated_at, seq = excluded.seq",
                params![item, list, serde_json::to_string(&vals)?, position.unwrap_or(pos), removed, me, ts, seq],
            )?;
            c.execute(
                "UPDATE lists SET updated_at = ?2 WHERE id = ?1",
                params![list, ts],
            )?;
        }
        Op::React { target, emoji, on } => {
            need(member, "you're not a member of this space")?;
            if *on {
                chk(may("react"), "you can't react in this space")?;
                muted("react")?;
            }
            let in_space = match post_row(c, target)? {
                Some(p) => p.space == space,
                None => match comment_row(c, target)? {
                    Some(cr) => post_row(c, &cr.post)?.is_some_and(|p| p.space == space),
                    None => false,
                },
            };
            ensure!(in_space, "nothing to react to");
            if *on {
                c.execute(
                    "INSERT OR IGNORE INTO reactions(target, account, emoji) VALUES (?1, ?2, ?3)",
                    params![target, me, emoji],
                )?;
            } else {
                c.execute(
                    "DELETE FROM reactions WHERE target = ?1 AND account = ?2 AND emoji = ?3",
                    params![target, me, emoji],
                )?;
            }
        }
        Op::NodeSet {
            name,
            runners,
            accepting,
            isolation,
            terminals,
        } => {
            need(member, "you're not a member of this space")?;
            let dev = ev.device.as_str();
            ensure!(
                !name.trim().is_empty() && name.len() <= 100,
                "a node needs a short name"
            );
            ensure!(
                runners.len() <= 32 && runners.iter().all(|r| !r.is_empty() && r.len() <= 64),
                "bad runners"
            );
            c.execute(
                "INSERT INTO nodes(space, device, account, name, runners, accepting, updated_at, seq, isolation, terminals)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(space, device) DO UPDATE SET name = excluded.name, runners = excluded.runners,
                   accepting = excluded.accepting, updated_at = excluded.updated_at, seq = excluded.seq,
                   isolation = excluded.isolation, terminals = excluded.terminals",
                params![space, dev, me, name.trim(), serde_json::to_string(runners)?, accepting, ts, seq,
                        serde_json::to_string(isolation)?,
                        terminals.as_ref().map(serde_json::to_string).transpose()?],
            )?;
        }
        Op::RunSet {
            run,
            post,
            request_comment,
            agent,
            state,
            steps,
            summary,
            result_comment,
            node,
        } => {
            need(member, "you're not a member of this space")?;
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            need(
                role_of(c, space, agent)?.is_some(),
                "the agent isn't a member of this space",
            )?;
            if let Some(rc) = result_comment.as_ref().or(request_comment.as_ref()) {
                let cr = comment_row(c, rc)?.ok_or_else(|| anyhow!("no such comment"))?;
                ensure!(cr.post == *post, "the comment is on another post");
            }
            if let (true, Some(_), Some(rc)) = (host, result_comment, request_comment) {
                need(
                    comment_row(c, rc)?.is_some_and(|cr| cr.post == *post),
                    "the comment is on another post",
                )?;
            }
            let existing: Option<(String, String, String, String, Option<String>)> = c
                .query_row(
                    "SELECT space, agent, requested_by, state, node FROM runs WHERE id = ?1",
                    [run],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let new_state = enum_str(state);
            // Agents work on members' own machines and accounts, so a guest
            // doesn't start one, try one again or say where it works.
            if my_role == Some(Role::Guest) {
                // But for one a member lends them their own AI for.
                let lent = host
                    && existing.is_none()
                    && c.execute("DELETE FROM temp.lent_runs WHERE run = ?1", [run])? == 1;
                need(
                    lent || existing.is_some() && *state != RunState::Queued && node.is_none(),
                    "guests can't start agents here",
                )?;
            }
            let dev = ev.device.as_str();
            let old_node = existing.as_ref().and_then(|e| e.4.clone());
            let moving = node.is_some() && *node != old_node;
            if let Some(n) = node.as_ref().filter(|_| moving) {
                // Placing or handing off: the node must be offering work here.
                let accepting: Option<bool> = c
                    .query_row(
                        "SELECT accepting FROM nodes WHERE space = ?1 AND device = ?2",
                        params![space, n],
                        |r| r.get(0),
                    )
                    .optional()?;
                need(
                    accepting == Some(true),
                    "that node isn't taking work in this space",
                )?;
            }
            if let Some((s, a, by, old_state, _)) = &existing {
                ensure!(s == space && a == agent, "run belongs elsewhere");
                // Who asked: for a run automatic routing started (@furnace
                // asking on someone's message), the one who wrote it too.
                let asked = me == by || routed_for(c, run, by, me)?;
                let on_node = old_node.as_deref() == Some(dev);
                // The account that offered the node controls runs on it from
                // any of its devices (feature `floor`).
                let owns_node = node_owner(c, space, old_node.as_deref())?.as_deref() == Some(me);
                if moving {
                    // Who asked, a reviewer, or the node giving it up may hand a run on.
                    need(
                        asked || can_check || on_node || owns_node,
                        "only who asked, a reviewer, or its node can hand a run on",
                    )?;
                } else if let Some(n) = &old_node {
                    // Placed on a node: progress comes from that node, or from
                    // who asked or a reviewer (to stop or approve it).
                    need(
                        dev == n || asked || can_check || owns_node,
                        "only the node it's placed on can report on this run",
                    )?;
                } else {
                    need(
                        me == a || asked || can_check,
                        "only the agent, who asked, or a reviewer can update a run",
                    )?;
                }
                // A paused or stopped run stays so until who asked, a
                // reviewer or the node's owner (from another device) starts
                // it again: the node itself can't carry on with it.
                if matches!(old_state.as_str(), "paused" | "stopped") && *old_state != new_state {
                    need(
                        asked || can_check || (owns_node && !on_node),
                        "this run is paused or stopped; only who asked, a reviewer or the node's owner can start it again",
                    )?;
                }
            }
            c.execute(
                "INSERT INTO runs(id, space, post, request_comment, agent, state, steps, summary, result_comment,
                                  requested_by, created_at, updated_at, seq, node)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state, steps = excluded.steps,
                   summary = coalesce(excluded.summary, runs.summary),
                   result_comment = coalesce(excluded.result_comment, runs.result_comment),
                   node = coalesce(excluded.node, runs.node),
                   updated_at = excluded.updated_at, seq = excluded.seq",
                params![
                    run, space, post, request_comment, agent, new_state, serde_json::to_string(steps)?, summary,
                    result_comment, me, ts, seq, node
                ],
            )?;
            let changed = existing.as_ref().map(|e| e.3 != new_state).unwrap_or(true);
            if changed {
                c.execute(
                    "UPDATE runs SET state_seq = max(state_seq, ?2) WHERE id = ?1",
                    params![run, seq],
                )?;
                // A stopped commission holds its runs: one that wasn't under
                // way doesn't start, whoever says so, wherever it's placed.
                let under_way = existing
                    .as_ref()
                    .is_some_and(|e| matches!(e.3.as_str(), "running" | "needs_approval"));
                if host
                    && !under_way
                    && matches!(
                        state,
                        RunState::Running | RunState::NeedsApproval | RunState::Done
                    )
                {
                    need(
                        !commissions::held(c, run)?,
                        "the run's commission is stopped, so the run can't start",
                    )?;
                }
            }
            // A new result, or a run tried again, waits for a new review.
            let old_state = existing.as_ref().map(|e| e.3.as_str()).unwrap_or("");
            if changed
                && (new_state == "done"
                    || (new_state == "queued"
                        && matches!(old_state, "done" | "failed" | "stopped")))
            {
                c.execute(
                    "UPDATE runs SET review = NULL, review_by = NULL, review_note = NULL, review_at = NULL WHERE id = ?1",
                    [run],
                )?;
            }
            if changed
                && matches!(
                    state,
                    RunState::Done | RunState::Failed | RunState::NeedsApproval
                )
            {
                bump(c, post, seq, ts, "run", agent, result_comment.as_deref())?;
            }
            out.post = Some(post.clone());
            let requested_by = existing.map(|e| e.2).unwrap_or_else(|| me.to_string());
            out.reply_to = (requested_by != me).then_some(requested_by);
        }
        Op::RunReview {
            run,
            verdict,
            note,
            request_comment,
            at,
            // In the request comment too, for the agent; here they're kept
            // as signed.
            notes: _,
        } => {
            need(member, "you're not a member of this space")?;
            let r = run_row(c, run)?.ok_or_else(|| anyhow!("no such run"))?;
            ensure!(r.space == space, "no such run");
            need(
                me == r.requested_by || routed_for(c, run, &r.requested_by, me)? || can_manage,
                "only who asked for the run, or a space admin, can review it",
            )?;
            ensure!(r.state == "done", "only a finished run can be reviewed");
            ensure!(
                r.result_comment.is_some(),
                "the run has no result to review yet"
            );
            match verdict {
                ReviewVerdict::Accepted => {
                    c.execute(
                        "UPDATE runs SET review = 'accepted', review_by = ?2, review_note = ?3, review_at = ?4,
                                         updated_at = ?4, seq = ?5, review_point = NULL WHERE id = ?1",
                        params![run, me, note, ts, seq],
                    )?;
                }
                ReviewVerdict::SentBack => {
                    let rc = request_comment.as_deref().ok_or_else(|| {
                        anyhow!("sending a run back needs its new request comment")
                    })?;
                    let cr = comment_row(c, rc)?.ok_or_else(|| anyhow!("no such comment"))?;
                    ensure!(cr.post == r.post, "the comment is on another post");
                    if let Some(c_id) = at.as_ref().and_then(|a| a.check.as_deref()) {
                        let on: Option<String> = c
                            .query_row("SELECT run FROM run_checks WHERE id = ?1", [c_id], |x| {
                                x.get(0)
                            })
                            .optional()?;
                        ensure!(
                            on.as_deref() == Some(run.as_str()),
                            "no such check on this run"
                        );
                    }
                    let point = at.as_ref().map(serde_json::to_string).transpose()?;
                    c.execute(
                        "UPDATE runs SET state = 'queued', request_comment = ?2, review = 'sent_back', review_by = ?3,
                                         review_note = ?4, review_at = ?5, updated_at = ?5, seq = ?6,
                                         review_point = ?7, state_seq = max(state_seq, ?6) WHERE id = ?1",
                        params![run, rc, me, note, ts, seq, point],
                    )?;
                }
            }
            out.post = Some(r.post.clone());
            out.reply_to = (r.agent != me).then_some(r.agent);
        }
        Op::RunCheck {
            run,
            check,
            name,
            check_kind,
            status,
            evidence,
            ..
        } => {
            need(member, "you're not a member of this space")?;
            let r = run_row(c, run)?.ok_or_else(|| anyhow!("no such run"))?;
            ensure!(r.space == space, "no such run");
            // The run's agent, its worker (the node's device, or the
            // account that offered the node) or who asked for it.
            let dev = ev.device.as_str();
            let allowed = me == r.agent
                || me == r.requested_by
                || r.node.as_deref() == Some(dev)
                || node_owner(c, space, r.node.as_deref())?.as_deref() == Some(me);
            need(
                allowed,
                "only the run's agent, its node or who asked for it can record a check on it",
            )?;
            ensure!(
                !e2ee
                    || evidence
                        .iter()
                        .all(|e| e.file.is_none() && e.poster.is_none()),
                "e2ee: files can't be evidence in an end-to-end encrypted space yet (the server would hold them readable)"
            );
            let existing: Option<(String, i64)> = c
                .query_row(
                    "SELECT run, created_at FROM run_checks WHERE id = ?1",
                    [check],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .optional()?;
            if let Some((on, _)) = &existing {
                ensure!(on == run, "that check belongs to another run");
            } else {
                let n: i64 = c.query_row(
                    "SELECT count(*) FROM run_checks WHERE run = ?1",
                    [run],
                    |x| x.get(0),
                )?;
                ensure!(n < 200, "a run keeps at most 200 checks");
            }
            let created = existing.map(|e| e.1).unwrap_or(ts);
            c.execute(
                "INSERT INTO run_checks(id, run, space, name, kind, status, record, event, author, device,
                                        created_at, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, kind = excluded.kind,
                   status = excluded.status, record = excluded.record, event = excluded.event,
                   author = excluded.author, device = excluded.device,
                   updated_at = excluded.updated_at, seq = excluded.seq",
                params![
                    check, run, space, name, check_kind, status, serde_json::to_string(&ev.op)?,
                    s.id, me, dev, created, ts, seq
                ],
            )?;
            c.execute("DELETE FROM run_check_files WHERE check_id = ?1", [check])?;
            for f in evidence
                .iter()
                .flat_map(|e| e.file.iter().chain(e.poster.iter()))
            {
                c.execute(
                    "INSERT OR IGNORE INTO run_check_files(file, check_id, run, space) VALUES (?1, ?2, ?3, ?4)",
                    params![f, check, run, space],
                )?;
            }
            c.execute(
                "UPDATE runs SET updated_at = max(updated_at, ?2), seq = ?3 WHERE id = ?1",
                params![run, ts, seq],
            )?;
            out.post = Some(r.post.clone());
            out.reply_to = (r.requested_by != me).then_some(r.requested_by);
        }
        Op::RunSandbox {
            run,
            sandbox,
            name,
            local,
            state,
            ends_at,
            skills,
            left,
            enforced,
            worktree,
        } => {
            need(member, "you're not a member of this space")?;
            let r = run_row(c, run)?.ok_or_else(|| anyhow!("no such run"))?;
            ensure!(r.space == space, "no such run");
            // Only the machine that holds the run knows where it works and
            // what it left: not who asked, a reviewer, nor another agent.
            need(
                r.node.as_deref() == Some(ev.device.as_str()),
                "only the node a run is placed on can say which sandbox it's in",
            )?;
            // What was left stays until the run works in another sandbox; its
            // working copy until it starts again, perhaps on another node.
            c.execute(
                "INSERT INTO run_sandboxes(run, space, sandbox, name, local, state, ends_at, skills, work_left,
                                           updated_at, seq, enforced, worktree)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(run) DO UPDATE SET
                   work_left = CASE WHEN excluded.sandbox = run_sandboxes.sandbox
                               THEN coalesce(excluded.work_left, run_sandboxes.work_left) ELSE excluded.work_left END,
                   enforced = CASE WHEN excluded.sandbox = run_sandboxes.sandbox
                               THEN coalesce(excluded.enforced, run_sandboxes.enforced) ELSE excluded.enforced END,
                   worktree = CASE WHEN excluded.sandbox = run_sandboxes.sandbox AND excluded.state <> 'running'
                               THEN coalesce(excluded.worktree, run_sandboxes.worktree) ELSE excluded.worktree END,
                   sandbox = excluded.sandbox, name = excluded.name, local = excluded.local, state = excluded.state,
                   ends_at = excluded.ends_at, skills = excluded.skills, updated_at = excluded.updated_at,
                   seq = excluded.seq
                 WHERE excluded.seq > run_sandboxes.seq",
                params![
                    run, space, sandbox, name.trim(), local, state, ends_at, serde_json::to_string(skills)?,
                    left.as_ref().map(serde_json::to_string).transpose()?, ts, seq,
                    enforced.as_ref().map(serde_json::to_string).transpose()?,
                    worktree.as_ref().map(serde_json::to_string).transpose()?
                ],
            )?;
            c.execute(
                "UPDATE runs SET updated_at = max(updated_at, ?2), seq = max(seq, ?3) WHERE id = ?1",
                params![run, ts, seq],
            )?;
            out.post = Some(r.post);
        }
        Op::AgentPolicySet { agent, policy } => {
            // Checked on every copy: an agent never sets a policy, its own
            // least of all.
            all(
                !commissions::is_agent(c, space, me)?,
                "an agent can't set an agent's policy",
            )?;
            all(me != agent, "no one sets their own policy")?;
            need(can_manage, "space admins set agents' policies")?;
            need(
                commissions::is_agent(c, space, agent)?,
                "that isn't an agent in this space",
            )?;
            c.execute(
                "INSERT INTO agent_policies(space, agent, policy, set_by, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(space, agent) DO UPDATE SET policy = excluded.policy, set_by = excluded.set_by,
                   updated_at = excluded.updated_at, seq = excluded.seq
                 WHERE excluded.seq > agent_policies.seq",
                params![space, agent, serde_json::to_string(policy)?, me, ts, seq],
            )?;
        }
        Op::RunArtifacts { run, artifacts } => {
            need(member, "you're not a member of this space")?;
            let r = run_row(c, run)?.ok_or_else(|| anyhow!("no such run"))?;
            ensure!(r.space == space, "no such run");
            let dev = ev.device.as_str();
            let allowed = match &r.node {
                Some(n) => {
                    dev == n
                        || me == r.requested_by
                        || can_check
                        || node_owner(c, space, Some(n))?.as_deref() == Some(me)
                }
                None => me == r.agent || me == r.requested_by || can_check,
            };
            need(
                allowed,
                "only the run's node, agent, who asked, or a reviewer can report what it made",
            )?;
            for a in artifacts {
                if let Some(p) = &a.post {
                    let pr = post_row(c, p)?.ok_or_else(|| anyhow!("no such post"))?;
                    ensure!(pr.space == space && !pr.deleted, "no such post");
                }
                if let Some(cm) = &a.comment {
                    let cr = comment_row(c, cm)?.ok_or_else(|| anyhow!("no such comment"))?;
                    ensure!(
                        post_row(c, &cr.post)?.is_some_and(|p| p.space == space),
                        "no such comment"
                    );
                }
                if let Some(f) = &a.file {
                    // Its readers are those of the comment it's on.
                    let on = a.comment.as_ref().or(a.post.as_ref());
                    need(
                        match on {
                            Some(t) => crate::attach::sha_on(c, space, t, f)?
                                .is_some_and(|h| a.sha256.as_ref().is_none_or(|w| *w == h)),
                            None => false,
                        },
                        "attach the file to the artifact's comment first",
                    )?;
                }
            }
            let mut all: Vec<RunArtifact> = serde_json::from_str(&r.artifacts).unwrap_or_default();
            for a in artifacts {
                if !all.contains(a) {
                    all.push(a.clone());
                }
            }
            ensure!(all.len() <= 100, "a run keeps at most 100 artifacts");
            c.execute(
                "UPDATE runs SET artifacts = ?2, updated_at = ?3, seq = ?4 WHERE id = ?1",
                params![run, serde_json::to_string(&all)?, ts, seq],
            )?;
            out.post = Some(r.post);
        }
        Op::Delete { target } => {
            if let Some(p) = post_row(c, target)? {
                ensure!(p.space == space, "no such post");
                need(member, "you're not a member of this space")?;
                let allowed = p.author == me
                    || may("manage.posts")
                    || (may("moderate.ban") && banned(c, space, &p.author)?);
                need(allowed, "only the author or an admin can delete a post")?;
                backs_redactions(c, &s.id, allowed)?;
                c.execute(
                    "UPDATE posts SET deleted = 1, title = '', body = '', card = NULL WHERE id = ?1",
                    [target],
                )?;
                let ids: Vec<String> = c
                    .prepare("SELECT id FROM comments WHERE post = ?1")?
                    .query_map([target], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                for id in ids.iter().chain(std::iter::once(target)) {
                    erase(c, space, id, &s.id)?;
                }
                erased(c)?;
                c.execute(
                    "UPDATE comments SET deleted = 1, body = '', card = NULL WHERE post = ?1",
                    [target],
                )?;
                c.execute(
                    "UPDATE tasks SET status = 'cancelled' WHERE post = ?1",
                    [target],
                )?;
                out.post = Some(target.clone());
            } else if let Some(cr) = comment_row(c, target)? {
                let p = post_row(c, &cr.post)?.ok_or_else(|| anyhow!("no such post"))?;
                ensure!(p.space == space, "no such comment");
                need(member, "you're not a member of this space")?;
                let allowed = cr.author == me
                    || may("manage.posts")
                    || (may("moderate.ban") && banned(c, space, &cr.author)?);
                need(allowed, "only the author or an admin can delete a comment")?;
                backs_redactions(c, &s.id, allowed)?;
                c.execute(
                    "UPDATE comments SET deleted = 1, body = '', card = NULL WHERE id = ?1",
                    [target],
                )?;
                erase(c, space, target, &s.id)?;
                erased(c)?;
                out.post = Some(cr.post);
            } else if let Some(d) = crate::docs::deletable(c, target)? {
                ensure!(d.space == space, "no such file or link");
                need(member, "you're not a member of this space")?;
                let allowed = d.author == me
                    || may("manage.posts")
                    || (may("moderate.ban") && banned(c, space, &d.author)?);
                need(
                    allowed,
                    "only whoever added it or an admin can delete it from Docs & Files",
                )?;
                need(
                    !d.only_one,
                    "that is the file's only version; delete the file instead",
                )?;
                backs_redactions(c, &s.id, allowed)?;
                crate::docs::erase(c, space, target, &s.id)?;
                erased(c)?;
            } else {
                bail!("nothing to delete");
            }
        }
        Op::MlsCommit {
            epoch: at,
            add,
            remove,
            ..
        } => {
            ensure!(e2ee, "e2ee: this space isn't end-to-end encrypted");
            ensure!(
                *at as i64 == epoch,
                "e2ee_stale: the commit is for epoch {at}, but the space's group is at epoch {epoch}"
            );
            need(member, "you're not a member of this space")?;
            ensure!(
                in_roster(c, space, &ev.device)?,
                "e2ee: only a device in the encrypted group can change it"
            );
            let leftovers = if host {
                host_leftovers(c, space)?
            } else {
                vec![]
            };
            for d in remove {
                ensure!(
                    in_roster(c, space, d)?,
                    "e2ee: {d} isn't in the encrypted group"
                );
                ensure!(d != &ev.device, "e2ee: a device can't remove itself");
                need(
                    leftovers.contains(d),
                    "e2ee: only the devices of people who left, and revoked devices, can be removed",
                )?;
                c.execute(
                    "DELETE FROM mls_roster WHERE space = ?1 AND device = ?2",
                    params![space, d],
                )?;
            }
            for d in add {
                ensure!(
                    !in_roster(c, space, d)?,
                    "e2ee: {d} is already in the encrypted group"
                );
                let dev: Option<(String, bool)> = c
                    .query_row(
                        "SELECT account, revoked FROM devices WHERE id = ?1",
                        [d],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if host {
                    let ok = match &dev {
                        Some((a, revoked)) => !revoked && role_of(c, space, a)?.is_some(),
                        None => false,
                    };
                    need(
                        ok,
                        "e2ee: only devices of the space's members can join its encrypted group",
                    )?;
                }
                if host {
                    let q: bool = c.query_row(
                        "SELECT NOT (SELECT high_security FROM spaces WHERE id = ?1) OR EXISTS (
                             SELECT 1 FROM device_trust t WHERE t.device = ?2 AND t.account = ?3 AND (
                                 ?3 = (SELECT created_by FROM spaces WHERE id = ?1)
                                 OR EXISTS (SELECT 1 FROM member_keys k WHERE k.space = ?1
                                            AND k.account = ?3 AND k.gen = t.gen)))",
                        params![space, d, dev.as_ref().map(|x| x.0.clone()).unwrap_or_default()],
                        |r| r.get(0),
                    )?;
                    need(
                        q,
                        "e2ee: in a high-security space a device joins only when its owner's device log approves it and a space admin vouched for that log",
                    )?;
                }
                c.execute(
                    "INSERT INTO mls_roster(space, device, account, seq) VALUES (?1, ?2, ?3, ?4)",
                    params![space, d, dev.map(|x| x.0).unwrap_or_default(), seq],
                )?;
            }
            c.execute(
                "UPDATE spaces SET mls_epoch = mls_epoch + 1 WHERE id = ?1",
                [space],
            )?;
        }
        Op::SpaceHighSecurity {} => {
            ensure!(
                e2ee,
                "e2ee: only an end-to-end encrypted space can be high-security"
            );
            chk(
                may("manage.space"),
                "only space admins can make the space high-security",
            )?;
            c.execute("UPDATE spaces SET high_security = 1 WHERE id = ?1", [space])?;
        }
        Op::MemberVerify {
            account,
            gen,
            n,
            head,
        } => {
            ensure!(
                e2ee,
                "e2ee: only an end-to-end encrypted space vouches for logs"
            );
            chk(
                may("manage.space"),
                "only space admins vouch for a member's device log",
            )?;
            ensure!(
                role_of(c, space, account)?.is_some(),
                "{account} isn't a member of this space"
            );
            c.execute(
                "INSERT INTO member_keys(space, account, gen, n, head, by, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(space, account) DO UPDATE SET gen = excluded.gen, n = excluded.n,
                   head = excluded.head, by = excluded.by, seq = excluded.seq",
                params![space, account, *gen as i64, *n as i64, head, me, seq],
            )?;
        }
        Op::Attach { target, on, .. } => {
            // Files would reach the server readable: encrypted files (their
            // keys in the sealed `attachment_keys`) aren't built yet.
            ensure!(
                !e2ee,
                "e2ee: files can't be attached in an end-to-end encrypted space yet (the server would hold them readable)"
            );
            // The target's author attaches; the author or a space admin
            // takes a file off. Whether the file exists is the host
            // server's check, before this (it holds the bytes).
            let (post, author, deleted) = match post_row(c, target)? {
                Some(p) => {
                    ensure!(p.space == space, "nothing to attach to");
                    (target.clone(), p.author, p.deleted)
                }
                None => {
                    let cr =
                        comment_row(c, target)?.ok_or_else(|| anyhow!("nothing to attach to"))?;
                    let p = post_row(c, &cr.post)?.ok_or_else(|| anyhow!("no such post"))?;
                    ensure!(p.space == space, "nothing to attach to");
                    (cr.post, cr.author, p.deleted || cr.deleted != 0)
                }
            };
            need(can_write || may("attach"), "you can't write in this space")?;
            need(!deleted, "that was deleted")?;
            if *on {
                chk(may("attach"), "you can't attach files in this space")?;
                muted("attach")?;
                need(author == me, "only the author can attach files to it")?;
            } else {
                chk(
                    author == me || may("manage.posts"),
                    "only the author or an admin can take a file off",
                )?;
            }
            out.post = Some(post);
        }
        Op::RoleSet {
            role,
            name,
            color,
            position,
            mentionable,
            allow,
            deny,
            removed,
        } => {
            let owner = my_role == Some(Role::Owner);
            all(may("manage.roles"), "you can't manage roles in this space")?;
            let current: Option<Option<u32>> = c
                .query_row(
                    "SELECT position FROM roles WHERE space = ?1 AND id = ?2",
                    params![space, role],
                    |r| r.get(0),
                )
                .optional()?;
            let rank = match perms::builtin(role) {
                Some(b) => perms::builtin_position(b),
                None => current.flatten().unwrap_or(0).max(position.unwrap_or(0)),
            };
            all(
                rank < my_highest,
                "you can only manage roles below your highest role",
            )?;
            if !owner {
                for p in allow.iter().chain(deny) {
                    let ok = if p == "*" {
                        perms::PERMS.iter().all(|(n, _)| may(n))
                    } else {
                        may(p)
                    };
                    all(ok, &format!("you can't hand out {p}, which you don't have"))?;
                }
            }
            if *removed {
                ensure!(current.is_some(), "no such role");
                c.execute(
                    "DELETE FROM roles WHERE space = ?1 AND id = ?2",
                    params![space, role],
                )?;
                c.execute(
                    "DELETE FROM role_members WHERE space = ?1 AND role = ?2",
                    params![space, role],
                )?;
            } else {
                c.execute(
                    "INSERT INTO roles(space, id, name, color, position, mentionable, allow, deny, seq)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(space, id) DO UPDATE SET name = excluded.name, color = excluded.color,
                       position = excluded.position, mentionable = excluded.mentionable,
                       allow = excluded.allow, deny = excluded.deny, seq = excluded.seq",
                    params![
                        space,
                        role,
                        name,
                        color,
                        position,
                        mentionable,
                        serde_json::to_string(allow)?,
                        serde_json::to_string(deny)?,
                        seq
                    ],
                )?;
            }
        }
        Op::RoleAssign { account, role, on } => {
            all(may("manage.roles"), "you can't manage roles in this space")?;
            let pos: Option<u32> = c
                .query_row(
                    "SELECT position FROM roles WHERE space = ?1 AND id = ?2 AND position IS NOT NULL",
                    params![space, role],
                    |r| r.get(0),
                )
                .optional()?;
            let pos = pos.ok_or_else(|| anyhow!("no such role"))?;
            all(
                pos < my_highest,
                "you can only hand out roles below your highest role",
            )?;
            if *on {
                ensure!(role_of(c, space, account)?.is_some(), "not a member");
                c.execute(
                    "INSERT OR IGNORE INTO role_members(space, role, account, seq) VALUES (?1, ?2, ?3, ?4)",
                    params![space, role, account, seq],
                )?;
            } else {
                c.execute(
                    "DELETE FROM role_members WHERE space = ?1 AND role = ?2 AND account = ?3",
                    params![space, role, account],
                )?;
            }
        }
        Op::Moderate {
            action,
            account,
            until,
            seconds,
            reason,
            delete_hours,
        } => {
            let perm = match action {
                ModAction::Timeout | ModAction::Untimeout | ModAction::Warn => "moderate.timeout",
                ModAction::Kick => "moderate.kick",
                ModAction::Ban | ModAction::Unban => "moderate.ban",
                ModAction::SlowMode => "manage.space",
            };
            all(may(perm), &format!("you need {perm} to do that"))?;
            if let Some(a) = account {
                let target_in = role_of(c, space, a)?.is_some();
                match action {
                    ModAction::Timeout | ModAction::Warn | ModAction::Kick => {
                        ensure!(target_in, "not a member");
                        all(
                            outranks(c, space, me, a)?,
                            "you can only moderate people below your highest role",
                        )?;
                    }
                    ModAction::Ban if target_in => all(
                        outranks(c, space, me, a)?,
                        "you can only moderate people below your highest role",
                    )?,
                    // The host only: logs from before have people lifting
                    // their own.
                    ModAction::Untimeout => need(
                        outranks(c, space, me, a)?,
                        "you can only moderate people below your highest role",
                    )?,
                    _ => {}
                }
            }
            match action {
                ModAction::Timeout => {
                    let u = until.unwrap_or_default();
                    ensure!(
                        u > ts && u <= ts + perms::MAX_TIMEOUT_MS,
                        "a timeout ends in the future, within 366 days"
                    );
                    c.execute(
                        "INSERT INTO mod_timeouts(space, account, until, by, seq) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(space, account) DO UPDATE SET until = excluded.until, by = excluded.by, seq = excluded.seq",
                        params![space, account, u, me, seq],
                    )?;
                }
                ModAction::Untimeout => {
                    c.execute(
                        "DELETE FROM mod_timeouts WHERE space = ?1 AND account = ?2",
                        params![space, account],
                    )?;
                }
                ModAction::Ban => {
                    c.execute(
                        "INSERT INTO mod_bans(space, account, by, reason, seq) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(space, account) DO UPDATE SET by = excluded.by, reason = excluded.reason, seq = excluded.seq",
                        params![space, account, me, reason, seq],
                    )?;
                }
                ModAction::Unban => {
                    c.execute(
                        "DELETE FROM mod_bans WHERE space = ?1 AND account = ?2",
                        params![space, account],
                    )?;
                }
                ModAction::SlowMode => {
                    c.execute(
                        "UPDATE spaces SET slow_mode = ?2 WHERE id = ?1",
                        params![space, seconds.unwrap_or(0)],
                    )?;
                }
                ModAction::Kick | ModAction::Warn => {}
            }
            c.execute(
                "INSERT INTO mod_log(seq, space, actor, action, account, reason, until, seconds, delete_hours, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    seq,
                    space,
                    me,
                    roles::mod_action_name(*action),
                    account,
                    reason,
                    until,
                    seconds,
                    delete_hours,
                    ts
                ],
            )?;
        }
        Op::EmojiSet {
            name,
            file,
            sticker,
            removed,
        } => {
            ensure!(
                !e2ee,
                "e2ee: custom emoji can't be added to an end-to-end encrypted space (the server would hold them readable)"
            );
            all(may("emoji.manage"), "you can't manage this space's emoji")?;
            if *removed {
                c.execute(
                    "DELETE FROM emoji WHERE space = ?1 AND name = ?2",
                    params![space, name],
                )?;
            } else {
                let f = file
                    .as_ref()
                    .ok_or_else(|| anyhow!("an emoji needs a file"))?;
                let count: i64 = c.query_row(
                    "SELECT count(*) FROM emoji WHERE space = ?1 AND name != ?2",
                    params![space, name],
                    |r| r.get(0),
                )?;
                ensure!(count < 500, "a space holds at most 500 emoji and stickers");
                c.execute(
                    "INSERT INTO emoji(space, name, file, sticker, by, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(space, name) DO UPDATE SET file = excluded.file, sticker = excluded.sticker,
                       by = excluded.by, seq = excluded.seq",
                    params![space, name, serde_json::to_string(f)?, sticker, me, seq],
                )?;
            }
        }
        Op::PollSet {
            poll,
            post,
            question,
            options,
            multi,
            anonymous,
            closes_at,
            results,
            closed,
        } => {
            ensure!(
                !e2ee,
                "e2ee: polls aren't offered in end-to-end encrypted spaces yet (their words would travel in the clear)"
            );
            let p = post_row(c, post)?.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(p.space == space && !p.deleted, "no such post");
            #[allow(clippy::type_complexity)]
            let row: Option<(String, String, String, String, bool, bool, Option<i64>, String, bool)> = c
                .query_row(
                    "SELECT post, author, question, options, multi, anonymous, closes_at, results, closed
                     FROM polls WHERE id = ?1",
                    [poll],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                None => {
                    all(may("polls.create"), "you can't start polls in this space")?;
                    muted("polls.create")?;
                    all(p.author == me, "a poll goes on your own post")?;
                    ensure!(!closed, "a new poll is open");
                    c.execute(
                        "INSERT INTO polls(id, space, post, author, question, options, multi, anonymous, closes_at, results, closed, seq)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11)",
                        params![
                            poll,
                            space,
                            post,
                            me,
                            question,
                            serde_json::to_string(options)?,
                            multi,
                            anonymous,
                            closes_at,
                            enum_str(results),
                            seq
                        ],
                    )?;
                }
                Some((rp, author, q, o, m, a, ca, res, was_closed)) => {
                    ensure!(
                        rp == *post
                            && q == *question
                            && o == serde_json::to_string(options)?
                            && m == *multi
                            && a == *anonymous
                            && ca == *closes_at
                            && res == enum_str(results),
                        "a poll can only be closed once made"
                    );
                    ensure!(
                        *closed && !was_closed,
                        "only closing an open poll changes it"
                    );
                    all(
                        author == me || may("manage.posts"),
                        "only the poll's author or a moderator can close it",
                    )?;
                    c.execute("UPDATE polls SET closed = 1 WHERE id = ?1", [poll])?;
                }
            }
            out.post = Some(post.clone());
        }
        Op::PollVote { poll, choices } => {
            let (pspace, post, n, multi, anonymous, closes_at, closed): (String, String, String, bool, bool, Option<i64>, bool) = c
                .query_row(
                    "SELECT space, post, options, multi, anonymous, closes_at, closed FROM polls WHERE id = ?1",
                    [poll],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow!("no such poll"))?;
            ensure!(pspace == space, "no such poll");
            all(may("polls.vote"), "you can't vote in this space")?;
            muted("polls.vote")?;
            ensure!(
                !anonymous,
                "invalid: votes in an anonymous poll go to the host, not the log"
            );
            ensure!(!closed, "closed: that poll has closed");
            if host {
                if let Some(t) = closes_at {
                    ensure!(
                        blastfurnace_proto::now_ms() < t,
                        "closed: that poll has closed"
                    );
                }
            }
            let n = serde_json::from_str::<Vec<String>>(&n)?.len();
            ensure!(
                choices.iter().all(|c| (*c as usize) < n),
                "that poll has no such option"
            );
            ensure!(multi || choices.len() <= 1, "that poll takes one choice");
            if choices.is_empty() {
                c.execute(
                    "DELETE FROM poll_votes WHERE poll = ?1 AND account = ?2",
                    params![poll, me],
                )?;
            } else {
                c.execute(
                    "INSERT INTO poll_votes(poll, account, choices, seq) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(poll, account) DO UPDATE SET choices = excluded.choices, seq = excluded.seq",
                    params![poll, me, serde_json::to_string(choices)?, seq],
                )?;
            }
            out.post = Some(post);
        }
        Op::SignoffSet { .. } | Op::SignoffAnswer { .. } | Op::SignoffPolicySet { .. } => {
            ensure!(
                !e2ee,
                "e2ee: sign-offs aren't offered in end-to-end encrypted spaces yet (what is asked would travel in the clear)"
            );
            if matches!(ev.op, Op::SignoffSet { .. }) {
                muted("post.create")?;
            } else if matches!(ev.op, Op::SignoffAnswer { .. }) {
                muted("comment.create")?;
            }
            let author = crate::signoffs::Author {
                me,
                host,
                post: may("post.create"),
                posts: may("manage.posts"),
                space: may("manage.space"),
            };
            out.post = crate::signoffs::apply(c, seq, space, &s.id, ts, &author, &ev.op)?;
        }
        Op::TaskListSet { .. }
        | Op::TaskPlace { .. }
        | Op::HillSet { .. }
        | Op::HillMove { .. }
        | Op::GaugeSet { .. }
        | Op::GaugeMove { .. }
        | Op::GaugeRemove { .. }
        | Op::BoostAdd { .. }
        | Op::BoostRemove { .. } => {
            need(member, "you're not a member of this space")?;
            if matches!(ev.op, Op::BoostAdd { .. }) {
                chk(may("react"), "you can't boost in this space")?;
                muted("react")?;
            }
            crate::progress::apply(c, seq, space, ts, &author_of_progress(), &ev.op)?;
        }
        Op::TimeAdd {
            entry,
            person,
            task,
            post,
            started_at,
            minutes,
            day,
            note,
            from,
        } => {
            chk(can_write, "guests can't log time in this space")?;
            author_of_progress().origin(from.as_ref())?;
            if from.is_none() {
                all(
                    *started_at <= ts + MAX_FUTURE_MS && *started_at >= ts - 366 * 86_400_000,
                    "started_at must be within the last year and not in the future",
                )?;
            }
            let whose = match (person, from) {
                (Some(p), _) => p.clone(),
                (None, from) => crate::origin::whose(me, from.as_ref()),
            };
            if whose != me && from.is_none() {
                need(
                    role_of(c, space, &whose)?.is_some_and(|r| r >= Role::Agent),
                    "time is logged for members of the space, not guests",
                )?;
            }
            // '' is the space itself.
            let post = match (task, post) {
                (None, None) => String::new(),
                _ => time_post(c, space, task.as_deref(), post.as_deref())?,
            };
            type Old = (String, String, Option<String>, Option<i64>, bool);
            let old: Option<Old> = c
                .query_row(
                    "SELECT space, person, sent_by, minutes, deleted FROM time_entries WHERE id = ?1",
                    [entry],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            if let Some((es, was, sent_by, stopped, deleted)) = &old {
                ensure!(es == space, "the time entry belongs to another space");
                ensure!(!deleted, "no such time entry: it was deleted");
                ensure!(stopped.is_some(), "invalid: stop the timer first");
                all(
                    was == me || sent_by.as_deref() == Some(me) || may("manage.posts"),
                    "only whose time it is, who logged it or a moderator can change it",
                )?;
            }
            c.execute(
                "INSERT INTO time_entries(id, space, person, task, post, started_at, minutes, note, updated_at, seq,
                                          sent_by, day, origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET person = excluded.person, task = excluded.task, post = excluded.post,
                   started_at = excluded.started_at, minutes = excluded.minutes, note = excluded.note,
                   day = excluded.day, updated_at = excluded.updated_at, seq = excluded.seq",
                params![
                    entry,
                    space,
                    whose,
                    task,
                    post,
                    started_at,
                    minutes,
                    note,
                    ts,
                    seq,
                    me,
                    day,
                    crate::origin::origin_json(me, from.as_ref())
                ],
            )?;
            out.post = Some(post).filter(|p| !p.is_empty());
        }
        Op::TimeSet {
            entry,
            task,
            post,
            started_at,
            minutes,
            note,
        } => {
            all(member, "only members of the space can track time in it")?;
            // The time is the author's: it can't start in the future, nor
            // more than a year before the event.
            all(
                *started_at <= ts + MAX_FUTURE_MS && *started_at >= ts - 366 * 86_400_000,
                "started_at must be within the last year and not in the future",
            )?;
            let post = time_post(c, space, task.as_deref(), post.as_deref())?;
            let old: Option<(String, String, Option<i64>, bool)> = c
                .query_row(
                    "SELECT space, person, minutes, deleted FROM time_entries WHERE id = ?1",
                    [entry],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if let Some((es, person, was, deleted)) = &old {
                ensure!(es == space, "the time entry belongs to another space");
                ensure!(!deleted, "no such time entry: it was deleted");
                all(person == me, "only its author can change a time entry")?;
                ensure!(
                    minutes.is_some() || was.is_none(),
                    "a stopped timer can't be started again"
                );
            }
            if minutes.is_none() {
                // One running timer per person. Only the host sees every
                // space the author is in; replicas trust its order.
                let running: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM time_entries t
                       JOIN members m ON m.space = t.space AND m.account = t.person
                       WHERE t.person = ?1 AND t.minutes IS NULL AND t.deleted = 0 AND t.id != ?2)",
                    params![me, entry],
                    |r| r.get(0),
                )?;
                if host && running {
                    bail!("you already have a timer running: stop it first");
                }
            }
            c.execute(
                "INSERT INTO time_entries(id, space, person, task, post, started_at, minutes, note, updated_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET task = excluded.task, post = excluded.post,
                   started_at = excluded.started_at, minutes = excluded.minutes, note = excluded.note,
                   updated_at = excluded.updated_at, seq = excluded.seq",
                params![entry, space, me, task, post, started_at, minutes, note, ts, seq],
            )?;
            out.post = Some(post);
        }
        Op::TimeDelete { entry } => {
            let (es, person, sent_by): (String, String, Option<String>) = c
                .query_row(
                    "SELECT space, person, sent_by FROM time_entries WHERE id = ?1 AND deleted = 0",
                    [entry],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow!("no such time entry"))?;
            ensure!(es == space, "no such time entry");
            all(
                person == me || sent_by.as_deref() == Some(me) || may("manage.posts"),
                "only its author or someone with manage.posts can delete a time entry",
            )?;
            c.execute(
                "UPDATE time_entries SET deleted = 1, note = '', seq = ?2 WHERE id = ?1",
                params![entry, seq],
            )?;
        }
        Op::TaskLink {
            task,
            other,
            link,
            remove,
        } => {
            need(can_write, "you can't change tasks in this space")?;
            for t in [task, other] {
                let ts: Option<String> = c
                    .query_row("SELECT space FROM tasks WHERE id = ?1", [t], |r| r.get(0))
                    .optional()?;
                ensure!(ts.as_deref() == Some(space), "no such task in this space");
            }
            // One link between two tasks, whichever way round it was made.
            c.execute(
                "DELETE FROM task_links WHERE (task = ?1 AND other = ?2) OR (task = ?2 AND other = ?1)",
                params![task, other],
            )?;
            if !remove {
                c.execute(
                    "INSERT INTO task_links(space, task, other, kind, by, at, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![space, task, other, link, me, ts, seq],
                )?;
                if link == "duplicate" {
                    c.execute(
                        "UPDATE tasks SET status = 'cancelled', triage = 0, triage_until = NULL, updated_at = ?2, seq = ?3
                         WHERE id = ?1 AND status IN ('todo', 'doing')",
                        params![task, ts, seq],
                    )?;
                }
            }
            out.post = c
                .query_row("SELECT post FROM tasks WHERE id = ?1", [task], |r| r.get(0))
                .optional()?;
        }
        Op::ViewSet {
            view,
            name,
            filter,
            group_by,
            sort,
            removed,
        } => {
            need(can_write, "you can't change tasks in this space")?;
            ensure!(
                !e2ee,
                "e2ee: shared views aren't available in end-to-end encrypted spaces yet"
            );
            let old: Option<(String, String)> = c
                .query_row(
                    "SELECT space, by FROM task_views WHERE id = ?1",
                    [view],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((vs, by)) = &old {
                ensure!(vs == space, "no such view in this space");
                need(
                    by == me || can_manage || may("manage.space"),
                    "only its maker or a space admin changes a view",
                )?;
            }
            c.execute(
                "INSERT INTO task_views(id, space, name, filter, group_by, sort, by, at, seq, removed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, filter = excluded.filter,
                    group_by = excluded.group_by, sort = excluded.sort, at = excluded.at,
                    seq = excluded.seq, removed = excluded.removed",
                params![
                    view,
                    space,
                    name,
                    serde_json::to_string(filter)?,
                    group_by,
                    sort,
                    old.as_ref().map(|o| o.1.as_str()).unwrap_or(me),
                    ts,
                    seq,
                    removed
                ],
            )?;
            if *removed {
                c.execute("DELETE FROM task_view_follows WHERE view = ?1", [view])?;
            }
        }
        Op::TriageSet {
            on,
            rota,
            rota_days,
            rules,
        } => {
            chk(may("manage.space"), "only space admins set up triage")?;
            for a in rota
                .iter()
                .chain(rules.iter().filter_map(|r| r.owner.as_ref()))
            {
                need(
                    role_of(c, space, a)?.is_some(),
                    "the rota and rule owners must be members of the space",
                )?;
            }
            c.execute(
                "INSERT OR REPLACE INTO triage_settings(space, on_, rota, rota_days, rules, by, at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    space,
                    on,
                    serde_json::to_string(rota)?,
                    rota_days.unwrap_or(7),
                    serde_json::to_string(rules)?,
                    me,
                    ts,
                    seq
                ],
            )?;
        }
        Op::AnchoringSet {
            section,
            mode,
            note,
        } => {
            chk(
                may("manage.space"),
                "only space admins turn blockchain proofs on or off",
            )?;
            // The op isn't sealed, so its words would travel in the clear.
            ensure!(
                !e2ee || note.is_empty(),
                "e2ee: leave the note out in an end-to-end encrypted space"
            );
            c.execute(
                "INSERT INTO anchoring_switches(seq, space, section, mode, note, by, at, event)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    seq,
                    space,
                    section.map_or("", |s| s.as_str()),
                    mode.map_or("", |m| m.as_str()),
                    note,
                    me,
                    ts,
                    s.id
                ],
            )?;
        }
        Op::SprintScheduleSet {
            on,
            length_days,
            cooldown_days,
            anchor,
            time_zone,
            ahead,
        } => {
            chk(
                may("manage.space"),
                "only space admins set the sprint schedule",
            )?;
            ensure!(
                !e2ee,
                "e2ee: sprints aren't available in end-to-end encrypted spaces yet"
            );
            c.execute(
                "INSERT OR REPLACE INTO sprint_schedules(space, on_, length_days, cooldown_days, anchor, time_zone, ahead, by, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    space,
                    on,
                    length_days,
                    cooldown_days.unwrap_or(0),
                    anchor,
                    time_zone,
                    ahead.unwrap_or(1),
                    me,
                    seq
                ],
            )?;
        }
        Op::TaskRulesSet {
            close_parent,
            close_subtasks,
        } => {
            chk(may("manage.space"), "only space admins set task rules")?;
            c.execute(
                "INSERT OR REPLACE INTO task_rules(space, close_parent, close_subtasks, seq) VALUES (?1, ?2, ?3, ?4)",
                params![space, close_parent, close_subtasks, seq],
            )?;
        }
        Op::TaskTriage {
            task,
            decision,
            until,
        } => {
            need(can_write, "you can't change tasks in this space")?;
            let row: Option<(String, bool, String)> = c
                .query_row(
                    "SELECT space, triage, post FROM tasks WHERE id = ?1",
                    [task],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((ts_space, waiting, post)) = row else {
                bail!("no such task in this space");
            };
            ensure!(ts_space == *space, "no such task in this space");
            ensure!(waiting, "the task isn't waiting in triage");
            match decision.as_str() {
                "accept" => c.execute(
                    "UPDATE tasks SET triage = 0, triage_until = NULL, updated_at = ?2, seq = ?3 WHERE id = ?1",
                    params![task, ts, seq],
                )?,
                "decline" => c.execute(
                    "UPDATE tasks SET triage = 0, triage_until = NULL, status = 'cancelled', updated_at = ?2, seq = ?3
                     WHERE id = ?1",
                    params![task, ts, seq],
                )?,
                _ => c.execute(
                    "UPDATE tasks SET triage_until = ?2, updated_at = ?3, seq = ?4 WHERE id = ?1",
                    params![task, until, ts, seq],
                )?,
            };
            out.post = Some(post);
        }
        Op::ViewFollow { view, off } => {
            need(member, "you aren't in this space")?;
            let vs: Option<String> = c
                .query_row(
                    "SELECT space FROM task_views WHERE id = ?1 AND removed = 0",
                    [view],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(vs.as_deref() == Some(space), "no such view in this space");
            if *off {
                c.execute(
                    "DELETE FROM task_view_follows WHERE view = ?1 AND account = ?2",
                    params![view, me],
                )?;
            } else {
                c.execute(
                    "INSERT OR REPLACE INTO task_view_follows(view, account, seq) VALUES (?1, ?2, ?3)",
                    params![view, me, seq],
                )?;
            }
        }
    }
    let _ = (PostType::Discussion, SpaceKind::Open);
    Ok(out)
}

/// A new task in a space with triage on (`tasks.triage`): one an agent,
/// a guest or someone outside the space made waits, unless the first rule
/// that matches it decides.
fn triage_arrival(
    c: &Connection,
    space: &str,
    me: &str,
    my_role: Option<Role>,
    task: &str,
    title: &str,
    labels: &[String],
) -> Result<()> {
    let set: Option<(bool, String)> = c
        .query_row(
            "SELECT on_, rules FROM triage_settings WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((true, rules)) = set else {
        return Ok(());
    };
    let agent: bool = c
        .query_row("SELECT agent FROM accounts WHERE id = ?1", [me], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(true);
    if !agent && my_role.is_some_and(|r| r >= Role::Member) {
        return Ok(());
    }
    let rules: Vec<blastfurnace_proto::TriageRule> =
        serde_json::from_str(&rules).unwrap_or_default();
    let rule = rules.iter().find(|r| r.matches(title, labels));
    let (triage, status) = match rule.map(|r| r.decision.as_str()) {
        Some("accept") => (false, None),
        Some("decline") => (false, Some("cancelled")),
        _ => (true, None),
    };
    c.execute(
        "UPDATE tasks SET triage = ?2, status = coalesce(?3, status) WHERE id = ?1",
        params![task, triage, status],
    )?;
    if let Some(r) = rule {
        if let Some(o) = &r.owner {
            c.execute(
                "UPDATE tasks SET owner = ?2 WHERE id = ?1",
                params![task, o],
            )?;
        }
        if let Some(p) = r.priority {
            c.execute(
                "UPDATE tasks SET priority = ?2 WHERE id = ?1",
                params![task, p],
            )?;
        }
    }
    Ok(())
}

/// A space's subtask rules (`tasks.subtask_rules`) after a task changes:
/// a parent whose subtasks are all closed, at least one done, is done;
/// a parent that closes closes its open subtasks the same way.
fn subtask_rules(c: &Connection, space: &str, task: &str, ts: i64, seq: i64) -> Result<()> {
    let rules: Option<(bool, bool)> = c
        .query_row(
            "SELECT close_parent, close_subtasks FROM task_rules WHERE space = ?1",
            [space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((close_parent, close_subtasks)) = rules else {
        return Ok(());
    };
    let (status, parent): (String, Option<String>) = c.query_row(
        "SELECT status, parent FROM tasks WHERE id = ?1",
        [task],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if close_subtasks && matches!(status.as_str(), "done" | "cancelled") {
        // Down the tree, a few levels at most.
        let mut level = vec![task.to_string()];
        for _ in 0..5 {
            let mut next = vec![];
            for p in &level {
                let mut q = c.prepare(
                    "SELECT id FROM tasks WHERE parent = ?1 AND space = ?2 AND status IN ('todo', 'doing')",
                )?;
                let kids: Vec<String> = q
                    .query_map(params![p, space], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                next.extend(kids);
            }
            for k in &next {
                c.execute(
                    "UPDATE tasks SET status = ?2, triage = 0, updated_at = ?3, seq = ?4 WHERE id = ?1",
                    params![k, status, ts, seq],
                )?;
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
    }
    if close_parent && status == "done" {
        let mut child = parent;
        for _ in 0..5 {
            let Some(p) = child else { break };
            let (open, done): (i64, i64) = c.query_row(
                "SELECT count(*) FILTER (WHERE status IN ('todo', 'doing')), count(*) FILTER (WHERE status = 'done')
                 FROM tasks WHERE parent = ?1 AND space = ?2",
                params![p, space],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if open > 0 || done == 0 {
                break;
            }
            let changed = c.execute(
                "UPDATE tasks SET status = 'done', updated_at = ?2, seq = ?3
                 WHERE id = ?1 AND space = ?4 AND status IN ('todo', 'doing')",
                params![p, ts, seq, space],
            )?;
            if changed == 0 {
                break;
            }
            child = c
                .query_row("SELECT parent FROM tasks WHERE id = ?1", [&p], |r| r.get(0))
                .optional()?
                .flatten();
        }
    }
    Ok(())
}

/// System and run-result comments come from agents and integrations.
/// Applies the scheduling half of a `task_set`: start, milestone and
/// dependencies. Fields the op leaves out keep their values. Dependencies
/// must be tasks in the same space and may not make a loop.
#[allow(clippy::too_many_arguments)]
fn set_task_plan(
    c: &Connection,
    task: &str,
    space: &str,
    due: Option<i64>,
    start: Option<i64>,
    milestone: Option<bool>,
    depends_on: Option<&[TaskDep]>,
    clear: &[String],
) -> Result<()> {
    let (old_start, old_milestone): (Option<i64>, bool) = c.query_row(
        "SELECT start, milestone FROM tasks WHERE id = ?1",
        [task],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let milestone = milestone.unwrap_or(old_milestone);
    let mut start = if clear.iter().any(|f| f == "start") {
        None
    } else {
        start.or(old_start)
    };
    // A milestone has no length: it sits on its due date.
    if milestone {
        start = None;
    }
    if let (Some(st), Some(d)) = (start, due) {
        ensure!(st <= d, "a task can't start after it's due");
    }
    c.execute(
        "UPDATE tasks SET start = ?2, milestone = ?3 WHERE id = ?1",
        params![task, start, milestone],
    )?;
    let Some(deps) = depends_on else {
        return Ok(());
    };
    for d in deps {
        let ds: Option<String> = c
            .query_row("SELECT space FROM tasks WHERE id = ?1", [&d.task], |r| {
                r.get(0)
            })
            .optional()?;
        ensure!(
            ds.as_deref() == Some(space),
            "a task can only wait for tasks in the same space"
        );
        // Walk what the dependency itself waits for: reaching this task
        // would make a loop.
        let loops: bool = c.query_row(
            "WITH RECURSIVE up(t) AS (
                 SELECT ?1
                 UNION SELECT d.depends_on FROM task_deps d JOIN up ON d.task = up.t AND d.task != ?2
             )
             SELECT EXISTS(SELECT 1 FROM up WHERE t = ?2)",
            params![d.task, task],
            |r| r.get(0),
        )?;
        ensure!(!loops, "that dependency would make a loop");
    }
    c.execute("DELETE FROM task_deps WHERE task = ?1", [task])?;
    for d in deps {
        c.execute(
            "INSERT INTO task_deps(task, depends_on, lag_days) VALUES (?1, ?2, ?3)",
            params![task, d.task, d.lag_days],
        )?;
    }
    Ok(())
}

fn host_or_system_ok(kind: &CommentKind, role: Option<Role>) -> bool {
    match kind {
        CommentKind::System | CommentKind::RunResult => matches!(
            role,
            Some(Role::Agent) | Some(Role::Owner) | Some(Role::Admin)
        ),
        _ => true,
    }
}

/// A replica took entries redacted on the strength of this delete (before
/// it arrived): now that it is here, in log order, its author must have been
/// allowed to make it, or the host vouched for redactions nobody could make.
fn backs_redactions(c: &Connection, delete: &str, allowed: bool) -> Result<()> {
    if allowed {
        return Ok(());
    }
    let backs: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE redacted_by = ?1)",
        [delete],
        |r| r.get(0),
    )?;
    ensure!(
        !backs,
        "forbidden: a delete by someone who may not delete it backs redacted entries"
    );
    Ok(())
}

/// After [`erase`]: what was opened of redacted entries goes too. A delete
/// may have redacted them just now, or before (a post's delete after one of
/// its comment's).
fn erased(c: &Connection) -> Result<()> {
    c.execute(
        "DELETE FROM opened WHERE EXISTS (SELECT 1 FROM events e WHERE e.id = opened.id AND e.redacted = 1)",
        [],
    )?;
    Ok(())
}

/// Remove every trace of a deleted item's content: search, mentions,
/// earlier versions and reactions. `by` is the delete's event id. Only
/// entries of the delete's own space: an id is the author's choice, so
/// another space could have named one of its things the same. Each part
/// looks its entries up in an index (schema 21).
fn erase(c: &Connection, space: &str, id: &str, by: &str) -> Result<()> {
    // The log keeps the event's structure but not its words (spec §4.6),
    // and notes which delete redacted it, so replicas can check that.
    for entries in [
        "kind IN ('post_create', 'post_edit') AND json_extract(json, '$.event.op.post') = ?1",
        "kind IN ('comment_create', 'comment_edit') AND json_extract(json, '$.event.op.comment') = ?1",
    ] {
        c.execute(
            &format!(
                "UPDATE events SET redacted = 1, redacted_by = coalesce(redacted_by, ?2),
                     json = json_remove(
                         json_replace(json, '$.event.op.body', ?3, '$.event.op.title', ?3),
                         '$.event.op.card', '$.event.e2ee')
                 WHERE {entries} AND space = ?4"
            ),
            params![id, by, REDACTED, space],
        )?;
    }
    // A file's name is words too; the file itself goes from the host when
    // nothing else holds it.
    c.execute(
        "UPDATE events SET redacted = 1, redacted_by = coalesce(redacted_by, ?2),
             json = json_replace(json, '$.event.op.file.name', ?3)
         WHERE kind = 'attach' AND json_extract(json, '$.event.op.target') = ?1 AND space = ?4",
        params![id, by, REDACTED, space],
    )?;
    fts_drop(c, id)?;
    c.execute("DELETE FROM mentions WHERE source = ?1", [id])?;
    c.execute("DELETE FROM versions WHERE target = ?1", [id])?;
    c.execute("DELETE FROM reactions WHERE target = ?1", [id])?;
    // A boost's words stay in the log only with what they were about.
    c.execute(
        "UPDATE events SET redacted = 1, redacted_by = coalesce(redacted_by, ?2),
             json = json_remove(json_replace(json, '$.event.op.text', ?3), '$.event.e2ee')
         WHERE kind = 'boost_add' AND json_extract(json, '$.event.op.target') = ?1 AND space = ?4",
        params![id, by, REDACTED, space],
    )?;
    c.execute("DELETE FROM boosts WHERE target = ?1", [id])?;
    Ok(())
}

/// The post time goes on: the task's, or the one named.
fn time_post(
    c: &Connection,
    space: &str,
    task: Option<&str>,
    post: Option<&str>,
) -> Result<String> {
    if let Some(t) = task {
        let (tspace, tpost): (String, String) = c
            .query_row("SELECT space, post FROM tasks WHERE id = ?1", [t], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or_else(|| anyhow!("no such task"))?;
        ensure!(tspace == space, "no such task");
        ensure!(
            post.is_none_or(|p| p == tpost),
            "the task is on another post"
        );
        return Ok(tpost);
    }
    let p = post.unwrap_or_default();
    let pr = post_row(c, p)?.ok_or_else(|| anyhow!("no such post"))?;
    ensure!(pr.space == space && !pr.deleted, "no such post");
    Ok(p.to_string())
}
