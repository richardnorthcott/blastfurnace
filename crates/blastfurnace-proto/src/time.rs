// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Dates and times on the wire and for people, in one place.
//!
//! Every time is milliseconds since 1970 (UTC). This module turns them into
//! the text forms Blastfurnace writes (RFC 3339, `YYYY-MM-DD`, "2026-12-14
//! 09:00 UTC") and reads those forms back, on top of [`jiff`]. Time zones
//! for digests and business hours live in the server (`mail::tz`); this
//! module only ever formats in UTC, apart from [`local_offset_secs`].
//!
//! The parsers keep the leniency the protocol has always had: RFC 3339 as
//! RFC 3339 section 5.6 (with `t`/space separators, any number of fraction
//! digits, a leap second, `Z` or `±hh:mm`), and dates as `%Y-%m-%d` where a
//! number may be shorter than its width or carry leading spaces.

pub use jiff::civil::{Date, DateTime};
use jiff::{tz::Offset, Timestamp};

/// The UTC civil time at a time in ms, if it is within years -9999..=9999.
/// (Worked out from the day count, so the whole of 9999-12-31 is in range.)
pub fn utc(ms: i64) -> Option<DateTime> {
    let (days, in_day) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Days to a civil date (H. Hinnant's algorithm).
    let z = days.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let date = Date::new(i16::try_from(y).ok()?, m as i8, d as i8).ok()?;
    let time = jiff::civil::Time::new(
        (in_day / 3_600_000) as i8,
        (in_day / 60_000 % 60) as i8,
        (in_day / 1000 % 60) as i8,
        (in_day % 1000 * 1_000_000) as i32,
    )
    .ok()?;
    Some(date.to_datetime(time))
}

/// `strftime` in UTC for a time in ms (see `jiff::fmt::strtime`).
pub fn format_ms(ms: i64, fmt: &str) -> Option<String> {
    Some(utc(ms)?.strftime(fmt).to_string())
}

/// `YYYY-MM-DD` (UTC) for a time in ms.
pub fn day(ms: i64) -> Option<String> {
    format_ms(ms, "%Y-%m-%d")
}

/// `2026-12-14 09:00 UTC` for a time in ms.
pub fn minute_utc(ms: i64) -> Option<String> {
    format_ms(ms, "%Y-%m-%d %H:%M UTC")
}

/// RFC 3339 with milliseconds and `Z`: `2026-12-14T09:00:00.000Z`.
pub fn rfc3339_millis(ms: i64) -> Option<String> {
    format_ms(ms, "%Y-%m-%dT%H:%M:%S%.3fZ")
}

/// RFC 3339 with whole seconds and `Z`: `2026-12-14T09:00:00Z`.
pub fn rfc3339_secs(ms: i64) -> Option<String> {
    format_ms(ms, "%Y-%m-%dT%H:%M:%SZ")
}

/// RFC 3339 with `+00:00` and milliseconds only when there are any:
/// `2026-12-14T09:00:00+00:00`, `2026-12-14T09:00:00.001+00:00`.
pub fn rfc3339_offset(ms: i64) -> Option<String> {
    let f = if ms.rem_euclid(1000) == 0 {
        "%Y-%m-%dT%H:%M:%S+00:00"
    } else {
        "%Y-%m-%dT%H:%M:%S%.3f+00:00"
    };
    format_ms(ms, f)
}

/// Milliseconds from an RFC 3339 time: `2026-12-19T17:00:00+09:00`,
/// `2026-12-19 08:00:00.5Z`. Strictly RFC 3339 (section 5.6), but `t` or a
/// space may stand for `T`, `z` for `Z`, any number of fraction digits is
/// allowed (past nine they are ignored), and second 60 is a leap second
/// (counted as the next second). Offsets go up to ±23:59, and a minus
/// sign (U+2212) may stand for `-`.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let d = |i: usize| b[i].is_ascii_digit().then(|| i64::from(b[i] - b'0'));
    let two = |i: usize| Some(d(i)? * 10 + d(i + 1)?);
    let year = two(0)? * 100 + two(2)?;
    let sep = |i: usize, c: u8| b[i] == c;
    if !(sep(4, b'-') && sep(7, b'-') && matches!(b[10], b'T' | b't' | b' ')) {
        return None;
    }
    if !(sep(13, b':') && sep(16, b':')) {
        return None;
    }
    let (month, mday) = (two(5)?, two(8)?);
    let (hour, min, sec) = (two(11)?, two(14)?, two(17)?);
    let date = Date::new(year as i16, month as i8, mday as i8).ok()?;
    let (sec, leap) = if sec == 60 { (59, 1000) } else { (sec, 0) };
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut rest = &b[19..];
    let mut frac_ms = 0;
    if let Some(r) = rest.strip_prefix(b".") {
        let n = r.iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        for (i, c) in r[..n.min(3)].iter().enumerate() {
            frac_ms += i64::from(c - b'0') * [100, 10, 1][i];
        }
        rest = &r[n..];
    }
    let off = match rest {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
        | [0xE2, 0x88, sign @ 0x92, h1, h2, b':', m1, m2] => {
            let digits = [*h1, *h2, *m1, *m2];
            if !digits.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let [h1, h2, m1, m2] = digits.map(|c| i64::from(c - b'0'));
            let (h, m) = (h1 * 10 + h2, m1 * 10 + m2);
            if h > 23 || m > 59 {
                return None;
            }
            let o = h * 3600 + m * 60;
            if *sign != b'+' {
                -o
            } else {
                o
            }
        }
        _ => return None,
    };
    let days = date.duration_since(Date::new(1970, 1, 1).ok()?).as_secs() / 86_400;
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - off;
    Some(secs * 1000 + frac_ms + leap)
}

