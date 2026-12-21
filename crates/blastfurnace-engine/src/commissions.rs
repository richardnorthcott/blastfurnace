// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Commissions (feature `commissions`): agent runs in one space working
//! toward one outcome, with a person who reviews it.
//!
//! The rules about who may do what are in `apply.rs`; this keeps the
//! tables, works out which commission a run is in and what state a
//! commission is in, and says which ops to sign (the `plan_*` functions,
//! as in `floor.rs`).
//!
//! **Order.** Every change is kept with the host's sequence number and the
//! highest wins, so a replica that takes events in another order (one that
//! skipped ops it didn't know and read them again after an update, say)
//! ends up the same. A `commission_run` may come before its run: it counts
//! once the run is there, and only when it was signed by who asked for the
//! run, or by a space admin.
//!
//! **Stopped.** A stopped commission holds its queued runs: the host
//! refuses to let one start ([`held`]) and nodes see it as paused
//! (`runs_on_node`), so a run placed while the commission was being
//! stopped, or held by a node that was away, doesn't start either. It is a
//! hold, not a change to the run: work under way is stopped only by a
//! `run_set` from someone who may stop that run.

use crate::roles::role_of;
use crate::{ChecksSummary, FloorPlan, FloorQuery, FloorRun, Person, Store};
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_proto::{e2ee::UNREADABLE, new_id, Op, ReviewVerdict, Role};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

/// Meta key naming the server's own integration account (@furnace), set by
/// the server in its own store. Only it, of the agent accounts, may make
/// commissions, for groups it brings in from other tools.
pub const INTEGRATION_KEY: &str = "integration_account";

/// The most runs a commission holds.
pub const MAX_COMMISSION_RUNS: i64 = 200;

/// The states a commission can be in, as `commissions {status}` takes them.
pub const COMMISSION_STATUSES: &[&str] = &[
    "stopped", "waiting", "running", "paused", "queued", "review", "failed", "done", "empty",
];

/// The commission a run is in, as runs show it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CommissionRef {
    pub id: String,
    pub title: String,
}

/// Runs by state, as Forge Floor names them (`stopped`: cancelled runs).
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct CommissionCounts {
    pub queued: u32,
    pub running: u32,
    pub paused: u32,
    pub waiting: u32,
    pub review: u32,
    pub done: u32,
    pub failed: u32,
    pub stopped: u32,
}

