// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heat for pull requests: how lively each open one is, for
//! `GET /v1/forge/pulls` (`heat` on every row, `sort=heat`).
//!
//! The same scale as ideas (`Heat::for_idea`: Spark, Flame, Wildfire),
//! from the pull request post's activity over the last 14 days:
//!
//! | Activity | Weight |
//! | --- | --- |
//! | Comment (here, or on the forge) | 2 |
//! | Reaction (on the post or one of its comments) | 1 |
//! | Approve, request changes | 3 |
//! | Review comment | 2 |
//! | Push (new commits, head moved; opening counts as one) | 2 |
//!
//! Each weight halves every 3 days of age (`w · 0.5^(age / 3 days)`), and
//! a bot's or agent's activity counts half. A reaction has no time of its
//! own, so it takes its comment's time, or the post's last activity for a
//! reaction on the post itself.
//!
//! People are the distinct people active in the last 7 days, matched by
//! handle (an account's handle here, a login on the forge, so `ken` here
//! and `ken` on the forge are one person). The pull request's author always
//! counts; all bots and agents together count as one.
//!
//! `score = round(Σ decayed weights) + 2 · (people − 1)`, then
//! `Heat::for_idea(score, people)`: Spark below 6, Flame from 6, Wildfire
//! from 15 with at least 3 people. Merged and closed pull requests have no
//! heat: `{score: 0, level: "none", label: ""}`, as a quiet post shows it.
//!
//! Forge activity is kept in `srv_forge_pr_activity` as webhooks arrive,
//! since the forge's comments, reviews and pushes reach the post as system
//! notes written by the connection, not by the people who made them. A
//! review made from Blastfurnace is recorded under the account that made
//! it; when the forge's webhook echoes it back within 10 minutes, the echo
//! is not counted again.

use anyhow::Result;
use blastfurnace_engine::{Heat, Store};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const DAY: i64 = 24 * 3600 * 1000;
/// Activity halves in weight every this long.
pub const HALF_LIFE: i64 = 3 * DAY;
/// Older activity is not read (under 4% of its weight would be left).
pub const WINDOW: i64 = 14 * DAY;
/// People active within this long count toward the crowd.
pub const PEOPLE_WINDOW: i64 = 7 * DAY;
const ECHO: i64 = 10 * 60 * 1000;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_forge_pr_activity(
    post TEXT NOT NULL,
    -- comment, approve, request_changes, review_comment, push
    kind TEXT NOT NULL,
    who TEXT NOT NULL,
    bot INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL,
    -- 1: made here, its webhook echo not yet seen
    echo INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_forge_pr_activity_post ON srv_forge_pr_activity(post, at);
"#;

fn weight(kind: &str) -> f64 {
    match kind {
        "approve" | "request_changes" => 3.0,
        "reaction" => 1.0,
        _ => 2.0,
    }
}

/// Whether a forge login (and the sender object, where the forge says)
/// belongs to a bot.
pub fn forge_bot(login: &str, sender: &Value) -> bool {
    let l = login.to_ascii_lowercase();
    sender["type"].as_str() == Some("Bot")
        || sender["bot"].as_bool() == Some(true)
        || l.ends_with("[bot]")
        || l.ends_with("-bot")
        || (l.starts_with("project_") && l.contains("_bot"))
}

/// The review kind for a forge review state ("approved", "changes
/// requested", "commented", …).
pub fn review_kind(state: &str) -> &'static str {
    match state {
        "approved" => "approve",
        "requested changes" | "changes requested" | "request changes" => "request_changes",
        _ => "review_comment",
    }
}

