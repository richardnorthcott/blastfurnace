// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A working copy for every run (feature `worktrees`): when a node's
//! checkout is a Git repository, each run works in a copy of its own on a
//! branch of its own, never in the checkout.
//!
//! - [`prepare`] makes (or finds again) a run's copy: a linked `git
//!   worktree` for a run with no isolation, and for an isolated one a clone
//!   with its own `.git` and its own copy of the objects, since a worktree
//!   shares the checkout's settings and hooks, which later run as the
//!   node's owner.
//! - [`Copy::finish`] looks at what the run left and brings an isolated
//!   run's branch back into the checkout's repository, reading the clone
//!   as data only ([`git`]).
//! - [`remove`] takes a copy away, and refuses when work would be lost;
//!   [`tidy`] does it for old copies with nothing to lose.
//! - [`enter`] answers a run's folder and its isolation, for what comes to
//!   work there beside the agent (a terminal).
//!
//! Which folders are ours is kept in the node's encrypted library
//! ([`Record`]), and nothing else is ever removed. A lock file for each run
//! says whether something works in its copy; it goes with the process.

mod config;
mod git;
mod include;

pub use config::{Config, ForRepo, Setup};
pub use include::{Included, Skipped};

use crate::isolation::{Level, Wrapper};
use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::{now_ms, RunWorktree};
pub use git::Diff;
use git::{run, Eye, Source, LONG, QUICK};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY: &str = "worktree:";
/// How many files and commits an answer names.
const NAMED: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `git worktree`: shares the checkout's repository.
    Worktree,
    /// A repository of its own.
    Clone,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Worktree => "worktree",
            Kind::Clone => "clone",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    /// Being made: what is there after a crash is only a part of it.
    Making,
    Ready,
    /// Being removed: after a crash the rest goes too.
    Removing,
    Removed,
}

/// A copy this node made, as its library remembers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    run: String,
    space: String,
    /// The account whose node made it.
    account: String,
    kind: Kind,
    state: State,
    /// Its folder's name in [`home`].
    name: String,
    /// The folder's identity, so another put in its place isn't taken for
    /// it.
    #[serde(default)]
    id: Option<(u64, u64)>,
    /// The checkout it was made from, and its folder there that was named.
    top: PathBuf,
    sub: String,
    branch: String,
    base: String,
    base_commit: String,
    made_at: i64,
    #[serde(default)]
    ended_at: Option<i64>,
    /// The setup command went through (or there was none).
    #[serde(default)]
    set_up: bool,
    /// Where an isolated run's branch was when it was last brought back.
    #[serde(default)]
    brought: Option<String>,
    #[serde(default)]
    dirty: u32,
    #[serde(default)]
    ahead: u32,
    #[serde(default)]
    include: Option<Included>,
    /// A clone's settings as they were made.
    #[serde(default)]
    config: Option<String>,
    /// Why the work couldn't be looked at or brought back.
    #[serde(default)]
    note: Option<String>,
}

impl Record {
    fn row(&self) -> RunWorktree {
        RunWorktree {
            kind: self.kind.name().into(),
            branch: self.branch.clone(),
            base: self.base.clone(),
            dirty: self.dirty,
            ahead: self.ahead,
            removed: self.state == State::Removed,
        }
    }
}

fn load(c: &Client, run: &str) -> Result<Option<Record>> {
    Ok(c.with_store(|s| s.meta_get(&format!("{KEY}{run}")))?
        .map(|j| serde_json::from_str(&j))
        .transpose()?)
}

fn save(c: &Client, r: &Record) -> Result<()> {
    c.with_store(|s| s.meta_set(&format!("{KEY}{}", r.run), &serde_json::to_string(r)?))
}

fn all(c: &Client) -> Result<Vec<Record>> {
    c.with_store(|s| {
        let mut q = s
            .conn()
            .prepare("SELECT v FROM meta WHERE k >= 'worktree:' AND k < 'worktree;'")?;
        let v = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v.iter()
            .filter_map(|j| serde_json::from_str(j).ok())
            .collect())
    })
}

/// The identity of what `m` describes, where the system has one.
fn identity(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.is_file() && b.is_file() && identity(a) == identity(b)
}

/// Where this node keeps runs' copies: a real folder of its own, no link.
fn home(c: &Client) -> Result<PathBuf> {
    let mut at = c.dir().canonicalize()?;
    for part in ["work", "trees"] {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(m) => ensure!(m.is_dir(), "{} isn't a folder", at.display()),
            Err(_) => match std::fs::create_dir(&at) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            },
        }
        private(&at);
    }
    Ok(at)
}

