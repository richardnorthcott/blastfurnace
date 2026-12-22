// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rooms, vehicles and other things people book (`calendar.resources`),
//! bookings of them that never overlap (`calendar.bookings`), and finding
//! times when people and a room are free (`calendar.free`).
//!
//! A resource may have its own iCal link elsewhere (a room's calendar in
//! Google or Outlook): it is brought in as a calendar of the resource, and
//! a booking that overlaps one of its events, or another booking, is
//! refused. Bookings go back out in the resource's own iCal link.
//!
//! Busy times of a person come from calendars of theirs this server sees:
//! team calendars whose subject names their account, private calendars of
//! theirs only for whoever added them, and their bookings. Someone with no
//! calendar at all is answered as unknown, never as free.

use crate::calendar::{self, NewFeed, Subject};
use crate::{auth, blocking, db, library, ApiError, ApiResult, Shared};
use anyhow::{anyhow, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use blastfurnace_engine::ical::{self, Civil, Occurrence};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_cal_resources(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    location TEXT NOT NULL DEFAULT '',
    capacity INTEGER,
    feed TEXT,
    ics_key TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_cal_bookings(
    id TEXT PRIMARY KEY,
    resource TEXT NOT NULL,
    space TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    start TEXT NOT NULL,
    end TEXT NOT NULL,
    tz TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    people TEXT NOT NULL DEFAULT '[]',
    post TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_cal_bookings_resource ON srv_cal_bookings(resource, start_ms);
"#;

pub const KINDS: [&str; 3] = ["room", "vehicle", "other"];

/// A wall-clock time in a zone, as milliseconds since 1970 (UTC). An
/// unknown or empty zone is UTC.
pub fn utc_ms(c: Civil, tz: &str) -> i64 {
    let (y, m, d) = ical::civil_from_days(c.day);
    let local = c.day * 86_400_000 + c.secs * 1000;
    let Ok(zone) = jiff::tz::TimeZone::get(if tz.is_empty() { "UTC" } else { tz }) else {
        return local;
    };
    let dt = jiff::civil::DateTime::new(
        y as i16,
        m as i8,
        d as i8,
        (c.secs / 3600) as i8,
        (c.secs / 60 % 60) as i8,
        (c.secs % 60) as i8,
        0,
    );
    match dt.and_then(|dt| zone.to_ambiguous_timestamp(dt).compatible()) {
        Ok(ts) => ts.as_millisecond(),
        Err(_) => local,
    }
}

/// The wall-clock time of `ms` in a zone.
fn civil_in(ms: i64, tz: &str) -> Civil {
    let utc = Civil {
        day: ms.div_euclid(86_400_000),
        secs: ms.rem_euclid(86_400_000) / 1000,
    };
    let Ok(zone) = jiff::tz::TimeZone::get(if tz.is_empty() { "UTC" } else { tz }) else {
        return utc;
    };
    let Ok(ts) = jiff::Timestamp::from_millisecond(ms) else {
        return utc;
    };
    let off = zone.to_offset(ts).seconds() as i64;
    let local = ms + off * 1000;
    Civil {
        day: local.div_euclid(86_400_000),
        secs: local.rem_euclid(86_400_000) / 1000,
    }
}

fn check_tz(tz: &str) -> Result<()> {
    ensure!(
        tz.is_empty() || jiff::tz::TimeZone::get(tz).is_ok(),
        "invalid: unknown time zone {tz}"
    );
    Ok(())
}

fn visible(s: &Store, account: &str, space: &str) -> Result<bool> {
    Ok(space.is_empty() || library::member(s, space, account)? || db::is_admin(s, account)?)
}

fn manages(s: &Store, account: &str, space: &str) -> Result<bool> {
    if db::is_admin(s, account)? {
        return Ok(true);
    }
    Ok(!space.is_empty() && matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin")))
}

/// An event that is in the way.
#[derive(Clone, Debug)]
struct Busy {
    start: i64,
    end: i64,
    title: String,
}

/// Events of one brought-in calendar between `from` and `to` (ms).
fn feed_busy(s: &Store, feed: &str, from: i64, to: i64) -> Result<Vec<Busy>> {
    let mut q = s
        .conn()
        .prepare("SELECT title, start, end, tz, all_day FROM srv_cal_cache WHERE feed = ?1")?;
    let rows: Vec<(String, String, String, String, bool)> = q
        .query_map([feed], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (title, a, b, tz, _all_day) in rows {
        let (Some(a), Some(b)) = (Civil::parse(&a), Civil::parse(&b)) else {
            continue;
        };
        let (a, b) = (utc_ms(a, &tz), utc_ms(b, &tz));
        if a < to && b > from {
            out.push(Busy {
                start: a,
                end: b,
                title,
            });
        }
    }
    Ok(out)
}

fn bookings_busy(s: &Store, resource: &str, from: i64, to: i64) -> Result<Vec<Busy>> {
    let mut q = s.conn().prepare(
        "SELECT title, start_ms, end_ms FROM srv_cal_bookings WHERE resource = ?1 AND start_ms < ?3 AND end_ms > ?2",
    )?;
    let v = q
        .query_map(params![resource, from, to], |r| {
            Ok(Busy {
                title: r.get(0)?,
                start: r.get(1)?,
                end: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn resource_busy(s: &Store, id: &str, feed: Option<&str>, from: i64, to: i64) -> Result<Vec<Busy>> {
    let mut v = bookings_busy(s, id, from, to)?;
    if let Some(f) = feed {
        v.extend(feed_busy(s, f, from, to)?);
    }
    Ok(v)
}

/// Busy times of `person` as `viewer` may know them, or `None` when no
/// calendar of theirs is known to the viewer.
fn person_busy(
    s: &Store,
    viewer: &str,
    person: &str,
    from: i64,
    to: i64,
) -> Result<Option<Vec<Busy>>> {
    let mut q = s.conn().prepare(
        "SELECT id, space, private, created_by, person FROM srv_cal_feeds WHERE person IS NOT NULL",
    )?;
    let feeds: Vec<(String, String, bool, String, String)> = q
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut known = false;
    let mut out = vec![];
    for (id, space, private, by, subject) in feeds {
        let Ok(sub) = serde_json::from_str::<Subject>(&subject) else {
            continue;
        };
        if sub.kind != "person" || sub.account.as_deref() != Some(person) {
            continue;
        }
        // A private calendar counts only for whoever added it.
        if private && by != viewer {
            continue;
        }
        if !private && !visible(s, viewer, &space)? {
            continue;
        }
        known = true;
        out.extend(feed_busy(s, &id, from, to)?);
    }
    // Their bookings: things they booked, or were booked for.
    let mut q = s.conn().prepare(
        "SELECT title, start_ms, end_ms, created_by, people FROM srv_cal_bookings WHERE start_ms < ?2 AND end_ms > ?1",
    )?;
    let rows: Vec<(String, i64, i64, String, String)> = q
        .query_map(params![from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (title, a, b, by, people) in rows {
        let people: Vec<String> = serde_json::from_str(&people).unwrap_or_default();
        if by == person || people.iter().any(|p| p == person) {
            out.push(Busy {
                start: a,
                end: b,
                title,
            });
        }
    }
    Ok(known.then_some(out))
}

// MARK: resources

#[derive(Deserialize)]
pub struct ResourceSet {
    pub id: Option<String>,
    #[serde(default)]
    pub space: String,
    pub kind: Option<String>,
    pub name: Option<String>,
    pub location: Option<String>,
    pub capacity: Option<i64>,
    /// Its iCal link elsewhere, if it has one; `""` takes it off.
    pub url: Option<String>,
}

fn resource_json(s: &Store, srv: &crate::Server, r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let _ = s;
    let id: String = r.get(0)?;
    let key: String = r.get(7)?;
    let base = srv.config.public_url.trim_end_matches('/');
    Ok(json!({
        "id": id, "space": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "name": r.get::<_, String>(3)?,
        "location": r.get::<_, String>(4)?, "capacity": r.get::<_, Option<i64>>(5)?, "feed": r.get::<_, Option<String>>(6)?,
        "bookable": true, "ics_url": format!("{base}/v1/calendar/resources/{id}/ics?key={key}"),
    }))
}

const RESOURCE_COLS: &str = "id, space, kind, name, location, capacity, feed, ics_key";

pub fn resources(
    s: &Store,
    srv: &crate::Server,
    account: &str,
    space: Option<&str>,
) -> Result<Value> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {RESOURCE_COLS} FROM srv_cal_resources ORDER BY kind, name"
    ))?;
    let rows: Vec<Value> = q
        .query_map([], |r| resource_json(s, srv, r))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for v in rows {
        let sp = v["space"].as_str().unwrap_or("");
        if space.is_some_and(|w| w != sp) || !visible(s, account, sp)? {
            continue;
        }
        out.push(v);
    }
    Ok(json!(out))
}

fn resource(s: &Store, srv: &crate::Server, id: &str) -> Result<Value> {
    s.conn()
        .query_row(
            &format!("SELECT {RESOURCE_COLS} FROM srv_cal_resources WHERE id = ?1"),
            [id],
            |r| resource_json(s, srv, r),
        )
        .optional()?
        .ok_or_else(|| anyhow!("not found: no resource {id}"))
}

/// Makes a resource or changes one; with `url`, brings in its calendar.
/// Answers the resource and, for a new calendar, its feed id to fetch.
pub fn resource_set(
    s: &Store,
    srv: &crate::Server,
    account: &str,
    r: ResourceSet,
) -> Result<(Value, Option<String>)> {
    let existing = match &r.id {
        Some(id) => Some(resource(s, srv, id)?),
        None => None,
    };
    let space = existing
        .as_ref()
        .map(|e| e["space"].as_str().unwrap_or("").to_string())
        .unwrap_or(r.space.clone());
    ensure!(
        manages(s, account, &space)?,
        "forbidden: a space's admins (or a server admin, for everyone's) set up rooms and vehicles"
    );
    let kind = r
        .kind
        .clone()
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e["kind"].as_str().map(str::to_string))
        })
        .context("invalid: kind is room, vehicle or other")?;
    ensure!(
        KINDS.contains(&kind.as_str()),
        "invalid: kind is room, vehicle or other"
    );
    let name = r
        .name
        .clone()
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e["name"].as_str().map(str::to_string))
        })
        .context("invalid: name is required")?;
    let name = name.trim().to_string();
    ensure!(
        !name.is_empty() && name.chars().count() <= 100,
        "invalid: a name of up to 100 characters"
    );
    let location = r
        .location
        .clone()
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e["location"].as_str().map(str::to_string))
        })
        .unwrap_or_default();
    ensure!(location.len() <= 500, "invalid: location too long");
    let capacity = r
        .capacity
        .or_else(|| existing.as_ref().and_then(|e| e["capacity"].as_i64()));
    ensure!(
        capacity.is_none_or(|c| (1..=100_000).contains(&c)),
        "invalid: capacity"
    );
    let id = r.id.clone().unwrap_or_else(|| new_id("rs"));
    let mut feed = existing
        .as_ref()
        .and_then(|e| e["feed"].as_str().map(str::to_string));
    let mut fetch = None;
    if let Some(url) = &r.url {
        if let Some(old) = feed.take() {
            let _ = calendar::remove_feed(s, account, &old);
        }
        if !url.trim().is_empty() {
            let f = calendar::add_feed(
                s,
                account,
                NewFeed {
                    space: space.clone(),
                    name: name.clone(),
                    kind: "ics".into(),
                    url: url.clone(),
                    username: String::new(),
                    password: String::new(),
                    private: false,
                    subject: Some(Subject {
                        kind: kind.clone(),
                        name: name.clone(),
                        account: None,
                    }),
                },
            )?;
            fetch = Some(f.clone());
            feed = Some(f);
        }
    }
    if existing.is_some() {
        s.conn().execute(
            "UPDATE srv_cal_resources SET kind = ?2, name = ?3, location = ?4, capacity = ?5, feed = ?6 WHERE id = ?1",
            params![id, kind, name, location, capacity, feed],
        )?;
    } else {
        s.conn().execute(
            "INSERT INTO srv_cal_resources(id, space, kind, name, location, capacity, feed, ics_key, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![id, space, kind, name, location, capacity, feed, db::random_token(), account, now_ms()],
        )?;
    }
    db::audit(s, account, "resource_set", &id)?;
    Ok((resource(s, srv, &id)?, fetch))
}