/// Forge activity from a webhook. A review that echoes one made here is
/// not counted twice.
pub fn record(s: &Store, post: &str, kind: &str, who: &str, bot: bool, now: i64) -> Result<()> {
    if who.is_empty() {
        return Ok(());
    }
    if matches!(kind, "approve" | "request_changes" | "review_comment") {
        let n = s.conn().execute(
            "UPDATE srv_forge_pr_activity SET echo = 0 WHERE rowid = (
                SELECT rowid FROM srv_forge_pr_activity
                WHERE post = ?1 AND kind = ?2 AND echo = 1 AND at > ?3 ORDER BY at LIMIT 1)",
            params![post, kind, now - ECHO],
        )?;
        if n > 0 {
            return Ok(());
        }
    }
    s.conn().execute(
        "INSERT INTO srv_forge_pr_activity(post, kind, who, bot, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![post, kind, who.to_ascii_lowercase(), bot, now],
    )?;
    Ok(())
}

/// Forge activity from a webhook, now; `sender` is the payload's sender
/// (GitLab's user) for telling bots.
pub fn seen(s: &Store, post: &str, kind: &str, who: &str, sender: &Value) -> Result<()> {
    record(
        s,
        post,
        kind,
        who,
        forge_bot(who, sender),
        blastfurnace_proto::now_ms(),
    )
}

/// A review made from Blastfurnace by `account`.
pub fn record_here(s: &Store, post: &str, kind: &str, account: &str, now: i64) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_forge_pr_activity(post, kind, who, bot, at, echo)
         SELECT ?1, ?2, lower(handle), agent, ?4, 1 FROM accounts WHERE id = ?3",
        params![post, kind, account, now],
    )?;
    Ok(())
}

