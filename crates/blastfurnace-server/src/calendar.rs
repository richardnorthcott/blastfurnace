// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Team calendars: the team's own events (Gatherings, Guildhalls, Councils,
//! Huddles and the rest), plus calendars brought in from elsewhere: an
//! iCalendar link (Google's secret address, Outlook's published calendar,
//! iCloud's public calendar) or a CalDAV collection (Syrup, Nextcloud,
//! Fastmail, Radicale and other self-hosted servers). The team's events go
//! back out as an iCalendar feed, so anyone can subscribe from Apple,
//! Google or Outlook Calendar.

use crate::{db, library, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::ical::{self, Civil, Occurrence};
use blastfurnace_engine::Store;
use blastfurnace_proto::repeat::Repeat;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const KINDS: [&str; 6] = [
    "gathering",
    "guildhall",
    "council",
    "huddle",
    "event",
    "deadline",
];

/// How far back and ahead brought-in calendars are kept.
const PAST_DAYS: i64 = 31;
const AHEAD_DAYS: i64 = 400;

fn today() -> i64 {
    now_ms().div_euclid(86_400_000)
}

/// Spaces the account can see: "" (everyone on the server) and their own.
fn visible(s: &Store, account: &str, space: &str) -> Result<bool> {
    Ok(space.is_empty() || library::member(s, space, account)? || db::is_admin(s, account)?)
}

#[derive(Deserialize, Default)]
pub struct NewEvent {
    #[serde(default)]
    pub space: String,
    #[serde(default = "event_kind")]
    pub kind: String,
    pub title: String,
    pub start: String,
    pub end: Option<String>,
    #[serde(default)]
    pub tz: String,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub notes: String,
    /// When it happens again (feature `calendar.events`): a
    /// [`Repeat`](blastfurnace_proto::repeat::Repeat) without `time`,
    /// `time_zone` and `from`, which are the event's own.
    #[serde(default)]
    pub repeat: Option<Value>,
    /// Who it is for: account ids or handles.
    #[serde(default)]
    pub people: Vec<String>,
    /// The post it is talked about on.
    #[serde(default)]
    pub post: Option<String>,
}

fn event_kind() -> String {
    "event".into()
}

fn check_tz(tz: &str) -> Result<()> {
    ensure!(
        tz.len() <= 64
            && tz
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)),
        "invalid: time zone"
    );
    Ok(())
}

/// An event as it is kept, checked.
struct Kept {
    title: String,
    location: String,
    notes: String,
    start: Civil,
    end: Civil,
    repeat: String,
    people: String,
}

fn checked(s: &Store, account: &str, e: &NewEvent) -> Result<Kept> {
    ensure!(
        KINDS.contains(&e.kind.as_str()),
        "invalid: kind is one of {}",
        KINDS.join(", ")
    );
    let (title, location, notes) = (
        crate::guard::clean(s, &e.title)?,
        crate::guard::clean(s, &e.location)?,
        crate::guard::clean(s, &e.notes)?,
    );
    let title = title.trim().to_string();
    ensure!(
        !title.is_empty() && title.chars().count() <= 200,
        "invalid: a title of up to 200 characters"
    );
    ensure!(
        e.location.len() <= 500 && e.notes.len() <= 20_000,
        "invalid: location or notes too long"
    );
    check_tz(&e.tz)?;
    if !e.space.is_empty() {
        ensure!(
            library::member(s, &e.space, account)?,
            "forbidden: you're not in that space"
        );
    }
    let start = Civil::parse(&e.start)
        .ok_or_else(|| anyhow!("invalid: start, as 2026-12-14T09:00 or 2026-12-14"))?;
    let end = match &e.end {
        Some(x) => Civil::parse(x).ok_or_else(|| anyhow!("invalid: end"))?,
        None if e.all_day => Civil {
            day: start.day + 1,
            secs: 0,
        },
        None => Civil {
            day: start.day + (start.secs + 1800) / 86_400,
            secs: (start.secs + 1800) % 86_400,
        },
    };
    ensure!(end >= start, "invalid: it ends before it starts");
    let repeat = match e.repeat.as_ref().filter(|r| !r.is_null()) {
        None => String::new(),
        Some(r) => {
            let mut r = r.clone();
            let o = r.as_object_mut().context("invalid: repeat")?;
            let at = start.text(false);
            let tz = if e.tz.is_empty() { "UTC" } else { &e.tz };
            o.insert(
                "time".into(),
                json!(if e.all_day { "00:00" } else { &at[11..16] }),
            );
            o.insert("time_zone".into(), json!(tz));
            o.insert("from".into(), json!(at[..10]));
            let r: Repeat =
                serde_json::from_value(r).map_err(|e| anyhow!("invalid: repeat: {e}"))?;
            r.check()?;
            ensure!(
                times(&r, start, start.day + 4 * 366, 1)?.first() == Some(&start),
                "invalid: it starts on a day the repeat leaves out"
            );
            serde_json::to_string(&r)?
        }
    };
    ensure!(e.people.len() <= 200, "invalid: at most 200 people");
    let mut people: Vec<String> = vec![];
    for p in &e.people {
        let a = match s.account(p)? {
            Some(a) => a,
            None => s
                .account_by_handle(p.trim_start_matches('@'))?
                .with_context(|| format!("not found: nobody here is called {p}"))?,
        };
        ensure!(
            e.space.is_empty() || s.role(&e.space, &a.id)?.is_some(),
            "invalid: @{} isn't in that space",
            a.handle
        );
        if !people.contains(&a.id) {
            people.push(a.id);
        }
    }
    if let Some(p) = &e.post {
        in_space(s, p, &e.space)?;
    }
    Ok(Kept {
        title,
        location,
        notes,
        start,
        end,
        repeat,
        people: serde_json::to_string(&people)?,
    })
}

