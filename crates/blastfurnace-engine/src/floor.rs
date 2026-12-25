// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Forge Floor (feature `floor`): every agent run the viewer can see, across
//! spaces, in one place; and the ops that start, control and review runs.
//!
//! Runs are signed events (`run_set`, `run_review`, `run_artifacts`), so
//! nothing here changes anything: the `plan_*` functions say which ops to
//! sign, and the caller (an app's own device, or the web client after the
//! server prepared them) signs and sends them. The rules every replica
//! enforces are in `apply.rs`; these check first, for clear errors.

use crate::{Person, Store};
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_proto::{
    new_id, CommentKind, Op, PostType, ReviewAt, ReviewNote, ReviewVerdict, Role, RunArtifact,
    RunLeft, RunState, RunStep, RunWorktree,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// What to list. Every field narrows; none lists everything, newest
/// activity first.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FloorQuery {
    #[serde(default)]
    pub space: Option<String>,
    /// active (queued, running, paused, waiting), queued, running, paused,
    /// waiting, done, failed, cancelled or review.
    #[serde(default)]
    pub state: Option<String>,
    /// An account id or handle.
    #[serde(default)]
    pub agent: Option<String>,
    /// Only runs the viewer asked for.
    #[serde(default)]
    pub mine: bool,
    /// A node (device id).
    #[serde(default)]
    pub node: Option<String>,
    /// 1 to 200; 50 when left out.
    #[serde(default)]
    pub limit: Option<i64>,
    /// A run's `seq` from the last page: only runs with older activity.
    #[serde(default)]
    pub before: Option<i64>,
    /// Only the runs in this commission (feature `commissions`).
    #[serde(default)]
    pub commission: Option<String>,
}

/// A run as Forge Floor shows it.
#[derive(Debug, Clone, Serialize)]
pub struct FloorRun {
    pub id: String,
    pub post: String,
    pub post_title: String,
    pub space: String,
    pub space_name: String,
    pub agent: Person,
    pub requested_by: Person,
    /// queued, running, paused, waiting, done, failed, cancelled or review.
    pub state: String,
    pub steps: Value,
    pub summary: Option<String>,
    pub request_comment: Option<String>,
    pub result_comment: Option<String>,
    pub node: Option<String>,
    pub node_name: Option<String>,
    /// apprentice, claude-code, codex, t3, or the node's own runner name.
    pub runner: String,
    pub started_at: i64,
    pub updated_at: i64,
    /// The host's sequence number of the run's latest change: the cursor
    /// for `before`.
    pub seq: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<FloorReview>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<RunArtifact>,
    /// The run's checks at a glance (feature `run.checks`).
    pub checks_summary: crate::ChecksSummary,
    /// The commission it's in (feature `commissions`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commission: Option<crate::CommissionRef>,
    /// The sandbox it works in, and what it left (feature `sandboxes`).
    #[serde(flatten)]
    pub work: RunWork,
    /// Queued, and waiting because its commission is stopped.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// Started by automatic routing (feature `routing`): @furnace asked on
    /// someone else's message.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub routed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FloorReview {
    /// pending, accepted or sent_back.
    pub state: String,
    pub by: Option<Person>,
    pub note: Option<String>,
    pub at: Option<i64>,
    /// With sent_back: the check, evidence and moment it points at, and
    /// the app link to it (feature `run.checks`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point: Option<Value>,
}

/// A run's sandbox as runs show it (feature `sandboxes`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RunSandboxRef {
    /// `sb_…`.
    pub id: String,
    pub provider_name: String,
    pub local: bool,
    pub state: String,
    pub ends_at: Option<i64>,
    pub skills: Vec<String>,
}

/// Where a run works and the work it left.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct RunWork {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<RunSandboxRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<RunLeft>,
    /// What its node enforced (feature `isolation`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enforced: Option<serde_json::Value>,
    /// Its own working copy on its node (feature `worktrees`). `path` is
    /// only ever added by the node's own client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<RunWorktree>,
}