/// The heat of each open pull request post, by post id. `open` is
/// `(post, author)` with the author's forge login from the card.
pub fn heats(s: &Store, open: &[(String, String)], now: i64) -> Result<HashMap<String, Heat>> {
    if open.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = json!(open.iter().map(|(p, _)| p).collect::<Vec<_>>()).to_string();
    // Every source in one query: (post, kind, who, bot, at).
    let mut q = s.conn().prepare_cached(
        "WITH ids(id) AS (SELECT value FROM json_each(?1))
         SELECT c.post, 'comment', lower(a.handle), a.agent, c.created_at
           FROM comments c JOIN accounts a ON a.id = c.author
          WHERE c.post IN (SELECT id FROM ids) AND c.deleted = 0 AND c.kind != 'system' AND c.created_at > ?2
         UNION ALL
         SELECT c.post, 'reaction', lower(a.handle), a.agent, c.created_at
           FROM comments c JOIN reactions r ON r.target = c.id JOIN accounts a ON a.id = r.account
          WHERE c.post IN (SELECT id FROM ids) AND c.deleted = 0 AND c.created_at > ?2
         UNION ALL
         SELECT p.id, 'reaction', lower(a.handle), a.agent, p.activity_at
           FROM posts p JOIN reactions r ON r.target = p.id JOIN accounts a ON a.id = r.account
          WHERE p.id IN (SELECT id FROM ids) AND p.activity_at > ?2
         UNION ALL
         SELECT p.id, 'push', '', 0, p.created_at FROM posts p
          WHERE p.id IN (SELECT id FROM ids) AND p.created_at > ?2
         UNION ALL
         SELECT f.post, f.kind, f.who, f.bot, f.at FROM srv_forge_pr_activity f
          WHERE f.post IN (SELECT id FROM ids) AND f.at > ?2",
    )?;
    let rows = q.query_map(params![ids, now - WINDOW], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, bool>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    let authors: HashMap<&str, String> = open
        .iter()
        .map(|(p, a)| (p.as_str(), a.to_ascii_lowercase()))
        .collect();
    let mut sum: HashMap<String, f64> = HashMap::new();
    let mut people: HashMap<String, HashSet<String>> = HashMap::new();
    for row in rows {
        let (post, kind, who, bot, at) = row?;
        let age = (now - at).max(0);
        let mut w = weight(&kind) * 0.5f64.powf(age as f64 / HALF_LIFE as f64);
        if bot {
            w /= 2.0;
        }
        *sum.entry(post.clone()).or_default() += w;
        if age < PEOPLE_WINDOW {
            // Opening is the author's; bots are one between them.
            let who = match (bot, who.is_empty()) {
                (true, _) => "\u{0}bots".to_string(),
                (false, true) => authors.get(post.as_str()).cloned().unwrap_or_default(),
                (false, false) => who,
            };
            people.entry(post).or_default().insert(who);
        }
    }
    Ok(open
        .iter()
        .map(|(post, _)| {
            let mut p = people.remove(post).unwrap_or_default();
            p.insert(authors[post.as_str()].clone());
            let n = p.len() as i64;
            let score = sum.get(post).copied().unwrap_or(0.0).round() as i64 + 2 * (n - 1);
            (post.clone(), Heat::for_idea(score, n))
        })
        .collect())
}

/// No heat: a merged or closed pull request, shown as a quiet post is.
pub fn none() -> Heat {
    Heat::from_score(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bots_and_reviews() {
        assert!(forge_bot("dependabot[bot]", &json!({"type": "Bot"})));
        assert!(forge_bot("renovate-bot", &json!({})));
        assert!(forge_bot("project_12_bot_abc", &json!({})));
        assert!(!forge_bot("ken", &json!({"type": "User"})));
        assert_eq!(review_kind("approved"), "approve");
        assert_eq!(review_kind("changes requested"), "request_changes");
        assert_eq!(review_kind("commented"), "review_comment");
        let h = none();
        assert_eq!((h.score, h.level, h.label), (0, "none", ""));
    }

    #[test]
    fn recent_beats_old_and_crowds_spread_it() {
        let s = Store::memory().unwrap();
        s.conn().execute_batch(SCHEMA).unwrap();
        let now = 100 * DAY;
        let busy = [
            ("comment", "aiko"),
            ("comment", "mei"),
            ("approve", "mei"),
            ("request_changes", "aiko"),
            ("push", "ken"),
        ];
        for (post, at) in [("p_new", now - 3_600_000), ("p_old", now - 10 * DAY)] {
            for (kind, who) in busy {
                record(&s, post, kind, who, false, at).unwrap();
            }
        }
        for i in 0..6 {
            record(&s, "p_bots", "comment", &format!("ci{i}[bot]"), true, now).unwrap();
        }
        let open: Vec<(String, String)> = ["p_new", "p_old", "p_quiet", "p_bots"]
            .iter()
            .map(|p| (p.to_string(), "Ken".to_string()))
            .collect();
        let h = heats(&s, &open, now).unwrap();
        // 2+2+3+3+2 = 12 nearly undecayed, and aiko, mei, ken: +4.
        assert_eq!((h["p_new"].score, h["p_new"].level), (16, "wildfire"));
        // Ten days on: about a tenth of that, and only the author is near.
        assert_eq!((h["p_old"].score, h["p_old"].level), (1, "spark"));
        assert_eq!((h["p_quiet"].score, h["p_quiet"].level), (0, "spark"));
        // Six bot comments count half, and the bots are one person.
        assert_eq!((h["p_bots"].score, h["p_bots"].level), (8, "flame"));
        // Half-life: three days later the same burst has cooled.
        let later = heats(&s, &open[..1], now + HALF_LIFE).unwrap();
        assert_eq!((later["p_new"].score, later["p_new"].level), (10, "flame"));

        // A review made here, then its webhook echo: counted once.
        record_here_raw(&s, "p_echo", "approve", "aiko", now);
        record(&s, "p_echo", "approve", "connection", false, now + 1000).unwrap();
        record(&s, "p_echo", "approve", "mei", false, now + 2000).unwrap();
        let n: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM srv_forge_pr_activity WHERE post = 'p_echo'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 2);
    }

    fn record_here_raw(s: &Store, post: &str, kind: &str, who: &str, at: i64) {
        s.conn()
            .execute(
                "INSERT INTO srv_forge_pr_activity(post, kind, who, bot, at, echo) VALUES (?1, ?2, ?3, 0, ?4, 1)",
                params![post, kind, who, at],
            )
            .unwrap();
    }
}