fn in_space(s: &Store, post: &str, space: &str) -> Result<()> {
    let sp: Option<String> = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
            r.get(0)
        })
        .optional()?;
    ensure!(
        sp.as_deref() == Some(space),
        "invalid: that post isn't in the space"
    );
    Ok(())
}

/// When a rule comes round, from `from` to the day `to`, on the wall clock.
/// The zone doesn't matter to that: it is worked out as if in UTC.
fn times(r: &Repeat, from: Civil, to: i64, max: usize) -> Result<Vec<Civil>> {
    let mut r = r.clone();
    r.time_zone = "UTC".into();
    let ms = |c: Civil| (c.day * 86_400 + c.secs) * 1000;
    let all = r.times(ms(from) - 1, (to + 1) * 86_400_000, max)?;
    Ok(all.into_iter().map(civil_utc).collect())
}

pub fn add(s: &Store, account: &str, e: NewEvent) -> Result<Value> {
    let id = new_id("ev");
    put(s, account, &id, &e, None)?;
    db::audit(s, account, "event_added", &id)?;
    Ok(json!({ "id": id }))
}

fn put(s: &Store, account: &str, id: &str, e: &NewEvent, origin: Option<&Value>) -> Result<()> {
    let k = checked(s, account, e)?;
    s.conn().execute(
        "INSERT INTO srv_cal_events(id, space, kind, title, start, end, tz, all_day, location, notes, created_by, updated_at, repeat, people, post, origin)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            id, e.space, e.kind, k.title, k.start.text(e.all_day), k.end.text(e.all_day), e.tz, e.all_day, k.location,
            k.notes, account, now_ms(), k.repeat, k.people, e.post, origin.map(Value::to_string)
        ],
    )?;
    Ok(())
}

/// An event brought from another tool by `account`, an integration in its
/// space, under an id of its own choice: kept once, nobody is told. `origin`
/// is `{url?, name?}`, whose it was and where it still is; `skips` are the
/// days (`YYYY-MM-DD`) a repeating one leaves out.
pub fn bring(
    s: &Store,
    account: &str,
    id: &str,
    e: &NewEvent,
    skips: &[String],
    origin: &Value,
) -> Result<bool> {
    let known: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_cal_events WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if known > 0 {
        return Ok(false);
    }
    put(s, account, id, e, Some(origin))?;
    s.conn().execute(
        "UPDATE srv_cal_events SET skips = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(skips)?],
    )?;
    Ok(true)
}

/// An event's id and, for one time of a repeating event, its day.
fn split_id(id: &str) -> (&str, Option<&str>) {
    match id.split_once('@') {
        Some((i, at)) => (i, at.get(..10)),
        None => (id, None),
    }
}

/// Whether the event repeats on that day.
fn skip(s: &Store, id: &str, day: &str) -> Result<()> {
    let (repeat, skips): (String, String) = s.conn().query_row(
        "SELECT repeat, skips FROM srv_cal_events WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let rule: Repeat = serde_json::from_str(&repeat).context("invalid: it doesn't repeat")?;
    let on = Civil::parse(day).context("invalid: day")?;
    ensure!(
        times(
            &rule,
            Civil {
                day: on.day,
                secs: 0
            },
            on.day,
            2
        )?
        .iter()
        .any(|t| t.day == on.day),
        "not found: it isn't on {day}"
    );
    let mut skips: Vec<String> = serde_json::from_str(&skips).unwrap_or_default();
    ensure!(
        !skips.iter().any(|d| d == day),
        "not found: it isn't on {day}"
    );
    skips.push(day.into());
    s.conn().execute(
        "UPDATE srv_cal_events SET skips = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, serde_json::to_string(&skips)?, now_ms()],
    )?;
    Ok(())
}

/// Changes an event: the whole of it, as for [`add`]. With `only`, one time
/// of a repeating event becomes an event of its own.
pub fn change(s: &Store, account: &str, id: &str, only: bool, e: &NewEvent) -> Result<Value> {
    let (id, day) = split_id(id);
    let space = may_change(s, account, id)?;
    ensure!(
        e.space == space,
        "invalid: an event stays in its space; add it there instead"
    );
    if only {
        let day = day.context("invalid: only goes with one time of a repeating event")?;
        ensure!(
            e.repeat.as_ref().is_none_or(Value::is_null),
            "invalid: one time of an event doesn't repeat"
        );
        let new = new_id("ev");
        put(s, account, &new, e, None)?;
        skip(s, id, day)?;
        db::audit(s, account, "event_changed", id)?;
        return Ok(json!({ "id": new }));
    }
    let own: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_cal_community WHERE event = ?1",
        [id],
        |r| r.get(0),
    )?;
    ensure!(
        own == 0,
        "invalid: an event people answer can't be changed; cancel it and make a new one"
    );
    let k = checked(s, account, e)?;
    s.conn().execute(
        "UPDATE srv_cal_events SET kind = ?2, title = ?3, start = ?4, end = ?5, tz = ?6, all_day = ?7, location = ?8,
                notes = ?9, updated_at = ?10, skips = iif(repeat = ?11, skips, '[]'), repeat = ?11, people = ?12,
                post = coalesce(?13, post)
         WHERE id = ?1",
        params![
            id, e.kind, k.title, k.start.text(e.all_day), k.end.text(e.all_day), e.tz, e.all_day, k.location, k.notes,
            now_ms(), k.repeat, k.people, e.post
        ],
    )?;
    db::audit(s, account, "event_changed", id)?;
    Ok(json!({ "id": id }))
}

pub fn delete(s: &Store, account: &str, id: &str, only: bool) -> Result<()> {
    let (id, day) = split_id(id);
    may_change(s, account, id)?;
    if only {
        let day = day.context("invalid: only goes with one time of a repeating event")?;
        skip(s, id, day)?;
        return db::audit(s, account, "event_changed", id);
    }
    s.conn()
        .execute("DELETE FROM srv_cal_events WHERE id = ?1", [id])?;
    community_forget(s, id)?;
    db::audit(s, account, "event_deleted", id)
}