impl CommissionCounts {
    /// Runs that aren't finished.
    pub fn active(&self) -> u32 {
        self.queued + self.running + self.paused + self.waiting
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CommissionReviewOut {
    /// pending, accepted or sent_back.
    pub state: String,
    pub by: Option<Person>,
    pub note: Option<String>,
    pub at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommissionStop {
    pub by: Option<Person>,
    pub at: Option<i64>,
    /// The viewer may start it again.
    pub can_resume: bool,
}

/// A commission as `commissions` answers it.
#[derive(Debug, Clone, Serialize)]
pub struct Commission {
    pub id: String,
    pub space: String,
    pub space_name: String,
    pub title: String,
    pub brief: String,
    /// Who reviews it: the owner named, else who made it, while they are in
    /// the space; null when neither is (space admins review it then).
    pub owner: Option<Person>,
    pub created_by: Person,
    /// Its home post, unless that was deleted.
    pub post: Option<String>,
    /// One of [`COMMISSION_STATUSES`].
    pub status: String,
    pub counts: CommissionCounts,
    pub runs: Vec<FloorRun>,
    /// There while it's stopped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<CommissionStop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<CommissionReviewOut>,
    /// Every run's checks added up; left out when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_summary: Option<ChecksSummary>,
    /// The viewer may change, archive and stop it.
    pub can_manage: bool,
    /// The viewer may accept it or send it back.
    pub can_review: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived: bool,
}

/// A commission's row.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub id: String,
    pub space: String,
    pub title: String,
    pub brief: String,
    pub owner: Option<String>,
    pub post: Option<String>,
    pub archived: bool,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// 0 until its `commission_set` is here.
    pub seq: i64,
    pub stopped: bool,
    pub stopped_by: Option<String>,
    pub stopped_admin: bool,
    pub stopped_at: Option<i64>,
    pub stopped_seq: i64,
    pub review: Option<String>,
    pub review_by: Option<String>,
    pub review_note: Option<String>,
    pub review_at: Option<i64>,
    pub review_seq: i64,
}

pub(crate) fn row(c: &Connection, id: &str) -> Result<Option<Row>> {
    Ok(c.query_row(
        "SELECT id, space, title, brief, owner, post, archived, created_by, created_at, updated_at, seq,
                stopped, stopped_by, stopped_admin, stopped_at, stopped_seq,
                review, review_by, review_note, review_at, review_seq
         FROM commissions WHERE id = ?1",
        [id],
        |r| {
            Ok(Row {
                id: r.get(0)?,
                space: r.get(1)?,
                title: r.get(2)?,
                brief: r.get(3)?,
                owner: r.get(4)?,
                post: r.get(5)?,
                archived: r.get(6)?,
                created_by: r.get(7)?,
                created_at: r.get(8)?,
                updated_at: r.get(9)?,
                seq: r.get(10)?,
                stopped: r.get(11)?,
                stopped_by: r.get(12)?,
                stopped_admin: r.get(13)?,
                stopped_at: r.get(14)?,
                stopped_seq: r.get(15)?,
                review: r.get(16)?,
                review_by: r.get(17)?,
                review_note: r.get(18)?,
                review_at: r.get(19)?,
                review_seq: r.get(20)?,
            })
        },
    )
    .optional()?)
}

/// Whether an account is an agent: registered as one, or an `agent` here.
pub(crate) fn is_agent(c: &Connection, space: &str, account: &str) -> Result<bool> {
    let flagged: bool = c
        .query_row("SELECT agent FROM accounts WHERE id = ?1", [account], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false);
    Ok(flagged || role_of(c, space, account)? == Some(Role::Agent))
}

/// Whether `account` is the server's own integration account, as its host
/// store has it.
pub(crate) fn is_integration(c: &Connection, account: &str) -> Result<bool> {
    let bot: Option<String> = c
        .query_row("SELECT v FROM meta WHERE k = ?1", [INTEGRATION_KEY], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(bot.as_deref() == Some(account))
}

/// Who reviews a commission: the owner it names, else who made it, whoever
/// of them is a person still in the space. None leaves it to space admins.
pub(crate) fn reviewer(c: &Connection, r: &Row) -> Result<Option<String>> {
    for who in r.owner.iter().chain(std::iter::once(&r.created_by)) {
        if role_of(c, &r.space, who)?.is_some() && !is_agent(c, &r.space, who)? {
            return Ok(Some(who.clone()));
        }
    }
    Ok(None)
}

/// Whether `who` may change, archive and stop the commission.
pub(crate) fn may_manage(c: &Connection, r: &Row, who: &str) -> Result<bool> {
    let Some(role) = role_of(c, &r.space, who)? else {
        return Ok(false);
    };
    Ok(!is_agent(c, &r.space, who)?
        && (role.can_manage()
            || (role >= Role::Member
                && (r.created_by == who || reviewer(c, r)?.as_deref() == Some(who)))))
}

/// Whether `who` may accept the commission or send it back.
pub(crate) fn may_review(c: &Connection, r: &Row, who: &str) -> Result<bool> {
    let Some(role) = role_of(c, &r.space, who)? else {
        return Ok(false);
    };
    Ok(!is_agent(c, &r.space, who)?
        && (role.can_manage() || reviewer(c, r)?.as_deref() == Some(who)))
}

/// Whether `who` may start a stopped commission again: what a space admin
/// stopped stays stopped until a space admin (or who stopped it) says so.
pub(crate) fn may_resume(c: &Connection, r: &Row, who: &str) -> Result<bool> {
    Ok(may_manage(c, r, who)?
        && (!r.stopped
            || !r.stopped_admin
            || r.stopped_by.as_deref() == Some(who)
            || role_of(c, &r.space, who)?.is_some_and(Role::can_manage)))
}

/// The commission a run is in: the one it was last put in by who asked for
/// it or an admin, unless it was taken out of that one since.
pub(crate) fn commission_of(c: &Connection, run: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT CASE WHEN cr.off_seq > cr.on_seq THEN NULL ELSE cr.commission END
         FROM commission_runs cr JOIN runs r ON r.id = cr.run AND r.space = cr.space
         WHERE cr.run = ?1 AND cr.on_seq > 0 AND (cr.by_admin = 1 OR cr.added_by = r.requested_by)
         ORDER BY cr.on_seq DESC LIMIT 1",
        [run],
        |r| r.get(0),
    )
    .optional()?
    .flatten())
}

/// The runs in a commission, with when each was put in.
pub(crate) fn runs_of(c: &Connection, commission: &str) -> Result<Vec<(String, i64)>> {
    let named: Vec<(String, i64)> = c
        .prepare("SELECT run, on_seq FROM commission_runs WHERE commission = ?1 AND on_seq > off_seq ORDER BY on_seq")?
        .query_map([commission], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (run, at) in named {
        if commission_of(c, &run)?.as_deref() == Some(commission) {
            out.push((run, at));
        }
    }
    Ok(out)
}

/// A run that only mirrors a T3 Code thread: the integration asked for it,
/// on the post it made for the thread. Nothing here starts or stops it.
pub(crate) fn mirrors_t3(c: &Connection, run: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs r JOIN posts p ON p.id = r.post
                       WHERE r.id = ?1 AND r.node IS NULL AND r.requested_by = r.agent AND p.author = r.agent
                         AND json_extract(p.card, '$.kind') = 't3_thread')",
        [run],
        |r| r.get(0),
    )?)
}

