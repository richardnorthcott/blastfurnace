// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Memory: Markdown notes that people and agents keep and read back.
//!
//! A notebook lives either inside the encrypted database (the default, so
//! memory is encrypted at rest like everything else) or in a plain folder,
//! such as an Obsidian vault, when the person or server admin chooses one.

use crate::Store;
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::{check_memory_path, now_ms};
use rusqlite::params;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// The most notes a notebook lists, and the biggest note.
const MAX_NOTES: usize = 5000;
pub const MAX_NOTE: usize = 512 * 1024;
/// All notes together: search reads every one.
const MAX_ALL: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub size: usize,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

pub enum Notebook<'a> {
    /// Kept in the encrypted database under a key prefix (MEMORY or LIBRARY).
    Encrypted(&'a Store, &'static str),
    Folder(PathBuf),
}

pub const MEMORY: &str = "memory:";
pub const LIBRARY: &str = "library:";

/// The keys under a prefix: [prefix, upper).
fn upper(pre: &str) -> String {
    format!("{};", &pre[..pre.len() - 1])
}

impl Notebook<'_> {
    pub fn list(&self) -> Result<Vec<Note>> {
        let mut out = match self {
            Notebook::Encrypted(s, pre) => {
                let mut q = s
                    .conn()
                    .prepare("SELECT k, v FROM meta WHERE k >= ?1 AND k < ?2 ORDER BY k")?;
                let rows: Vec<(String, String)> = q
                    .query_map(params![pre, upper(pre)], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                rows.into_iter()
                    .filter_map(|(k, v)| {
                        let j: serde_json::Value = serde_json::from_str(&v).ok()?;
                        Some(Note {
                            path: k[pre.len()..].to_string(),
                            body: None,
                            size: j["body"].as_str().map_or(0, str::len),
                            updated_at: j["at"].as_i64().unwrap_or(0),
                            updated_by: j["by"].as_str().map(str::to_string),
                        })
                    })
                    .collect()
            }
            Notebook::Folder(root) => {
                let mut v = Vec::new();
                walk(root, root, 0, &mut v)?;
                v
            }
        };
        out.sort_by_key(|n| n.path.to_lowercase());
        Ok(out)
    }

    pub fn read(&self, path: &str) -> Result<Note> {
        check_memory_path(path)?;
        match self {
            Notebook::Encrypted(s, pre) => {
                let v = s
                    .meta_get(&format!("{pre}{path}"))?
                    .ok_or_else(|| anyhow!("not found: no note {path}"))?;
                let j: serde_json::Value = serde_json::from_str(&v)?;
                let body = j["body"].as_str().unwrap_or("").to_string();
                Ok(Note {
                    path: path.into(),
                    size: body.len(),
                    body: Some(body),
                    updated_at: j["at"].as_i64().unwrap_or(0),
                    updated_by: j["by"].as_str().map(str::to_string),
                })
            }
            Notebook::Folder(root) => {
                let p = inside(root, path)?;
                let body = std::fs::read_to_string(&p)
                    .map_err(|_| anyhow!("not found: no note {path}"))?;
                Ok(Note {
                    path: path.into(),
                    size: body.len(),
                    body: Some(body),
                    updated_at: modified(&p),
                    updated_by: None,
                })
            }
        }
    }

    pub fn write(&self, path: &str, body: &str, by: &str) -> Result<()> {
        check_memory_path(path)?;
        ensure!(
            body.len() <= MAX_NOTE,
            "invalid: a note can be up to 512 KB"
        );
        match self {
            Notebook::Encrypted(s, pre) => {
                let n: i64 = s.conn().query_row(
                    "SELECT count(*) FROM meta WHERE k >= ?1 AND k < ?2",
                    params![pre, upper(pre)],
                    |r| r.get(0),
                )?;
                let exists = s.meta_get(&format!("{pre}{path}"))?.is_some();
                ensure!(
                    exists || (n as usize) < MAX_NOTES,
                    "invalid: the notebook is full"
                );
                let others: i64 = s.conn().query_row(
                    "SELECT coalesce(sum(length(v)), 0) FROM meta WHERE k >= ?1 AND k < ?2 AND k != ?3",
                    params![pre, upper(pre), format!("{pre}{path}")],
                    |r| r.get(0),
                )?;
                ensure!(
                    *pre != MEMORY || others as usize + body.len() <= MAX_ALL,
                    "invalid: the team's memory is full (64 MB); forget notes no one needs"
                );
                let v = serde_json::json!({ "body": body, "by": by, "at": now_ms() });
                s.meta_set(&format!("{pre}{path}"), &v.to_string())
            }
            Notebook::Folder(root) => {
                let p = inside(root, path)?;
                if let Some(dir) = p.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                // Write then rename, so Obsidian never sees half a note.
                let tmp = p.with_extension("md.blastfurnace-tmp");
                std::fs::write(&tmp, body)?;
                std::fs::rename(&tmp, &p)?;
                Ok(())
            }
        }
    }

    pub fn delete(&self, path: &str) -> Result<()> {
        check_memory_path(path)?;
        match self {
            Notebook::Encrypted(s, pre) => {
                s.conn().execute(
                    "DELETE FROM meta WHERE k = ?1",
                    params![format!("{pre}{path}")],
                )?;
                Ok(())
            }
            Notebook::Folder(root) => {
                let p = inside(root, path)?;
                std::fs::remove_file(p).map_err(|_| anyhow!("not found: no note {path}"))
            }
        }
    }

    /// The notebook's index (MEMORY.md, or the first few notes' names) for an
    /// agent's prompt.
    pub fn digest(&self, max: usize) -> String {
        if let Ok(n) = self.read("MEMORY.md") {
            let mut b = n.body.unwrap_or_default();
            if b.len() > max {
                let mut cut = max;
                while !b.is_char_boundary(cut) {
                    cut -= 1;
                }
                b.truncate(cut);
            }
            return b;
        }
        let names: Vec<String> = self
            .list()
            .unwrap_or_default()
            .into_iter()
            .take(50)
            .map(|n| format!("- {}", n.path))
            .collect();
        if names.is_empty() {
            String::new()
        } else {
            format!("Notes kept:\n{}", names.join("\n"))
        }
    }
}

/// The note's file, refusing anything that would land outside the folder
/// (including through a symlink).
fn inside(root: &Path, path: &str) -> Result<PathBuf> {
    let p = root.join(path);
    let root_c = root
        .canonicalize()
        .map_err(|_| anyhow!("the memory folder isn't there"))?;
    let mut probe = p.clone();
    while !probe.exists() {
        match probe.parent() {
            Some(parent) => probe = parent.to_path_buf(),
            None => break,
        }
    }
    ensure!(
        probe.canonicalize()?.starts_with(&root_c),
        "invalid: that note is outside the notebook"
    );
    if p.exists() {
        ensure!(
            p.canonicalize()?.starts_with(&root_c),
            "invalid: that note is outside the notebook"
        );
    }
    Ok(p)
}

fn modified(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Note>) -> Result<()> {
    if depth > 8 || out.len() >= MAX_NOTES {
        return Ok(());
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue; // .obsidian, .git, .trash
        }
        let ft = e.file_type()?;
        let p = e.path();
        if ft.is_dir() {
            walk(root, &p, depth + 1, out)?;
        } else if ft.is_file() && name.ends_with(".md") {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let size = e.metadata().map(|m| m.len() as usize).unwrap_or(0);
            out.push(Note {
                path: rel,
                body: None,
                size,
                updated_at: modified(&p),
                updated_by: None,
            });
        }
    }
    Ok(())
}
