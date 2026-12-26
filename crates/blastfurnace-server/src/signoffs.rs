// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sign-offs (feature `signoffs`) on the server: what only the host knows
//! (who is in a user group), and messages to people on their own channels:
//! when they are asked, a day before the date, each day after it (five at
//! most), and to whoever asked, when it is settled. In the app a sign-off
//! stays under "needs you" until it's answered; the engine does that.

use crate::tuyeres::{Delivery, DeliveryEngine};
use anyhow::{ensure, Result};
use blastfurnace_engine::{SignoffNews, Store};
use blastfurnace_proto::noise::Signal;
use blastfurnace_proto::{Op, Signed};
use rusqlite::params;
use std::collections::BTreeSet;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_signoff_told(
    signoff TEXT NOT NULL,
    round INTEGER NOT NULL,
    account TEXT NOT NULL,
    what TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(signoff, round, account, what)
);
"#;

const DAY: i64 = 86_400_000;
const LATE_DAYS: i64 = 5;

/// A rule for a user group names exactly its members who are in the space,
/// so nobody can say a group agreed when only some of it was asked.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    let Op::SignoffSet {
        signoff,
        rules,
        again,
        cancelled,
        ..
    } = &ev.event.op
    else {
        return Ok(());
    };
    let known: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM signoffs WHERE id = ?1)",
        [signoff],
        |r| r.get(0),
    )?;
    if *cancelled || (known && !*again) {
        return Ok(());
    }
    for r in rules {
        let Some(g) = &r.group else { continue };
        let want: BTreeSet<String> = s
            .conn()
            .prepare(
                "SELECT g.account FROM srv_usergroup_members g JOIN srv_usergroups u ON u.id = g.usergroup
                 JOIN members m ON m.account = g.account AND m.space = ?1 AND m.role != 'agent'
                 WHERE u.handle = ?2",
            )?
            .query_map(params![ev.event.space, g], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        ensure!(
            r.people.iter().cloned().collect::<BTreeSet<_>>() == want,
            "changed: who is in @{g} changed; sync and try again"
        );
    }
    Ok(())
}

/// Whether this is the first time the person is told `what` of the round.
fn first(s: &Store, n: &SignoffNews, account: &str, what: &str, now: i64) -> Result<bool> {
    Ok(s.conn().execute(
        "INSERT OR IGNORE INTO srv_signoff_told(signoff, round, account, what, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![n.id, n.round, account, what, now],
    )? > 0)
}

/// What to tell someone who hasn't answered: the words, and a key that
/// makes each go out once.
fn due_message(n: &SignoffNews, who: &str, now: i64) -> Option<(String, String)> {
    let ask = &n.ask;
    if let Some(due) = n.due_at {
        if now >= due {
            let day = (now - due) / DAY;
            return (day < LATE_DAYS).then(|| {
                (
                    format!("late-{day}"),
                    format!(
                        "{who} is still waiting for your sign-off, and the date has passed: {ask}"
                    ),
                )
            });
        }
        // Only when it was asked long enough before to have been forgotten.
        if due - now <= DAY && now - n.started_at >= DAY {
            return Some((
                "soon".into(),
                format!("Your sign-off is due within a day: {ask}"),
            ));
        }
    }
    let text = match n.why.as_str() {
        "changed" => format!("The post changed, so {who} needs your sign-off again: {ask}"),
        "again" => format!("{who} asks for your sign-off again: {ask}"),
        _ => format!("{who} asks for your sign-off: {ask}"),
    };
    Some(("asked".into(), text))
}

fn send(
    s: &Store,
    n: &SignoffNews,
    to: &str,
    text: &str,
    signal: Signal,
    from: &str,
) -> Result<()> {
    crate::tuyeres::engine(s).queue(
        s,
        &Delivery {
            account: to.into(),
            purpose: "nudge",
            text: format!("✍️ {text}"),
            space: Some(n.space.clone()),
            post: Some(n.post.clone()),
            signal: Some(signal),
            author: Some(from.into()),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// One pass over the open sign-offs and those settled in the last day.
pub fn tick(s: &mut Store, now: i64) -> Result<()> {
    for n in s.signoff_news(now - DAY)? {
        let who = s
            .person(&n.by)
            .map(|p| p.name)
            .unwrap_or_else(|_| "Someone".into());
        for a in &n.waiting {
            if let Some((what, text)) = due_message(&n, &who, now) {
                if first(s, &n, a, &what, now)? {
                    send(s, &n, a, &text, Signal::Approval, &n.by)?;
                }
            }
        }
        // A rejection can be taken back, so an answer may come twice.
        let how = match n.state.as_str() {
            "approved" => "Signed off",
            "rejected" => "Not signed off",
            _ => continue,
        };
        if first(s, &n, &n.by, &n.state, now)? {
            send(
                s,
                &n,
                &n.by,
                &format!("{how}: {}", n.ask),
                Signal::Review,
                &n.by,
            )?;
        }
    }
    s.conn().execute(
        "DELETE FROM srv_signoff_told WHERE NOT EXISTS (SELECT 1 FROM signoffs x
             WHERE x.id = signoff AND x.round = srv_signoff_told.round)",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn news(due_at: Option<i64>, why: &str) -> SignoffNews {
        SignoffNews {
            id: "so_1".into(),
            space: "s_1".into(),
            post: "p_1".into(),
            ask: "Ship?".into(),
            by: "u_1".into(),
            state: "open".into(),
            round: 1,
            why: why.into(),
            started_at: 0,
            due_at,
            waiting: vec![],
        }
    }

    #[test]
    fn people_are_told_when_asked_a_day_before_and_for_five_days_after() {
        let what = |n: &SignoffNews, now| due_message(n, "Aiko", now).map(|m| m.0);
        let n = news(Some(10 * DAY), "asked");
        assert_eq!(what(&n, 0).as_deref(), Some("asked"));
        assert_eq!(what(&n, 8 * DAY).as_deref(), Some("asked"));
        assert_eq!(what(&n, 9 * DAY).as_deref(), Some("soon"));
        assert_eq!(what(&n, 10 * DAY).as_deref(), Some("late-0"));
        assert_eq!(what(&n, 14 * DAY).as_deref(), Some("late-4"));
        assert_eq!(what(&n, 15 * DAY), None);
        // Due tomorrow from the start: asking is enough.
        assert_eq!(
            what(&news(Some(DAY / 2), "asked"), 0).as_deref(),
            Some("asked")
        );
        let (_, text) = due_message(&news(None, "changed"), "Aiko", 99 * DAY).unwrap();
        assert!(text.contains("changed"), "{text}");
    }
}