fn private(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Short, and different for every run whatever a file system takes for the
/// same name.
fn short(run: &str) -> String {
    hex::encode(sha2::Sha256::digest(run.as_bytes()))[..10].to_string()
}

/// `text` as part of a branch or folder name: a few lower-case ASCII words.
fn slug(text: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= max {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// A run's lock. Let go by hand: a program just being started may still
/// have the file open for a moment, and would keep it locked.
struct Hold(File);

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock_file(home: &Path, run: &str) -> Result<Hold> {
    let p = home.join(format!(".{}.lock", short(run)));
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&p)
        .map(Hold)
        .with_context(|| format!("couldn't open {}", p.display()))
}

const BUSY: &str = "conflict: something is still working in this run's copy; stop it first";

/// The record's folder, when it is there and is the one we made.
fn ours(home: &Path, r: &Record) -> Result<Option<PathBuf>> {
    ensure!(
        !r.name.is_empty() && !r.name.starts_with('.') && !r.name.contains(['/', '\\', '\0']),
        "forbidden: that isn't a copy this node made"
    );
    let p = home.join(&r.name);
    let Ok(m) = std::fs::symlink_metadata(&p) else {
        return Ok(None);
    };
    ensure!(
        m.is_dir() && (r.id.is_none() || r.id == identity(&m)),
        "forbidden: {} isn't the folder this node made for the run; look at it by hand",
        p.display()
    );
    Ok(Some(p))
}

/// Deletes a folder of ours and what's in it, links as links. An agent may
/// have left folders that can't be written to.
fn delete(dir: &Path) -> Result<()> {
    if std::fs::remove_dir_all(dir).is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            private(&d);
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(e.path());
                }
            }
        }
    }
    std::fs::remove_dir_all(dir).with_context(|| format!("couldn't delete {}", dir.display()))
}

/// Takes a record's folder away, whatever is in it, and `git worktree`'s
/// note of it. The branch stays.
fn take_away(home: &Path, r: &Record) -> Result<()> {
    let gone = home.join(format!(".{}.gone", short(&r.run)));
    // What a crash in the middle left.
    if std::fs::symlink_metadata(&gone).is_ok() {
        delete(&gone)?;
    }
    let path = home.join(&r.name);
    if let Some(p) = ours(home, r)? {
        std::fs::rename(&p, &gone)
            .with_context(|| format!("couldn't take {} away", p.display()))?;
        delete(&gone)?;
    }
    if r.kind == Kind::Worktree {
        if let Ok(Some(src)) = Source::find(&r.top) {
            // Only this one's: another may be on a disk that's away.
            let _ = src.line(&[
                "worktree".as_ref(),
                "remove".as_ref(),
                "--force".as_ref(),
                "--force".as_ref(),
                path.as_os_str(),
            ]);
        }
    }
    Ok(())
}

/// A run's copy, held while something works in it.
pub struct Copy {
    home: PathBuf,
    record: std::sync::Mutex<Record>,
    /// The folder to work in: the copy, or the same folder in it that the
    /// node's settings name in the checkout.
    pub dir: PathBuf,
    /// What the run changed, once it has ended (feature `run.diff`).
    changed: std::sync::Arc<std::sync::Mutex<Option<Diff>>>,
    _hold: Hold,
}

/// Makes `run`'s copy of the repository that `checkout` is in, or finds the
/// one it has (a run tried again goes on where it was). `None` when
/// `checkout` isn't in a repository, or isn't in its base commit: the run
/// works there itself, as it always did. `title` is the post's, for the
/// branch's name.
pub fn prepare(
    c: &Client,
    run: &Value,
    space: &str,
    title: &str,
    checkout: &Path,
    level: Level,
) -> Result<Option<Copy>> {
    let Some(src) = Source::find(checkout)? else {
        return Ok(None);
    };
    let cfg = Config::load(c)?.of(&src.top);
    let run_id = run["id"].as_str().context("run without id")?;
    let sess = c.require_session()?;
    let kind = if level > Level::None {
        Kind::Clone
    } else {
        Kind::Worktree
    };
    let home = home(c)?;
    let lock = lock_file(&home, run_id)?;
    lock.0.try_lock().map_err(|_| anyhow!(BUSY))?;
    let (from, base) = base_of(&src, cfg.base.as_deref())?;
    let commit = src
        .commit(&from)
        .with_context(|| format!("{} has no commits yet to copy", src.top.display()))?;
    let old = load(c, run_id)?;
    if !src.sub.is_empty()
        && !old.as_ref().is_some_and(|r| r.state == State::Ready)
        && src
            .line(&["cat-file", "-t", &format!("{commit}:{}", src.sub)])
            .ok()
            .as_deref()
            != Some("tree")
    {
        eprintln!(
            "blastfurnace worker: {} isn't in the repository's commit; run {run_id} works there itself",
            checkout.display()
        );
        return Ok(None);
    }
    let mut record = match old {
        Some(r) if r.state == State::Ready && ours(&home, &r)?.is_some() => {
            ensure!(
                r.top == src.top && r.account == sess.account,
                "conflict: this run has a copy of {} already; remove it first (worktree_remove)",
                r.top.display()
            );
            if r.kind == kind {
                r
            } else {
                // Made at another isolation level: what one agent left
                // isn't handed to a run kept apart in another way.
                let lost = look(&home, &r)?;
                ensure!(
                    lost.nothing(),
                    "conflict: this run's copy was made at another isolation level and has work in it; \
                     keep the work, or discard it with worktree_remove, then try again"
                );
                take_away(&home, &r)?;
                drop_branch(&r, false);
                fresh(run_id, space, title, &sess.account, kind, &src)
            }
        }
        // Half made, half removed, or its folder deleted by hand.
        Some(r) => {
            take_away(&home, &r)?;
            if r.state == State::Making {
                drop_branch(&r, false);
            }
            fresh(run_id, space, title, &sess.account, kind, &src)
        }
        None => fresh(run_id, space, title, &sess.account, kind, &src),
    };
    if record.state != State::Ready {
        // Nothing of a sealed space's words goes into a branch's name,
        // which may be pushed.
        if c.with_store(|s| s.space_e2ee(space))?.unwrap_or(false) || record.branch.is_empty() {
            record.branch = slug(run["agent"]["handle"].as_str().unwrap_or("run"), 40);
        }
        record.branch = free_branch(&src, &record.branch, run_id)?;
        record.base = base;
        record.base_commit = commit;
        save(c, &record)?;
        let made = make(
            &home,
            &src,
            &from,
            &mut record,
            run,
            cfg.include == Some(true),
        );
        if let Err(e) = made {
            let _ = take_away(&home, &record);
            drop_branch(&record, false);
            record.state = State::Removed;
            save(c, &record)?;
            return Err(e.context("couldn't make the run's working copy"));
        }
        record.state = State::Ready;
        for s in record.include.iter().flat_map(|i| &i.skipped) {
            eprintln!(
                "blastfurnace worker: run {run_id}: {} skipped {}: {}",
                include::FILE,
                s.path,
                s.reason
            );
        }
    }
    record.set_up |= cfg.setup.is_none();
    record.ended_at = None;
    save(c, &record)?;
    // From here on others may come in too (a terminal), but not remove it.
    let _ = lock.0.unlock();
    lock.0.try_lock_shared().map_err(|_| anyhow!(BUSY))?;
    let dir = work_dir(&home, &record)?;
    Ok(Some(Copy {
        home,
        record: std::sync::Mutex::new(record),
        dir,
        changed: Default::default(),
        _hold: lock,
    }))
}