/// Whether the run's commission is stopped, so it may not start.
pub(crate) fn held(c: &Connection, run: &str) -> Result<bool> {
    let Some(id) = commission_of(c, run)? else {
        return Ok(false);
    };
    Ok(row(c, &id)?.is_some_and(|r| r.stopped) && !mirrors_t3(c, run)?)
}

/// Whether anything in the commission is unfinished (runs on deleted posts
/// left out, as everywhere), and whether it has any run at all.
pub(crate) fn activity(c: &Connection, commission: &str) -> Result<(bool, bool)> {
    let (mut active, mut any) = (false, false);
    for (run, _) in runs_of(c, commission)? {
        let state: Option<String> = c
            .query_row(
                "SELECT r.state FROM runs r JOIN posts p ON p.id = r.post WHERE r.id = ?1 AND p.deleted = 0",
                [&run],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(s) = state {
            any = true;
            active |= matches!(
                s.as_str(),
                "queued" | "running" | "paused" | "needs_approval"
            );
        }
    }
    Ok((active, any))
}

/// The row to write to, made empty when its `commission_set` isn't here yet.
fn stub(c: &Connection, id: &str, space: &str) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO commissions(id, space) VALUES (?1, ?2)",
        params![id, space],
    )?;
    Ok(())
}

/// Where and when an event came: space, author, the author's clock, seq.
pub(crate) struct At<'a> {
    pub space: &'a str,
    pub me: &'a str,
    pub admin: bool,
    pub ts: i64,
    pub seq: i64,
}

pub(crate) struct Fields<'a> {
    pub title: &'a str,
    pub brief: &'a str,
    pub owner: Option<&'a str>,
    pub post: Option<&'a str>,
    pub archived: bool,
    pub stopped: Option<bool>,
}

pub(crate) fn put_set(c: &Connection, id: &str, at: &At<'_>, f: &Fields<'_>) -> Result<()> {
    stub(c, id, at.space)?;
    c.execute(
        "UPDATE commissions SET created_by = ?2, created_at = ?3, created_seq = ?4
         WHERE id = ?1 AND (created_seq = 0 OR created_seq > ?4)",
        params![id, at.me, at.ts, at.seq],
    )?;
    c.execute(
        "UPDATE commissions SET title = ?2, brief = ?3, owner = ?4, post = ?5, archived = ?6,
                updated_at = ?7, seq = ?8 WHERE id = ?1 AND seq < ?8",
        params![id, f.title, f.brief, f.owner, f.post, f.archived, at.ts, at.seq],
    )?;
    if let Some(stopped) = f.stopped {
        c.execute(
            "UPDATE commissions SET stopped = ?2, stopped_by = ?3, stopped_admin = ?4, stopped_at = ?5,
                    stopped_seq = ?6 WHERE id = ?1 AND stopped_seq < ?6",
            params![id, stopped, at.me, at.admin, at.ts, at.seq],
        )?;
    }
    Ok(())
}

pub(crate) fn put_run(c: &Connection, id: &str, run: &str, on: bool, at: &At<'_>) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO commission_runs(run, commission, space) VALUES (?1, ?2, ?3)",
        params![run, id, at.space],
    )?;
    if on {
        c.execute(
            "UPDATE commission_runs SET on_seq = ?3, added_by = ?4, by_admin = ?5
             WHERE run = ?1 AND commission = ?2 AND space = ?6 AND on_seq < ?3",
            params![run, id, at.seq, at.me, at.admin, at.space],
        )?;
    } else {
        c.execute(
            "UPDATE commission_runs SET off_seq = ?3
             WHERE run = ?1 AND commission = ?2 AND space = ?4 AND off_seq < ?3",
            params![run, id, at.seq, at.space],
        )?;
    }
    Ok(())
}