/// The space of an event the account may change.
fn may_change(s: &Store, account: &str, id: &str) -> Result<String> {
    let (by, space): (String, String) = s
        .conn()
        .query_row(
            "SELECT created_by, space FROM srv_cal_events WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("not found: no event {id}"))?;
    let checker = !space.is_empty()
        && s.role(&space, account)?
            .is_some_and(|r| matches!(r.as_str(), "owner" | "admin" | "reviewer"));
    ensure!(
        by == account || checker || db::is_admin(s, account)?,
        "forbidden: only whoever added it, or a checker, can change it"
    );
    Ok(space)
}

/// Every time of an event that touches [lo, hi) as days: its row, or for a
/// repeating one a copy per time, with an id of its own.
fn spread(
    mut v: Value,
    rule: &str,
    skips: &str,
    recur: (&str, i64, i64),
    lo: i64,
    hi: i64,
) -> Vec<Value> {
    let text = |k: &str| Civil::parse(v[k].as_str().unwrap_or_default());
    let (Some(start), Some(end)) = (text("start"), text("end")) else {
        return vec![v];
    };
    let secs = |c: Civil| c.day * 86_400 + c.secs;
    let long = secs(end) - secs(start);
    let rule = serde_json::from_str::<Repeat>(rule).ok();
    let all: Vec<Civil> = match &rule {
        Some(r) => {
            let first = Civil {
                day: (lo - long / 86_400 - 1).max(start.day),
                secs: 0,
            };
            times(r, first, hi, 400).unwrap_or_default()
        }
        None if !recur.0.is_empty() => occurrences_of(recur.2, recur.0, recur.1)
            .into_iter()
            .map(civil_utc)
            .collect(),
        None => return vec![v],
    };
    if let Some(r) = &rule {
        v["repeat"] = json!(r);
    }
    let (id, all_day) = (v["id"].clone(), v["all_day"] == true);
    v["event"] = id.clone();
    let skips: Vec<String> = serde_json::from_str(skips).unwrap_or_default();
    all.into_iter()
        .filter_map(|t| {
            let at = t.text(false);
            let e = secs(t) + long;
            let e = Civil {
                day: e.div_euclid(86_400),
                secs: e.rem_euclid(86_400),
            };
            if t.day >= hi || e.day < lo || skips.iter().any(|d| *d == at[..10]) {
                return None;
            }
            let mut v = v.clone();
            v["id"] = json!(format!("{}@{}", id.as_str().unwrap_or_default(), &at[..16]));
            v["start"] = json!(t.text(all_day));
            v["end"] = json!(e.text(all_day));
            Some(v)
        })
        .collect()
}

/// Every event the account can see that touches the days [from, from + days).
pub fn list(
    s: &Store,
    srv: &Server,
    account: &str,
    from: i64,
    days: i64,
    space: Option<&str>,
) -> Result<Value> {
    let days = days.clamp(1, 366);
    let (lo, hi) = (
        Civil {
            day: from - 1,
            secs: 0,
        }
        .text(true),
        Civil {
            day: from + days + 1,
            secs: 0,
        }
        .text(true),
    );
    let mut out: Vec<Value> = Vec::new();
    let mut q = s.conn().prepare(
        "SELECT e.id, e.space, e.kind, e.title, e.start, e.end, e.tz, e.all_day, e.location, e.notes, e.created_by,
                e.repeat, e.skips, e.people, coalesce(e.post, c.post), e.origin, coalesce(c.recur, ''), coalesce(c.recur_count, 1),
                coalesce(c.start_ms, 0)
         FROM srv_cal_events e LEFT JOIN srv_cal_community c ON c.event = e.id
         WHERE e.start < ?2 AND (e.end >= ?1 OR e.repeat <> '' OR coalesce(c.recur, '') <> '') ORDER BY e.start",
    )?;
    let rows: Vec<Vec<Value>> = q
        .query_map(params![lo, hi], |r| {
            let mut v = json!({
                "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                "title": r.get::<_, String>(3)?, "start": r.get::<_, String>(4)?, "end": r.get::<_, String>(5)?,
                "tz": r.get::<_, String>(6)?, "all_day": r.get::<_, bool>(7)?, "location": r.get::<_, String>(8)?,
                "notes": r.get::<_, String>(9)?, "created_by": r.get::<_, String>(10)?, "source": "team",
            });
            let people: Vec<String> = serde_json::from_str(&r.get::<_, String>(13)?).unwrap_or_default();
            if !people.is_empty() {
                v["people"] = json!(people);
            }
            if let Some(p) = r.get::<_, Option<String>>(14)? {
                v["post"] = json!(p);
            }
            let brought = person_of(r.get(15)?);
            if !brought.is_null() {
                v["brought"] = brought;
            }
            let (rule, skips, recur): (String, String, String) = (r.get(11)?, r.get(12)?, r.get(16)?);
            Ok(spread(v, &rule, &skips, (&recur, r.get(17)?, r.get(18)?), from - 1, from + days + 1))
        })?
        .collect::<Result<_, _>>()?;
    out.extend(rows.into_iter().flatten());
    let mut q = s.conn().prepare(
        "SELECT c.uid, f.space, f.name, c.title, c.start, c.end, c.tz, c.all_day, c.location, f.id, f.private, f.person
         FROM srv_cal_cache c JOIN srv_cal_feeds f ON f.id = c.feed
         WHERE c.start < ?2 AND c.end >= ?1 AND (f.private = 0 OR f.created_by = ?3) ORDER BY c.start",
    )?;
    let rows: Vec<Value> = q
        .query_map(params![lo, hi, account], |r| {
            let mut v = json!({
                "id": format!("{}:{}:{}", r.get::<_, String>(9)?, r.get::<_, String>(0)?, r.get::<_, String>(4)?), "space": r.get::<_, String>(1)?,
                "kind": "event", "calendar": r.get::<_, String>(2)?, "title": r.get::<_, String>(3)?,
                "start": r.get::<_, String>(4)?, "end": r.get::<_, String>(5)?, "tz": r.get::<_, String>(6)?,
                "all_day": r.get::<_, bool>(7)?, "location": r.get::<_, String>(8)?, "source": "feed",
            });
            if r.get::<_, bool>(10)? {
                v["private"] = json!(true);
            }
            let subject = person_of(r.get(11)?);
            if !subject.is_null() {
                v["subject"] = subject;
            }
            Ok(v)
        })?
        .collect::<Result<_, _>>()?;
    out.extend(rows);
    // Bookings of rooms and vehicles (calendar.bookings).
    out.extend(crate::bookings::as_events(s, srv, account, &lo, &hi)?);
    let mut seen = Vec::new();
    for e in out {
        let sp = e["space"].as_str().unwrap_or("");
        if space.is_some_and(|want| want != sp) || !visible(s, account, sp)? {
            continue;
        }
        let mut e = e;
        if let Some(p) = e.get("people").and_then(Value::as_array).cloned() {
            e["mine"] = json!(p.iter().any(|x| x == account));
            let p: Vec<_> = p
                .iter()
                .filter_map(|x| s.person(x.as_str()?).ok())
                .collect();
            e["people"] = json!(p);
        }
        seen.push(e);
    }
    seen.sort_by(|a, b| a["start"].as_str().cmp(&b["start"].as_str()));
    Ok(json!(seen))
}

// MARK: Brought-in calendars

#[derive(Deserialize)]
pub struct NewFeed {
    #[serde(default)]
    pub space: String,
    pub name: String,
    /// "ics" (a link) or "caldav" (a collection URL).
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// Only the person who adds it sees it (feature `calendar.personal`):
    /// a teammate's or an outside person's published iCal link.
    #[serde(default)]
    pub private: bool,
    /// Whose or what calendar it is (feature `calendar.subjects`).
    #[serde(default)]
    pub subject: Option<Subject>,
}

/// What a calendar is of: a person, or a room, vehicle or other thing.
#[derive(Deserialize, serde::Serialize, Clone)]
pub struct Subject {
    /// `person`, `room`, `vehicle` or `other`.
    pub kind: String,
    pub name: String,
    /// The teammate it belongs to, when it is a person on this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

pub const SUBJECT_KINDS: [&str; 4] = ["person", "room", "vehicle", "other"];

fn person_of(j: Option<String>) -> Value {
    j.and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(Value::Null)
}

/// A server on this machine or the local network.
fn local_host(url: &reqwest::Url) -> bool {
    let Some(h) = url.host_str() else { return true };
    let h = h
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00
        }
        Err(_) => {
            h == "localhost"
                || h.ends_with(".local")
                || h.ends_with(".localhost")
                || !h.contains('.')
        }
    }
}