fn fresh(run: &str, space: &str, title: &str, account: &str, kind: Kind, src: &Source) -> Record {
    let repo = src.top.file_name().unwrap_or_default().to_string_lossy();
    let repo = match slug(&repo, 40) {
        s if s.is_empty() => "copy".into(),
        s => s,
    };
    Record {
        run: run.into(),
        space: space.into(),
        account: account.into(),
        kind,
        state: State::Making,
        name: format!("{repo}-{}", short(run)),
        id: None,
        top: src.top.clone(),
        sub: src.sub.clone(),
        branch: slug(title, 40),
        base: String::new(),
        base_commit: String::new(),
        made_at: now_ms(),
        ended_at: None,
        set_up: false,
        brought: None,
        dirty: 0,
        ahead: 0,
        include: None,
        config: None,
        note: None,
    }
}

/// The folder a run works in, inside its copy.
fn work_dir(home: &Path, r: &Record) -> Result<PathBuf> {
    let top = ours(home, r)?.context("not found: the run's copy isn't there any more")?;
    let mut dir = top;
    for part in r.sub.split('/').filter(|p| !p.is_empty()) {
        dir.push(part);
        ensure!(
            std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()),
            "the folder {} isn't in the run's copy",
            r.sub
        );
    }
    Ok(dir)
}

/// The folder a run works in on this node, when it has a copy here
/// (terminals open there, feature `terminals`).
pub fn folder_of(c: &Client, run: &str) -> Result<Option<PathBuf>> {
    let Some(r) = load(c, run)? else {
        return Ok(None);
    };
    if r.state == State::Removed {
        return Ok(None);
    }
    work_dir(&home(c)?, &r).map(Some)
}

