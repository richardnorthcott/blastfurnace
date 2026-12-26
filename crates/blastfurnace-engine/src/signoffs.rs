// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sign-offs (feature `signoffs`): who may answer, what counts, and when
//! one is approved. Every replica works it out from the log, so an app can
//! show a sign-off it checked itself, and a host can't make one up.
//!
//! A sign-off goes in rounds. An answer is signed over the fingerprint of
//! what was read ([`signoff::digest`]); when the post's words or files
//! change, the round ends and everyone signs anew, also when it had been
//! approved already. Earlier rounds stay to be read.

use crate::{FloorPlan, Person, Store};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::signoff::{self, Decision, Rule};
use blastfurnace_proto::{new_id, Op, Role};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// One sign-off, as its rows hold it.
struct Row {
    space: String,
    post: String,
    by: String,
    ask: String,
    rules: Vec<Rule>,
    policy: Option<String>,
    due_at: Option<i64>,
    round: i64,
    state: String,
}

fn row(c: &Connection, id: &str) -> Result<Option<Row>> {
    Ok(c.query_row(
        "SELECT space, post, by, ask, rules, policy, due_at, round, state FROM signoffs WHERE id = ?1",
        [id],
        |r| {
            Ok(Row {
                space: r.get(0)?,
                post: r.get(1)?,
                by: r.get(2)?,
                ask: r.get(3)?,
                rules: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                policy: r.get(5)?,
                due_at: r.get(6)?,
                round: r.get(7)?,
                state: r.get(8)?,
            })
        },
    )
    .optional()?)
}

/// The fingerprint of the post as it stands now.
fn digest_now(c: &Connection, post: &str, ask: &str, rules: &[Rule]) -> Result<String> {
    let (title, body): (String, String) =
        c.query_row("SELECT title, body FROM posts WHERE id = ?1", [post], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let files = crate::attach::files_of(c, post)?;
    Ok(signoff::digest(post, &title, &body, &files, ask, rules))
}

/// Whether words of the post are gone from this copy of the log, because a
/// later event deletes it: nobody can check a fingerprint of them then.
fn words_gone(c: &Connection, space: &str, post: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE space = ?1 AND redacted = 1
           AND kind IN ('post_create', 'post_edit', 'attach')
           AND (json_extract(json, '$.event.op.post') = ?2 OR json_extract(json, '$.event.op.target') = ?2))",
        params![space, post],
        |r| r.get(0),
    )?)
}

/// The people a rule for roles or everyone reaches now: no agents, and not
/// the ones in `skip` (whoever asks, and whoever wrote the post).
fn reached(c: &Connection, space: &str, rule: &Rule, skip: &[&str]) -> Result<BTreeSet<String>> {
    let mut q = c.prepare(
        "SELECT m.account, m.role FROM members m LEFT JOIN accounts a ON a.id = m.account
         WHERE m.space = ?1 AND m.role != 'agent' AND coalesce(a.agent, 0) = 0",
    )?;
    let all: Vec<(String, String)> = q
        .query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = BTreeSet::new();
    for (account, role) in all {
        if skip.contains(&account.as_str()) {
            continue;
        }
        if (rule.everyone && role != "guest")
            || (!rule.roles.is_empty() && holds(c, space, &account, rule)?)
        {
            out.insert(account);
        }
    }
    Ok(out)
}