pub fn resource_remove(s: &Store, srv: &crate::Server, account: &str, id: &str) -> Result<()> {
    let r = resource(s, srv, id)?;
    ensure!(
        manages(s, account, r["space"].as_str().unwrap_or(""))?,
        "forbidden: a space's admins remove its rooms and vehicles"
    );
    if let Some(f) = r["feed"].as_str() {
        let _ = calendar::remove_feed(s, account, f);
    }
    s.conn()
        .execute("DELETE FROM srv_cal_bookings WHERE resource = ?1", [id])?;
    s.conn()
        .execute("DELETE FROM srv_cal_resources WHERE id = ?1", [id])?;
    db::audit(s, account, "resource_removed", id)
}

// MARK: bookings

#[derive(Deserialize)]
pub struct NewBooking {
    pub resource: String,
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub tz: String,
    pub title: String,
    #[serde(default)]
    pub space: String,
    #[serde(default)]
    pub people: Vec<String>,
    pub post: Option<String>,
}

/// Books a resource. `Err` for a refusal; `Ok(Err(clash))` when it is taken.
pub fn book(
    s: &Store,
    srv: &crate::Server,
    account: &str,
    b: NewBooking,
) -> Result<std::result::Result<Value, Value>> {
    let r = resource(s, srv, &b.resource)?;
    let rspace = r["space"].as_str().unwrap_or("").to_string();
    ensure!(
        visible(s, account, &rspace)?,
        "not found: no resource {}",
        b.resource
    );
    check_tz(&b.tz)?;
    let title = crate::guard::clean(s, &b.title)?;
    let title = title.trim().to_string();
    ensure!(
        !title.is_empty() && title.chars().count() <= 200,
        "invalid: a title of up to 200 characters"
    );
    let start = Civil::parse(&b.start).context("invalid: start, as 2026-12-14T09:00")?;
    let end = Civil::parse(&b.end).context("invalid: end, as 2026-12-14T10:00")?;
    let (a, z) = (utc_ms(start, &b.tz), utc_ms(end, &b.tz));
    ensure!(z > a, "invalid: it ends before it starts");
    ensure!(z - a <= 31 * 86_400_000, "invalid: at most 31 days");
    if !b.space.is_empty() {
        ensure!(
            library::member(s, &b.space, account)?,
            "forbidden: you're not in that space"
        );
    }
    ensure!(b.people.len() <= 100, "invalid: at most 100 people");
    for p in &b.people {
        ensure!(s.account(p)?.is_some(), "not found: no account {p}");
    }
    let tx = s.conn().unchecked_transaction()?;
    let mut clash = resource_busy(s, &b.resource, r["feed"].as_str(), a, z)?;
    clash.sort_by_key(|c| c.start);
    if let Some(c) = clash.first() {
        let tz = if b.tz.is_empty() {
            "UTC"
        } else {
            b.tz.as_str()
        };
        return Ok(Err(json!({
            "start": civil_in(c.start, tz).text(false), "end": civil_in(c.end, tz).text(false), "tz": tz, "title": c.title,
        })));
    }
    let id = new_id("bk");
    s.conn().execute(
        "INSERT INTO srv_cal_bookings(id, resource, space, title, start, end, tz, start_ms, end_ms, people, post, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![id, b.resource, b.space, title, start.text(false), end.text(false), b.tz, a, z,
                serde_json::to_string(&b.people)?, b.post, account, now_ms()],
    )?;
    db::audit(s, account, "booked", &format!("{id} {}", b.resource))?;
    tx.commit()?;
    Ok(Ok(booking(s, &id)?))
}