/// The ref a copy is made from, and what to call it.
fn base_of(src: &Source, want: Option<&str>) -> Result<(String, String)> {
    let has = |r: &str| src.commit(r).is_some();
    match want.unwrap_or("HEAD") {
        "HEAD" => {
            let name = src
                .line(&["symbolic-ref", "--quiet", "--short", "HEAD"])
                .ok()
                .or_else(|| src.commit("HEAD").map(|c| c[..12].to_string()))
                .unwrap_or_else(|| "HEAD".into());
            Ok(("HEAD".into(), name))
        }
        "default" => {
            let remote = src
                .line(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
                .ok()
                .and_then(|r| r.strip_prefix("refs/remotes/origin/").map(str::to_string));
            for b in remote.iter().map(String::as_str).chain(["main", "master"]) {
                for r in [
                    format!("refs/heads/{b}"),
                    format!("refs/remotes/origin/{b}"),
                ] {
                    if has(&r) {
                        return Ok((r, b.into()));
                    }
                }
            }
            bail!(
                "this repository's default branch isn't known; name one as base in worktrees.json"
            )
        }
        name => {
            for r in [
                format!("refs/heads/{name}"),
                format!("refs/remotes/{name}"),
                format!("refs/remotes/origin/{name}"),
                format!("refs/tags/{name}"),
            ] {
                if src.line(&["check-ref-format", &r]).is_ok() && has(&r) {
                    return Ok((r, name.into()));
                }
            }
            bail!("there is no branch or tag {name:?} here (base in worktrees.json)")
        }
    }
}

/// `blastfurnace/<words>-<run>`, which no branch has yet.
fn free_branch(src: &Source, words: &str, run: &str) -> Result<String> {
    let first = format!("blastfurnace/{words}-{}", &short(run)[..8]);
    for n in 1..100 {
        let b = if n == 1 {
            first.clone()
        } else {
            format!("{first}-{n}")
        };
        if src
            .line(&[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{b}"),
            ])
            .is_err()
        {
            return Ok(b);
        }
    }
    bail!("there are too many branches named {first}")
}

fn make(
    home: &Path,
    src: &Source,
    from: &str,
    r: &mut Record,
    run_row: &Value,
    include: bool,
) -> Result<()> {
    let path = home.join(&r.name);
    ensure!(
        std::fs::symlink_metadata(&path).is_err(),
        "{} is there already",
        path.display()
    );
    match r.kind {
        Kind::Worktree => {
            let args: Vec<&std::ffi::OsStr> = vec![
                "worktree".as_ref(),
                "add".as_ref(),
                "--quiet".as_ref(),
                "--no-track".as_ref(),
                "-b".as_ref(),
                r.branch.as_ref(),
                path.as_os_str(),
                r.base_commit.as_ref(),
            ];
            run(src.git(&args), None, LONG)?.good()?;
        }
        Kind::Clone => {
            std::fs::create_dir(&path)?;
            private(&path);
            let git = |args: &[&str]| {
                let mut c = git::git();
                c.arg("-C").arg(&path).args(args);
                c
            };
            let format = format!("--object-format={}", src.format()?);
            let branch = format!("--initial-branch={}", r.branch);
            run(
                git(&["init", "--quiet", "--template=", &format, &branch]),
                None,
                QUICK,
            )?
            .good()?;
            // Through Git's own transport, so every object is copied and
            // nothing is shared; only what the base needs.
            let mut c = git(&[
                "-c",
                "fetch.unpackLimit=1",
                "fetch",
                "--quiet",
                "--no-tags",
                "--update-shallow",
                "--no-write-fetch-head",
                "--update-head-ok",
            ]);
            c.arg(&src.top)
                .arg(format!("{from}:refs/heads/{}", r.branch));
            run(c, None, LONG)?.good()?;
            run(git(&["reset", "--quiet", "--hard"]), None, LONG)?.good()?;
            // The base may have moved since it was looked up.
            r.base_commit = run(git(&["rev-parse", "HEAD"]), None, QUICK)?.line()?;
            // The agent has no home folder to say who commits.
            let who = run_row["agent"]["handle"]
                .as_str()
                .filter(|h| !h.is_empty())
                .unwrap_or("agent");
            let mail = format!("{}@blastfurnace.invalid", slug(who, 60));
            for (k, v) in [("user.name", who), ("user.email", mail.as_str())] {
                run(git(&["config", k, v]), None, QUICK)?.good()?;
            }
            // There, so that a run's isolation can keep it as it is.
            std::fs::create_dir_all(path.join(".git").join("hooks"))?;
            r.config = Some(std::fs::read_to_string(path.join(".git").join("config"))?);
        }
    }
    private(&path);
    r.id = identity(&std::fs::symlink_metadata(&path)?);
    if include {
        r.include = Some(include::copy(src, &r.base_commit, &path)?);
    }
    Ok(())
}

/// What removing a copy would lose.
#[derive(Debug, Clone, Default)]
struct Lost {
    loose: git::Loose,
    /// Commits on no other branch, tag or remote of the checkout's
    /// repository.
    unpushed: u32,
    subjects: Vec<(String, String)>,
    /// Every commit the base doesn't have.
    ahead: u32,
    /// Where the run's branch is.
    tip: Option<String>,
    /// It couldn't be looked at, so anything may be lost.
    unknown: Option<String>,
}

impl Lost {
    fn nothing(&self) -> bool {
        self.loose == git::Loose::default() && self.unpushed == 0 && self.unknown.is_none()
    }

    fn json(&self, r: &Record) -> Value {
        let files = |v: &[String]| json!({"count": v.len(), "files": v.iter().take(NAMED).collect::<Vec<_>>()});
        let mut out = json!({
            "uncommitted": files(&self.loose.changed),
            "untracked": files(&self.loose.new),
            "unpushed": {
                "count": self.unpushed, "branch": r.branch,
                "commits": self.subjects.iter().map(|(id, t)| json!({"id": id, "title": t})).collect::<Vec<_>>(),
            },
        });
        if let Some(u) = &self.unknown {
            out["unknown"] = json!(u);
        }
        out
    }

    fn message(&self, r: &Record) -> String {
        let n = |c: usize, one: &str, many: &str| match c {
            1 => format!("1 {one}"),
            c => format!("{c} {many}"),
        };
        let some = |v: &[String]| {
            let mut t = v
                .iter()
                .take(5)
                .map(|p| git::clip(&p.escape_debug().to_string(), 100))
                .collect::<Vec<_>>()
                .join(", ");
            if v.len() > 5 {
                t.push_str(", …");
            }
            t
        };
        let mut parts = vec![];
        if !self.loose.changed.is_empty() {
            parts.push(format!(
                "{} ({})",
                n(
                    self.loose.changed.len(),
                    "file changed and not committed",
                    "files changed and not committed"
                ),
                some(&self.loose.changed)
            ));
        }
        if !self.loose.new.is_empty() {
            parts.push(format!(
                "{} ({})",
                n(self.loose.new.len(), "new file", "new files"),
                some(&self.loose.new)
            ));
        }
        if self.unpushed > 0 {
            parts.push(format!(
                "{} on {} that no other branch or remote has",
                n(self.unpushed as usize, "commit", "commits"),
                r.branch
            ));
        }
        if let Some(u) = &self.unknown {
            parts.push(format!("work that couldn't be looked at ({u})"));
        }
        format!(
            "conflict: removing this copy would lose {}. Keep the work first (commit it, and push or merge the branch), or send discard: true to lose it",
            parts.join("; ")
        )
    }
}

/// Looks at a copy. An error means the node can't tell; [`look`] then says
/// so rather than nothing to lose.
fn look(home: &Path, r: &Record) -> Result<Lost> {
    Ok(seen(home, r, |_, _, l| Ok(l)).unwrap_or_else(|e| Lost {
        unknown: Some(git::clip(&format!("{e:#}"), 300)),
        ahead: r.ahead,
        ..Default::default()
    }))
}

fn seen<T>(
    home: &Path,
    r: &Record,
    then: impl FnOnce(&Source, &Eye, Lost) -> Result<T>,
) -> Result<T> {
    let path = ours(home, r)?.context("the copy isn't there any more")?;
    let src = Source::find(&r.top)?
        .with_context(|| format!("there is no repository at {}", r.top.display()))?;
    let own = format!("refs/heads/{}", r.branch);
    // Every commit something in the copy still points at.
    let (objects, head, tips, tip) = match r.kind {
        Kind::Clone => {
            let dot = path.join(".git");
            let refs = git::refs_of(&dot)?;
            let objects = dot.join("objects");
            git::plain_objects(&objects)?;
            let tip = refs.all.get(&own).cloned().or(refs.head.clone());
            let mut tips: Vec<String> = refs.all.into_values().chain(refs.head.clone()).collect();
            tips.sort();
            tips.dedup();
            (objects, refs.head, tips, tip)
        }
        Kind::Worktree => {
            // The checkout's repository keeps where this worktree is; its
            // own `.git` file isn't asked.
            let dir = linked(&src, &path)?;
            let head = match git::read_head(&dir)? {
                Ok(oid) => Some(oid),
                Err(name) => src.commit(&name),
            };
            let tip = src.commit(&own);
            let mut tips: Vec<String> = head.iter().chain(tip.iter()).cloned().collect();
            tips.sort();
            tips.dedup();
            (src.objects(), head, tips, tip.or(head_or(&src, &dir)))
        }
    };
    let eye = Eye::open(home.join(format!(".{}.eye", short(&r.run))), &objects, &src)?;
    let base = vec![r.base_commit.clone()];
    let loose = eye.loose(&path, head.as_deref().unwrap_or(&r.base_commit))?;
    let ahead = eye.count(&tips, &base)?;
    let mut than = base;
    let mut only_here = vec![];
    for t in tips {
        if src.kept_by(&t, &r.branch) {
            than.push(t);
        } else {
            only_here.push(t);
        }
    }
    let unpushed = eye.count(&only_here, &than)?;
    let subjects = match unpushed {
        0 => vec![],
        _ => eye.subjects(&only_here, &than, NAMED),
    };
    then(
        &src,
        &eye,
        Lost {
            loose,
            unpushed,
            subjects,
            ahead,
            tip,
            unknown: None,
        },
    )
}

fn head_or(src: &Source, dir: &Path) -> Option<String> {
    match git::read_head(dir).ok()? {
        Ok(oid) => Some(oid),
        Err(name) => src.commit(&name),
    }
}

/// The folder in the checkout's repository that stands for the worktree at
/// `path`.
fn linked(src: &Source, path: &Path) -> Result<PathBuf> {
    let want = path.join(".git");
    for e in std::fs::read_dir(src.common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let at = std::fs::read_to_string(e.path().join("gitdir")).unwrap_or_default();
        if Path::new(at.trim()) == want {
            return Ok(e.path());
        }
    }
    bail!("the repository doesn't know this worktree any more")
}

/// Deletes the run's branch in the checkout's repository: when its commits
/// are on another branch or remote, or, with `lose`, when it is still where
/// the run left it. Answers whether it did.
fn drop_branch(r: &Record, lose: bool) -> bool {
    let Ok(Some(src)) = Source::find(&r.top) else {
        return false;
    };
    let full = format!("refs/heads/{}", r.branch);
    let Some(at) = src.commit(&full) else {
        return false;
    };
    // A clone's branch is only the run's where the run's work was last
    // brought; someone may have gone on from there.
    let the_runs = r.kind == Kind::Worktree || r.brought.as_deref() == Some(at.as_str());
    (src.kept_by(&at, &r.branch) || (lose && the_runs))
        && src
            .line(&["branch", "--quiet", "-D", "--", &r.branch])
            .is_ok()
}

impl Copy {
    fn record(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn branch(&self) -> String {
        self.record().branch.clone()
    }

    /// As the run's row shows it.
    pub fn row(&self) -> RunWorktree {
        self.record().row()
    }

    /// Where [`Copy::finish`] leaves what the run changed.
    pub(crate) fn changed(&self) -> std::sync::Arc<std::sync::Mutex<Option<Diff>>> {
        self.changed.clone()
    }

    /// What the agent is told about where it works.
    pub fn note(&self) -> String {
        let r = self.record();
        format!(
            "This folder is your own copy of the project, on the branch {}, made from {}. \
             Commit your work there: nobody sees changes that aren't committed.",
            r.branch, r.base
        )
    }

    /// The setup command from the node's own settings, when this copy still
    /// needs it. `command` puts a program in the run's isolation. It must
    /// go through before the agent starts. Its output is the answer, for
    /// the node's log.
    pub fn set_up(
        &self,
        c: &Client,
        command: impl FnOnce(&str, &[String]) -> std::process::Command,
    ) -> Result<Option<String>> {
        let (done, top) = {
            let r = self.record();
            (r.set_up, r.top.clone())
        };
        let Some(s) = Config::load(c)?.of(&top).setup.filter(|_| !done) else {
            return Ok(None);
        };
        let mut cmd = command("/bin/sh", &["-c".into(), s.command.clone()]);
        cmd.current_dir(&self.dir);
        let Some((out, code)) = git::run_to(cmd, None, Duration::from_secs(s.timeout_secs))? else {
            bail!(
                "the node's setup command ran past its limit of {} seconds",
                s.timeout_secs
            );
        };
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        let said = blastfurnace_proto::firewall::redact(&said).0;
        if !out.ok {
            let _ = c.write_log(
                "run",
                &[json!({"kind": "setup", "run": self.record().run, "exit": code, "text": said})],
            );
            bail!(
                "the node's setup command failed (exit {}); its output is in the node's log",
                code.map_or("by a signal".into(), |c| c.to_string())
            );
        }
        let mut r = self.record();
        r.set_up = true;
        save(c, &r)?;
        Ok(Some(said))
    }

    /// Once the agent has ended: counts what it left, and brings an
    /// isolated run's branch into the checkout's repository, as data.
    pub fn finish(&self, c: &Client) -> RunWorktree {
        let mut r = self.record();
        let brought = r.brought.clone();
        let armed = ours(&self.home, &r)
            .and_then(|p| p.map_or(Ok(()), |p| disarm(&p, &r)))
            .err();
        let got = seen(&self.home, &r, |src, eye, lost| {
            let mut note = None;
            let mut now = brought.clone();
            let diff = ours(&self.home, &r)?
                .context("the copy isn't there any more")
                .and_then(|p| eye.diff(&p, &lost.loose, &r.base_commit));
            match diff {
                Ok(d) => *self.changed.lock().unwrap_or_else(|e| e.into_inner()) = Some(d),
                Err(e) => note = Some(format!("its changes couldn't be listed: {e:#}")),
            }
            if r.kind == Kind::Clone {
                match bring_back(src, eye, &r, &lost) {
                    Ok(at) => now = at,
                    Err(e) => note = Some(format!("the branch couldn't be brought back: {e:#}")),
                }
            }
            Ok((lost, now, note))
        });
        match got {
            Ok((lost, now, note)) => {
                r.dirty = (lost.loose.changed.len() + lost.loose.new.len()) as u32;
                r.ahead = lost.ahead;
                r.brought = now;
                r.note = note;
            }
            Err(e) => r.note = Some(format!("the copy couldn't be looked at: {e:#}")),
        }
        if let Some(e) = armed {
            r.note = Some(format!(
                "Git's settings in the copy couldn't be put back: {e:#}"
            ));
        }
        if let Some(n) = r.note.take() {
            let n = git::clip(&n, 500);
            eprintln!("blastfurnace worker: run {}: {n}", r.run);
            r.note = Some(n);
        }
        r.ended_at = Some(now_ms());
        if let Err(e) = save(c, &r) {
            eprintln!(
                "blastfurnace worker: run {}: couldn't note its copy: {e:#}",
                r.run
            );
        }
        r.row()
    }
}

/// Fetches the run's branch into the checkout's repository from `eye`,
/// which has our settings. Objects that aren't sound are refused. Answers
/// where the branch is now.
fn bring_back(src: &Source, eye: &Eye, r: &Record, lost: &Lost) -> Result<Option<String>> {
    let Some(tip) = lost.tip.as_ref().filter(|t| **t != r.base_commit) else {
        return Ok(r.brought.clone());
    };
    if r.brought.as_ref() == Some(tip) {
        return Ok(r.brought.clone());
    }
    let full = format!("refs/heads/{}", r.branch);
    let at = src.commit(&full);
    ensure!(
        at == r.brought,
        "someone else moved the branch {} here",
        r.branch
    );
    run(eye.git(&["update-ref", "refs/heads/run", tip]), None, QUICK)?.good()?;
    let mut c = src.git(&[
        "-c",
        "fetch.fsckObjects=true",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--recurse-submodules=no",
    ]);
    // Moved back too when the agent rewrote its branch: it is still where
    // we put it.
    c.arg(eye.path()).arg(format!("+refs/heads/run:{full}"));
    run(c, None, LONG)?.good()?;
    Ok(Some(tip.clone()))
}

/// Puts back what Git would run commands from in a clone, whatever the
/// agent made of it: the node's owner may go and use Git there. The
/// isolation refuses most of this already; not every backend can refuse all.
fn disarm(path: &Path, r: &Record) -> Result<()> {
    let Some(config) = r.config.as_ref().filter(|_| r.kind == Kind::Clone) else {
        return Ok(());
    };
    let dot = crate::isolation::git_dir(path)
        .context("its .git isn't a folder any more; don't use Git in it")?;
    for p in crate::isolation::GIT_KEPT {
        let p = dot.join(p);
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => delete(&p)?,
            Ok(_) => std::fs::remove_file(&p)?,
            Err(_) => {}
        }
    }
    std::fs::write(dot.join("config"), config)?;
    std::fs::create_dir(dot.join("hooks"))?;
    Ok(())
}

/// Whether the run is still at work (or about to be).
fn working(c: &Client, run: &str) -> Result<bool> {
    use blastfurnace_proto::RunState::*;
    let state = c.with_store(|s| Ok(s.run(run)?.map(|r| r.state)))?;
    Ok(state.is_some_and(|s| {
        serde_json::from_value(json!(s)).is_ok_and(|s: blastfurnace_proto::RunState| {
            matches!(s, Queued | Running | Paused | NeedsApproval)
        })
    }))
}

/// Why a copy wasn't removed: `lost` goes beside the message in an answer.
#[derive(Debug)]
pub(crate) struct WouldLose {
    message: String,
    pub lost: Value,
}

impl std::fmt::Display for WouldLose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WouldLose {}

/// `worktree_remove {run, discard?}`.
pub(crate) fn remove_action(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let run = r["run"].as_str().context("run is required")?;
    let discard = match &r["discard"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => bail!("invalid: discard is true or false"),
    };
    // Not from inside a run. (An agent with no isolation can do whatever
    // its account can; this only stops one that asks.)
    ensure!(
        std::env::var_os("BLASTFURNACE_RUN").is_none(),
        "forbidden: only a person removes a run's copy, not an agent at work"
    );
    let agent = c.with_store(|s| Ok(s.account(&sess.account)?.is_some_and(|a| a.agent)))?;
    ensure!(
        !agent,
        "forbidden: only a person removes a run's copy, not an agent"
    );
    let rec = load(c, run)?.filter(|x| x.state != State::Removed);
    let rec = rec.context(
        "not found: this device keeps no copy for that run; a copy is removed on the node that made it",
    )?;
    ensure!(
        rec.account == sess.account,
        "forbidden: only the node's owner removes a run's copy"
    );
    remove(c, rec, discard)
}

fn remove(c: &Client, mut r: Record, discard: bool) -> Result<Value> {
    ensure!(
        !working(c, &r.run)?,
        "conflict: the run is still at work; stop it first"
    );
    let home = home(c)?;
    let lock = lock_file(&home, &r.run)?;
    lock.0.try_lock().map_err(|_| anyhow!(BUSY))?;
    // As it is now that nothing else can change it.
    r = load(c, &r.run)?.unwrap_or(r);
    let there = ours(&home, &r)?.is_some();
    let lost = match r.state {
        State::Ready if there => look(&home, &r)?,
        _ => Lost::default(),
    };
    if !lost.nothing() && !discard {
        return Err(WouldLose {
            message: lost.message(&r),
            lost: lost.json(&r),
        }
        .into());
    }
    let discarding = !lost.nothing();
    let was = r.state;
    r.state = State::Removing;
    save(c, &r)?;
    take_away(&home, &r)?;
    let dropped =
        there && drop_branch(&r, discard) || was == State::Making && drop_branch(&r, false);
    r.state = State::Removed;
    save(c, &r)?;
    announce(c, &r);
    let mut out =
        json!({"run": r.run, "removed": true, "branch": r.branch, "branch_deleted": dropped});
    if discarding {
        out["discarded"] = lost.json(&r);
    }
    Ok(out)
}

/// Whether the server knows the run row's `worktree`: an older one would
/// refuse the event.
pub(crate) fn told(c: &Client) -> bool {
    c.with_store(|s| s.meta_get("server_capabilities"))
        .ok()
        .flatten()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .is_some_and(|x| x["features"]["worktrees"].as_u64().unwrap_or(0) > 0)
}

/// Says on the run that its copy is gone.
fn announce(c: &Client, r: &Record) {
    if !told(c) {
        return;
    }
    let name = c
        .with_store(|s| {
            Ok(s.run_work(&r.run)?
                .enforced
                .and_then(|e| e["isolation"]["backend"].as_str().map(str::to_string)))
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| "none".into());
    let op = blastfurnace_proto::Op::RunSandbox {
        run: r.run.clone(),
        sandbox: crate::isolation::sandbox_id(&r.run),
        name: format!("This node ({name})"),
        local: true,
        state: "gone".into(),
        ends_at: None,
        skills: vec![],
        left: None,
        enforced: None,
        worktree: Some(r.row()),
    };
    // The run may be on another node by now, or its space left: then
    // there's no one to tell.
    if let Err(e) = c.submit_now(&r.space, op) {
        eprintln!(
            "blastfurnace: couldn't say that run {}'s copy is gone: {e:#}",
            r.run
        );
    }
}

/// Finishes what a crash interrupted, and removes copies with nothing to
/// lose once they are as old as the node's settings say. Answers the runs
/// whose copies went.
pub fn tidy(c: &Client) -> Result<Vec<String>> {
    let cfg = Config::load(c)?;
    let mut gone = vec![];
    for r in all(c)? {
        let old = cfg.tidy_after_days.is_some_and(|d| {
            now_ms() - r.ended_at.unwrap_or(r.made_at) >= i64::from(d) * 86_400_000
        });
        let due = match r.state {
            State::Removed => false,
            State::Making | State::Removing => true,
            State::Ready => old,
        };
        if !due || working(c, &r.run)? {
            continue;
        }
        let run = r.run.clone();
        match remove(c, r, false) {
            Ok(_) => gone.push(run),
            // Work in it, or someone at work.
            Err(e) if e.to_string().starts_with("conflict") => {}
            Err(e) => eprintln!("blastfurnace worker: run {run}: couldn't tidy its copy: {e:#}"),
        }
    }
    Ok(gone)
}

/// Adds what only the node's owner sees to run rows: where the copy is
/// (`path`), what `.worktreeinclude` did (`include`) and why the work
/// couldn't be brought back (`note`). They are only in this device's own
/// library, so on any other device there is nothing to add.
pub(crate) fn add_paths(c: &Client, rows: &mut Value) -> Result<()> {
    let Some(sess) = c.session()? else {
        return Ok(());
    };
    let Some(rows) = rows.as_array_mut() else {
        return Ok(());
    };
    if c.is_server_side() || rows.is_empty() {
        return Ok(());
    }
    let mine: std::collections::HashMap<String, Record> = all(c)?
        .into_iter()
        .filter(|r| r.account == sess.account)
        .map(|r| (r.run.clone(), r))
        .collect();
    if mine.is_empty() {
        return Ok(());
    }
    let home = home(c)?;
    for row in rows {
        // A run that went on to another node shows the copy there.
        if row["node"].as_str() != Some(sess.device.as_str()) {
            continue;
        }
        let Some(r) = row["id"].as_str().and_then(|id| mine.get(id)) else {
            continue;
        };
        if matches!(r.state, State::Making | State::Removing) {
            continue;
        }
        let mut w = serde_json::to_value(r.row())?;
        if r.state == State::Ready {
            w["path"] = json!(home.join(&r.name));
            if let Some(i) = &r.include {
                w["include"] = json!(i);
            }
            if let Some(n) = &r.note {
                w["note"] = json!(n);
            }
        }
        row["worktree"] = w;
    }
    Ok(())
}

/// Takes out of an answer to an agent what only the node's owner sees.
pub(crate) fn hide_paths(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(hide_paths),
        Value::Object(o) => {
            if let Some(w) = o.get_mut("worktree").and_then(Value::as_object_mut) {
                for k in ["path", "include", "note"] {
                    w.remove(k);
                }
            }
            o.values_mut().for_each(hide_paths);
        }
        _ => {}
    }
}

/// A run's folder and its isolation, for something that works there beside
/// the agent.
pub struct Place {
    /// Where to start.
    pub dir: PathBuf,
    /// Puts a command in the run's isolation, with a home folder of its
    /// own that goes when this is dropped.
    pub iso: Wrapper,
    /// Keeps the copy from being removed meanwhile.
    pub copy: Copy,
}

/// The folder and isolation of run `run` on this node, for `program`: the
/// same copy the agent has, under the policy the run has now. `Err(why)`
/// when this node can't keep to that policy, or keeps runs apart in another
/// way by now than the copy was made for: nothing is run with less.
pub fn enter(c: &Client, run: &str, program: &str) -> Result<std::result::Result<Place, String>> {
    let home = home(c)?;
    let hold = lock_file(&home, run)?;
    hold.0.try_lock_shared().map_err(|_| anyhow!(BUSY))?;
    let r = load(c, run)?
        .filter(|r| r.state == State::Ready)
        .context("not found: this node keeps no copy for that run")?;
    let sess = c.require_session()?;
    ensure!(
        r.account == sess.account,
        "forbidden: that copy is another account's"
    );
    let row = c
        .with_store(|s| s.run(run))?
        .context("not found: no such run")?;
    let row = serde_json::to_value(row)?;
    let dir = work_dir(&home, &r)?;
    let ready = match crate::isolation::ready(c, &row, &r.space, &[])? {
        Ok(x) => x,
        Err(why) => return Ok(Err(why)),
    };
    if (ready.level() > Level::None) != (r.kind == Kind::Clone) {
        return Ok(Err(
            "the run's copy was made for another isolation level".into()
        ));
    }
    let iso = ready.wrap(
        c,
        &format!("{}.beside", hex::encode(rand::random::<[u8; 6]>())),
        &dir,
        program,
    )?;
    Ok(Ok(Place {
        dir: dir.clone(),
        iso,
        copy: Copy {
            home,
            record: std::sync::Mutex::new(r),
            dir,
            changed: Default::default(),
            _hold: hold,
        },
    }))
}

#[cfg(test)]
mod tests;
