// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What a run changed (feature `run.diff`). When a run that worked in its
//! own copy ends, its node attaches the changes to the run's answer as one
//! patch and names that file, with its SHA-256, in a signed `diff`
//! artifact. `run_diff` reads it back, checked against that hash.

use crate::worktree::Diff;
use crate::Client;
use anyhow::{Context, Result};
use serde_json::{json, Value};

/// A file of ours for as long as this lives, in the library's own folder.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(c: &Client) -> Scratch {
        Scratch(
            c.dir()
                .join(format!(".{}.patch", blastfurnace_proto::new_id("x"))),
        )
    }

    fn path(&self) -> Result<&str> {
        self.0.to_str().context("a folder name that isn't UTF-8")
    }

    fn write(&self, text: &str) -> Result<()> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        Ok(std::io::Write::write_all(
            &mut o.open(&self.0)?,
            text.as_bytes(),
        )?)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A patch is at most this long; whole files are left out past it.
const MOST: usize = 8 * 1024 * 1024;

/// The patch file by file, each part from its `diff --git` line.
fn parts(patch: &str) -> Vec<&str> {
    let mut at: Vec<usize> = patch
        .match_indices("diff --git ")
        .map(|(i, _)| i)
        .filter(|i| *i == 0 || patch.as_bytes()[i - 1] == b'\n')
        .collect();
    at.push(patch.len());
    at.windows(2).map(|w| &patch[w[0]..w[1]]).collect()
}

/// One file's part: its name, what happened to it and its line counts.
fn file(part: &str) -> Value {
    let (mut path, mut old, mut status) = (None, None, "changed");
    let (mut added, mut removed, mut binary, mut body) = (0u64, 0u64, false, false);
    // Git ends a name that has a space in it with a tab, and quotes one
    // with a control character.
    let name = |t: &str, side: &str| -> Option<String> {
        let t = t.trim_end_matches('\t');
        let t = t
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .unwrap_or(t);
        (t != "/dev/null").then(|| t.strip_prefix(side).unwrap_or(t).to_string())
    };
    for l in part.lines() {
        if body {
            match l.as_bytes().first() {
                Some(b'+') => added += 1,
                Some(b'-') => removed += 1,
                _ => {}
            }
        } else if l.starts_with("@@ ") {
            body = true;
        } else if let Some(t) = l.strip_prefix("--- ") {
            old = name(t, "a/");
        } else if let Some(t) = l.strip_prefix("+++ ") {
            path = name(t, "b/");
        } else if let Some(t) = l.strip_prefix("rename from ") {
            old = name(t, "");
            status = "renamed";
        } else if let Some(t) = l.strip_prefix("rename to ") {
            path = name(t, "");
        } else if l.starts_with("new file mode") {
            status = "added";
        } else if l.starts_with("deleted file mode") {
            status = "deleted";
        } else if l.starts_with("Binary files ") {
            binary = true;
        }
    }
    // Neither a mode change, an empty file nor a binary one has the lines
    // above: `diff --git a/<name> b/<name>`, the same name twice.
    let path = path.or_else(|| old.clone()).or_else(|| {
        let l = part.lines().next()?.strip_prefix("diff --git a/")?;
        l.get(l.len().checked_sub(3)? / 2 + 3..).map(str::to_string)
    });
    let mut v = json!({"path": path, "status": status, "added": added, "removed": removed});
    if status == "renamed" {
        v["old_path"] = json!(old);
    }
    if binary {
        v["binary"] = json!(true);
    }
    v
}

/// The files a patch changes: `[{path, old_path?, status, added, removed, binary?}]`.
pub(crate) fn files(patch: &str) -> Vec<Value> {
    parts(patch).into_iter().map(file).collect()
}

