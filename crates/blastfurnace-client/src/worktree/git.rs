// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Git, called so that nothing in a repository runs.
//!
//! Every command starts with an empty environment and settings that turn
//! off hooks, the file system monitor, credential helpers, signing and
//! every transport but local files ([`git`]); the machine's and the
//! person's own Git settings aren't read.
//!
//! An isolated run's clone is read as data only. Its `.git` belongs to the
//! agent, so no Git command ever uses it as its repository: [`refs_of`]
//! reads its refs as plain files, and [`Eye`] is a throwaway repository of
//! our own, with our own settings, that borrows the clone's objects after
//! [`plain_objects`] found nothing but ordinary files there. Filters a
//! `.gitattributes` names have no program there, so none runs.

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// For commands that only look things up.
pub(super) const QUICK: Duration = Duration::from_secs(60);
/// For ones that read or write a whole repository.
pub(super) const LONG: Duration = Duration::from_secs(1800);
/// The most of a command's output kept.
const MAX_OUT: u64 = 256 << 20;
/// The largest ref file, and `packed-refs`, read from a clone.
const MAX_REF: u64 = 4096;
const MAX_PACKED: u64 = 32 << 20;
/// The most refs, and files among its objects, looked at in a clone.
const MAX_ENTRIES: usize = 500_000;

const NOWHERE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// `git`, with nothing of the environment and nothing it could start.
pub(super) fn git() -> Command {
    let mut c = Command::new("git");
    c.env_clear();
    for k in ["PATH", "TMPDIR", "SystemRoot", "TEMP"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    c.env("HOME", NOWHERE)
        .env("XDG_CONFIG_HOME", NOWHERE)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NOWHERE)
        .env("GIT_CONFIG_SYSTEM", NOWHERE)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "false")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_EDITOR", "false")
        .env("GIT_PAGER", "cat")
        // Only repositories on this disk: no ext::, ssh or http.
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0");
    let hooks = format!("core.hooksPath={NOWHERE}");
    for kv in [
        hooks.as_str(),
        "core.fsmonitor=false",
        "core.autocrlf=false",
        "submodule.recurse=false",
        "worktree.useRelativePaths=false",
        "fetch.recurseSubmodules=false",
        "fetch.writeCommitGraph=false",
        "gc.auto=0",
        "maintenance.auto=false",
        "credential.helper=",
        "commit.gpgSign=false",
        "log.showSignature=false",
        "advice.detachedHead=false",
    ] {
        c.args(["-c", kv]);
    }
    c
}

pub(super) struct Out {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Out {
    /// Its output as a line of text, or its complaint as an error.
    pub fn line(self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.good()?).trim().to_string())
    }

    pub fn good(self) -> Result<Vec<u8>> {
        if !self.ok {
            bail!("git: {}", clip(self.stderr.trim(), 500));
        }
        Ok(self.stdout)
    }
}

pub(super) fn clip(t: &str, n: usize) -> String {
    t.chars().take(n).collect()
}

/// Runs `cmd` with `input`, for at most `limit`.
pub(super) fn run(cmd: Command, input: Option<Vec<u8>>, limit: Duration) -> Result<Out> {
    Ok(run_to(cmd, input, limit)?.context("git took too long")?.0)
}