fn booking_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?, "resource": r.get::<_, String>(1)?, "space": r.get::<_, String>(2)?,
        "title": r.get::<_, String>(3)?, "start": r.get::<_, String>(4)?, "end": r.get::<_, String>(5)?,
        "tz": r.get::<_, String>(6)?,
        "people": serde_json::from_str::<Value>(&r.get::<_, String>(7)?).unwrap_or(json!([])),
        "post": r.get::<_, Option<String>>(8)?, "created_by": r.get::<_, String>(9)?,
    }))
}

const BOOKING_COLS: &str = "id, resource, space, title, start, end, tz, people, post, created_by";

fn booking(s: &Store, id: &str) -> Result<Value> {
    s.conn()
        .query_row(
            &format!("SELECT {BOOKING_COLS} FROM srv_cal_bookings WHERE id = ?1"),
            [id],
            booking_json,
        )
        .optional()?
        .ok_or_else(|| anyhow!("not found: no booking {id}"))
}

pub fn cancel(s: &Store, srv: &crate::Server, account: &str, id: &str) -> Result<()> {
    let b = booking(s, id)?;
    let r = resource(s, srv, b["resource"].as_str().unwrap_or(""))?;
    ensure!(
        b["created_by"] == account || manages(s, account, r["space"].as_str().unwrap_or(""))?,
        "forbidden: whoever booked it, or the space's admins, cancel a booking"
    );
    s.conn()
        .execute("DELETE FROM srv_cal_bookings WHERE id = ?1", [id])?;
    db::audit(s, account, "booking_cancelled", id)
}