/// Attaches `d` to the run's answer and answers the artifact that names
/// it. `None` when the run changed nothing.
pub(crate) fn keep(c: &Client, space: &str, comment: &str, d: &Diff) -> Result<Option<Value>> {
    if c.space_is_e2ee(space)? {
        // Not even for a moment: the server would hold it readable.
        return Ok(None);
    }
    // Nothing leaves this machine with a secret in it.
    let text = String::from_utf8_lossy(&d.patch);
    let text = crate::secrets::scrub(c, &text);
    let (mut text, _) = blastfurnace_proto::firewall::redact(&text);
    let mut left = d.left_out.clone();
    if text.len() > MOST {
        let mut kept = 0;
        let mut out = String::new();
        for p in parts(&text) {
            if kept + p.len() <= MOST {
                kept += p.len();
                out.push_str(p);
            } else {
                left.push(file(p)["path"].as_str().unwrap_or("?").to_string());
            }
        }
        text = out;
    }
    let all = files(&text);
    if all.is_empty() && left.is_empty() {
        return Ok(None);
    }
    let sum = |k: &str| all.iter().filter_map(|f| f[k].as_u64()).sum::<u64>();
    let n = all.len() + left.len();
    let mut title = format!(
        "{n} file{}, +{} −{}",
        if n == 1 { "" } else { "s" },
        sum("added"),
        sum("removed")
    );
    if !left.is_empty() {
        title.push_str(&format!(" ({} too large to show)", left.len()));
        // Before the first `diff --git`, where a patch may say anything.
        let names: String = left
            .iter()
            .take(200)
            .map(|p| format!("Left out: {}\n", p.replace('\n', " ")))
            .collect();
        text.insert_str(0, &names);
    }
    let at = Scratch::new(c);
    at.write(&text)?;
    let sess = c.require_session()?;
    let up = c.file_upload(
        &sess,
        at.path()?,
        Some("changes.patch"),
        Some("text/x-patch"),
    )?;
    let done = c.attach_files(space, comment, &[up], true)?;
    let f = &done[0]["file"];
    Ok(Some(
        json!({"kind": "diff", "title": title, "comment": comment, "file": f["id"], "sha256": f["sha256"]}),
    ))
}

/// `run_diff {run}`.
pub(crate) fn read(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let run = r["run"].as_str().context("invalid: run is missing")?;
    let made: Option<String> = c.with_store(|st| {
        let mut q = st
            .conn()
            .prepare("SELECT artifacts FROM runs WHERE id = ?1")?;
        let mut rows = q.query([run])?;
        Ok(match rows.next()? {
            Some(x) => Some(x.get(0)?),
            None => None,
        })
    })?;
    let made: Vec<Value> = serde_json::from_str(&made.context("not found: no such run")?)?;
    // Sent back and done again: the last one is the run as it is now.
    let a = made
        .iter()
        .rev()
        .find(|a| a["kind"] == "diff" && a["file"].is_string())
        .context("not found: this run has no diff")?;
    let at = Scratch::new(c);
    c.file_download(
        &sess,
        a["file"].as_str().unwrap_or(""),
        at.path()?,
        None,
        a["sha256"].as_str(),
        // Read here as text, never opened.
        true,
    )?;
    let patch = String::from_utf8_lossy(&std::fs::read(&at.0)?).into_owned();
    let start = patch.find("diff --git ").unwrap_or(patch.len());
    let left: Vec<&str> = patch[..start]
        .lines()
        .filter_map(|l| l.strip_prefix("Left out: "))
        .collect();
    Ok(
        json!({"run": run, "title": a["title"], "comment": a["comment"], "file": a["file"], "sha256": a["sha256"],
              "files": files(&patch), "left_out": left, "patch": &patch[start..]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_is_read_file_by_file() {
        let p = "diff --git a/a b.txt b/a b.txt\nindex 1..2 100644\n--- a/a b.txt\t\n+++ b/a b.txt\t\n@@ -1,2 +1,2 @@\n--- old\n+++ new\n+x\ndiff --git a/日本.md b/日本.md\nnew file mode 100644\n--- /dev/null\n+++ b/日本.md\n@@ -0,0 +1 @@\n+diff --git a/x b/x\ndiff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\ndiff --git a/o b/n\nsimilarity index 100%\nrename from o\nrename to n\ndiff --git a/i.png b/i.png\nnew file mode 100644\nBinary files /dev/null and b/i.png differ\ndiff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
        assert_eq!(
            json!(files(p)),
            json!([
                {"path": "a b.txt", "status": "changed", "added": 2, "removed": 1},
                {"path": "日本.md", "status": "added", "added": 1, "removed": 0},
                {"path": "run.sh", "status": "changed", "added": 0, "removed": 0},
                {"path": "n", "old_path": "o", "status": "renamed", "added": 0, "removed": 0},
                {"path": "i.png", "status": "added", "added": 0, "removed": 0, "binary": true},
                {"path": "gone", "status": "deleted", "added": 0, "removed": 1},
            ])
        );
        assert!(files("").is_empty());
    }
}