/// Runs `cmd` in its own process group; `None` when it ran past `limit`
/// and was ended with everything it started. Answers its exit code too.
pub(super) fn run_to(
    mut cmd: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
) -> Result<Option<(Out, Option<i32>)>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let program = cmd.get_program().to_string_lossy().to_string();
    let mut child = cmd
        .stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't start {program}"))?;
    if let (Some(mut to), Some(b)) = (child.stdin.take(), input) {
        std::thread::spawn(move || {
            let _ = to.write_all(&b);
        });
    }
    // What it says, as it says it: another program this one starts at the
    // same moment can inherit the pipe and hold it open for as long as it
    // runs, so its end isn't waited for without limit.
    let drain = |r: Option<Box<dyn Read + Send>>| {
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let to = said.clone();
        let t = std::thread::spawn(move || {
            let Some(mut r) = r else { return };
            let mut part = vec![0; 64 * 1024];
            while let Ok(n) = r.read(&mut part) {
                if n == 0 {
                    break;
                }
                let mut v = to.lock().unwrap_or_else(|e| e.into_inner());
                // The rest is read and dropped, so the command can end.
                if v.len() as u64 <= MAX_OUT {
                    v.extend_from_slice(&part[..n]);
                }
            }
        });
        (t, said)
    };
    let take = |said: &std::sync::Mutex<Vec<u8>>| {
        std::mem::take(&mut *said.lock().unwrap_or_else(|e| e.into_inner()))
    };
    let (out, out_said) = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let (err, err_said) = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let began = Instant::now();
    let mut nap = Duration::from_millis(2);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if began.elapsed() > limit {
            end_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(100));
    };
    // Something it left running may still hold its output: that ends too.
    let wait = |t: Duration| {
        let since = Instant::now();
        while !(out.is_finished() && err.is_finished()) && since.elapsed() < t {
            std::thread::sleep(Duration::from_millis(5));
        }
        out.is_finished() && err.is_finished()
    };
    if !wait(Duration::from_millis(500)) {
        end_group(child.id());
        // It and all it started have ended, so what it said is read.
        wait(Duration::from_secs(2));
    }
    let stdout = take(&out_said);
    ensure!(
        stdout.len() as u64 <= MAX_OUT,
        "{program} said more than can be read"
    );
    Ok(Some((
        Out {
            ok: status.success(),
            stdout,
            stderr: String::from_utf8_lossy(&take(&err_said)).into_owned(),
        },
        status.code(),
    )))
}

fn end_group(pid: u32) {
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(not(unix))]
    let _ = pid;
}

/// The node owner's own repository, which a copy is made from.
#[derive(Debug, Clone)]
pub(super) struct Source {
    /// The top of the checkout.
    pub top: PathBuf,
    /// Its repository (`.git`, or the main one of a linked worktree).
    pub common: PathBuf,
    /// The folder inside it that runs work in, or "".
    pub sub: String,
    /// Filters its settings name: `filter.<name>.…`.
    filters: Vec<String>,
}

impl Source {
    /// The repository `dir` is in; `None` when it isn't in one.
    pub fn find(dir: &Path) -> Result<Option<Source>> {
        let dir = dir
            .canonicalize()
            .with_context(|| format!("the folder {} isn't there", dir.display()))?;
        if !dir
            .ancestors()
            .any(|d| std::fs::symlink_metadata(d.join(".git")).is_ok())
        {
            return Ok(None);
        }
        let mut c = git();
        c.arg("-C").arg(&dir).args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--show-prefix",
        ]);
        let out = run(c, None, QUICK)?
            .good()
            .with_context(|| format!("couldn't read the repository at {}", dir.display()))?;
        let text = String::from_utf8(out).context("a folder name that isn't UTF-8")?;
        let mut l = text.split('\n');
        let (top, common) = (l.next().unwrap_or(""), l.next().unwrap_or(""));
        ensure!(
            Path::new(top).is_absolute() && Path::new(common).is_absolute(),
            "couldn't read the repository at {}",
            dir.display()
        );
        Ok(Some(Source {
            filters: filters(Path::new(top)),
            top: top.into(),
            common: common.into(),
            sub: l.next().unwrap_or("").trim_end_matches('/').to_string(),
        }))
    }

    pub fn git<I: AsRef<std::ffi::OsStr>>(&self, args: &[I]) -> Command {
        let mut c = git();
        // Filter programs its settings name (Git LFS, say) don't run.
        for f in &self.filters {
            for k in ["smudge", "clean", "process"] {
                c.arg("-c").arg(format!("filter.{f}.{k}="));
            }
            c.arg("-c").arg(format!("filter.{f}.required=false"));
        }
        c.arg("-C").arg(&self.top).args(args);
        c
    }

    pub fn line<I: AsRef<std::ffi::OsStr>>(&self, args: &[I]) -> Result<String> {
        run(self.git(args), None, QUICK)?.line()
    }

    /// The commit a ref is at.
    pub fn commit(&self, r: &str) -> Option<String> {
        self.line(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{r}^{{commit}}"),
        ])
        .ok()
        .filter(|x| is_oid(x))
    }

    /// Refs that hold `commit`, but the run's own branch.
    pub fn kept_by(&self, commit: &str, branch: &str) -> bool {
        let own = format!("refs/heads/{branch}");
        self.line(&[
            "for-each-ref",
            "--format=%(refname)",
            &format!("--contains={commit}"),
        ])
        .is_ok_and(|l| l.lines().any(|r| r != own))
    }

    pub fn objects(&self) -> PathBuf {
        self.common.join("objects")
    }

    pub fn format(&self) -> Result<String> {
        let f = self.line(&["rev-parse", "--show-object-format"])?;
        ensure!(matches!(f.as_str(), "sha1" | "sha256"), "git: {f} objects");
        Ok(f)
    }
}