/// Bookings the account can see, of one resource or all, between two
/// times (ms).
pub fn bookings(
    s: &Store,
    srv: &crate::Server,
    account: &str,
    resource_id: Option<&str>,
    from: i64,
    to: i64,
) -> Result<Value> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {BOOKING_COLS} FROM srv_cal_bookings WHERE start_ms < ?2 AND end_ms > ?1 ORDER BY start_ms"
    ))?;
    let rows: Vec<Value> = q
        .query_map(params![from, to], booking_json)?
        .collect::<rusqlite::Result<_>>()?;
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut out = vec![];
    for b in rows {
        let rid = b["resource"].as_str().unwrap_or("").to_string();
        if resource_id.is_some_and(|w| w != rid) {
            continue;
        }
        let ok = match seen.get(&rid) {
            Some(v) => *v,
            None => {
                let v = match resource(s, srv, &rid) {
                    Ok(r) => visible(s, account, r["space"].as_str().unwrap_or(""))?,
                    Err(_) => false,
                };
                seen.insert(rid.clone(), v);
                v
            }
        };
        if ok {
            out.push(b);
        }
    }
    Ok(json!(out))
}

/// Bookings as events of `/v1/calendar` (wall-clock text, like the rest).
pub fn as_events(
    s: &Store,
    srv: &crate::Server,
    account: &str,
    lo: &str,
    hi: &str,
) -> Result<Vec<Value>> {
    let (Some(a), Some(z)) = (Civil::parse(lo), Civil::parse(hi)) else {
        return Ok(vec![]);
    };
    // A day either side covers every zone.
    let (a, z) = (utc_ms(a, "UTC") - 86_400_000, utc_ms(z, "UTC") + 86_400_000);
    let list = bookings(s, srv, account, None, a, z)?;
    let mut names: HashMap<String, Value> = HashMap::new();
    let mut out = vec![];
    for b in list.as_array().into_iter().flatten() {
        let rid = b["resource"].as_str().unwrap_or("").to_string();
        let r = match names.get(&rid) {
            Some(r) => r.clone(),
            None => {
                let r = resource(s, srv, &rid)?;
                names.insert(rid.clone(), r.clone());
                r
            }
        };
        out.push(json!({
            "id": b["id"], "space": b["space"], "kind": "booking", "title": b["title"],
            "start": b["start"], "end": b["end"], "tz": b["tz"], "all_day": false,
            "location": r["location"], "source": "booking", "booking": b["id"],
            "resource": {"id": rid, "kind": r["kind"], "name": r["name"]},
            "people": b["people"], "created_by": b["created_by"],
        }));
    }
    Ok(out)
}

