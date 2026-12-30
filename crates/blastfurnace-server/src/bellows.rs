// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Bellows: Blastfurnace drives a project ahead for you, as hard as you set it.
//!
//! Each project space, and each charge (a post being driven, such as an
//! idea), has a level: off, gentle, steady or full blast. Each person also
//! sets their own level, which always caps how hard Blastfurnace pushes them. The
//! server (as @furnace) looks for work going cold: tasks past their due date,
//! tasks nobody has touched for a while, charges with no tasks yet. Then it
//! nudges the person who can move it. Gentle nudges wait in the person's
//! daily digest; steady and full blast ones are @mentions in the thread, so
//! they land in Needs you. Every nudge says why. People can snooze a nudge
//! or say "not me", and nobody is nudged in their quiet hours.
//!
//! Once a day, at each person's digest hour (their local time), @furnace
//! sends them a direct message with the nudges that waited for the digest.
//!
//! Reminders are explicit: at a time, on a repeat, or on a condition (no
//! reply by a time, until the post is resolved, or when the build for a
//! pull request turns green or red). They arrive at their time: on their
//! post, or as a direct message from @furnace when they have none or it
//! can't write there. In quiet hours only one the person set for
//! themselves for that very time does; others wait for the digest. Cut scope goes on the
//! Slag list with a reason. Todos are Blastfurnace's tasks, on posts or comments.

