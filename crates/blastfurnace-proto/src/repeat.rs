// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! When things happen again and again: the [`Repeat`] rule of repeating
//! messages (`scheduled.repeat`) and reminders (`reminders` 2).
//!
//! A rule is kept in wall-clock time with an IANA time zone, so "every
//! weekday at 9:00 in Berlin" stays at 9:00 when the clocks change. A time
//! the clocks skip happens as much later as they skip (02:30 becomes
//! 03:30); a time that comes twice happens the first time.

use anyhow::{ensure, Context, Result};
use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};

/// The largest `count` of a rule.
pub const MAX_COUNT: u32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Every {
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Day {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Day {
    fn of(w: Weekday) -> Day {
        match w {
            Weekday::Monday => Day::Mon,
            Weekday::Tuesday => Day::Tue,
            Weekday::Wednesday => Day::Wed,
            Weekday::Thursday => Day::Thu,
            Weekday::Friday => Day::Fri,
            Weekday::Saturday => Day::Sat,
            Weekday::Sunday => Day::Sun,
        }
    }

    fn weekday(self) -> Weekday {
        match self {
            Day::Mon => Weekday::Monday,
            Day::Tue => Weekday::Tuesday,
            Day::Wed => Weekday::Wednesday,
            Day::Thu => Weekday::Thursday,
            Day::Fri => Weekday::Friday,
            Day::Sat => Weekday::Saturday,
            Day::Sun => Weekday::Sunday,
        }
    }
}

fn one() -> u32 {
    1
}

fn is_one(n: &u32) -> bool {
    *n == 1
}

/// When something repeats, in wall-clock time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    pub every: Every,
    /// Every second week, third month and so on.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub interval: u32,
    /// The days of a `week` rule; none means the weekday of `from`. With
    /// `week`, the one day of a `month` rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<Day>,
    /// The day of a `month` rule, 1 to 31; the day of `from` when left out.
    /// A shorter month has it on its last day, so 31 is always the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month_day: Option<i8>,
    /// With one of `days`, a `month` rule on a weekday: 1 to 4 for the first
    /// to fourth in the month, -1 for the last ("the first Monday").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week: Option<i8>,
    /// `HH:MM`, 24 hours.
    pub time: String,
    /// An IANA name such as Asia/Tokyo.
    pub time_zone: String,
    /// The first day it may happen, `YYYY-MM-DD`; weeks, months and
    /// intervals are counted from it.
    pub from: String,
    /// The last day it may happen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// How many times it happens, counted from `from`; not with `until`.
    /// With neither, it never ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

fn date(s: &str, what: &str) -> Result<Date> {
    let d = s.parse::<Date>().ok().filter(|_| s.len() == 10);
    let d = d.with_context(|| format!("invalid: {what} is a date like 2026-12-31"))?;
    ensure!(
        (1970..=9000).contains(&d.year()),
        "invalid: {what} is out of range"
    );
    Ok(d)
}

struct Parsed {
    time: Time,
    zone: TimeZone,
    from: Date,
    until: Option<Date>,
}

impl Repeat {
    fn parse(&self) -> Result<Parsed> {
        ensure!(
            (1..=99).contains(&self.interval),
            "invalid: interval is 1 to 99"
        );
        ensure!(
            self.days.is_empty() || self.every == Every::Week || self.week.is_some(),
            "invalid: days go with every: week, or with week"
        );
        ensure!(
            self.week.is_none_or(|w| {
                self.every == Every::Month
                    && self.days.len() == 1
                    && self.month_day.is_none()
                    && matches!(w, 1..=4 | -1)
            }),
            "invalid: week is 1 to 4, or -1 for the last, with every: month and one of days"
        );
        ensure!(
            self.count
                .is_none_or(|n| self.until.is_none() && (1..=MAX_COUNT).contains(&n)),
            "invalid: count is 1 to {MAX_COUNT}, and not with until"
        );
        ensure!(
            self.days.len() <= 7 && self.days.windows(2).all(|w| w[0] < w[1]),
            "invalid: name each day once, from mon to sun"
        );
        ensure!(
            self.month_day
                .is_none_or(|d| self.every == Every::Month && (1..=31).contains(&d)),
            "invalid: month_day is 1 to 31 and goes with every: month"
        );
        let b = self.time.as_bytes();
        let two = |i: usize| -> Option<i8> {
            (b[i].is_ascii_digit() && b[i + 1].is_ascii_digit())
                .then(|| ((b[i] - b'0') * 10 + b[i + 1] - b'0') as i8)
        };
        let time = (b.len() == 5 && b[2] == b':')
            .then(|| Time::new(two(0)?, two(3)?, 0, 0).ok())
            .flatten()
            .context("invalid: time is HH:MM, from 00:00 to 23:59")?;
        ensure!(
            !self.time_zone.is_empty() && self.time_zone.len() <= 64,
            "invalid: time_zone is an IANA name such as Asia/Tokyo"
        );
        let zone = TimeZone::get(&self.time_zone).map_err(|_| {
            anyhow::anyhow!("invalid: time_zone is an IANA name such as Asia/Tokyo")
        })?;
        let from = date(&self.from, "from")?;
        let until = self
            .until
            .as_deref()
            .map(|u| date(u, "until"))
            .transpose()?;
        ensure!(
            until.is_none_or(|u| u >= from),
            "invalid: until is before from"
        );
        Ok(Parsed {
            time,
            zone,
            from,
            until,
        })
    }

    pub fn check(&self) -> Result<()> {
        self.parse().map(|_| ())
    }

    /// The dates of period `k` (the kth day, week, month or year it
    /// happens in, from 0).
    fn dates(&self, p: &Parsed, k: i64) -> Option<Vec<Date>> {
        let n = k.checked_mul(i64::from(self.interval))?;
        let in_month = |first: Date, day: i8| {
            Date::new(first.year(), first.month(), day.min(first.days_in_month())).ok()
        };
        Some(match self.every {
            Every::Day => vec![p.from.checked_add(Span::new().try_days(n).ok()?).ok()?],
            Every::Week => {
                let monday = p
                    .from
                    .checked_sub(
                        Span::new().days(i64::from(p.from.weekday().to_monday_zero_offset())),
                    )
                    .ok()?
                    .checked_add(Span::new().try_weeks(n).ok()?)
                    .ok()?;
                let own = [Day::of(p.from.weekday())];
                let days = if self.days.is_empty() {
                    &own[..]
                } else {
                    &self.days[..]
                };
                days.iter()
                    .filter_map(|d| monday.checked_add(Span::new().days(*d as i64)).ok())
                    .collect()
            }
            Every::Month => {
                let first = p
                    .from
                    .first_of_month()
                    .checked_add(Span::new().try_months(n).ok()?)
                    .ok()?;
                match (self.week, self.days.first()) {
                    (Some(w), Some(d)) => {
                        vec![first.nth_weekday_of_month(w, d.weekday()).ok()?]
                    }
                    _ => vec![in_month(first, self.month_day.unwrap_or(p.from.day()))?],
                }
            }
            // 29 February is the 28th in other years.
            Every::Year => {
                let first = p
                    .from
                    .first_of_month()
                    .checked_add(Span::new().try_years(n).ok()?)
                    .ok()?;
                vec![in_month(first, p.from.day())?]
            }
        })
    }

    /// The times (ms) after `after` and up to `to`, in order, at most `max`.
    pub fn times(&self, after: i64, to: i64, max: usize) -> Result<Vec<i64>> {
        let p = self.parse()?;
        let mut out: Vec<i64> = vec![];
        let Ok(start) = Timestamp::from_millisecond(after) else {
            return Ok(out);
        };
        // The period just before the one `after` is in, or the first.
        let day = p.zone.to_datetime(start).date();
        let days = i64::from(p.from.until(day).map_or(0, |s| s.get_days()));
        let months = (i64::from(day.year()) - i64::from(p.from.year())) * 12
            + i64::from(day.month())
            - i64::from(p.from.month());
        let gone = match self.every {
            Every::Day => days,
            Every::Week => days / 7,
            Every::Month => months,
            Every::Year => months / 12,
        };
        // A count is counted from the first time.
        let mut k = match self.count {
            Some(_) => 0,
            None => (gone / i64::from(self.interval) - 2).max(0),
        };
        let mut nth = 0;
        while out.len() < max {
            let Some(dates) = self.dates(&p, k) else {
                break;
            };
            k += 1;
            for d in dates {
                if d < p.from {
                    continue;
                }
                if p.until.is_some_and(|u| d > u) {
                    return Ok(out);
                }
                nth += 1;
                if self.count.is_some_and(|n| nth > n) {
                    return Ok(out);
                }
                let Ok(t) = p
                    .zone
                    .to_ambiguous_timestamp(d.to_datetime(p.time))
                    .compatible()
                else {
                    return Ok(out);
                };
                let ms = t.as_millisecond();
                if ms > to || out.len() >= max {
                    return Ok(out);
                }
                if ms > after && out.last().is_none_or(|l| ms > *l) {
                    out.push(ms);
                }
            }
        }
        Ok(out)
    }

    /// The first time after `after` (ms), or `None` when it's over.
    pub fn next(&self, after: i64) -> Result<Option<i64>> {
        Ok(self.times(after, i64::MAX, 1)?.first().copied())
    }

    /// How many times it has happened by `ms`, that one included.
    pub fn count_to(&self, ms: i64) -> Result<usize> {
        Ok(self.times(i64::MIN / 2_000_000, ms, usize::MAX)?.len())
    }

    /// Whether it happens at exactly `ms`.
    pub fn happens_at(&self, ms: i64) -> Result<bool> {
        Ok(self.next(ms - 1)? == Some(ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{parse_rfc3339, rfc3339_secs};

    fn rule(every: Every, time: &str, zone: &str, from: &str) -> Repeat {
        Repeat {
            every,
            interval: 1,
            days: vec![],
            month_day: None,
            week: None,
            time: time.into(),
            time_zone: zone.into(),
            from: from.into(),
            until: None,
            count: None,
        }
    }

    fn after(r: &Repeat, t: &str, n: usize) -> Vec<String> {
        r.times(parse_rfc3339(t).unwrap(), i64::MAX, n)
            .unwrap()
            .into_iter()
            .map(|ms| rfc3339_secs(ms).unwrap()[..16].to_string())
            .collect()
    }

    #[test]
    fn keeps_local_time_when_the_clocks_change() {
        // Berlin leaves summer time on 2026-10-25.
        let r = rule(Every::Day, "09:00", "Europe/Berlin", "2026-10-24");
        assert_eq!(
            after(&r, "2026-10-01T00:00:00Z", 3),
            ["2026-10-24T07:00", "2026-10-25T08:00", "2026-10-26T08:00"]
        );
        // 02:30 doesn't exist on 2027-03-28; the day still has its message.
        let r = rule(Every::Day, "02:30", "Europe/Berlin", "2027-03-27");
        assert_eq!(
            after(&r, "2027-03-01T00:00:00Z", 3),
            ["2027-03-27T01:30", "2027-03-28T01:30", "2027-03-29T00:30"]
        );
        // 02:30 comes twice on 2026-10-25: once, the first time.
        let r = rule(Every::Day, "02:30", "Europe/Berlin", "2026-10-25");
        assert_eq!(
            after(&r, "2026-10-24T12:00:00Z", 2),
            ["2026-10-25T00:30", "2026-10-26T01:30"]
        );
    }

    #[test]
    fn weekdays_intervals_and_ends() {
        let mut r = rule(Every::Week, "09:00", "Asia/Tokyo", "2026-12-30"); // a Wednesday
        r.days = vec![Day::Mon, Day::Tue, Day::Wed, Day::Thu, Day::Fri];
        assert_eq!(
            after(&r, "2026-12-01T00:00:00Z", 4),
            [
                "2026-12-30T00:00",
                "2026-12-31T00:00",
                "2027-01-01T00:00",
                "2027-01-04T00:00"
            ]
        );
        r.days = vec![Day::Mon, Day::Fri];
        r.interval = 2;
        r.until = Some("2027-01-15".into());
        assert_eq!(
            after(&r, "2026-12-01T00:00:00Z", 9),
            ["2027-01-01T00:00", "2027-01-11T00:00", "2027-01-15T00:00"]
        );
        // From the middle, the weeks still count from `from`.
        assert_eq!(after(&r, "2027-01-04T00:00:00Z", 1), ["2027-01-11T00:00"]);
        assert_eq!(
            r.next(parse_rfc3339("2027-01-15T00:00:00Z").unwrap())
                .unwrap(),
            None
        );
        // No days: the weekday it starts on.
        let r = rule(Every::Week, "09:00", "Asia/Tokyo", "2026-12-30");
        assert_eq!(after(&r, "2026-12-30T00:00:00Z", 1), ["2027-01-06T00:00"]);
    }

    #[test]
    fn months_and_years_end_on_a_day_they_have() {
        let mut r = rule(Every::Month, "00:00", "UTC", "2027-01-31");
        assert_eq!(
            after(&r, "2027-01-01T00:00:00Z", 4),
            [
                "2027-01-31T00:00",
                "2027-02-28T00:00",
                "2027-03-31T00:00",
                "2027-04-30T00:00"
            ]
        );
        r.interval = 3;
        r.month_day = Some(1);
        assert_eq!(
            after(&r, "2027-01-01T00:00:00Z", 2),
            ["2027-04-01T00:00", "2027-07-01T00:00"]
        );
        let r = rule(Every::Year, "12:00", "UTC", "2028-02-29");
        assert_eq!(
            after(&r, "2030-06-01T00:00:00Z", 2),
            ["2031-02-28T12:00", "2032-02-29T12:00"]
        );
    }

    #[test]
    fn weekdays_of_the_month_and_counts() {
        // The first Monday, from a day after January's.
        let mut r = rule(Every::Month, "09:00", "UTC", "2027-01-05");
        r.days = vec![Day::Mon];
        r.week = Some(1);
        assert_eq!(
            after(&r, "2027-01-01T00:00:00Z", 2),
            ["2027-02-01T09:00", "2027-03-01T09:00"]
        );
        // The last Friday of every second month, three times.
        r.days = vec![Day::Fri];
        r.week = Some(-1);
        r.interval = 2;
        r.count = Some(3);
        let all = ["2027-01-29T09:00", "2027-03-26T09:00", "2027-05-28T09:00"];
        assert_eq!(after(&r, "2027-01-01T00:00:00Z", 9), all);
        assert_eq!(after(&r, "2027-03-01T00:00:00Z", 9), all[1..]);
        assert!(after(&r, "2027-05-28T09:00:00Z", 9).is_empty());
        r.until = Some("2028-01-01".into());
        assert!(r.check().is_err());
        r.until = None;
        r.week = Some(5);
        assert!(r.check().is_err());
        r.week = None;
        assert!(r.check().is_err());
    }

    /// Starting anywhere gives the same times as starting at the beginning.
    #[test]
    fn next_agrees_with_the_whole_list() {
        for every in [Every::Day, Every::Week, Every::Month, Every::Year] {
            for interval in [1, 2, 5] {
                let mut r = rule(every, "01:30", "America/New_York", "2026-01-31");
                r.interval = interval;
                let all = r.times(0, i64::MAX, 60).unwrap();
                assert_eq!(all.len(), 60);
                for w in all.windows(2) {
                    assert_eq!(r.next(w[0]).unwrap(), Some(w[1]), "{r:?}");
                    assert_eq!(r.next(w[1] - 1).unwrap(), Some(w[1]), "{r:?}");
                    assert!(r.happens_at(w[1]).unwrap());
                    assert!(!r.happens_at(w[1] - 1).unwrap());
                }
            }
        }
    }

    #[test]
    fn refuses_bad_rules() {
        let ok = rule(Every::Day, "09:00", "Asia/Tokyo", "2026-12-30");
        ok.check().unwrap();
        for change in [
            |r: &mut Repeat| r.time = "9:00".into(),
            |r: &mut Repeat| r.time = "24:00".into(),
            |r: &mut Repeat| r.time_zone = "Mars/Base".into(),
            |r: &mut Repeat| r.from = "30.12.2026".into(),
            |r: &mut Repeat| r.until = Some("2026-12-29".into()),
            |r: &mut Repeat| r.interval = 0,
            |r: &mut Repeat| r.days = vec![Day::Mon],
            |r: &mut Repeat| r.month_day = Some(3),
        ] {
            let mut r = ok.clone();
            change(&mut r);
            assert!(r.check().is_err(), "{r:?}");
        }
    }
}