pub(crate) fn put_review(
    c: &Connection,
    id: &str,
    verdict: &str,
    note: Option<&str>,
    at: &At<'_>,
) -> Result<()> {
    stub(c, id, at.space)?;
    c.execute(
        "UPDATE commissions SET review = ?2, review_by = ?3, review_note = ?4, review_at = ?5, review_seq = ?6
         WHERE id = ?1 AND review_seq < ?6",
        params![id, verdict, at.me, note, at.ts, at.seq],
    )?;
    Ok(())
}

/// What [`status_of`] looks at in a run.
struct Standing<'a> {
    state: &'a str,
    /// When its state last changed, or when it was put in, if later.
    since: i64,
}

/// A commission's state, first match wins. An acceptance covers what it was
/// given for: a run that changed state or was put in after it counts anew,
/// and a run that had failed before it doesn't.
fn status_of(r: &Row, counts: &CommissionCounts, runs: &[Standing<'_>]) -> &'static str {
    let verdict = r.review.as_deref() == Some("accepted");
    let covered = |x: &Standing<'_>| verdict && x.since < r.review_seq;
    let accepted = verdict && !runs.is_empty() && runs.iter().all(covered);
    if r.stopped && !(accepted && r.review_seq > r.stopped_seq) {
        "stopped"
    } else if counts.waiting > 0 {
        "waiting"
    } else if counts.running > 0 {
        "running"
    } else if counts.queued > 0 {
        "queued"
    } else if counts.paused > 0 {
        "paused"
    } else if counts.review > 0 {
        "review"
    } else if accepted {
        "done"
    } else if runs.iter().any(|x| x.state == "failed" && !covered(x)) {
        "failed"
    } else if counts.done > 0 || runs.iter().any(covered) {
        "done"
    } else if counts.stopped > 0 {
        "stopped"
    } else {
        "empty"
    }
}

/// A run that couldn't be changed, and why (without the error's code).
fn refusal(run: &str, e: &anyhow::Error) -> Value {
    let e = e.to_string();
    let reason = ["forbidden: ", "invalid: ", "not found: "]
        .iter()
        .find_map(|p| e.strip_prefix(p))
        .unwrap_or(&e);
    json!({ "run": run, "reason": reason })
}

impl Store {
    /// The commission a run is in, with its title.
    pub fn run_commission(&self, run: &str) -> Result<Option<CommissionRef>> {
        let Some(id) = commission_of(&self.conn, run)? else {
            return Ok(None);
        };
        Ok(row(&self.conn, &id)?
            .filter(|r| r.seq > 0)
            .map(|r| CommissionRef { id, title: r.title }))
    }

    /// Whether a run waits because its commission is stopped.
    pub fn run_held(&self, run: &str) -> Result<bool> {
        held(&self.conn, run)
    }

    /// The runs in a commission, for `runs {commission}`.
    pub(crate) fn commission_run_ids(&self, commission: &str) -> Result<Vec<String>> {
        Ok(runs_of(&self.conn, commission)?
            .into_iter()
            .map(|(r, _)| r)
            .collect())
    }

    /// Commissions in the viewer's spaces, newest activity first. Archived
    /// ones only with `archived` or when named.
    pub fn commissions(
        &self,
        viewer: &str,
        space: Option<&str>,
        commission: Option<&str>,
        archived: bool,
        status: Option<&str>,
    ) -> Result<Vec<Commission>> {
        if let Some(s) = status {
            ensure!(
                COMMISSION_STATUSES.contains(&s),
                "invalid: status {s} isn't one of {}",
                COMMISSION_STATUSES.join(", ")
            );
        }
        let ids: Vec<(String, String)> = self
            .conn
            .prepare(
                "SELECT c.id, s.name FROM commissions c
                 JOIN members m ON m.space = c.space AND m.account = ?1
                 JOIN spaces s ON s.id = c.space
                 WHERE c.seq > 0 AND (?2 IS NULL OR c.space = ?2) AND (?3 IS NULL OR c.id = ?3)
                   AND (c.archived = 0 OR ?4 OR ?3 IS NOT NULL)",
            )?
            .query_map(params![viewer, space, commission, archived], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for (id, space_name) in ids {
            let r = row(&self.conn, &id)?.ok_or_else(|| anyhow!("no such commission"))?;
            let c = self.commission_out(viewer, r, space_name)?;
            if status.is_none_or(|s| c.status == s) {
                out.push(c);
            }
        }
        out.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
        Ok(out)
    }

    fn commission_out(&self, viewer: &str, r: Row, space_name: String) -> Result<Commission> {
        let c = &self.conn;
        let runs = self.floor_runs(
            viewer,
            &FloorQuery {
                space: Some(r.space.clone()),
                commission: Some(r.id.clone()),
                limit: Some(MAX_COMMISSION_RUNS),
                ..Default::default()
            },
        )?;
        let put_in: std::collections::HashMap<String, i64> =
            runs_of(c, &r.id)?.into_iter().collect();
        let mut counts = CommissionCounts::default();
        let mut checks = ChecksSummary::default();
        let mut standing = Vec::new();
        let mut updated_at = r
            .updated_at
            .max(r.stopped_at.unwrap_or(0))
            .max(r.review_at.unwrap_or(0));
        let mut verdicts = Vec::new();
        for x in &runs {
            match x.state.as_str() {
                "queued" => counts.queued += 1,
                "running" => counts.running += 1,
                "paused" => counts.paused += 1,
                "waiting" => counts.waiting += 1,
                "review" => counts.review += 1,
                "failed" => counts.failed += 1,
                "cancelled" => counts.stopped += 1,
                _ => counts.done += 1,
            }
            let state_seq: i64 =
                c.query_row("SELECT state_seq FROM runs WHERE id = ?1", [&x.id], |q| {
                    q.get(0)
                })?;
            standing.push(Standing {
                state: &x.state,
                since: state_seq.max(put_in.get(&x.id).copied().unwrap_or(0)),
            });
            updated_at = updated_at.max(x.updated_at);
            let s = &x.checks_summary;
            checks.pass += s.pass;
            checks.fail += s.fail;
            checks.skipped += s.skipped;
            checks.running += s.running;
            checks.videos += s.videos;
            verdicts.push(s.verdict.as_str());
        }
        // Runs with no checks say nothing either way.
        let any = |v: &str| verdicts.contains(&v);
        checks.verdict = if any("fail") {
            "fail"
        } else if any("partial") {
            "partial"
        } else if any("pass") {
            "pass"
        } else {
            "none"
        }
        .into();
        let status = status_of(&r, &counts, &standing);
        // The last verdict, until work after it makes it out of date: then a
        // result is pending again, and an acceptance no longer shows.
        let newer = standing.iter().any(|x| x.since > r.review_seq);
        let review = match r.review.as_deref() {
            None | Some(_) if status == "review" && (r.review.is_none() || newer) => {
                Some(CommissionReviewOut {
                    state: "pending".into(),
                    by: None,
                    note: None,
                    at: None,
                })
            }
            None => None,
            Some("accepted") if newer => None,
            Some(v) => Some(CommissionReviewOut {
                state: v.into(),
                by: r.review_by.as_deref().map(|b| self.person(b)).transpose()?,
                note: r.review_note.clone(),
                at: r.review_at,
            }),
        };
        let post = match &r.post {
            Some(p) => c
                .query_row(
                    "SELECT id FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0",
                    params![p, r.space],
                    |x| x.get(0),
                )
                .optional()?,
            None => None,
        };
        let stopped = match r.stopped {
            true => Some(CommissionStop {
                by: r
                    .stopped_by
                    .as_deref()
                    .map(|b| self.person(b))
                    .transpose()?,
                at: r.stopped_at,
                can_resume: may_resume(c, &r, viewer)?,
            }),
            false => None,
        };
        Ok(Commission {
            status: status.into(),
            counts,
            stopped,
            review,
            post,
            checks_summary: (checks.verdict != "none").then_some(checks),
            owner: reviewer(c, &r)?.map(|o| self.person(&o)).transpose()?,
            created_by: self.person(&r.created_by)?,
            can_manage: may_manage(c, &r, viewer)?,
            can_review: may_review(c, &r, viewer)?,
            runs,
            space_name,
            updated_at,
            id: r.id,
            space: r.space,
            title: r.title,
            brief: r.brief,
            created_at: r.created_at,
            archived: r.archived,
        })
    }

    /// A commission the viewer can see.
    fn commission_row(&self, viewer: &str, id: &str) -> Result<Row> {
        let r = row(&self.conn, id)?
            .filter(|r| r.seq > 0)
            .ok_or_else(|| anyhow!("not found: no such commission"))?;
        ensure!(
            self.role(&r.space, viewer)?.is_some(),
            "not found: no such commission"
        );
        Ok(r)
    }

    fn commission_view(&self, viewer: &str, id: &str) -> Result<Commission> {
        self.commissions(viewer, None, Some(id), true, None)?
            .pop()
            .ok_or_else(|| anyhow!("not found: no such commission"))
    }

    fn not_an_agent(&self, space: &str, viewer: &str, what: &str) -> Result<()> {
        ensure!(
            !is_agent(&self.conn, space, viewer)?,
            "forbidden: an agent can't {what}"
        );
        Ok(())
    }

    /// The op that makes a commission (`space` and `title`) or changes one
    /// (`commission`; members left out keep, null clears `owner` and `post`).
    pub fn plan_commission(&self, viewer: &str, r: &Value) -> Result<FloorPlan> {
        let text = |k: &str| r[k].as_str().map(str::trim).filter(|x| !x.is_empty());
        let old = text("commission")
            .map(|id| self.commission_row(viewer, id))
            .transpose()?;
        let (id, space) = match &old {
            Some(o) => (o.id.clone(), o.space.clone()),
            None => (
                new_id("cm"),
                text("space")
                    .ok_or_else(|| anyhow!("invalid: a new commission needs a space"))?
                    .to_string(),
            ),
        };
        ensure!(
            self.role(&space, viewer)?.is_some(),
            "not found: no such space"
        );
        self.not_an_agent(&space, viewer, "make or change a commission")?;
        if let Some(o) = &old {
            ensure!(
                may_manage(&self.conn, o, viewer)?,
                "forbidden: only who made the commission, its owner or a space admin can change it"
            );
        }
        let title = match (text("title"), &old) {
            (Some(t), _) => t.to_string(),
            (None, Some(o)) => o.title.clone(),
            (None, None) => bail!("invalid: a new commission needs a title"),
        };
        let brief = match (r["brief"].as_str(), &old) {
            (Some(b), _) => b.trim().to_string(),
            (None, Some(o)) if r.get("brief").is_none_or(|b| !b.is_null()) => o.brief.clone(),
            _ => String::new(),
        };
        ensure!(
            title != UNREADABLE && brief != UNREADABLE,
            "invalid: this device can't read the commission's words, so give both title and brief to change it"
        );
        let owner = match r.get("owner") {
            None => old.as_ref().and_then(|o| o.owner.clone()),
            Some(Value::Null) => None,
            Some(_) => {
                let who = text("owner")
                    .map(|w| w.trim_start_matches('@'))
                    .ok_or_else(|| anyhow!("invalid: owner is a person"))?;
                let a = if who.starts_with("a_") {
                    self.account(who)?
                } else {
                    self.account_by_handle(who)?
                }
                .ok_or_else(|| anyhow!("not found: no one called @{who}"))?;
                ensure!(
                    self.role(&space, &a.id)?.is_some() && !is_agent(&self.conn, &space, &a.id)?,
                    "invalid: the owner must be a person in the space"
                );
                Some(a.id)
            }
        };
        let post = match r.get("post") {
            // One deleted since is dropped.
            None => match old.as_ref().and_then(|o| o.post.clone()) {
                Some(p) if self.live_post(&space, &p)? => Some(p),
                _ => None,
            },
            Some(Value::Null) => None,
            Some(_) => {
                let p = text("post").ok_or_else(|| anyhow!("invalid: post is a post's id"))?;
                ensure!(
                    self.live_post(&space, p)?,
                    "not found: no such post in this space"
                );
                Some(p.to_string())
            }
        };
        // An owner who left the space is dropped too: who made it reviews.
        let owner = match owner {
            Some(o) if self.role(&space, &o)?.is_some() => Some(o),
            _ => None,
        };
        Ok(FloorPlan {
            space,
            ops: vec![Op::CommissionSet {
                commission: id.clone(),
                title,
                brief,
                owner,
                post,
                archived: r["archived"]
                    .as_bool()
                    .or(old.as_ref().map(|o| o.archived))
                    .unwrap_or(false),
                stopped: None,
            }],
            out: json!({ "commission": id }),
        })
    }

    fn live_post(&self, space: &str, post: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0)",
            params![post, space],
            |r| r.get(0),
        )?)
    }

    /// The `commission_set` that only stops a commission or starts it again.
    fn stop_op(&self, r: &Row, stopped: bool) -> Result<Op> {
        // The event carries the words too, and mustn't wipe them.
        ensure!(
            !r.title.is_empty() && r.title != UNREADABLE && r.brief != UNREADABLE,
            "invalid: this device can't read the commission's words, so it can't sign for it; use another device, or control its runs one by one"
        );
        let keep = |p: &String| self.live_post(&r.space, p);
        Ok(Op::CommissionSet {
            commission: r.id.clone(),
            title: r.title.clone(),
            brief: r.brief.clone(),
            owner: match &r.owner {
                Some(o) if self.role(&r.space, o)?.is_some() => Some(o.clone()),
                _ => None,
            },
            post: match &r.post {
                Some(p) if keep(p)? => Some(p.clone()),
                _ => None,
            },
            archived: r.archived,
            stopped: Some(stopped),
        })
    }

    /// The ops that put runs in a commission, or take them out.
    pub fn plan_commission_run(
        &self,
        viewer: &str,
        commission: &str,
        runs: &[String],
        on: bool,
    ) -> Result<FloorPlan> {
        let r = self.commission_row(viewer, commission)?;
        self.not_an_agent(&r.space, viewer, "put runs in a commission")?;
        ensure!(
            !runs.is_empty() && runs.len() as i64 <= MAX_COMMISSION_RUNS,
            "invalid: name 1 to {MAX_COMMISSION_RUNS} runs"
        );
        ensure!(!(on && r.archived), "invalid: the commission is archived");
        let admin = self.manages(&r.space, viewer)?;
        let mut ops = Vec::new();
        let mut named: Vec<&String> = Vec::new();
        for run in runs {
            if named.contains(&run) {
                continue;
            }
            named.push(run);
            let by: Option<String> = self
                .conn
                .query_row(
                    "SELECT requested_by FROM runs WHERE id = ?1 AND space = ?2",
                    params![run, r.space],
                    |x| x.get(0),
                )
                .optional()?;
            // The same answer for a run in another space as for none.
            let by = by.ok_or_else(|| anyhow!("not found: no run {run} in this space"))?;
            ensure!(
                by == viewer || admin,
                "forbidden: only who asked for a run, or a space admin, can put it in a commission or take it out"
            );
            if (commission_of(&self.conn, run)?.as_deref() == Some(commission)) != on {
                ops.push(Op::CommissionRun {
                    commission: commission.into(),
                    run: run.clone(),
                    on,
                });
            }
        }
        Ok(FloorPlan {
            space: r.space,
            ops,
            out: json!({ "commission": commission, "runs": named, "on": on }),
        })
    }

    fn manages(&self, space: &str, viewer: &str) -> Result<bool> {
        Ok(role_of(&self.conn, space, viewer)?.is_some_and(Role::can_manage))
    }

    /// Checks that `viewer` may start new runs in the commission, and the
    /// op that starts it again first when it's stopped.
    pub(crate) fn commission_for_start(
        &self,
        viewer: &str,
        space: &str,
        commission: &str,
    ) -> Result<Option<Op>> {
        let r = self.commission_row(viewer, commission)?;
        ensure!(r.space == space, "not found: no such commission here");
        self.not_an_agent(space, viewer, "start runs in a commission")?;
        ensure!(!r.archived, "invalid: the commission is archived");
        if !r.stopped {
            return Ok(None);
        }
        ensure!(
            may_resume(&self.conn, &r, viewer)?,
            "forbidden: the commission is stopped, and you can't start it again{}",
            if r.stopped_admin {
                ": a space admin stopped it"
            } else {
                ""
            }
        );
        self.stop_op(&r, false).map(Some)
    }

    /// Whether `what` is something `commission_control` does, and the op
    /// that stops the commission or starts it again, when it needs one.
    /// Sent before the runs' own ops, so nothing starts in between.
    pub fn plan_commission_flag(
        &self,
        viewer: &str,
        commission: &str,
        what: &str,
    ) -> Result<FloorPlan> {
        let r = self.commission_row(viewer, commission)?;
        self.not_an_agent(&r.space, viewer, "control a commission")?;
        let ops = match what {
            "pause" => vec![],
            "stop" => {
                ensure!(
                    may_manage(&self.conn, &r, viewer)?,
                    "forbidden: only who made the commission, its owner or a space admin can stop it"
                );
                match r.stopped {
                    true => vec![],
                    false => vec![self.stop_op(&r, true)?],
                }
            }
            "resume" if r.stopped => {
                ensure!(
                    may_resume(&self.conn, &r, viewer)?,
                    "forbidden: {}",
                    if r.stopped_admin {
                        "a space admin stopped this commission, so only a space admin can start it again"
                    } else {
                        "only who made the commission, its owner or a space admin can start it again"
                    }
                );
                vec![self.stop_op(&r, false)?]
            }
            "resume" => vec![],
            other => bail!("invalid: do is pause, resume or stop, not {other}"),
        };
        Ok(FloorPlan {
            space: r.space,
            ops,
            out: json!({ "commission": commission }),
        })
    }

    /// `run_control` on each run `what` applies to and the viewer may
    /// control; the others, with why, in `refused`. A run already in the
    /// state asked for is in neither list.
    pub fn plan_commission_control(
        &self,
        viewer: &str,
        commission: &str,
        what: &str,
    ) -> Result<FloorPlan> {
        let r = self.commission_row(viewer, commission)?;
        self.not_an_agent(&r.space, viewer, "control a commission")?;
        let (mut ops, mut changed, mut refused) = (vec![], vec![], vec![]);
        for (run, _) in runs_of(&self.conn, commission)? {
            let Some(x) = self.run(&run)? else { continue };
            if !self.live_post(&r.space, &x.post)? {
                continue;
            }
            let applies = match what {
                "pause" => matches!(x.state.as_str(), "queued" | "running" | "needs_approval"),
                "resume" => x.state == "paused",
                "stop" => matches!(
                    x.state.as_str(),
                    "queued" | "running" | "needs_approval" | "paused"
                ),
                other => bail!("invalid: do is pause, resume or stop, not {other}"),
            };
            if !applies {
                continue;
            }
            match self.plan_run_control_in(viewer, &run, what, None, true) {
                Ok(p) => {
                    ops.extend(p.ops);
                    changed.push(run);
                }
                Err(e) => refused.push(refusal(&run, &e)),
            }
        }
        Ok(FloorPlan {
            space: r.space,
            ops,
            out: json!({ "commission": commission, "changed": changed, "refused": refused }),
        })
    }

    /// The ops that accept a commission (and every result in it waiting for
    /// a review the viewer may give) or send runs back. The commission's
    /// own verdict comes first: the host refuses to accept one with work
    /// still going on, and then nothing else is sent.
    pub fn plan_commission_review(
        &self,
        viewer: &str,
        commission: &str,
        verdict: &str,
        note: Option<&str>,
        runs: Option<&[String]>,
    ) -> Result<FloorPlan> {
        let r = self.commission_row(viewer, commission)?;
        self.not_an_agent(&r.space, viewer, "review a commission")?;
        ensure!(
            may_review(&self.conn, &r, viewer)?,
            "forbidden: only the commission's owner, or a space admin, can review it"
        );
        let view = self.commission_view(viewer, commission)?;
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        let waiting = || -> Vec<String> {
            view.runs
                .iter()
                .filter(|x| x.state == "review")
                .map(|x| x.id.clone())
                .collect()
        };
        let (verdict, targets) = match verdict {
            "accept" | "accepted" => {
                ensure!(
                    runs.is_none_or(|x| x.is_empty()),
                    "invalid: accepting takes the whole commission; use run_review for one run"
                );
                ensure!(
                    !view.runs.is_empty(),
                    "invalid: the commission has no runs to accept"
                );
                ensure!(
                    view.counts.active() == 0,
                    "invalid: {} of its runs aren't finished yet",
                    view.counts.active()
                );
                (ReviewVerdict::Accepted, waiting())
            }
            "send_back" | "sent_back" => {
                ensure!(
                    !r.stopped,
                    "invalid: the commission is stopped, so work sent back wouldn't start; resume it first"
                );
                let targets = match runs.filter(|x| !x.is_empty()) {
                    Some(list) => {
                        for run in list {
                            ensure!(
                                view.runs.iter().any(|x| x.id == *run),
                                "not found: no run {run} in this commission"
                            );
                        }
                        let mut v: Vec<String> = list.to_vec();
                        v.sort();
                        v.dedup();
                        v
                    }
                    None => waiting(),
                };
                ensure!(
                    !targets.is_empty(),
                    "invalid: no result in it is waiting for review; name the runs to send back"
                );
                (ReviewVerdict::SentBack, targets)
            }
            other => bail!("invalid: verdict is accept or send_back, not {other}"),
        };
        let word = match verdict {
            ReviewVerdict::Accepted => "accept",
            ReviewVerdict::SentBack => "send_back",
        };
        let (mut ops, mut reviewed, mut refused) = (vec![], vec![], vec![]);
        for run in targets {
            match self.plan_run_review(viewer, &run, word, note, None, vec![]) {
                Ok(p) => {
                    ops.extend(p.ops);
                    reviewed.push(run);
                }
                Err(e) => refused.push(refusal(&run, &e)),
            }
        }
        // Sending nothing back isn't a verdict.
        if verdict == ReviewVerdict::Accepted || !reviewed.is_empty() {
            ops.insert(
                0,
                Op::CommissionReview {
                    commission: commission.into(),
                    verdict,
                    note: note.map(str::to_string),
                },
            );
        }
        Ok(FloorPlan {
            space: r.space,
            ops,
            out: json!({ "commission": commission, "reviewed": reviewed, "refused": refused }),
        })
    }
}