pub fn add_feed(s: &Store, account: &str, mut f: NewFeed) -> Result<String> {
    let admin = db::is_admin(s, account)?;
    let person = match &mut f.subject {
        Some(p) => {
            p.name = p.name.trim().to_string();
            ensure!(
                SUBJECT_KINDS.contains(&p.kind.as_str()),
                "invalid: subject.kind is person, room, vehicle or other"
            );
            ensure!(
                !p.name.is_empty() && p.name.len() <= 100,
                "invalid: subject.name of up to 100 characters"
            );
            if let Some(a) = &p.account {
                ensure!(
                    p.kind == "person",
                    "invalid: only a person's calendar names an account"
                );
                ensure!(s.account(a)?.is_some(), "not found: no account {a}");
            }
            Some(serde_json::to_string(p)?)
        }
        None => None,
    };
    if f.private {
        // Yours alone: no space, anyone may add one.
        ensure!(
            f.space.is_empty(),
            "invalid: a private calendar belongs to no space"
        );
    } else if f.space.is_empty() {
        ensure!(
            admin,
            "forbidden: only a server admin can add a calendar for everyone; pick a space"
        );
    } else {
        let role = s.role(&f.space, account)?;
        ensure!(
            admin || matches!(role.as_deref(), Some("owner" | "admin")),
            "forbidden: a space's Master Smiths add its calendars"
        );
    }
    ensure!(
        matches!(f.kind.as_str(), "ics" | "caldav"),
        "invalid: kind is ics or caldav"
    );
    let name = f.name.trim();
    ensure!(
        !name.is_empty() && name.len() <= 100,
        "invalid: a name of up to 100 characters"
    );
    let raw =
        f.url
            .trim()
            .replacen("webcal://", "https://", 1)
            .replacen("webcals://", "https://", 1);
    let url =
        reqwest::Url::parse(&raw).map_err(|_| anyhow!("invalid: that isn't a web address"))?;
    ensure!(
        matches!(url.scheme(), "https" | "http"),
        "invalid: use an https:// (or webcal://) address"
    );
    if local_host(&url) || url.scheme() == "http" {
        ensure!(
            admin,
            "forbidden: only a server admin can add a calendar on a local or unencrypted address"
        );
    }
    let id = new_id("cal");
    s.conn().execute(
        "INSERT INTO srv_cal_feeds(id, space, name, kind, url, username, secret, created_by, private, person) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![id, f.space, name, f.kind, url.as_str(), f.username, f.password, account, f.private, person],
    )?;
    db::audit(
        s,
        account,
        "calendar_added",
        &format!("{id} {}", url.host_str().unwrap_or("")),
    )?;
    Ok(id)
}

