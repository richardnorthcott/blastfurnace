// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Time zones for digest hours, without a bundled database: `UTC`, a
//! fixed offset (`+09:00`, `UTC-5`, `-05:30`), or an IANA name read from
//! the system's zoneinfo (`TZDIR`, `/usr/share/zoneinfo`, …). A TZif file's
//! transitions are used, and its POSIX rule (the footer) after the last.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// A rule from a TZif footer, such as `CET-1CEST,M3.5.0,M10.5.0/3`.
#[derive(Debug, Clone, PartialEq)]
struct Rule {
    std: i64,
    dst: Option<(i64, Day, i64, Day, i64)>,
}

/// A day of the year in a POSIX rule.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Day {
    /// `Mm.w.d`: the w-th (5: last) weekday d (0: Sunday) of month m.
    Month(u32, u32, u32),
    /// `Jn`: day 1 to 365, never counting 29 February.
    Julian(u32),
    /// `n`: day 0 to 365, counting 29 February.
    Zero(u32),
}

#[derive(Debug, Clone, PartialEq)]
struct Zone {
    /// (UTC second it starts, offset in seconds)
    changes: Vec<(i64, i64)>,
    /// The offset before the first change.
    first: i64,
    rule: Option<Rule>,
}

static ZONES: LazyLock<Mutex<HashMap<String, Option<Zone>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A fixed offset in seconds: `+09:00`, `-0530`, `UTC+9`, `GMT-3`, `UTC`.
fn fixed(tz: &str) -> Option<i64> {
    let t = tz.trim();
    let up = t.to_ascii_uppercase();
    if matches!(up.as_str(), "UTC" | "GMT" | "Z" | "ETC/UTC" | "ETC/GMT") {
        return Some(0);
    }
    let rest = up
        .strip_prefix("UTC")
        .or_else(|| up.strip_prefix("GMT"))
        .unwrap_or(&up);
    let (sign, rest) = match rest.as_bytes().first()? {
        b'+' => (1, &rest[1..]),
        b'-' => (-1, &rest[1..]),
        _ => return None,
    };
    let (h, m) = match rest.split_once(':') {
        Some((h, m)) => (h, m),
        None if rest.len() == 4 => (&rest[..2], &rest[2..]),
        None => (rest, "0"),
    };
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 14 && m < 60 && !rest.is_empty()).then_some(sign * (h * 3600 + m * 60))
}

/// Whether a name may be looked up in zoneinfo (no paths out of it).
fn safe_name(tz: &str) -> bool {
    (1..=64).contains(&tz.len())
        && !tz.starts_with('/')
        && !tz.split('/').any(|p| p.is_empty() || p.starts_with('.'))
        && tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/'))
}

fn load(tz: &str) -> Option<Zone> {
    if !safe_name(tz) {
        return None;
    }
    let dirs: Vec<String> = std::env::var("TZDIR")
        .ok()
        .into_iter()
        .chain(
            [
                "/usr/share/zoneinfo",
                "/usr/lib/zoneinfo",
                "/usr/share/lib/zoneinfo",
            ]
            .map(String::from),
        )
        .collect();
    for d in dirs {
        let p = std::path::Path::new(&d).join(tz);
        if let Ok(bytes) = std::fs::read(&p) {
            if bytes.len() < 1_000_000 {
                if let Some(z) = parse_tzif(&bytes) {
                    return Some(z);
                }
            }
        }
    }
    None
}

fn be(b: &[u8], at: usize, n: usize) -> Option<i64> {
    let s = b.get(at..at + n)?;
    Some(match n {
        4 => i32::from_be_bytes(s.try_into().ok()?) as i64,
        8 => i64::from_be_bytes(s.try_into().ok()?),
        _ => return None,
    })
}

