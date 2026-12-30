// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! How a project is going, in people's own judgement: the hill chart
//! (feature `hills`), the gauge (`gauges`), and boosts, which are
//! reactions in words (`boosts`).

use crate::check_id;
use crate::origin::Origin;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Most pieces one hill chart follows.
pub const MAX_ITEMS: usize = 100;
/// Longest note on an update, in bytes.
pub const MAX_NOTE: usize = 10_000;
/// Longest boost, in characters.
pub const MAX_BOOST: usize = 16;
/// Most minutes an entry brought from another tool can say (1,000 hours).
pub const MAX_IMPORTED_MINUTES: u32 = 60_000;

/// How a project is going.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    #[default]
    OnTrack,
    AtRisk,
    OffTrack,
}

impl Health {
    pub fn name(self) -> &'static str {
        match self {
            Health::OnTrack => "on_track",
            Health::AtRisk => "at_risk",
            Health::OffTrack => "off_track",
        }
    }
}

/// `kinds`: a task, a task list and a version, one of them given.
pub(crate) fn check_item(item: &str, kinds: [&Option<String>; 3]) -> Result<()> {
    check_id(item)?;
    let given: Vec<&String> = kinds.into_iter().flatten().collect();
    ensure!(
        given.len() == 1,
        "a piece of a hill is a task, a task list or a version"
    );
    check_id(given[0])
}

pub(crate) fn check_update(
    update: &str,
    note: &str,
    post: Option<&str>,
    from: Option<&Origin>,
) -> Result<()> {
    check_id(update)?;
    post.map(check_id).transpose()?;
    ensure!(note.len() <= MAX_NOTE, "the note is too long");
    from.map(Origin::validate).transpose()?;
    Ok(())
}

/// Whether `day` is a date, `YYYY-MM-DD`.
pub fn is_day(day: &str) -> bool {
    day_ms(day).is_some()
}

/// When a day (`YYYY-MM-DD`) begins in UTC, in ms.
pub fn day_ms(day: &str) -> Option<i64> {
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| -> u32 {
        b[r].iter()
            .try_fold(0, |n, d| {
                d.is_ascii_digit().then(|| n * 10 + u32::from(d - b'0'))
            })
            .unwrap_or(0)
    };
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let last = match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    if y < 1970 || !(1..=last).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let (y, m, d) = (i64::from(y) - i64::from(m <= 2), i64::from(m), i64::from(d));
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

/// Characters about as people see them: what only joins or colours the one
/// before it, as in a family or a skin tone, isn't counted.
fn characters(t: &str) -> usize {
    let mut joined = false;
    t.chars()
        .filter(|c| {
            let part = joined
                || matches!(*c, '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{300}'..='\u{36f}' | '\u{3099}' | '\u{309a}');
            joined = *c == '\u{200d}';
            !part
        })
        .count()
}

/// A boost as it is sent: one line, no control characters, at most
/// [`MAX_BOOST`] characters.
pub fn clean_boost(text: &str) -> Result<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(!t.is_empty(), "invalid: write a few words");
    ensure!(
        characters(&t) <= MAX_BOOST && t.len() <= 400,
        "invalid: a boost is at most {MAX_BOOST} characters"
    );
    ensure!(
        !t.chars().any(char::is_control),
        "invalid: a boost is plain text"
    );
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_real_ones() {
        for d in ["2026-12-29", "2024-02-29", "2000-02-29"] {
            assert!(is_day(d), "{d}");
        }
        assert_eq!(day_ms("1970-01-01"), Some(0));
        assert_eq!(day_ms("2000-02-29"), Some(951_782_400_000));
        for d in [
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-1-01",
            "2026-04-31",
            "20é6-1-1",
            "+026-01-01",
        ] {
            assert!(!is_day(d), "{d}");
        }
    }

    #[test]
    fn boosts_are_short_and_plain() {
        assert_eq!(clean_boost("  Way \n to go ").unwrap(), "Way to go");
        assert!(clean_boost(" ").is_err());
        assert!(clean_boost("seventeen letters").is_err());
        // Four families and a thumb with a skin tone are five characters.
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        assert!(clean_boost(&format!("{}\u{1f44d}\u{1f3fd}", family.repeat(4))).is_ok());
        assert!(clean_boost(&family.repeat(17)).is_err());
        assert!(clean_boost("a\u{7}b").is_err());
    }

    #[test]
    fn a_piece_is_one_thing() {
        let (x, no) = (Some("t_1".to_string()), None);
        assert!(check_item("hi_1", [&x, &no, &no]).is_ok());
        assert!(check_item("hi_1", [&no, &no, &no]).is_err());
        assert!(check_item("hi_1", [&x, &x, &no]).is_err());
    }
}
