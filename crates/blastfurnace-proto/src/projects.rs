// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Project management on tasks (features `sprints`, `fields`, `epics`,
//! `recurring`, `tasks.versions`): the shapes a `task_set` carries beside its older fields,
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
    /// How the task comes back once it's done (feature `recurring`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
    /// On an occurrence of a repeating task: the series' first task, and
    /// which occurrence this is (1 for the first one after it). Such a
    /// `task_set` only ever makes the task: if it exists, the op changes
    /// nothing, so devices that both made it collapse into one. Its id is
    /// [`occurrence_id`] of the two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<u32>,
    /// The version (milestone) of the project the task is meant for
    /// (feature `tasks.versions`). One that isn't being worked on yet puts
    /// the task off until it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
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
        if let Some(v) = &self.version {
            crate::check_id(v)?;
        }
        if let Some(p) = &self.parent {
            crate::check_id(p)?;
        }
        if let Some(r) = &self.repeat {
            r.validate()?;
        }
        match (&self.repeat_of, self.occurrence) {
            (None, None) => {}
            (Some(of), Some(n)) => {
                crate::check_id(of)?;
                ensure!(n >= 1, "occurrences count from 1");
            }
            _ => bail!("repeat_of and occurrence go together"),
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
    pub const CLEARABLE: &'static [&'static str] =
        &["parent", "repeat", "sprint", "status_id", "version"];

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

/// How often a task comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Every {
    Day,
    Week,
    Month,
    /// Monday to Friday: `interval` working days on.
    Weekday,
}

/// A repeating task's rule: once it's done, the next one is due
/// `interval` days, weeks, months or weekdays after this one's due date
/// (or after when it was done, if it had none), and none after `until`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repeat {
    pub every: Every,
    #[serde(default = "one")]
    pub interval: u32,
    /// The last moment an occurrence may be due (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

fn one() -> u32 {
    1
}

const DAY_MS: i64 = 86_400_000;

impl Repeat {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=365).contains(&self.interval),
            "a repeat's interval is 1 to 365"
        );
        Ok(())
    }

    /// When the occurrence after one due at `due` is due (UTC; the time of
    /// day stays). A month on from the 31st lands on the month's last day.
    pub fn next(&self, due: i64) -> i64 {
        let days = due.div_euclid(DAY_MS);
        let time = due.rem_euclid(DAY_MS);
        let n = self.interval as i64;
        let next_days = match self.every {
            Every::Day => days + n,
            Every::Week => days + 7 * n,
            Every::Month => {
                let (y, m, d) = civil_from_days(days);
                let months = y * 12 + (m - 1) + n;
                let (ny, nm) = (months.div_euclid(12), months.rem_euclid(12) + 1);
                days_from_civil(ny, nm, d.min(days_in_month(ny, nm)))
            }
            Every::Weekday => {
                let mut x = days;
                let mut left = n;
                while left > 0 {
                    x += 1;
                    // 1970-01-01 was a Thursday; 0 is Sunday here.
                    let dow = (x + 4).rem_euclid(7);
                    if dow != 0 && dow != 6 {
                        left -= 1;
                    }
                }
                x
            }
        };
        next_days * DAY_MS + time
    }
}

/// The id of a repeating task's `n`th occurrence after `first`, so every
/// device that makes it makes the same task.
pub fn occurrence_id(first: &str, n: u32) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("blastfurnace-occurrence:{first}:{n}").as_bytes());
    format!("t_{}", hex::encode(&h[..12]))
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day) to days since 1970-01-01.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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

/// Checks a `version_set`'s words and what goes together.
#[allow(clippy::too_many_arguments)]
pub fn check_version(
    version: &str,
    name: &str,
    note: &str,
    epic: Option<&str>,
    target: Option<i64>,
    released: bool,
    move_open_to: Option<&str>,
    unset_open: bool,
) -> Result<()> {
    crate::check_id(version)?;
    ensure!(
        !name.trim().is_empty() && name.len() <= 120,
        "a version's name is 1 to 120 bytes"
    );
    ensure!(note.len() <= 2000, "a version's note is at most 2000 bytes");
    ensure!(
        target.is_none_or(|t| t > 0),
        "a version's target is a time in ms"
    );
    if let Some(e) = epic {
        crate::check_id(e)?;
    }
    if let Some(m) = move_open_to {
        crate::check_id(m)?;
        ensure!(m != version, "a version can't hand its tasks to itself");
        ensure!(!unset_open, "move_open_to and unset_open don't go together");
    }
    ensure!(
        released || (move_open_to.is_none() && !unset_open),
        "move_open_to and unset_open go with releasing the version"
    );
    Ok(())
}

/// A piece of a name for sorting: digits by their number, before words.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NamePart {
    Number(u64),
    Word(String),
}

/// Where a version comes among its project's: versions named by number
/// first, in the numbers' order (`1.0`, `1.0.1`, `1.1`, `1.10`, `2.0`; a
/// leading `v` or `version` doesn't matter, and `1.0 beta 2` comes before
/// `1.0`), then the others by target date, those without one last.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct VersionOrder {
    unnumbered: bool,
    numbers: Vec<u64>,
    /// 0 for a prerelease, 1 for the version itself.
    stage: u8,
    undated: bool,
    target: i64,
    rest: Vec<NamePart>,
    id: String,
}

/// Words that make `1.0 beta` come before `1.0`.
const PRERELEASE: [&str; 9] = [
    "a", "alpha", "b", "beta", "dev", "pre", "preview", "rc", "tp",
];

