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
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_engine::ical::{self, Civil, Occurrence};
use blastfurnace_engine::Store;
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

#[derive(Deserialize)]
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

pub fn add(s: &Store, account: &str, e: NewEvent) -> Result<Value> {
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
    let title = title.trim();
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
    let id = new_id("ev");
    s.conn().execute(
        "INSERT INTO srv_cal_events(id, space, kind, title, start, end, tz, all_day, location, notes, created_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![id, e.space, e.kind, title, start.text(e.all_day), end.text(e.all_day), e.tz, e.all_day, location, notes, account, now_ms()],
    )?;
    db::audit(s, account, "event_added", &id)?;
    Ok(json!({ "id": id }))
}

pub fn delete(s: &Store, account: &str, id: &str) -> Result<()> {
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
        "forbidden: only whoever added it, or a checker, can cancel it"
    );
    s.conn()
        .execute("DELETE FROM srv_cal_events WHERE id = ?1", [id])?;
    db::audit(s, account, "event_deleted", id)
}

/// Every event the account can see that touches the days [from, from + days).
pub fn list(s: &Store, account: &str, from: i64, days: i64, space: Option<&str>) -> Result<Value> {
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
        "SELECT id, space, kind, title, start, end, tz, all_day, location, notes, created_by FROM srv_cal_events
         WHERE start < ?2 AND end >= ?1 ORDER BY start",
    )?;
    let rows: Vec<Value> = q
        .query_map(params![lo, hi], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                "title": r.get::<_, String>(3)?, "start": r.get::<_, String>(4)?, "end": r.get::<_, String>(5)?,
                "tz": r.get::<_, String>(6)?, "all_day": r.get::<_, bool>(7)?, "location": r.get::<_, String>(8)?,
                "notes": r.get::<_, String>(9)?, "created_by": r.get::<_, String>(10)?, "source": "team",
            }))
        })?
        .collect::<Result<_, _>>()?;
    out.extend(rows);
    let mut q = s.conn().prepare(
        "SELECT c.uid, f.space, f.name, c.title, c.start, c.end, c.tz, c.all_day, c.location, f.id
         FROM srv_cal_cache c JOIN srv_cal_feeds f ON f.id = c.feed WHERE c.start < ?2 AND c.end >= ?1 ORDER BY c.start",
    )?;
    let rows: Vec<Value> = q
        .query_map(params![lo, hi], |r| {
            Ok(json!({
                "id": format!("{}:{}:{}", r.get::<_, String>(9)?, r.get::<_, String>(0)?, r.get::<_, String>(4)?), "space": r.get::<_, String>(1)?,
                "kind": "event", "calendar": r.get::<_, String>(2)?, "title": r.get::<_, String>(3)?,
                "start": r.get::<_, String>(4)?, "end": r.get::<_, String>(5)?, "tz": r.get::<_, String>(6)?,
                "all_day": r.get::<_, bool>(7)?, "location": r.get::<_, String>(8)?, "source": "feed",
            }))
        })?
        .collect::<Result<_, _>>()?;
    out.extend(rows);
    let mut seen = Vec::new();
    for e in out {
        let sp = e["space"].as_str().unwrap_or("");
        if space.is_some_and(|want| want != sp) || !visible(s, account, sp)? {
            continue;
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

pub fn add_feed(s: &Store, account: &str, f: NewFeed) -> Result<String> {
    let admin = db::is_admin(s, account)?;
    if f.space.is_empty() {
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
        "INSERT INTO srv_cal_feeds(id, space, name, kind, url, username, secret, created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, f.space, name, f.kind, url.as_str(), f.username, f.password, account],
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
    let mut q = s.conn().prepare("SELECT id, space, name, kind, url, username, last_fetch, error, created_by FROM srv_cal_feeds ORDER BY name")?;
    let rows: Vec<(Value, String)> = q
        .query_map([], |r| {
            let url: String = r.get(4)?;
            // Never hand back a secret link in full.
            let shown = reqwest::Url::parse(&url).map(|u| format!("{}://{}/…", u.scheme(), u.host_str().unwrap_or(""))).unwrap_or_default();
            let space: String = r.get(1)?;
            Ok((
                json!({"id": r.get::<_, String>(0)?, "space": space, "name": r.get::<_, String>(2)?, "kind": r.get::<_, String>(3)?,
                       "url": shown, "username": r.get::<_, String>(5)?, "last_fetch": r.get::<_, Option<i64>>(6)?,
                       "error": r.get::<_, Option<String>>(7)?, "created_by": r.get::<_, String>(8)?}),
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
    let (space, by): (String, String) = s
        .conn()
        .query_row(
            "SELECT space, created_by FROM srv_cal_feeds WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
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

async fn fetch(
    http: &reqwest::Client,
    kind: &str,
    url: &str,
    user: &str,
    pass: &str,
) -> Result<Vec<Occurrence>> {
    let (from, to) = (today() - PAST_DAYS, today() + AHEAD_DAYS);
    let auth = |rb: reqwest::RequestBuilder| {
        if user.is_empty() {
            rb
        } else {
            rb.basic_auth(user, Some(pass))
        }
    };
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
        let rb = http
            .request(reqwest::Method::from_bytes(b"REPORT")?, url)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body);
        let r = auth(rb).send().await?;
        let status = r.status();
        let text = r.text().await?;
        if !status.is_success() {
            bail!("the calendar server said {status}");
        }
        ical::caldav_bodies(&text)
    } else {
        let r = auth(http.get(url)).send().await?;
        let status = r.status();
        ensure!(status.is_success(), "the calendar link said {status}");
        let text = r.text().await?;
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
    let Ok(http) = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent("Blastfurnace calendar")
        .build()
    else {
        return;
    };
    for (id, kind, url, user, pass) in list {
        if only.as_ref().is_some_and(|o| *o != id) {
            continue;
        }
        let got = fetch(&http, &kind, &url, &user, &pass).await;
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
    let v = list(s, &account, today() - PAST_DAYS, 366, None)?;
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
