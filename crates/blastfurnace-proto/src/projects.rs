// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management on tasks (features `sprints`, `fields`, `epics`,
//! `recurring`): the shapes a `task_set` carries beside its older fields,
//! and the rules that need no state. The rules that need a space's state
//! (the sprint is in the space, a value fits its field, a parent makes no
//! loop) are in the engine, which every replica runs.
//!
//! Every member of [`TaskWork`] is left out when absent, so events signed
//! before these features keep their bytes, and an app that doesn't know
//! them re-saves a task without wiping them: absent keeps the task's value,
//! and `clear` (on the `task_set`) empties one.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// What a `task_set` says about a task's place in the project. Flattened
/// into the op: on the wire these are members of the `task_set` itself.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TaskWork {
    /// The sprint (cycle) the task is planned in (feature `sprints`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprint: Option<String>,
}

impl TaskWork {
    pub fn validate(&self) -> Result<()> {
        if let Some(s) = &self.sprint {
            crate::check_id(s)?;
        }
        Ok(())
    }

    /// The members of `clear` these features add.
    pub const CLEARABLE: &'static [&'static str] = &["sprint"];
}

/// Longest sprint: a year and a day.
pub const MAX_SPRINT_MS: i64 = 367 * 86_400_000;

/// Checks a `sprint_set`'s words and dates.
pub fn check_sprint(
    sprint: &str,
    name: &str,
    start: i64,
    end: i64,
    goal: &str,
    move_open_to: Option<&str>,
    closed: bool,
) -> Result<()> {
    crate::check_id(sprint)?;
    ensure!(
        !name.trim().is_empty() && name.len() <= 120,
        "a sprint's name is 1 to 120 bytes"
    );
    ensure!(goal.len() <= 2000, "a sprint's goal is at most 2000 bytes");
    ensure!(start > 0 && end > start, "a sprint ends after it starts");
    ensure!(
        end - start <= MAX_SPRINT_MS,
        "a sprint is at most a year long"
    );
    if let Some(m) = move_open_to {
        crate::check_id(m)?;
        ensure!(closed, "move_open_to goes with closing the sprint");
        ensure!(m != sprint, "a sprint can't hand its tasks to itself");
    }
    Ok(())
}