/// Reads a TZif file (RFC 8536), preferring its 64-bit part.
fn parse_tzif(b: &[u8]) -> Option<Zone> {
    if b.get(..4)? != b"TZif" {
        return None;
    }
    let counts = |at: usize| -> Option<[usize; 6]> {
        let mut c = [0usize; 6];
        for (i, x) in c.iter_mut().enumerate() {
            *x = be(b, at + 20 + i * 4, 4)? as usize;
        }
        Some(c)
    };
    let size = |c: &[usize; 6], t: usize| {
        let [isut, isstd, leap, time, typ, chars] = *c;
        time * t + time + typ * 6 + chars + leap * (t + 4) + isstd + isut
    };
    let c1 = counts(0)?;
    let v2 = *b.get(4)? >= b'2';
    let (at, c, t) = if v2 {
        let h2 = 44 + size(&c1, 4);
        (h2, counts(h2)?, 8)
    } else {
        (0, c1, 4)
    };
    let [_, _, _, time, typ, _] = c;
    if typ == 0 {
        return None;
    }
    let data = at + 44;
    let idx_at = data + time * t;
    let types_at = idx_at + time;
    let utoff = |i: usize| be(b, types_at + i * 6, 4);
    let isdst = |i: usize| b.get(types_at + i * 6 + 4).copied();
    let mut changes = Vec::with_capacity(time);
    for i in 0..time {
        let when = be(b, data + i * t, t)?;
        let ty = *b.get(idx_at + i)? as usize;
        if ty >= typ {
            return None;
        }
        changes.push((when, utoff(ty)?));
    }
    let first = (0..typ)
        .find(|i| isdst(*i) == Some(0))
        .map_or(utoff(0), utoff)?;
    let rule = if v2 {
        let end = at + 44 + size(&c, 8);
        let footer = b.get(end..)?;
        let s = std::str::from_utf8(footer).ok()?.trim_matches('\n');
        if s.is_empty() {
            None
        } else {
            parse_rule(s)
        }
    } else {
        None
    };
    Some(Zone {
        changes,
        first,
        rule,
    })
}

/// `[+-]hh[:mm[:ss]]` in seconds.
fn hms(s: &str) -> Option<i64> {
    let (sign, s) = match s.as_bytes().first()? {
        b'-' => (-1, &s[1..]),
        b'+' => (1, &s[1..]),
        _ => (1, s),
    };
    let mut total = 0;
    for (i, p) in s.split(':').enumerate() {
        if i > 2 || p.is_empty() || p.len() > 3 {
            return None;
        }
        let n: i64 = p.parse().ok()?;
        total += n * [3600, 60, 1][i];
    }
    Some(sign * total)
}

/// Splits a POSIX zone name (`CET`, `<+0545>`) off the front.
fn name(s: &str) -> Option<&str> {
    if let Some(r) = s.strip_prefix('<') {
        return Some(&r[r.find('>')? + 1..]);
    }
    let n = s.bytes().take_while(u8::is_ascii_alphabetic).count();
    (n >= 3).then(|| &s[n..])
}

/// Splits an offset off the front.
fn offset(s: &str) -> (&str, &str) {
    let n = s
        .bytes()
        .enumerate()
        .take_while(|(i, b)| {
            b.is_ascii_digit() || *b == b':' || (*i == 0 && matches!(b, b'+' | b'-'))
        })
        .count();
    s.split_at(n)
}

fn day(s: &str) -> Option<Day> {
    if let Some(m) = s.strip_prefix('M') {
        let mut p = m.split('.').map(|x| x.parse::<u32>().ok());
        let (m, w, d) = (p.next()??, p.next()??, p.next()??);
        return ((1..=12).contains(&m) && (1..=5).contains(&w) && d <= 6)
            .then_some(Day::Month(m, w, d));
    }
    if let Some(j) = s.strip_prefix('J') {
        let n: u32 = j.parse().ok()?;
        return (1..=365).contains(&n).then_some(Day::Julian(n));
    }
    let n: u32 = s.parse().ok()?;
    (n <= 365).then_some(Day::Zero(n))
}

fn parse_rule(s: &str) -> Option<Rule> {
    let rest = name(s)?;
    let (o, rest) = offset(rest);
    let std = -hms(o)?;
    if rest.is_empty() {
        return Some(Rule { std, dst: None });
    }
    let rest = name(rest)?;
    let (o, rest) = offset(rest);
    let dst = if o.is_empty() { std + 3600 } else { -hms(o)? };
    let rules = rest.strip_prefix(',')?;
    let (a, b) = rules.split_once(',')?;
    let part = |x: &str| -> Option<(Day, i64)> {
        match x.split_once('/') {
            Some((d, t)) => Some((day(d)?, hms(t)?)),
            None => Some((day(x)?, 7200)),
        }
    };
    let (sd, st) = part(a)?;
    let (ed, et) = part(b)?;
    Some(Rule {
        std,
        dst: Some((dst, sd, st, ed, et)),
    })
}