/// An agent's policy in a space (feature `isolation`), as every replica
/// holds it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentPolicyRow {
    pub space: String,
    pub agent: String,
    pub policy: blastfurnace_proto::policy::Policy,
    pub set_by: String,
    pub updated_at: i64,
}

/// The start of the runner names a node offers sandboxes under.
pub const SANDBOX_RUNNER: &str = "sandbox";

/// Ops for the caller to sign, in order, in `space`, and what to answer.
#[derive(Debug, Clone)]
pub struct FloorPlan {
    pub space: String,
    pub ops: Vec<Op>,
    pub out: Value,
}

impl FloorPlan {
    /// The same plan with the run ids it made replaced, in order, by
    /// `runs` (the ids a server reserved sandboxes for).
    pub fn with_runs(mut self, runs: &[String]) -> Result<FloorPlan> {
        let old: Vec<String> = serde_json::from_value(self.out["runs"].clone())?;
        ensure!(
            old.len() == runs.len(),
            "the server reserved another number of runs"
        );
        for op in &mut self.ops {
            if let Op::RunSet { run, .. } | Op::CommissionRun { run, .. } = op {
                if let Some(i) = old.iter().position(|o| o == run) {
                    *run = runs[i].clone();
                }
            }
        }
        self.out["runs"] = json!(runs);
        Ok(self)
    }
}

/// The runner a node's runner name stands for.
pub fn runner_name(runners: &[String]) -> String {
    let Some(r) = runners.first() else {
        return "apprentice".into();
    };
    let l = r.to_ascii_lowercase();
    match l.as_str() {
        "claude-code" | "claude_code" | "claudecode" => "claude-code".into(),
        "codex" | "codex-cli" => "codex".into(),
        "t3" | "t3-code" | "t3code" | "t3_code" => "t3".into(),
        // The server's own AI, by provider, is the Apprentice.
        "apprentice" | "claude" | "anthropic" | "openai-compatible" | "vibeproxy" | "none" => {
            "apprentice".into()
        }
        _ => l,
    }
}

/// The runner a run on a node shows: the node's ACP agent named after the
/// run's Apprentice (`acp:<handle>`) when it has one, else
/// [`runner_name`].
pub fn runner_for(runners: &[String], agent_handle: &str) -> String {
    let own = format!("acp:{}", agent_handle.to_ascii_lowercase());
    match runners.iter().find(|r| r.to_ascii_lowercase() == own) {
        Some(_) => own,
        None => runner_name(runners),
    }
}

/// The state Forge Floor shows for a stored run state.
fn shown_state(state: &str, pending_review: bool) -> String {
    match state {
        "needs_approval" => "waiting".into(),
        "stopped" => "cancelled".into(),
        "done" if pending_review => "review".into(),
        s => s.into(),
    }
}

/// The SQL for a state filter (on `runs r`).
fn state_clause(state: Option<&str>) -> Result<&'static str> {
    const PENDING: &str = "r.state = 'done' AND r.review IS NULL AND r.result_comment IS NOT NULL";
    Ok(match state.unwrap_or("") {
        "" | "all" => "1",
        "active" => "r.state IN ('queued', 'running', 'paused', 'needs_approval')",
        "queued" => "r.state = 'queued'",
        "running" => "r.state = 'running'",
        "paused" => "r.state = 'paused'",
        "waiting" | "needs_approval" => "r.state = 'needs_approval'",
        "done" => "r.state = 'done' AND (r.review IS NOT NULL OR r.result_comment IS NULL)",
        "failed" => "r.state = 'failed'",
        "cancelled" | "stopped" => "r.state = 'stopped'",
        "review" => PENDING,
        other => bail!(
            "invalid: state {other} isn't one of active, queued, running, paused, waiting, done, failed, cancelled, review"
        ),
    })
}

type RawRun = (
    (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    ),
    (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ),
    (Option<String>, i64, i64, i64),
    (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        String,
        Option<String>,
    ),
);