/// A resource's bookings as an iCal feed, for its key.
pub fn ics(s: &Store, srv: &crate::Server, id: &str, key: &str) -> Result<String> {
    let r = resource(s, srv, id)?;
    let want: String = s.conn().query_row(
        "SELECT ics_key FROM srv_cal_resources WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    ensure!(
        !key.is_empty()
            && bool::from(subtle::ConstantTimeEq::ct_eq(
                key.as_bytes(),
                want.as_bytes()
            )),
        "not found: no such calendar"
    );
    let mut q = s.conn().prepare(
        "SELECT id, title, start, end, tz FROM srv_cal_bookings WHERE resource = ?1 AND end_ms > ?2 ORDER BY start_ms",
    )?;
    let evs: Vec<(String, Occurrence, String)> = q
        .query_map(params![id, now_ms() - 31 * 86_400_000], |row| {
            let uid: String = row.get(0)?;
            Ok((
                uid.clone(),
                Occurrence {
                    uid,
                    title: row.get(1)?,
                    start: row.get(2)?,
                    end: row.get(3)?,
                    tz: row.get(4)?,
                    all_day: false,
                    location: r["location"].as_str().unwrap_or("").to_string(),
                },
                String::new(),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ical::to_ics(r["name"].as_str().unwrap_or("Bookings"), &evs))
}

// MARK: free times

#[derive(Deserialize)]
pub struct Hours {
    #[serde(default = "nine")]
    pub start: String,
    #[serde(default = "six")]
    pub end: String,
    #[serde(default)]
    pub tz: String,
    #[serde(default)]
    pub weekdays: Option<Vec<i64>>,
}

fn nine() -> String {
    "09:00".into()
}
fn six() -> String {
    "18:00".into()
}

#[derive(Deserialize)]
pub struct FreeAsk {
    #[serde(default)]
    pub people: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
    pub from: String,
    pub to: String,
    pub minutes: i64,
    pub hours: Option<Hours>,
}

fn hm(s: &str) -> Result<i64> {
    let (h, m) = s.split_once(':').context("invalid: hours as 09:00")?;
    let (h, m): (i64, i64) = (h.parse()?, m.parse()?);
    ensure!(
        (0..=24).contains(&h) && (0..60).contains(&m),
        "invalid: hours as 09:00"
    );
    Ok(h * 3600 + m * 60)
}

/// Times of `minutes` when every person is free and, if resources were
/// named, at least one of them is.
pub fn free(s: &Store, srv: &crate::Server, viewer: &str, a: FreeAsk) -> Result<Value> {
    ensure!(
        (5..=1440).contains(&a.minutes),
        "invalid: minutes from 5 to 1440"
    );
    ensure!(
        a.people.len() <= 50 && a.resources.len() <= 20,
        "invalid: at most 50 people and 20 resources"
    );
    let hours = a.hours.unwrap_or(Hours {
        start: nine(),
        end: six(),
        tz: String::new(),
        weekdays: None,
    });
    check_tz(&hours.tz)?;
    let tz = hours.tz.as_str();
    let (h0, h1) = (hm(&hours.start)?, hm(&hours.end)?);
    ensure!(h1 > h0, "invalid: the working day ends before it starts");
    let from = Civil::parse(&a.from).context("invalid: from, as 2026-12-14")?;
    let to = Civil::parse(&a.to).context("invalid: to, as 2026-12-18")?;
    ensure!(
        to.day >= from.day && to.day - from.day <= 31,
        "invalid: at most 31 days"
    );
    let (lo, hi) = (
        utc_ms(
            Civil {
                day: from.day,
                secs: 0,
            },
            tz,
        ),
        utc_ms(
            Civil {
                day: to.day + 1,
                secs: 0,
            },
            tz,
        ),
    );
    let mut busy: Vec<Busy> = vec![];
    let mut unknown = vec![];
    for p in &a.people {
        let acct = s
            .account(p)?
            .with_context(|| format!("not found: no account {p}"))?;
        match person_busy(s, viewer, p, lo, hi)? {
            Some(b) => busy.extend(b),
            None => unknown.push(json!({"id": p, "handle": acct.handle, "name": acct.name})),
        }
    }
    let mut rbusy: Vec<(String, Vec<Busy>)> = vec![];
    for id in &a.resources {
        let r = resource(s, srv, id)?;
        ensure!(
            visible(s, viewer, r["space"].as_str().unwrap_or(""))?,
            "not found: no resource {id}"
        );
        rbusy.push((
            id.clone(),
            resource_busy(s, id, r["feed"].as_str(), lo, hi)?,
        ));
    }
    let overlaps = |list: &[Busy], a: i64, z: i64| list.iter().any(|b| b.start < z && b.end > a);
    let step = 15 * 60;
    let len = a.minutes * 60;
    let mut slots: Vec<Value> = vec![];
    'days: for day in from.day..=to.day {
        let wd = ical::weekday(day);
        if let Some(w) = &hours.weekdays {
            if !w.contains(&wd) {
                continue;
            }
        } else if wd == 6 || wd == 7 {
            continue;
        }
        let mut t = h0;
        while t + len <= h1 {
            let (sa, sz) = (
                utc_ms(Civil { day, secs: t }, tz),
                utc_ms(Civil { day, secs: t + len }, tz),
            );
            t += step;
            if sa < now_ms() || overlaps(&busy, sa, sz) {
                continue;
            }
            let free_r: Vec<&String> = rbusy
                .iter()
                .filter(|(_, b)| !overlaps(b, sa, sz))
                .map(|(id, _)| id)
                .collect();
            if !a.resources.is_empty() && free_r.is_empty() {
                continue;
            }
            slots.push(json!({
                "start": civil_in(sa, tz).text(false), "end": civil_in(sz, tz).text(false), "tz": if tz.is_empty() { "UTC" } else { tz },
                "resources_free": free_r,
            }));
            if slots.len() >= 100 {
                break 'days;
            }
        }
    }
    Ok(json!({"slots": slots, "unknown": unknown}))
}

// MARK: HTTP

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn r_resources(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| resources(s, &s2, &a.account, q.space.as_deref())))
        .await?;
    Ok(Json(v))
}