fn filters(top: &Path) -> Vec<String> {
    let mut c = git();
    c.arg("-C").arg(top).args([
        "config",
        "-z",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.",
    ]);
    let Ok(out) = run(c, None, QUICK) else {
        return vec![];
    };
    let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|k| {
            let k = k.strip_prefix("filter.")?;
            // `-c` can't name one with an equals sign in it.
            Some(k.rsplit_once('.')?.0.to_string()).filter(|k| !k.contains('='))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

pub(super) fn is_oid(t: &str) -> bool {
    matches!(t.len(), 40 | 64)
        && t.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A small ordinary file; `None` when there is none.
fn read_plain(p: &Path, max: u64) -> Result<Option<String>> {
    let Ok(m) = std::fs::symlink_metadata(p) else {
        return Ok(None);
    };
    ensure!(
        m.is_file(),
        "{} isn't an ordinary file",
        p.file_name().unwrap_or_default().to_string_lossy()
    );
    let mut s = String::new();
    std::fs::File::open(p)?
        .take(max + 1)
        .read_to_string(&mut s)
        .context("a ref that isn't text")?;
    ensure!(s.len() as u64 <= max, "a ref file is too large");
    Ok(Some(s))
}

/// Where a repository's branches and `HEAD` are.
#[derive(Debug, Default, Clone)]
pub(super) struct Refs {
    pub head: Option<String>,
    pub all: std::collections::BTreeMap<String, String>,
}

/// What `HEAD` says: a commit, or the ref it's on.
pub(super) fn read_head(dir: &Path) -> Result<std::result::Result<String, String>> {
    let t = read_plain(&dir.join("HEAD"), MAX_REF)?.context("no HEAD")?;
    let t = t.trim();
    match t.strip_prefix("ref:") {
        Some(r) => Ok(Err(r.trim().to_string())),
        None if is_oid(t) => Ok(Ok(t.to_string())),
        None => bail!("HEAD isn't a commit or a ref"),
    }
}

/// Reads `dir` (a clone's `.git`) as plain files; no Git command does.
pub(super) fn refs_of(dir: &Path) -> Result<Refs> {
    ensure!(
        std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()),
        "its .git isn't a folder"
    );
    ensure!(
        !dir.join("reftable").exists(),
        "its refs are kept in a way that isn't read"
    );
    let mut out = Refs::default();
    for l in read_plain(&dir.join("packed-refs"), MAX_PACKED)?
        .unwrap_or_default()
        .lines()
    {
        if let Some((oid, name)) = l.split_once(' ') {
            if is_oid(oid) && name.starts_with("refs/") {
                out.all.insert(name.to_string(), oid.to_string());
            }
        }
    }
    let mut stack = vec![(dir.join("refs"), "refs".to_string())];
    let mut n = 0;
    while let Some((d, name)) = stack.pop() {
        ensure!(
            std::fs::symlink_metadata(&d)?.is_dir(),
            "a link among its refs"
        );
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            n += 1;
            ensure!(n <= MAX_ENTRIES, "too many refs");
            let name = format!("{name}/{}", e.file_name().to_string_lossy());
            let t = e.file_type()?;
            if t.is_dir() {
                stack.push((e.path(), name));
                continue;
            }
            ensure!(t.is_file(), "a link among its refs");
            let v = read_plain(&e.path(), MAX_REF)?.unwrap_or_default();
            if is_oid(v.trim()) {
                out.all.insert(name, v.trim().to_string());
            }
        }
    }
    out.head = match read_head(dir)? {
        Ok(oid) => Some(oid),
        Err(r) => out.all.get(&r).cloned(),
    };
    Ok(out)
}

/// Makes sure a clone's objects are its own ordinary files: nothing
/// borrowed from another repository, no link, pipe or device.
pub(super) fn plain_objects(dir: &Path) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    let mut n = 0;
    while let Some(d) = stack.pop() {
        ensure!(
            std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()),
            "a link among its objects"
        );
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            n += 1;
            ensure!(n <= MAX_ENTRIES, "too many files among its objects");
            let name = e.file_name();
            ensure!(
                name != "alternates" && name != "http-alternates",
                "it borrows objects from another repository"
            );
            let t = e.file_type()?;
            if t.is_dir() {
                stack.push(e.path());
            } else {
                ensure!(t.is_file(), "a link among its objects");
            }
        }
    }
    Ok(())
}