use crate::{db, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::repeat::Repeat;
use blastfurnace_proto::{new_id, now_ms, CommentKind, Op};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_bellows_level(
    target TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    level INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_bellows_person(
    account TEXT PRIMARY KEY,
    level INTEGER NOT NULL DEFAULT 2,
    quiet_start INTEGER NOT NULL DEFAULT 1320,
    quiet_end INTEGER NOT NULL DEFAULT 420,
    tz_offset INTEGER NOT NULL DEFAULT 0,
    digest_hour INTEGER NOT NULL DEFAULT 9
);
CREATE TABLE IF NOT EXISTS srv_reminders(
    id TEXT PRIMARY KEY,
    space TEXT,
    post TEXT,
    comment TEXT,
    account TEXT NOT NULL,
    created_by TEXT NOT NULL,
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    every_minutes INTEGER,
    text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    fired INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_reminders_due ON srv_reminders(status, at);
CREATE TABLE IF NOT EXISTS srv_nudges(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    post TEXT,
    task TEXT,
    reminder TEXT,
    why TEXT NOT NULL,
    level INTEGER NOT NULL,
    delivered TEXT NOT NULL,
    at INTEGER NOT NULL,
    snoozed_until INTEGER,
    not_me INTEGER NOT NULL DEFAULT 0,
    done INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_nudges_who ON srv_nudges(account, at);
CREATE TABLE IF NOT EXISTS srv_build_watch(
    reminder TEXT PRIMARY KEY,
    ref TEXT NOT NULL DEFAULT '',
    outcome TEXT
);
CREATE TABLE IF NOT EXISTS srv_bot_dm(
    account TEXT PRIMARY KEY,
    space TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_digest_sent(
    account TEXT PRIMARY KEY,
    day INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_slag(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT,
    title TEXT NOT NULL,
    reason TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

pub const LEVELS: [&str; 4] = ["off", "gentle", "steady", "full"];
const DAY: i64 = 86_400_000;
/// The `at` of a reminder that waits for an event rather than a time.
const WAITING: i64 = i64::MAX / 4;

/// A build finished for a commit linked to `post`: wakes the post's
/// when_build reminders whose ref matches (empty, the pull request's key
/// such as `owner/repo#12`, a branch name, or the start of the commit
/// sha). Each reminder fires once, on the first result it hears. Returns
/// how many reminders are now due.
pub fn build_finished(
    s: &Store,
    post: &str,
    sha: &str,
    branch: &str,
    pr_key: Option<&str>,
    green: bool,
    what: &str,
) -> Result<usize> {
    let mut q = s.conn().prepare(
        "SELECT r.id, w.ref FROM srv_reminders r JOIN srv_build_watch w ON w.reminder = r.id
         WHERE r.post = ?1 AND r.kind = 'when_build' AND r.status = 'active' AND w.outcome IS NULL",
    )?;
    let rows: Vec<(String, String)> = q
        .query_map([post], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut due = 0;
    for (id, r) in rows {
        let matches = r.is_empty()
            || pr_key == Some(r.as_str())
            || (!branch.is_empty() && r == branch)
            || (r.len() >= 7 && sha.starts_with(&r));
        if !matches {
            continue;
        }
        let outcome = if green {
            format!("passed: {what}")
        } else {
            format!("failed: {what}")
        };
        s.conn().execute(
            "UPDATE srv_build_watch SET outcome = ?2 WHERE reminder = ?1",
            params![id, outcome],
        )?;
        s.conn().execute(
            "UPDATE srv_reminders SET at = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        due += 1;
    }
    Ok(due)
}

pub fn level_num(s: &str) -> Result<i64> {
    let s = if s == "full blast" { "full" } else { s };
    LEVELS
        .iter()
        .position(|l| *l == s)
        .map(|i| i as i64)
        .context("a Bellows level is off, gentle, steady or full")
}

fn level_name(n: i64) -> &'static str {
    LEVELS[n.clamp(0, 3) as usize]
}

/// How long work can sit before it's nudged, at each level.
fn stale_after(level: i64) -> i64 {
    match level {
        1 => 7 * DAY,
        2 => 3 * DAY,
        _ => DAY,
    }
}

/// Most nudges one person gets a day, at each level.
fn daily_cap(level: i64) -> i64 {
    match level {
        1 => 1,
        2 => 3,
        _ => 8,
    }
}

/// hot, warm, cooling or cold, from the time since the last activity.
pub fn heat(last: i64, now: i64) -> &'static str {
    match now - last {
        d if d < DAY => "hot",
        d if d < 3 * DAY => "warm",
        d if d < 7 * DAY => "cooling",
        _ => "cold",
    }
}

#[derive(Debug, Clone)]
pub struct Person {
    pub level: i64,
    pub quiet_start: i64,
    pub quiet_end: i64,
    pub tz_offset: i64,
    pub digest_hour: i64,
}

pub fn person(s: &Store, account: &str) -> Result<Person> {
    let mut p = person_prefs(s, account)?;
    // Do not disturb (feature `status`) is quiet all day until it ends.
    if crate::chat::dnd(s, account) {
        p.quiet_start = 0;
        p.quiet_end = 24 * 60;
    }
    Ok(p)
}

/// The person's own Bellows settings, without do not disturb.
pub fn person_prefs(s: &Store, account: &str) -> Result<Person> {
    Ok(s.conn()
        .query_row("SELECT level, quiet_start, quiet_end, tz_offset, digest_hour FROM srv_bellows_person WHERE account = ?1", [account], |r| {
            Ok(Person { level: r.get(0)?, quiet_start: r.get(1)?, quiet_end: r.get(2)?, tz_offset: r.get(3)?, digest_hour: r.get(4)? })
        })
        .optional()?
        .unwrap_or(Person { level: 2, quiet_start: 22 * 60, quiet_end: 7 * 60, tz_offset: 0, digest_hour: crate::admin::digest_hour() }))
}

/// Whether it's the person's quiet time now (minutes of their local day).
pub fn quiet(p: &Person, now: i64) -> bool {
    let local = ((now / 60_000 + p.tz_offset) % 1440 + 1440) % 1440;
    if p.quiet_start == p.quiet_end {
        false
    } else if p.quiet_start < p.quiet_end {
        (p.quiet_start..p.quiet_end).contains(&local)
    } else {
        local >= p.quiet_start || local < p.quiet_end
    }
}

fn space_level(s: &Store, space: &str) -> Result<i64> {
    Ok(s.conn()
        .query_row(
            "SELECT level FROM srv_bellows_level WHERE target = ?1",
            [space],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// A post's own level, else its space's.
fn post_level(s: &Store, space: &str, post: &str) -> Result<i64> {
    match s
        .conn()
        .query_row(
            "SELECT level FROM srv_bellows_level WHERE target = ?1",
            [post],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        Some(l) => Ok(l),
        None => space_level(s, space),
    }
}

fn can_drive(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(matches!(
        s.role(space, account)?.as_deref(),
        Some("owner" | "admin" | "reviewer")
    ) || db::is_admin(s, account)?)
}

pub fn set_level(
    s: &Store,
    actor: &str,
    space: Option<&str>,
    post: Option<&str>,
    level: &str,
) -> Result<Value> {
    let n = level_num(level)?;
    let (target, sp) = match (post, space) {
        (Some(p), _) => {
            let (sp, author): (String, String) = s
                .conn()
                .query_row("SELECT space, author FROM posts WHERE id = ?1", [p], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?
                .context("not found")?;
            ensure!(s.role(&sp, actor)?.is_some(), "not found");
            ensure!(
                author == actor || can_drive(s, &sp, actor)?,
                "forbidden: the post's author, an Artisan or a space admin sets its Bellows"
            );
            (p.to_string(), sp)
        }
        (None, Some(sp)) => {
            ensure!(
                can_drive(s, sp, actor)?,
                "forbidden: an Artisan or space admin sets a project's Bellows"
            );
            (sp.to_string(), sp.to_string())
        }
        _ => bail!("give a space or a post"),
    };
    let was = match post {
        Some(p) => post_level(s, &sp, p)?,
        None => space_level(s, &sp)?,
    };
    s.conn().execute(
        "INSERT INTO srv_bellows_level(target, space, level, set_by, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(target) DO UPDATE SET level = excluded.level, set_by = excluded.set_by, at = excluded.at",
        params![target, sp, n, actor, now_ms()],
    )?;
    db::audit(
        s,
        actor,
        "bellows_set",
        &format!("{target} {}", level_name(n)),
    )?;
    if was != n {
        let who = s.person(actor)?;
        crate::workflow::enqueue(
            s,
            &sp,
            "bellows_level",
            json!({
                "author": { "id": who.id, "handle": who.handle, "name": who.name, "agent": who.agent },
                "level": { "from": level_name(was), "to": level_name(n), "rising": n > was },
                "target": { "kind": if post.is_some() { "post" } else { "space" }, "id": target },
                "post_id": post,
            }),
        )?;
    }
    Ok(json!({ "target": target, "level": level_name(n) }))
}

pub fn set_person(s: &Store, actor: &str, b: &Value) -> Result<Value> {
    let mut p = person_prefs(s, actor)?;
    if let Some(l) = b["level"].as_str() {
        p.level = level_num(l)?;
    }
    let mins = |k: &str| -> Result<Option<i64>> {
        match b[k].as_str() {
            Some(t) => {
                let (h, m) = t.split_once(':').context("times are HH:MM")?;
                let v = h.parse::<i64>()? * 60 + m.parse::<i64>()?;
                ensure!((0..1440).contains(&v), "times are HH:MM");
                Ok(Some(v))
            }
            None => Ok(None),
        }
    };
    if let Some(v) = mins("quiet_start")? {
        p.quiet_start = v;
    }
    if let Some(v) = mins("quiet_end")? {
        p.quiet_end = v;
    }
    if let Some(v) = b["tz_offset"].as_i64() {
        ensure!(
            (-14 * 60..=14 * 60).contains(&v),
            "tz_offset is minutes from UTC"
        );
        p.tz_offset = v;
    }
    if let Some(v) = b["digest_hour"].as_i64() {
        ensure!((0..24).contains(&v), "digest_hour is 0 to 23");
        p.digest_hour = v;
    }
    s.conn().execute(
        "INSERT INTO srv_bellows_person(account, level, quiet_start, quiet_end, tz_offset, digest_hour) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account) DO UPDATE SET level = excluded.level, quiet_start = excluded.quiet_start, quiet_end = excluded.quiet_end,
         tz_offset = excluded.tz_offset, digest_hour = excluded.digest_hour",
        params![actor, p.level, p.quiet_start, p.quiet_end, p.tz_offset, p.digest_hour],
    )?;
    Ok(person_json(&p))
}

fn hhmm(m: i64) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn person_json(p: &Person) -> Value {
    json!({ "level": level_name(p.level), "quiet_start": hhmm(p.quiet_start), "quiet_end": hhmm(p.quiet_end), "tz_offset": p.tz_offset, "digest_hour": p.digest_hour })
}

// MARK: Reminders

#[allow(clippy::too_many_arguments)]
pub fn remind(
    s: &Store,
    actor: &str,
    post: Option<&str>,
    comment: Option<&str>,
    who: Option<&str>,
    kind: &str,
    at: i64,
    every: Option<i64>,
    text: &str,
    forge_ref: Option<&str>,
    rule: Option<&Repeat>,
) -> Result<Value> {
    ensure!(
        matches!(
            kind,
            "at" | "repeat" | "no_reply" | "until_resolved" | "when_build"
        ),
        "a reminder is at, repeat, no_reply, until_resolved or when_build"
    );
    ensure!(
        rule.is_none() || matches!(kind, "repeat" | "until_resolved"),
        "invalid: a repeat rule goes with repeat or until_resolved"
    );
    let at = match (kind, rule) {
        // when_build waits for the forge, not the clock.
        ("when_build", _) => WAITING,
        (_, Some(r)) => r
            .next(now_ms())?
            .context("invalid: it has no time to come")?,
        _ => at,
    };
    ensure!(
        text.chars().count() <= 500,
        "keep a reminder under 500 characters"
    );
    let space: Option<String> = match post {
        Some(p) => {
            let sp: String = s
                .conn()
                .query_row("SELECT space FROM posts WHERE id = ?1", [p], |r| r.get(0))
                .optional()?
                .context("not found")?;
            ensure!(s.role(&sp, actor)?.is_some(), "not found");
            Some(sp)
        }
        None => {
            ensure!(
                !matches!(kind, "no_reply" | "until_resolved" | "when_build"),
                "that kind of reminder needs a post"
            );
            None
        }
    };
    let account = match who
        .map(|h| h.trim_start_matches('@'))
        .filter(|h| !h.is_empty())
    {
        Some(h) => {
            let a = s.account_by_handle(h)?.context("no such person")?;
            if let Some(sp) = &space {
                ensure!(s.role(sp, &a.id)?.is_some(), "@{h} isn't in that space");
            } else {
                ensure!(
                    a.id == actor,
                    "a reminder for someone else goes on a post they're in"
                );
            }
            a.id
        }
        None => actor.to_string(),
    };
    if matches!(kind, "repeat" | "until_resolved") && rule.is_none() {
        let e = every.context("a repeating reminder needs every_minutes")?;
        ensure!(e >= 15, "repeat at most every 15 minutes");
    }
    ensure!(
        at > now_ms() - 60_000 || kind == "repeat",
        "that time has passed"
    );
    let id = new_id("rm");
    let text = crate::guard::clean(s, text)?;
    s.conn().execute(
        "INSERT INTO srv_reminders(id, space, post, comment, account, created_by, kind, at, every_minutes, text, created_at, rule) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![id, space, post, comment, account, actor, kind, at, every, text, now_ms(), rule.map(serde_json::to_string).transpose()?],
    )?;
    if kind == "when_build" {
        let r = forge_ref.unwrap_or("").trim().trim_start_matches('@');
        ensure!(r.len() <= 200, "that ref is too long");
        s.conn().execute(
            "INSERT INTO srv_build_watch(reminder, ref) VALUES (?1, ?2)",
            params![id, r],
        )?;
    }
    Ok(json!({ "id": id }))
}

/// The column added with `reminders` 2.
pub fn upgrade(s: &Store) -> Result<()> {
    let has = s
        .conn()
        .prepare("SELECT 1 FROM pragma_table_info('srv_reminders') WHERE name = 'rule'")?
        .exists([])?;
    if !has {
        s.conn()
            .execute_batch("ALTER TABLE srv_reminders ADD COLUMN rule TEXT")?;
    }
    Ok(())
}

/// Changes the words or the time of a reminder that hasn't gone off for
/// good: whoever set it. A time makes a repeating one go off once, and a
/// rule makes one repeat.
pub fn change_reminder(
    s: &Store,
    actor: &str,
    id: &str,
    text: Option<&str>,
    at: Option<i64>,
    rule: Option<&Repeat>,
) -> Result<()> {
    let (by, kind): (String, String) = s
        .conn()
        .query_row(
            "SELECT created_by, kind FROM srv_reminders WHERE id = ?1 AND status = 'active'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(by == actor, "forbidden: only who set it can change it");
    ensure!(
        at.is_none() || rule.is_none(),
        "invalid: give a time or a repeat rule"
    );
    if let Some(t) = text {
        ensure!(
            t.chars().count() <= 500,
            "keep a reminder under 500 characters"
        );
        s.conn().execute(
            "UPDATE srv_reminders SET text = ?2 WHERE id = ?1",
            params![id, crate::guard::clean(s, t)?],
        )?;
    }
    if at.is_none() && rule.is_none() {
        return Ok(());
    }
    ensure!(
        kind != "when_build",
        "invalid: that reminder waits for a build, not a time"
    );
    let at = match rule {
        Some(r) => r
            .next(now_ms())?
            .context("invalid: it has no time to come")?,
        None => at.unwrap_or_default(),
    };
    ensure!(at > now_ms() - 60_000, "that time has passed");
    // no_reply and until_resolved keep their condition.
    let kind = match (kind.as_str(), rule) {
        ("at" | "no_reply", Some(_)) => "repeat",
        ("repeat", None) => "at",
        (k, _) => k,
    };
    s.conn().execute(
        "UPDATE srv_reminders SET at = ?2, kind = ?3, rule = ?4 WHERE id = ?1",
        params![id, at, kind, rule.map(serde_json::to_string).transpose()?],
    )?;
    // Its post's saved item says the same time.
    s.conn().execute(
        "UPDATE srv_saved_reminders SET at = ?2 WHERE reminder = ?1",
        params![id, at],
    )?;
    Ok(())
}

pub fn cancel_reminder(s: &Store, actor: &str, id: &str) -> Result<()> {
    let (by, acc): (String, String) = s
        .conn()
        .query_row(
            "SELECT created_by, account FROM srv_reminders WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found")?;
    ensure!(
        by == actor || acc == actor,
        "forbidden: only who set it or who it's for can cancel it"
    );
    s.conn().execute(
        "UPDATE srv_reminders SET status = 'cancelled' WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

// MARK: Nudging

struct Plan {
    account: String,
    space: String,
    post: Option<String>,
    task: Option<String>,
    reminder: Option<String>,
    why: String,
    level: i64,
    /// Reminders go out whatever the Bellows are set to.
    explicit: bool,
    /// Goes out at its time even in the person's quiet hours.
    exact: bool,
}

/// Work going cold, for every space or charge with the Bellows on.
fn cold_work(s: &Store, now: i64) -> Result<Vec<Plan>> {
    let mut out = vec![];
    // Open tasks with an owner, in spaces or posts with the Bellows on.
    let mut q = s.conn().prepare(
        "SELECT t.id, t.space, t.post, t.title, t.owner, t.due, t.updated_at, p.title FROM tasks t JOIN posts p ON p.id = t.post
         WHERE t.status IN ('todo', 'doing') AND t.owner IS NOT NULL AND p.deleted = 0
           AND EXISTS(SELECT 1 FROM srv_bellows_level b WHERE (b.target = t.space OR b.target = t.post) AND b.level > 0)",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        Option<i64>,
        i64,
        String,
    )> = q
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut later: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for (task, space, post, title, owner, due, updated, ptitle) in rows {
        let level = post_level(s, &space, &post)?;
        if level == 0 {
            continue;
        }
        // Put off until a later version: nobody is late with it.
        if !later.contains_key(&space) {
            later.insert(space.clone(), s.later_tasks(&space)?);
        }
        if later[&space].contains(&task) {
            continue;
        }
        let why = match due {
            Some(d) if d < now => {
                format!("“{title}” was due {} days ago", ((now - d) / DAY).max(0))
            }
            _ if now - updated > stale_after(level) => format!(
                "nothing has moved on “{title}” for {} days",
                (now - updated) / DAY
            ),
            _ => continue,
        };
        out.push(Plan {
            account: owner,
            space,
            post: Some(post),
            task: Some(task),
            reminder: None,
            why: format!("{why} (in “{ptitle}”)"),
            level,
            explicit: false,
            exact: false,
        });
    }
    // Charges (posts with their own Bellows, or ideas in a driven space) with no open tasks.
    let mut q = s.conn().prepare(
        "SELECT p.id, p.space, p.author, p.title, p.activity_at FROM posts p
         WHERE p.deleted = 0 AND p.state = 'open'
           AND (EXISTS(SELECT 1 FROM srv_bellows_level b WHERE b.target = p.id AND b.level > 0)
                OR (p.post_type = 'idea' AND EXISTS(SELECT 1 FROM srv_bellows_level b WHERE b.target = p.space AND b.level > 0)))
           AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.post = p.id AND t.status IN ('todo', 'doing'))",
    )?;
    let rows: Vec<(String, String, String, String, i64)> = q
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    for (post, space, author, title, activity) in rows {
        let level = post_level(s, &space, &post)?;
        if level == 0 || now - activity < stale_after(level) / 2 {
            continue;
        }
        out.push(Plan {
            account: author,
            space,
            post: Some(post),
            task: None,
            reminder: None,
            why: format!("“{title}” has no tasks yet and is {}; break it into steps, or put it on the Slag list", heat(activity, now)),
            level,
            explicit: false,
            exact: false,
        });
    }
    Ok(out)
}

/// Reminders that are due.
fn due_reminders(s: &Store, now: i64) -> Result<Vec<Plan>> {
    let mut q = s.conn().prepare(
        "SELECT id, space, post, account, created_by, kind, at, every_minutes, text, created_at, rule FROM srv_reminders WHERE status = 'active' AND at <= ?1",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
        i64,
        Option<i64>,
        String,
        i64,
        Option<String>,
    )> = q
        .query_map([now], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (id, space, post, account, by, kind, at, every, text, created, rule) in rows {
        let rule = rule.and_then(|r| serde_json::from_str::<Repeat>(&r).ok());
        let next = |s: &Store, done: bool| -> Result<()> {
            if done {
                s.conn().execute(
                    "UPDATE srv_reminders SET status = 'done', fired = fired + 1 WHERE id = ?1",
                    [&id],
                )?;
            } else {
                let n = match &rule {
                    Some(r) => r.next(now)?,
                    None => {
                        let e = every.unwrap_or(1440).max(1) * 60_000;
                        Some(at + e * ((now - at).max(0) / e + 1))
                    }
                };
                // A rule that is over goes off this once more.
                s.conn().execute(
                    "UPDATE srv_reminders SET at = coalesce(?2, at), status = iif(?2 IS NULL, 'done', status), fired = fired + 1 WHERE id = ?1",
                    params![id, n],
                )?;
            }
            Ok(())
        };
        let fire = match kind.as_str() {
            "when_build" => {
                next(s, true)?;
                true
            }
            "no_reply" => {
                // Fires only if nobody but its setter has replied since it was set.
                let replied: bool = s.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM comments WHERE post = ?1 AND author != ?2 AND created_at > ?3)",
                    params![post, by, created],
                    |r| r.get(0),
                )?;
                next(s, true)?;
                !replied
            }
            "until_resolved" => {
                let open: bool = s
                    .conn()
                    .query_row(
                        "SELECT state = 'open' FROM posts WHERE id = ?1",
                        [&post],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                next(s, !open)?;
                open
            }
            "repeat" => {
                next(s, false)?;
                true
            }
            _ => {
                next(s, true)?;
                true
            }
        };
        if fire {
            let who = account.clone();
            let why = match kind.as_str() {
                "when_build" => {
                    let outcome: String = s
                        .conn()
                        .query_row(
                            "SELECT coalesce(outcome, 'finished') FROM srv_build_watch WHERE reminder = ?1",
                            [&id],
                            |r| r.get(0),
                        )
                        .unwrap_or_else(|_| "finished".into());
                    let mark = if outcome.starts_with("passed") {
                        "✅"
                    } else {
                        "❌"
                    };
                    format!("{mark} build {outcome}: {text}")
                }
                "no_reply" => format!("no reply yet: {text}"),
                "until_resolved" => format!("still open: {text}"),
                _ => format!("reminder: {text}"),
            };
            out.push(Plan {
                account,
                space: space.unwrap_or_default(),
                post,
                task: None,
                reminder: Some(id),
                why,
                level: 2,
                explicit: true,
                // Set by the person for that very time, night or not.
                exact: by == who && matches!(kind.as_str(), "at" | "repeat"),
            });
        }
    }
    Ok(out)
}

impl Server {
    /// One pass: fires due reminders and nudges cold work. Returns how many went out.
    pub fn bellows_tick(&self, s: &mut Store) -> Result<Value> {
        let now = now_ms();
        let mut plans = due_reminders(s, now)?;
        plans.extend(cold_work(s, now)?);
        self.deliver(s, plans, now)
    }

    /// Fires reminders that are due now, without looking for cold work:
    /// used right after an event (such as a build finishing) wakes one.
    pub fn fire_due_reminders(&self, s: &mut Store) -> Result<Value> {
        let now = now_ms();
        let plans = due_reminders(s, now)?;
        if plans.is_empty() {
            return Ok(json!({}));
        }
        self.deliver(s, plans, now)
    }

    fn deliver(&self, s: &mut Store, plans: Vec<Plan>, now: i64) -> Result<Value> {
        let (mut sent, mut messages, mut digest, mut held) = (0, 0, 0, 0);
        for p in plans {
            let me = person(s, &p.account)?;
            // Reminders were asked for, so they go out whatever the Bellows are set to.
            let level = if p.explicit { 2 } else { p.level.min(me.level) };
            if level == 0 && !p.explicit {
                continue;
            }
            // Snoozed, or "not me", for this task or post.
            let key = p.task.clone().or(p.post.clone()).unwrap_or_default();
            let blocked: bool = s.conn().query_row(
                "SELECT EXISTS(SELECT 1 FROM srv_nudges WHERE account = ?1 AND coalesce(task, post) = ?2 AND (not_me = 1 OR snoozed_until > ?3 OR (done = 0 AND at > ?4 AND reminder IS NULL)))",
                params![p.account, key, now, now - stale_after(level.max(1))],
                |r| r.get(0),
            )?;
            if blocked && !p.explicit {
                continue;
            }
            let today: i64 = s.conn().query_row("SELECT count(*) FROM srv_nudges WHERE account = ?1 AND at > ?2 AND reminder IS NULL", params![p.account, now - DAY], |r| r.get(0))?;
            if !p.explicit && today >= daily_cap(level) {
                held += 1;
                continue;
            }
            // Gentle nudges, quiet hours, and spaces @furnace isn't in go to the
            // digest; a reminder that can't go on its post is a direct message.
            let awake = p.exact || !quiet(&me, now);
            let in_space = !p.space.is_empty() && s.role(&p.space, &self.bot.account)?.is_some();
            let to_thread = p.post.is_some() && in_space && awake && (level >= 2 || p.explicit);
            let to_message = p.explicit && !to_thread && awake;
            let delivered = match (to_thread, to_message) {
                (true, _) => "thread",
                (_, true) => "message",
                _ => "digest",
            };
            let id = new_id("ng");
            let mut thread_comment = None;
            if to_thread {
                let handle = s.person(&p.account).map(|x| x.handle).unwrap_or_default();
                let tag = if p.explicit {
                    "⏰".to_string()
                } else {
                    format!("🔥 Bellows ({})", level_name(level))
                };
                let why = p.why.trim_end();
                let stop = if why.ends_with(['.', '?', '!']) {
                    ""
                } else {
                    "."
                };
                let body = format!(
                    "@{handle} {tag}: {why}{stop} Snooze it or say \"not me\" in the Bellows."
                );
                let body = crate::guard::outbound(s, &body);
                let cid = new_id("c");
                thread_comment = Some(cid.clone());
                self.wf_apply(
                    s,
                    &p.space,
                    Op::CommentCreate {
                        comment: cid,
                        post: p.post.clone().unwrap_or_default(),
                        parent: None,
                        body,
                        comment_kind: CommentKind::Comment,
                        anchor: None,
                        card: None,
                    },
                )?;
                sent += 1;
            } else if to_message {
                self.remind_by_message(s, &p)?;
                messages += 1;
            } else {
                digest += 1;
            }
            s.conn().execute(
                "INSERT INTO srv_nudges(id, account, space, post, task, reminder, why, level, delivered, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![id, p.account, p.space, p.post, p.task, p.reminder, p.why, level, delivered, now],
            )?;
            // Out on the person's messaging apps too (Tuyeres), outside their quiet hours.
            if awake && (level >= 2 || p.explicit) {
                if let Err(e) = crate::tuyeres::nudge(
                    s,
                    &p.account,
                    &id,
                    &p.why,
                    &p.space,
                    p.post.as_deref(),
                    thread_comment.as_deref(),
                    p.explicit,
                ) {
                    crate::report!("tuyeres: {e:#}");
                }
            }
            // Workflows can act on it too (triggers bellows_nudge and reminder_due).
            let who = s.person(&p.account)?;
            crate::workflow::enqueue(
                s,
                &p.space,
                if p.reminder.is_some() {
                    "reminder_due"
                } else {
                    "bellows_nudge"
                },
                json!({
                    "person": { "id": who.id, "handle": who.handle, "name": who.name, "agent": who.agent },
                    "nudge": { "id": id, "why": p.why, "level": level_name(level), "delivered": delivered },
                    "reminder": p.reminder.as_ref().map(|r| json!({ "id": r })),
                    "task": p.task.as_ref().map(|t| json!({ "id": t })),
                    "post_id": p.post,
                }),
            )?;
        }
        let digests = self.send_digests(s, now)?;
        crate::tuyeres::wake();
        Ok(
            json!({ "in_thread": sent, "in_message": messages, "in_digest": digest, "held_by_daily_cap": held, "digests_sent": digests }),
        )
    }

    /// A reminder as a direct message from @furnace.
    fn remind_by_message(&self, s: &mut Store, p: &Plan) -> Result<()> {
        let who = s.person(&p.account)?;
        let dm = self.bot_dm(s, &p.account)?;
        let words = p.why.strip_prefix("reminder: ").unwrap_or(&p.why).trim();
        let line = words.lines().next().unwrap_or("").trim();
        let mut title: String = line.chars().take(80).collect();
        if line.chars().count() > 80 {
            title.push('…');
        }
        let mut body = format!("@{} {words}", who.handle);
        if let Some(post) = &p.post {
            let title: String = s
                .conn()
                .query_row("SELECT title FROM posts WHERE id = ?1", [post], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or_else(|| "its post".into());
            // Words of an encrypted space aren't here: they read as sealed.
            let title = title.replace(['[', ']'], "");
            body.push_str(&format!("\n\n[{title}](blastfurnace://post/{post})"));
        }
        let title = crate::guard::outbound(s, &format!("⏰ {title}"));
        let body = crate::guard::outbound(s, &body);
        self.wf_apply(
            s,
            &dm,
            Op::PostCreate {
                post: new_id("p"),
                title,
                body,
                post_type: Default::default(),
                no_bump: false,
                card: None,
            },
        )
    }

    /// The direct-message space between @furnace and one person, made on first use.
    pub(crate) fn bot_dm(&self, s: &mut Store, account: &str) -> Result<String> {
        let known: Option<String> = s
            .conn()
            .query_row(
                "SELECT d.space FROM srv_bot_dm d JOIN spaces sp ON sp.id = d.space WHERE d.account = ?1",
                [account],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(sp) = known {
            if s.role(&sp, account)?.is_some() {
                return Ok(sp);
            }
        }
        let space = new_id("s");
        self.wf_apply(
            s,
            &space,
            Op::SpaceCreate {
                name: "Furnace".into(),
                topic: "Digests and notes from the server".into(),
                space_kind: blastfurnace_proto::SpaceKind::Dm,
                project: false,
                e2ee: false,
            },
        )?;
        self.wf_apply(
            s,
            &space,
            Op::MemberSet {
                account: account.to_string(),
                role: blastfurnace_proto::Role::Member,
            },
        )?;
        s.conn().execute(
            "INSERT INTO srv_bot_dm(account, space) VALUES (?1, ?2)
             ON CONFLICT(account) DO UPDATE SET space = excluded.space",
            params![account, space],
        )?;
        Ok(space)
    }

    /// Sends each person who has digest nudges waiting their daily digest,
    /// once their local clock reaches their digest hour. Returns how many went.
    pub fn send_digests(&self, s: &mut Store, now: i64) -> Result<i64> {
        // People with nudges waiting, and people whose Reduce noise setting
        // folds or hides things (their "what you missed").
        let accounts: Vec<String> = {
            let mut q = s.conn().prepare(
                "SELECT DISTINCT account FROM srv_nudges WHERE delivered = 'digest' AND done = 0 AND not_me = 0
                 UNION SELECT account FROM srv_noise",
            )?;
            let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            v
        };
        let mut sent = 0;
        for account in accounts {
            let p = person(s, &account)?;
            let local_min = now / 60_000 + p.tz_offset;
            let day = local_min.div_euclid(1440);
            if local_min.rem_euclid(1440) < p.digest_hour * 60 {
                continue;
            }
            let last: Option<i64> = s
                .conn()
                .query_row(
                    "SELECT day FROM srv_digest_sent WHERE account = ?1",
                    [&account],
                    |r| r.get(0),
                )
                .optional()?;
            if last.is_some_and(|d| d >= day) {
                continue;
            }
            let missed = crate::everyday::noise::digest_text(s, &account, now - 86_400_000)?;
            let body = match (digest_body(s, &account, now)?, missed) {
                (Some(b), Some(m)) => Some(format!("{b}\n{m}")),
                (b, m) => b.or(m),
            };
            if let Some(body) = body {
                let space = self.bot_dm(s, &account)?;
                let date = blastfurnace_proto::time::format_ms(local_min * 60_000, "%A %-d %B")
                    .unwrap_or_default();
                let body = crate::guard::outbound(s, &body);
                let (post, title) = (new_id("p"), format!("Your Bellows digest for {date}"));
                self.wf_apply(
                    s,
                    &space,
                    Op::PostCreate {
                        post: post.clone(),
                        title: title.clone(),
                        body: body.clone(),
                        post_type: blastfurnace_proto::PostType::Discussion,
                        no_bump: false,
                        card: None,
                    },
                )?;
                if let Err(e) = crate::tuyeres::digest(s, &account, &space, &post, &title, &body) {
                    crate::report!("tuyeres: {e:#}");
                }
                sent += 1;
            } else if !s
                .conn()
                .prepare("SELECT 1 FROM srv_nudges WHERE account = ?1 AND delivered = 'digest' AND done = 0 AND not_me = 0")?
                .exists([&account])?
            {
                // Here only for a noise setting, with nothing to say yet:
                // today's digest is still to come.
                continue;
            }
            s.conn().execute(
                "UPDATE srv_nudges SET delivered = 'digest_sent' WHERE account = ?1 AND delivered = 'digest'",
                [&account],
            )?;
            s.conn().execute(
                "INSERT INTO srv_digest_sent(account, day) VALUES (?1, ?2)
                 ON CONFLICT(account) DO UPDATE SET day = excluded.day",
                params![account, day],
            )?;
        }
        Ok(sent)
    }
}

/// The digest text for one person: their waiting nudges, newest first,
/// skipping snoozed ones, with a link to each post. None if nothing to say.
fn digest_body(s: &Store, account: &str, now: i64) -> Result<Option<String>> {
    let mut q = s.conn().prepare(
        "SELECT n.why, n.post, p.title, sp.name FROM srv_nudges n
         LEFT JOIN posts p ON p.id = n.post
         LEFT JOIN spaces sp ON sp.id = n.space
         WHERE n.account = ?1 AND n.delivered = 'digest' AND n.done = 0 AND n.not_me = 0
           AND coalesce(n.snoozed_until, 0) <= ?2
         ORDER BY n.at DESC LIMIT 50",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, Option<String>, Option<String>, Option<String>)> = q
        .query_map(params![account, now], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut out = format!(
        "{} thing{} waiting for you today:\n\n",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    for (why, post, title, space) in rows {
        let why = why.trim_end_matches('.');
        match (post, title) {
            (Some(p), Some(t)) => out.push_str(&format!(
                "- [{t}](blastfurnace://post/{p}){}: {why}\n",
                space.map(|n| format!(" in {n}")).unwrap_or_default()
            )),
            _ => out.push_str(&format!("- {why}\n")),
        }
    }
    out.push_str("\nSnooze any of these, or say \"not me\", in the Bellows.");
    Ok(Some(out))
}

pub fn nudge_action(s: &Store, actor: &str, id: &str, b: &Value) -> Result<Value> {
    let acc: String = s
        .conn()
        .query_row("SELECT account FROM srv_nudges WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context("not found")?;
    ensure!(acc == actor, "not found");
    if let Some(h) = b["snooze_hours"].as_i64() {
        ensure!((1..=24 * 30).contains(&h), "snooze 1 hour to 30 days");
        s.conn().execute(
            "UPDATE srv_nudges SET snoozed_until = ?2 WHERE id = ?1",
            params![id, now_ms() + h * 3_600_000],
        )?;
    }
    if b["not_me"].as_bool() == Some(true) {
        s.conn()
            .execute("UPDATE srv_nudges SET not_me = 1 WHERE id = ?1", [id])?;
    }
    if b["done"].as_bool() == Some(true) {
        s.conn()
            .execute("UPDATE srv_nudges SET done = 1 WHERE id = ?1", [id])?;
    }
    Ok(json!({ "id": id }))
}

/// Everything the Bellows has for one person: settings, projects with their
/// level and heat, their nudges from the last day (the digest), and their
/// reminders.
pub fn overview(s: &Store, viewer: &str, space: Option<&str>) -> Result<Value> {
    let now = now_ms();
    let mut q = s.conn().prepare(
        "SELECT sp.id, sp.name, sp.project, coalesce((SELECT level FROM srv_bellows_level WHERE target = sp.id), 0),
                coalesce((SELECT max(activity_at) FROM posts WHERE space = sp.id AND deleted = 0), sp.created_at),
                (SELECT count(*) FROM tasks t WHERE t.space = sp.id AND t.status IN ('todo', 'doing'))
         FROM spaces sp JOIN members m ON m.space = sp.id AND m.account = ?1
         WHERE sp.archived = 0 AND sp.kind != 'dm' AND (?2 IS NULL OR sp.id = ?2) ORDER BY sp.name",
    )?;
    let spaces: Vec<Value> = q
        .query_map(params![viewer, space], |r| {
            let last: i64 = r.get(4)?;
            Ok(json!({ "space": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "project": r.get::<_, bool>(2)?,
                       "level": level_name(r.get(3)?), "heat": heat(last, now), "last_activity": last, "open_tasks": r.get::<_, i64>(5)? }))
        })?
        .collect::<Result<_, _>>()?;
    let mut q = s.conn().prepare(
        "SELECT b.target, b.space, b.level, p.title, p.activity_at FROM srv_bellows_level b JOIN posts p ON p.id = b.target
         JOIN members m ON m.space = b.space AND m.account = ?1 WHERE (?2 IS NULL OR b.space = ?2) ORDER BY p.activity_at DESC LIMIT 100",
    )?;
    let charges: Vec<Value> = q
        .query_map(params![viewer, space], |r| {
            let last: i64 = r.get(4)?;
            Ok(json!({ "post": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "level": level_name(r.get(2)?), "title": r.get::<_, String>(3)?, "heat": heat(last, now) }))
        })?
        .collect::<Result<_, _>>()?;
    let mut q = s.conn().prepare(
        "SELECT n.id, n.space, n.post, n.task, n.why, n.level, n.delivered, n.at, n.snoozed_until, n.not_me, n.done, n.reminder
         FROM srv_nudges n WHERE n.account = ?1 AND n.at > ?2 ORDER BY n.at DESC LIMIT 100",
    )?;
    let nudges: Vec<Value> = q
        .query_map(params![viewer, now - DAY], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "post": r.get::<_, Option<String>>(2)?, "task": r.get::<_, Option<String>>(3)?,
                       "why": r.get::<_, String>(4)?, "level": level_name(r.get(5)?), "delivered": r.get::<_, String>(6)?, "at": r.get::<_, i64>(7)?,
                       "snoozed_until": r.get::<_, Option<i64>>(8)?, "not_me": r.get::<_, bool>(9)?, "done": r.get::<_, bool>(10)?, "reminder": r.get::<_, Option<String>>(11)?.is_some() }))
        })?
        .collect::<Result<_, _>>()?;
    let mut q = s.conn().prepare(
        "SELECT id, post, kind, at, every_minutes, text, (SELECT handle FROM accounts WHERE id = r.account), rule, created_by = ?1 FROM srv_reminders r
         WHERE status = 'active' AND (account = ?1 OR created_by = ?1) ORDER BY at LIMIT 100",
    )?;
    let reminders: Vec<Value> = q
        .query_map([viewer], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "post": r.get::<_, Option<String>>(1)?, "kind": r.get::<_, String>(2)?, "at": r.get::<_, i64>(3)?,
                       "every_minutes": r.get::<_, Option<i64>>(4)?, "text": r.get::<_, String>(5)?, "for": r.get::<_, Option<String>>(6)?,
                       "repeat": r.get::<_, Option<String>>(7)?.and_then(|r| serde_json::from_str::<Value>(&r).ok()), "mine": r.get::<_, bool>(8)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(
        json!({ "me": person_json(&person_prefs(s, viewer)?), "spaces": spaces, "charges": charges, "nudges": nudges, "reminders": reminders }),
    )
}

// MARK: Slag

pub fn slag_add(
    s: &Store,
    actor: &str,
    space: &str,
    post: Option<&str>,
    title: &str,
    reason: &str,
) -> Result<Value> {
    ensure!(s.role(space, actor)?.is_some(), "not found");
    ensure!(
        !title.trim().is_empty() && !reason.trim().is_empty(),
        "say what was cut and why"
    );
    if let Some(p) = post {
        let sp: String = s
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [p], |r| r.get(0))
            .optional()?
            .context("not found")?;
        ensure!(sp == space, "that post is in another space");
    }
    let id = new_id("sl");
    s.conn().execute(
        "INSERT INTO srv_slag(id, space, post, title, reason, by, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, space, post, crate::guard::clean(s, title)?, crate::guard::clean(s, reason)?, actor, now_ms()],
    )?;
    Ok(json!({ "id": id }))
}

pub fn slag(s: &Store, viewer: &str, space: Option<&str>) -> Result<Value> {
    let mut q = s.conn().prepare(
        "SELECT g.id, g.space, sp.name, g.post, g.title, g.reason, (SELECT handle FROM accounts WHERE id = g.by), g.at
         FROM srv_slag g JOIN spaces sp ON sp.id = g.space JOIN members m ON m.space = g.space AND m.account = ?1
         WHERE (?2 IS NULL OR g.space = ?2) ORDER BY g.at DESC LIMIT 500",
    )?;
    let v: Vec<Value> = q
        .query_map(params![viewer, space], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "space": r.get::<_, String>(1)?, "space_name": r.get::<_, String>(2)?, "post": r.get::<_, Option<String>>(3)?,
                       "title": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?, "by": r.get::<_, Option<String>>(6)?, "at": r.get::<_, i64>(7)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn slag_remove(s: &Store, actor: &str, id: &str) -> Result<()> {
    let (space, by): (String, String) = s
        .conn()
        .query_row("SELECT space, by FROM srv_slag WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .context("not found")?;
    ensure!(by == actor || can_drive(s, &space, actor)?, "forbidden");
    s.conn()
        .execute("DELETE FROM srv_slag WHERE id = ?1", [id])?;
    Ok(())
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5 * 60)).await;
            let s2 = srv.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = s2.with_store(|s| s2.bellows_tick(s)) {
                    crate::report!("bellows: {e:#}");
                }
                s2.notify_pub();
            })
            .await;
        }
    });
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/bellows", get(get_overview))
        .route("/v1/bellows/level", put(put_level))
        .route("/v1/bellows/me", put(put_me))
        .route("/v1/bellows/reminders", post(post_reminder))
        .route(
            "/v1/bellows/reminders/{id}",
            delete(del_reminder).put(put_reminder),
        )
        .route("/v1/bellows/nudges/{id}", post(post_nudge))
        .route("/v1/bellows/tick", post(post_tick))
        .route("/v1/slag", get(get_slag).post(post_slag))
        .route("/v1/slag/{id}", delete(del_slag))
}

#[derive(Deserialize)]
struct SpaceQ {
    space: Option<String>,
}

async fn get_overview(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<SpaceQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| overview(s, &a.account, q.space.as_deref()))).await?,
    ))
}

#[derive(Deserialize)]
struct LevelB {
    space: Option<String>,
    post: Option<String>,
    level: String,
}

async fn put_level(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<LevelB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            set_level(
                s,
                &a.account,
                b.space.as_deref(),
                b.post.as_deref(),
                &b.level,
            )
        })
    })
    .await?;
    // Wakes the workflows, for bellows_level triggers.
    srv.notify_pub();
    Ok(Json(out))
}

async fn put_me(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set_person(s, &a.account, &b))).await?,
    ))
}