async fn r_resource_set(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<ResourceSet>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let (v, fetch) =
        blocking(move || s2.with_store(|s| resource_set(s, &s2, &a.account, b))).await?;
    if let Some(f) = fetch {
        calendar::refresh(&srv, Some(f)).await;
    }
    Ok(Json(v))
}

async fn r_resource_remove(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| resource_remove(s, &s2, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

async fn r_book(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<NewBooking>,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    match blocking(move || s2.with_store(|s| book(s, &s2, &a.account, b))).await? {
        Ok(v) => Ok(Json(json!({"booking": v})).into_response()),
        Err(clash) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "conflict: taken from {} to {} ({}){}",
                    clash["start"].as_str().unwrap_or(""),
                    clash["end"].as_str().unwrap_or(""),
                    clash["tz"].as_str().unwrap_or(""),
                    clash["title"].as_str().filter(|t| !t.is_empty()).map(|t| format!(": {t}")).unwrap_or_default()
                ),
                "code": "conflict",
                "clash": clash,
            })),
        )
            .into_response()),
    }
}

async fn r_cancel(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || s2.with_store(|s| cancel(s, &s2, &a.account, &id))).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct BookingsQ {
    resource: Option<String>,
    from: Option<String>,
    to: Option<String>,
    #[serde(default)]
    tz: String,
}

