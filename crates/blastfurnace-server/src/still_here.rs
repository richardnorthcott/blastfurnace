// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! "Still want these to go out?" (feature `scheduled.repeat`): messages
//! that repeat, or are set far ahead, must not go on for years after their
//! author died or left.
//!
//! A repeating message goes out only if its author gave a sign of life in
//! the [`QUIET_LIMIT`] before it. Near that limit @furnace asks, reminds,
//! and near the end tells the admins of the spaces concerned. Without an
//! answer everything of that person's that repeats is paused; nothing is
//! deleted, and it goes on only when someone says so.
//!
//! A sign of life is something the person does: their app says so
//! (`POST /v1/still-here`) when they use it, never when it syncs in the
//! background; changing a repeating message, and writing to @furnace, count
//! too. Messages the server sends and what agents and apps do don't.
//! Agents and apps have no such check on their own messages.

use crate::scheduled::{name_of, Note};
use crate::{auth, blocking, ApiResult, Server, Shared};
use anyhow::{ensure, Result};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use blastfurnace_proto::series::Series;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

const DAY: i64 = 86_400_000;

// The numbers of the check, shared with Syrup; change them here only.
/// How long someone may be quiet before their repeating messages pause.
pub const QUIET_LIMIT: i64 = 90 * DAY;
/// How many days before that the question comes, and then the reminders.
const ASK_AT: [i64; 4] = [30, 14, 7, 2];
/// How many days before that the admins hear of it.
const TELL_ADMINS_AT: i64 = 7;
/// How long before a series ends for good its author is asked to renew it.
pub const RENEW_AT: i64 = 30 * DAY;

/// `asked`: the days of [`ASK_AT`] last asked at since the last sign.
pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_still_here(
    account TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    asked INTEGER
);
"#;

/// The day the check began counts as everyone's sign of life.
pub fn upgrade(s: &Store) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_still_here(account, at) VALUES ('', ?1)",
        [now_ms()],
    )?;
    Ok(())
}

/// Notes a sign of life.
pub fn mark(s: &Store, account: &str) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_still_here(account, at) VALUES (?1, ?2)
         ON CONFLICT(account) DO UPDATE SET at = excluded.at, asked = NULL",
        params![account, now_ms()],
    )?;
    Ok(())
}

/// Writing in the direct message with @furnace, where the question is.
pub fn wrote(srv: &Server, s: &Store, account: &str, space: &str) -> Result<()> {
    let asked: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_still_here WHERE account = ?1 AND asked IS NOT NULL)",
        [account],
        |r| r.get(0),
    )?;
    if asked && s.role(space, &srv.bot.account)?.is_some() && crate::scheduled::is_dm(s, space)? {
        mark(s, account)?;
    }
    Ok(())
}

/// Until when messages of `account` go out without another sign of life.
pub fn good_until(s: &Store, account: &str) -> Result<i64> {
    let at: i64 = s.conn().query_row(
        "SELECT coalesce(max(at), 0) FROM srv_still_here WHERE account IN (?1, '')",
        [account],
        |r| r.get(0),
    )?;
    Ok(at + QUIET_LIMIT)
}

