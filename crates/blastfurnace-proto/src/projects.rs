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

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// What a `task_set` says about a task's place in the project. Flattened
/// into the op: on the wire these are members of the `task_set` itself.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TaskWork {
    /// The sprint (cycle) the task is planned in (feature `sprints`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprint: Option<String>,
    /// A custom status of the space (feature `fields`). The task's
    /// `status` then follows the status's category on every replica.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_id: Option<String>,
    /// Custom field values, all of them, by field id (feature `fields`).
    /// `{}` clears them; absent keeps them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, Value>>,
    /// `epic` for a task that gathers others (feature `epics`). Absent
    /// keeps it; a task is a plain `task` until one says otherwise. On the
    /// wire `task_kind`: the op's own `kind` is `task_set`.
    #[serde(default, rename = "task_kind", skip_serializing_if = "Option::is_none")]
    pub kind: Option<TaskKind>,
    /// The task (usually an epic) this one belongs to, in the same space
    /// (feature `epics`). No loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Task,
    Epic,
}

impl TaskKind {
    pub fn name(self) -> &'static str {
        match self {
            TaskKind::Task => "task",
            TaskKind::Epic => "epic",
        }
    }
}

/// Most custom field values on one task.
pub const MAX_TASK_FIELDS: usize = 50;

impl TaskWork {
    pub fn validate(&self) -> Result<()> {
        if let Some(s) = &self.sprint {
            crate::check_id(s)?;
        }
        if let Some(s) = &self.status_id {
            crate::check_id(s)?;
        }
        if let Some(p) = &self.parent {
            crate::check_id(p)?;
        }
        if let Some(f) = &self.fields {
            ensure!(
                f.len() <= MAX_TASK_FIELDS,
                "a task has at most {MAX_TASK_FIELDS} field values"
            );
            for (k, v) in f {
                crate::check_id(k)?;
                check_value_shape(v)?;
            }
        }
        Ok(())
    }

    /// The members of `clear` these features add.
    pub const CLEARABLE: &'static [&'static str] = &["parent", "sprint", "status_id"];

    /// Every piece of free text, for the firewall.
    pub fn texts_mut(&mut self) -> Vec<&mut String> {
        let mut out = vec![];
        for v in self.fields.iter_mut().flat_map(|f| f.values_mut()) {
            match v {
                Value::String(s) => out.push(s),
                Value::Array(a) => out.extend(a.iter_mut().filter_map(|x| match x {
                    Value::String(s) => Some(s),
                    _ => None,
                })),
                _ => {}
            }
        }
        out
    }
}

/// A field value's shape, before its field's type is known: a string, a
/// finite number or a list of strings.
fn check_value_shape(v: &Value) -> Result<()> {
    match v {
        Value::String(s) => ensure!(s.len() <= 2000, "a field value is at most 2000 bytes"),
        Value::Number(n) => ensure!(
            n.as_f64().is_some_and(f64::is_finite),
            "a field value must be a finite number"
        ),
        Value::Array(a) => {
            ensure!(a.len() <= 50, "a field holds at most 50 choices");
            for x in a {
                ensure!(
                    x.as_str().is_some_and(|s| s.len() <= 120),
                    "a list field holds choices (strings of at most 120 bytes)"
                );
            }
        }
        _ => bail!("a field value is a string, a number or a list of choices"),
    }
    Ok(())
}

/// A custom field's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Text,
    Number,
    /// `YYYY-MM-DD`.
    Date,
    /// One of `options`.
    Select,
    /// Any of `options`.
    Multi,
    /// An account id of a member of the space.
    Person,
    /// A link (any scheme but the refused ones, as in cards).
    Url,
}

impl FieldType {
    pub fn name(self) -> &'static str {
        match self {
            FieldType::Text => "text",
            FieldType::Number => "number",
            FieldType::Date => "date",
            FieldType::Select => "select",
            FieldType::Multi => "multi",
            FieldType::Person => "person",
            FieldType::Url => "url",
        }
    }

    /// Checks a value against this type and the field's options. A person
    /// value's membership is the engine's to check.
    pub fn check(self, v: &Value, options: &[String]) -> Result<()> {
        let fits = match self {
            FieldType::Text | FieldType::Person => v.as_str().is_some(),
            FieldType::Number => v.is_number(),
            FieldType::Date => v.as_str().is_some_and(is_day),
            FieldType::Select => v.as_str().is_some_and(|x| options.iter().any(|o| o == x)),
            FieldType::Multi => v.as_array().is_some_and(|a| {
                let mut seen = std::collections::HashSet::new();
                a.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|x| seen.insert(x) && options.iter().any(|o| o == x))
                })
            }),
            FieldType::Url => v.as_str().is_some_and(|x| {
                crate::links::link_scheme(x).is_some() && crate::links::check_value(x).is_ok()
            }),
        };
        ensure!(fits, "invalid: {v} doesn't fit a {} field", self.name());
        Ok(())
    }
}

/// `YYYY-MM-DD`, a real day.
pub fn is_day(d: &str) -> bool {
    let b = d.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| d.get(r).and_then(|x| x.parse::<i64>().ok());
    match (num(0..4), num(5..7), num(8..10)) {
        (Some(y), Some(m), Some(dd)) => {
            (1..=12).contains(&m) && dd >= 1 && dd <= days_in_month(y, m)
        }
        _ => false,
    }
}

pub fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Checks a `field_def_set`.
pub fn check_field_def(field: &str, name: &str, ty: FieldType, options: &[String]) -> Result<()> {
    crate::check_id(field)?;
    ensure!(
        !name.trim().is_empty() && name.len() <= 60,
        "a field's name is 1 to 60 bytes"
    );
    ensure!(options.len() <= 100, "a field has at most 100 options");
    let mut seen = std::collections::HashSet::new();
    for o in options {
        ensure!(
            !o.trim().is_empty() && o.len() <= 120,
            "an option is 1 to 120 bytes"
        );
        ensure!(seen.insert(o.as_str()), "the option {o:?} is listed twice");
    }
    ensure!(
        options.is_empty() || matches!(ty, FieldType::Select | FieldType::Multi),
        "only select and multi fields have options"
    );
    Ok(())
}

/// The built-in statuses, which are also the categories custom ones go in.
pub const BUILTIN_STATUSES: [&str; 4] = ["todo", "doing", "done", "cancelled"];

/// Checks a `status_def_set`.
pub fn check_status_def(status: &str, name: &str, color: &str) -> Result<()> {
    crate::check_id(status)?;
    ensure!(
        !BUILTIN_STATUSES.contains(&status),
        "a custom status can't use a built-in status's id"
    );
    ensure!(
        !name.trim().is_empty() && name.len() <= 40,
        "a status's name is 1 to 40 bytes"
    );
    ensure!(
        color.is_empty()
            || (color.len() == 7
                && color.starts_with('#')
                && color[1..].bytes().all(|b| b.is_ascii_hexdigit())),
        "a color is #rrggbb"
    );
    Ok(())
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