async fn r_bookings(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<BookingsQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || {
        s2.with_store(|s| {
            check_tz(&q.tz)?;
            let at = |t: &Option<String>, d: i64| -> Result<i64> {
                Ok(match t {
                    Some(t) => utc_ms(
                        Civil::parse(t).context("invalid: from or to, as 2026-12-14")?,
                        &q.tz,
                    ),
                    None => now_ms() + d,
                })
            };
            bookings(
                s,
                &s2,
                &a.account,
                q.resource.as_deref(),
                at(&q.from, 0)?,
                at(&q.to, 31 * 86_400_000)?,
            )
        })
    })
    .await?;
    Ok(Json(v))
}

async fn r_free(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<FreeAsk>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let v = blocking(move || s2.with_store(|s| free(s, &s2, &a.account, b))).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct KeyQ {
    #[serde(default)]
    key: String,
}

async fn r_ics(
    State(srv): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<KeyQ>,
) -> Result<Response, ApiError> {
    crate::desk::limit("resource_ics", 600, 60_000)?;
    let s2 = srv.clone();
    let body = blocking(move || s2.with_store(|s| ics(s, &s2, &id, &q.key)))
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "not found".into()))?;
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "text/calendar; charset=utf-8",
        )],
        body,
    )
        .into_response())
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/v1/calendar/resources",
            get(r_resources).post(r_resource_set),
        )
        .route("/v1/calendar/resources/{id}", delete(r_resource_remove))
        .route("/v1/calendar/resources/{id}/ics", get(r_ics))
        .route("/v1/calendar/bookings", get(r_bookings).post(r_book))
        .route("/v1/calendar/bookings/{id}", delete(r_cancel))
        .route("/v1/calendar/free", post(r_free))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_times_in_zones() {
        let c = Civil::parse("2026-12-24T09:00").unwrap();
        let tokyo = utc_ms(c, "Asia/Tokyo");
        assert_eq!(utc_ms(c, "UTC") - tokyo, 9 * 3_600_000);
        assert_eq!(civil_in(tokyo, "Asia/Tokyo"), c);
        assert_eq!(utc_ms(c, ""), utc_ms(c, "UTC"));
        // Summer time in London.
        let j = Civil::parse("2026-07-01T12:00").unwrap();
        assert_eq!(utc_ms(j, "UTC") - utc_ms(j, "Europe/London"), 3_600_000);
        assert!(check_tz("Mars/Olympus").is_err());
    }
}