/// Reads `n` up to `width` digits (at least one) after any leading
/// whitespace, as `strptime`'s numbers are read.
fn number(s: &str, width: usize) -> Option<(i64, &str)> {
    let s = s.trim_start();
    let n = s.bytes().take(width).take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return None;
    }
    Some((s[..n].parse().ok()?, &s[n..]))
}

/// A `%Y-%m-%d` date: `2026-12-01`, and as leniently as it has always
/// been read, `2026-1-5` or `+2026-01-05`. Nothing may follow it.
pub fn parse_ymd(s: &str) -> Option<Date> {
    let t = s.trim_start();
    let (year, rest) = match t.as_bytes().first()? {
        b'+' | b'-' => {
            let r = &t[1..];
            let n = r.bytes().take_while(u8::is_ascii_digit).count();
            if n == 0 {
                return None;
            }
            let y: i64 = r[..n].parse().ok()?;
            (if t.starts_with('-') { -y } else { y }, &r[n..])
        }
        _ => number(t, 4)?,
    };
    let rest = rest.strip_prefix('-')?;
    let (month, rest) = number(rest, 2)?;
    let rest = rest.strip_prefix('-')?;
    let (mday, rest) = number(rest, 2)?;
    if !rest.is_empty() {
        return None;
    }
    Date::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(mday).ok()?,
    )
    .ok()
}

/// Milliseconds at a time of day (UTC) on a date.
pub fn date_ms(d: Date, hour: i8) -> Option<i64> {
    let dt = d.to_datetime(jiff::civil::Time::new(hour, 0, 0, 0).ok()?);
    Some(Offset::UTC.to_timestamp(dt).ok()?.as_millisecond())
}

/// Parses with `strptime`, reading a two-digit year (`%y`) of `69` as
/// 2069: two-digit years are 1970 to 2069, as they have always been read
/// here (jiff alone would read 1969 to 2068).
fn strptime(fmt: &str, s: &str) -> Option<jiff::fmt::strtime::BrokenDownTime> {
    let mut tm = jiff::fmt::strtime::parse(fmt, s).ok()?;
    if fmt.contains("%y") && tm.year() == Some(1969) {
        tm.set_year(Some(2069)).ok()?;
    }
    Some(tm)
}

/// A date and time without an offset, in a `strptime` format, read as UTC.
/// (A leap second, `:60`, reads as `:59`.)
pub fn parse_utc(s: &str, fmt: &str) -> Option<i64> {
    let dt = strptime(fmt, s)?.to_datetime().ok()?;
    Some(Offset::UTC.to_timestamp(dt).ok()?.as_millisecond())
}

/// A date and time with an offset in a `strptime` format. `%z` and `%:z`
/// each take the offset with or without its colon (`+0900`, `+09:00`).
pub fn parse_offset(s: &str, fmt: &str) -> Option<i64> {
    let other = fmt
        .replace("%:z", "\u{0}")
        .replace("%z", "%:z")
        .replace('\u{0}', "%z");
    let tm = strptime(fmt, s).or_else(|| strptime(&other, s))?;
    let off = tm.offset()?;
    let dt = tm.to_datetime().ok()?;
    Some(off.to_timestamp(dt).ok()?.as_millisecond())
}

/// A date in a `strptime` format.
pub fn parse_date(s: &str, fmt: &str) -> Option<Date> {
    strptime(fmt, s)?.to_date().ok()
}

/// This machine's offset from UTC now, in seconds (0 when it can't tell).
pub fn local_offset_secs() -> i32 {
    jiff::tz::TimeZone::system()
        .to_offset(Timestamp::now())
        .seconds()
}

/// This machine's time zone as an IANA name, if it has one.
pub fn local_zone() -> Option<String> {
    let zone = jiff::tz::TimeZone::system();
    zone.iana_name()
        .filter(|n| *n != "Etc/Unknown")
        .map(str::to_string)
}

/// `YYYY-MM-DD` in an IANA time zone for a time in ms.
pub fn day_in(ms: i64, zone: &str) -> Option<String> {
    let zone = jiff::tz::TimeZone::get(zone).ok()?;
    let t = Timestamp::from_millisecond(ms).ok()?;
    Some(zone.to_datetime(t).date().to_string())
}