/// The UTC second a rule's day and local time fall on in a year.
fn when(year: i32, d: Day, time: i64, utoff: i64) -> Option<i64> {
    use blastfurnace_proto::time::Date;
    let year = i16::try_from(year).ok()?;
    let ymd = |m: u32, d: u32| Date::new(year, i8::try_from(m).ok()?, i8::try_from(d).ok()?).ok();
    let midnight = |d: Date| Some(blastfurnace_proto::time::date_ms(d, 0)? / 1000);
    // Midnight (UTC) of day `n` (1-based) of the year.
    let yo = |n: u32| {
        let first = ymd(1, 1)?;
        if n == 0 || n > u32::try_from(first.days_in_year()).ok()? {
            return None;
        }
        Some(midnight(first)? + (i64::from(n) - 1) * 86_400)
    };
    let secs = match d {
        Day::Month(m, w, wd) => {
            let first = ymd(m, 1)?;
            let from_sunday = u32::try_from(first.weekday().to_sunday_zero_offset()).ok()?;
            let shift = (wd + 7 - from_sunday) % 7;
            let mut dd = 1 + shift + (w - 1) * 7;
            let days = u32::try_from(first.days_in_month()).ok()?;
            while dd > days {
                dd -= 7;
            }
            midnight(ymd(m, dd)?)?
        }
        Day::Julian(n) => {
            let leap = ymd(2, 29).is_some();
            let n = if leap && n >= 60 { n + 1 } else { n };
            yo(n)?
        }
        Day::Zero(n) => yo(n + 1)?,
    };
    Some(secs + time - utoff)
}

impl Rule {
    fn at(&self, t: i64) -> i64 {
        let Some((dst, sd, st, ed, et)) = self.dst else {
            return self.std;
        };
        let Some(year) = (t + self.std)
            .checked_mul(1000)
            .and_then(blastfurnace_proto::time::utc)
            .map(|d| i32::from(d.year()))
        else {
            return self.std;
        };
        let (Some(start), Some(end)) = (when(year, sd, st, self.std), when(year, ed, et, dst))
        else {
            return self.std;
        };
        let in_dst = if start < end {
            start <= t && t < end
        } else {
            !(end <= t && t < start)
        };
        if in_dst {
            dst
        } else {
            self.std
        }
    }
}

impl Zone {
    fn at(&self, t: i64) -> i64 {
        match self.changes.iter().rposition(|(w, _)| *w <= t) {
            None if self.changes.is_empty() => self.rule.as_ref().map_or(self.first, |r| r.at(t)),
            None => self.first,
            Some(i) if i + 1 == self.changes.len() => {
                self.rule.as_ref().map_or(self.changes[i].1, |r| r.at(t))
            }
            Some(i) => self.changes[i].1,
        }
    }
}

/// Whether a time zone is one this server can use.
pub fn valid(tz: &str) -> bool {
    offset_secs(tz, 0).is_some()
}

/// The zone's offset from UTC, in seconds, at a time (ms).
pub fn offset_secs(tz: &str, at_ms: i64) -> Option<i64> {
    if let Some(f) = fixed(tz) {
        return Some(f);
    }
    let mut cache = ZONES.lock().ok()?;
    if cache.len() > 500 {
        cache.clear();
    }
    let z = cache
        .entry(tz.to_string())
        .or_insert_with(|| load(tz))
        .clone()?;
    Some(z.at(at_ms.div_euclid(1000)))
}

