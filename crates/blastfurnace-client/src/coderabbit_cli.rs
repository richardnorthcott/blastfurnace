// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Runs CodeRabbit's command-line tool on a checkout and reads its
//! findings (`coderabbit review --agent`: one JSON object a line, of type
//! `review_context`, `status`, `finding`, `heartbeat`, `complete` or
//! `error`). The tool signs in as the person (`coderabbit auth login`);
//! nothing here holds a CodeRabbit key. `BLASTFURNACE_CODERABBIT` names
//! the program, `coderabbit` unless set.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A review takes a while (CodeRabbit says to allow 15 minutes).
const LONGEST: Duration = Duration::from_secs(45 * 60);
/// At most this many findings are sent.
const MAX: usize = 300;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The branch to compare with: `base`, else the remote's default branch.
fn base_of(dir: &Path, base: Option<&str>) -> String {
    if let Some(b) = base.filter(|b| !b.trim().is_empty()) {
        return b.trim().to_string();
    }
    git(dir, &["rev-parse", "--abbrev-ref", "origin/HEAD"])
        .map(|b| b.trim_start_matches("origin/").to_string())
        .unwrap_or_else(|| "main".into())
}

/// The findings of one run, as the tool writes them.
pub fn read(lines: impl Iterator<Item = String>) -> Result<Vec<Value>> {
    let mut out = vec![];
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match v["type"].as_str() {
            Some("finding") if out.len() < MAX => out.push(v),
            Some("error") => bail!(
                "CodeRabbit stopped: {}{}",
                v["errorType"].as_str().unwrap_or("error"),
                v["message"]
                    .as_str()
                    .map(|m| format!(" ({m})"))
                    .unwrap_or_default()
            ),
            Some("complete") => break,
            _ => {}
        }
    }
    Ok(out)
}

/// Runs the tool in `dir` and answers its findings.
pub fn run(dir: &Path, base: Option<&str>) -> Result<Vec<Value>> {
    anyhow::ensure!(
        git(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true"),
        "invalid: dir is not a git checkout"
    );
    let base = base_of(dir, base);
    anyhow::ensure!(
        !base.starts_with('-') && !base.contains(char::is_whitespace),
        "invalid: base is a branch name"
    );
    let program = std::env::var("BLASTFURNACE_CODERABBIT").unwrap_or_else(|_| "coderabbit".into());
    let mut child = Command::new(&program)
        .args(["review", "--agent", "--committed", "--base", &base])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| {
            format!("couldn't run {program}: install CodeRabbit's command-line tool and sign in with `coderabbit auth login`")
        })?;
    let stdout = child.stdout.take().context("no output")?;
    let started = Instant::now();
    let lines = BufReader::new(stdout)
        .lines()
        .map_while(|l| l.ok())
        .take_while(|_| started.elapsed() < LONGEST);
    let found = read(lines);
    if started.elapsed() >= LONGEST {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let found = found?;
    if !status.success() && found.is_empty() {
        bail!(
            "CodeRabbit's review didn't finish (exit {:?})",
            status.code()
        );
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_stream() {
        let lines = [
            r#"{"type":"review_context","baseBranch":"main"}"#,
            r#"{"type":"heartbeat"}"#,
            "not json",
            r#"{"type":"finding","severity":"major","fileName":"src/a.rs","startLine":3,"title":"Off by one","comment":"Use <="}"#,
            r#"{"type":"complete","status":"review_completed","findings":1}"#,
            r#"{"type":"finding","severity":"minor","fileName":"late.rs"}"#,
        ];
        let f = read(lines.iter().map(|s| s.to_string())).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0]["fileName"], "src/a.rs");
        let e = read([r#"{"type":"error","errorType":"auth"}"#.to_string()].into_iter());
        assert!(e.unwrap_err().to_string().contains("auth"));
    }
}
