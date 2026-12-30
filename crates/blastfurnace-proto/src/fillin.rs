// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Fill-in words of repeating messages: "Your rent for {{due.month}} is due
//! on the {{due.day}}". Apps show each as a labelled button, never as
//! braces.
//!
//! - Every value comes from the day the message is planned for, in its time
//!   zone, never from the moment it goes out: a late one, and one signed a
//!   year ahead, name the right month.
//! - Words are written in the message's own language.
//! - A word this list doesn't have is refused when the message is made, so
//!   that nobody ever receives braces.

use crate::repeat::Repeat;
use anyhow::{bail, ensure, Context, Result};
use jiff::civil::Date;
use jiff::{tz::TimeZone, Span, Timestamp};
use serde::{Deserialize, Serialize};

/// The words there are. (`recipient.*` and `age` of the shared list are for
/// mail: a post has no one recipient.)
pub const WORDS: &[&str] = &[
    "month",
    "month.next",
    "month.last",
    "year",
    "weekday",
    "day",
    "date",
    "due.month",
    "due.day",
    "due.date",
    "occurrence",
];

/// The languages a message can be written in. `en` is US English.
pub const LANGUAGES: &[&str] = &["de", "en", "en-GB", "es", "fr", "ja", "ko", "zh"];

/// How a message's fill-in words are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fill {
    /// One of [`LANGUAGES`].
    pub language: String,
    /// The day of the month something is due, for the `due.` words; a
    /// shorter month has it on its last day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_day: Option<i8>,
}

/// The pieces of a text: plain, or the name in `{{ }}`.
enum Piece<'a> {
    Text(&'a str),
    Word(&'a str),
}

fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(a) = rest.find("{{") {
        let Some(len) = rest[a + 2..].find("}}") else {
            break;
        };
        out.push(Piece::Text(&rest[..a]));
        out.push(Piece::Word(rest[a + 2..a + 2 + len].trim()));
        rest = &rest[a + 4 + len..];
    }
    out.push(Piece::Text(rest));
    out
}

const EN: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DE: [&str; 12] = [
    "Januar",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
];
const ES: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];
const FR: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];

fn month(lang: &str, d: Date) -> String {
    let i = d.month() as usize - 1;
    match lang {
        "ja" | "zh" => format!("{}月", d.month()),
        "ko" => format!("{}월", d.month()),
        "de" => DE[i].into(),
        "es" => ES[i].into(),
        "fr" => FR[i].into(),
        _ => EN[i].into(),
    }
}

fn year(lang: &str, d: Date) -> String {
    match lang {
        "ja" | "zh" => format!("{}年", d.year()),
        "ko" => format!("{}년", d.year()),
        _ => d.year().to_string(),
    }
}

fn weekday(lang: &str, d: Date) -> String {
    let names = match lang {
        "ja" => "月曜日 火曜日 水曜日 木曜日 金曜日 土曜日 日曜日",
        "zh" => "星期一 星期二 星期三 星期四 星期五 星期六 星期日",
        "ko" => "월요일 화요일 수요일 목요일 금요일 토요일 일요일",
        "de" => "Montag Dienstag Mittwoch Donnerstag Freitag Samstag Sonntag",
        "es" => "lunes martes miércoles jueves viernes sábado domingo",
        "fr" => "lundi mardi mercredi jeudi vendredi samedi dimanche",
        _ => "Monday Tuesday Wednesday Thursday Friday Saturday Sunday",
    };
    names
        .split(' ')
        .nth(d.weekday().to_monday_zero_offset() as usize)
        .unwrap_or_default()
        .into()
}

fn day(lang: &str, d: Date) -> String {
    let n = d.day();
    match lang {
        "ja" | "zh" => format!("{n}日"),
        "ko" => format!("{n}일"),
        "de" => format!("{n}."),
        "es" => n.to_string(),
        "fr" if n == 1 => "1er".into(),
        "fr" => n.to_string(),
        _ => {
            let end = match (n % 10, n) {
                (_, 11..=13) => "th",
                (1, _) => "st",
                (2, _) => "nd",
                (3, _) => "rd",
                _ => "th",
            };
            format!("{n}{end}")
        }
    }
}

fn date(lang: &str, d: Date) -> String {
    let (m, y) = (month(lang, d), d.year());
    match lang {
        "ja" | "zh" => format!("{y}年{m}{}日", d.day()),
        "ko" => format!("{y}년 {m} {}일", d.day()),
        "de" => format!("{}. {m} {y}", d.day()),
        "es" => format!("{} de {m} de {y}", d.day()),
        "fr" => format!("{} {m} {y}", day(lang, d)),
        "en-GB" => format!("{} {m} {y}", d.day()),
        _ => format!("{m} {}, {y}", d.day()),
    }
}

/// The next `n`th of a month on or after `d`.
fn due(d: Date, n: i8) -> Option<Date> {
    let in_month = |f: Date| Date::new(f.year(), f.month(), n.min(f.days_in_month())).ok();
    let this = in_month(d.first_of_month())?;
    if this >= d {
        return Some(this);
    }
    in_month(d.first_of_month().checked_add(Span::new().months(1)).ok()?)
}

