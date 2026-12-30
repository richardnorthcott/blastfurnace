// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Blastfurnace protocol types.
//!
//! Every change to a space is an [`Event`]: who made it, from which device,
//! when, and one [`Op`]. Events are serialised as canonical JSON (keys sorted,
//! no whitespace), hashed with SHA-256 to give the event id, and signed by the
//! author's device with a hybrid Ed25519 + ML-DSA-65 signature, so a server
//! can't forge a member's words and history is tamper-evident even against a
//! future quantum attacker.
//!
//! The host server orders the events of a space with a sequence number. Every
//! replica (server or client) applies events in that order with the same
//! engine, so all copies agree.

pub mod anchor;
pub mod apps;
pub mod avatar;
pub mod canonical;
pub mod capabilities;
pub mod checks;
pub mod devicelog;
pub mod dht;
pub mod docs;
pub mod e2ee;
pub mod features;
pub mod federation;
pub mod files;
pub mod fillin;
pub mod firewall;
pub mod httpsig;
pub mod hub;
pub mod jobs;
pub mod keys;
pub mod links;
pub mod machines;
pub mod mesh;
pub mod netaddr;
pub mod newer;
pub mod noise;
pub mod origin;
pub mod pairing;
pub mod perms;
pub mod policy;
pub mod progress;
pub mod projects;
pub mod repeat;
pub mod seclog;
pub mod secrets;
pub mod series;
pub mod signoff;
pub mod skill;
pub mod text;
pub mod time;
pub mod untrusted;
pub mod weld;

use anyhow::{bail, ensure, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use checks::{CheckCounts, CheckEvidence, EvidenceMarker};
pub use files::FileRef;
pub use keys::{DeviceKey, PublicDeviceKey};

/// Protocol version carried by every event and advertised at `/.well-known/blastfurnace`.
pub const PROTOCOL_VERSION: u32 = 1;
/// Context string for event signatures (FIPS 204 context; prefixed for Ed25519).
pub const EVENT_CTX: &[u8] = b"blastfurnace-event-v1";
/// Largest body we accept for a post or comment, in bytes.
pub const MAX_BODY: usize = 256 * 1024;
/// Largest title, in bytes.
pub const MAX_TITLE: usize = 300;

pub fn b64(v: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v)
}

pub fn unb64(s: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .context("bad base64")
}

/// A new random id with a one-letter kind prefix, e.g. `p_3f9c…` for a post.
/// 96 random bits: collisions are not a practical concern.
pub fn new_id(prefix: &str) -> String {
    use rand::RngCore;
    let mut b = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut b);
    format!("{prefix}_{}", hex::encode(b))
}

/// 256 random bits from the OS, for database keys.
pub fn random_key() -> zeroize::Zeroizing<[u8; 32]> {
    use rand::RngCore;
    let mut k = zeroize::Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut k[..]);
    k
}

/// An id derived from other ids (used when branching copies comments, so
/// every replica derives the same ids).
pub fn derived_id(prefix: &str, parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    format!("{prefix}_{}", hex::encode(&h.finalize()[..12]))
}

/// Ids are short ASCII tokens; refusing anything else keeps them safe in
/// paths, URLs and SQL LIKE patterns.
/// A memory note's path: relative, Markdown, no climbing out of the folder.
/// "MEMORY.md", "people/aiko.md", "Projects/Butter 1.5.md".
pub fn check_memory_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && path.len() <= 200
            && path.ends_with(".md")
            && !path.starts_with('/')
            && !path.contains('\\')
            && path
                .split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.starts_with('.'))
            && !path.chars().any(|c| c.is_control()),
        "invalid: a note is a relative path ending in .md"
    );
    Ok(())
}

pub fn check_id(id: &str) -> Result<()> {
    ensure!(
        (3..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "bad id: {id:?}"
    );
    Ok(())
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpaceKind {
    /// Anyone on the server can find and join.
    #[default]
    Open,
    /// Members only, and not listed: only `Open` spaces are listed to
    /// non-members or joinable. (Today it behaves like `Secret`; apps may
    /// show the two differently.)
    Closed,
    /// Not listed; members only.
    Secret,
    /// Direct message: comments show flat.
    Dm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Guest,
    Agent,
    Member,
    /// Checks work: resolves posts, accepts answers, approves or stops
    /// agents' runs. Shown as "Artisan".
    Reviewer,
    Admin,
    Owner,
}

impl Role {
    pub fn can_manage(self) -> bool {
        matches!(self, Role::Admin | Role::Owner)
    }

    /// Reviewers and above sign off on other people's work.
    pub fn can_check(self) -> bool {
        self >= Role::Reviewer
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PostType {
    #[default]
    Discussion,
    Question,
    Decision,
    Announcement,
    Incident,
    Request,
    /// A pull request / merge request / patch from a forge.
    Change,
    Release,
    /// An idea thrown out to see if it catches: a spark that can become a
    /// flame and then a wildfire.
    Idea,
}

impl PostType {
    /// Ranking weight: incidents above questions above discussions.
    pub fn weight(self) -> i64 {
        match self {
            PostType::Incident => 40,
            PostType::Request | PostType::Question => 15,
            PostType::Change | PostType::Release | PostType::Decision => 10,
            PostType::Announcement => 5,
            PostType::Idea | PostType::Discussion => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PostState {
    #[default]
    Open,
    Resolved,
}

/// Which threads get blockchain proofs (feature `anchoring.switches`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProofMode {
    /// None: nothing new goes into a batch.
    Off,
    /// The threads someone marks, and releases where they are anchored.
    #[default]
    Marked,
    /// Every thread, again whenever it changed.
    All,
}

impl ProofMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ProofMode::Off => "off",
            ProofMode::Marked => "marked",
            ProofMode::All => "all",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => ProofMode::Off,
            "marked" => ProofMode::Marked,
            "all" => ProofMode::All,
            _ => return None,
        })
    }
}

/// A part of a space with its own proofs switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofSection {
    /// The support desk's tickets that aren't public.
    Counter,
    /// The user forum: the desk's public topics.
    Forecourt,
}

impl ProofSection {
    pub fn as_str(self) -> &'static str {
        match self {
            ProofSection::Counter => "counter",
            ProofSection::Forecourt => "forecourt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommentKind {
    #[default]
    Comment,
    Decision,
    Task,
    Question,
    RunResult,
    /// Left behind when a branch was moved to another post.
    Moved,
    /// An event from a forge or other integration (CI result, merge, push).
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Todo,
    Doing,
    Done,
    Cancelled,
}

/// How a goal is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    #[default]
    OnTrack,
    AtRisk,
    OffTrack,
    Done,
}

/// A task another task waits for: finish-to-start, with an optional lag
/// (or, negative, a lead) in whole days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDep {
    pub task: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lag_days: i32,
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}

fn is_zero64(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    #[default]
    Queued,
    Running,
    NeedsApproval,
    Done,
    Failed,
    Stopped,
    /// Held by who asked (feature `floor`): its node doesn't start or go on
    /// with it until it's queued again.
    Paused,
}

/// What who asked for a run thought of its result (feature `floor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Accepted,
    SentBack,
}

/// Where in a run's checks a review points (feature `run.checks`): a
/// check, a piece of its evidence (an index, from 0) and a moment in it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewAt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_ms: Option<u64>,
}

/// A remark on lines of a run's diff (feature `run.diff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewNote {
    /// The file, as the diff names it.
    pub path: String,
    /// The line, from 1, in the file as `side` has it.
    pub line: u32,
    /// The last line, when it's about several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    /// `new` (the run's version) or `old` (before it).
    #[serde(default = "side_new")]
    pub side: String,
    pub text: String,
}

fn side_new() -> String {
    "new".into()
}

/// Remarks in one review.
pub const MAX_REVIEW_NOTES: usize = 50;

impl ReviewNote {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.path.is_empty()
                && self.path.len() <= 1024
                && !self.path.chars().any(char::is_control),
            "a remark's path is a file in the diff"
        );
        ensure!(
            self.line >= 1 && self.end_line.is_none_or(|e| e >= self.line),
            "a remark's lines count from 1, the last not before the first"
        );
        ensure!(
            matches!(self.side.as_str(), "new" | "old"),
            "a remark's side is new or old"
        );
        ensure!(
            !self.text.trim().is_empty() && self.text.len() <= 4000,
            "a remark is 1 to 4000 bytes"
        );
        Ok(())
    }
}

impl ReviewAt {
    pub fn is_empty(&self) -> bool {
        self.check.is_none() && self.evidence.is_none() && self.t_ms.is_none()
    }

    /// The app link to the moment: `blastfurnace://run/<run>?check=…&evidence=…&t=…`.
    pub fn link(&self, run: &str) -> String {
        let mut q = vec![];
        if let Some(c) = &self.check {
            q.push(format!("check={c}"));
        }
        if let Some(e) = self.evidence {
            q.push(format!("evidence={e}"));
        }
        if let Some(t) = self.t_ms {
            q.push(format!("t={t}"));
        }
        if q.is_empty() {
            format!("blastfurnace://run/{run}")
        } else {
            format!("blastfurnace://run/{run}?{}", q.join("&"))
        }
    }
}

/// Something a run made (feature `floor`): a plan, a screenshot, a
/// walkthrough, a diff, a Change post or a file, by link, post or comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunArtifact {
    /// plan, screenshot, walkthrough, diff, change_post or file.
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// A file (`f_…`) attached to `comment` (or `post`), and its SHA-256
    /// (feature `run.diff`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// The kinds of artifact a run may report.
pub const ARTIFACT_KINDS: &[&str] = &[
    "plan",
    "screenshot",
    "walkthrough",
    "diff",
    "change_post",
    "file",
];

/// How a run's sandbox stands (`paused` is reserved). `failed` may still
/// be there: it's `gone` once its provider confirmed that it was deleted.
pub const SANDBOX_STATES: &[&str] = &[
    "starting",
    "preparing",
    "running",
    "stopping",
    "paused",
    "gone",
    "failed",
];

/// The work a run left when its sandbox ended (feature `sandboxes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunLeft {
    /// The branch the work was pushed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// All of the work is on `branch`.
    pub pushed: bool,
    /// There is work that isn't on a branch.
    pub uncommitted: bool,
    /// A file (`f_…`) with the work as a patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

/// A run's own working copy on its node (feature `worktrees`), as everyone
/// in the space sees it. Where it is on the node's disk isn't in here: the
/// node keeps that to itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunWorktree {
    /// `worktree` (shares the node's repository) or `clone` (a repository
    /// of its own, for isolated runs).
    pub kind: String,
    /// The run's own branch.
    pub branch: String,
    /// The branch it was made from, or a commit when that was none.
    pub base: String,
    /// Files changed or added and not committed, when the node last looked.
    pub dirty: u32,
    /// Commits the base doesn't have.
    pub ahead: u32,
    /// The copy was removed from the node.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// What a [`RunWorktree`] is.