pub fn feeds(s: &Store, account: &str) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT id, space, name, kind, url, username, last_fetch, error, created_by, private, person FROM srv_cal_feeds
         WHERE private = 0 OR created_by = ?1 ORDER BY name",
    )?;
    let rows: Vec<(Value, String)> = q
        .query_map([account], |r| {
            let url: String = r.get(4)?;
            // Never hand back a secret link in full.
            let shown = reqwest::Url::parse(&url).map(|u| format!("{}://{}/…", u.scheme(), u.host_str().unwrap_or(""))).unwrap_or_default();
            let space: String = r.get(1)?;
            Ok((
                json!({"id": r.get::<_, String>(0)?, "space": space, "name": r.get::<_, String>(2)?, "kind": r.get::<_, String>(3)?,
                       "url": shown, "username": r.get::<_, String>(5)?, "last_fetch": r.get::<_, Option<i64>>(6)?,
                       "error": r.get::<_, Option<String>>(7)?, "created_by": r.get::<_, String>(8)?,
                       "private": r.get::<_, bool>(9)?, "subject": person_of(r.get(10)?)}),
                space,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (v, sp) in rows {
        if visible(s, account, &sp)? {
            out.push(v);
        }
    }
    Ok(json!(out))
}

pub fn remove_feed(s: &Store, account: &str, id: &str) -> Result<()> {
    let (space, by, _): (String, String, bool) = s
        .conn()
        .query_row(
            "SELECT space, created_by, private FROM srv_cal_feeds WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .filter(|(_, by, private)| !private || by == account)
        .ok_or_else(|| anyhow!("not found: no calendar {id}"))?;
    let manager =
        !space.is_empty() && matches!(s.role(&space, account)?.as_deref(), Some("owner" | "admin"));
    ensure!(
        by == account || manager || db::is_admin(s, account)?,
        "forbidden: a space's Master Smiths remove its calendars"
    );
    s.conn()
        .execute("DELETE FROM srv_cal_cache WHERE feed = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_cal_feeds WHERE id = ?1", [id])?;
    db::audit(s, account, "calendar_removed", id)
}

/// The largest calendar read.
const MAX_CALENDAR: usize = 32 * 1024 * 1024;

async fn fetch(
    lan: &crate::outbound::Lan,
    kind: &str,
    url: &str,
    user: &str,
    pass: &str,
) -> Result<Vec<Occurrence>> {
    let (from, to) = (today() - PAST_DAYS, today() + AHEAD_DAYS);
    // An address on this network was a server admin's (see `add_feed`);
    // that host is let through, whatever else it leads to isn't.
    let own;
    let lan = match reqwest::Url::parse(url) {
        Ok(u) if local_host(&u) => {
            own = crate::outbound::Lan::from_urls([], [url]);
            &own
        }
        _ => lan,
    };
    let limit = Duration::from_secs(60);
    let auth = (!user.is_empty()).then(|| {
        use base64::Engine;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        )
    });
    let texts: Vec<String> = if kind == "caldav" {
        let z = |d: i64| {
            format!(
                "{}T000000Z",
                Civil { day: d, secs: 0 }.text(true).replace('-', "")
            )
        };
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:prop><C:calendar-data><C:expand start="{0}" end="{1}"/></C:calendar-data></D:prop>
  <C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT">
    <C:time-range start="{0}" end="{1}"/>
  </C:comp-filter></C:comp-filter></C:filter>
</C:calendar-query>"#,
            z(from),
            z(to)
        );
        let mut rb = crate::outbound::client_for(url, lan, limit)
            .await?
            .request(reqwest::Method::from_bytes(b"REPORT")?, url)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body);
        if let Some(a) = &auth {
            rb = rb.header("authorization", a);
        }
        let r = rb.send().await?;
        let status = r.status();
        let text = crate::outbound::read_capped(r, MAX_CALENDAR).await?;
        let text = String::from_utf8_lossy(&text).into_owned();
        if !status.is_success() {
            bail!("the calendar server said {status}");
        }
        ical::caldav_bodies(&text)
    } else {
        let auth = auth.as_deref().map(|a| ("authorization", a));
        let r = crate::outbound::get_following(url, auth, lan, limit, 5).await?;
        let status = r.status();
        ensure!(status.is_success(), "the calendar link said {status}");
        let text = crate::outbound::read_capped(r, MAX_CALENDAR).await?;
        let text = String::from_utf8_lossy(&text).into_owned();
        ensure!(
            text.contains("BEGIN:VCALENDAR"),
            "that link isn't an iCalendar file"
        );
        vec![text]
    };
    let mut out = Vec::new();
    for t in texts {
        out.extend(ical::occurrences(&t, from, to));
    }
    out.truncate(20_000);
    Ok(out)
}

/// Brings every calendar up to date.
pub async fn refresh(srv: &Shared, only: Option<String>) {
    let list: Vec<(String, String, String, String, String)> = srv
        .with_store(|s| {
            let mut q = s
                .conn()
                .prepare("SELECT id, kind, url, username, secret FROM srv_cal_feeds")?;
            let v: Vec<(String, String, String, String, String)> = q
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            Ok(v)
        })
        .unwrap_or_default();
    let lan = srv
        .with_store(|s| Ok(crate::outbound::Lan::of(s)))
        .unwrap_or_default();
    for (id, kind, url, user, pass) in list {
        if only.as_ref().is_some_and(|o| *o != id) {
            continue;
        }
        let got = fetch(&lan, &kind, &url, &user, &pass).await;
        let _ = srv.with_store(|s| {
            let tx = s.conn().unchecked_transaction()?;
            match &got {
                Ok(evs) => {
                    tx.execute("DELETE FROM srv_cal_cache WHERE feed = ?1", [&id])?;
                    for e in evs {
                        tx.execute(
                            "INSERT OR IGNORE INTO srv_cal_cache(feed, uid, title, start, end, tz, all_day, location)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                            params![id, e.uid, e.title, e.start, e.end, e.tz, e.all_day, e.location],
                        )?;
                    }
                    tx.execute("UPDATE srv_cal_feeds SET last_fetch = ?2, error = NULL WHERE id = ?1", params![id, now_ms()])?;
                }
                Err(e) => {
                    tx.execute("UPDATE srv_cal_feeds SET error = ?2 WHERE id = ?1", params![id, format!("{e:#}")])?;
                }
            }
            tx.commit()?;
            Ok(())
        });
    }
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        loop {
            refresh(&srv, None).await;
            tokio::time::sleep(Duration::from_secs(15 * 60)).await;
        }
    });
}

