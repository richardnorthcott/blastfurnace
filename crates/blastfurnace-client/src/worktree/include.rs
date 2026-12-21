// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `.worktreeinclude`: files Git ignores that a new copy needs all the same
//! (a local settings file, say).
//!
//! Anyone who can commit can write the list, and could name the owner's
//! secrets, so it does nothing until the node's owner turns it on. It is
//! read from the base commit, never from the checkout, and names files one
//! by one: no patterns and no folders. A path must stay inside the
//! checkout without passing a link, on both sides, and be a file Git
//! ignores there.

use super::git::{run, Source, QUICK};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Component, Path};

pub const FILE: &str = ".worktreeinclude";
const MAX_LIST: usize = 64 << 10;
pub const MAX_FILES: usize = 100;
pub const MAX_FILE: u64 = 1 << 20;
pub const MAX_TOTAL: u64 = 10 << 20;

/// What was copied, and what wasn't and why.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Included {
    pub copied: Vec<String>,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

/// The list's paths: a path a line, `#` comments and blank lines left out.
pub(super) fn paths(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Whether `p` is a plain path inside a checkout.
pub(super) fn plain(p: &str) -> std::result::Result<(), &'static str> {
    if p.starts_with('/') || p.starts_with('\\') || Path::new(p).is_absolute() {
        return Err("an absolute path");
    }
    if p.contains(['\0', '\\']) || p.starts_with('~') || p.len() > 1024 {
        return Err("not a plain path");
    }
    if p.ends_with('/') {
        return Err("a folder; list its files");
    }
    for part in p.split('/') {
        match part {
            ".." => return Err("a path with .."),
            "" | "." => return Err("not a plain path"),
            _ => {}
        }
        // Also what a file system may take for it: `.GIT`, `.git.`, and
        // names with characters HFS+ leaves out.
        let bare: String = part
            .chars()
            .filter(|c| c.is_ascii_graphic())
            .collect::<String>()
            .trim_end_matches(['.', ' '])
            .to_ascii_lowercase();
        if bare == ".git" || bare == "git~1" {
            return Err("Git's own files");
        }
    }
    match Path::new(p)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        true => Ok(()),
        false => Err("not a plain path"),
    }
}

/// Reads `rel` under `root` without passing a link.
fn read(root: &Path, rel: &str, left: u64) -> std::result::Result<(Vec<u8>, u32), String> {
    let mut at = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    let mut meta = None;
    for (i, part) in parts.iter().enumerate() {
        at.push(part);
        let m = std::fs::symlink_metadata(&at).map_err(|_| "not there".to_string())?;
        if m.file_type().is_symlink() {
            return Err("reached through a link".into());
        }
        let last = i + 1 == parts.len();
        if last && m.is_dir() {
            return Err("a folder; list its files".into());
        }
        if last && !m.is_file() {
            return Err("not an ordinary file".into());
        }
        if !last && !m.is_dir() {
            return Err("not there".into());
        }
        meta = Some(m);
    }
    let seen = meta.ok_or("not there")?;
    if seen.len() > MAX_FILE {
        return Err(format!("larger than {} MB", MAX_FILE >> 20));
    }
    if seen.len() > left {
        return Err(format!("past {} MB in all", MAX_TOTAL >> 20));
    }
    let f = std::fs::File::open(&at).map_err(|_| "can't be read".to_string())?;
    let now = f.metadata().map_err(|_| "can't be read".to_string())?;
    // The file that was looked at, not one put in its place.
    if !super::same_file(&seen, &now) {
        return Err("it changed while it was read".into());
    }
    let mut v = vec![];
    f.take(MAX_FILE.min(left) + 1)
        .read_to_end(&mut v)
        .map_err(|_| "can't be read".to_string())?;
    if v.len() as u64 > MAX_FILE.min(left) {
        return Err("it changed while it was read".into());
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        0o600 | (now.permissions().mode() & 0o100)
    };
    #[cfg(not(unix))]
    let mode = 0o600;
    Ok((v, mode))
}

/// Writes it under `root`, without passing a link the base commit may hold.
fn write(root: &Path, rel: &str, bytes: &[u8], mode: u32) -> std::result::Result<(), String> {
    let mut at = root.to_path_buf();
    let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err("reached through a link".into()),
            Err(_) => std::fs::create_dir(&at).map_err(|e| e.to_string())?,
        }
    }
    let mut o = std::fs::OpenOptions::new();
    // Never over anything, a link included.
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = o
        .open(at.join(name))
        .map_err(|_| "it's in the copy already".to_string())?;
    std::io::Write::write_all(&mut f, bytes).map_err(|e| e.to_string())
}

/// Copies what the list at `base` names from the checkout into `copy`.
pub(super) fn copy(src: &Source, base: &str, to: &Path) -> Result<Included> {
    let mut out = Included::default();
    let mut skip = |path: &str, reason: &str| {
        out.skipped.push(Skipped {
            path: super::git::clip(path, 200),
            reason: reason.into(),
        })
    };
    let entry = src.line(&["ls-tree", base, "--", FILE])?;
    let mut e = entry.split_whitespace();
    let (Some(mode), Some(_), Some(oid)) = (e.next(), e.next(), e.next()) else {
        return Ok(out);
    };
    if !matches!(mode, "100644" | "100755") {
        skip(FILE, "not an ordinary file");
        return Ok(out);
    }
    let size: usize = src.line(&["cat-file", "-s", oid])?.parse()?;
    if size > MAX_LIST {
        skip(FILE, "larger than 64 KB");
        return Ok(out);
    }
    let list = run(src.git(&["cat-file", "blob", oid]), None, QUICK)?.good()?;
    let list = paths(&String::from_utf8_lossy(&list));
    if list.len() > MAX_FILES {
        skip(
            FILE,
            &format!(
                "it lists {} files; only the first {MAX_FILES} are looked at",
                list.len()
            ),
        );
    }
    let mut total = 0;
    let mut copied = vec![];
    for p in list.iter().take(MAX_FILES) {
        if let Err(why) = plain(p) {
            skip(p, why);
            continue;
        }
        let (bytes, mode) = match read(&src.top, p, MAX_TOTAL - total) {
            Ok(x) => x,
            Err(why) => {
                skip(p, &why);
                continue;
            }
        };
        // Exit code 0: ignored, and not in Git's index.
        let ignored =
            run(src.git(&["check-ignore", "--quiet", "--", p]), None, QUICK).is_ok_and(|o| o.ok);
        if !ignored {
            skip(p, "Git doesn't ignore it");
            continue;
        }
        match write(to, p, &bytes, mode) {
            Ok(()) => {
                total += bytes.len() as u64;
                copied.push(p.clone());
            }
            Err(why) => skip(p, &why),
        }
    }
    out.copied = copied;
    Ok(out)
}
