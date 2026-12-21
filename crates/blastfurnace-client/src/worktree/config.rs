// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What the node's owner says about runs' working copies, in
//! `worktrees.json` in the node's Blastfurnace folder. Nothing in it can
//! come from a repository, a space or the server.

use crate::Client;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A command run in a new copy before the agent starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    /// For `/bin/sh -c`, in the run's folder, inside the run's isolation.
    pub command: String,
    #[serde(default = "ten_minutes")]
    pub timeout_secs: u64,
}

fn ten_minutes() -> u64 {
    600
}

/// `worktrees.json`:
///
/// ```json
/// {
///   "repos": {"Osaka app": "/Users/aiko/src/osaka"},
///   "base": "HEAD",
///   "include": false,
///   "tidy_after_days": 14,
///   "by_repo": {
///     "/Users/aiko/src/osaka": {
///       "base": "main", "include": true,
///       "setup": {"command": "npm ci", "timeout_secs": 600}
///     }
///   }
/// }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The checkout runs in a space work from, by space id or name, for a
    /// worker with `command=` (an ACP agent's is in `acp.json`, and wins).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repos: BTreeMap<String, PathBuf>,
    /// What copies are made from: `HEAD` (when left out: the commit the
    /// checkout is at), `default` (the repository's default branch) or a
    /// branch or tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Copy what `.worktreeinclude` lists. Off unless it says so here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    /// Remove copies with nothing to lose this long after their run.
    /// Never, when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tidy_after_days: Option<u32>,
    /// The same for one checkout, by its path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_repo: BTreeMap<PathBuf, ForRepo>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForRepo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
}

impl Config {
    pub fn path(c: &Client) -> PathBuf {
        c.dir().join("worktrees.json")
    }

    /// The node's, or the defaults when it has none. One that can't be read
    /// is an error, never taken for the defaults.
    pub fn load(c: &Client) -> Result<Config> {
        let path = Self::path(c);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("couldn't read {}", path.display())),
        };
        let cfg: Config = serde_json::from_str(&text)
            .with_context(|| format!("{} isn't right", path.display()))?;
        for p in cfg.repos.values().chain(cfg.by_repo.keys()) {
            ensure!(
                p.is_absolute(),
                "worktrees.json: {} isn't absolute",
                p.display()
            );
        }
        for s in cfg
            .setup
            .iter()
            .chain(cfg.by_repo.values().filter_map(|r| r.setup.as_ref()))
        {
            ensure!(
                !s.command.trim().is_empty() && (1..=86_400).contains(&s.timeout_secs),
                "worktrees.json: setup needs a command, and a time limit of 1 second to a day"
            );
        }
        Ok(cfg)
    }

    /// The checkout for a run in a space (by id or name).
    pub fn repo_for(&self, space: &str, space_name: &str) -> Option<PathBuf> {
        self.repos
            .get(space)
            .or_else(|| self.repos.get(space_name))
            .cloned()
    }

    /// What holds for the checkout at `top`.
    pub(super) fn of(&self, top: &Path) -> ForRepo {
        let one = self
            .by_repo
            .iter()
            .find(|(p, _)| p.canonicalize().is_ok_and(|p| p == top) || p.as_path() == top)
            .map(|(_, r)| r.clone())
            .unwrap_or_default();
        ForRepo {
            base: one.base.or_else(|| self.base.clone()),
            include: one.include.or(self.include),
            setup: one.setup.or_else(|| self.setup.clone()),
        }
    }
}