// MARK: Subscribing from other apps

/// The account's private subscription link (made on first ask).
pub fn link(srv: &Server, s: &Store, account: &str) -> Result<String> {
    let k = format!("cal_token:{account}");
    let token = match s.meta_get(&k)? {
        Some(t) => t,
        None => {
            let t = db::random_token();
            s.meta_set(&k, &t)?;
            s.meta_set(&format!("cal_account:{t}"), account)?;
            t
        }
    };
    let base = srv.config.public_url.trim_end_matches('/');
    Ok(format!("{base}/v1/calendar.ics?key={token}"))
}

/// The team's events, as one iCalendar feed, for the link's owner.
pub fn feed_for(srv: &Server, s: &Store, token: &str) -> Result<String> {
    let account = s
        .meta_get(&format!("cal_account:{token}"))?
        .ok_or_else(|| anyhow!("not found"))?;
    crate::areas::need(s, &account, crate::areas::CALENDAR)?;
    let v = list(s, srv, &account, today() - PAST_DAYS, 366, None)?;
    let evs: Vec<(String, Occurrence, String)> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["source"] == "team")
        .map(|e| {
            let st = |k: &str| e[k].as_str().unwrap_or("").to_string();
            (
                st("kind"),
                Occurrence {
                    uid: st("id"),
                    title: st("title"),
                    start: st("start"),
                    end: st("end"),
                    tz: st("tz"),
                    all_day: e["all_day"].as_bool().unwrap_or(false),
                    location: st("location"),
                },
                st("notes"),
            )
        })
        .collect();
    Ok(ical::to_ics(
        &format!("{} (Blastfurnace)", srv.config.name),
        &evs,
    ))
}

// MARK: Community events with RSVP (feature `events.rsvp`)
//
// A community event is a team calendar event with a place to be (a voice
// room, a link or a place), a basic repeat, and RSVPs: interested or
// going. Answering schedules Bellows reminders before each of the next
// occurrences (at most 12); changing the answer to none cancels them.
// Times are milliseconds since 1970; the calendar row shows them in UTC.

pub const RSVP_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_cal_community(
    event TEXT PRIMARY KEY,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    location_kind TEXT NOT NULL,
    location TEXT NOT NULL DEFAULT '',
    recur TEXT NOT NULL DEFAULT '',
    recur_count INTEGER NOT NULL DEFAULT 1,
    remind_minutes INTEGER NOT NULL DEFAULT 15,
    post TEXT
);
CREATE TABLE IF NOT EXISTS srv_cal_rsvp(
    event TEXT NOT NULL,
    account TEXT NOT NULL,
    status TEXT NOT NULL,
    reminders TEXT NOT NULL DEFAULT '[]',
    at INTEGER NOT NULL,
    PRIMARY KEY(event, account)
);
"#;

pub const LOCATION_KINDS: [&str; 3] = ["voice", "url", "place"];
pub const RECURS: [&str; 4] = ["", "daily", "weekly", "monthly"];
/// Reminders are scheduled for at most this many occurrences ahead.
const REMIND_AHEAD: usize = 12;

#[derive(Deserialize)]
pub struct NewCommunityEvent {
    pub space: String,
    pub title: String,
    /// Milliseconds since 1970.
    pub start: i64,
    pub end: Option<i64>,
    /// voice (a voice room's id or name), url, or place.
    pub location_kind: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub notes: String,
    /// "", daily, weekly or monthly.
    #[serde(default)]
    pub recur: String,
    /// How many times in all (1 to 52).
    pub recur_count: Option<i64>,
    /// Minutes before each occurrence to remind who answered (0 to 10080).
    pub remind_minutes: Option<i64>,
    /// The post that announces it.
    pub post: Option<String>,
}

fn civil_utc(ms: i64) -> Civil {
    let day = ms.div_euclid(86_400_000);
    Civil {
        day,
        secs: ms.rem_euclid(86_400_000) / 1000,
    }
}

/// The start times of a repeating event, first one included.
pub fn occurrences_of(start: i64, recur: &str, count: i64) -> Vec<i64> {
    let n = count.clamp(1, 52) as usize;
    match recur {
        "daily" => (0..n).map(|i| start + i as i64 * 86_400_000).collect(),
        "weekly" => (0..n).map(|i| start + i as i64 * 7 * 86_400_000).collect(),
        "monthly" => {
            let c = civil_utc(start);
            let (y, m, d) = ical::civil_from_days(c.day);
            (0..n)
                .filter_map(|i| {
                    let mi = (m as i64 - 1) + i as i64;
                    let (yy, mm) = (y + mi.div_euclid(12), (mi.rem_euclid(12) + 1) as u32);
                    // Months without the day are skipped (a 31st, say).
                    let day = ical::days_from_civil(yy, mm, d);
                    let (_, back_m, _) = ical::civil_from_days(day);
                    (back_m == mm).then_some(day * 86_400_000 + c.secs * 1000)
                })
                .collect()
        }
        _ => vec![start],
    }
}

fn may_create_events(s: &Store, account: &str, space: &str) -> Result<bool> {
    crate::perms::can(s, account, space, "events.create")
}