fn name_parts(s: &str) -> Vec<NamePart> {
    let mut out = vec![];
    let mut word = String::new();
    let mut digits = String::new();
    let end_digits = |d: &mut String, out: &mut Vec<NamePart>| {
        if !d.is_empty() {
            out.push(NamePart::Number(d.parse().unwrap_or(u64::MAX)));
            d.clear();
        }
    };
    let end_word = |w: &mut String, out: &mut Vec<NamePart>| {
        if !w.is_empty() {
            out.push(NamePart::Word(std::mem::take(w)));
        }
    };
    for c in s.to_lowercase().chars() {
        if c.is_ascii_digit() {
            end_word(&mut word, &mut out);
            digits.push(c);
        } else {
            end_digits(&mut digits, &mut out);
            if c.is_alphanumeric() {
                word.push(c);
            } else {
                end_word(&mut word, &mut out);
            }
        }
    }
    end_digits(&mut digits, &mut out);
    end_word(&mut word, &mut out);
    out
}

/// The sort key of a version (see [`VersionOrder`]).
pub fn version_order(name: &str, target: Option<i64>, id: &str) -> VersionOrder {
    let low = name.trim().to_lowercase();
    let bare = low
        .strip_prefix("version")
        .or_else(|| low.strip_prefix('v'))
        .map(|r| r.trim_start_matches(['.', ' ']))
        .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(&low);
    let mut numbers = vec![];
    let mut rest = bare;
    while rest.starts_with(|c: char| c.is_ascii_digit()) {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        numbers.push(rest[..end].parse().unwrap_or(u64::MAX));
        rest = &rest[end..];
        match rest.strip_prefix('.') {
            Some(r) if r.starts_with(|c: char| c.is_ascii_digit()) => rest = r,
            _ => break,
        }
    }
    let unnumbered = numbers.is_empty();
    // 1, 1.0 and 1.0.0 are the same version.
    while numbers.len() > 1 && numbers.last() == Some(&0) {
        numbers.pop();
    }
    let rest = name_parts(rest);
    let pre = !unnumbered
        && matches!(rest.first(), Some(NamePart::Word(w)) if PRERELEASE.contains(&w.as_str()));
    VersionOrder {
        unnumbered,
        numbers,
        stage: u8::from(!pre),
        // Dates order only versions without a number.
        undated: unnumbered && target.is_none(),
        target: if unnumbered { target.unwrap_or(0) } else { 0 },
        rest,
        id: id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_sort_by_their_numbers_then_their_dates() {
        let want = [
            ("0.9", None),
            ("1.0 alpha", None),
            ("v1.0-beta2", None),
            ("1.0b10", None),
            ("1.0 RC 1", None),
            ("1.0", Some(5)),
            ("1.0.1", Some(1)),
            ("Version 1.1", None),
            ("1.9", None),
            ("1.10", None),
            ("2", None),
            ("2.0.1", None),
            ("Trade show", Some(10)),
            ("Autumn", Some(20)),
            ("Someday", None),
            ("Vision", None),
        ];
        let mut got = want;
        got.reverse();
        got.sort_by_key(|(n, t)| version_order(n, *t, n));
        // "b" and "beta" are different words: b10 comes before beta 2.
        let mut want = want;
        want.swap(2, 3);
        assert_eq!(got, want);
        let key = |n: &str| version_order(n, None, "x");
        assert_eq!(key("1"), key("v1.0.0"));
        assert!(check_version("v_1", "1.0", "", None, None, true, Some("v_2"), false).is_ok());
        for bad in [
            check_version("v_1", " ", "", None, None, false, None, false),
            check_version("v_1", "1.0", "", None, None, false, Some("v_2"), false),
            check_version("v_1", "1.0", "", None, None, false, None, true),
            check_version("v_1", "1.0", "", None, None, true, Some("v_1"), false),
            check_version("v_1", "1.0", "", None, None, true, Some("v_2"), true),
        ] {
            assert!(bad.is_err());
        }
    }

    fn at(y: i64, m: i64, d: i64) -> i64 {
        days_from_civil(y, m, d) * DAY_MS + 9 * 3_600_000
    }

    #[test]
    fn repeats_step_by_the_calendar() {
        let r = |every, interval| Repeat {
            every,
            interval,
            until: None,
        };
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(r(Every::Day, 2).next(at(2027, 2, 27)), at(2027, 3, 1));
        assert_eq!(r(Every::Week, 1).next(at(2026, 12, 28)), at(2027, 1, 4));
        assert_eq!(r(Every::Month, 1).next(at(2027, 1, 31)), at(2027, 2, 28));
        assert_eq!(r(Every::Month, 1).next(at(2028, 1, 31)), at(2028, 2, 29));
        assert_eq!(r(Every::Month, 12).next(at(2026, 12, 19)), at(2027, 12, 19));
        // Friday 2026-12-18 + 1 weekday: Monday; + 5: the next Friday.
        assert_eq!(
            r(Every::Weekday, 1).next(at(2026, 12, 18)),
            at(2026, 12, 21)
        );
        assert_eq!(
            r(Every::Weekday, 5).next(at(2026, 12, 18)),
            at(2026, 12, 25)
        );
        assert!(r(Every::Day, 0).validate().is_err());
        assert_eq!(occurrence_id("t_a", 1), occurrence_id("t_a", 1));
        assert_ne!(occurrence_id("t_a", 1), occurrence_id("t_a", 2));
        assert_eq!(occurrence_id("t_a", 1).len(), 26);
        assert!(is_day("2028-02-29") && !is_day("2027-02-29"));
    }
}
