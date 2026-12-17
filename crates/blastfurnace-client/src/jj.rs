// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Reading a Jujutsu (jj) repository on this device, so the server learns
//! which Git commits belong to which jj change (see the server's
//! `changes` module). Runs the `jj` command line; nothing is written to the
//! repository.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Changes worth telling the server about by default: the ones not yet
/// in trunk, leaving out an empty, undescribed working copy.
pub const DEFAULT_REVSET: &str = "mutable() & ~(empty() & description(exact:\"\"))";

const TEMPLATE: &str =
    "change_id ++ \"\\t\" ++ commit_id ++ \"\\t\" ++ description.first_line() ++ \"\\n\"";

/// One jj change at one commit.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub change: String,
    pub commit: String,
    pub title: String,
}

fn jj_bin() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join("jj")).collect())
        .unwrap_or_default();
    places.push("/opt/homebrew/bin/jj".into());
    places.push("/usr/local/bin/jj".into());
    if let Some(h) = std::env::var_os("HOME") {
        places.push(Path::new(&h).join(".cargo/bin/jj"));
    }
    places.into_iter().find(|p| p.is_file())
}

/// Runs jj in `dir` with `args`, for at most 30 seconds.
fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let bin = jj_bin().context("jj isn't installed (https://jj-vcs.github.io/jj/)")?;
    let mut child = Command::new(bin)
        .current_dir(dir)
        .args(args)
        .args(["--no-pager", "--color", "never", "--ignore-working-copy"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running jj")?;
    let read = |r: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut v);
            }
            v
        })
    };
    let out = read(child.stdout.take().map(|r| Box::new(r) as _));
    let err = read(child.stderr.take().map(|r| Box::new(r) as _));
    let end = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            bail!("jj didn't finish in 30 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = String::from_utf8_lossy(&out.join().unwrap_or_default()).to_string();
    if !status.success() {
        let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).to_string();
        bail!("jj: {}", err.trim());
    }
    Ok(out)
}

/// Parses `change \t commit \t title` lines.
pub fn parse(out: &str) -> Vec<Change> {
    out.lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            let change = p.next()?.trim().to_string();
            let commit = p.next()?.trim().to_ascii_lowercase();
            let title = p.next().unwrap_or("").trim().to_string();
            let ok = (8..=64).contains(&change.len())
                && change.bytes().all(|b| (b'k'..=b'z').contains(&b))
                && (commit.len() == 40 || commit.len() == 64)
                && commit.bytes().all(|b| b.is_ascii_hexdigit());
            ok.then_some(Change {
                change,
                commit,
                title,
            })
        })
        .collect()
}

/// `owner/name` from a Git remote URL (`git@host:owner/name.git`,
/// `https://host/owner/name`, `ssh://git@host:22/group/sub/name.git`).
pub fn repo_from_url(url: &str) -> Option<String> {
    let u = url.trim();
    let path = if let Some((_, rest)) = u.split_once("://") {
        rest.split_once('/')?.1
    } else if let Some((host, rest)) = u.split_once(':') {
        if host.contains('/') {
            return None;
        }
        rest
    } else {
        return None;
    };
    let path = path.trim_matches('/').trim_end_matches(".git");
    (path.contains('/') && !path.contains("..")).then(|| path.to_string())
}

/// The forge's name for the repository: from the `origin` remote, or the
/// only remote.
pub fn repo_name(dir: &Path) -> Result<String> {
    let out = run(dir, &["git", "remote", "list"])?;
    let remotes: Vec<(String, String)> = out
        .lines()
        .filter_map(|l| {
            let (n, u) = l.split_once(char::is_whitespace)?;
            Some((n.to_string(), u.trim().to_string()))
        })
        .collect();
    let url = remotes
        .iter()
        .find(|(n, _)| n == "origin")
        .or(if remotes.len() == 1 {
            remotes.first()
        } else {
            None
        })
        .map(|(_, u)| u.clone())
        .context("no origin remote; give repo")?;
    repo_from_url(&url).context("can't tell the repository from the origin remote; give repo")
}

/// The changes in `revset` (newest first, at most 500).
pub fn changes(dir: &Path, revset: Option<&str>) -> Result<Vec<Change>> {
    ensure!(dir.is_dir(), "no such folder: {}", dir.display());
    let out = run(
        dir,
        &[
            "log",
            "--no-graph",
            "-n",
            "500",
            "-r",
            revset.unwrap_or(DEFAULT_REVSET),
            "-T",
            TEMPLATE,
        ],
    )?;
    Ok(parse(&out))
}

/// JSON for the `jj_changes` action.
pub fn changes_json(dir: &Path, revset: Option<&str>, repo: Option<&str>) -> Result<Value> {
    let list = changes(dir, revset)?;
    let repo = match repo {
        Some(r) => Some(r.to_string()),
        None => repo_name(dir).ok(),
    };
    Ok(json!({
        "repo": repo,
        "changes": list.iter().map(|c| json!({"change": c.change, "commit": c.commit, "title": c.title})).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_log_lines_and_remotes() {
        let out = "kxzpqrstuvwlmnoyzkkkkkkkkkkkkkkk\t0123456789abcdef0123456789abcdef01234567\tAdd the thing\n\
                   nope\tzz\tbad\n\
                   lmnopqrs\t0123456789ABCDEF0123456789ABCDEF01234567\t\n";
        let c = parse(out);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].title, "Add the thing");
        assert_eq!(c[1].commit, "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(
            repo_from_url("git@github.com:acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            repo_from_url("https://gitlab.com/g/sub/app").as_deref(),
            Some("g/sub/app")
        );
        assert_eq!(
            repo_from_url("ssh://git@git.example:2222/acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(repo_from_url("/local/path"), None);
    }
}