pub fn community_add(s: &Store, account: &str, e: NewCommunityEvent) -> Result<Value> {
    ensure!(s.role(&e.space, account)?.is_some(), "not found");
    ensure!(
        may_create_events(s, account, &e.space)?,
        "forbidden: you can't schedule events in this space"
    );
    ensure!(
        LOCATION_KINDS.contains(&e.location_kind.as_str()),
        "invalid: location_kind is voice, url or place"
    );
    if e.location_kind == "url" {
        ensure!(
            e.location.starts_with("https://") || e.location.starts_with("http://"),
            "invalid: a url event's location is an http(s) link"
        );
        blastfurnace_proto::links::check_value(&e.location)?;
    }
    ensure!(
        RECURS.contains(&e.recur.as_str()),
        "invalid: recur is daily, weekly or monthly"
    );
    let end = e.end.unwrap_or(e.start + 3_600_000);
    ensure!(
        end >= e.start && end - e.start <= 14 * 86_400_000,
        "invalid: it ends before it starts, or lasts over two weeks"
    );
    let count = e
        .recur_count
        .unwrap_or(if e.recur.is_empty() { 1 } else { 4 });
    ensure!((1..=52).contains(&count), "invalid: recur_count is 1 to 52");
    let remind = e.remind_minutes.unwrap_or(15);
    ensure!(
        (0..=10_080).contains(&remind),
        "invalid: remind_minutes is 0 to 10080"
    );
    if let Some(p) = &e.post {
        let sp: Option<String> = s
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [p], |r| r.get(0))
            .optional()?;
        ensure!(
            sp.as_deref() == Some(e.space.as_str()),
            "invalid: that post isn't in the space"
        );
    }
    let where_ = match e.location_kind.as_str() {
        "voice" => format!("Voice: {}", e.location),
        _ => e.location.clone(),
    };
    let made = add(
        s,
        account,
        NewEvent {
            space: e.space.clone(),
            kind: "event".into(),
            title: e.title.clone(),
            start: civil_utc(e.start).text(false),
            end: Some(civil_utc(end).text(false)),
            tz: "UTC".into(),
            all_day: false,
            location: where_,
            notes: e.notes.clone(),
            post: e.post.clone(),
            ..Default::default()
        },
    )?;
    let id = made["id"].as_str().unwrap_or_default().to_string();
    s.conn().execute(
        "INSERT INTO srv_cal_community(event, start_ms, end_ms, location_kind, location, recur, recur_count, remind_minutes, post)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, e.start, end, e.location_kind, crate::guard::clean(s, &e.location)?, e.recur, count, remind, e.post],
    )?;
    community_get(s, account, &id)
}

/// Links the post that announces an event (its card's buttons RSVP).
pub fn community_set_post(s: &Store, account: &str, id: &str, post: &str) -> Result<Value> {
    let (by, space): (String, String) = s
        .conn()
        .query_row(
            "SELECT created_by, space FROM srv_cal_events WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(s.role(&space, account)?.is_some(), "not found");
    ensure!(
        by == account || crate::perms::can(s, account, &space, "manage.posts")?,
        "forbidden: only whoever scheduled it can"
    );
    let sp: Option<String> = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
            r.get(0)
        })
        .optional()?;
    ensure!(
        sp.as_deref() == Some(space.as_str()),
        "invalid: that post isn't in the space"
    );
    s.conn().execute(
        "UPDATE srv_cal_community SET post = ?2 WHERE event = ?1",
        params![id, post],
    )?;
    community_get(s, account, id)
}

/// A card for an event, with RSVP buttons, for an app to put on the post
/// that announces it.
pub fn event_card(
    title: &str,
    id: &str,
    when: i64,
    where_: &str,
    going: i64,
    interested: i64,
) -> Value {
    json!({
        "kind": "event",
        "title": title,
        "fields": [
            {"label": "When", "value": format!("{} UTC", civil_utc(when).text(false).replace('T', " "))},
            {"label": "Where", "value": where_},
            {"label": "Going", "value": going.to_string()},
            {"label": "Interested", "value": interested.to_string()},
        ],
        "actions": [
            {"id": "going", "label": "Going", "action": "event_rsvp", "params": {"event": id, "status": "going"}},
            {"id": "interested", "label": "Interested", "action": "event_rsvp", "params": {"event": id, "status": "interested"}},
            {"id": "not_going", "label": "Can't go", "action": "event_rsvp", "params": {"event": id, "status": "none"}},
        ],
    })
}

pub fn community_get(s: &Store, account: &str, id: &str) -> Result<Value> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, String, String, i64, i64, String, String, String, i64, i64, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT e.space, e.title, e.notes, e.created_by, c.start_ms, c.end_ms, c.location_kind, c.location,
                    c.recur, c.recur_count, c.remind_minutes, c.post
             FROM srv_cal_events e JOIN srv_cal_community c ON c.event = e.id WHERE e.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
                    r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                ))
            },
        )
        .optional()?;
    let (space, title, notes, by, start, end, lk, loc, recur, count, remind, post) =
        row.context("not found")?;
    ensure!(visible(s, account, &space)?, "not found");
    let mut st = s.conn().prepare(
        "SELECT account, status, reminders FROM srv_cal_rsvp WHERE event = ?1 ORDER BY at",
    )?;
    let rows: Vec<(String, String, String)> = st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let (mut going, mut interested) = (vec![], vec![]);
    let mut mine = json!({"status": "none", "reminders": []});
    for (who, st, rem) in rows {
        if who == account {
            mine = json!({"status": st, "reminders": serde_json::from_str::<Value>(&rem).unwrap_or(json!([]))});
        }
        match st.as_str() {
            "going" => going.push(who),
            "interested" => interested.push(who),
            _ => {}
        }
    }
    let now = now_ms();
    let occ = occurrences_of(start, &recur, count);
    let next = occ.iter().copied().find(|t| *t + (end - start) > now);
    let where_ = match lk.as_str() {
        "voice" => format!("Voice: {loc}"),
        _ => loc.clone(),
    };
    Ok(json!({
        "id": id, "space": space, "title": title, "notes": notes, "created_by": by,
        "start": start, "end": end, "location_kind": lk, "location": loc,
        "recur": recur, "recur_count": count, "remind_minutes": remind, "post": post,
        "occurrences": occ, "next": next,
        "going": going, "interested": interested, "me": mine,
        "card": event_card(&title, id, next.unwrap_or(start), &where_, going.len() as i64, interested.len() as i64),
    }))
}

