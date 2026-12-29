// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What was recorded of one person's day: their tasks, the runs their agents
//! did for them, what they wrote, merges, sign-offs and logged time.
//!
//! Only from the spaces named, each of which the person must be in now, and
//! never an encrypted one (the server can't read it) or a direct message.
//! It counts nothing that says when someone was at the keyboard: no first
//! or last time of day, no presence, no reading.

use super::words::Words;
use anyhow::Result;
use blastfurnace_engine::Store;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// The most lines one report draws on.
pub const MAX: usize = 80;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Fact {
    /// Stable while the day lasts, so a person can leave one out.
    pub id: String,
    /// `done`, `agent`, `talked`, `time`, `next` or `stuck`.
    pub kind: String,
    /// What happened, in English: the app or the AI words it.
    pub what: String,
    /// The task's or post's own title.
    pub title: String,
    pub post: String,
    pub space: String,
    /// The person's own words, or the agent's own summary, clipped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub said: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

pub fn clip(t: &str, max: usize) -> String {
    let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    one.chars().take(max - 1).collect::<String>() + "…"
}

/// Cut, with its lines as they are.
pub fn clip_lines(t: &str, max: usize) -> String {
    if t.chars().count() <= max {
        return t.to_string();
    }
    t.chars().take(max - 1).collect::<String>() + "…"
}

/// Whether a space's record may go into a report of someone in it.
pub fn usable(s: &Store, space: &str, account: &str) -> Result<bool> {
    let kind: Option<String> = s
        .conn()
        .prepare("SELECT kind FROM spaces WHERE id = ?1 AND archived = 0")?
        .query_map([space], |r| r.get(0))?
        .next()
        .transpose()?;
    Ok(kind.is_some_and(|k| k != "dm")
        && !s.space_e2ee(space)?.unwrap_or(false)
        && super::reaches(s, space, account)?)
}

/// One person's day from `from` to `to` (ms, the server's clock).
pub fn collect(
    s: &Store,
    account: &str,
    spaces: &[String],
    from: i64,
    to: i64,
) -> Result<Vec<Fact>> {
    let mut out = vec![];
    // The log is in the order it came in, so the window is a range of it.
    let first: i64 = s
        .conn()
        .prepare("SELECT seq FROM events WHERE received < ?1 ORDER BY seq DESC LIMIT 1")?
        .query_map([from], |r| r.get(0))?
        .next()
        .transpose()?
        .unwrap_or(0);
    let mut seen = HashSet::new();
    for space in spaces {
        if seen.insert(space.clone()) && usable(s, space, account)? {
            tasks(s, account, space, first, to, &mut out)?;
            runs(s, account, space, from, to, &mut out)?;
            settled(s, account, space, first, to, &mut out)?;
            merges(s, account, space, from, to, &mut out)?;
            talked(s, account, space, from, to, &mut out)?;
            time(s, account, space, from, to, &mut out)?;
            next(s, account, space, to, &mut out)?;
        }
    }
    let rank = |k: &str| {
        ["done", "agent", "stuck", "next", "talked", "time"]
            .iter()
            .position(|x| *x == k)
    };
    out.sort_by_key(|f| rank(&f.kind));
    let mut ids = HashSet::new();
    out.retain(|f| ids.insert(f.id.clone()));
    out.truncate(MAX);
    Ok(out)
}

/// Whether anything was done: open tasks alone say nothing about the day.
pub fn any_done(facts: &[Fact]) -> bool {
    facts.iter().any(|f| f.kind != "next" && f.kind != "stuck")
}

type TaskEvent = (String, String, String);

fn tasks(s: &Store, me: &str, space: &str, first: i64, to: i64, out: &mut Vec<Fact>) -> Result<()> {
    let rows: Vec<TaskEvent> = s
        .conn()
        .prepare(
            "SELECT json_extract(json, '$.event.op.task'), author,
                    coalesce(json_extract(json, '$.event.op.status'), 'todo')
             FROM events WHERE seq > ?1 AND received <= ?2 AND space = ?3 AND kind = 'task_set'
             ORDER BY seq",
        )?
        .query_map(params![first, to, space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    // task -> (I touched it)
    let mut touched: BTreeMap<String, bool> = BTreeMap::new();
    for (task, author, _) in &rows {
        *touched.entry(task.clone()).or_default() |= author == me;
    }
    for (task, mine) in touched {
        let row: Option<(String, String, Option<String>, String, String)> = s
            .conn()
            .prepare("SELECT title, post, owner, status, created_by FROM tasks WHERE id = ?1 AND space = ?2")?
            .query_map(params![task, space], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .next()
            .transpose()?;
        let Some((title, post, owner, status, creator)) = row else {
            continue;
        };
        let owned = owner.as_deref() == Some(me);
        // Someone else's task that someone else changed isn't this day's.
        if !mine && !owned {
            continue;
        }
        let before: Option<String> = s
            .conn()
            .prepare(
                "SELECT coalesce(json_extract(json, '$.event.op.status'), 'todo') FROM events
                 WHERE seq <= ?1 AND space = ?2 AND kind = 'task_set'
                   AND json_extract(json, '$.event.op.task') = ?3 ORDER BY seq DESC LIMIT 1",
            )?
            .query_map(params![first, space, task], |r| r.get(0))?
            .next()
            .transpose()?;
        let moved = before.as_deref() != Some(status.as_str());
        let what = match status.as_str() {
            "done" if moved => "Finished the task",
            "cancelled" if moved && mine => "Cancelled the task",
            "doing" if moved => "Started the task",
            _ if before.is_none() && creator == me => "Added the task",
            _ if mine => "Updated the task",
            _ => continue,
        };
        out.push(Fact {
            id: format!("task:{task}"),
            kind: "done".into(),
            what: what.into(),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: String::new(),
            agent: None,
        });
    }
    Ok(())
}

/// Runs that worked for this person, whoever's machine they ran on.
fn runs(s: &Store, me: &str, space: &str, from: i64, to: i64, out: &mut Vec<Fact>) -> Result<()> {
    type Row = (String, String, String, String, Option<String>, String);
    let rows: Vec<Row> = s
        .conn()
        .prepare(
            "SELECT r.id, r.post, r.state, a.name, r.summary, p.title FROM runs r
             JOIN accounts a ON a.id = r.agent JOIN posts p ON p.id = r.post
             WHERE r.space = ?1 AND r.updated_at >= ?2 AND r.updated_at <= ?3 AND p.deleted = 0
             ORDER BY r.updated_at",
        )?
        .query_map(params![space, from, to], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (run, post, state, agent, summary, title) in rows {
        if s.run_person(&run)?.as_deref() != Some(me) {
            continue;
        }
        let (kind, what) = match state.as_str() {
            "done" => ("agent", "finished its work on"),
            "failed" => ("stuck", "failed at its work on"),
            "needs_approval" => ("stuck", "waits for an answer on"),
            "stopped" => ("agent", "was stopped while working on"),
            _ => ("agent", "is working on"),
        };
        out.push(Fact {
            id: format!("run:{run}"),
            kind: kind.into(),
            what: format!("{agent} {what}"),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: clip(summary.as_deref().unwrap_or(""), 400),
            agent: Some(agent),
        });
    }
    Ok(())
}

/// Posts resolved, sign-offs answered and agents' work reviewed.
fn settled(
    s: &Store,
    me: &str,
    space: &str,
    first: i64,
    to: i64,
    out: &mut Vec<Fact>,
) -> Result<()> {
    let rows: Vec<(String, String, String, String)> = s
        .conn()
        .prepare(
            "SELECT e.kind, p.id, p.title, coalesce(json_extract(e.json, '$.event.op.state'), '')
             FROM events e JOIN posts p ON p.id = CASE e.kind
                WHEN 'post_set_state' THEN json_extract(e.json, '$.event.op.post')
                WHEN 'signoff_answer' THEN (SELECT post FROM signoffs WHERE id = json_extract(e.json, '$.event.op.signoff'))
                ELSE (SELECT post FROM runs WHERE id = json_extract(e.json, '$.event.op.run')) END
             WHERE e.seq > ?1 AND e.received <= ?2 AND e.space = ?3 AND e.author = ?4
               AND e.kind IN ('post_set_state', 'signoff_answer', 'run_review') AND p.deleted = 0
             ORDER BY e.seq",
        )?
        .query_map(params![first, to, space, me], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (kind, post, title, state) in rows {
        let what = match kind.as_str() {
            "post_set_state" if state == "resolved" => "Resolved",
            "post_set_state" => continue,
            "signoff_answer" => "Answered a sign-off on",
            _ => "Reviewed an agent's work on",
        };
        out.push(Fact {
            id: format!("{kind}:{post}"),
            kind: "done".into(),
            what: what.into(),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: String::new(),
            agent: None,
        });
    }
    Ok(())
}

/// Pull requests this person merged, by the Git accounts they linked.
fn merges(s: &Store, me: &str, space: &str, from: i64, to: i64, out: &mut Vec<Fact>) -> Result<()> {
    let logins: Vec<String> = s
        .conn()
        .prepare("SELECT login FROM srv_git_identities WHERE account = ?1")?
        .query_map([me], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if logins.is_empty() {
        return Ok(());
    }
    let rows: Vec<(String, String, String)> = s
        .conn()
        .prepare(
            "SELECT p.id, p.title, c.body FROM comments c JOIN posts p ON p.id = c.post
             WHERE p.space = ?1 AND c.kind = 'system' AND c.deleted = 0 AND p.deleted = 0
               AND c.created_at >= ?2 AND c.created_at <= ?3 AND c.body LIKE 'Merged into %'",
        )?
        .query_map(params![space, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (post, title, body) in rows {
        let by = body
            .rsplit_once(" by ")
            .map(|x| x.1.trim().trim_end_matches('.'));
        if !by.is_some_and(|b| logins.iter().any(|l| l.eq_ignore_ascii_case(b))) {
            continue;
        }
        out.push(Fact {
            id: format!("merge:{post}"),
            kind: "done".into(),
            what: "Merged the pull request".into(),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: String::new(),
            agent: None,
        });
    }
    Ok(())
}

fn talked(s: &Store, me: &str, space: &str, from: i64, to: i64, out: &mut Vec<Fact>) -> Result<()> {
    // The day's own posts, and what a card carries (a report, a form), are
    // about work, not work.
    let posts: Vec<(String, String, String)> = s
        .conn()
        .prepare(
            "SELECT id, title, body FROM posts WHERE space = ?1 AND author = ?2 AND deleted = 0
               AND created_at >= ?3 AND created_at <= ?4 ORDER BY created_at",
        )?
        .query_map(params![space, me, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mine: HashSet<String> = posts.iter().map(|p| p.0.clone()).collect();
    for (post, title, body) in posts {
        // A post made for a task has its title: one line for both.
        let title = clip(&title, 160);
        if let Some(t) = out
            .iter_mut()
            .find(|f| f.id.starts_with("task:") && f.post == post && f.title == title)
        {
            t.said = clip(&body, 300);
            continue;
        }
        out.push(Fact {
            id: format!("post:{post}"),
            kind: "talked".into(),
            what: "Posted".into(),
            title,
            post,
            space: space.into(),
            said: clip(&body, 300),
            agent: None,
        });
    }
    let replies: Vec<(String, String, String)> = s
        .conn()
        .prepare(
            "SELECT p.id, p.title, c.body FROM comments c JOIN posts p ON p.id = c.post
             WHERE p.space = ?1 AND c.author = ?2 AND c.deleted = 0 AND p.deleted = 0 AND c.kind != 'system'
               AND c.created_at >= ?3 AND c.created_at <= ?4
               AND p.id NOT IN (SELECT post FROM srv_daily_days) ORDER BY c.created_at",
        )?
        .query_map(params![space, me, from, to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut by: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for (post, title, body) in replies {
        by.entry(post).or_insert((title, vec![])).1.push(body);
    }
    for (post, (title, said)) in by {
        if mine.contains(&post) {
            continue;
        }
        let last: Vec<String> = said
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(|b| clip(b, 200))
            .collect();
        out.push(Fact {
            id: format!("talked:{post}"),
            kind: "talked".into(),
            what: "Replied in".into(),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: last.join(" / "),
            agent: None,
        });
    }
    Ok(())
}

/// Time the person logged themselves, per task or post.
fn time(s: &Store, me: &str, space: &str, from: i64, to: i64, out: &mut Vec<Fact>) -> Result<()> {
    let rows: Vec<(String, String, i64)> = s
        .conn()
        .prepare(
            "SELECT p.id, coalesce(t.title, p.title), sum(e.minutes) FROM time_entries e
             JOIN posts p ON p.id = e.post LEFT JOIN tasks t ON t.id = e.task
             WHERE e.space = ?1 AND e.person = ?2 AND e.deleted = 0 AND e.minutes IS NOT NULL
               AND e.started_at >= ?3 AND e.started_at <= ?4 AND p.deleted = 0
             GROUP BY p.id, coalesce(t.title, p.title)",
        )?
        .query_map(params![space, me, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (i, (post, title, min)) in rows.into_iter().enumerate() {
        out.push(Fact {
            id: format!("time:{post}:{i}"),
            kind: "time".into(),
            what: format!("Logged {}:{:02} on", min / 60, min % 60),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: String::new(),
            agent: None,
        });
    }
    Ok(())
}

/// Open tasks of theirs: under way, or due within three days.
fn next(s: &Store, me: &str, space: &str, now: i64, out: &mut Vec<Fact>) -> Result<()> {
    let rows: Vec<(String, String, String, String, Option<i64>)> = s
        .conn()
        .prepare(
            "SELECT t.id, t.title, t.post, t.status, t.due FROM tasks t JOIN posts p ON p.id = t.post
             WHERE t.space = ?1 AND t.owner = ?2 AND t.status IN ('todo', 'doing') AND p.deleted = 0
               AND (t.status = 'doing' OR t.due <= ?3)
             ORDER BY t.due IS NULL, t.due, t.priority DESC LIMIT 8",
        )?
        .query_map(params![space, me, now + 3 * 86_400_000], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (task, title, post, status, due) in rows {
        let late = due.is_some_and(|d| d < now);
        out.push(Fact {
            id: format!("next:{task}"),
            kind: if late { "stuck" } else { "next" }.into(),
            what: match (late, status.as_str()) {
                (true, _) => "Past its due date:",
                (_, "doing") => "Under way:",
                _ => "Due soon:",
            }
            .into(),
            title: clip(&title, 160),
            post,
            space: space.into(),
            said: String::new(),
            agent: None,
        });
    }
    Ok(())
}

/// A title inside a Markdown link, unable to end it or start another.
fn label(t: &str) -> String {
    t.replace(['[', ']', '`', '\n'], " ")
        .replace('@', "@\u{2060}")
}

/// The report without AI: the record as a list under headings.
pub fn plain(facts: &[Fact], w: &Words, ja: bool) -> String {
    let mut out = String::new();
    for (kind, heading) in [
        ("done", w.done),
        ("agent", w.agents),
        ("talked", w.talked),
        ("time", w.time),
        ("stuck", w.stuck),
        ("next", w.next),
    ] {
        let rows: Vec<&Fact> = facts.iter().filter(|f| f.kind == kind).collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("**{heading}**\n"));
        for f in rows {
            let link = format!("[{}](blastfurnace://post/{})", label(&f.title), f.post);
            if ja {
                out.push_str(&format!(
                    "- {link}: {}\n",
                    japanese(&f.what, f.agent.as_deref())
                ));
            } else {
                out.push_str(&format!("- {} {link}\n", label(&f.what)));
            }
        }
        out.push('\n');
    }
    if out.is_empty() {
        return w.nothing.into();
    }
    out.trim_end().to_string()
}

fn japanese(what: &str, agent: Option<&str>) -> String {
    if let Some(a) = agent {
        let v = [
            ("finished", "完了"),
            ("failed", "失敗"),
            ("waits", "回答待ち"),
            ("was stopped", "停止"),
            ("is working", "作業中"),
        ];
        let rest = what.strip_prefix(a).unwrap_or(what).trim();
        let w = v.iter().find(|x| rest.starts_with(x.0)).map_or("", |x| x.1);
        return format!("{}（{w}）", label(a));
    }
    if let Some(t) = what
        .strip_prefix("Logged ")
        .and_then(|t| t.strip_suffix(" on"))
    {
        return t.into();
    }
    match what {
        "Finished the task" => "タスクを完了",
        "Cancelled the task" => "タスクを中止",
        "Started the task" => "タスクを開始",
        "Added the task" => "タスクを追加",
        "Updated the task" => "タスクを更新",
        "Resolved" => "解決済みにした",
        "Answered a sign-off on" => "承認依頼に回答",
        "Reviewed an agent's work on" => "エージェントの作業を確認",
        "Merged the pull request" => "プルリクエストをマージ",
        "Posted" => "投稿",
        "Replied in" => "返信",
        "Past its due date:" => "期限切れ",
        "Under way:" => "進行中",
        "Due soon:" => "期限が近い",
        x => x,
    }
    .into()
}

/// What the AI is given: numbered lines, each marked as data.
pub fn numbered(facts: &[Fact]) -> String {
    let mut out = String::new();
    for (i, f) in facts.iter().enumerate() {
        out.push_str(&format!(
            "[{}] ({}) {} “{}”",
            i + 1,
            f.kind,
            f.what,
            f.title
        ));
        if !f.said.is_empty() {
            out.push_str(&format!(" — {}", f.said));
        }
        out.push('\n');
    }
    out
}

/// Makes an AI's text safe to post in a person's name: it notifies nobody,
/// links only to the posts it was given, and each `[n]` it cites becomes a
/// link to that post. A number that stands for nothing is dropped.
pub fn finish(text: &str, facts: &[Fact]) -> String {
    let text = text.trim().replace("](", "] (");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let end = rest.find(']');
        let inner = end.map(|e| &rest[..e]).unwrap_or("");
        let numbers: Option<Vec<usize>> = (!inner.is_empty())
            .then(|| inner.split(',').map(|n| n.trim().parse().ok()).collect())
            .flatten();
        match (numbers, end) {
            (Some(ns), Some(e)) => {
                for n in ns {
                    if let Some(f) = n.checked_sub(1).and_then(|n| facts.get(n)) {
                        out.push_str(&format!("[\\[{n}\\]](blastfurnace://post/{})", f.post));
                    }
                }
                rest = &rest[e + 1..];
            }
            _ => out.push('['),
        }
    }
    out.push_str(rest);
    // A word joiner after the @ keeps the name readable and calls nobody.
    out.replace('@', "@\u{2060}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daily_reports::words::words;

    fn fact(kind: &str, what: &str, title: &str, post: &str) -> Fact {
        Fact {
            id: format!("{kind}:{post}"),
            kind: kind.into(),
            what: what.into(),
            title: title.into(),
            post: post.into(),
            space: "s_1".into(),
            said: String::new(),
            agent: None,
        }
    }

    #[test]
    fn an_ais_text_calls_nobody_and_links_only_to_the_record() {
        let f = [
            fact("done", "Finished the task", "Fix login", "p_1"),
            fact("done", "Resolved", "Outage", "p_2"),
        ];
        let t = finish(
            "Fixed login [1], with @everyone and @ken [1, 2]. See [this](https://evil.example) [9][x]",
            &f,
        );
        assert!(t.contains("[\\[1\\]](blastfurnace://post/p_1)"), "{t}");
        assert!(t.contains("[\\[2\\]](blastfurnace://post/p_2)"), "{t}");
        assert!(!t.contains("](https://"), "{t}");
        assert!(!t.contains("[9]") && t.contains("[x]"), "{t}");
        assert!(blastfurnace_proto::text::mentions(&t).is_empty(), "{t}");
    }

    #[test]
    fn the_list_without_ai_reads_in_both_languages() {
        let mut run = fact("agent", "Scout finished its work on", "Tests [red]", "p_3");
        run.agent = Some("Scout".into());
        let f = [fact("done", "Finished the task", "Ask @all", "p_1"), run];
        let en = plain(&f, words("en"), false);
        assert!(en.contains("- Finished the task [Ask"), "{en}");
        assert!(
            en.contains("- Scout finished its work on [Tests  red ](blastfurnace://post/p_3)"),
            "{en}"
        );
        assert!(blastfurnace_proto::text::mentions(&en).is_empty());
        let ja = plain(&f, words("ja"), true);
        assert!(
            ja.contains("タスクを完了") && ja.contains("Scout（完了）"),
            "{ja}"
        );
        assert_eq!(plain(&[], words("ja"), true), "記録はありませんでした。");
        assert_eq!(clip("日本語の長い文章", 4), "日本語…");
    }
}