/// Work in a copy that is nowhere else.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Loose {
    /// Changed, deleted or staged files.
    pub changed: Vec<String>,
    /// New files Git doesn't know.
    pub new: Vec<String>,
}

/// A throwaway repository of our own to look at a copy through. It has our
/// settings and borrows the copy's objects.
pub(super) struct Eye {
    dir: PathBuf,
}

impl Drop for Eye {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Eye {
    /// Makes one at `dir` (outside every copy) on `objects`. `src` is the
    /// node owner's repository, for what a shallow one leaves out.
    pub fn open(dir: PathBuf, objects: &Path, src: &Source) -> Result<Eye> {
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = git();
        c.args(["init", "--quiet", "--bare", "--template="])
            .arg(format!("--object-format={}", src.format()?))
            .arg(&dir);
        run(c, None, QUICK)?.good()?;
        let eye = Eye { dir };
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(eye.dir.join("config"))?;
        // A commit graph or pack index the agent wrote isn't believed.
        writeln!(
            f,
            "[core]\n\tcommitGraph = false\n\tmultiPackIndex = false\n\thooksPath = {NOWHERE}\n\tfsmonitor = false"
        )?;
        let info = eye.dir.join("objects").join("info");
        std::fs::create_dir_all(&info)?;
        let from = objects.to_str().context("a folder name that isn't UTF-8")?;
        ensure!(!from.contains('\n'), "a folder name with a line break");
        std::fs::write(info.join("alternates"), format!("{from}\n"))?;
        if let Ok(s) = std::fs::read(src.common.join("shallow")) {
            std::fs::write(eye.dir.join("shallow"), s)?;
        }
        Ok(eye)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn git<I: AsRef<std::ffi::OsStr>>(&self, args: &[I]) -> Command {
        let mut c = git();
        c.arg("--git-dir").arg(&self.dir).args(args);
        c
    }

    /// How many commits `tips` have that `base` (and `than`) don't.
    pub fn count(&self, tips: &[String], than: &[String]) -> Result<u32> {
        if tips.is_empty() {
            return Ok(0);
        }
        let mut a = vec!["rev-list", "--count"];
        a.extend(tips.iter().map(String::as_str));
        a.push("--not");
        a.extend(than.iter().map(String::as_str));
        a.push("--");
        run(self.git(&a), None, LONG)?
            .line()?
            .parse()
            .map_err(|_| anyhow!("git: no count"))
    }

    /// Their first lines, newest first, at most `n`.
    pub fn subjects(&self, tips: &[String], than: &[String], n: usize) -> Vec<(String, String)> {
        let max = format!("--max-count={n}");
        let mut a = vec!["log", "-z", "--format=%h %s", "--no-ext-diff", &max];
        a.extend(tips.iter().map(String::as_str));
        a.push("--not");
        a.extend(than.iter().map(String::as_str));
        a.push("--");
        let Ok(out) = run(self.git(&a), None, LONG).and_then(Out::good) else {
            return vec![];
        };
        String::from_utf8_lossy(&out)
            .split('\0')
            .filter_map(|l| l.split_once(' '))
            .map(|(id, s)| (id.to_string(), clip(s, 200)))
            .collect()
    }

    /// The files in `work` that differ from `head`, every file compared:
    /// the copy's own index isn't believed.
    pub fn loose(&self, work: &Path, head: &str) -> Result<Loose> {
        let with = |args: &[&str]| {
            let mut c = git();
            c.arg("--git-dir")
                .arg(&self.dir)
                .arg("--work-tree")
                .arg(work)
                .args(args)
                .current_dir(work);
            c
        };
        // What the index is compared with.
        run(
            with(&["update-ref", "--no-deref", "HEAD", head]),
            None,
            QUICK,
        )?
        .good()?;
        run(with(&["read-tree", head]), None, LONG)?.good()?;
        let mut out = Loose::default();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let status = run(
            with(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                // Looking into a submodule would run Git on its settings.
                "--ignore-submodules=all",
            ]),
            None,
            LONG,
        )?
        .good()?;
        for e in status.split(|b| *b == 0).filter(|e| e.len() > 3) {
            let p = text(&e[3..]);
            if e.starts_with(b"??") {
                out.new.push(p);
            } else {
                out.changed.push(p);
            }
        }
        // Submodules aren't filled in in a copy, so anything there is new.
        let index = run(with(&["ls-files", "-s", "-z"]), None, LONG)?.good()?;
        for e in index
            .split(|b| *b == 0)
            .filter(|e| e.starts_with(b"160000 "))
        {
            if let Some(i) = e.iter().position(|b| *b == b'\t') {
                let p = text(&e[i + 1..]);
                let full = work.join(&p);
                let empty = match std::fs::symlink_metadata(&full) {
                    Err(_) => true,
                    Ok(m) => {
                        m.is_dir() && std::fs::read_dir(&full).is_ok_and(|mut d| d.next().is_none())
                    }
                };
                if !empty {
                    out.new.push(p);
                }
            }
        }
        Ok(out)
    }

