// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A small iCalendar (RFC 5545) reader: VEVENTs, all-day and timed, with
//! common recurrence rules expanded into a window.
//!
//! Times stay as wall-clock text plus a time zone name ("UTC", an IANA name
//! such as "Asia/Tokyo", or "" for floating). Clients turn them into instants
//! with their own time zone database, so the server needs none.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Occurrence {
    pub uid: String,
    pub title: String,
    /// "2026-12-14T09:00:00", or "2026-12-14" when all day.
    pub start: String,
    pub end: String,
    pub tz: String,
    pub all_day: bool,
    pub location: String,
}

/// A wall-clock moment: days since 1970-01-01 and seconds into the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Civil {
    pub day: i64,
    pub secs: i64,
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 0 = Sunday.
pub fn weekday(day: i64) -> i64 {
    (day + 4).rem_euclid(7)
}

impl Civil {
    pub fn text(&self, all_day: bool) -> String {
        let (y, m, d) = civil_from_days(self.day);
        if all_day {
            format!("{y:04}-{m:02}-{d:02}")
        } else {
            format!(
                "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
                self.secs / 3600,
                self.secs / 60 % 60,
                self.secs % 60
            )
        }
    }

    /// "2026-12-14", "2026-12-14T09:00" or "2026-12-14T09:00:00".
    pub fn parse(s: &str) -> Option<Civil> {
        let s = s.trim();
        let (date, time) = s.split_once('T').unwrap_or((s, ""));
        let mut it = date.split('-');
        let (y, m, d) = (
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
        );
        if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
            return None;
        }
        let secs = if time.is_empty() {
            0
        } else {
            let p: Vec<i64> = time
                .trim_end_matches('Z')
                .split(':')
                .map(|x| x.parse().ok())
                .collect::<Option<_>>()?;
            let (h, mi, se) = (
                *p.first()?,
                *p.get(1).unwrap_or(&0),
                *p.get(2).unwrap_or(&0),
            );
            if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..61).contains(&se) {
                return None;
            }
            h * 3600 + mi * 60 + se
        };
        Some(Civil {
            day: days_from_civil(y, m, d),
            secs,
        })
    }

    fn plus(self, secs: i64) -> Civil {
        let t = self.secs + secs;
        Civil {
            day: self.day + t.div_euclid(86_400),
            secs: t.rem_euclid(86_400),
        }
    }

    fn minus(self, other: Civil) -> i64 {
        (self.day - other.day) * 86_400 + (self.secs - other.secs)
    }
}

/// An iCalendar DATE or DATE-TIME value: (moment, all day, zone).
fn ical_time(params: &str, value: &str) -> Option<(Civil, bool, String)> {
    let v = value.trim();
    if v.len() < 8 {
        return None;
    }
    let (y, m, d) = (
        v[0..4].parse().ok()?,
        v[4..6].parse().ok()?,
        v[6..8].parse().ok()?,
    );
    if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    let day = days_from_civil(y, m, d);
    if v.len() == 8 || params.contains("VALUE=DATE;") || params.ends_with("VALUE=DATE") {
        return Some((Civil { day, secs: 0 }, true, String::new()));
    }
    let t = v.get(9..15)?;
    let secs = t[0..2].parse::<i64>().ok()? * 3600
        + t[2..4].parse::<i64>().ok()? * 60
        + t[4..6].parse::<i64>().ok()?;
    let tz = if v.ends_with('Z') {
        "UTC".to_string()
    } else {
        params
            .split(';')
            .find_map(|p| p.strip_prefix("TZID="))
            .map(|z| z.trim_matches('"').to_string())
            .unwrap_or_default()
    };
    Some((Civil { day, secs }, false, tz))
}

fn duration(v: &str) -> Option<i64> {
    let v = v.trim();
    let (neg, v) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v.trim_start_matches('+')),
    };
    let v = v.strip_prefix('P')?;
    let mut total = 0i64;
    let mut num = String::new();
    for c in v.chars() {
        match c {
            '0'..='9' => num.push(c),
            'T' => {}
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                total += n * match c {
                    'W' => 604_800,
                    'D' => 86_400,
                    'H' => 3600,
                    'M' => 60,
                    _ => 1,
                };
            }
            _ => return None,
        }
    }
    Some(if neg { -total } else { total })
}

fn unescape(v: &str) -> String {
    v.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

#[derive(Default)]
struct Raw {
    uid: String,
    title: String,
    location: String,
    start: Option<(Civil, bool, String)>,
    end: Option<(Civil, bool, String)>,
    dur: Option<i64>,
    rrule: Option<String>,
    exdates: Vec<Civil>,
    recurrence_id: Option<Civil>,
    cancelled: bool,
}

/// Unfolded "NAME;PARAMS:VALUE" lines.
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in text.split('\n') {
        let l = l.trim_end_matches('\r');
        if (l.starts_with(' ') || l.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&l[1..]);
        } else {
            out.push(l.to_string());
        }
    }
    out
}

