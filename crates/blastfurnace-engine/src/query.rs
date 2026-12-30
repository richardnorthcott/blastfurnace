// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Reading: feeds, trees, lanes, tasks and search, all seen by one viewer.
//!
//! Ranking runs here, on the device, so it works the same for encrypted
//! spaces and nothing about reading habits leaves the machine.

use crate::Store;
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::noise::{Item, Signal, Source};
use blastfurnace_proto::text::{self, CodeBlock, DiffLine};
use blastfurnace_proto::{AccountInfo, PostType};
use rusqlite::{params, OptionalExtension, Row};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Person {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub agent: bool,
    /// `{url, hash}` of the account's picture (feature `avatars`); absent
    /// without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Avatar>,
}

/// Where a person's picture is: `url` is relative to the server, and
/// `hash` (the SHA-256 of the bytes) names it everywhere.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Avatar {
    pub url: String,
    pub hash: String,
}

impl Avatar {
    pub fn of(hash: Option<String>) -> Option<Avatar> {
        hash.filter(|h| blastfurnace_proto::avatar::valid_hash(h))
            .map(|hash| Avatar {
                url: blastfurnace_proto::avatar::url(&hash),
                hash,
            })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SpaceSummary {
    pub id: String,
    pub name: String,
    pub topic: String,
    pub kind: String,
    pub project: bool,
    pub archived: bool,
    pub role: Option<String>,
    pub members: i64,
    pub unread_posts: i64,
    pub open_tasks: i64,
    /// End-to-end encrypted (feature `e2ee`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub e2ee: bool,
    /// Muted by the viewer (meta `mutes`, kept by the app; feature `mute`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
}

/// What the viewer muted (meta `mutes`, a JSON list the app keeps from the
/// server: `[{target, kind: "space" | "post", until, mentions}]`). A muted
/// space or post raises nothing in Needs you, Following or the rest, except
/// direct mentions of you when `mentions` is true; ended mutes don't count.
#[derive(Debug, Clone, Default)]
pub struct Mutes {
    /// Target → whether direct mentions still come through.
    pub on: HashMap<String, bool>,
}

impl Mutes {
    /// `None` when nothing mutes the post; else whether mentions of you pass.
    pub fn of(&self, space: &str, post: &str) -> Option<bool> {
        match (self.on.get(space), self.on.get(post)) {
            (None, None) => None,
            (a, b) => Some(a.copied().unwrap_or(true) && b.copied().unwrap_or(true)),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Member {
    pub person: Person,
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReactionSum {
    pub emoji: String,
    pub count: i64,
    pub mine: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bump {
    /// reply | run | answer | branch
    pub kind: String,
    pub who: Person,
    pub comment: Option<String>,
    /// The bump answers something the viewer wrote.
    pub to_you: bool,
    /// When the viewer's comment that was answered was written.
    pub your_comment_at: Option<i64>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommentPreview {
    pub id: String,
    pub author: Person,
    pub preview: String,
    pub depth: i64,
    pub created_at: i64,
    /// `{kind, name}` when a connector, integration or space hook wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostCard {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub author: Person,
    /// `{kind: connector | integration | space_hook, name}` when the device
    /// that signed the post is one the server signs for; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<serde_json::Value>,
    pub title: String,
    pub preview: String,
    pub post_type: String,
    pub state: String,
    pub created_at: i64,
    pub activity_at: i64,
    pub activity_seq: i64,
    pub bump: Option<Bump>,
    pub comment_count: i64,
    pub unread: bool,
    pub unread_comments: i64,
    pub latest: Vec<CommentPreview>,
    pub reactions: Vec<ReactionSum>,
    /// What people said of it in a few words (feature `boosts`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boosts: Vec<crate::Boost>,
    pub open_tasks: i64,
    pub active_runs: i64,
    pub branched_from: Option<String>,
    pub followed: bool,
    pub deleted: bool,
    pub heat: crate::Heat,
    /// A server-driven card (feature `cards`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<serde_json::Value>,
    /// `{hide?: true, fold?: agent_progress|bot|reaction}` under the
    /// viewer's noise settings (feature `noise`); absent when it shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise: Option<blastfurnace_proto::noise::Mark>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Block {
    #[serde(flatten)]
    pub block: CodeBlock,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_lines: Option<Vec<DiffLine>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommentNode {
    pub id: String,
    pub parent: Option<String>,
    pub path: String,
    /// Depth relative to the post (or to the focused comment).
    pub depth: i64,
    pub author: Person,
    /// As [`PostCard::via`], for the comment's signing device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<serde_json::Value>,
    pub body: String,
    pub kind: String,
    pub anchor: Option<serde_json::Value>,
    pub created_at: i64,
    pub edited_at: Option<i64>,
    pub deleted: bool,
    pub moved_to: Option<String>,
    pub copied_from: Option<String>,
    pub unread: bool,
    pub reactions: Vec<ReactionSum>,
    /// What people said of it in a few words (feature `boosts`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boosts: Vec<crate::Boost>,
    pub blocks: Vec<Block>,
    /// Replies below the depth limit, opened as a focused view.
    pub hidden_replies: i64,
    pub replies: i64,
    /// A server-driven card (feature `cards`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskRow {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub post: String,
    pub post_title: String,
    pub comment: Option<String>,
    pub title: String,
    pub owner: Option<Person>,
    pub due: Option<i64>,
    pub status: String,
    pub priority: i64,
    pub labels: Vec<String>,
    pub created_by: Person,
    pub updated_at: i64,
    /// When work starts (ms); milestones have none (`tasks.dependencies`).
    pub start: Option<i64>,
    pub milestone: bool,
    /// The tasks this one waits for (finish-to-start).
    pub depends_on: Vec<crate::plan::DepRow>,
    /// Goals it counts toward, directly or through its post (`goals`).
    pub goals: Vec<String>,
    /// How long the work should take, in minutes (`workload`).
    pub estimate_minutes: Option<i64>,
    /// Who the task is assigned to: its owner, as a list (`workload`).
    pub assignees: Vec<Person>,
    /// Sprint, fields, epic and repeat (`sprints`, `fields`, `epics`,
    /// `recurring`).
    #[serde(flatten)]
    pub work: crate::projects::TaskWorkRow,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRow {
    pub id: String,
    pub post: String,
    pub agent: Person,
    pub state: String,
    pub steps: serde_json::Value,
    pub summary: Option<String>,
    pub request_comment: Option<String>,
    pub result_comment: Option<String>,
    pub requested_by: Person,
    pub updated_at: i64,
    /// The node it's placed on, if any.
    pub node: Option<String>,
    /// The commission it's in (feature `commissions`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commission: Option<crate::CommissionRef>,
    /// The sandbox it works in, and what it left (feature `sandboxes`).
    #[serde(flatten)]
    pub work: crate::RunWork,
    /// It hasn't started, and waits because its commission is stopped.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// Started by automatic routing (feature `routing`): @furnace queued it
    /// on someone else's message that tagged nobody.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub routed: bool,
}

/// A machine offering to run agents in a space.
#[derive(Debug, Clone, Serialize)]
pub struct NodeRow {
    pub space: String,
    pub device: String,
    pub account: Person,
    pub name: String,
    pub runners: Vec<String>,
    pub accepting: bool,
    pub updated_at: i64,
    /// Runs placed on it that haven't finished.
    pub active_runs: i64,
    /// How it can keep runs apart (feature `isolation`).
    pub isolation: Vec<blastfurnace_proto::policy::Offer>,
    /// Whether its owner can open terminals on it (feature `terminals`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminals: Option<blastfurnace_proto::TerminalOffer>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BranchLink {
    pub comment: String,
    pub post: String,
    pub title: String,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostDetail {
    pub card: PostCard,
    pub body: String,
    pub blocks: Vec<Block>,
    pub answer: Option<String>,
    pub edited_at: Option<i64>,
    pub versions: i64,
    pub no_bump: bool,
    /// When showing one branch: its ancestors, outermost first.
    pub breadcrumb: Vec<CommentPreview>,
    pub focus: Option<String>,
    pub comments: Vec<CommentNode>,
    pub branches: Vec<BranchLink>,
    pub branched_from_title: Option<String>,
    pub tasks: Vec<TaskRow>,
    pub runs: Vec<RunRow>,
    pub seen_seq: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LaneItem {
    pub card: PostCard,
    pub reasons: Vec<String>,
    pub score: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpaceDigest {
    pub space: String,
    pub name: String,
    pub unread_posts: i64,
    pub posts: Vec<PostCard>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Lanes {
    pub needs_you: Vec<LaneItem>,
    pub agent_reports: Vec<LaneItem>,
    pub following: Vec<LaneItem>,
    pub everything_else: Vec<SpaceDigest>,
    pub my_tasks: Vec<TaskRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub post: String,
    pub post_title: String,
    pub space: String,
    pub space_name: String,
    pub target: String,
    pub kind: String,
    pub snippet: String,
    pub author: Person,
    /// As [`PostCard::via`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<serde_json::Value>,
    pub at: i64,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct FeedQuery {
    pub space: Option<String>,
    pub limit: Option<i64>,
    /// Only posts with activity before this seq (paging).
    pub before: Option<i64>,
    #[serde(default)]
    pub unread_only: bool,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct TaskQuery {
    pub space: Option<String>,
    pub owner: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub include_closed: bool,
}

/// The meta key holding the directory's `via` marks: a JSON object from
/// device id to `{kind, name}`.
pub const DEVICE_VIA_KEY: &str = "device_via";

/// The devices the server signs for (connectors, integrations, space
/// hooks), loaded once per read and used to mark what they wrote.
pub struct Via {
    devices: HashMap<String, serde_json::Value>,
    /// Accounts owning one of those devices: only their rows are looked up.
    accounts: HashSet<String>,
}

impl Via {
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// The mark for a device, if it's one the server signs for.
    pub fn of_device(&self, device: &str) -> Option<serde_json::Value> {
        self.devices.get(device).cloned()
    }

    /// Whether anything `account` wrote could carry a mark.
    pub fn may_mark(&self, account: &str) -> bool {
        self.accounts.contains(account)
    }
}

fn blocks_of(body: &str) -> Vec<Block> {
    text::code_blocks(body)
        .into_iter()
        .map(|b| {
            let diff_lines = b.diff.then(|| text::parse_diff(&b.code));
            Block {
                block: b,
                diff_lines,
            }
        })
        .collect()
}

const CARD_COLS: &str = "p.id, p.space, s.name, p.author, p.title, p.body, p.post_type, p.state, p.created_at,
    p.activity_at, p.activity_seq, p.bump_kind, p.bump_author, p.bump_comment, p.comment_count, p.seq,
    p.branched_from_post, p.deleted";

struct RawCard {
    id: String,
    space: String,
    space_name: String,
    author: String,
    title: String,
    body: String,
    post_type: String,
    state: String,
    created_at: i64,
    activity_at: i64,
    activity_seq: i64,
    bump_kind: Option<String>,
    bump_author: Option<String>,
    bump_comment: Option<String>,
    comment_count: i64,
    seq: i64,
    branched_from: Option<String>,
    deleted: bool,
}

fn raw_card(r: &Row<'_>) -> rusqlite::Result<RawCard> {
    Ok(RawCard {
        id: r.get(0)?,
        space: r.get(1)?,
        space_name: r.get(2)?,
        author: r.get(3)?,
        title: r.get(4)?,
        body: r.get(5)?,
        post_type: r.get(6)?,
        state: r.get(7)?,
        created_at: r.get(8)?,
        activity_at: r.get(9)?,
        activity_seq: r.get(10)?,
        bump_kind: r.get(11)?,
        bump_author: r.get(12)?,
        bump_comment: r.get(13)?,
        comment_count: r.get(14)?,
        seq: r.get(15)?,
        branched_from: r.get(16)?,
        deleted: r.get(17)?,
    })
}

/// What a server admin who hid their account is called (feature
/// `accounts.hidden`).
pub const HIDDEN_NAME: &str = "Server admin";

/// The most characters of a direct message's name.
pub const DM_NAME_MAX: usize = 100;

impl Store {
    /// Records the `via` marks from a directory's devices (each with an
    /// optional `via: {kind, name}`); writes only when they changed. A
    /// device id is never reused, so a mark stays once seen: what a token
    /// or hook wrote keeps it after the token or hook is deleted.
    pub fn set_device_via(&self, devices: &[serde_json::Value]) -> Result<()> {
        let old = self.meta_get(DEVICE_VIA_KEY)?;
        let mut m: serde_json::Map<String, serde_json::Value> = old
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or_default();
        for d in devices {
            if let (Some(id), Some(v)) = (d["id"].as_str(), d.get("via")) {
                if v.is_object() {
                    m.insert(id.to_string(), v.clone());
                }
            }
        }
        let v = serde_json::Value::Object(m).to_string();
        if old.as_deref() != Some(v.as_str()) {
            self.meta_set(DEVICE_VIA_KEY, &v)?;
        }
        Ok(())
    }

    /// The `via` marks, for one read.
    pub fn via(&self) -> Result<Via> {
        let devices: HashMap<String, serde_json::Value> = self
            .meta_get(DEVICE_VIA_KEY)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        let mut accounts = HashSet::new();
        for d in devices.keys() {
            if let Some(dev) = self.device(d)? {
                accounts.insert(dev.account);
            }
        }
        Ok(Via { devices, accounts })
    }

    /// The device that signed the event at `seq`.
    fn device_at(&self, seq: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT json_extract(json, '$.event.device') FROM events WHERE seq = ?1",
            )?
            .query_row([seq], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten())
    }

    /// The mark for what `author` wrote in the event at `seq`.
    pub fn via_at(&self, via: &Via, author: &str, seq: i64) -> Result<Option<serde_json::Value>> {
        if via.is_empty() || !via.may_mark(author) {
            return Ok(None);
        }
        Ok(self.device_at(seq)?.and_then(|d| via.of_device(&d)))
    }

    /// Marks for a post's comments, by comment id, in one query. A comment
    /// copied by a branch keeps its original's mark.
    fn comment_vias(&self, via: &Via, post: &str) -> Result<HashMap<String, serde_json::Value>> {
        let mut out = HashMap::new();
        if via.is_empty() {
            return Ok(out);
        }
        let mut st = self.conn.prepare_cached(
            "SELECT c.id, c.author, json_extract(e.json, '$.event.device') FROM comments c
             JOIN events e ON e.seq = coalesce((SELECT o.seq FROM comments o WHERE o.id = c.copied_from), c.seq)
             WHERE c.post = ?1",
        )?;
        let rows = st.query_map([post], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        for row in rows {
            let (id, author, device) = row?;
            if !via.may_mark(&author) {
                continue;
            }
            if let Some(v) = device.and_then(|d| via.of_device(&d)) {
                out.insert(id, v);
            }
        }
        Ok(out)
    }

    pub fn person(&self, id: &str) -> Result<Person> {
        Ok(match self.account(id)? {
            Some(AccountInfo {
                id,
                handle,
                name,
                agent,
                avatar,
            }) => Person {
                id,
                handle,
                name,
                agent,
                avatar: Avatar::of(avatar),
            },
            // `name:` and a name is someone from another tool with no
            // account here (see `progress.rs`).
            None => Person {
                id: id.to_string(),
                handle: id.to_string(),
                name: id.strip_prefix("name:").unwrap_or(id).to_string(),
                agent: false,
                avatar: None,
            },
        })
    }

    fn handle_of(&self, id: &str) -> Result<String> {
        Ok(self.account(id)?.map(|a| a.handle).unwrap_or_default())
    }

    pub fn role(&self, space: &str, account: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT role FROM members WHERE space = ?1 AND account = ?2",
                params![space, account],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn require_member(&self, space: &str, viewer: &str) -> Result<()> {
        ensure!(self.role(space, viewer)?.is_some(), "not found");
        Ok(())
    }

    pub fn seen_seq(&self, viewer: &str, post: &str) -> Result<i64> {
        Ok(self
            .conn
            .query_row(
                "SELECT seen_seq FROM readstate WHERE account = ?1 AND post = ?2",
                params![viewer, post],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    fn reactions(&self, viewer: &str, target: &str) -> Result<Vec<ReactionSum>> {
        let mut st = self.conn.prepare_cached(
            "SELECT emoji, count(*), sum(account = ?2) FROM reactions WHERE target = ?1 GROUP BY emoji ORDER BY min(rowid)",
        )?;
        let rows = st.query_map(params![target, viewer], |r| {
            Ok(ReactionSum {
                emoji: r.get(0)?,
                count: r.get(1)?,
                mine: r.get::<_, i64>(2)? > 0,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn card(&self, viewer: &str, raw: RawCard, via: &Via) -> Result<PostCard> {
        let seen = self.seen_seq(viewer, &raw.id)?;
        let followed: Option<bool> = self
            .conn
            .query_row(
                "SELECT followed FROM readstate WHERE account = ?1 AND post = ?2",
                params![viewer, raw.id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let participant: bool = self.conn.query_row(
            "SELECT count(*) FROM participants WHERE post = ?1 AND account = ?2",
            params![raw.id, viewer],
            |r| r.get::<_, i64>(0),
        )? > 0;
        let unread_comments: i64 = self.conn.query_row(
            "SELECT count(*) FROM comments WHERE post = ?1 AND seq > ?2 AND author != ?3 AND deleted = 0
               AND NOT (kind = 'system' AND coalesce(card, '') LIKE '%client_approval%')",
            params![raw.id, seen, viewer],
            |r| r.get(0),
        )?;
        let mut latest = Vec::new();
        {
            let mut st = self.conn.prepare_cached(
                "SELECT id, author, body, depth, created_at, seq FROM comments WHERE post = ?1 AND deleted = 0
                 ORDER BY seq DESC LIMIT 2",
            )?;
            type Latest = (String, String, String, i64, i64, i64);
            let rows: Vec<Latest> = st
                .query_map([&raw.id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?
                .collect::<Result<_, _>>()?;
            for (id, author, body, depth, created_at, cseq) in rows.into_iter().rev() {
                latest.push(CommentPreview {
                    via: self.via_at(via, &author, cseq)?,
                    id,
                    author: self.person(&author)?,
                    preview: text::preview(&body, 200),
                    depth,
                    created_at,
                });
            }
        }
        let bump = match (&raw.bump_kind, &raw.bump_author) {
            (Some(kind), Some(who))
                if kind != "new" && raw.activity_seq != raw.seq || kind == "branch" =>
            {
                let who_p = self.person(who)?;
                let (to_you, your_at) = match (&raw.bump_comment, kind.as_str()) {
                    (Some(cid), "reply") => {
                        let parent: Option<(String, i64)> = self
                            .conn
                            .query_row(
                                "SELECT p.author, p.created_at FROM comments c JOIN comments p ON p.id = c.parent
                                 WHERE c.id = ?1",
                                [cid],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        match parent {
                            Some((a, at)) if a == viewer && who != viewer => (true, Some(at)),
                            None if raw.author == viewer && who != viewer => (true, None),
                            _ => (false, None),
                        }
                    }
                    _ => (false, None),
                };
                let name = if who == viewer {
                    "You".to_string()
                } else {
                    who_p.name.clone()
                };
                let text = match kind.as_str() {
                    "reply" if to_you && your_at.is_some() => {
                        format!("{name} replied to your comment")
                    }
                    "reply" if to_you => format!("{name} replied to your post"),
                    "reply" => format!("{name} replied"),
                    "run" => format!("{name} reported back"),
                    "answer" => format!("{name} marked an answer"),
                    "branch" => "Branched from another post".to_string(),
                    other => other.to_string(),
                };
                Some(Bump {
                    kind: kind.clone(),
                    who: who_p,
                    comment: raw.bump_comment.clone(),
                    to_you,
                    your_comment_at: your_at,
                    text,
                })
            }
            _ => None,
        };
        let open_tasks: i64 = self.conn.query_row(
            "SELECT count(*) FROM tasks WHERE post = ?1 AND status IN ('todo', 'doing')",
            [&raw.id],
            |r| r.get(0),
        )?;
        let active_runs: i64 = self.conn.query_row(
            "SELECT count(*) FROM runs WHERE post = ?1 AND state IN ('queued', 'running', 'needs_approval')",
            [&raw.id],
            |r| r.get(0),
        )?;
        let card: Option<String> = self
            .conn
            .query_row("SELECT card FROM posts WHERE id = ?1", [&raw.id], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        Ok(PostCard {
            noise: None,
            card: card.and_then(|c| serde_json::from_str(&c).ok()),
            via: self.via_at(via, &raw.author, raw.seq)?,
            author: self.person(&raw.author)?,
            preview: text::preview(&raw.body, 280),
            unread: raw.activity_seq > seen
                && !(raw.author == viewer && raw.activity_seq == raw.seq),
            unread_comments,
            latest,
            reactions: self.reactions(viewer, &raw.id)?,
            boosts: self.boosts_on(viewer, &raw.id)?,
            heat: self.heat(&raw.id, blastfurnace_proto::now_ms())?,
            open_tasks,
            active_runs,
            followed: followed.unwrap_or(participant),
            bump,
            id: raw.id,
            space: raw.space,
            space_name: raw.space_name,
            title: raw.title,
            post_type: raw.post_type,
            state: raw.state,
            created_at: raw.created_at,
            activity_at: raw.activity_at,
            activity_seq: raw.activity_seq,
            comment_count: raw.comment_count,
            branched_from: raw.branched_from,
            deleted: raw.deleted,
        })
    }

    pub fn spaces(&self, viewer: &str) -> Result<Vec<SpaceSummary>> {
        let mut st = self.conn.prepare(
            "SELECT s.id, s.name, s.topic, s.kind, s.project, s.archived, m.role,
                    (SELECT count(*) FROM members WHERE space = s.id),
                    (SELECT count(*) FROM posts p LEFT JOIN readstate r ON r.post = p.id AND r.account = ?1
                      WHERE p.space = s.id AND p.deleted = 0 AND p.activity_seq > coalesce(r.seen_seq, 0)
                        AND NOT (p.author = ?1 AND p.activity_seq = p.seq)),
                    (SELECT count(*) FROM tasks WHERE space = s.id AND status IN ('todo', 'doing')),
                    s.e2ee
             FROM spaces s JOIN members m ON m.space = s.id AND m.account = ?1
             ORDER BY s.archived, s.kind = 'dm', lower(s.name)",
        )?;
        let rows = st.query_map([viewer], |r| {
            Ok(SpaceSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                topic: r.get(2)?,
                kind: r.get(3)?,
                project: r.get(4)?,
                archived: r.get(5)?,
                role: r.get(6)?,
                members: r.get(7)?,
                unread_posts: r.get(8)?,
                open_tasks: r.get(9)?,
                e2ee: r.get(10)?,
                muted: false,
            })
        })?;
        let mutes = self.mutes()?;
        let mut out: Vec<SpaceSummary> = rows.collect::<Result<_, _>>()?;
        for sp in &mut out {
            sp.muted = mutes.on.contains_key(&sp.id);
        }
        Ok(out)
    }

    /// The viewer's mutes in force now (see [`Mutes`]).
    pub fn mutes(&self) -> Result<Mutes> {
        let now = blastfurnace_proto::now_ms();
        let raw = self.meta_get("mutes")?.unwrap_or_default();
        let list: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap_or_default();
        let mut m = Mutes::default();
        for v in list {
            let Some(t) = v["target"].as_str() else {
                continue;
            };
            if v["until"].as_i64().is_some_and(|u| u <= now) {
                continue;
            }
            m.on.insert(t.to_string(), v["mentions"].as_bool().unwrap_or(true));
        }
        Ok(m)
    }

    /// Open spaces the viewer could join (host only knows these).
    pub fn joinable_spaces(&self, viewer: &str) -> Result<Vec<SpaceSummary>> {
        let mut st = self.conn.prepare(
            "SELECT s.id, s.name, s.topic, s.kind, s.project, s.archived, (SELECT count(*) FROM members WHERE space = s.id), s.e2ee
             FROM spaces s WHERE s.kind = 'open' AND s.archived = 0
               AND NOT EXISTS (SELECT 1 FROM members WHERE space = s.id AND account = ?1)
             ORDER BY lower(s.name)",
        )?;
        let rows = st.query_map([viewer], |r| {
            Ok(SpaceSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                topic: r.get(2)?,
                kind: r.get(3)?,
                project: r.get(4)?,
                archived: r.get(5)?,
                role: None,
                members: r.get(6)?,
                unread_posts: 0,
                open_tasks: 0,
                e2ee: r.get(7)?,
                muted: false,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn members(&self, viewer: &str, space: &str) -> Result<Vec<Member>> {
        self.require_member(space, viewer)?;
        let mut st = self
            .conn
            .prepare("SELECT account, role FROM members WHERE space = ?1 ORDER BY seq")?;
        let rows: Vec<(String, String)> = st
            .query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(|(a, role)| {
                Ok(Member {
                    person: self.person(&a)?,
                    role,
                })
            })
            .collect()
    }

    /// The members of a space without the accounts in `hidden` (feature
    /// `accounts.hidden`), and how many of those are in it. A direct message
    /// and an encrypted space list everyone.
    pub fn listed_members(
        &self,
        viewer: &str,
        space: &str,
        hidden: &[String],
    ) -> Result<(Vec<Member>, usize)> {
        let mut all = self.members(viewer, space)?;
        let n = all.len();
        let whole: bool = self.conn.query_row(
            "SELECT kind = 'dm' OR e2ee FROM spaces WHERE id = ?1",
            [space],
            |r| r.get(0),
        )?;
        if !whole {
            all.retain(|m| m.person.id == viewer || !hidden.contains(&m.person.id));
        }
        let unlisted = n - all.len();
        Ok((all, unlisted))
    }

    /// A direct message is named after the people its maker wrote to, and
    /// that name is in its first event. Names it again by what those people
    /// are called now where one of them is in `hidden`, or was
    /// ([`HIDDEN_NAME`]): the stand-in's name while they hide, their own
    /// afterwards. A name someone chose for a group stays.
    pub fn rename_direct_messages(&self, hidden: &[String]) -> Result<()> {
        let dms: Vec<(String, String)> = self
            .conn
            .prepare("SELECT id, name FROM spaces WHERE kind = 'dm'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, was) in dms {
            let to: Vec<(String, String)> = self
                .conn
                .prepare(
                    "SELECT a.id, a.name FROM members m JOIN accounts a ON a.id = m.account
                     JOIN spaces s ON s.id = m.space
                     WHERE m.space = ?1 AND m.account != s.created_by",
                )?
                .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let given = to.len() < 2
                || was.split(", ").count() == to.len()
                || was.chars().count() >= DM_NAME_MAX;
            let concerns = to.iter().any(|(a, _)| hidden.contains(a)) || was.contains(HIDDEN_NAME);
            if to.is_empty() || !given || !concerns {
                continue;
            }
            let mut names: Vec<String> = to.into_iter().map(|(_, n)| n).collect();
            names.sort();
            let name: String = names.join(", ").chars().take(DM_NAME_MAX).collect();
            if name != was {
                self.conn.execute(
                    "UPDATE spaces SET name = ?2 WHERE id = ?1",
                    params![id, name],
                )?;
            }
        }
        Ok(())
    }

    pub fn feed(&self, viewer: &str, q: &FeedQuery) -> Result<Vec<PostCard>> {
        if let Some(s) = &q.space {
            self.require_member(s, viewer)?;
        }
        let sql = format!(
            "SELECT {CARD_COLS} FROM posts p JOIN spaces s ON s.id = p.space
             JOIN members m ON m.space = p.space AND m.account = ?1
             LEFT JOIN readstate r ON r.post = p.id AND r.account = ?1
             WHERE p.deleted = 0 AND (?2 IS NULL OR p.space = ?2) AND (?3 IS NULL OR p.activity_seq < ?3)
               AND (?4 = 0 OR p.activity_seq > coalesce(r.seen_seq, 0))
               AND (r.snoozed_until IS NULL OR r.snoozed_until < ?6)
             ORDER BY p.activity_seq DESC LIMIT ?5"
        );
        let mut st = self.conn.prepare(&sql)?;
        let raws: Vec<RawCard> = st
            .query_map(
                params![
                    viewer,
                    q.space,
                    q.before,
                    q.unread_only,
                    q.limit.unwrap_or(50).clamp(1, 500),
                    blastfurnace_proto::now_ms()
                ],
                raw_card,
            )?
            .collect::<Result<_, _>>()?;
        let via = self.via()?;
        let noise = self.noise()?;
        // What Needs you or agent reports shows is never hidden or folded
        // here: a row only knows its latest activity, not your mention.
        let wanted: HashSet<String> = if noise.is_off() {
            HashSet::new()
        } else {
            let l = self.lanes(viewer)?;
            l.needs_you
                .into_iter()
                .chain(l.agent_reports)
                .map(|i| i.card.id)
                .collect()
        };
        raws.into_iter()
            .map(|r| {
                let mut c = self.card(viewer, r, &via)?;
                if !wanted.contains(&c.id) {
                    c.noise = noise.card_mark(self, viewer, &c);
                }
                Ok(c)
            })
            .collect()
    }

    fn raw_post(&self, id: &str) -> Result<RawCard> {
        let sql = format!(
            "SELECT {CARD_COLS} FROM posts p JOIN spaces s ON s.id = p.space WHERE p.id = ?1"
        );
        self.conn
            .query_row(&sql, [id], raw_card)
            .optional()?
            .ok_or_else(|| anyhow!("not found"))
    }

    pub fn post_card(&self, viewer: &str, id: &str) -> Result<PostCard> {
        let raw = self.raw_post(id)?;
        self.require_member(&raw.space, viewer)?;
        self.card(viewer, raw, &self.via()?)
    }

    /// A post with its comment tree. `focus` shows one branch; `max_depth`
    /// (default 4) is how many levels to indent before folding deeper replies.
    pub fn tree(
        &self,
        viewer: &str,
        post: &str,
        focus: Option<&str>,
        max_depth: Option<i64>,
    ) -> Result<PostDetail> {
        let raw = self.raw_post(post)?;
        self.require_member(&raw.space, viewer)?;
        let max_depth = max_depth.unwrap_or(4).clamp(1, 64);
        let seen = self.seen_seq(viewer, post)?;
        let via = self.via()?;
        let comment_vias = self.comment_vias(&via, post)?;
        let (body, answer, edited_at, no_bump): (String, Option<String>, Option<i64>, bool) =
            self.conn.query_row(
                "SELECT body, answer, edited_at, no_bump FROM posts WHERE id = ?1",
                [post],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        let versions: i64 = self.conn.query_row(
            "SELECT count(*) FROM versions WHERE target = ?1",
            [post],
            |r| r.get(0),
        )?;

        let (prefix, base_depth, breadcrumb) = match focus {
            Some(fid) => {
                let (path, depth, fpost): (String, i64, String) = self
                    .conn
                    .query_row(
                        "SELECT path, depth, post FROM comments WHERE id = ?1",
                        [fid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .ok_or_else(|| anyhow!("not found"))?;
                ensure!(fpost == post, "not found");
                // Ancestors: every proper prefix of the path.
                let mut crumbs = Vec::new();
                let segs: Vec<&str> = path.split('.').collect();
                for i in 1..segs.len() {
                    let p = segs[..i].join(".");
                    if let Some((id, author, body, d, at)) = self
                        .conn
                        .query_row(
                            "SELECT id, author, body, depth, created_at FROM comments WHERE post = ?1 AND path = ?2",
                            params![post, p],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?)),
                        )
                        .optional()?
                    {
                        crumbs.push(CommentPreview { via: comment_vias.get(&id).cloned(), id, author: self.person(&author)?, preview: text::preview(&body, 120), depth: d, created_at: at });
                    }
                }
                (Some(path), depth, crumbs)
            }
            None => (None, 0, Vec::new()),
        };

        let mut st = self.conn.prepare(
            "SELECT c.id, c.parent, c.path, c.depth, c.author, c.body, c.kind, c.anchor, c.created_at, c.edited_at,
                    c.deleted, c.copied_from, c.seq,
                    (SELECT count(*) FROM comments d WHERE d.parent = c.id),
                    (SELECT new_post FROM branches b WHERE b.from_comment = c.id AND b.mode = 'move')
             FROM comments c WHERE c.post = ?1 AND (?2 IS NULL OR c.path = ?2 OR substr(c.path, 1, length(?2) + 1) = ?2 || '.')
             ORDER BY c.path",
        )?;
        type R = (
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
            Option<String>,
            i64,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = st
            .query_map(params![post, prefix], |r| {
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
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                ))
            })?
            .collect::<Result<_, _>>()?;

        let mut comments: Vec<CommentNode> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut people: HashMap<String, Person> = HashMap::new();
        for (
            id,
            parent,
            path,
            depth,
            author,
            body,
            kind,
            anchor,
            created_at,
            edited_at,
            deleted,
            copied_from,
            cseq,
            replies,
            moved_to,
        ) in rows
        {
            let rel = depth - base_depth;
            if rel >= max_depth {
                // Count it against its visible ancestor at the last shown level.
                let segs: Vec<&str> = path.split('.').collect();
                let keep = (base_depth + max_depth) as usize;
                let anc = segs[..keep.min(segs.len())].join(".");
                if let Some(i) = comments.iter().rposition(|c| c.path == anc) {
                    comments[i].hidden_replies += 1;
                }
                continue;
            }
            let person = match people.get(&author) {
                Some(p) => p.clone(),
                None => {
                    let p = self.person(&author)?;
                    people.insert(author.clone(), p.clone());
                    p
                }
            };
            index.insert(id.clone(), comments.len());
            comments.push(CommentNode {
                via: comment_vias.get(&id).cloned(),
                reactions: self.reactions(viewer, &id)?,
                boosts: self.boosts_on(viewer, &id)?,
                blocks: if deleted == 0 {
                    blocks_of(&body)
                } else {
                    Vec::new()
                },
                id,
                parent,
                path,
                depth: rel,
                author: person,
                body,
                kind,
                anchor: anchor.and_then(|a| serde_json::from_str(&a).ok()),
                created_at,
                edited_at,
                deleted: deleted != 0,
                moved_to,
                copied_from,
                unread: cseq > seen && author != viewer,
                hidden_replies: 0,
                replies,
                card: None,
            });
        }
        {
            let mut st = self.conn.prepare(
                "SELECT id, card FROM comments WHERE post = ?1 AND card IS NOT NULL AND deleted = 0",
            )?;
            let rows = st.query_map([post], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, card) = row?;
                if let Some(&i) = index.get(&id) {
                    comments[i].card = serde_json::from_str(&card).ok();
                }
            }
        }

        let mut branches = Vec::new();
        {
            let mut st = self.conn.prepare(
                "SELECT b.from_comment, b.new_post, p.title, b.mode FROM branches b JOIN posts p ON p.id = b.new_post
                 WHERE b.from_post = ?1 AND p.deleted = 0 ORDER BY b.seq",
            )?;
            let rows = st.query_map([post], |r| {
                Ok(BranchLink {
                    comment: r.get(0)?,
                    post: r.get(1)?,
                    title: r.get(2)?,
                    mode: r.get(3)?,
                })
            })?;
            for b in rows {
                branches.push(b?);
            }
        }
        let branched_from_title = match &raw.branched_from {
            Some(p) => self
                .conn
                .query_row(
                    "SELECT title FROM posts WHERE id = ?1 AND deleted = 0",
                    [p],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        let tasks = self.tasks(
            viewer,
            &TaskQuery {
                include_closed: true,
                ..Default::default()
            },
            Some(post),
        )?;
        let runs = self.runs(post)?;
        let card = self.card(viewer, raw, &via)?;
        Ok(PostDetail {
            blocks: blocks_of(&body),
            card,
            body,
            answer,
            edited_at,
            versions,
            no_bump,
            breadcrumb,
            focus: focus.map(str::to_string),
            comments,
            branches,
            branched_from_title,
            tasks,
            runs,
            seen_seq: seen,
        })
    }

    pub fn runs(&self, post: &str) -> Result<Vec<RunRow>> {
        self.run_rows("WHERE post = ?1 ORDER BY created_at", post)
    }

    /// Runs placed on a node (a device id) that are waiting, under way,
    /// paused or waiting for someone's approval (`needs_approval`). A node
    /// starts `queued` ones, holds `paused` ones, and drops one that has left
    /// this list (stopped, finished or handed on). A queued run whose
    /// commission is stopped is `held` and shows as `paused` here, so a node
    /// that knows nothing of commissions holds it too.
    pub fn runs_on_node(&self, device: &str) -> Result<Vec<RunRow>> {
        let mut rows = self.run_rows(
            "WHERE node = ?1 AND state IN ('queued', 'running', 'paused', 'needs_approval') ORDER BY created_at",
            device,
        )?;
        for r in rows.iter_mut().filter(|r| r.held) {
            r.state = "paused".into();
        }
        Ok(rows)
    }

    /// One run by id.
    pub fn run(&self, id: &str) -> Result<Option<RunRow>> {
        Ok(self.run_rows("WHERE id = ?1", id)?.pop())
    }

    /// The person a run works for, who may be asked something private for
    /// it: who asked for it, or for one of automatic routing, who wrote the
    /// message it answers. None when an agent or a workflow asked for it, or
    /// when they are no longer in its space.
    pub fn run_person(&self, run: &str) -> Result<Option<String>> {
        let row: Option<(String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT r.space, r.requested_by,
                        coalesce((SELECT author FROM comments WHERE id = r.request_comment),
                                 (SELECT author FROM posts WHERE id = r.post))
                 FROM runs r WHERE r.id = ?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((space, by, wrote)) = row else {
            return Ok(None);
        };
        let who = match wrote {
            Some(w) if crate::apply::routed_for(&self.conn, run, &by, &w)? => w,
            _ => by,
        };
        let person = self.account(&who)?.is_some_and(|a| !a.agent);
        Ok((person && self.role(&space, &who)?.is_some()).then_some(who))
    }

    /// Nodes offering work in the spaces the viewer belongs to.
    pub fn nodes(&self, viewer: &str, space: Option<&str>) -> Result<Vec<NodeRow>> {
        let mut st = self.conn.prepare(
            "SELECT n.space, n.device, n.account, n.name, n.runners, n.accepting, n.updated_at,
                    (SELECT count(*) FROM runs r WHERE r.node = n.device AND r.space = n.space AND r.state IN ('queued','running')),
                    n.isolation, n.terminals
             FROM nodes n JOIN members m ON m.space = n.space AND m.account = ?1
             WHERE (?2 IS NULL OR n.space = ?2) ORDER BY n.accepting DESC, n.updated_at DESC",
        )?;
        type R = (
            String,
            String,
            String,
            String,
            String,
            bool,
            i64,
            i64,
            String,
            Option<String>,
        );
        let rows: Vec<R> = st
            .query_map(rusqlite::params![viewer, space], |r| {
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
                ))
            })?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(
                |(
                    space,
                    device,
                    account,
                    name,
                    runners,
                    accepting,
                    updated_at,
                    active_runs,
                    isolation,
                    terminals,
                )| {
                    Ok(NodeRow {
                        space,
                        device,
                        account: self.person(&account)?,
                        name,
                        runners: serde_json::from_str(&runners).unwrap_or_default(),
                        accepting,
                        updated_at,
                        active_runs,
                        isolation: serde_json::from_str(&isolation).unwrap_or_default(),
                        terminals: terminals.and_then(|t| serde_json::from_str(&t).ok()),
                    })
                },
            )
            .collect()
    }

    /// Whether @furnace started a run on a message it didn't write: what
    /// automatic routing does (workflows' `ask_agent` asks in @furnace's own
    /// words).
    pub(crate) fn run_routed(&self, by: &str, request_comment: Option<&str>) -> Result<bool> {
        let furnace: bool = self
            .conn
            .query_row(
                "SELECT handle = 'furnace' AND agent = 1 FROM accounts WHERE id = ?1",
                [by],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !furnace {
            return Ok(false);
        }
        Ok(match request_comment {
            None => true,
            Some(c) => self
                .conn
                .query_row("SELECT author FROM comments WHERE id = ?1", [c], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .is_some_and(|a| a != by),
        })
    }

    fn run_rows(&self, filter: &str, arg: &str) -> Result<Vec<RunRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT id, post, agent, state, steps, summary, request_comment, result_comment, requested_by, updated_at, node
             FROM runs {filter}"
        ))?;
        type R = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = st
            .query_map([arg], |r| {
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
        rows.into_iter()
            .map(
                |(
                    id,
                    post,
                    agent,
                    state,
                    steps,
                    summary,
                    request_comment,
                    result_comment,
                    by,
                    updated_at,
                    node,
                )| {
                    let commission = self.run_commission(&id)?;
                    let held = commission.is_some() && state == "queued" && self.run_held(&id)?;
                    let routed = self.run_routed(&by, request_comment.as_deref())?;
                    Ok(RunRow {
                        routed,
                        work: self.run_work(&id)?,
                        commission,
                        held,
                        id,
                        post,
                        agent: self.person(&agent)?,
                        state,
                        steps: serde_json::from_str(&steps).unwrap_or_default(),
                        summary,
                        request_comment,
                        result_comment,
                        requested_by: self.person(&by)?,
                        updated_at,
                        node,
                    })
                },
            )
            .collect()
    }

    /// Tasks the viewer can see. `post` narrows to one post.
    pub fn tasks(&self, viewer: &str, q: &TaskQuery, post: Option<&str>) -> Result<Vec<TaskRow>> {
        let mut st = self.conn.prepare(
            "SELECT t.id, t.space, s.name, t.post, p.title, t.comment, t.title, t.owner, t.due, t.status, t.priority,
                    t.labels, t.created_by, t.updated_at
             FROM tasks t JOIN spaces s ON s.id = t.space JOIN posts p ON p.id = t.post
             JOIN members m ON m.space = t.space AND m.account = ?1
             WHERE (?2 IS NULL OR t.space = ?2) AND (?3 IS NULL OR t.owner = ?3) AND (?4 IS NULL OR t.status = ?4)
               AND (?5 = 1 OR t.status IN ('todo', 'doing')) AND (?6 IS NULL OR t.post = ?6)
             ORDER BY t.status = 'done', t.due IS NULL, t.due, t.priority DESC, t.updated_at DESC",
        )?;
        type R = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<i64>,
            String,
            i64,
            String,
            String,
            i64,
        );
        let rows: Vec<R> = st
            .query_map(
                params![viewer, q.space, q.owner, q.status, q.include_closed, post],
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
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                    ))
                },
            )?
            .collect::<Result<_, _>>()?;
        let mut later: HashMap<String, HashSet<String>> = HashMap::new();
        for r in &rows {
            if !later.contains_key(&r.1) {
                later.insert(r.1.clone(), self.later_tasks(&r.1)?);
            }
        }
        rows.into_iter()
            .map(
                |(
                    id,
                    space,
                    space_name,
                    post,
                    post_title,
                    comment,
                    title,
                    owner,
                    due,
                    status,
                    priority,
                    labels,
                    by,
                    updated_at,
                )| {
                    let plan = self.task_plan(&id)?;
                    let owner = owner.map(|o| self.person(&o)).transpose()?;
                    let mut work = self.task_work(&id)?;
                    work.later = later.get(&space).is_some_and(|l| l.contains(&id));
                    Ok(TaskRow {
                        estimate_minutes: plan.estimate_minutes,
                        assignees: owner.iter().cloned().collect(),
                        work,
                        start: plan.start,
                        milestone: plan.milestone,
                        depends_on: plan.depends_on,
                        goals: plan.goals,
                        id,
                        space,
                        space_name,
                        post,
                        post_title,
                        comment,
                        title,
                        owner,
                        due,
                        status,
                        priority,
                        labels: serde_json::from_str(&labels).unwrap_or_default(),
                        created_by: self.person(&by)?,
                        updated_at,
                    })
                },
            )
            .collect()
    }

    /// The home screen: what needs you, agent reports, what you follow, and the rest by space.
    pub fn lanes(&self, viewer: &str) -> Result<Lanes> {
        let handle = self.handle_of(viewer)?;
        let via = self.via()?;
        let now = blastfurnace_proto::now_ms();
        let mutes = self.mutes()?;
        // Posts muted (directly or by their space): whether a direct
        // mention of you still comes through.
        let muted: HashMap<String, bool> = if mutes.on.is_empty() {
            HashMap::new()
        } else {
            let mut st = self.conn.prepare(
                "SELECT p.id, p.space FROM posts p JOIN members m ON m.space = p.space AND m.account = ?1",
            )?;
            let rows: Vec<(String, String)> = st
                .query_map([viewer], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            rows.into_iter()
                .filter_map(|(p, sp)| mutes.of(&sp, &p).map(|m| (p, m)))
                .collect()
        };
        // Reduce noise (feature `noise`): each reason is classified with
        // the post's card, below.
        let noise = self.noise()?;
        type Reason = (String, i64, Signal, Option<String>);
        let mut reasons: HashMap<String, Vec<Reason>> = HashMap::new();
        let mut add =
            |post: String, why: String, weight: i64, signal: Signal, author: Option<String>| {
                // Muted: only direct mentions, and only when the mute lets them.
                if let Some(m) = muted.get(&post) {
                    if !(*m && why.ends_with("mentioned you")) {
                        return;
                    }
                }
                let e = reasons.entry(post).or_default();
                if !e
                    .iter()
                    .any(|r| r.0 == why && r.2 == signal && r.3 == author)
                {
                    e.push((why, weight, signal, author));
                }
            };
        let unread_join = "JOIN posts p ON p.id = x.post AND p.deleted = 0
             JOIN members m ON m.space = p.space AND m.account = ?1
             LEFT JOIN readstate r ON r.post = p.id AND r.account = ?1
             WHERE coalesce(r.snoozed_until, 0) < ?3";
        // Mentions since you last read the post: of you, of a user group
        // you're in (meta `mention_groups`, kept by the app), and of the
        // whole space (@here, @channel, @everyone).
        {
            let sql = format!(
                "SELECT DISTINCT x.post, a.name, x.handle, x.author,
                        EXISTS(SELECT 1 FROM comments c WHERE c.id = x.source
                               AND c.card LIKE '%\"kind\":\"sla\"%' AND c.card LIKE '%\"breached\"%')
                 FROM mentions x LEFT JOIN accounts a ON a.id = x.author {unread_join}
                 AND (x.handle = ?2 OR x.handle IN ('here', 'channel', 'everyone')
                      OR x.handle IN (SELECT value FROM json_each(coalesce(
                          (SELECT v FROM meta WHERE k = 'mention_groups' AND json_valid(v)), '[]'))))
                 AND x.author != ?1 AND x.seq > coalesce(r.seen_seq, 0)"
            );
            let mut st = self.conn.prepare(&sql)?;
            #[allow(clippy::type_complexity)]
            let rows: Vec<(String, Option<String>, String, String, bool)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, h, author, sla) in rows {
                let who = who.unwrap_or_else(|| "Someone".into());
                if h == handle {
                    let sig = if sla {
                        Signal::SlaBreach
                    } else {
                        Signal::Mention
                    };
                    add(post, format!("{who} mentioned you"), 30, sig, Some(author));
                } else {
                    add(
                        post,
                        format!("{who} mentioned @{h}"),
                        20,
                        Signal::GroupMention,
                        Some(author),
                    );
                }
            }
        }
        // Your keywords (meta `keywords`, kept by the app) in what's new.
        {
            let kw = "json_each(coalesce((SELECT v FROM meta WHERE k = 'keywords' AND json_valid(v)), '[]')) k";
            let sql = format!(
                "SELECT DISTINCT x.id, k.value, x.author FROM posts x JOIN {kw}
                 JOIN posts p ON p.id = x.id AND p.deleted = 0
                 JOIN members m ON m.space = p.space AND m.account = ?1
                 LEFT JOIN readstate r ON r.post = p.id AND r.account = ?1
                 WHERE coalesce(r.snoozed_until, 0) < ?3 AND x.author != ?1 AND ?2 = ?2
                   AND x.seq > coalesce(r.seen_seq, 0)
                   AND instr(lower(x.title || ' ' || x.body), lower(k.value)) > 0
                 UNION
                 SELECT DISTINCT x.post, k.value, x.author FROM comments x JOIN {kw} {unread_join}
                   AND x.author != ?1 AND x.deleted = 0 AND x.seq > coalesce(r.seen_seq, 0) AND ?2 = ?2
                   AND instr(lower(x.body), lower(k.value)) > 0"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows: Vec<(String, String, String)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, word, author) in rows {
                add(
                    post,
                    format!("mentions \"{word}\""),
                    10,
                    Signal::Keyword,
                    Some(author),
                );
            }
        }
        // Replies to your comments, or to your post.
        {
            let sql = format!(
                "SELECT DISTINCT x.post, a.name, x.author FROM comments x JOIN comments par ON par.id = x.parent
                 LEFT JOIN accounts a ON a.id = x.author {unread_join}
                 AND par.author = ?1 AND x.author != ?1 AND x.deleted = 0 AND x.seq > coalesce(r.seen_seq, 0) AND ?2 = ?2"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows: Vec<(String, Option<String>, String)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, author) in rows {
                add(
                    post,
                    format!("{} replied to you", who.unwrap_or_else(|| "Someone".into())),
                    25,
                    Signal::Reply,
                    Some(author),
                );
            }
            let sql = format!(
                "SELECT DISTINCT x.post, a.name, p.post_type, x.author FROM comments x LEFT JOIN accounts a ON a.id = x.author {unread_join}
                 AND x.parent IS NULL AND p.author = ?1 AND x.author != ?1 AND x.deleted = 0
                 AND NOT (x.kind = 'system' AND coalesce(x.card, '') LIKE '%client_approval%')
                 AND x.seq > coalesce(r.seen_seq, 0) AND ?2 = ?2"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows: Vec<(String, Option<String>, String, String)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, pt, author) in rows {
                let w = if pt == "question" { 30 } else { 15 };
                add(
                    post,
                    format!(
                        "{} answered your post",
                        who.unwrap_or_else(|| "Someone".into())
                    ),
                    w,
                    Signal::Reply,
                    Some(author),
                );
            }
        }
        // Runs waiting for your approval.
        {
            let sql = format!(
                "SELECT x.post, a.name, x.agent FROM runs x LEFT JOIN accounts a ON a.id = x.agent {unread_join}
                 AND x.state = 'needs_approval' AND (x.requested_by = ?1 OR p.author = ?1) AND ?2 = ?2"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows: Vec<(String, Option<String>, String)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, agent) in rows {
                add(
                    post,
                    format!(
                        "{} needs your approval",
                        who.unwrap_or_else(|| "An agent".into())
                    ),
                    50,
                    Signal::Approval,
                    Some(agent),
                );
            }
        }
        // Sign-offs waiting for your answer, read or not: they stay until
        // you answer. A snoozed thread stays quiet, and so does a muted one.
        for i in self.signoffs(
            viewer,
            &crate::SignoffQuery {
                state: Some("open".into()),
                waiting: true,
                ..Default::default()
            },
            now,
        )? {
            let snoozed: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM readstate WHERE post = ?1 AND account = ?2 AND snoozed_until > ?3)",
                params![i.post, viewer, now],
                |r| r.get(0),
            )?;
            if snoozed {
                continue;
            }
            let who = i.by.as_ref().map_or("Someone", |p| p.name.as_str());
            add(
                i.post.clone(),
                if i.overdue {
                    format!("{who} is still waiting for your sign-off")
                } else {
                    format!("{who} asked for your sign-off")
                },
                50,
                Signal::Approval,
                i.by.as_ref().map(|p| p.id.clone()),
            );
        }
        // What you asked sign-off for came to an end.
        for (post, approved, ask) in crate::signoffs::settled_for(&self.conn, viewer, now)? {
            let how = if approved {
                "signed off"
            } else {
                "not signed off"
            };
            add(post, format!("{how}: {ask}"), 40, Signal::Review, None);
        }
        // Tasks given to you that you haven't seen.
        {
            let sql = format!(
                "SELECT x.post, a.name, x.created_by FROM tasks x LEFT JOIN accounts a ON a.id = x.created_by {unread_join}
                 AND x.owner = ?1 AND x.created_by != ?1 AND x.status IN ('todo', 'doing')
                 AND x.seq > coalesce(r.seen_seq, 0) AND ?2 = ?2"
            );
            let mut st = self.conn.prepare(&sql)?;
            let rows: Vec<(String, Option<String>, String)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, by) in rows {
                add(
                    post,
                    format!(
                        "{} gave you a task",
                        who.unwrap_or_else(|| "Someone".into())
                    ),
                    20,
                    Signal::Assigned,
                    Some(by),
                );
            }
        }

        let mut needs_you = Vec::new();
        for (post, rs) in reasons {
            let card = self.card(viewer, self.raw_post(&post)?, &via)?;
            // Only what notifies under the viewer's noise settings.
            let (mut why, mut w) = (Vec::new(), 0);
            for (text, weight, signal, author) in rs {
                let item = Item {
                    signal,
                    source: author
                        .as_deref()
                        .map_or(Source::Person, |a| noise.source(self, a)),
                    author: author.as_deref(),
                    workflow: None,
                    followed: card.followed,
                };
                // The same words can carry two signals (a bot's mention, and
                // its SLA breach): each is judged, and said once.
                if (noise.is_off() || noise.verdict(&item).notifies()) && !why.contains(&text) {
                    why.push(text);
                    w += weight;
                }
            }
            if why.is_empty() {
                continue;
            }
            let score = w + PostType::weight(
                serde_json::from_value(serde_json::Value::String(card.post_type.clone()))
                    .unwrap_or_default(),
            );
            needs_you.push(LaneItem {
                card,
                reasons: why,
                score,
            });
        }
        needs_you.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then(b.card.activity_seq.cmp(&a.card.activity_seq))
        });
        let taken: std::collections::HashSet<String> =
            needs_you.iter().map(|i| i.card.id.clone()).collect();

        // Agent reports: finished runs you asked for, not yet read.
        let mut agent_reports = Vec::new();
        {
            let sql = format!(
                "SELECT DISTINCT x.post, a.name, x.state, x.agent,
                        x.state = 'done' AND x.review IS NULL AND x.result_comment IS NOT NULL
                 FROM runs x LEFT JOIN accounts a ON a.id = x.agent {unread_join}
                 AND x.state IN ('done', 'failed') AND x.requested_by = ?1 AND x.seq > coalesce(r.seen_seq, 0) AND ?2 = ?2"
            );
            let mut st = self.conn.prepare(&sql)?;
            #[allow(clippy::type_complexity)]
            let rows: Vec<(String, Option<String>, String, String, bool)> = st
                .query_map(params![viewer, handle, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            for (post, who, state, agent, review) in rows {
                let signal = match (state.as_str(), review) {
                    ("failed", _) => Signal::RunFailed,
                    (_, true) => Signal::Review,
                    _ => Signal::RunResult,
                };
                let item = Item {
                    signal,
                    source: noise.source(self, &agent),
                    author: Some(agent.as_str()),
                    workflow: None,
                    followed: true,
                };
                if !noise.is_off() && !noise.verdict(&item).notifies() {
                    continue;
                }
                if taken.contains(&post)
                    || muted.contains_key(&post)
                    || agent_reports.iter().any(|i: &LaneItem| i.card.id == post)
                {
                    continue;
                }
                let card = self.card(viewer, self.raw_post(&post)?, &via)?;
                let verb = if state == "failed" {
                    "couldn't finish"
                } else {
                    "finished"
                };
                agent_reports.push(LaneItem {
                    score: card.activity_seq,
                    card,
                    reasons: vec![format!(
                        "{} {verb}",
                        who.unwrap_or_else(|| "An agent".into())
                    )],
                });
            }
        }
        agent_reports.sort_by_key(|r| std::cmp::Reverse(r.score));

        // Following: unread posts you're part of or follow.
        let mut following = Vec::new();
        let mut everything_else: Vec<SpaceDigest> = Vec::new();
        {
            let sql = format!(
                "SELECT {CARD_COLS} FROM posts p JOIN spaces s ON s.id = p.space
                 JOIN members m ON m.space = p.space AND m.account = ?1
                 LEFT JOIN readstate r ON r.post = p.id AND r.account = ?1
                 WHERE p.deleted = 0 AND p.activity_seq > coalesce(r.seen_seq, 0) AND coalesce(r.snoozed_until, 0) < ?2
                   AND NOT (p.author = ?1 AND p.activity_seq = p.seq)
                 ORDER BY p.activity_seq DESC LIMIT 500"
            );
            let mut st = self.conn.prepare(&sql)?;
            let raws: Vec<RawCard> = st
                .query_map(params![viewer, now], raw_card)?
                .collect::<Result<_, _>>()?;
            let done: std::collections::HashSet<String> = taken
                .iter()
                .cloned()
                .chain(agent_reports.iter().map(|i| i.card.id.clone()))
                .collect();
            for raw in raws {
                if done.contains(&raw.id) || muted.contains_key(&raw.id) {
                    continue;
                }
                let mut card = self.card(viewer, raw, &via)?;
                // Hidden under the noise settings: left out; folded: marked.
                card.noise = noise.card_mark(self, viewer, &card);
                if card.noise.is_some_and(|m| m.hide) {
                    continue;
                }
                if card.followed {
                    following.push(LaneItem {
                        score: card.activity_seq,
                        reasons: Vec::new(),
                        card,
                    });
                } else {
                    match everything_else.iter_mut().find(|d| d.space == card.space) {
                        Some(d) => {
                            d.unread_posts += 1;
                            if d.posts.len() < 3 {
                                d.posts.push(card);
                            }
                        }
                        None => everything_else.push(SpaceDigest {
                            space: card.space.clone(),
                            name: card.space_name.clone(),
                            unread_posts: 1,
                            posts: vec![card],
                        }),
                    }
                }
            }
        }
        let my_tasks = self.tasks(
            viewer,
            &TaskQuery {
                owner: Some(viewer.to_string()),
                ..Default::default()
            },
            None,
        )?;
        Ok(Lanes {
            needs_you,
            agent_reports,
            following,
            everything_else,
            my_tasks,
        })
    }

    /// Full-text search over posts and comments in the viewer's spaces.
    /// Trigram matching works for Japanese and code as well as words; queries
    /// under three characters fall back to a substring scan.
    pub fn search(
        &self,
        viewer: &str,
        query: &str,
        space: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 200);
        // Trigrams need three characters: "ab cd" has no such word.
        let long = q.split_whitespace().any(|t| t.chars().count() >= 3);
        let rows: Vec<(String, String, String)> = if long {
            // Each whitespace-separated term must appear; quote terms so FTS
            // syntax in the query is just text.
            let fts_q = q
                .split_whitespace()
                .filter(|t| t.chars().count() >= 3)
                .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            let mut st = self.conn.prepare(
                "SELECT f.target, f.post, f.space FROM fts f JOIN members m ON m.space = f.space AND m.account = ?1
                 WHERE fts MATCH ?2 AND (?3 IS NULL OR f.space = ?3) ORDER BY rank LIMIT ?4",
            )?;
            let r = st
                .query_map(params![viewer, fts_q, space, limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            r
        } else {
            let like = format!(
                "%{}%",
                q.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            );
            let mut st = self.conn.prepare(
                "SELECT f.target, f.post, f.space FROM fts f JOIN members m ON m.space = f.space AND m.account = ?1
                 WHERE (f.title LIKE ?2 ESCAPE '\\' OR f.body LIKE ?2 ESCAPE '\\') AND (?3 IS NULL OR f.space = ?3)
                 LIMIT ?4",
            )?;
            let r = st
                .query_map(params![viewer, like, space, limit], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            r
        };
        let mut out = Vec::new();
        let via = self.via()?;
        for (target, post, space) in rows {
            let raw = self.raw_post(&post)?;
            let (kind, body, author, at, seq) = if target == post {
                (
                    "post",
                    raw.body.clone(),
                    raw.author.clone(),
                    raw.created_at,
                    raw.seq,
                )
            } else {
                let (b, a, t, q): (String, String, i64, i64) = self.conn.query_row(
                    "SELECT body, author, created_at, seq FROM comments WHERE id = ?1",
                    [&target],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                ("comment", b, a, t, q)
            };
            out.push(SearchHit {
                via: self.via_at(&via, &author, seq)?,
                snippet: snippet(&body, q, 160),
                post_title: raw.title,
                space_name: raw.space_name,
                author: self.person(&author)?,
                post,
                space,
                target,
                kind: kind.to_string(),
                at,
            });
        }
        Ok(out)
    }

    pub fn mark_read(&self, viewer: &str, post: &str) -> Result<()> {
        let raw = self.raw_post(post)?;
        self.require_member(&raw.space, viewer)?;
        let seq = self.last_seq()?;
        self.conn.execute(
            "INSERT INTO readstate(account, post, seen_seq) VALUES (?1, ?2, ?3)
             ON CONFLICT(account, post) DO UPDATE SET seen_seq = max(seen_seq, excluded.seen_seq)",
            params![viewer, post, seq],
        )?;
        Ok(())
    }

    pub fn mark_unread(&self, viewer: &str, post: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE readstate SET seen_seq = 0 WHERE account = ?1 AND post = ?2",
            params![viewer, post],
        )?;
        Ok(())
    }

    pub fn mark_space_read(&self, viewer: &str, space: &str) -> Result<()> {
        self.require_member(space, viewer)?;
        let seq = self.last_seq()?;
        self.conn.execute(
            "INSERT INTO readstate(account, post, seen_seq) SELECT ?1, id, ?3 FROM posts WHERE space = ?2
             ON CONFLICT(account, post) DO UPDATE SET seen_seq = max(seen_seq, excluded.seen_seq)",
            params![viewer, space, seq],
        )?;
        Ok(())
    }

    pub fn set_follow(&self, viewer: &str, post: &str, on: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO readstate(account, post, followed) VALUES (?1, ?2, ?3)
             ON CONFLICT(account, post) DO UPDATE SET followed = excluded.followed",
            params![viewer, post, on],
        )?;
        Ok(())
    }

    pub fn snooze(&self, viewer: &str, post: &str, until: Option<i64>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO readstate(account, post, snoozed_until) VALUES (?1, ?2, ?3)
             ON CONFLICT(account, post) DO UPDATE SET snoozed_until = excluded.snoozed_until",
            params![viewer, post, until],
        )?;
        Ok(())
    }

    /// Earlier versions of a post or comment, newest first.
    pub fn versions(&self, viewer: &str, target: &str) -> Result<Vec<serde_json::Value>> {
        let post: String = match self
            .conn
            .query_row("SELECT post FROM comments WHERE id = ?1", [target], |r| {
                r.get(0)
            })
            .optional()?
        {
            Some(p) => p,
            None => target.to_string(),
        };
        let raw = self.raw_post(&post)?;
        self.require_member(&raw.space, viewer)?;
        let mut st = self.conn.prepare(
            "SELECT seq, title, body, at FROM versions WHERE target = ?1 ORDER BY seq DESC",
        )?;
        let rows = st.query_map([target], |r| {
            Ok(serde_json::json!({"seq": r.get::<_, i64>(0)?, "title": r.get::<_, Option<String>>(1)?,
                                   "body": r.get::<_, String>(2)?, "at": r.get::<_, i64>(3)?}))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Number of posts that need the viewer, for the Dock badge.
    pub fn needs_you_count(&self, viewer: &str) -> Result<i64> {
        Ok(self.lanes(viewer)?.needs_you.len() as i64)
    }
}

/// Text around the first match, on one line.
pub fn snippet(body: &str, q: &str, max: usize) -> String {
    let flat: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = flat.to_lowercase();
    let first = q.split_whitespace().next().unwrap_or(q).to_lowercase();
    let start_byte = lower.find(&first).unwrap_or(0);
    // Map the byte offset in the lowercase copy to a char offset (close enough
    // for snippets; lowercasing rarely changes lengths).
    let start_char = lower[..start_byte.min(lower.len())].chars().count();
    let from = start_char.saturating_sub(40);
    let s: String = flat.chars().skip(from).take(max).collect();
    let mut s = if from > 0 { format!("…{s}") } else { s };
    if flat.chars().count() > from + max {
        s.push('…');
    }
    s
}

// MARK: Lists

#[derive(Debug, Clone, Serialize)]
pub struct ListSummary {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub name: String,
    pub columns: Vec<blastfurnace_proto::ListColumn>,
    pub view: String,
    pub group_by: Option<String>,
    pub pinned: Vec<String>,
    pub archived: bool,
    pub items: i64,
    pub created_by: Person,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListItem {
    pub id: String,
    pub values: std::collections::BTreeMap<String, String>,
    pub position: i64,
    pub updated_by: Person,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListDetail {
    pub list: ListSummary,
    pub items: Vec<ListItem>,
    /// Display names for person values and titles for linked posts and tasks.
    pub names: HashMap<String, String>,
}

impl Store {
    /// Lists the viewer can see: in one space, or pinned to one thing.
    pub fn lists(
        &self,
        viewer: &str,
        space: Option<&str>,
        pinned: Option<&str>,
        archived: bool,
    ) -> Result<Vec<ListSummary>> {
        let mut st = self.conn.prepare(
            "SELECT l.id, l.space, s.name, l.name, l.columns, l.view, l.group_by, l.pinned, l.archived, l.created_by, l.updated_at,
                    (SELECT count(*) FROM list_items i WHERE i.list = l.id AND i.removed = 0)
             FROM lists l JOIN spaces s ON s.id = l.space JOIN members m ON m.space = l.space AND m.account = ?1
             WHERE (?2 IS NULL OR l.space = ?2) AND (?3 = 1 OR l.archived = 0)
               AND (?4 IS NULL OR l.id IN (SELECT list FROM list_pins WHERE target = ?4))
             ORDER BY l.archived, l.updated_at DESC",
        )?;
        type R = (
            String,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
            bool,
            String,
            i64,
            i64,
        );
        let rows: Vec<R> = st
            .query_map(params![viewer, space, archived, pinned], |r| {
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
                    r.get(11)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(
                |(
                    id,
                    space,
                    space_name,
                    name,
                    cols,
                    view,
                    group_by,
                    pinned,
                    archived,
                    by,
                    updated_at,
                    items,
                )| {
                    Ok(ListSummary {
                        id,
                        space,
                        space_name,
                        name,
                        columns: serde_json::from_str(&cols).unwrap_or_default(),
                        view,
                        group_by,
                        pinned: serde_json::from_str(&pinned).unwrap_or_default(),
                        archived,
                        items,
                        created_by: self.person(&by)?,
                        updated_at,
                    })
                },
            )
            .collect()
    }

    pub fn list(&self, viewer: &str, id: &str) -> Result<ListDetail> {
        let space: String = self
            .conn
            .query_row("SELECT space FROM lists WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("not found"))?;
        self.require_member(&space, viewer)?;
        let list = self
            .lists(viewer, Some(&space), None, true)?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or_else(|| anyhow::anyhow!("not found"))?;
        let mut st = self.conn.prepare(
            "SELECT id, vals, position, updated_by, updated_at FROM list_items WHERE list = ?1 AND removed = 0 ORDER BY position, created_at",
        )?;
        let rows: Vec<(String, String, i64, String, i64)> = st
            .query_map([id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut names = HashMap::new();
        let mut items = Vec::new();
        for (iid, vals, position, by, updated_at) in rows {
            let values: std::collections::BTreeMap<String, String> =
                serde_json::from_str(&vals).unwrap_or_default();
            for c in &list.columns {
                let Some(v) = values.get(&c.id) else { continue };
                if names.contains_key(v) {
                    continue;
                }
                match c.ty {
                    blastfurnace_proto::ColumnType::Person => {
                        if let Ok(p) = self.person(v) {
                            names.insert(v.clone(), p.name);
                        }
                    }
                    blastfurnace_proto::ColumnType::Link => {
                        let t: Option<String> = if v.starts_with("p_") {
                            self.conn.query_row("SELECT title FROM posts WHERE id = ?1 AND space IN (SELECT space FROM members WHERE account = ?2)", [v.as_str(), viewer], |r| r.get(0)).optional()?
                        } else if v.starts_with("t_") {
                            self.conn.query_row("SELECT title FROM tasks WHERE id = ?1 AND space IN (SELECT space FROM members WHERE account = ?2)", [v.as_str(), viewer], |r| r.get(0)).optional()?
                        } else {
                            None
                        };
                        if let Some(t) = t {
                            names.insert(v.clone(), t);
                        }
                    }
                    _ => {}
                }
            }
            items.push(ListItem {
                id: iid,
                values,
                position,
                updated_by: self.person(&by)?,
                updated_at,
            });
        }
        Ok(ListDetail { list, items, names })
    }
}

// MARK: Anchoring

impl Store {
    /// The ids of the events that make up a post's thread, in host order,
    /// up to `upto_seq`: the post, its comments, tasks, runs, reactions,
    /// state changes and deletions. Every replica computes the same list.
    pub fn thread_events(&self, post: &str, upto_seq: i64) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT id FROM events WHERE seq <= ?2 AND (
                json_extract(json, '$.event.op.post') = ?1
                OR json_extract(json, '$.event.op.from_post') = ?1
                OR json_extract(json, '$.event.op.new_post') = ?1
                OR json_extract(json, '$.event.op.target') = ?1
                OR json_extract(json, '$.event.op.comment') IN (SELECT id FROM comments WHERE post = ?1)
                OR json_extract(json, '$.event.op.target') IN (SELECT id FROM comments WHERE post = ?1)
             ) ORDER BY seq",
        )?;
        let v = st
            .query_map(params![post, upto_seq], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }
}