pub const WORKTREE_KINDS: &[&str] = &["worktree", "clone"];

impl RunWorktree {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            WORKTREE_KINDS.contains(&self.kind.as_str()),
            "a working copy is one of: {}",
            WORKTREE_KINDS.join(", ")
        );
        for t in [&self.branch, &self.base] {
            ensure!(!t.is_empty() && t.len() <= 255, "bad branch");
        }
        Ok(())
    }
}

impl RunArtifact {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            ARTIFACT_KINDS.contains(&self.kind.as_str()),
            "an artifact is one of: {}",
            ARTIFACT_KINDS.join(", ")
        );
        ensure!(self.title.len() <= MAX_TITLE, "title is too long");
        if let Some(u) = &self.url {
            ensure!(
                u.len() <= 2048 && (u.starts_with("https://") || u.starts_with("http://")),
                "an artifact's url is an http(s) link"
            );
        }
        self.post.as_deref().map(check_id).transpose()?;
        self.comment.as_deref().map(check_id).transpose()?;
        ensure!(
            self.url.is_some() || self.post.is_some() || self.comment.is_some(),
            "an artifact needs a url, post or comment"
        );
        self.file.as_deref().map(check_id).transpose()?;
        ensure!(
            self.file.is_none() || self.post.is_some() || self.comment.is_some(),
            "an artifact's file is one attached to its comment or post"
        );
        ensure!(
            self.sha256.as_ref().is_none_or(|h| {
                self.file.is_some()
                    && h.len() == 64
                    && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }),
            "sha256 is the file's, as 64 lowercase hex digits"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BranchMode {
    #[default]
    Copy,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineAnchor {
    /// Index of the code block in the parent's body, from 0.
    pub block: u32,
    pub from_line: u32,
    pub to_line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStep {
    pub text: String,
    #[serde(default)]
    pub state: RunState,
}

/// A column of a list (a tracker): its own id so renaming keeps the values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListColumn {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub ty: ColumnType,
    /// The choices of a status or select column, in board order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    #[default]
    Text,
    /// One of `options`; the board groups by it.
    Status,
    Select,
    /// An account id.
    Person,
    /// YYYY-MM-DD.
    Date,
    Number,
    Check,
    /// A post, task, issue, PR or any URL.
    Link,
}

/// A node's terminals (feature `terminals`): on, or off and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOffer {
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One change to a space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Op {
    SpaceCreate {
        name: String,
        #[serde(default)]
        topic: String,
        #[serde(default)]
        space_kind: SpaceKind,
        /// A project space: goals, tasks board, milestones.
        #[serde(default)]
        project: bool,
        /// End-to-end encrypted (feature `e2ee`): the space is an MLS group
        /// of its members' devices and its words travel sealed. Fixed when
        /// the space is made. Left out when false, so older events keep
        /// their bytes.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        e2ee: bool,
    },
    SpaceUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        topic: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived: Option<bool>,
        /// The letters before a task's number, as in `WEB-12` (feature
        /// `tasks.numbers`): 1 to 8 capital letters or digits, starting
        /// with a letter. `""` goes back to letters from the space's name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_prefix: Option<String>,
    },
    MemberSet {
        account: String,
        role: Role,
    },
    MemberRemove {
        account: String,
    },
    PostCreate {
        post: String,
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        post_type: PostType,
        #[serde(default)]
        no_bump: bool,
        /// A server-driven card shown with the post (feature `cards`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Card>,
    },
    PostEdit {
        post: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        /// Replaces the post's card.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Card>,
    },
    PostSetState {
        post: String,
        state: PostState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
    },
    CommentCreate {
        comment: String,
        post: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        body: String,
        #[serde(default)]
        comment_kind: CommentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<LineAnchor>,
        /// A server-driven card shown with the comment (feature `cards`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Card>,
    },
    CommentEdit {
        comment: String,
        body: String,
    },
    /// Make a new post in this event's space from a comment and its replies.
    Branch {
        new_post: String,
        from_post: String,
        from_comment: String,
        title: String,
        #[serde(default)]
        mode: BranchMode,
    },
    TaskSet {
        task: String,
        post: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<i64>,
        #[serde(default)]
        status: TaskStatus,
        #[serde(default)]
        priority: u8,
        #[serde(default)]
        labels: Vec<String>,
        // The fields below came with `tasks.dependencies`. Each is left out
        // when unchanged, so events from before them keep their bytes (and
        // signatures), and an older app re-saving a task keeps its plan.
        /// When work starts (ms). Absent keeps the task's start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<i64>,
        /// A milestone: a zero-length task on its due date. Absent keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone: Option<bool>,
        /// The tasks this one waits for, all of them (`[]` clears). Absent
        /// keeps them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depends_on: Option<Vec<TaskDep>>,
        /// Fields to clear that have no empty value: "start",
        /// "estimate_minutes", and those of [`projects::TaskWork::CLEARABLE`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clear: Vec<String>,
        /// How long the work should take, in minutes (feature `workload`).
        /// Absent keeps the task's estimate, like `start`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        estimate_minutes: Option<u32>,
        /// Sprint, custom fields, epic, repeat (see [`projects`]): members of
        /// the `task_set` itself on the wire, each left out when absent.
        #[serde(flatten)]
        work: projects::TaskWork,
    },
    /// Create, change or close a sprint (a cycle): a time box tasks are
    /// planned in (feature `sprints`).
    SprintSet {
        sprint: String,
        name: String,
        /// When it starts and ends (ms).
        start: i64,
        end: i64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        goal: String,
        /// Closing it hands its open tasks to `move_open_to`, or to the
        /// backlog.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        closed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        move_open_to: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
    },
    /// Create, change, release or archive a version (a milestone) of the
    /// space's project, or of one epic in it: what tasks are meant for, and
    /// put off until (feature `tasks.versions`).
    VersionSet {
        version: String,
        /// `1.0.1`, or any other name.
        name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        /// The epic it's a version of. Absent: the whole space.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epic: Option<String>,
        /// When it should be out (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<i64>,
        /// Being worked on already, though earlier ones aren't released.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        started: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        released: bool,
        /// Releasing it hands its open tasks to `move_open_to`, or takes
        /// them out of any version (`unset_open`). With neither they stay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        move_open_to: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unset_open: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
    },
    /// Put a file or a link on the space's Docs & Files, or change what it
    /// is called, its note or its folder (feature `docs`). The file itself
    /// comes with a `doc_version`; `delete` takes it off again.
    DocSet {
        doc: String,
        doc_kind: docs::DocKind,
        name: String,
        /// A link's address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        /// Names joined by `/`; empty is the shelf itself.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        folder: String,
        /// The post it is talked about on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        /// Whose it was and when, when an integration brings it from another
        /// tool.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// A new version of a file on Docs & Files. The latest one not deleted
    /// is the file as it is now. Bringing an earlier one back is a new
    /// version with that one's file, named in `restores`.
    DocVersion {
        doc: String,
        version: String,
        file: FileRef,
        /// What changed.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restores: Option<String>,
        /// Whose it was and when, when an integration brings it from another
        /// tool.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// Create, change, archive or remove a custom task field of the space
    /// (feature `fields`). Removing one drops its values from every task.
    FieldDefSet {
        field: String,
        name: String,
        #[serde(rename = "type")]
        field_type: projects::FieldType,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Create or change a custom task status of the space (feature
    /// `fields`). Its category is what done-ness goes by: tasks in it take
    /// the category as their `status`, also when the category changes.
    StatusDefSet {
        status: String,
        name: String,
        category: TaskStatus,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        color: String,
        #[serde(default, skip_serializing_if = "is_zero64")]
        position: i64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
    },
    /// Create or change a goal: an outcome the space works toward, with
    /// tasks and posts linked to it (feature `goals`).
    GoalSet {
        goal: String,
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        description: String,
        /// Target date (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        #[serde(default)]
        status: GoalStatus,
        /// Set by hand, 0 to 100. Absent: worked out from the linked tasks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<u8>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
    },
    /// Link a task, a post or a version (`tasks.versions`) to a goal, or
    /// unlink it.
    GoalLink {
        goal: String,
        target: String,
        on: bool,
    },
    React {
        target: String,
        emoji: String,
        on: bool,
    },
    RunSet {
        run: String,
        post: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_comment: Option<String>,
        agent: String,
        state: RunState,
        #[serde(default)]
        steps: Vec<RunStep>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_comment: Option<String>,
        /// The node (a device id) the run is placed on. Moving a run to
        /// another node hands it off; only that node may then report progress.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    /// This device offers to run agents in the space (or stops offering).
    /// Any app, the server, or a headless `blastfurnace worker` can be a node.
    NodeSet {
        name: String,
        /// What it can run: names like "claude-code", "shell", "ollama".
        #[serde(default)]
        runners: Vec<String>,
        accepting: bool,
        /// How it can keep runs apart (feature `isolation`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        isolation: Vec<policy::Offer>,
        /// Whether its owner can open terminals on it (feature `terminals`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminals: Option<TerminalOffer>,
    },
    /// Who asked for a finished run accepts its result, or sends it back
    /// with a new request comment, which queues it again (feature `floor`).
    RunReview {
        run: String,
        verdict: ReviewVerdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// With `sent_back`: the new ask, a comment on the run's post.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_comment: Option<String>,
        /// With `sent_back`: the moment the reviewer points at, a check,
        /// a piece of its evidence and a time in it (feature `run.checks`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<ReviewAt>,
        /// With `sent_back`: remarks on lines of the run's diff (feature
        /// `run.diff`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<ReviewNote>,
    },
    /// Record a check on a run, or change one (by `check`): a test, build,
    /// lint or UI walkthrough and its evidence (feature `run.checks`). By
    /// the run's agent, its node or who asked for it.
    RunCheck {
        run: String,
        /// The check's id (`k_…`); the same id again changes it.
        check: String,
        name: String,
        /// test, build, lint, typecheck, ui, e2e, manual, ci or other.
        check_kind: String,
        /// running, pass, fail, skipped or error.
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finished_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        counts: Option<CheckCounts>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        evidence: Vec<CheckEvidence>,
    },
    /// What a run made, added to what it reported before (feature `floor`).
    RunArtifacts {
        run: String,
        artifacts: Vec<RunArtifact>,
    },
    /// Where a run's work happens: the sandbox it was given, how that
    /// stands, and what work was left when it ended (feature `sandboxes`).
    /// Signed by the node the run is placed on.
    RunSandbox {
        run: String,
        /// `sb_…`; another one replaces it (a run tried again).
        sandbox: String,
        /// Who provides it: a provider's name, or the node's.
        name: String,
        /// On a machine of the team's, not a cloud provider's.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        local: bool,
        /// One of [`SANDBOX_STATES`].
        state: String,
        /// When its time is up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ends_at: Option<i64>,
        /// The team's skills put in it, by name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<RunLeft>,
        /// What the node actually enforced (feature `isolation`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enforced: Option<policy::Enforced>,
        /// The run's own working copy on the node (feature `worktrees`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<RunWorktree>,
    },
    /// An agent's policy in this space: what its runs may use (feature
    /// `isolation`). Space admins set it; never the agent itself. Not
    /// sealed: the host enforces it.
    AgentPolicySet {
        agent: String,
        policy: policy::Policy,
    },
    /// Create or change a commission: agent runs in one space working
    /// toward one outcome (feature `commissions`).
    CommissionSet {
        commission: String,
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        brief: String,
        /// Who reviews the outcome. Absent: who made the commission.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        /// Its home post, in the same space.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
        /// true stops it (its queued runs don't start), false starts it
        /// again. Absent keeps it, so an edit never undoes a stop.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stopped: Option<bool>,
    },
    /// Put a run in a commission, or take it out. May come before the
    /// `run_set` that makes the run, so a new run is never seen outside it.
    CommissionRun {
        commission: String,
        run: String,
        on: bool,
    },
    /// The owner accepts the commission's outcome, or sends it back. The
    /// runs' own reviews are `run_review` events beside it.
    CommissionReview {
        commission: String,
        verdict: ReviewVerdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Create or change a list (a tracker of items with columns), like a
    /// spreadsheet the team and agents keep. Pinned to posts, calendar
    /// events or the space itself ("space").
    ListSet {
        list: String,
        name: String,
        #[serde(default)]
        columns: Vec<ListColumn>,
        /// table, list or board.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        view: String,
        /// The column a board groups by.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group_by: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pinned: Vec<String>,
        #[serde(default)]
        archived: bool,
    },
    /// Add or change an item: only the values given change ("" clears one),
    /// so people and agents can edit different cells at once.
    ListItemSet {
        item: String,
        list: String,
        #[serde(default)]
        values: std::collections::BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<i64>,
        #[serde(default)]
        removed: bool,
    },
    /// Tombstone a post or comment: its content is erased on every replica.
    Delete {
        target: String,
    },
    /// An MLS commit for an end-to-end encrypted space (feature `e2ee`),
    /// made in group epoch `epoch`; the host takes one commit per epoch, in
    /// its order. `add` and `remove` name the devices whose leaves it adds
    /// and removes, so the host can keep the roster without reading MLS;
    /// every device checks them against the commit itself.
    MlsCommit {
        epoch: u64,
        /// The MLS commit (a `PublicMessage`, TLS serialised, base64url).
        commit: String,
        /// The MLS welcome for the devices it adds (base64url).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        welcome: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove: Vec<String>,
    },
    /// Makes an encrypted space high-security (feature
    /// `e2ee.high_security`): from then on a device joins its group only
    /// when its account's device log approves it and a space admin signed
    /// that member's log into the space ([`Op::MemberVerify`]). It can't be
    /// turned off.
    SpaceHighSecurity {},
    /// A space admin vouches for a member's device log as it was (feature
    /// `e2ee.high_security`): generation `gen`, `n` entries, entry `n - 1`
    /// with head `head`. The admin verified that person first.
    MemberVerify {
        account: String,
        gen: u64,
        n: u64,
        head: String,
    },
    /// Attach a file to a post or comment, or take it off (`on: false`).
    /// The file was uploaded to the host first (feature `files.attachments`).
    Attach {
        target: String,
        file: FileRef,
        on: bool,
    },
    /// Make, change or remove a custom role, or override a built-in role's
    /// permissions in this space (feature `roles`; see [`perms`]). A
    /// built-in role's id is its name, and its override has only `allow`
    /// and `deny`.
    RoleSet {
        role: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        name: String,
        /// `#rrggbb`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        /// 1 to 999, higher outranks lower. Custom roles only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<u32>,
        /// People may @mention the role by its id.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mentionable: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allow: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deny: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Give a member a custom role, or take it away (feature `roles`).
    RoleAssign {
        account: String,
        role: String,
        on: bool,
    },
    /// A moderator's act, kept on the space's moderation log (feature
    /// `moderation`).
    Moderate {
        action: perms::ModAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// `timeout`: when it ends (ms since 1970, the moderator's clock).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// `slow_mode`: seconds between one person's posts and comments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seconds: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// `ban`: how many hours of their words the `delete` events that
        /// follow take away.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delete_hours: Option<u32>,
    },
    /// Add, replace or remove the space's custom emoji or sticker `:name:`
    /// (feature `emoji`). The image was uploaded to the host first.
    EmojiSet {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<FileRef>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sticker: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Start a poll on a post, or close it (feature `polls`). Once made,
    /// only `closed` changes.
    PollSet {
        poll: String,
        post: String,
        question: String,
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi: bool,
        /// Votes go to the host, not the log; the host keeps the tally
        /// and never shows who voted for what.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        anonymous: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closes_at: Option<i64>,
        #[serde(default)]
        results: perms::PollResults,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        closed: bool,
    },
    /// Vote in a poll that isn't anonymous, replacing this account's
    /// earlier vote; no choices takes the vote back (feature `polls`).
    PollVote {
        poll: String,
        #[serde(default)]
        choices: Vec<u8>,
    },
    /// Ask for sign-off on a post, or change the ask (feature `signoffs`).
    /// The first one makes it; a later one, by whoever asked or a holder of
    /// `manage.posts`, moves `due_at`, cancels it, or with `again` starts a
    /// new round, where everyone signs anew.
    SignoffSet {
        signoff: String,
        post: String,
        /// What people are asked to approve.
        ask: String,
        rules: Vec<signoff::Rule>,
        /// The space's saved rules it follows, word for word.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        policy: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due_at: Option<i64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        again: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancelled: bool,
    },
    /// Answer a sign-off, replacing this account's answer of the round.
    /// `digest` is the fingerprint of what was read (feature `signoffs`).
    SignoffAnswer {
        signoff: String,
        round: u32,
        digest: String,
        decision: signoff::Decision,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
    },
    /// Save, change or remove rules a space's sign-offs can follow
    /// (feature `signoffs`; needs `manage.space`).
    SignoffPolicySet {
        policy: String,
        name: String,
        rules: Vec<signoff::Rule>,
        /// How long people get, when whoever asks sets no date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due_days: Option<u32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Start, stop, log or change one of the author's own time entries on
    /// a task or a post (feature `time`). `minutes` left out means a timer
    /// that is running; only the author changes their entries.
    TimeSet {
        entry: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        /// When the time began (ms).
        started_at: i64,
        /// 1 to 1440; absent while the timer runs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minutes: Option<u32>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
    },
    /// Take a time entry off: its author's own, or anyone's with
    /// `manage.posts` (feature `time`).
    TimeDelete {
        entry: String,
    },
    /// Log time already spent (feature `time`, version 2), where a
    /// [`Op::TimeSet`] can't say it: for someone else in the space, or on
    /// the space itself, with neither a task nor a post. Sent again, it
    /// changes the entry.
    TimeAdd {
        entry: String,
        /// Whose time it is. Absent: the author's, or with `from` that of
        /// someone who has no account here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        started_at: i64,
        minutes: u32,
        /// The day it counts for (`YYYY-MM-DD`), when only that is known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        day: Option<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// Say a few words about a post or comment (feature `boosts`): a
    /// reaction in words, at most [`progress::MAX_BOOST`] characters.
    BoostAdd {
        boost: String,
        target: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// Take a boost back: one's own, or anyone's with `manage.posts`.
    BoostRemove {
        boost: String,
    },
    /// Make or change a list of tasks (feature `tasks.lists`). With
    /// `parent` it is a group inside another list. Removing one leaves its
    /// tasks in no list.
    TaskListSet {
        list: String,
        name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        /// `#rrggbb`, or empty.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        color: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero64")]
        position: i64,
        /// The post it is talked about on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        archived: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Put a task in a list, at a place in its order, or in none.
    TaskPlace {
        task: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        list: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero64")]
        position: i64,
    },
    /// Put a piece of the project on the space's hill chart, or take it off
    /// (feature `hills`): one of a task list, a task or a version.
    HillSet {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        list: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Move pieces on the hill, 0 (not begun) over 50 (the top) to 100
    /// (done), and say why. Each move is kept: together they are the
    /// chart's history. The author sending one again changes its note only.
    HillMove {
        update: String,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        positions: std::collections::BTreeMap<String, u8>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        /// The post it is talked about on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// Show the space's gauge, or hide it (feature `gauges`; space admins).
    GaugeSet {
        on: bool,
    },
    /// Say how far along the project is, 0 to 100, and how it is going.
    /// Each is kept. The author sending one again changes its note only.
    GaugeMove {
        update: String,
        position: u8,
        #[serde(default)]
        status: progress::Health,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<origin::Origin>,
    },
    /// Take back a gauge update: its author's own, or anyone's with
    /// `manage.posts`.
    GaugeRemove {
        update: String,
    },
    /// Links two tasks of a space (feature `tasks.numbers`): `related`,
    /// shown on both, or `duplicate`: `task` repeats `other`, and is
    /// closed (cancelled) pointing at it. `remove` takes the link off (a
    /// duplicate stays closed).
    TaskLink {
        task: String,
        other: String,
        link: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
    /// A view of a space's tasks that everyone in it shares (feature
    /// `tasks.views`): a filter, how to group and how to sort. Anyone who
    /// can change tasks makes one; its maker or a space admin changes or
    /// removes it.
    ViewSet {
        view: String,
        name: String,
        #[serde(default)]
        filter: TaskFilter,
        /// One of [`VIEW_GROUPS`]; empty: none.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        group_by: String,
        /// One of [`VIEW_SORTS`]; empty: by number.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        sort: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// Follow a shared view, or stop (`off`): the author's own choice
    /// (feature `tasks.views`).
    ViewFollow {
        view: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        off: bool,
    },
    /// A space's triage (feature `tasks.triage`), set by a space admin:
    /// when `on`, a task that an agent, a guest or a bridge makes waits in
    /// triage until someone accepts, declines or snoozes it. `rota`
    /// takes turns being on duty, `rota_days` each (7 if absent);
    /// `rules` decide on a task as it arrives, the first that matches.
    TriageSet {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        on: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rota: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rota_days: Option<u32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<TriageRule>,
    },
    /// Which of a space's threads get blockchain proofs (feature
    /// `anchoring.switches`), set by a space admin: for the space, or for
    /// one `section` of it. Without `mode`, the space follows the server's
    /// default again, and a section its space. Every change stays in the
    /// log, so a stretch without proofs has a signed reason.
    AnchoringSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section: Option<ProofSection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<ProofMode>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
    },
    /// Decide on a task waiting in triage (feature `tasks.triage`):
    /// `accept` (it joins the space's tasks), `decline` (it's cancelled)
    /// or `snooze` (out of the queue until `until`). Duplicates are
    /// marked with `task_link`, which takes them out of triage.
    TaskTriage {
        task: String,
        decision: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    /// A space's sprint schedule (feature `sprints.schedule`), set by a
    /// space admin. Sprint k starts `anchor` + k × (`length_days` +
    /// `cooldown_days`) days, at midnight in `time_zone`, and lasts
    /// `length_days`; while `on`, the server keeps the current and
    /// `ahead` next sprints made, and closes each as it ends, moving its
    /// open tasks to the next ([`sprint_window`]).
    SprintScheduleSet {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        on: bool,
        length_days: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cooldown_days: Option<u32>,
        /// The first sprint's start date, `YYYY-MM-DD`; its weekday is
        /// the start day.
        anchor: String,
        /// An IANA name such as `Asia/Tokyo`.
        time_zone: String,
        /// Sprints made ahead of the current one: 1 to 4 (1 if absent).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ahead: Option<u8>,
    },
    /// How a space's subtasks and their parents close each other
    /// (feature `tasks.subtask_rules`), set by a space admin.
    /// `close_parent`: when a task's last open subtask is done, the parent
    /// is done. `close_subtasks`: when a parent is done or cancelled, its
    /// open subtasks are too.
    TaskRulesSet {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        close_parent: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        close_subtasks: bool,
    },
}

/// Sprint `k` of a schedule ([`Op::SprintScheduleSet`]): its start and end
/// in ms. An unknown time zone counts as UTC.
pub fn sprint_window(
    anchor: &str,
    time_zone: &str,
    length_days: u32,
    cooldown_days: u32,
    k: i64,
) -> Result<(i64, i64)> {
    let d: jiff::civil::Date = anchor.parse()?;
    let tz = jiff::tz::TimeZone::get(time_zone).unwrap_or(jiff::tz::TimeZone::UTC);
    let period = i64::from(length_days + cooldown_days);
    let start = d.checked_add(jiff::Span::new().days(k * period))?;
    let end = start.checked_add(jiff::Span::new().days(i64::from(length_days)))?;
    let ms = |x: jiff::civil::Date| -> Result<i64> {
        let dt = x.to_datetime(jiff::civil::Time::midnight());
        Ok(tz.to_ambiguous_timestamp(dt).compatible()?.as_millisecond())
    };
    Ok((ms(start)?, ms(end)?))
}

/// The sprint of a schedule going on at `now`, or the last one before it
/// (during a cooldown); -1 before the first.
pub fn sprint_at(
    anchor: &str,
    time_zone: &str,
    length_days: u32,
    cooldown_days: u32,
    now: i64,
) -> Result<i64> {
    let (s0, _) = sprint_window(anchor, time_zone, length_days, cooldown_days, 0)?;
    if now < s0 {
        return Ok(-1);
    }
    let period = i64::from(length_days + cooldown_days).max(1) * 86_400_000;
    let mut k = (now - s0) / period;
    // Clock changes move a start by an hour: settle on the right one.
    while k > 0 && sprint_window(anchor, time_zone, length_days, cooldown_days, k)?.0 > now {
        k -= 1;
    }
    while sprint_window(anchor, time_zone, length_days, cooldown_days, k + 1)?.0 <= now {
        k += 1;
    }
    Ok(k)
}

/// One rule of a space's triage ([`Op::TriageSet`]): when a task arrives
/// with any of `labels`, and a title that has every word of `text`, it is
/// given `owner` and `priority` and then `decision` (`accept`, `decline`,
/// or empty to leave it waiting).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TriageRule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
}

impl TriageRule {
    /// Whether a task with this title and these labels matches.
    pub fn matches(&self, title: &str, labels: &[String]) -> bool {
        let t = title.to_lowercase();
        (self.labels.is_empty() || labels.iter().any(|l| self.labels.contains(l)))
            && self
                .text
                .split_whitespace()
                .all(|w| t.contains(&w.to_lowercase()))
    }
}

/// Which tasks a shared view shows ([`Op::ViewSet`]). Every member left
/// empty matches everything; within a member any value matches.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskFilter {
    /// `todo`, `doing`, `done`, `cancelled`, or a custom status id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status: Vec<String>,
    /// Account ids; `me` is whoever looks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// 0 none, 1 urgent to 4 low.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priority: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprint: Option<String>,
    /// Tasks meant for this version, put off or not (`tasks.versions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Due in at most this many days (overdue ones included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_within_days: Option<u32>,
    /// Words the title has, case-blind.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Done and cancelled tasks too, when `status` doesn't name them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_closed: bool,
}

/// What a shared view may group by.
pub const VIEW_GROUPS: &[&str] = &["status", "owner", "priority", "label", "sprint", "version"];
/// What a shared view may sort by.
pub const VIEW_SORTS: &[&str] = &["number", "priority", "due", "updated", "title"];

/// What [`Op::TaskLink`] may say.
pub const TASK_LINKS: &[&str] = &["related", "duplicate"];

/// A space's task prefix until one is set: the first letters of up to
/// three words of its name (`Web Team` → `WT`), or the first three letters
/// of a one-word name (`Kiln` → `KIL`); `T` when the name has no latin
/// letters.
pub fn default_task_prefix(name: &str) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.starts_with(|c: char| c.is_ascii_alphabetic()))
        .map(|w| w.to_ascii_uppercase())
        .collect();
    let p: String = match words.len() {
        0 => "T".into(),
        1 => words[0].chars().take(3).collect(),
        _ => words
            .iter()
            .take(3)
            .filter_map(|w| w.chars().next())
            .collect(),
    };
    p
}

/// Whether `p` is a task prefix a space may set.
pub fn task_prefix_ok(p: &str) -> bool {
    (1..=8).contains(&p.len())
        && p.starts_with(|c: char| c.is_ascii_uppercase())
        && p.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// The longest one time entry may be, in minutes (a day).
pub const MAX_TIME_MINUTES: u32 = 1440;

/// A server-driven card: structured facts and buttons shown with a post or
/// comment, so an app can show something it has no special screen for.
/// Each action names a client action and its parameters; an app shows the
/// buttons whose action it knows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    /// What the card is about, such as `pull_request`, `build` or `digest`.
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<CardField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<CardAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardField {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardAction {
    /// Unique within the card.
    pub id: String,
    pub label: String,
    /// A client action, such as `forge_action` or `resolve`.
    pub action: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub params: serde_json::Value,
}

/// The client actions a card button may name (spec §5.13): the ones that are
/// safe to run from a button press, because each only acts on the post the
/// card is on (or only reads). Server-made cards use these; a writer's card
/// can't name `delete`, `member_remove`, `sign_out` or any other action.
/// New events only ([`Card::check_actions`]); events signed before this rule
/// still verify and apply.
pub const CARD_ACTIONS: &[&str] = &[
    "ai_borrow_answer",
    "app_action",
    "automod_review",
    "basecamp_action",
    "event_rsvp",
    "forge_action",
    "form_submissions",
    "mcp_answer",
    "meeting_tasks",
    "poll_vote",
    "react",
    "resolve",
    "run_permission",
    "skill_review",
    "t3_action",
    "tool_action",
    "voice_join",
    "workflow_answer",
];

impl Card {
    /// Every button names an action from [`CARD_ACTIONS`]. Checked when an
    /// event is made and when a host takes a new one, not when an event is
    /// verified or replayed, so cards signed before the rule stay valid.
    pub fn check_actions(&self) -> Result<()> {
        for a in &self.actions {
            ensure!(
                CARD_ACTIONS.contains(&a.action.as_str()),
                "card: a button can't run `{}`; card buttons may run {}",
                a.action,
                CARD_ACTIONS.join(", ")
            );
        }
        Ok(())
    }

    /// No field's value is a link of a blocked scheme (`javascript:`,
    /// `data:`, `file:` and the like; see [`links`]). New events only, like
    /// [`Card::check_actions`].
    pub fn check_links(&self) -> Result<()> {
        for f in &self.fields {
            links::check_value(&f.value)?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let word = |w: &str, max: usize| {
            !w.is_empty()
                && w.len() <= max
                && w.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        };
        ensure!(word(&self.kind, 40), "card: bad kind");
        ensure!(
            !self.title.trim().is_empty() && self.title.len() <= 200,
            "card: title is empty or too long"
        );
        ensure!(self.fields.len() <= 20, "card: at most 20 fields");
        for f in &self.fields {
            ensure!(
                !f.label.trim().is_empty() && f.label.len() <= 60 && f.value.len() <= 500,
                "card: a field's label is empty or too long, or its value is too long"
            );
        }
        ensure!(self.actions.len() <= 8, "card: at most 8 actions");
        let mut ids = std::collections::HashSet::new();
        for a in &self.actions {
            ensure!(
                word(&a.id, 40) && ids.insert(&a.id),
                "card: bad or repeated action id"
            );
            ensure!(word(&a.action, 60), "card: bad action name");
            ensure!(
                !a.label.trim().is_empty() && a.label.len() <= 60,
                "card: an action's label is empty or too long"
            );
            ensure!(
                a.params.is_null() || a.params.is_object(),
                "card: action params are an object"
            );
            ensure!(
                a.params.to_string().len() <= 2_000,
                "card: action params are too big"
            );
        }
        Ok(())
    }

    /// The card's free text, for the firewall.
    pub fn texts_mut(&mut self) -> Vec<&mut String> {
        std::iter::once(&mut self.title)
            .chain(
                self.fields
                    .iter_mut()
                    .flat_map(|f| [&mut f.label, &mut f.value]),
            )
            .chain(self.actions.iter_mut().map(|a| &mut a.label))
            .collect()
    }
}

impl Op {
    /// Rules for events being made now, on top of [`Op::validate`], which
    /// every event (old ones too) must pass: card buttons may only name
    /// [`CARD_ACTIONS`].
    pub fn check_new(&self) -> Result<()> {
        match self {
            Op::PostCreate { card: Some(c), .. }
            | Op::PostEdit { card: Some(c), .. }
            | Op::CommentCreate { card: Some(c), .. } => {
                c.check_actions()?;
                c.check_links()
            }
            _ => Ok(()),
        }
    }

    /// Every piece of free text in the op, for the firewall.
    pub fn texts_mut(&mut self) -> Vec<&mut String> {
        match self {
            Op::SpaceCreate { name, topic, .. } => vec![name, topic],
            Op::SpaceUpdate { name, topic, .. } => {
                name.iter_mut().chain(topic.iter_mut()).collect()
            }
            Op::PostCreate {
                title, body, card, ..
            } => {
                let mut v = vec![title, body];
                v.extend(card.iter_mut().flat_map(Card::texts_mut));
                v
            }
            Op::PostEdit {
                title, body, card, ..
            } => title
                .iter_mut()
                .chain(body.iter_mut())
                .chain(card.iter_mut().flat_map(Card::texts_mut))
                .collect(),
            Op::CommentCreate { body, card, .. } => {
                let mut v = vec![body];
                v.extend(card.iter_mut().flat_map(Card::texts_mut));
                v
            }
            Op::CommentEdit { body, .. } => vec![body],
            Op::Branch { title, .. } => vec![title],
            Op::TaskSet { title, work, .. } => {
                std::iter::once(title).chain(work.texts_mut()).collect()
            }
            Op::SprintSet { name, goal, .. } => vec![name, goal],
            Op::VersionSet { name, note, .. } => vec![name, note],
            Op::DocSet {
                name,
                note,
                folder,
                from,
                ..
            } => [name, note, folder]
                .into_iter()
                .chain(from.iter_mut().map(|f| &mut f.name))
                .collect(),
            Op::DocVersion {
                file, note, from, ..
            } => [&mut file.name, note]
                .into_iter()
                .chain(from.iter_mut().map(|f| &mut f.name))
                .collect(),
            Op::FieldDefSet { name, options, .. } => {
                std::iter::once(name).chain(options.iter_mut()).collect()
            }
            Op::StatusDefSet { name, .. } => vec![name],
            Op::GoalSet {
                title, description, ..
            } => vec![title, description],
            Op::RunSet { steps, summary, .. } => steps
                .iter_mut()
                .map(|x| &mut x.text)
                .chain(summary.iter_mut())
                .collect(),
            Op::RunReview { note, notes, .. } => note
                .iter_mut()
                .chain(notes.iter_mut().flat_map(|n| [&mut n.path, &mut n.text]))
                .collect(),
            Op::CommissionReview { note, .. } => note.iter_mut().collect(),
            Op::CommissionSet { title, brief, .. } => vec![title, brief],
            Op::RunCheck {
                name,
                summary,
                command,
                evidence,
                ..
            } => std::iter::once(name)
                .chain(summary.iter_mut())
                .chain(command.iter_mut())
                .chain(evidence.iter_mut().flat_map(|e| {
                    std::iter::once(&mut e.title)
                        .chain(e.device.iter_mut())
                        .chain(e.markers.iter_mut().map(|m| &mut m.label))
                }))
                .collect(),
            Op::RunArtifacts { artifacts, .. } => {
                artifacts.iter_mut().map(|a| &mut a.title).collect()
            }
            Op::RunSandbox {
                name,
                skills,
                left,
                worktree,
                ..
            } => std::iter::once(name)
                .chain(skills.iter_mut())
                .chain(left.iter_mut().flat_map(|l| l.branch.iter_mut()))
                .chain(
                    worktree
                        .iter_mut()
                        .flat_map(|w| [&mut w.branch, &mut w.base]),
                )
                .collect(),
            Op::ListSet { name, columns, .. } => std::iter::once(name)
                .chain(columns.iter_mut().map(|c| &mut c.name))
                .collect(),
            Op::ListItemSet { values, .. } => values.values_mut().collect(),
            Op::Attach { file, .. } => vec![&mut file.name],
            Op::RoleSet { name, .. } => vec![name],
            Op::Moderate { reason, .. } => reason.iter_mut().collect(),
            Op::PollSet {
                question, options, ..
            } => std::iter::once(question)
                .chain(options.iter_mut())
                .collect(),
            Op::SignoffSet { ask, rules, .. } => std::iter::once(ask)
                .chain(rules.iter_mut().map(|r| &mut r.label))
                .collect(),
            Op::SignoffAnswer { note, .. } => vec![note],
            Op::SignoffPolicySet { name, rules, .. } => std::iter::once(name)
                .chain(rules.iter_mut().map(|r| &mut r.label))
                .collect(),
            Op::TimeSet { note, .. } => vec![note],
            Op::TimeAdd { note, from, .. }
            | Op::HillMove { note, from, .. }
            | Op::GaugeMove { note, from, .. } => std::iter::once(note)
                .chain(from.iter_mut().map(|f| &mut f.name))
                .collect(),
            Op::BoostAdd { text, from, .. } => std::iter::once(text)
                .chain(from.iter_mut().map(|f| &mut f.name))
                .collect(),
            Op::TaskListSet { name, note, .. } => vec![name, note],
            Op::ViewSet { name, filter, .. } => vec![name, &mut filter.text],
            Op::TriageSet { rules, .. } => rules.iter_mut().map(|r| &mut r.text).collect(),
            Op::AnchoringSet { note, .. } => vec![note],
            _ => vec![],
        }
    }

    /// Secrets anywhere in the op's text.
    pub fn secrets(&self) -> Vec<firewall::Finding> {
        let mut c = self.clone();
        c.texts_mut()
            .into_iter()
            .flat_map(|t| firewall::scan(t))
            .collect()
    }

    /// Replaces every secret in the op's text with a marker; returns what it found.
    pub fn redact_secrets(&mut self) -> Vec<firewall::Finding> {
        let mut all = Vec::new();
        for t in self.texts_mut() {
            let (r, f) = firewall::redact(t);
            if !f.is_empty() {
                *t = r;
                all.extend(f);
            }
        }
        all
    }

    pub fn name(&self) -> &'static str {
        match self {
            Op::SpaceCreate { .. } => "space_create",
            Op::SpaceUpdate { .. } => "space_update",
            Op::MemberSet { .. } => "member_set",
            Op::MemberRemove { .. } => "member_remove",
            Op::PostCreate { .. } => "post_create",
            Op::PostEdit { .. } => "post_edit",
            Op::PostSetState { .. } => "post_set_state",
            Op::CommentCreate { .. } => "comment_create",
            Op::CommentEdit { .. } => "comment_edit",
            Op::Branch { .. } => "branch",
            Op::TaskSet { .. } => "task_set",
            Op::SprintSet { .. } => "sprint_set",
            Op::VersionSet { .. } => "version_set",
            Op::DocSet { .. } => "doc_set",
            Op::DocVersion { .. } => "doc_version",
            Op::FieldDefSet { .. } => "field_def_set",
            Op::StatusDefSet { .. } => "status_def_set",
            Op::GoalSet { .. } => "goal_set",
            Op::GoalLink { .. } => "goal_link",
            Op::React { .. } => "react",
            Op::RunSet { .. } => "run_set",
            Op::NodeSet { .. } => "node_set",
            Op::RunReview { .. } => "run_review",
            Op::RunArtifacts { .. } => "run_artifacts",
            Op::RunCheck { .. } => "run_check",
            Op::RunSandbox { .. } => "run_sandbox",
            Op::AgentPolicySet { .. } => "agent_policy_set",
            Op::CommissionSet { .. } => "commission_set",
            Op::CommissionRun { .. } => "commission_run",
            Op::CommissionReview { .. } => "commission_review",
            Op::ListSet { .. } => "list_set",
            Op::ListItemSet { .. } => "list_item_set",
            Op::Delete { .. } => "delete",
            Op::MlsCommit { .. } => "mls_commit",
            Op::SpaceHighSecurity {} => "space_high_security",
            Op::MemberVerify { .. } => "member_verify",
            Op::Attach { .. } => "attach",
            Op::RoleSet { .. } => "role_set",
            Op::RoleAssign { .. } => "role_assign",
            Op::Moderate { .. } => "moderate",
            Op::EmojiSet { .. } => "emoji_set",
            Op::PollSet { .. } => "poll_set",
            Op::PollVote { .. } => "poll_vote",
            Op::SignoffSet { .. } => "signoff_set",
            Op::SignoffAnswer { .. } => "signoff_answer",
            Op::SignoffPolicySet { .. } => "signoff_policy_set",
            Op::TimeSet { .. } => "time_set",
            Op::TimeDelete { .. } => "time_delete",
            Op::TimeAdd { .. } => "time_add",
            Op::BoostAdd { .. } => "boost_add",
            Op::BoostRemove { .. } => "boost_remove",
            Op::TaskListSet { .. } => "task_list_set",
            Op::TaskPlace { .. } => "task_place",
            Op::HillSet { .. } => "hill_set",
            Op::HillMove { .. } => "hill_move",
            Op::GaugeSet { .. } => "gauge_set",
            Op::GaugeMove { .. } => "gauge_move",
            Op::GaugeRemove { .. } => "gauge_remove",
            Op::TaskLink { .. } => "task_link",
            Op::ViewSet { .. } => "view_set",
            Op::ViewFollow { .. } => "view_follow",
            Op::TriageSet { .. } => "triage_set",
            Op::AnchoringSet { .. } => "anchoring_set",
            Op::SprintScheduleSet { .. } => "sprint_schedule_set",
            Op::TaskRulesSet { .. } => "task_rules_set",
            Op::TaskTriage { .. } => "task_triage",
        }
    }

    /// Ops that carry words, which travel sealed in an encrypted space.
    pub fn sealable(&self) -> bool {
        matches!(
            self,
            Op::PostCreate { .. }
                | Op::PostEdit { .. }
                | Op::CommentCreate { .. }
                | Op::CommentEdit { .. }
                | Op::Branch { .. }
                | Op::TaskSet { .. }
                | Op::GoalSet { .. }
                | Op::RunSet { .. }
                | Op::RunReview { .. }
                | Op::RunArtifacts { .. }
                | Op::RunCheck { .. }
                | Op::RunSandbox { .. }
                | Op::CommissionSet { .. }
                | Op::CommissionReview { .. }
                | Op::ListSet { .. }
                | Op::ListItemSet { .. }
                | Op::TimeAdd { .. }
                | Op::BoostAdd { .. }
                | Op::TimeSet { .. }
                | Op::DocSet { .. }
        )
    }

    /// The op as a sealed event shows it: every word empty, no card and no
    /// line anchor. Ids, kinds, times, states and structure stay.
    pub fn seal_view(&self) -> Op {
        let mut o = self.clone();
        for t in o.texts_mut() {
            t.clear();
        }
        match &mut o {
            Op::PostCreate { card, .. } | Op::PostEdit { card, .. } => *card = None,
            Op::CommentCreate { card, anchor, .. } => {
                *card = None;
                *anchor = None;
            }
            // A link is words too; a fixed one keeps the op valid.
            Op::RunArtifacts { artifacts, .. } => {
                for a in artifacts {
                    if a.url.is_some() {
                        a.url = Some(e2ee::SEALED_URL.into());
                    }
                }
            }
            Op::DocSet { url, .. } => {
                if url.is_some() {
                    *url = Some(e2ee::SEALED_URL.into());
                }
            }
            Op::RunCheck { evidence, .. } => {
                for e in evidence {
                    if e.url.is_some() {
                        e.url = Some(e2ee::SEALED_URL.into());
                    }
                }
            }
            _ => {}
        }
        o
    }

    /// The op with every word set to `text` (what a replica applies for a
    /// sealed event it can't decrypt).
    pub fn fill_texts(&self, text: &str) -> Op {
        let mut o = self.clone();
        for t in o.texts_mut() {
            *t = text.to_string();
        }
        o
    }

    /// [`Op::validate`] for the outer op of a sealed event: it must be one
    /// that carries words, with its words taken out, and valid once they're
    /// filled in.
    pub fn validate_sealed(&self) -> Result<()> {
        ensure!(self.sealable(), "a {} can't be sealed", self.name());
        ensure!(
            *self == self.seal_view(),
            "a sealed event's op must not carry words"
        );
        self.fill_texts("x").validate()
    }

    /// Size and shape checks that don't need any state.
    pub fn validate(&self) -> Result<()> {
        fn title(t: &str) -> Result<()> {
            ensure!(!t.trim().is_empty(), "title is empty");
            ensure!(t.len() <= MAX_TITLE, "title is too long");
            Ok(())
        }
        fn body(b: &str) -> Result<()> {
            ensure!(b.len() <= MAX_BODY, "body is too long");
            Ok(())
        }
        match self {
            Op::SpaceCreate { name, topic, .. } => {
                title(name)?;
                body(topic)
            }
            Op::SpaceUpdate {
                name,
                topic,
                task_prefix,
                ..
            } => {
                if let Some(n) = name {
                    title(n)?;
                }
                if let Some(p) = task_prefix.as_deref().filter(|p| !p.is_empty()) {
                    ensure!(
                        task_prefix_ok(p),
                        "a task prefix is 1 to 8 capital letters or digits, starting with a letter"
                    );
                }
                body(topic.as_deref().unwrap_or(""))
            }
            Op::MemberSet { account, .. } | Op::MemberRemove { account } => check_id(account),
            Op::NodeSet {
                name,
                runners,
                isolation,
                terminals,
                ..
            } => {
                ensure!(
                    terminals
                        .as_ref()
                        .is_none_or(|t| t.reason.as_ref().is_none_or(|r| r.len() <= 300)),
                    "a node's terminals reason is at most 300 bytes"
                );
                ensure!(
                    !name.trim().is_empty() && name.len() <= 100,
                    "a node needs a short name"
                );
                ensure!(
                    isolation.len() <= 16,
                    "invalid: at most 16 isolation levels"
                );
                for o in isolation {
                    o.validate()?;
                }
                ensure!(
                    runners.len() <= 32 && runners.iter().all(|r| !r.is_empty() && r.len() <= 64),
                    "bad runners"
                );
                Ok(())
            }
            Op::PostCreate {
                post,
                title: t,
                body: b,
                card,
                ..
            } => {
                check_id(post)?;
                title(t)?;
                card.as_ref().map(Card::validate).transpose()?;
                body(b)
            }
            Op::PostEdit {
                post,
                title: t,
                body: b,
                card,
            } => {
                check_id(post)?;
                card.as_ref().map(Card::validate).transpose()?;
                if let Some(t) = t {
                    title(t)?;
                }
                body(b.as_deref().unwrap_or(""))
            }
            Op::PostSetState { post, answer, .. } => {
                check_id(post)?;
                answer.as_deref().map(check_id).transpose().map(|_| ())
            }
            Op::CommentCreate {
                comment,
                post,
                parent,
                body: b,
                anchor,
                card,
                ..
            } => {
                check_id(comment)?;
                check_id(post)?;
                card.as_ref().map(Card::validate).transpose()?;
                if let Some(p) = parent {
                    check_id(p)?;
                }
                ensure!(!b.trim().is_empty(), "comment is empty");
                if let Some(a) = anchor {
                    ensure!(a.from_line <= a.to_line, "bad line range");
                }
                body(b)
            }
            Op::CommentEdit { comment, body: b } => {
                check_id(comment)?;
                ensure!(!b.trim().is_empty(), "comment is empty");
                body(b)
            }
            Op::Branch {
                new_post,
                from_post,
                from_comment,
                title: t,
                ..
            } => {
                check_id(new_post)?;
                check_id(from_post)?;
                check_id(from_comment)?;
                title(t)
            }
            Op::TaskSet {
                task,
                post,
                comment,
                title: t,
                owner,
                priority,
                labels,
                depends_on,
                clear,
                estimate_minutes,
                work,
                ..
            } => {
                check_id(task)?;
                check_id(post)?;
                if let Some(c) = comment {
                    check_id(c)?;
                }
                if let Some(o) = owner {
                    check_id(o)?;
                }
                title(t)?;
                ensure!(*priority <= 3, "priority is 0 to 3");
                ensure!(
                    labels.len() <= 20 && labels.iter().all(|l| l.len() <= 40),
                    "too many labels"
                );
                if let Some(deps) = depends_on {
                    ensure!(deps.len() <= 50, "a task waits for at most 50 others");
                    let mut seen = std::collections::HashSet::new();
                    for d in deps {
                        check_id(&d.task)?;
                        ensure!(d.task != *task, "a task can't wait for itself");
                        ensure!(seen.insert(d.task.as_str()), "a dependency is listed twice");
                        ensure!(
                            (-365..=365).contains(&d.lag_days),
                            "lag is -365 to 365 days"
                        );
                    }
                }
                if let Some(p) = &work.parent {
                    ensure!(p != task, "a task can't be its own parent");
                }
                if let (Some(of), Some(n)) = (&work.repeat_of, work.occurrence) {
                    ensure!(
                        *task == projects::occurrence_id(of, n),
                        "an occurrence's id is occurrence_id(repeat_of, occurrence)"
                    );
                }
                ensure!(
                    clear.iter().all(|c| c == "start"
                        || c == "estimate_minutes"
                        || projects::TaskWork::CLEARABLE.contains(&c.as_str())),
                    "only start, estimate_minutes, {} can be cleared",
                    projects::TaskWork::CLEARABLE.join(", ")
                );
                ensure!(
                    estimate_minutes.is_none_or(|m| (1..=100_000).contains(&m)),
                    "an estimate is 1 to 100000 minutes"
                );
                work.validate()
            }
            Op::SprintSet {
                sprint,
                name,
                start,
                end,
                goal,
                closed,
                move_open_to,
                ..
            } => projects::check_sprint(
                sprint,
                name,
                *start,
                *end,
                goal,
                move_open_to.as_deref(),
                *closed,
            ),
            Op::VersionSet {
                version,
                name,
                note,
                epic,
                target,
                released,
                move_open_to,
                unset_open,
                ..
            } => projects::check_version(
                version,
                name,
                note,
                epic.as_deref(),
                *target,
                *released,
                move_open_to.as_deref(),
                *unset_open,
            ),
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
                post.as_deref().map(check_id).transpose()?;
                from.iter().try_for_each(origin::Origin::validate)?;
                docs::check_doc(doc, *doc_kind, name, url.as_deref(), note, folder)
            }
            Op::DocVersion {
                doc,
                version,
                file,
                note,
                restores,
                from,
            } => {
                from.iter().try_for_each(origin::Origin::validate)?;
                check_id(doc)?;
                check_id(version)?;
                ensure!(
                    version.starts_with("dv_"),
                    "a doc version's id starts with dv_"
                );
                if let Some(r) = restores {
                    check_id(r)?;
                    ensure!(r != version, "a version can't restore itself");
                }
                ensure!(
                    note.len() <= docs::MAX_NOTE,
                    "a note is at most {} bytes",
                    docs::MAX_NOTE
                );
                file.validate()
            }
            Op::FieldDefSet {
                field,
                name,
                field_type,
                options,
                ..
            } => projects::check_field_def(field, name, *field_type, options),
            Op::StatusDefSet {
                status,
                name,
                color,
                ..
            } => projects::check_status_def(status, name, color),
            Op::GoalSet {
                goal,
                title: t,
                description,
                owner,
                progress,
                ..
            } => {
                check_id(goal)?;
                title(t)?;
                if let Some(o) = owner {
                    check_id(o)?;
                }
                ensure!(progress.unwrap_or(0) <= 100, "progress is 0 to 100");
                body(description)
            }
            Op::RunSandbox {
                run,
                sandbox,
                name,
                state,
                ends_at,
                skills,
                left,
                enforced,
                worktree,
                ..
            } => {
                check_id(run)?;
                check_id(sandbox)?;
                title(name)?;
                ensure!(
                    SANDBOX_STATES.contains(&state.as_str()),
                    "a sandbox is one of: {}",
                    SANDBOX_STATES.join(", ")
                );
                ensure!(ends_at.unwrap_or(0) >= 0, "bad end time");
                ensure!(
                    skills.len() <= 200 && skills.iter().all(|s| !s.is_empty() && s.len() <= 200),
                    "bad skills"
                );
                if let Some(l) = left {
                    ensure!(
                        l.branch
                            .as_ref()
                            .is_none_or(|b| !b.is_empty() && b.len() <= 255),
                        "bad branch"
                    );
                    ensure!(
                        !l.pushed || l.branch.is_some(),
                        "pushed work is on a branch"
                    );
                    l.patch.as_deref().map(check_id).transpose()?;
                }
                if let Some(e) = enforced {
                    e.validate()?;
                }
                if let Some(w) = worktree {
                    w.validate()?;
                }
                Ok(())
            }
            Op::AgentPolicySet { agent, policy } => {
                check_id(agent)?;
                policy.validate()
            }
            Op::CommissionSet {
                commission,
                title: t,
                brief,
                owner,
                post,
                ..
            } => {
                check_id(commission)?;
                title(t)?;
                owner.as_deref().map(check_id).transpose()?;
                post.as_deref().map(check_id).transpose()?;
                body(brief)
            }
            Op::CommissionRun {
                commission, run, ..
            } => {
                check_id(commission)?;
                check_id(run)
            }
            Op::CommissionReview {
                commission, note, ..
            } => {
                check_id(commission)?;
                body(note.as_deref().unwrap_or(""))
            }
            Op::GoalLink { goal, target, .. } => {
                check_id(goal)?;
                check_id(target)
            }
            Op::ListSet {
                list,
                name,
                columns,
                view,
                group_by,
                pinned,
                ..
            } => {
                check_id(list)?;
                title(name)?;
                ensure!(columns.len() <= 50, "a list has at most 50 columns");
                let mut ids = std::collections::HashSet::new();
                for c in columns {
                    ensure!(
                        !c.id.is_empty()
                            && c.id.len() <= 40
                            && c.id.chars().all(|x| x.is_ascii_alphanumeric() || x == '_'),
                        "bad column id"
                    );
                    ensure!(ids.insert(c.id.as_str()), "two columns share an id");
                    ensure!(
                        !c.name.trim().is_empty() && c.name.len() <= 80,
                        "a column needs a short name"
                    );
                    ensure!(
                        c.options.len() <= 50
                            && c.options.iter().all(|o| !o.is_empty() && o.len() <= 80),
                        "bad column choices"
                    );
                }
                ensure!(
                    matches!(view.as_str(), "" | "table" | "list" | "board"),
                    "view is table, list or board"
                );
                if let Some(g) = group_by {
                    ensure!(ids.contains(g.as_str()), "group by an existing column");
                }
                ensure!(
                    pinned.len() <= 20 && pinned.iter().all(|p| !p.is_empty() && p.len() <= 120),
                    "bad pins"
                );
                Ok(())
            }
            Op::ListItemSet {
                item, list, values, ..
            } => {
                check_id(item)?;
                check_id(list)?;
                ensure!(values.len() <= 50, "too many values");
                ensure!(
                    values
                        .iter()
                        .all(|(k, v)| k.len() <= 40 && v.len() <= 10_000),
                    "a value is too long"
                );
                Ok(())
            }
            Op::React { target, emoji, .. } => {
                check_id(target)?;
                ensure!(
                    (!emoji.is_empty() && emoji.chars().count() <= 16)
                        || perms::custom_emoji(emoji).is_some(),
                    "bad reaction"
                );
                Ok(())
            }
            Op::RunSet {
                run,
                post,
                agent,
                steps,
                summary,
                ..
            } => {
                check_id(run)?;
                check_id(post)?;
                check_id(agent)?;
                ensure!(steps.len() <= 500, "too many steps");
                body(summary.as_deref().unwrap_or(""))
            }
            Op::RunReview {
                run,
                verdict,
                note,
                request_comment,
                at,
                notes,
            } => {
                check_id(run)?;
                ensure!(
                    notes.is_empty()
                        || (*verdict == ReviewVerdict::SentBack && notes.len() <= MAX_REVIEW_NOTES),
                    "a review has up to 50 remarks, and only when it sends the run back"
                );
                notes.iter().try_for_each(ReviewNote::validate)?;
                request_comment.as_deref().map(check_id).transpose()?;
                if let Some(a) = at {
                    ensure!(
                        *verdict == ReviewVerdict::SentBack && !a.is_empty(),
                        "a review points at a moment only when it sends the run back"
                    );
                    a.check.as_deref().map(check_id).transpose()?;
                    ensure!(
                        a.evidence
                            .is_none_or(|e| (e as usize) < checks::MAX_EVIDENCE),
                        "no such evidence"
                    );
                }
                ensure!(
                    (*verdict == ReviewVerdict::SentBack) == request_comment.is_some(),
                    "sending a run back needs its new request comment, and only then"
                );
                body(note.as_deref().unwrap_or(""))
            }
            Op::RunCheck {
                run,
                check,
                name,
                check_kind,
                status,
                summary,
                command,
                started_at,
                finished_at,
                evidence,
                ..
            } => checks::validate_check(
                run,
                check,
                name,
                check_kind,
                status,
                summary.as_deref(),
                command.as_deref(),
                (*started_at, *finished_at),
                evidence,
            ),
            Op::RunArtifacts { run, artifacts } => {
                check_id(run)?;
                ensure!(
                    !artifacts.is_empty() && artifacts.len() <= 20,
                    "1 to 20 artifacts at a time"
                );
                artifacts.iter().try_for_each(RunArtifact::validate)
            }
            Op::Delete { target } => check_id(target),
            Op::SpaceHighSecurity {} => Ok(()),
            Op::MemberVerify {
                account, n, head, ..
            } => {
                check_id(account)?;
                ensure!(*n > 0, "member_verify names a log with entries");
                ensure!(
                    head.len() == 43
                        && head
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                    "member_verify's head is a base64url SHA-256"
                );
                Ok(())
            }
            Op::MlsCommit {
                commit,
                welcome,
                add,
                remove,
                ..
            } => {
                ensure!(
                    !commit.is_empty() && commit.len() <= e2ee::MAX_COMMIT,
                    "bad MLS commit"
                );
                ensure!(
                    welcome
                        .as_ref()
                        .is_none_or(|w| !w.is_empty() && w.len() <= e2ee::MAX_WELCOME),
                    "bad MLS welcome"
                );
                ensure!(
                    welcome.is_some() == !add.is_empty(),
                    "a commit that adds devices carries their welcome"
                );
                ensure!(add.len() + remove.len() <= 1000, "too many devices");
                let mut seen = std::collections::HashSet::new();
                for d in add.iter().chain(remove) {
                    check_id(d)?;
                    ensure!(d.starts_with("d_"), "add and remove name devices");
                    ensure!(seen.insert(d.as_str()), "a device is named twice");
                }
                Ok(())
            }
            Op::Attach { target, file, .. } => {
                check_id(target)?;
                file.validate()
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
            } => perms::check_role_set(
                role,
                name,
                color.as_deref(),
                *position,
                *mentionable,
                allow,
                deny,
                *removed,
            ),
            Op::RoleAssign { account, role, .. } => {
                check_id(account)?;
                ensure!(
                    perms::role_id_ok(role) && perms::builtin(role).is_none(),
                    "role_assign names a custom role; member_set changes the built-in one"
                );
                Ok(())
            }
            Op::Moderate {
                action,
                account,
                until,
                seconds,
                reason,
                delete_hours,
            } => perms::check_moderate(
                *action,
                account.as_deref(),
                *until,
                *seconds,
                reason.as_deref(),
                *delete_hours,
            ),
            Op::EmojiSet {
                name,
                file,
                sticker,
                removed,
            } => {
                ensure!(
                    perms::emoji_name_ok(name),
                    "an emoji name is 2 to 32 of a-z, 0-9 and _"
                );
                match (file, removed) {
                    (Some(f), false) => perms::check_emoji_file(f, *sticker),
                    (None, true) => Ok(()),
                    _ => bail!("an emoji has a file, unless it is being removed"),
                }
            }
            Op::PollSet {
                poll,
                post,
                question,
                options,
                closes_at,
                ..
            } => {
                check_id(poll)?;
                check_id(post)?;
                perms::check_poll(question, options, *closes_at)
            }
            Op::PollVote { poll, choices } => {
                check_id(poll)?;
                ensure!(
                    choices.len() <= perms::MAX_POLL_OPTIONS
                        && choices
                            .iter()
                            .all(|c| (*c as usize) < perms::MAX_POLL_OPTIONS),
                    "bad choices"
                );
                let mut seen = std::collections::HashSet::new();
                ensure!(
                    choices.iter().all(|c| seen.insert(*c)),
                    "a choice is named twice"
                );
                Ok(())
            }
            Op::SignoffSet {
                signoff,
                post,
                ask,
                rules,
                policy,
                due_at,
                again,
                cancelled,
            } => {
                check_id(signoff)?;
                check_id(post)?;
                if let Some(p) = policy {
                    check_id(p)?;
                }
                ensure!(
                    !ask.trim().is_empty() && ask.chars().count() <= 300,
                    "say what to sign off, in up to 300 characters"
                );
                ensure!(due_at.is_none_or(|t| t > 0), "bad date");
                ensure!(!(*again && *cancelled), "cancel it or ask again, not both");
                signoff::check_rules(rules, false)
            }
            Op::SignoffAnswer {
                signoff,
                round,
                digest,
                note,
                ..
            } => {
                check_id(signoff)?;
                ensure!(*round > 0, "bad round");
                ensure!(
                    note.chars().count() <= 2000,
                    "a note is up to 2000 characters"
                );
                signoff::check_digest(digest)
            }
            Op::SignoffPolicySet {
                policy,
                name,
                rules,
                due_days,
                ..
            } => {
                check_id(policy)?;
                ensure!(
                    !name.trim().is_empty() && name.chars().count() <= 80,
                    "saved rules need a name of up to 80 characters"
                );
                ensure!(
                    due_days.is_none_or(|d| (1..=365).contains(&d)),
                    "people get 1 to 365 days"
                );
                signoff::check_rules(rules, true)
            }
            Op::TimeSet {
                entry,
                task,
                post,
                started_at,
                minutes,
                note,
            } => {
                check_id(entry)?;
                ensure!(
                    task.is_some() || post.is_some(),
                    "time goes on a task or a post"
                );
                task.as_deref().map(check_id).transpose()?;
                post.as_deref().map(check_id).transpose()?;
                // 2000-01-01: anything earlier is a mistake.
                ensure!(*started_at >= 946_684_800_000, "bad started_at");
                ensure!(
                    minutes.is_none_or(|m| (1..=MAX_TIME_MINUTES).contains(&m)),
                    "minutes is 1 to {MAX_TIME_MINUTES}"
                );
                ensure!(note.len() <= 1000, "a note is at most 1000 bytes");
                Ok(())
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
                check_id(entry)?;
                for id in [person, task, post].into_iter().flatten() {
                    check_id(id)?;
                }
                ensure!(*started_at >= 946_684_800_000, "bad started_at");
                // Other tools let one entry stand for a week or a month.
                let most = match from {
                    Some(_) => progress::MAX_IMPORTED_MINUTES,
                    None => MAX_TIME_MINUTES,
                };
                ensure!((1..=most).contains(minutes), "minutes is 1 to {most}");
                ensure!(
                    day.as_deref().is_none_or(progress::is_day),
                    "a day is YYYY-MM-DD"
                );
                ensure!(note.len() <= 1000, "a note is at most 1000 bytes");
                from.iter().try_for_each(origin::Origin::validate)
            }
            Op::BoostAdd {
                boost,
                target,
                text,
                from,
            } => {
                check_id(boost)?;
                check_id(target)?;
                // Sealed ones come with their words taken out.
                ensure!(
                    text.is_empty() || progress::clean_boost(text)? == *text,
                    "a boost is one line of plain text"
                );
                from.iter().try_for_each(origin::Origin::validate)
            }
            Op::BoostRemove { boost } => check_id(boost),
            Op::TaskListSet {
                list,
                name,
                note,
                color,
                parent,
                post,
                removed,
                ..
            } => {
                for id in [parent, post].into_iter().flatten().chain([list]) {
                    check_id(id)?;
                }
                ensure!(
                    *removed || (!name.trim().is_empty() && name.len() <= 200),
                    "a list needs a name of at most 200 bytes"
                );
                ensure!(
                    note.len() <= progress::MAX_NOTE,
                    "the description is too long"
                );
                ensure!(
                    color.is_empty()
                        || (color.len() == 7
                            && color.starts_with('#')
                            && color[1..].bytes().all(|b| b.is_ascii_hexdigit())),
                    "a color is #rrggbb"
                );
                ensure!(parent.as_ref() != Some(list), "a list can't be in itself");
                Ok(())
            }
            Op::TaskPlace { task, list, .. } => {
                check_id(task)?;
                list.iter().try_for_each(|l| check_id(l))
            }
            Op::HillSet {
                item,
                task,
                list,
                version,
                ..
            } => progress::check_item(item, [task, list, version]),
            Op::HillMove {
                update,
                positions,
                note,
                post,
                from,
            } => {
                ensure!(
                    positions.len() <= progress::MAX_ITEMS,
                    "a hill has at most {} pieces",
                    progress::MAX_ITEMS
                );
                for (item, at) in positions {
                    check_id(item)?;
                    ensure!(*at <= 100, "a position is 0 to 100");
                }
                progress::check_update(update, note, post.as_deref(), from.as_ref())
            }
            Op::GaugeSet { .. } => Ok(()),
            Op::GaugeMove {
                update,
                position,
                note,
                post,
                from,
                ..
            } => {
                ensure!(*position <= 100, "a position is 0 to 100");
                progress::check_update(update, note, post.as_deref(), from.as_ref())
            }
            Op::GaugeRemove { update } => check_id(update),
            Op::TimeDelete { entry } => check_id(entry),
            Op::TaskLink {
                task, other, link, ..
            } => {
                check_id(task)?;
                check_id(other)?;
                ensure!(task != other, "a task can't be linked to itself");
                ensure!(
                    TASK_LINKS.contains(&link.as_str()),
                    "link is related or duplicate"
                );
                Ok(())
            }
            Op::ViewSet {
                view,
                name,
                filter,
                group_by,
                sort,
                ..
            } => {
                check_id(view)?;
                ensure!(
                    !name.trim().is_empty() && name.len() <= 100,
                    "a view's name is 1 to 100 bytes"
                );
                ensure!(
                    group_by.is_empty() || VIEW_GROUPS.contains(&group_by.as_str()),
                    "group_by is one of {}",
                    VIEW_GROUPS.join(", ")
                );
                ensure!(
                    sort.is_empty() || VIEW_SORTS.contains(&sort.as_str()),
                    "sort is one of {}",
                    VIEW_SORTS.join(", ")
                );
                let f = filter;
                ensure!(
                    f.status.len() + f.owners.len() + f.labels.len() + f.priority.len() <= 100,
                    "a view's filter names at most 100 values"
                );
                ensure!(
                    f.status
                        .iter()
                        .chain(&f.owners)
                        .chain(&f.labels)
                        .chain(f.sprint.iter())
                        .chain(f.version.iter())
                        .all(|v| !v.is_empty() && v.len() <= 100),
                    "each value in a view's filter is 1 to 100 bytes"
                );
                ensure!(f.priority.iter().all(|p| *p <= 4), "priority is 0 to 4");
                ensure!(f.text.len() <= 200, "a view's text is at most 200 bytes");
                ensure!(
                    f.due_within_days.is_none_or(|d| d <= 3650),
                    "due_within_days is at most 3650"
                );
                Ok(())
            }
            Op::ViewFollow { view, .. } => check_id(view),
            Op::AnchoringSet { note, .. } => {
                ensure!(note.len() <= 500, "a note is at most 500 bytes");
                Ok(())
            }
            Op::TriageSet {
                rota,
                rota_days,
                rules,
                ..
            } => {
                ensure!(rota.len() <= 50, "a rota has at most 50 people");
                for a in rota {
                    check_id(a)?;
                }
                ensure!(
                    rota_days.is_none_or(|d| (1..=90).contains(&d)),
                    "rota_days is 1 to 90"
                );
                ensure!(rules.len() <= 50, "at most 50 triage rules");
                for r in rules {
                    ensure!(
                        !r.labels.is_empty() || !r.text.trim().is_empty(),
                        "a triage rule needs labels or text"
                    );
                    ensure!(
                        r.labels.len() <= 20
                            && r.labels.iter().all(|l| !l.is_empty() && l.len() <= 100),
                        "a triage rule has at most 20 labels of 1 to 100 bytes"
                    );
                    ensure!(r.text.len() <= 200, "a rule's text is at most 200 bytes");
                    ensure!(
                        matches!(r.decision.as_str(), "" | "accept" | "decline"),
                        "a rule's decision is accept, decline or empty"
                    );
                    if let Some(o) = &r.owner {
                        check_id(o)?;
                    }
                    ensure!(r.priority.is_none_or(|p| p <= 4), "priority is 0 to 4");
                }
                Ok(())
            }
            Op::SprintScheduleSet {
                length_days,
                cooldown_days,
                anchor,
                time_zone,
                ahead,
                ..
            } => {
                ensure!((1..=56).contains(length_days), "length_days is 1 to 56");
                ensure!(
                    cooldown_days.is_none_or(|d| d <= 28),
                    "cooldown_days is 0 to 28"
                );
                ensure!(
                    ahead.is_none_or(|a| (1..=4).contains(&a)),
                    "ahead is 1 to 4"
                );
                ensure!(
                    anchor.len() == 10 && anchor.parse::<jiff::civil::Date>().is_ok(),
                    "anchor is a date, YYYY-MM-DD"
                );
                ensure!(
                    !time_zone.is_empty()
                        && time_zone.len() <= 64
                        && time_zone
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "_/+-".contains(c)),
                    "time_zone is an IANA name such as Asia/Tokyo"
                );
                Ok(())
            }
            Op::TaskRulesSet { .. } => Ok(()),
            Op::TaskTriage {
                task,
                decision,
                until,
            } => {
                check_id(task)?;
                ensure!(
                    matches!(decision.as_str(), "accept" | "decline" | "snooze"),
                    "decision is accept, decline or snooze"
                );
                ensure!(
                    (decision == "snooze") == until.is_some(),
                    "until goes with snooze, and only with it"
                );
                Ok(())
            }
        }
    }
}

/// An unsigned event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    pub space: String,
    pub author: String,
    pub device: String,
    /// Author's clock, milliseconds since 1970. Ordering uses the host's
    /// sequence number, not this.
    pub ts: i64,
    pub op: Op,
    /// In an end-to-end encrypted space: the op's words, sealed with MLS
    /// (feature `e2ee`). Left out otherwise, so other events keep their
    /// bytes, ids and signatures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2ee: Option<e2ee::Sealed>,
}

impl Event {
    pub fn new(space: &str, author: &str, device: &str, op: Op) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            space: space.to_string(),
            author: author.to_string(),
            device: device.to_string(),
            ts: now_ms(),
            op,
            e2ee: None,
        }
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical::to_vec(&serde_json::to_value(self).expect("event serialises"))
    }

    pub fn id(&self) -> String {
        format!("e_{}", b64(&Sha256::digest(self.canonical_bytes())))
    }

    pub fn sign(self, key: &DeviceKey) -> Signed {
        let bytes = self.canonical_bytes();
        let sig = key.sign(EVENT_CTX, &bytes);
        Signed {
            id: format!("e_{}", b64(&Sha256::digest(&bytes))),
            event: self,
            sig: b64(&sig),
        }
    }
}

/// A signed event, as it travels between devices and servers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signed {
    pub id: String,
    pub event: Event,
    pub sig: String,
}

impl Signed {
    /// Checks the id, shape and the hybrid signature against `key`, which the
    /// caller must have looked up from `event.device` and checked belongs to
    /// `event.author`.
    pub fn verify(&self, key: &PublicDeviceKey) -> Result<()> {
        if self.event.v != PROTOCOL_VERSION {
            bail!("unsupported protocol version {}", self.event.v);
        }
        check_id(&self.event.space)?;
        check_id(&self.event.author)?;
        ensure!(
            key.id() == self.event.device,
            "event names a different device"
        );
        let bytes = self.event.canonical_bytes();
        let id = format!("e_{}", b64(&Sha256::digest(&bytes)));
        ensure!(id == self.id, "event id does not match its content");
        match &self.event.e2ee {
            None => self.event.op.validate()?,
            Some(sealed) => {
                ensure!(
                    !sealed.ct.is_empty() && sealed.ct.len() <= e2ee::MAX_SEALED,
                    "bad sealed content"
                );
                self.event.op.validate_sealed()?
            }
        }
        key.verify(EVENT_CTX, &bytes, &unb64(&self.sig)?)
    }
}

/// What a client sees of an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub handle: String,
    pub name: String,
    #[serde(default)]
    pub agent: bool,
    /// The SHA-256 (hex) of the account's picture, served at
    /// `/v1/avatars/<hash>` (feature `avatars`); none without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

/// A device key registered to an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub account: String,
    pub public: String,
    pub name: String,
    #[serde(default)]
    pub revoked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let k = DeviceKey::generate();
        let pk = k.public();
        let ev = Event::new(
            "s_space1",
            "a_alice",
            &pk.id(),
            Op::PostCreate {
                post: "p_one".into(),
                title: "Build fails".into(),
                body: "日本語も".into(),
                post_type: PostType::Question,
                no_bump: false,
                card: None,
            },
        );
        let s = ev.sign(&k);
        s.verify(&pk).unwrap();
        // Round-trips through JSON and still verifies.
        let j = serde_json::to_string(&s).unwrap();
        let back: Signed = serde_json::from_str(&j).unwrap();
        back.verify(&pk).unwrap();
        // Tampering breaks it.
        let mut t = back.clone();
        if let Op::PostCreate { title, .. } = &mut t.event.op {
            *title = "Build works".into();
        }
        assert!(t.verify(&pk).is_err());
        // Recomputing the id isn't enough without the key.
        t.id = t.event.id();
        assert!(t.verify(&pk).is_err());
        // A different device's key fails.
        assert!(back.verify(&DeviceKey::generate().public()).is_err());
    }

    #[test]
    fn ids() {
        let id = new_id("p");
        check_id(&id).unwrap();
        assert!(check_id("p_../x").is_err());
        assert_eq!(derived_id("c", &["a", "b"]), derived_id("c", &["a", "b"]));
        assert_ne!(derived_id("c", &["a", "b"]), derived_id("c", &["ab", ""]));
    }
}