#[derive(Deserialize)]
struct RemB {
    post: Option<String>,
    comment: Option<String>,
    #[serde(rename = "for")]
    who: Option<String>,
    #[serde(default = "at_kind")]
    kind: String,
    #[serde(default)]
    at: i64,
    #[serde(rename = "ref")]
    forge_ref: Option<String>,
    every_minutes: Option<i64>,
    /// A calendar rule, in place of `every_minutes`.
    repeat: Option<Repeat>,
    text: String,
}

#[derive(Deserialize)]
struct RemChangeB {
    text: Option<String>,
    at: Option<i64>,
    repeat: Option<Repeat>,
}

async fn put_reminder(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<RemChangeB>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            change_reminder(
                s,
                &a.account,
                &id,
                b.text.as_deref(),
                b.at,
                b.repeat.as_ref(),
            )
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

fn at_kind() -> String {
    "at".into()
}

async fn post_reminder(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<RemB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                remind(
                    s,
                    &a.account,
                    b.post.as_deref(),
                    b.comment.as_deref(),
                    b.who.as_deref(),
                    &b.kind,
                    b.at,
                    b.every_minutes,
                    &b.text,
                    b.forge_ref.as_deref(),
                    b.repeat.as_ref(),
                )
            })
        })
        .await?,
    ))
}