/// Whether the account holds one of the rule's roles by the signed log.
fn holds(c: &Connection, space: &str, account: &str, rule: &Rule) -> Result<bool> {
    let Some(role) = crate::roles::role_of(c, space, account)? else {
        return Ok(false);
    };
    for want in &rule.roles {
        let ok = match blastfurnace_proto::perms::builtin(want) {
            Some(Role::Admin) => matches!(role, Role::Admin | Role::Owner),
            Some(b) => b == role,
            None => c.query_row(
                "SELECT EXISTS(SELECT 1 FROM role_members WHERE space = ?1 AND role = ?2 AND account = ?3)",
                params![space, want, account],
                |r| r.get(0),
            )?,
        };
        if ok {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the account's answer counts for the rule now: asked, still a
/// member, and still in the role it was asked for.
fn counts(c: &Connection, space: &str, account: &str, rule: &Rule) -> Result<bool> {
    Ok(rule.people.iter().any(|p| p == account)
        && match crate::roles::role_of(c, space, account)? {
            None | Some(Role::Agent) => false,
            Some(_) => rule.roles.is_empty() || holds(c, space, account, rule)?,
        })
}

/// How a round stands by its answers: open, approved, or rejected once a
/// rule can't be met any more, however the rest answer.
fn verdict(rules: &[Rule], answers: &[(String, bool, Vec<usize>)]) -> &'static str {
    let mut all_met = true;
    for (i, r) in rules.iter().enumerate() {
        let of = |yes: bool| {
            answers
                .iter()
                .filter(|(_, ok, for_)| *ok == yes && for_.contains(&i))
                .count()
        };
        if r.people.len().saturating_sub(of(false)) < r.needed() {
            return "rejected";
        }
        all_met &= of(true) >= r.needed();
    }
    if all_met {
        "approved"
    } else {
        "open"
    }
}

fn answers(c: &Connection, id: &str, round: i64) -> Result<Vec<(String, bool, Vec<usize>)>> {
    let mut q = c.prepare(
        "SELECT account, approve, counts_for FROM signoff_answers WHERE signoff = ?1 AND round = ?2",
    )?;
    let v = q
        .query_map(params![id, round], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
            ))
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

fn begin(
    c: &Connection,
    id: &str,
    round: i64,
    digest: &str,
    why: &str,
    by: &str,
    ts: i64,
) -> Result<()> {
    c.execute(
        "INSERT INTO signoff_rounds(signoff, round, digest, why, by, started_at, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open')",
        params![id, round, digest, why, by, ts],
    )?;
    c.execute(
        "UPDATE signoffs SET round = ?2, state = 'open' WHERE id = ?1",
        params![id, round],
    )?;
    Ok(())
}

fn settle(c: &Connection, id: &str, round: i64, state: &str, seq: i64, ts: i64) -> Result<()> {
    c.execute(
        "UPDATE signoff_rounds SET state = ?3, settled_at = CASE WHEN ?3 = 'open' THEN NULL ELSE ?4 END
         WHERE signoff = ?1 AND round = ?2 AND state != ?3",
        params![id, round, state, ts],
    )?;
    c.execute(
        "UPDATE signoffs SET state = ?2, state_seq = ?3 WHERE id = ?1 AND state != ?2",
        params![id, state, seq],
    )?;
    Ok(())
}

/// What `apply.rs` knows about the event's author.
pub(crate) struct Author<'a> {
    pub me: &'a str,
    pub host: bool,
    /// May they start posts, look after others' posts, manage the space.
    pub post: bool,
    pub posts: bool,
    pub space: bool,
}

/// Applies a `signoff_set`, `signoff_answer` or `signoff_policy_set`;
/// answers the post it is about.
pub(crate) fn apply(
    c: &Connection,
    seq: i64,
    space: &str,
    event: &str,
    ts: i64,
    a: &Author,
    op: &Op,
) -> Result<Option<String>> {
    let allow = |ok: bool, msg: &str| -> Result<()> {
        ensure!(ok, "forbidden: {msg}");
        Ok(())
    };
    match op {
        Op::SignoffSet {
            signoff: id,
            post,
            ask,
            rules,
            policy,
            due_at,
            again,
            cancelled,
        } => {
            let p: Option<(String, String, bool)> = c
                .query_row(
                    "SELECT space, author, deleted FROM posts WHERE id = ?1",
                    [post],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (pspace, author, deleted) = p.ok_or_else(|| anyhow!("no such post"))?;
            ensure!(pspace == space && !deleted, "no such post");
            let old = row(c, id)?;
            // Calling it off needs nothing of the rules.
            if !*cancelled {
                if let Some(p) = policy {
                    let saved: Option<String> = c
                        .query_row(
                            "SELECT rules FROM signoff_policies WHERE space = ?1 AND id = ?2 AND removed = 0",
                            params![space, p],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let saved: Vec<Rule> =
                        serde_json::from_str(&saved.context("not found: no such saved rules")?)?;
                    let asked: Vec<Rule> = rules.iter().map(Rule::template).collect();
                    // Moving the date of one asked under rules changed since is fine.
                    let same = old
                        .as_ref()
                        .is_some_and(|o| !*again && o.rules == *rules && o.policy == *policy);
                    ensure!(
                        same || saved == asked,
                        "changed: the saved rules aren't what this asks for; sync and try again"
                    );
                }
                if a.host && (old.is_none() || *again) {
                    for r in rules {
                        let now: BTreeSet<String> = if r.everyone || !r.roles.is_empty() {
                            reached(c, space, r, &[a.me, &author])?
                        } else {
                            BTreeSet::new()
                        };
                        if r.everyone || !r.roles.is_empty() {
                            ensure!(
                                r.people.iter().cloned().collect::<BTreeSet<_>>() == now,
                                "changed: who holds that role, or who is in the space, changed; sync and try again"
                            );
                        }
                        for who in &r.people {
                            let agent: bool = c
                                .query_row("SELECT agent FROM accounts WHERE id = ?1", [who], |x| {
                                    x.get(0)
                                })
                                .optional()?
                                .unwrap_or(false);
                            let role = crate::roles::role_of(c, space, who)?;
                            ensure!(
                                !agent && role.is_some_and(|x| x != Role::Agent),
                                "invalid: only people in this space can sign off"
                            );
                        }
                    }
                }
            }
            let Some(o) = old else {
                allow(a.post, "you can't ask for sign-off in this space")?;
                ensure!(!*cancelled && !*again, "no such sign-off");
                let n: i64 = c.query_row(
                    "SELECT count(*) FROM signoffs WHERE post = ?1",
                    [post],
                    |r| r.get(0),
                )?;
                ensure!(
                    n < signoff::MAX_ON_A_POST,
                    "a post has at most {} sign-offs",
                    signoff::MAX_ON_A_POST
                );
                c.execute(
                    "INSERT INTO signoffs(id, space, post, by, ask, rules, policy, due_at, round, state, state_seq, created_at, seq)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 'open', ?10, ?9, ?10)",
                    params![id, space, post, a.me, ask, serde_json::to_string(rules)?, policy, due_at, ts, seq],
                )?;
                let d = digest_now(c, post, ask, rules)?;
                begin(c, id, 1, &d, "asked", a.me, ts)?;
                return Ok(Some(post.clone()));
            };
            ensure!(o.space == space && o.post == *post, "no such sign-off");
            allow(
                o.by == a.me || a.posts,
                "only whoever asked, or a space admin, can change a sign-off",
            )?;
            if *cancelled {
                ensure!(
                    o.state != "cancelled",
                    "that sign-off was cancelled already"
                );
                settle(c, id, o.round, "cancelled", seq, ts)?;
            } else if *again {
                c.execute(
                    "UPDATE signoffs SET ask = ?2, rules = ?3, policy = ?4, due_at = ?5 WHERE id = ?1",
                    params![id, ask, serde_json::to_string(rules)?, policy, due_at],
                )?;
                let d = digest_now(c, post, ask, rules)?;
                begin(c, id, o.round + 1, &d, "again", a.me, ts)?;
            } else {
                ensure!(
                    o.ask == *ask && o.rules == *rules && o.policy == *policy,
                    "to change what is asked, or of whom, ask again: everyone signs anew"
                );
                ensure!(
                    o.state != "cancelled",
                    "closed: that sign-off was cancelled"
                );
                c.execute(
                    "UPDATE signoffs SET due_at = ?2 WHERE id = ?1",
                    params![id, due_at],
                )?;
            }
            Ok(Some(post.clone()))
        }
        Op::SignoffAnswer {
            signoff: id,
            round,
            digest,
            decision,
            note,
        } => {
            let o = row(c, id)?
                .filter(|o| o.space == space)
                .ok_or_else(|| anyhow!("no such sign-off"))?;
            let now: String = c.query_row(
                "SELECT digest FROM signoff_rounds WHERE signoff = ?1 AND round = ?2",
                params![id, o.round],
                |r| r.get(0),
            )?;
            if now != *digest || i64::from(*round) != o.round {
                // The words went with a later delete, and so did what this
                // answered: there is nothing left to count it for.
                if !a.host && words_gone(c, space, &o.post)? {
                    return Ok(Some(o.post));
                }
                bail!("changed: what you are signing off changed since you read it; read it again");
            }
            ensure!(
                o.state != "approved",
                "closed: that sign-off is approved already"
            );
            ensure!(
                o.state != "cancelled",
                "closed: that sign-off was cancelled"
            );
            let mut for_ = vec![];
            for (i, r) in o.rules.iter().enumerate() {
                if counts(c, space, a.me, r)? {
                    for_.push(i);
                }
            }
            allow(!for_.is_empty(), "you aren't one of the people asked")?;
            if *decision == Decision::Withdraw {
                let n = c.execute(
                    "DELETE FROM signoff_answers WHERE signoff = ?1 AND round = ?2 AND account = ?3",
                    params![id, o.round, a.me],
                )?;
                ensure!(n > 0, "you haven't answered that yet");
            } else {
                c.execute(
                    "INSERT OR REPLACE INTO signoff_answers(signoff, round, account, approve, note, counts_for, at, seq, event)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        o.round,
                        a.me,
                        *decision == Decision::Approve,
                        note,
                        serde_json::to_string(&for_)?,
                        ts,
                        seq,
                        event
                    ],
                )?;
            }
            let state = verdict(&o.rules, &answers(c, id, o.round)?);
            settle(c, id, o.round, state, seq, ts)?;
            Ok(Some(o.post))
        }
        Op::SignoffPolicySet {
            policy,
            name,
            rules,
            due_days,
            removed,
        } => {
            allow(a.space, "only space admins can save rules for sign-offs")?;
            let of: Option<String> = c
                .query_row(
                    "SELECT space FROM signoff_policies WHERE id = ?1",
                    [policy],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                of.as_deref().is_none_or(|s| s == space),
                "no such saved rules"
            );
            ensure!(of.is_some() || !*removed, "no such saved rules");
            let n: i64 = c.query_row(
                "SELECT count(*) FROM signoff_policies WHERE space = ?1 AND removed = 0 AND id != ?2",
                params![space, policy],
                |r| r.get(0),
            )?;
            ensure!(
                *removed || n < signoff::MAX_POLICIES,
                "a space keeps at most {} saved rules",
                signoff::MAX_POLICIES
            );
            c.execute(
                "INSERT OR REPLACE INTO signoff_policies(id, space, name, rules, due_days, removed, by, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![policy, space, name, serde_json::to_string(rules)?, due_days, removed, a.me, seq],
            )?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// After an event that may have changed a post's words or files: its
/// sign-offs whose fingerprint no longer fits start a new round, and a
/// deleted post's are over.
pub(crate) fn after(c: &Connection, seq: i64, post: &str, by: &str, ts: i64) -> Result<()> {
    let ids: Vec<String> = c
        .prepare("SELECT id FROM signoffs WHERE post = ?1 AND state != 'cancelled' ORDER BY seq")?
        .query_map([post], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Ok(());
    }
    let gone: bool = c.query_row("SELECT deleted FROM posts WHERE id = ?1", [post], |r| {
        r.get(0)
    })?;
    for id in ids {
        let Some(o) = row(c, &id)? else { continue };
        if gone {
            settle(c, &id, o.round, "cancelled", seq, ts)?;
            // What was asked and noted may quote the post.
            c.execute("UPDATE signoffs SET ask = '' WHERE id = ?1", [&id])?;
            c.execute(
                "UPDATE signoff_answers SET note = '' WHERE signoff = ?1",
                [&id],
            )?;
            continue;
        }
        let was: String = c.query_row(
            "SELECT digest FROM signoff_rounds WHERE signoff = ?1 AND round = ?2",
            params![id, o.round],
            |r| r.get(0),
        )?;
        let now = digest_now(c, post, &o.ask, &o.rules)?;
        if was != now {
            begin(c, &id, o.round + 1, &now, "changed", by, ts)?;
        }
    }
    Ok(())
}

/// Sign-offs `viewer` asked for that were settled since they last read the
/// post: (post, whether it was approved, what was asked).
pub(crate) fn settled_for(
    c: &Connection,
    viewer: &str,
    now: i64,
) -> Result<Vec<(String, bool, String)>> {
    let mut q = c.prepare(
        "SELECT s.post, s.state = 'approved', s.ask FROM signoffs s
         JOIN posts p ON p.id = s.post AND p.deleted = 0
         JOIN members m ON m.space = s.space AND m.account = ?1
         LEFT JOIN readstate r ON r.post = s.post AND r.account = ?1
         WHERE s.by = ?1 AND s.state IN ('approved', 'rejected')
           AND s.state_seq > coalesce(r.seen_seq, 0) AND coalesce(r.snoozed_until, 0) < ?2",
    )?;
    let v = q
        .query_map(params![viewer, now], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

/// Someone a rule asks, and what they said this round.
#[derive(Debug, Clone, Serialize)]
pub struct SignoffPerson {
    #[serde(flatten)]
    pub person: Person,
    /// `approve` or `reject`; absent while they haven't answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    /// The signed event that holds the answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// They left the space or lost the role before answering.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SignoffRule {
    pub label: String,
    pub roles: Vec<String>,
    pub everyone: bool,
    pub group: Option<String>,
    /// Approvals it takes, and has.
    pub need: usize,
    /// All of them must approve.
    pub all: bool,
    pub approved: usize,
    pub rejected: usize,
    pub met: bool,
    pub people: Vec<SignoffPerson>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SignoffRound {
    pub round: i64,
    /// `asked`, `changed` (the post was edited) or `again` (asked anew).
    pub why: String,
    pub by: Option<Person>,
    pub started_at: i64,
    pub settled_at: Option<i64>,
    /// `open` for an earlier round that ended without a result.
    pub state: String,
    pub digest: String,
    pub answers: Vec<SignoffPerson>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SignoffInfo {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub post: String,
    pub post_title: String,
    pub ask: String,
    pub by: Option<Person>,
    /// `open`, `approved`, `rejected` or `cancelled`.
    pub state: String,
    pub round: i64,
    /// What to sign over, to answer.
    pub digest: String,
    pub policy: Option<String>,
    pub policy_name: Option<String>,
    pub created_at: i64,
    pub settled_at: Option<i64>,
    pub due_at: Option<i64>,
    pub overdue: bool,
    /// Too many of the people asked have left for it ever to be approved:
    /// ask again.
    pub stuck: bool,
    pub rules: Vec<SignoffRule>,
    /// The viewer's own answer, and whether they may give or change one.
    pub mine: Option<Decision>,
    pub can_answer: bool,
    /// Whether they may move the date, ask again or cancel.
    pub can_manage: bool,
    /// Earlier rounds, latest first.
    pub history: Vec<SignoffRound>,
}

#[derive(Debug, Clone, Default)]
pub struct SignoffQuery {
    pub space: Option<String>,
    pub post: Option<String>,
    pub signoff: Option<String>,
    pub state: Option<String>,
    /// Only those waiting for the viewer's answer.
    pub waiting: bool,
}

/// A sign-off as the server's reminders see it.
#[derive(Debug, Clone)]
pub struct SignoffNews {
    pub id: String,
    pub space: String,
    pub post: String,
    pub ask: String,
    pub by: String,
    pub state: String,
    pub round: i64,
    /// Why the round began: see [`SignoffRound::why`].
    pub why: String,
    pub started_at: i64,
    pub due_at: Option<i64>,
    /// Who can answer and hasn't.
    pub waiting: Vec<String>,
}

type Said = (String, bool, String, i64, String);

impl Store {
    fn said(&self, id: &str, round: i64) -> Result<Vec<Said>> {
        let mut q = self.conn.prepare(
            "SELECT account, approve, note, at, event FROM signoff_answers
             WHERE signoff = ?1 AND round = ?2 ORDER BY seq",
        )?;
        let v = q
            .query_map(params![id, round], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }

    fn who(&self, account: &str) -> Person {
        self.person(account).unwrap_or(Person {
            id: account.into(),
            handle: String::new(),
            name: account.into(),
            agent: false,
            avatar: None,
        })
    }

    /// Sign-offs in the viewer's spaces, latest first (at most 200).
    pub fn signoffs(&self, viewer: &str, q: &SignoffQuery, now: i64) -> Result<Vec<SignoffInfo>> {
        let ids: Vec<String> = self
            .conn
            .prepare(
                "SELECT s.id FROM signoffs s JOIN posts p ON p.id = s.post AND p.deleted = 0
                 JOIN members m ON m.space = s.space AND m.account = ?1
                 WHERE (?2 IS NULL OR s.space = ?2) AND (?3 IS NULL OR s.post = ?3)
                   AND (?4 IS NULL OR s.id = ?4) AND (?5 IS NULL OR s.state = ?5)
                   AND (?6 = 0 OR (s.state IN ('open', 'rejected') AND instr(s.rules, '\"' || ?1 || '\"') > 0
                        AND NOT EXISTS (SELECT 1 FROM signoff_answers a
                            WHERE a.signoff = s.id AND a.round = s.round AND a.account = ?1)))
                 ORDER BY s.seq DESC LIMIT 200",
            )?
            .query_map(
                params![viewer, q.space, q.post, q.signoff, q.state, q.waiting],
                |r| r.get(0),
            )?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for id in ids {
            let i = self.signoff_info(viewer, &id, now)?;
            if !q.waiting || i.can_answer {
                out.push(i);
            }
        }
        Ok(out)
    }

    fn signoff_info(&self, viewer: &str, id: &str, now: i64) -> Result<SignoffInfo> {
        let c = &self.conn;
        let o = row(c, id)?.context("not found: no such sign-off")?;
        let (space_name, post_title, created_at, policy_name): (String, String, i64, Option<String>) = c
            .query_row(
                "SELECT s.name, p.title, x.created_at, (SELECT name FROM signoff_policies y WHERE y.id = x.policy)
                 FROM signoffs x JOIN spaces s ON s.id = x.space JOIN posts p ON p.id = x.post WHERE x.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        let said: BTreeMap<String, Said> = self
            .said(id, o.round)?
            .into_iter()
            .map(|s| (s.0.clone(), s))
            .collect();
        let for_: BTreeMap<String, Vec<usize>> = answers(c, id, o.round)?
            .into_iter()
            .map(|(a, _, f)| (a, f))
            .collect();
        let live = matches!(o.state.as_str(), "open" | "rejected");
        let (mut can_answer, mut stuck) = (false, false);
        let mut rules = vec![];
        for (i, r) in o.rules.iter().enumerate() {
            let mut people = vec![];
            let (mut approved, mut rejected, mut left) = (0, 0, 0);
            for a in &r.people {
                let able = live && counts(c, &o.space, a, r)?;
                let s = said
                    .get(a)
                    .filter(|_| for_.get(a).is_some_and(|f| f.contains(&i)));
                match s {
                    Some(s) if s.1 => approved += 1,
                    Some(_) => rejected += 1,
                    None if !able => left += 1,
                    None => {}
                }
                can_answer |= able && a == viewer;
                people.push(person_said(self.who(a), s, live && s.is_none() && !able));
            }
            stuck |= o.state == "open" && r.people.len() - rejected - left < r.needed();
            rules.push(SignoffRule {
                label: r.label.clone(),
                roles: r.roles.clone(),
                everyone: r.everyone,
                group: r.group.clone(),
                need: r.needed(),
                all: r.need.is_none(),
                approved,
                rejected,
                met: approved >= r.needed(),
                people,
            });
        }
        let mut history = vec![];
        let mut digest = String::new();
        let mut settled_at = None;
        let mut q = c.prepare(
            "SELECT round, why, by, started_at, settled_at, state, digest FROM signoff_rounds
             WHERE signoff = ?1 ORDER BY round DESC",
        )?;
        type R = (i64, String, String, i64, Option<i64>, String, String);
        let rounds: Vec<R> = q
            .query_map([id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        for (round, why, by, started_at, settled, state, d) in rounds {
            if round == o.round {
                digest = d.clone();
                settled_at = settled;
                continue;
            }
            history.push(SignoffRound {
                round,
                why,
                by: Some(self.who(&by)),
                started_at,
                settled_at: settled,
                state,
                digest: d,
                answers: self
                    .said(id, round)?
                    .iter()
                    .map(|s| person_said(self.who(&s.0), Some(s), false))
                    .collect(),
            });
        }
        Ok(SignoffInfo {
            id: id.into(),
            post: o.post.clone(),
            space_name,
            post_title,
            ask: o.ask,
            by: Some(self.who(&o.by)),
            round: o.round,
            digest,
            policy: o.policy,
            policy_name,
            created_at,
            settled_at,
            due_at: o.due_at,
            overdue: o.state == "open" && o.due_at.is_some_and(|t| t < now),
            stuck,
            rules,
            mine: said.get(viewer).map(|s| said_what(s.1)),
            can_answer,
            can_manage: o.by == viewer || self.can(viewer, &o.space, "manage.posts")?,
            state: o.state,
            space: o.space,
            history,
        })
    }

    /// Every open sign-off, and those settled since `since`, for a host's
    /// reminders. Not for a person: it asks nobody's permission.
    pub fn signoff_news(&self, since: i64) -> Result<Vec<SignoffNews>> {
        let ids: Vec<(String, String, i64)> = self
            .conn
            .prepare(
                "SELECT s.id, r.why, r.started_at FROM signoffs s
                 JOIN signoff_rounds r ON r.signoff = s.id AND r.round = s.round
                 JOIN posts p ON p.id = s.post AND p.deleted = 0
                 WHERE s.state = 'open' OR (s.state IN ('approved', 'rejected') AND r.settled_at >= ?1)",
            )?
            .query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for (id, why, started_at) in ids {
            let Some(o) = row(&self.conn, &id)? else {
                continue;
            };
            let mut waiting = BTreeSet::new();
            if o.state == "open" {
                let said: BTreeSet<String> =
                    self.said(&id, o.round)?.into_iter().map(|s| s.0).collect();
                for r in &o.rules {
                    for a in r.people.iter().filter(|a| !said.contains(*a)) {
                        if counts(&self.conn, &o.space, a, r)? {
                            waiting.insert(a.clone());
                        }
                    }
                }
            }
            out.push(SignoffNews {
                id,
                space: o.space,
                post: o.post,
                ask: o.ask,
                by: o.by,
                state: o.state,
                round: o.round,
                why,
                started_at,
                due_at: o.due_at,
                waiting: waiting.into_iter().collect(),
            });
        }
        Ok(out)
    }

    /// A space's saved rules for sign-offs, by name.
    pub fn signoff_policies(&self, viewer: &str, space: &str) -> Result<Value> {
        ensure!(
            crate::roles::role_of(&self.conn, space, viewer)?.is_some(),
            "not found: no such space"
        );
        let mut q = self.conn.prepare(
            "SELECT id, name, rules, due_days FROM signoff_policies
             WHERE space = ?1 AND removed = 0 ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows: Vec<(String, String, String, Option<u32>)> = q
            .query_map([space], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for (id, name, rules, due_days) in rows {
            let rules: Vec<Rule> = serde_json::from_str(&rules).unwrap_or_default();
            let rules: Vec<Value> = rules
                .iter()
                .map(|r| {
                    json!({"label": r.label, "roles": r.roles, "everyone": r.everyone, "group": r.group,
                        "need": r.need, "people": r.people.iter().map(|p| self.who(p)).collect::<Vec<_>>()})
                })
                .collect();
            out.push(json!({"id": id, "name": name, "rules": rules, "due_days": due_days}));
        }
        Ok(json!(out))
    }

    /// Reads rules as an app gives them. `groups`: the handles in each user
    /// group named. `skip`: who roles and everyone leave out; none makes
    /// saved rules, which name nobody for those.
    fn read_rules(
        &self,
        space: &str,
        v: &Value,
        groups: &BTreeMap<String, Vec<String>>,
        skip: Option<&[&str]>,
    ) -> Result<Vec<Rule>> {
        let list = v
            .as_array()
            .filter(|a| !a.is_empty())
            .context("invalid: say who has to sign: rules, or a saved policy")?;
        let texts = |v: &Value| -> Vec<String> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().or_else(|| x["id"].as_str()))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut out = vec![];
        for r in list {
            let mut rule = Rule {
                label: r["label"].as_str().unwrap_or("").trim().to_string(),
                roles: texts(&r["roles"]),
                everyone: r["everyone"] == true,
                group: r["group"]
                    .as_str()
                    .map(|g| g.trim_start_matches('@').to_lowercase())
                    .filter(|g| !g.is_empty()),
                people: vec![],
                need: match &r["need"] {
                    Value::Null => None,
                    Value::String(s) if s == "all" => None,
                    Value::String(s) if s == "any" => Some(1),
                    n => Some(
                        n.as_u64()
                            .filter(|n| *n > 0)
                            .and_then(|n| u32::try_from(n).ok())
                            .context("invalid: need is all, any or a number")?,
                    ),
                },
            };
            let find = |handles: &[String]| -> Result<Vec<String>> {
                let mut v: Vec<String> = vec![];
                for h in handles {
                    let h = h.trim_start_matches('@');
                    let id: String = self
                        .conn
                        .query_row(
                            "SELECT id FROM accounts WHERE id = ?1 OR handle = lower(?1)",
                            [h],
                            |r| r.get(0),
                        )
                        .optional()?
                        .ok_or_else(|| anyhow!("not found: nobody called @{h}"))?;
                    if !v.contains(&id) {
                        v.push(id);
                    }
                }
                Ok(v)
            };
            if rule.open() {
                ensure!(
                    texts(&r["people"]).is_empty(),
                    "invalid: a rule asks for roles, everyone, a group or named people: one of them"
                );
                match (skip, &rule.group) {
                    (None, _) => {}
                    (Some(_), Some(g)) => {
                        let all = groups
                            .get(g)
                            .ok_or_else(|| anyhow!("not found: there is no group @{g}"))?;
                        for id in find(all)? {
                            if crate::roles::role_of(&self.conn, space, &id)?
                                .is_some_and(|x| x != Role::Agent)
                            {
                                rule.people.push(id);
                            }
                        }
                    }
                    (Some(skip), None) => {
                        rule.people = reached(&self.conn, space, &rule, skip)?
                            .into_iter()
                            .collect()
                    }
                }
            } else {
                rule.people = find(&texts(&r["people"]))?;
            }
            if skip.is_some() {
                let what = if rule.label.is_empty() {
                    "that rule"
                } else {
                    rule.label.as_str()
                };
                ensure!(
                    !rule.people.is_empty(),
                    "invalid: nobody can sign for {what}: agents, whoever asks and whoever wrote the post don't count unless you name them"
                );
                ensure!(
                    rule.needed() <= rule.people.len(),
                    "invalid: {what} needs {} approvals, but only {} can sign",
                    rule.needed(),
                    rule.people.len()
                );
            }
            out.push(rule);
        }
        Ok(out)
    }

    /// The groups named in a request's rules, or in the saved rules it
    /// follows: the caller looks them up on the server.
    pub fn signoff_groups(&self, r: &Value) -> Result<Vec<String>> {
        let mut out = vec![];
        let mut add = |v: &Value| {
            for g in v
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["group"].as_str())
            {
                out.push(g.trim_start_matches('@').to_lowercase());
            }
        };
        add(&r["rules"]);
        let mut from = |sql: &str, id: &Value| -> Result<()> {
            if let Some(id) = id.as_str() {
                let j: Option<String> = self.conn.query_row(sql, [id], |r| r.get(0)).optional()?;
                if let Some(j) = j {
                    add(&serde_json::from_str(&j)?);
                }
            }
            Ok(())
        };
        from(
            "SELECT rules FROM signoff_policies WHERE id = ?1",
            &r["policy"],
        )?;
        from("SELECT rules FROM signoffs WHERE id = ?1", &r["signoff"])?;
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// The `signoff_set` to sign to ask for sign-off (`post`, `ask`, and
    /// `rules` or `policy`), or to change one (`signoff`, with `again`,
    /// `cancel` or a new `due_at`).
    pub fn plan_signoff(
        &self,
        viewer: &str,
        r: &Value,
        groups: &BTreeMap<String, Vec<String>>,
        now: i64,
    ) -> Result<FloorPlan> {
        let c = &self.conn;
        let old = match r["signoff"].as_str() {
            Some(id) => Some((
                id.to_string(),
                row(c, id)?.context("not found: no such sign-off")?,
            )),
            None => None,
        };
        let post = match &old {
            Some((_, o)) => o.post.clone(),
            None => r["post"]
                .as_str()
                .context("invalid: post is required")?
                .to_string(),
        };
        let (space, author, title): (String, String, String) = c
            .query_row(
                "SELECT p.space, p.author, p.title FROM posts p JOIN members m ON m.space = p.space AND m.account = ?2
                 WHERE p.id = ?1 AND p.deleted = 0",
                [post.as_str(), viewer],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("not found: no such post")?;
        let encrypted: bool =
            c.query_row("SELECT e2ee FROM spaces WHERE id = ?1", [&space], |r| {
                r.get(0)
            })?;
        ensure!(
            !encrypted,
            "e2ee: sign-offs aren't offered in end-to-end encrypted spaces yet (what is asked would travel in the clear)"
        );
        let (cancel, again) = (r["cancel"] == true, r["again"] == true);
        ensure!(
            old.is_some() || !(cancel || again),
            "invalid: signoff is required"
        );
        ensure!(!(cancel && again), "invalid: cancel or again, not both");
        let mut policy = match r.get("policy") {
            Some(Value::String(p)) => Some(p.clone()),
            Some(Value::Null) => None,
            _ if !r["rules"].is_null() => None,
            _ => old.as_ref().and_then(|(_, o)| o.policy.clone()),
        };
        let saved: Option<(String, Option<i64>)> = match &policy {
            Some(p) => c
                .query_row(
                    "SELECT rules, due_days FROM signoff_policies WHERE id = ?1 AND space = ?2 AND removed = 0",
                    params![p, space],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        if saved.is_none() && old.is_none() {
            ensure!(
                policy.is_none(),
                "not found: this space has no such saved rules"
            );
        }
        let skip = [viewer, author.as_str()];
        let fresh = old.is_none() || again;
        let rules = match (&old, fresh) {
            (Some((_, o)), false) => {
                ensure!(
                    r["rules"].is_null() && r["policy"].is_null() && r["ask"].is_null(),
                    "invalid: to change what is asked, or of whom, ask again (again: true): everyone signs anew"
                );
                o.rules.clone()
            }
            _ => {
                let v: Value = if let Some((j, _)) = &saved {
                    ensure!(
                        r["rules"].is_null(),
                        "invalid: rules or a saved policy, not both"
                    );
                    serde_json::from_str(j)?
                } else if !r["rules"].is_null() {
                    r["rules"].clone()
                } else {
                    // Asked again: the same rules, with who fits them now.
                    // The saved rules it followed are gone.
                    policy = None;
                    let t: Vec<Rule> = old
                        .iter()
                        .flat_map(|(_, o)| o.rules.iter().map(Rule::template))
                        .collect();
                    serde_json::to_value(t)?
                };
                self.read_rules(&space, &v, groups, Some(&skip))?
            }
        };
        let day = 86_400_000;
        let due_at = if r.get("due_at").is_some() {
            r["due_at"].as_i64()
        } else if let Some(d) = r["due_in_days"].as_f64() {
            Some(now + (d * day as f64) as i64)
        } else {
            match (&old, fresh) {
                (Some((_, o)), false) => o.due_at,
                // A date that has passed is no date for a new round.
                (Some((_, o)), true) if o.due_at.is_some_and(|t| t > now) => o.due_at,
                _ => saved.and_then(|(_, d)| d).map(|d| now + d * day),
            }
        };
        let ask = r["ask"]
            .as_str()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .or_else(|| old.as_ref().map(|(_, o)| o.ask.clone()))
            .unwrap_or_else(|| blastfurnace_proto::text::preview(&title, 200));
        let id = old.map_or_else(|| new_id("so"), |(id, _)| id);
        let op = Op::SignoffSet {
            signoff: id.clone(),
            post: post.clone(),
            ask,
            rules,
            policy,
            due_at,
            again,
            cancelled: cancel,
        };
        op.validate()?;
        Ok(FloorPlan {
            space,
            ops: vec![op],
            out: json!({"signoff": id, "post": post}),
        })
    }

    /// The `signoff_answer` to sign. `digest` is what the person read: the
    /// one in the sign-off they were shown. Refused when it is older than
    /// the post here, so nobody signs what they haven't seen.
    pub fn plan_signoff_answer(&self, viewer: &str, r: &Value, now: i64) -> Result<FloorPlan> {
        let id = r["signoff"]
            .as_str()
            .context("invalid: signoff is required")?;
        let decision: Decision = serde_json::from_value(r["decision"].clone())
            .map_err(|_| anyhow!("invalid: decision is approve, reject or withdraw"))?;
        let digest = r["digest"]
            .as_str()
            .context("invalid: digest is required: the one of the sign-off the person read")?;
        let i = self
            .signoffs(
                viewer,
                &SignoffQuery {
                    signoff: Some(id.into()),
                    ..Default::default()
                },
                now,
            )?
            .pop()
            .context("not found: no such sign-off")?;
        ensure!(
            i.digest == digest,
            "changed: what you are signing off changed since you read it; read it again"
        );
        ensure!(
            matches!(i.state.as_str(), "open" | "rejected"),
            "closed: that sign-off is {}",
            i.state
        );
        ensure!(
            i.can_answer,
            "forbidden: you aren't one of the people asked"
        );
        Ok(FloorPlan {
            space: i.space,
            ops: vec![Op::SignoffAnswer {
                signoff: id.into(),
                round: i.round as u32,
                digest: digest.into(),
                decision,
                note: r["note"].as_str().unwrap_or("").trim().to_string(),
            }],
            out: json!({"signoff": id, "post": i.post}),
        })
    }

    /// The `signoff_policy_set` to sign to save, change or remove rules.
    pub fn plan_signoff_policy(&self, viewer: &str, r: &Value) -> Result<FloorPlan> {
        let space = r["space"].as_str().context("invalid: space is required")?;
        let id = r["policy"].as_str();
        let removed = r["removed"] == true;
        let old = match id {
            Some(id) => {
                let v = self.signoff_policies(viewer, space)?;
                let v = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["id"] == id)
                    .cloned();
                Some(v.context("not found: this space has no such saved rules")?)
            }
            None => {
                ensure!(!removed, "invalid: policy is required");
                None
            }
        };
        ensure!(
            self.can(viewer, space, "manage.space")?,
            "forbidden: only space admins can save rules for sign-offs"
        );
        let pick = |k: &str| match r.get(k) {
            Some(v) => v.clone(),
            None => old.as_ref().map_or(Value::Null, |o| o[k].clone()),
        };
        let id = id.map_or_else(|| new_id("sr"), str::to_string);
        let op = Op::SignoffPolicySet {
            policy: id.clone(),
            name: pick("name").as_str().unwrap_or("").trim().to_string(),
            rules: self.read_rules(space, &pick("rules"), &BTreeMap::new(), None)?,
            due_days: pick("due_days").as_u64().map(|d| d as u32),
            removed,
        };
        op.validate()?;
        Ok(FloorPlan {
            space: space.into(),
            ops: vec![op],
            out: json!({ "policy": id }),
        })
    }
}

fn said_what(approve: bool) -> Decision {
    if approve {
        Decision::Approve
    } else {
        Decision::Reject
    }
}

fn person_said(person: Person, s: Option<&Said>, gone: bool) -> SignoffPerson {
    SignoffPerson {
        person,
        decision: s.map(|s| said_what(s.1)),
        note: s.map(|s| s.2.clone()).unwrap_or_default(),
        at: s.map(|s| s.3),
        event: s.map(|s| s.4.clone()),
        gone,
    }
}