/// Asks everyone whose messages are about to pause, and tells their admins.
pub(crate) fn ask(s: &Store) -> Result<Vec<Note>> {
    let now = now_ms();
    let rows: Vec<(String, String)> = s
        .conn()
        .prepare(
            "SELECT account, json FROM srv_scheduled_series WHERE state = 'active' ORDER BY account",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    // Messages sent once, whose author said to check first.
    let once: Vec<(String, i64, String, String)> = s
        .conn()
        .prepare(
            "SELECT account, at, space, json FROM srv_scheduled WHERE state = 'pending' AND series IS NULL AND unreachable = 0",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut people: Vec<&String> = rows
        .iter()
        .map(|r| &r.0)
        .chain(once.iter().map(|r| &r.0))
        .collect();
    people.sort();
    people.dedup();
    let mut notes = vec![];
    for who in people {
        let until = good_until(s, who)?;
        // Nobody is asked sooner than ASK_AT before the limit.
        if until - now > ASK_AT[0] * DAY {
            continue;
        }
        let person = s.person(who)?;
        if person.agent {
            continue;
        }
        // What would no longer go out: (time, name, space, repeats).
        let mut first: Vec<(i64, String, String, bool)> = vec![];
        for (_, j) in rows.iter().filter(|r| r.0 == *who) {
            let x: Series = serde_json::from_str(j)?;
            if let Some(t) = x.next(until.max(now))? {
                first.push((t, name_of(&x.op_at(t)), x.space, true));
            }
        }
        for (_, at, space, j) in once.iter().filter(|r| r.0 == *who && r.1 > until) {
            if let Ok(ev) = serde_json::from_str::<blastfurnace_proto::Signed>(j) {
                first.push((*at, name_of(&ev.event.op), space.clone(), false));
            }
        }
        first.sort();
        let Some(next) = first.first().map(|f| f.0) else {
            continue;
        };
        let left = (next - now).max(0);
        let Some(step) = ASK_AT.iter().rev().find(|d| left <= **d * DAY).copied() else {
            continue;
        };
        let asked: Option<i64> = s
            .conn()
            .query_row(
                "SELECT asked FROM srv_still_here WHERE account = ?1",
                [who],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if asked.is_some_and(|a| a <= step) {
            continue;
        }
        s.conn().execute(
            "INSERT INTO srv_still_here(account, at, asked) VALUES (?1, ?2, ?3)
             ON CONFLICT(account) DO UPDATE SET asked = excluded.asked",
            params![who, until - QUIET_LIMIT, step],
        )?;
        let day = |t: i64| blastfurnace_proto::time::day(t).unwrap_or_default();
        let list: String = first
            .iter()
            .take(20)
            .map(|(t, name, _, _)| format!("\n- {}: {name}", day(*t)))
            .collect();
        notes.push(Note {
            account: who.clone(),
            title: "Still want these to go out?".into(),
            text: format!(
                "You haven't used the app for a while, so these messages stop on {}:\n{list}\n\nTo keep them, answer here or open the app. You can change, skip or end each one in Scheduled.",
                day(next)
            ),
        });
        if step > TELL_ADMINS_AT || asked.is_some_and(|a| a <= TELL_ADMINS_AT) {
            continue;
        }
        let mut admins: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (t, name, space, repeats) in &first {
            // A message to be sent once is its author's secret until then.
            if !repeats || crate::scheduled::is_dm(s, space)? {
                continue;
            }
            let last: Option<i64> = s.conn().query_row(
                "SELECT max(last_at) FROM srv_scheduled_series WHERE account = ?1 AND space = ?2",
                params![who, space],
                |r| r.get(0),
            )?;
            // So are the words of one that never went out.
            let name = if last.is_some() {
                name
            } else {
                "a repeating message"
            };
            for a in admins_of(s, space)? {
                if a != *who {
                    admins
                        .entry(a)
                        .or_default()
                        .push(format!("\n- {}: {name}", day(*t)));
                }
            }
        }
        for (a, list) in admins {
            notes.push(Note {
                account: a,
                title: format!("{}'s repeating messages are about to pause", person.name),
                text: format!(
                    "{} (@{}) hasn't used the app for a while and hasn't answered. Without a sign of them these pause:\n{}\n\nIf others rely on one, open Scheduled to take it over.",
                    person.name,
                    person.handle,
                    list.concat()
                ),
            });
        }
    }
    Ok(notes)
}

fn admins_of(s: &Store, space: &str) -> Result<Vec<String>> {
    Ok(s.conn()
        .prepare("SELECT account FROM members WHERE space = ?1 AND role IN ('admin', 'owner')")?
        .query_map([space], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// Pauses everything of someone who wasn't heard from.
pub(crate) fn pause_quiet(s: &Store, account: &str) -> Result<Option<Note>> {
    let n = s.conn().execute(
        "UPDATE srv_scheduled_series SET state = 'paused', paused_by = 'quiet', updated_at = ?2 WHERE account = ?1 AND state = 'active'",
        params![account, now_ms()],
    )?;
    Ok((n > 0).then(|| Note {
        account: account.into(),
        title: "Your repeating messages are paused".into(),
        text: "There was no sign of you for three months, so they stopped going out. Nothing was deleted. To go on with them, open Scheduled and start each one again; what was skipped isn't sent later.".into(),
    }))
}

async fn here_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| {
                ensure!(
                    !s.person(&a.account)?.agent,
                    "forbidden: only people say that they are still here"
                );
                mark(s, &a.account)?;
                Ok::<Value, anyhow::Error>(json!({"good_until": good_until(s, &a.account)?}))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/v1/still-here", post(here_route))
}