/// RFC 3339 with whole seconds for now: `2026-12-14T09:00:00Z`.
pub fn now_rfc3339_secs() -> String {
    rfc3339_secs(crate::now_ms()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-14T00:00:00Z, a Monday.
    const MON: i64 = 1_797_206_400_000;

    #[test]
    fn formats() {
        assert_eq!(day(MON).unwrap(), "2026-12-14");
        assert_eq!(day(-1).unwrap(), "1969-12-31");
        assert_eq!(
            minute_utc(MON + 90_061_001).unwrap(),
            "2026-12-15 01:01 UTC"
        );
        assert_eq!(rfc3339_millis(MON + 7).unwrap(), "2026-12-14T00:00:00.007Z");
        assert_eq!(rfc3339_millis(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_secs(MON + 999).unwrap(), "2026-12-14T00:00:00Z");
        assert_eq!(rfc3339_offset(MON).unwrap(), "2026-12-14T00:00:00+00:00");
        assert_eq!(
            rfc3339_offset(MON + 1).unwrap(),
            "2026-12-14T00:00:00.001+00:00"
        );
        assert_eq!(
            rfc3339_offset(MON + 120).unwrap(),
            "2026-12-14T00:00:00.120+00:00"
        );
        assert_eq!(format_ms(MON, "%a %F %R").unwrap(), "Mon 2026-12-14 00:00");
        assert_eq!(format_ms(MON, "%A %-d %B").unwrap(), "Monday 14 December");
        assert_eq!(day(i64::MAX), None);
    }

    #[test]
    fn rfc3339_round_trips_with_offsets() {
        for (s, ms) in [
            ("2026-12-14T00:00:00Z", MON),
            ("2026-12-14T09:00:00+09:00", MON),
            ("2026-12-13T19:00:00-05:00", MON),
            ("2026-12-13T18:30:00-05:30", MON),
            ("2026-12-14t00:00:00z", MON),
            ("2026-12-14 00:00:00Z", MON),
            ("2026-12-14T00:00:00.5Z", MON + 500),
            ("2026-12-14T00:00:00.123456789123Z", MON + 123),
            ("2026-12-13T23:59:60Z", MON),
            ("2026-12-14T00:00:00-00:00", MON),
            ("1969-12-31T23:59:59.999Z", -1),
            ("2026-12-14T23:59:00+23:59", MON),
        ] {
            assert_eq!(parse_rfc3339(s), Some(ms), "{s}");
        }
        for ms in [MON, MON + 1, -1, 0, 1_700_000_000_123] {
            assert_eq!(parse_rfc3339(&rfc3339_millis(ms).unwrap()), Some(ms));
            assert_eq!(parse_rfc3339(&rfc3339_offset(ms).unwrap()), Some(ms));
            assert_eq!(
                parse_rfc3339(&rfc3339_secs(ms).unwrap()),
                Some(ms - ms.rem_euclid(1000))
            );
        }
        for s in [
            "",
            "2026-12-14",
            "2026-12-14T00:00Z",
            "2026-12-14T00:00:00",
            "2026-12-14T00:00:00+09",
            "2026-12-14T00:00:00+0900",
            "2026-12-14T00:00:00+24:00",
            "2026-12-14T00:00:00.Z",
            "2026-12-14T00:00:00Z ",
            "2026-02-30T00:00:00Z",
            "2026-12-14T24:00:00Z",
            "20261214T000000Z",
            "2026-12-14T00:00:00Z[UTC]",
        ] {
            assert_eq!(parse_rfc3339(s), None, "{s}");
        }
    }

    #[test]
    fn ymd_dates() {
        let d = |y, m, d| Date::new(y, m, d).ok();
        assert_eq!(parse_ymd("2026-12-01"), d(2026, 12, 1));
        assert_eq!(parse_ymd("2026-1-5"), d(2026, 1, 5));
        assert_eq!(parse_ymd(" 2026- 1- 5"), d(2026, 1, 5));
        assert_eq!(parse_ymd("+2026-01-05"), d(2026, 1, 5));
        assert_eq!(parse_ymd("2024-02-29"), d(2024, 2, 29));
        for s in [
            "2026-02-29",
            "2026-12-01 ",
            "2026-12",
            "26-12-1x",
            "2026/12/01",
            "20261201",
            "",
        ] {
            assert_eq!(parse_ymd(s), None, "{s}");
        }
        assert_eq!(date_ms(d(2026, 12, 14).unwrap(), 0), Some(MON));
        assert_eq!(
            date_ms(d(2026, 12, 14).unwrap(), 12),
            Some(MON + 43_200_000)
        );
    }

    #[test]
    fn strptime_forms() {
        assert_eq!(
            parse_utc("2026-12-14 00:00:00", "%Y-%m-%d %H:%M:%S"),
            Some(MON)
        );
        assert_eq!(parse_utc("20261214000000", "%Y%m%d%H%M%S"), Some(MON));
        assert_eq!(
            parse_offset("2026-12-14T09:00:00.000+0900", "%Y-%m-%dT%H:%M:%S%.f%z"),
            Some(MON)
        );
        assert_eq!(
            parse_date("14/Dec/26", "%d/%b/%y"),
            Date::new(2026, 12, 14).ok()
        );
    }
}