impl Store {
    /// Runs in every space the viewer is in, newest activity first.
    pub fn floor_runs(&self, viewer: &str, q: &FloorQuery) -> Result<Vec<FloorRun>> {
        let agent = match q.agent.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(a) if a.starts_with("a_") => Some(a.to_string()),
            Some(h) => Some(
                self.account_by_handle(h.trim_start_matches('@'))?
                    .map(|a| a.id)
                    .ok_or_else(|| anyhow!("not found: no one called @{h}"))?,
            ),
        };
        let limit = q.limit.unwrap_or(50).clamp(1, 200);
        let sql = format!(
            "SELECT r.id, r.post, p.title, r.space, s.name, r.agent, r.requested_by, r.state,
                    r.steps, r.summary, r.request_comment, r.result_comment, r.node, n.name,
                    n.runners, r.created_at, r.updated_at, r.seq,
                    r.review, r.review_by, r.review_note, r.review_at, r.artifacts, r.review_point
             FROM runs r
             JOIN members m ON m.space = r.space AND m.account = ?1
             JOIN posts p ON p.id = r.post
             JOIN spaces s ON s.id = r.space
             LEFT JOIN nodes n ON n.space = r.space AND n.device = r.node
             WHERE p.deleted = 0
               AND (?2 IS NULL OR r.space = ?2)
               AND (?3 IS NULL OR r.agent = ?3)
               AND (?4 = 0 OR r.requested_by = ?1)
               AND (?5 IS NULL OR r.node = ?5)
               AND (?6 IS NULL OR r.seq < ?6)
               AND (?8 IS NULL OR r.id IN (SELECT value FROM json_each(?8)))
               AND {}
             ORDER BY r.seq DESC LIMIT ?7",
            state_clause(q.state.as_deref())?
        );
        let within = match &q.commission {
            Some(c) => Some(serde_json::to_string(&self.commission_run_ids(c)?)?),
            None => None,
        };
        let mut st = self.conn.prepare(&sql)?;
        let rows: Vec<RawRun> = st
            .query_map(
                params![viewer, q.space, agent, q.mine, q.node, q.before, limit, within],
                |r| {
                    Ok((
                        (
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ),
                        (
                            r.get(8)?,
                            r.get(9)?,
                            r.get(10)?,
                            r.get(11)?,
                            r.get(12)?,
                            r.get(13)?,
                        ),
                        (r.get(14)?, r.get(15)?, r.get(16)?, r.get(17)?),
                        (
                            r.get(18)?,
                            r.get(19)?,
                            r.get(20)?,
                            r.get(21)?,
                            r.get(22)?,
                            r.get(23)?,
                        ),
                    ))
                },
            )?
            .collect::<Result<_, _>>()?;
        rows.into_iter().map(|raw| self.floor_run(raw)).collect()
    }

    fn floor_run(&self, raw: RawRun) -> Result<FloorRun> {
        let (
            (id, post, post_title, space, space_name, agent, by, state),
            (steps, summary, request_comment, result_comment, node, node_name),
            (runners, started_at, updated_at, seq),
            (review, review_by, review_note, review_at, artifacts, point),
        ) = raw;
        let pending = state == "done" && review.is_none() && result_comment.is_some();
        let review = if pending {
            Some(FloorReview {
                state: "pending".into(),
                by: None,
                note: None,
                at: None,
                point: None,
            })
        } else {
            match review {
                Some(r) => Some(FloorReview {
                    state: r,
                    by: review_by.map(|b| self.person(&b)).transpose()?,
                    note: review_note,
                    at: review_at,
                    point: point
                        .as_deref()
                        .and_then(|p| serde_json::from_str::<blastfurnace_proto::ReviewAt>(p).ok())
                        .map(|p| {
                            let mut v = json!(p);
                            v["link"] = json!(p.link(&id));
                            v
                        }),
                }),
                None => None,
            }
        };
        let runners: Vec<String> = runners
            .and_then(|r| serde_json::from_str(&r).ok())
            .unwrap_or_default();
        let mut arts: Vec<RunArtifact> = serde_json::from_str(&artifacts).unwrap_or_default();
        if let Some(rc) = &result_comment {
            arts.push(RunArtifact {
                kind: "result".into(),
                title: "Result".into(),
                url: None,
                post: None,
                comment: Some(rc.clone()),
                file: None,
                sha256: None,
            });
        }
        // Change posts that name the run, or the agent's that name its post.
        let mut st = self.conn.prepare(
            "SELECT id, title FROM posts
             WHERE space = ?1 AND post_type = 'change' AND deleted = 0 AND created_at >= ?2
               AND (instr(body, ?3) > 0 OR (author = ?4 AND instr(body, ?5) > 0))
             ORDER BY seq LIMIT 20",
        )?;
        let changes: Vec<(String, String)> = st
            .query_map(params![space, started_at, id, agent, post], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        for (p, title) in changes {
            if !arts.iter().any(|a| a.post.as_deref() == Some(p.as_str())) {
                arts.push(RunArtifact {
                    kind: "change_post".into(),
                    title,
                    url: None,
                    post: Some(p),
                    comment: None,
                    file: None,
                    sha256: None,
                });
            }
        }
        arts.extend(self.run_file_artifacts(&id)?);
        let agent = self.person(&agent)?;
        let checks_summary = self.checks_summary(&id)?;
        let commission = self.run_commission(&id)?;
        let held = commission.is_some() && state == "queued" && self.run_held(&id)?;
        let routed = self.run_routed(&by, request_comment.as_deref())?;
        Ok(FloorRun {
            routed,
            work: self.run_work(&id)?,
            commission,
            held,
            state: shown_state(&state, pending),
            runner: runner_for(&runners, &agent.handle),
            agent,
            requested_by: self.person(&by)?,
            steps: serde_json::from_str(&steps).unwrap_or_default(),
            id,
            post,
            post_title,
            space,
            space_name,
            summary,
            request_comment,
            result_comment,
            node,
            node_name,
            started_at,
            updated_at,
            seq,
            review,
            artifacts: arts,
            checks_summary,
        })
    }

    /// Files a run left, as artifacts. The hook for file attachments: when a
    /// store of attached files exists, list the run's here (kind `file`).
    fn run_file_artifacts(&self, _run: &str) -> Result<Vec<RunArtifact>> {
        Ok(vec![])
    }

    /// Finished runs waiting for the viewer's review.
    pub fn review_inbox(&self, viewer: &str) -> Result<Vec<FloorRun>> {
        self.floor_runs(
            viewer,
            &FloorQuery {
                state: Some("review".into()),
                mine: true,
                limit: Some(200),
                ..Default::default()
            },
        )
    }

    /// One run as Forge Floor shows it, if the viewer can see it.
    pub fn floor_run_by_id(&self, viewer: &str, run: &str) -> Result<Option<FloorRun>> {
        let seq: Option<i64> = self
            .conn
            .query_row("SELECT seq FROM runs WHERE id = ?1", [run], |r| r.get(0))
            .optional()?;
        let Some(seq) = seq else { return Ok(None) };
        let space: String =
            self.conn
                .query_row("SELECT space FROM runs WHERE id = ?1", [run], |r| r.get(0))?;
        Ok(self
            .floor_runs(
                viewer,
                &FloorQuery {
                    space: Some(space),
                    before: Some(seq + 1),
                    limit: Some(200),
                    ..Default::default()
                },
            )?
            .into_iter()
            .find(|r| r.id == run))
    }

    /// The sandbox a run works in, and what it left.
    pub fn run_work(&self, run: &str) -> Result<RunWork> {
        type R = (
            String,
            String,
            bool,
            String,
            Option<i64>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: Option<R> = self
            .conn
            .query_row(
                "SELECT sandbox, name, local, state, ends_at, skills, work_left, enforced, worktree FROM run_sandboxes WHERE run = ?1",
                [run],
                |r| {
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
                    ))
                },
            )
            .optional()?;
        Ok(match row {
            None => RunWork::default(),
            Some((id, provider_name, local, state, ends_at, skills, left, enforced, worktree)) => {
                RunWork {
                    // `iso_…` is a run kept apart on its node: no sandbox of its
                    // own to show, only what was enforced.
                    sandbox: (!(local && id.starts_with("iso_"))).then(|| RunSandboxRef {
                        id,
                        provider_name,
                        local,
                        state,
                        ends_at,
                        skills: serde_json::from_str(&skills).unwrap_or_default(),
                    }),
                    left: left.and_then(|l| serde_json::from_str(&l).ok()),
                    enforced: enforced.and_then(|l| serde_json::from_str(&l).ok()),
                    worktree: worktree.and_then(|l| serde_json::from_str(&l).ok()),
                }
            }
        })
    }

    /// Agents' policies (feature `isolation`): in a space, or one agent's.
    pub fn agent_policies(&self, space: &str, agent: Option<&str>) -> Result<Vec<AgentPolicyRow>> {
        let mut q = self.conn.prepare(
            "SELECT space, agent, policy, set_by, updated_at FROM agent_policies
             WHERE space = ?1 AND (?2 IS NULL OR agent = ?2) ORDER BY agent",
        )?;
        let rows = q
            .query_map(rusqlite::params![space, agent], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(space, agent, p, set_by, updated_at)| AgentPolicyRow {
                space,
                agent,
                policy: serde_json::from_str(&p).unwrap_or_default(),
                set_by,
                updated_at,
            })
            .collect())
    }

    /// The accepting node in a space with the least work on it. One that
    /// offers sandboxes only takes no other runs.
    pub fn pick_node(&self, space: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT n.device FROM nodes n WHERE n.space = ?1 AND n.accepting = 1
                   AND (n.runners = '[]' OR EXISTS (SELECT 1 FROM json_each(n.runners) j WHERE j.value NOT LIKE 'sandbox%'))
                 ORDER BY (SELECT count(*) FROM runs r WHERE r.node = n.device AND r.space = n.space
                           AND r.state IN ('queued', 'running', 'paused')), n.updated_at DESC
                 LIMIT 1",
                [space],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn viewer_role(&self, space: &str, viewer: &str) -> Result<Option<Role>> {
        Ok(match self.role(space, viewer)? {
            Some(r) => Some(serde_json::from_value(Value::String(r))?),
            None => None,
        })
    }

    /// The ops that pause, resume, stop or retry a run. `node` (retry only)
    /// is a device id or "any"; left out, the run stays where it was.
    pub fn plan_run_control(
        &self,
        viewer: &str,
        run: &str,
        what: &str,
        node: Option<&str>,
    ) -> Result<FloorPlan> {
        self.plan_run_control_in(viewer, run, what, node, false)
    }

    /// `whole`: as part of `commission_control`, which has its own word on
    /// whether the commission is stopped.
    pub(crate) fn plan_run_control_in(
        &self,
        viewer: &str,
        run: &str,
        what: &str,
        node: Option<&str>,
        whole: bool,
    ) -> Result<FloorPlan> {
        let r = self
            .run(run)?
            .ok_or_else(|| anyhow!("not found: no such run"))?;
        let space: String =
            self.conn
                .query_row("SELECT space FROM runs WHERE id = ?1", [run], |x| x.get(0))?;
        let role = self
            .viewer_role(&space, viewer)?
            .ok_or_else(|| anyhow!("not found: no such run"))?;
        let node_owner: Option<String> = match &r.node {
            Some(n) => self
                .conn
                .query_row(
                    "SELECT account FROM nodes WHERE space = ?1 AND device = ?2",
                    params![space, n],
                    |x| x.get(0),
                )
                .optional()?,
            None => None,
        };
        ensure!(
            r.requested_by.id == viewer
                || crate::apply::routed_for(&self.conn, run, &r.requested_by.id, viewer)?
                || role.can_manage()
                || node_owner.as_deref() == Some(viewer),
            "forbidden: only who asked for the run (or wrote the message routing answered), a space admin or the node's owner can control it"
        );
        ensure!(
            !crate::commissions::mirrors_t3(&self.conn, run)?,
            "invalid: this run follows a T3 Code thread, so control it in T3 Code, or with Deny and stop on the thread's post"
        );
        ensure!(
            whole || !matches!(what, "resume" | "retry") || !self.run_held(run)?,
            "invalid: the run's commission is stopped; resume the commission, or take the run out of it first"
        );
        let st = r.state.as_str();
        let steps: Vec<RunStep> = serde_json::from_value(r.steps.clone()).unwrap_or_default();
        let (state, steps, node) = match what {
            "pause" => {
                ensure!(
                    matches!(st, "queued" | "running" | "needs_approval"),
                    "invalid: only a queued, running or waiting run can be paused (it's {})",
                    shown_state(st, false)
                );
                (RunState::Paused, steps, None)
            }
            "resume" => {
                ensure!(st == "paused", "invalid: the run isn't paused");
                (RunState::Queued, steps, None)
            }
            "stop" => {
                ensure!(
                    matches!(st, "queued" | "running" | "needs_approval" | "paused"),
                    "invalid: the run has already finished"
                );
                (RunState::Stopped, steps, None)
            }
            "retry" => {
                ensure!(
                    matches!(st, "failed" | "stopped" | "done"),
                    "invalid: only a finished, failed or cancelled run can be tried again"
                );
                let node =
                    match node {
                        Some("any") => Some(self.pick_node(&space)?.ok_or_else(|| {
                            anyhow!("invalid: no node is taking work in this space")
                        })?),
                        Some(n) => Some(n.to_string()),
                        None => None,
                    };
                (RunState::Queued, vec![], node)
            }
            other => bail!("invalid: do is pause, resume, stop or retry, not {other}"),
        };
        let shown = shown_state(serde_json::to_value(state)?.as_str().unwrap_or(""), false);
        Ok(FloorPlan {
            space,
            ops: vec![Op::RunSet {
                run: r.id.clone(),
                post: r.post.clone(),
                request_comment: None,
                agent: r.agent.id.clone(),
                state,
                steps,
                summary: None,
                result_comment: None,
                node,
            }],
            out: json!({ "run": r.id, "state": shown }),
        })
    }

    /// The ops that ask several agents at once: a Request post (unless
    /// `post` is given), one comment mentioning them all, and a queued run
    /// for each. `node` is a device id, "any" (the least busy accepting
    /// node), or left out (the least busy one if there is one, else no
    /// node: the agent's own account takes it). With `commission` the runs
    /// start in it: a stopped one is started again first, by someone who may.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_agent_start(
        &self,
        viewer: &str,
        space: &str,
        ask: &str,
        agents: &[String],
        node: Option<&str>,
        title: Option<&str>,
        post: Option<&str>,
        commission: Option<&str>,
    ) -> Result<FloorPlan> {
        ensure!(
            self.viewer_role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        let ask = ask.trim();
        ensure!(!ask.is_empty(), "invalid: say what to do (ask)");
        ensure!(
            !agents.is_empty() && agents.len() <= 10,
            "invalid: name 1 to 10 agents"
        );
        let mut picked: Vec<(String, String)> = Vec::new();
        for a in agents {
            let a = a.trim().trim_start_matches('@');
            let info = if a.starts_with("a_") {
                self.account(a)?
            } else {
                self.account_by_handle(a)?
            }
            .ok_or_else(|| anyhow!("not found: no one called @{a}"))?;
            ensure!(info.agent, "invalid: @{} isn't an agent", info.handle);
            ensure!(
                self.role(space, &info.id)?.is_some(),
                "invalid: @{} isn't in this space",
                info.handle
            );
            if !picked.iter().any(|(id, _)| *id == info.id) {
                picked.push((info.id, info.handle));
            }
        }
        let node = match node {
            Some("any") => Some(
                self.pick_node(space)?
                    .ok_or_else(|| anyhow!("invalid: no node is taking work in this space"))?,
            ),
            Some(n) => Some(n.to_string()),
            None => self.pick_node(space)?,
        };
        let mut ops: Vec<Op> = match commission {
            Some(c) => self
                .commission_for_start(viewer, space, c)?
                .into_iter()
                .collect(),
            None => vec![],
        };
        let post = match post {
            Some(p) => {
                let ok: Option<(String, bool)> = self
                    .conn
                    .query_row("SELECT space, deleted FROM posts WHERE id = ?1", [p], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                ensure!(
                    ok.is_some_and(|(s, d)| s == space && !d),
                    "not found: no such post in this space"
                );
                p.to_string()
            }
            None => {
                let p = new_id("p");
                let title = match title.map(str::trim).filter(|t| !t.is_empty()) {
                    Some(t) => t.to_string(),
                    None => {
                        let line = ask.lines().next().unwrap_or(ask).trim();
                        let mut t: String = line.chars().take(80).collect();
                        if line.chars().count() > 80 {
                            t.push('…');
                        }
                        t
                    }
                };
                ops.push(Op::PostCreate {
                    post: p.clone(),
                    title,
                    body: ask.to_string(),
                    post_type: PostType::Request,
                    no_bump: false,
                    card: None,
                });
                p
            }
        };
        let comment = new_id("c");
        let mentions: Vec<String> = picked.iter().map(|(_, h)| format!("@{h}")).collect();
        ops.push(Op::CommentCreate {
            comment: comment.clone(),
            post: post.clone(),
            parent: None,
            body: format!("{} {ask}", mentions.join(" ")),
            comment_kind: CommentKind::Comment,
            anchor: None,
            card: None,
        });
        let mut runs = Vec::new();
        for (agent, _) in &picked {
            let run = new_id("r");
            // Before the run itself, so it's never seen outside.
            if let Some(c) = commission {
                ops.push(Op::CommissionRun {
                    commission: c.into(),
                    run: run.clone(),
                    on: true,
                });
            }
            ops.push(Op::RunSet {
                run: run.clone(),
                post: post.clone(),
                request_comment: Some(comment.clone()),
                agent: agent.clone(),
                state: RunState::Queued,
                steps: vec![],
                summary: None,
                result_comment: None,
                node: node.clone(),
            });
            runs.push(run);
        }
        Ok(FloorPlan {
            space: space.to_string(),
            ops,
            out: {
                let mut out =
                    json!({ "post": post, "comment": comment, "runs": runs, "node": node });
                if let Some(c) = commission {
                    out["commission"] = json!(c);
                }
                out
            },
        })
    }

    /// The ops that accept a finished run's result or send it back: sending
    /// back adds the note as a new request comment (a reply to the result)
    /// and queues the run again.
    pub fn plan_run_review(
        &self,
        viewer: &str,
        run: &str,
        verdict: &str,
        note: Option<&str>,
        at: Option<ReviewAt>,
        notes: Vec<ReviewNote>,
    ) -> Result<FloorPlan> {
        let r = self
            .run(run)?
            .ok_or_else(|| anyhow!("not found: no such run"))?;
        let space: String =
            self.conn
                .query_row("SELECT space FROM runs WHERE id = ?1", [run], |x| x.get(0))?;
        let role = self
            .viewer_role(&space, viewer)?
            .ok_or_else(|| anyhow!("not found: no such run"))?;
        ensure!(
            r.requested_by.id == viewer || role.can_manage(),
            "forbidden: only who asked for the run, or a space admin, can review it"
        );
        ensure!(
            r.state == "done" && r.result_comment.is_some(),
            "invalid: only a finished run with a result can be reviewed"
        );
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        let at = at.filter(|a| !a.is_empty());
        ensure!(
            notes.is_empty() || matches!(verdict, "send_back" | "sent_back"),
            "invalid: notes go with sending the run back"
        );
        // The agent reads them in the comment, like the rest of the ask.
        let mut remarks = String::new();
        for n in &notes {
            n.validate().map_err(|e| anyhow!("invalid: notes: {e}"))?;
            let lines = match n.end_line.filter(|e| *e != n.line) {
                Some(e) => format!("{}-{e}", n.line),
                None => n.line.to_string(),
            };
            let before = if n.side == "old" {
                " (before the change)"
            } else {
                ""
            };
            remarks.push_str(&format!(
                "\n\n`{}:{lines}`{before}: {}",
                n.path.replace('`', "'"),
                n.text.trim()
            ));
        }
        // Where the reviewer points: a check on this run, a piece of its
        // evidence and a moment in it (feature `run.checks`).
        let mut pointer = String::new();
        if let Some(a) = &at {
            ensure!(
                matches!(verdict, "send_back" | "sent_back"),
                "invalid: at points at a moment only when sending the run back"
            );
            ensure!(
                a.check.is_some() || a.evidence.is_none(),
                "invalid: at.evidence needs at.check"
            );
            let mut label = String::from("Look here");
            if let Some(c) = &a.check {
                let checks = self.run_checks(viewer, run)?;
                let ck = checks
                    .checks
                    .iter()
                    .find(|x| x.id == *c)
                    .ok_or_else(|| anyhow!("not found: no check {c} on this run"))?;
                label = ck.name.clone();
                if let Some(i) = a.evidence {
                    let e = ck
                        .evidence
                        .get(i as usize)
                        .ok_or_else(|| anyhow!("not found: the check has no evidence {i}"))?;
                    if !e.title.is_empty() {
                        label = format!("{label}: {}", e.title);
                    }
                    if let (Some(t), Some(d)) = (a.t_ms, e.duration_ms) {
                        ensure!(t <= d, "invalid: at.t_ms is past the end of the recording");
                    }
                }
            }
            if let Some(t) = a.t_ms {
                let secs = t / 1000;
                label = format!("{label} at {}:{:02}.{:03}", secs / 60, secs % 60, t % 1000);
            }
            let label: String = label
                .chars()
                .map(|c| if matches!(c, '[' | ']') { ' ' } else { c })
                .collect();
            pointer = format!("\n\n[{label}]({})", a.link(&r.id));
        }
        let mut ops = Vec::new();
        let (verdict, request_comment, state) = match verdict {
            "accept" | "accepted" => (ReviewVerdict::Accepted, None, "done"),
            "send_back" | "sent_back" => {
                ensure!(
                    !self.run_held(run)?,
                    "invalid: the run's commission is stopped, so work sent back wouldn't start; resume the commission first"
                );
                let c = new_id("c");
                ops.push(Op::CommentCreate {
                    comment: c.clone(),
                    post: r.post.clone(),
                    parent: r.result_comment.clone(),
                    body: format!(
                        "@{} {}{remarks}{pointer}",
                        r.agent.handle,
                        note.unwrap_or(if notes.is_empty() {
                            "Please take another look."
                        } else {
                            "Please look at these lines."
                        })
                    ),
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: None,
                });
                (ReviewVerdict::SentBack, Some(c), "queued")
            }
            other => bail!("invalid: verdict is accept or send_back, not {other}"),
        };
        ops.push(Op::RunReview {
            run: r.id.clone(),
            verdict,
            note: note.map(str::to_string),
            request_comment: request_comment.clone(),
            at: at.clone(),
            notes,
        });
        Ok(FloorPlan {
            space,
            ops,
            out: json!({
                "run": r.id,
                "state": state,
                "review": serde_json::to_value(verdict)?,
                "request_comment": request_comment,
                "at": at.as_ref().map(|a| json!({"check": a.check, "evidence": a.evidence, "t_ms": a.t_ms, "link": a.link(&r.id)})),
            }),
        })
    }
}