fn events(text: &str) -> Vec<Raw> {
    let mut out = Vec::new();
    let mut cur: Option<Raw> = None;
    let mut depth = 0; // inside VALARM and the like
    for l in lines(text) {
        let Some((head, value)) = l.split_once(':') else {
            continue;
        };
        let (name, params) = head.split_once(';').unwrap_or((head, ""));
        match (name.to_ascii_uppercase().as_str(), value) {
            ("BEGIN", "VEVENT") => cur = Some(Raw::default()),
            ("END", "VEVENT") => {
                if let Some(r) = cur.take() {
                    out.push(r);
                }
            }
            ("BEGIN", _) if cur.is_some() => depth += 1,
            ("END", _) if cur.is_some() => depth -= 1,
            (n, v) if depth == 0 => {
                let Some(r) = cur.as_mut() else { continue };
                match n {
                    "UID" => r.uid = v.to_string(),
                    "SUMMARY" => r.title = unescape(v),
                    "LOCATION" => r.location = unescape(v),
                    "DTSTART" => r.start = ical_time(params, v),
                    "DTEND" => r.end = ical_time(params, v),
                    "DURATION" => r.dur = duration(v),
                    "RRULE" => r.rrule = Some(v.to_string()),
                    "EXDATE" => r.exdates.extend(
                        v.split(',')
                            .filter_map(|x| ical_time(params, x))
                            .map(|t| t.0),
                    ),
                    "RECURRENCE-ID" => r.recurrence_id = ical_time(params, v).map(|t| t.0),
                    "STATUS" => r.cancelled = v.eq_ignore_ascii_case("CANCELLED"),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// Every occurrence that touches [from, to) (days since 1970, wall clock).
pub fn occurrences(text: &str, from: i64, to: i64) -> Vec<Occurrence> {
    let raws = events(text);
    // Moved or cancelled single occurrences replace the series' own.
    let overridden: std::collections::HashSet<(String, Civil)> = raws
        .iter()
        .filter_map(|r| r.recurrence_id.map(|id| (r.uid.clone(), id)))
        .collect();
    let mut out = Vec::new();
    for r in &raws {
        let Some((start, all_day, tz)) = r.start.clone() else {
            continue;
        };
        let len = match (&r.end, r.dur) {
            (Some(e), _) => e.0.minus(start).max(0),
            (None, Some(d)) => d.max(0),
            (None, None) => {
                if all_day {
                    86_400
                } else {
                    0
                }
            }
        };
        let mut push = |s: Civil| {
            let e = s.plus(len);
            let touches = s.day < to
                && (e.day > from || (e.day == from && (e.secs > 0 || len == 0)) || s.day >= from);
            if touches && !r.cancelled {
                out.push(Occurrence {
                    uid: r.uid.clone(),
                    title: if r.title.is_empty() {
                        "Busy".into()
                    } else {
                        r.title.clone()
                    },
                    start: s.text(all_day),
                    end: e.text(all_day),
                    tz: tz.clone(),
                    all_day,
                    location: r.location.clone(),
                });
            }
        };
        match (&r.rrule, r.recurrence_id) {
            (Some(rule), None) => {
                for s in expand(start, rule, to) {
                    if !r
                        .exdates
                        .iter()
                        .any(|x| x.day == s.day && (all_day || x.secs == s.secs))
                        && !overridden.contains(&(r.uid.clone(), s))
                    {
                        push(s);
                    }
                }
            }
            _ => push(start),
        }
    }
    out.sort_by(|a, b| a.start.cmp(&b.start));
    out
}

const DAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

/// The starts of a recurring event, up to (not including) day `to`.
pub fn expand(start: Civil, rule: &str, to: i64) -> Vec<Civil> {
    let mut freq = "";
    let mut interval = 1i64;
    let mut count: Option<usize> = None;
    let mut until: Option<Civil> = None;
    let mut byday: Vec<(i64, i64)> = Vec::new(); // (nth or 0, weekday)
    let mut bymonthday: Vec<i64> = Vec::new();
    for part in rule.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k {
            "FREQ" => {
                freq = match v {
                    "DAILY" => "D",
                    "WEEKLY" => "W",
                    "MONTHLY" => "M",
                    "YEARLY" => "Y",
                    _ => "",
                }
            }
            "INTERVAL" => interval = v.parse().unwrap_or(1).max(1),
            "COUNT" => count = v.parse().ok(),
            "UNTIL" => until = ical_time("", v).map(|t| t.0),
            "BYDAY" => {
                for d in v.split(',') {
                    let (n, name) = d.split_at(d.len().saturating_sub(2));
                    if let Some(w) = DAYS.iter().position(|x| *x == name) {
                        byday.push((n.parse().unwrap_or(0), w as i64));
                    }
                }
            }
            "BYMONTHDAY" => bymonthday = v.split(',').filter_map(|x| x.parse().ok()).collect(),
            _ => {}
        }
    }
    let mut out = Vec::new();
    let done = |c: Civil, out: &Vec<Civil>| -> bool {
        c.day >= to
            || until.is_some_and(|u| c > u)
            || count.is_some_and(|n| out.len() >= n)
            || out.len() >= 5000
    };
    let (y0, m0, d0) = civil_from_days(start.day);
    let mut step = 0i64;
    'outer: loop {
        let mut cands: Vec<i64> = match freq {
            "D" => vec![start.day + step * interval],
            "W" => {
                let week0 = start.day - weekday(start.day);
                let wk = week0 + step * interval * 7;
                if byday.is_empty() {
                    vec![start.day + step * interval * 7]
                } else {
                    byday.iter().map(|(_, w)| wk + w).collect()
                }
            }
            "M" | "Y" => {
                let months = if freq == "M" {
                    step * interval
                } else {
                    step * interval * 12
                };
                let mi = i64::from(m0) - 1 + months;
                let (y, m) = (y0 + mi.div_euclid(12), (mi.rem_euclid(12) + 1) as u32);
                let dim = days_in_month(y, m) as i64;
                let first = days_from_civil(y, m, 1);
                if !byday.is_empty() {
                    let mut v = Vec::new();
                    for (n, w) in &byday {
                        let all: Vec<i64> = (0..dim)
                            .map(|i| first + i)
                            .filter(|d| weekday(*d) == *w)
                            .collect();
                        match n {
                            0 => v.extend(all),
                            n if *n > 0 => v.extend(all.get(*n as usize - 1)),
                            n => v.extend(
                                all.len()
                                    .checked_sub(n.unsigned_abs() as usize)
                                    .and_then(|i| all.get(i)),
                            ),
                        }
                    }
                    v
                } else {
                    let days = if bymonthday.is_empty() {
                        vec![i64::from(d0)]
                    } else {
                        bymonthday.clone()
                    };
                    days.into_iter()
                        .filter_map(|d| {
                            let d = if d < 0 { dim + 1 + d } else { d };
                            (1..=dim).contains(&d).then(|| first + d - 1)
                        })
                        .collect()
                }
            }
            _ => {
                return vec![start];
            }
        };
        cands.sort_unstable();
        for day in cands {
            if day < start.day {
                continue;
            }
            let c = Civil {
                day,
                secs: start.secs,
            };
            if done(c, &out) {
                break 'outer;
            }
            out.push(c);
        }
        step += 1;
        if step > 20_000 {
            break;
        }
    }
    out
}

/// Pulls the calendar data out of a CalDAV multistatus reply.
pub fn caldav_bodies(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("calendar-data") {
        let after = &rest[i..];
        let Some(open_end) = after.find('>') else {
            break;
        };
        if after[..open_end].ends_with('/') {
            rest = &after[open_end..];
            continue;
        }
        let body = &after[open_end + 1..];
        let Some(close) = body.find("</") else { break };
        out.push(
            body[..close]
                .replace("<![CDATA[", "")
                .replace("]]>", "")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&#13;", "\r")
                .replace("&quot;", "\"")
                .replace("&amp;", "&"),
        );
        rest = &body[close..];
        // Skip the closing tag so it isn't taken for another opening one.
        if let Some(j) = rest.find('>') {
            rest = &rest[j + 1..];
        }
    }
    out
}

/// One VCALENDAR for a list of events (for subscribing from other apps).
pub fn to_ics(name: &str, events: &[(String, Occurrence, String)]) -> String {
    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\")
            .replace(';', "\\;")
            .replace(',', "\\,")
            .replace('\n', "\\n")
    }
    fn stamp(text: &str, all_day: bool, tz: &str) -> String {
        let compact: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
        if all_day {
            format!(";VALUE=DATE:{}", &compact[..8.min(compact.len())])
        } else {
            let v = format!("{}T{}", &compact[..8], &compact[8..14.min(compact.len())]);
            match tz {
                "UTC" => format!(":{v}Z"),
                "" => format!(":{v}"),
                z => format!(";TZID={z}:{v}"),
            }
        }
    }
    let mut s = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Blastfurnace//Calendar//EN\r\nX-WR-CALNAME:{}\r\n",
        esc(name)
    );
    for (kind, e, notes) in events {
        s.push_str("BEGIN:VEVENT\r\n");
        s.push_str(&format!("UID:{}@furnace\r\n", e.uid));
        s.push_str(&format!("DTSTART{}\r\n", stamp(&e.start, e.all_day, &e.tz)));
        s.push_str(&format!("DTEND{}\r\n", stamp(&e.end, e.all_day, &e.tz)));
        s.push_str(&format!("SUMMARY:{}\r\n", esc(&e.title)));
        if !e.location.is_empty() {
            s.push_str(&format!("LOCATION:{}\r\n", esc(&e.location)));
        }
        if !notes.is_empty() {
            s.push_str(&format!("DESCRIPTION:{}\r\n", esc(notes)));
        }
        s.push_str(&format!("CATEGORIES:{}\r\n", esc(kind)));
        s.push_str("END:VEVENT\r\n");
    }
    s.push_str("END:VCALENDAR\r\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> i64 {
        Civil::parse(s).unwrap().day
    }

    #[test]
    fn reads_and_expands() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Stand-up\\, daily\r\n\
DTSTART;TZID=Asia/Tokyo:20261201T093000\r\nDTEND;TZID=Asia/Tokyo:20261201T094500\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR\r\nEXDATE;TZID=Asia/Tokyo:20261216T093000\r\n\
BEGIN:VALARM\r\nSUMMARY:not me\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Asia/Tokyo:20261218T093000\r\nSUMMARY:Stand-up (moved)\r\n\
DTSTART;TZID=Asia/Tokyo:20261218T110000\r\nDURATION:PT15M\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20261225\r\nDTEND;VALUE=DATE:20261226\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nSUMMARY:Release\r\nDTSTART:20261217T010000Z\r\nDTEND:20261217T020000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let o = occurrences(ics, day("2026-12-14"), day("2026-12-26"));
        let v: Vec<(&str, &str)> = o
            .iter()
            .map(|e| (e.title.as_str(), e.start.as_str()))
            .collect();
        assert_eq!(
            v,
            vec![
                ("Stand-up, daily", "2026-12-14T09:30:00"),
                ("Release", "2026-12-17T01:00:00"),
                ("Stand-up (moved)", "2026-12-18T11:00:00"),
                ("Stand-up, daily", "2026-12-21T09:30:00"),
                ("Stand-up, daily", "2026-12-23T09:30:00"),
                ("Holiday", "2026-12-25"),
                ("Stand-up, daily", "2026-12-25T09:30:00"),
            ]
        );
        assert_eq!(o[0].tz, "Asia/Tokyo");
        assert_eq!(o[0].end, "2026-12-14T09:45:00");
        assert_eq!(o[1].tz, "UTC");
        assert!(o[5].all_day);
    }

    #[test]
    fn monthly_and_counts() {
        let s = Civil::parse("2026-01-31T10:00").unwrap();
        let v: Vec<String> = expand(s, "FREQ=MONTHLY;COUNT=4", day("2027-01-01"))
            .iter()
            .map(|c| c.text(true))
            .collect();
        // Months without a 31st are skipped, as RFC 5545 says.
        assert_eq!(
            v,
            vec!["2026-01-31", "2026-03-31", "2026-05-31", "2026-07-31"]
        );
        let s = Civil::parse("2026-12-01T10:00").unwrap();
        let v: Vec<String> = expand(
            s,
            "FREQ=MONTHLY;BYDAY=-1FR;UNTIL=20270301T000000Z",
            day("2030-01-01"),
        )
        .iter()
        .map(|c| c.text(true))
        .collect();
        assert_eq!(v, vec!["2026-12-25", "2027-01-29", "2027-02-26"]);
        assert_eq!(
            expand(s, "FREQ=DAILY;INTERVAL=2", day("2026-12-07")).len(),
            3
        );
    }

    #[test]
    fn caldav_and_back() {
        let xml = r#"<d:multistatus xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav"><d:response><d:propstat><d:prop>
<cal:calendar-data>BEGIN:VCALENDAR&#13;
BEGIN:VEVENT&#13;
UID:x&#13;
SUMMARY:Tom &amp; Jerry&#13;
DTSTART:20261214T090000Z&#13;
END:VEVENT&#13;
END:VCALENDAR</cal:calendar-data></d:prop></d:propstat></d:response></d:multistatus>"#;
        let b = caldav_bodies(xml);
        assert_eq!(b.len(), 1);
        let o = occurrences(&b[0], day("2026-12-14"), day("2026-12-15"));
        assert_eq!(o[0].title, "Tom & Jerry");
        let ics = to_ics("Team", &[("gathering".into(), o[0].clone(), String::new())]);
        assert!(ics.contains("DTSTART:20261214T090000Z"));
        assert_eq!(
            occurrences(&ics, day("2026-12-14"), day("2026-12-15"))[0].title,
            "Tom & Jerry"
        );
    }
}
