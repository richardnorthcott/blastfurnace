// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Tools from "Make me a tool", on this device.

use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The files in a working folder, as text (skipping hidden and binary files).
pub fn read_dir(dir: &Path) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    let mut total = 0usize;
    fn walk(root: &Path, d: &Path, out: &mut Map<String, Value>, total: &mut usize) -> Result<()> {
        for e in std::fs::read_dir(d)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let p = e.path();
            if e.file_type()?.is_dir() {
                walk(root, &p, out, total)?;
            } else if let Ok(t) = std::fs::read_to_string(&p) {
                *total += t.len();
                ensure!(
                    *total <= 512 * 1024 && out.len() < 40,
                    "invalid: the folder has more than 40 files or 512 KB of text"
                );
                out.insert(
                    p.strip_prefix(root)?.to_string_lossy().replace('\\', "/"),
                    json!(t),
                );
            }
        }
        Ok(())
    }
    walk(dir, dir, &mut out, &mut total)?;
    ensure!(
        !out.is_empty(),
        "invalid: no text files in {}",
        dir.display()
    );
    Ok(out)
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("no home folder")
}

pub fn install_local(c: &Client, t: &Value, dest: Option<String>) -> Result<Value> {
    let status = t["status"].as_str().unwrap_or("");
    ensure!(
        matches!(status, "approved" | "installed"),
        "forbidden: only tools an Artisan approved can be installed ({status})"
    );
    let name = t["name"].as_str().context("no name")?;
    ensure!(
        !name.is_empty() && !name.contains('/') && !name.contains(".."),
        "bad tool name"
    );
    let kind = t["kind"].as_str().unwrap_or("cli");
    let files = t["files"].as_object().context("no files")?;
    if kind == "memory" && dest.is_none() {
        let mut written = vec![];
        for (p, body) in files {
            let path = format!("Tools/{name}/{p}");
            crate::actions::dispatch(
                c,
                &json!({"action": "memory_write", "path": path, "body": body, "scope": "mine"}),
            )?;
            written.push(path);
        }
        return Ok(json!({ "installed": name, "into": "your memory", "notes": written }));
    }
    let dir = match dest {
        Some(d) => PathBuf::from(d),
        None if kind == "skill" => home()?.join(".claude/skills").join(name),
        None => home()?.join(".blastfurnace/tools").join(name),
    };
    if dir.exists() && dir.read_dir()?.next().is_some() && !dir.join(".blastfurnace-tool").exists()
    {
        bail!(
            "invalid: {} already has files that Blastfurnace didn't put there",
            dir.display()
        );
    }
    std::fs::create_dir_all(&dir)?;
    for (p, body) in files {
        ensure!(
            !p.starts_with('/') && !p.split('/').any(|x| x == ".."),
            "bad file path {p}"
        );
        let f = dir.join(p);
        if let Some(parent) = f.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&f, body.as_str().unwrap_or(""))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let b = body.as_str().unwrap_or("");
            let exec = b.starts_with("#!") || p.starts_with("bin/");
            std::fs::set_permissions(
                &f,
                std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
            )?;
        }
    }
    std::fs::write(
        dir.join(".blastfurnace-tool"),
        json!({ "id": t["id"], "name": name, "kind": kind }).to_string(),
    )?;
    Ok(
        json!({ "installed": name, "kind": kind, "into": dir.display().to_string(), "files": files.keys().collect::<Vec<_>>() }),
    )
}