    /// Everything `work` has that `base` doesn't, committed or not, as one
    /// patch. Comes after [`Eye::loose`], which filled our index with the
    /// copy's last commit. Files over [`BIG`] that aren't committed, and
    /// what's in submodules, are named and left out.
    pub fn diff(&self, work: &Path, loose: &Loose, base: &str) -> Result<Diff> {
        let mut out = Diff::default();
        let mut names = vec![];
        for p in loose.changed.iter().chain(&loose.new) {
            match std::fs::symlink_metadata(work.join(p)) {
                Ok(m) if m.is_dir() || m.len() > BIG => out.left_out.push(p.clone()),
                _ => {
                    names.extend_from_slice(p.as_bytes());
                    names.push(0);
                }
            }
        }
        let mut c = git();
        c.arg("--git-dir")
            .arg(&self.dir)
            .arg("--work-tree")
            .arg(work)
            .args(["update-index", "--add", "--remove", "-z", "--stdin"])
            .current_dir(work);
        run(c, Some(names), LONG)?.good()?;
        out.patch = run(
            self.git(&[
                "-c",
                "core.quotePath=false",
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--find-renames",
                "--ignore-submodules=all",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                base,
                "--",
            ]),
            None,
            LONG,
        )?
        .good()?;
        Ok(out)
    }
}

/// An uncommitted file bigger than this isn't put in a [`Diff`].
const BIG: u64 = 1024 * 1024;

/// What a run changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diff {
    pub patch: Vec<u8>,
    /// Changed files that aren't in it.
    pub left_out: Vec<String>,
}