/// The local date (`YYYY-MM-DD`) and hour in a zone at a time (ms); UTC
/// when the zone isn't known.
pub fn local(tz: &str, at_ms: i64) -> (String, i64) {
    let off = offset_secs(tz, at_ms).unwrap_or(0);
    let t = at_ms + off * 1000;
    let d = blastfurnace_proto::time::day(t).unwrap_or_default();
    (d, (t.div_euclid(3_600_000)).rem_euclid(24))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_offsets() {
        assert_eq!(fixed("UTC"), Some(0));
        assert_eq!(fixed("+09:00"), Some(9 * 3600));
        assert_eq!(fixed("UTC-5"), Some(-5 * 3600));
        assert_eq!(fixed("-0530"), Some(-(5 * 3600 + 30 * 60)));
        assert_eq!(fixed("Asia/Tokyo"), None);
        assert_eq!(fixed("+99"), None);
        assert!(
            !safe_name("../etc/passwd") && !safe_name("/etc/x") && safe_name("America/New_York")
        );
    }

    #[test]
    fn posix_rules() {
        let r = parse_rule("EST5EDT,M3.2.0,M11.1.0").unwrap();
        // 2026-07-01 12:00 UTC: summer; 2026-01-15: winter.
        assert_eq!(r.at(1_782_907_200), -4 * 3600);
        assert_eq!(r.at(1_768_478_400), -5 * 3600);
        // 2026-03-08 06:59 UTC is 01:59 EST; 07:00 UTC is 03:00 EDT.
        assert_eq!(r.at(1_772_953_140), -5 * 3600);
        assert_eq!(r.at(1_772_953_200), -4 * 3600);
        let s = parse_rule("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(s.at(1_768_478_400), 11 * 3600, "southern summer");
        assert_eq!(s.at(1_782_907_200), 10 * 3600);
        assert_eq!(parse_rule("JST-9").unwrap().at(0), 9 * 3600);
        assert_eq!(
            parse_rule("<+0545>-5:45").unwrap().at(0),
            5 * 3600 + 45 * 60
        );
        assert!(parse_rule("nonsense").is_none());
    }

    #[test]
    fn dst_edges_and_rule_days() {
        // US autumn: 2026-11-01 06:00 UTC is 02:00 EDT, back to 01:00 EST.
        let r = parse_rule("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!(r.at(1_793_512_799), -4 * 3600);
        assert_eq!(r.at(1_793_512_800), -5 * 3600);
        // EU, last Sundays: 2026-03-29 and 2026-10-25, 01:00 UTC both.
        let eu = parse_rule("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        assert_eq!(eu.at(1_774_745_999), 3600);
        assert_eq!(eu.at(1_774_746_000), 7200);
        assert_eq!(eu.at(1_792_889_999), 7200);
        assert_eq!(eu.at(1_792_890_000), 3600);
        // Jn never counts 29 February; n does.
        assert_eq!(when(2028, Day::Julian(60), 0, 0), Some(1_835_481_600));
        assert_eq!(when(2027, Day::Julian(60), 0, 0), Some(1_803_859_200));
        assert_eq!(when(2028, Day::Zero(59), 0, 0), Some(1_835_395_200));
        assert_eq!(when(2026, Day::Zero(364), 0, 0), Some(1_798_675_200));
        assert_eq!(when(2026, Day::Zero(365), 0, 0), None);
        assert_eq!(when(2026, Day::Julian(0), 0, 0), None);
        // A local time and offset shift the second.
        assert_eq!(
            when(2026, Day::Julian(1), 7200, 3600),
            Some(1_767_225_600 + 3600)
        );
        // Day-of-week rules in a 31-day month whose fifth Sunday exists.
        assert_eq!(
            when(2026, Day::Month(5, 5, 0), 0, 0),
            when(2026, Day::Zero(150), 0, 0)
        );
    }

    #[test]
    fn local_hours() {
        assert_eq!(local("+09:00", 0), ("1970-01-01".into(), 9));
        assert_eq!(local("UTC-1", 0), ("1969-12-31".into(), 23));
        // Where the system has zoneinfo, names work too.
        if std::path::Path::new("/usr/share/zoneinfo/Asia/Tokyo").exists() {
            assert_eq!(offset_secs("Asia/Tokyo", 1_782_907_200_000), Some(9 * 3600));
            assert!(valid("Europe/London"));
            assert_eq!(offset_secs("Europe/London", 1_782_907_200_000), Some(3600));
            assert_eq!(offset_secs("Europe/London", 1_768_478_400_000), Some(0));
        }
        assert!(!valid("Mars/Olympus_Mons"));
    }
}