/// Upcoming community events the account can see (in one space, if given).
pub fn community_list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let ids: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT e.id, e.space FROM srv_cal_events e JOIN srv_cal_community c ON c.event = e.id ORDER BY c.start_ms",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, sp) in ids {
        if space.is_some_and(|w| w != sp) || !visible(s, account, &sp)? {
            continue;
        }
        let v = community_get(s, account, &id)?;
        if !v["next"].is_null() {
            out.push(v);
        }
    }
    Ok(json!(out))
}

fn cancel_reminders(s: &Store, list: &str) -> Result<()> {
    let ids: Vec<String> = serde_json::from_str(list).unwrap_or_default();
    for r in ids {
        s.conn().execute(
            "UPDATE srv_reminders SET status = 'cancelled' WHERE id = ?1 AND status = 'active'",
            [r],
        )?;
    }
    Ok(())
}

/// Answers an event: going, interested, or none (which takes the answer
/// back). Reminders go to who answered, before each coming occurrence.
pub fn rsvp(s: &Store, account: &str, id: &str, status: &str) -> Result<Value> {
    ensure!(
        matches!(status, "going" | "interested" | "none"),
        "invalid: status is going, interested or none"
    );
    let ev = community_get(s, account, id)?;
    let space = ev["space"].as_str().unwrap_or_default().to_string();
    ensure!(
        s.role(&space, account)?.is_some(),
        "forbidden: only the space's members can answer"
    );
    if let Some(old) = s
        .conn()
        .query_row(
            "SELECT reminders FROM srv_cal_rsvp WHERE event = ?1 AND account = ?2",
            params![id, account],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        cancel_reminders(s, &old)?;
    }
    if status == "none" {
        s.conn().execute(
            "DELETE FROM srv_cal_rsvp WHERE event = ?1 AND account = ?2",
            params![id, account],
        )?;
        return community_get(s, account, id);
    }
    let now = now_ms();
    let remind = ev["remind_minutes"].as_i64().unwrap_or(15) * 60_000;
    let post = ev["post"].as_str().map(str::to_string);
    let title = ev["title"].as_str().unwrap_or("An event");
    let mut made = vec![];
    for t in ev["occurrences"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_i64)
        .filter(|t| t - remind > now + 60_000)
        .take(REMIND_AHEAD)
    {
        let text = format!(
            "{} starts at {} UTC",
            blastfurnace_proto::text::preview(title, 200),
            civil_utc(t).text(false).replace('T', " ")
        );
        let r = crate::bellows::remind(
            s,
            account,
            post.as_deref(),
            None,
            None,
            "at",
            t - remind,
            None,
            &text,
            None,
            None,
        )?;
        if let Some(rid) = r["id"].as_str() {
            made.push(rid.to_string());
        }
    }
    s.conn().execute(
        "INSERT INTO srv_cal_rsvp(event, account, status, reminders, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(event, account) DO UPDATE SET status = excluded.status, reminders = excluded.reminders, at = excluded.at",
        params![id, account, status, serde_json::to_string(&made)?, now],
    )?;
    community_get(s, account, id)
}

fn community_forget(s: &Store, id: &str) -> Result<()> {
    let lists: Vec<String> = s
        .conn()
        .prepare("SELECT reminders FROM srv_cal_rsvp WHERE event = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for l in lists {
        cancel_reminders(s, &l)?;
    }
    s.conn()
        .execute("DELETE FROM srv_cal_rsvp WHERE event = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_cal_community WHERE event = ?1", [id])?;
    Ok(())
}

mod community_routes {
    use super::*;
    use crate::{auth, blocking, ApiResult, Shared};
    use axum::extract::{Path, Query, State};
    use axum::http::HeaderMap;
    use axum::routing::{get, post};
    use axum::{Json, Router};

    #[derive(Deserialize)]
    struct SpaceQ {
        space: Option<String>,
    }

    #[derive(Deserialize)]
    struct PostReq {
        post: String,
    }

    #[derive(Deserialize)]
    struct RsvpReq {
        status: String,
    }

    async fn list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
        let a = auth(&srv, &h).await?;
        Ok(Json(
            blocking(move || srv.with_store(|s| community_list(s, &a.account, q.space.as_deref())))
                .await?,
        ))
    }

    async fn create(
        State(srv): State<Shared>,
        h: HeaderMap,
        Json(e): Json<NewCommunityEvent>,
    ) -> ApiResult {
        let a = auth(&srv, &h).await?;
        Ok(Json(
            blocking(move || srv.with_store(|s| community_add(s, &a.account, e))).await?,
        ))
    }

    async fn one(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
        let a = auth(&srv, &h).await?;
        Ok(Json(
            blocking(move || srv.with_store(|s| community_get(s, &a.account, &id))).await?,
        ))
    }

    async fn set_post(
        State(srv): State<Shared>,
        h: HeaderMap,
        Path(id): Path<String>,
        Json(b): Json<PostReq>,
    ) -> ApiResult {
        let a = auth(&srv, &h).await?;
        Ok(Json(
            blocking(move || srv.with_store(|s| community_set_post(s, &a.account, &id, &b.post)))
                .await?,
        ))
    }

    async fn answer(
        State(srv): State<Shared>,
        h: HeaderMap,
        Path(id): Path<String>,
        Json(b): Json<RsvpReq>,
    ) -> ApiResult {
        let a = auth(&srv, &h).await?;
        Ok(Json(
            blocking(move || srv.with_store(|s| rsvp(s, &a.account, &id, &b.status))).await?,
        ))
    }

    pub fn routes() -> Router<Shared> {
        Router::new()
            .route("/v1/calendar/community", get(list).post(create))
            .route("/v1/calendar/community/{id}", get(one).put(set_post))
            .route("/v1/calendar/community/{id}/rsvp", post(answer))
    }
}

pub use community_routes::routes as community_routes;