async fn del_reminder(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| cancel_reminder(s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn post_nudge(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| nudge_action(s, &a.account, &id, &b))).await?,
    ))
}

/// Runs a pass now (server admins), for trying the Bellows out.
async fn post_tick(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            ensure!(
                db::is_admin(s, &a.account)?,
                "forbidden: server admins only"
            );
            s2.bellows_tick(s)
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn get_slag(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| slag(s, &a.account, q.space.as_deref()))).await?,
    ))
}

#[derive(Deserialize)]
struct SlagB {
    space: String,
    post: Option<String>,
    title: String,
    reason: String,
}

async fn post_slag(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SlagB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                slag_add(
                    s,
                    &a.account,
                    &b.space,
                    b.post.as_deref(),
                    &b.title,
                    &b.reason,
                )
            })
        })
        .await?,
    ))
}

async fn del_slag(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || srv.with_store(|s| slag_remove(s, &a.account, &id))).await?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_heat_and_quiet_hours() {
        assert_eq!(level_num("full blast").unwrap(), 3);
        assert!(level_num("max").is_err());
        let now = 1_800_000_000_000;
        assert_eq!(heat(now - 3_600_000, now), "hot");
        assert_eq!(heat(now - 2 * DAY, now), "warm");
        assert_eq!(heat(now - 5 * DAY, now), "cooling");
        assert_eq!(heat(now - 9 * DAY, now), "cold");
        // Quiet 22:00 to 07:00 in Tokyo (UTC+9).
        let p = Person {
            level: 2,
            quiet_start: 22 * 60,
            quiet_end: 7 * 60,
            tz_offset: 540,
            digest_hour: 9,
        };
        let midnight_utc = now - now.rem_euclid(DAY);
        assert!(!quiet(&p, midnight_utc + 3_600_000)); // 10:00 in Tokyo
        assert!(quiet(&p, midnight_utc + 14 * 3_600_000)); // 23:00 in Tokyo
        assert!(daily_cap(1) < daily_cap(2) && daily_cap(2) < daily_cap(3));
    }
}