impl Fill {
    /// Whether every fill-in word in `text` can be written each time.
    pub fn check(&self, text: &str) -> Result<()> {
        ensure!(
            LANGUAGES.contains(&self.language.as_str()),
            "invalid: a message's language is one of {}",
            LANGUAGES.join(", ")
        );
        ensure!(
            self.due_day.is_none_or(|d| (1..=31).contains(&d)),
            "invalid: due_day is 1 to 31"
        );
        for p in pieces(text) {
            if let Piece::Word(w) = p {
                if !WORDS.contains(&w) {
                    bail!("invalid: there is no fill-in word {{{{{w}}}}}");
                }
                ensure!(
                    !w.starts_with("due.") || self.due_day.is_some(),
                    "invalid: say the due_day for {{{{{w}}}}}"
                );
            }
        }
        Ok(())
    }

    /// `text` as it reads when planned for `ts`, a time of `rule`.
    pub fn write(&self, text: &str, rule: &Repeat, ts: i64) -> String {
        let Some(d) = TimeZone::get(&rule.time_zone)
            .ok()
            .zip(Timestamp::from_millisecond(ts).ok())
            .map(|(z, t)| z.to_datetime(t).date())
        else {
            return text.into();
        };
        pieces(text)
            .into_iter()
            .map(|p| match p {
                Piece::Text(t) => t.to_string(),
                Piece::Word(w) => self.word(w, d, rule, ts).unwrap_or_default(),
            })
            .collect()
    }

    fn word(&self, w: &str, d: Date, rule: &Repeat, ts: i64) -> Result<String> {
        let l = self.language.as_str();
        let off = |n: i32| d.first_of_month().checked_add(Span::new().months(n));
        let due = || {
            self.due_day
                .and_then(|n| due(d, n))
                .context("invalid: no due_day")
        };
        Ok(match w {
            "month" => month(l, d),
            "month.next" => month(l, off(1)?),
            "month.last" => month(l, off(-1)?),
            "year" => year(l, d),
            "weekday" => weekday(l, d),
            "day" => day(l, d),
            "date" => date(l, d),
            "due.month" => month(l, due()?),
            "due.day" => day(l, due()?),
            "due.date" => date(l, due()?),
            "occurrence" => rule.count_to(ts)?.to_string(),
            _ => bail!("invalid: no such fill-in word"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_rfc3339;

    fn rule() -> Repeat {
        serde_json::from_value(serde_json::json!({
            "every": "month", "month_day": 28, "time": "08:00", "time_zone": "Asia/Tokyo", "from": "2026-10-28"
        }))
        .unwrap()
    }

    fn at(lang: &str, text: &str, t: &str) -> String {
        let f = Fill {
            language: lang.into(),
            due_day: Some(27),
        };
        f.check(text).unwrap();
        f.write(text, &rule(), parse_rfc3339(t).unwrap())
    }

    /// The table of the shared rules, planned for Monday 28 December 2026.
    #[test]
    fn the_shared_table() {
        let t = "2026-12-28T08:00:00+09:00";
        for (w, en, ja) in [
            ("month", "December", "12月"),
            ("month.next", "January", "1月"),
            ("month.last", "November", "11月"),
            ("year", "2026", "2026年"),
            ("weekday", "Monday", "月曜日"),
            ("day", "28th", "28日"),
            ("date", "December 28, 2026", "2026年12月28日"),
            ("due.month", "January", "1月"),
            ("due.day", "27th", "27日"),
            ("due.date", "January 27, 2027", "2027年1月27日"),
            ("occurrence", "3", "3"),
        ] {
            let text = format!("<{{{{{w}}}}}>");
            assert_eq!(at("en", &text, t), format!("<{en}>"));
            assert_eq!(at("ja", &text, t), format!("<{ja}>"));
        }
        assert_eq!(
            at(
                "ja",
                "{{due.month}}分の家賃のお支払い期限は{{due.day}}です。",
                t
            ),
            "1月分の家賃のお支払い期限は27日です。"
        );
        assert_eq!(at("en-GB", "{{date}}", t), "28 December 2026");
        assert_eq!(at("de", "{{date}}", t), "28. Dezember 2026");
        assert_eq!(at("fr", "{{due.date}}", t), "27 janvier 2027");
        assert_eq!(at("es", "{{date}}", t), "28 de diciembre de 2026");
        assert_eq!(at("ko", "{{date}}", t), "2026년 12월 28일");
    }

    /// The day in the message's zone, not in UTC, and short months.
    #[test]
    fn days_are_local_and_exist() {
        assert_eq!(
            at("en", "{{day}} {{month}}", "2026-12-31T23:30:00Z"),
            "1st January"
        );
        assert_eq!(
            at("en", "{{month.last}}", "2027-03-31T08:00:00+09:00"),
            "February"
        );
        let f = Fill {
            language: "en".into(),
            due_day: Some(31),
        };
        assert_eq!(
            f.write(
                "{{due.date}}",
                &rule(),
                parse_rfc3339("2027-02-28T08:00:00+09:00").unwrap()
            ),
            "February 28, 2027"
        );
        for (n, s) in [
            (1, "1st"),
            (2, "2nd"),
            (3, "3rd"),
            (11, "11th"),
            (12, "12th"),
            (13, "13th"),
            (21, "21st"),
            (22, "22nd"),
            (23, "23rd"),
        ] {
            assert_eq!(day("en", Date::constant(2027, 1, n)), s);
        }
    }

    #[test]
    fn nobody_gets_braces() {
        let mut f = Fill {
            language: "en".into(),
            due_day: None,
        };
        f.check("[month] and { braces } and {{ month }}, {{ open")
            .unwrap();
        assert!(f.check("{{recipient.firstName}}").is_err());
        assert!(f.check("{{due.day}}").is_err());
        f.language = "xx".into();
        assert!(f.check("hello").is_err());
    }
}
