// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! One run over ACP: `initialize`, `session/new` in the run's folder,
//! `session/prompt` with the ask, and everything the agent sends meanwhile.
//!
//! - `session/update`: plan entries become the run's steps, tool calls more
//!   steps after them, agent message chunks the answer (the text after the
//!   last tool call). Steps are signed at most every two seconds.
//! - `session/request_permission`: the node's policy allows or denies by
//!   tool kind, or asks: a comment with an `acp_permission` card on the run's
//!   post (a `run_permission` button per option) and the run `needs_approval`
//!   until who asked or a reviewer answers, or the time runs out (denied).
//! - `fs/*` and `terminal/*`: served inside the run's folder ([`super::sandbox`]).
//!
//! A run borrowed through a lent AI (feature `ai.lend`, [`work_lent`])
//! goes by the offer's tool policy instead: `read_only` allows only
//! read-only kinds, `allow_edits` also file edits inside the run's folder
//! (never commands), and `ask_lender` (the default) asks on the run's post
//! with a nudge to the lender, and only the lender's answer counts; the
//! borrower sees the request but can't answer it. The run is also cut off
//! at the offer's time limit (failed, "Ran past its time limit").
//!
//! Talking to it while it works (feature `run.chat`): messages for the run
//! (`run_say`, comments with a `run_message` card by who may answer) are
//! handed to the agent as a new `session/prompt` when its turn ends, or
//! at once with `now` (the turn is cancelled first). A turn that ends
//! with a question (its last line ends in `?`) is posted as a
//! `run_question` comment, and the run waits (`needs_approval`) up to
//! `question_timeout_secs` for an answer before it finishes as it is.
//!
//! Every two seconds the node looks at the run: paused suspends the agent's
//! process group (and its terminals), resumed continues it, stopped or
//! handed on sends `session/cancel`, answers a waiting permission request
//! `cancelled`, gives the agent five seconds and ends the group, reporting
//! nothing more.

use super::rpc::{Conn, Incoming, INTERNAL_ERROR, INVALID_PARAMS, METHOD_NOT_FOUND, NOT_FOUND};
use super::sandbox::{Sandbox, Terminals};
use super::{
    AcpConfig, AgentConfig, ANSWER_CARD, MESSAGE_CARD, PERMISSION_CARD, PROTOCOL_VERSION,
    QUESTION_CARD,
};
use crate::secrets::{desk::Desk, scrub};
use crate::Client;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How often the node looks at the run (pause, stop, answers).
const CHECK: Duration = Duration::from_secs(2);
/// How long `initialize` and `session/new` may take.
const SETUP: Duration = Duration::from_secs(120);
/// How long a stopped agent has to wind down.
const GRACE: Duration = Duration::from_secs(5);
/// The most of an answer that goes into a reply.
const MAX_OUTPUT: usize = 60_000;
/// Variables of the node's own environment every agent gets.
const BASE_ENV: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "TERM", "LANG", "LC_ALL",
];

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed,
    /// Stopped or handed on while it ran: nothing was reported.
    Stopped,
}

#[derive(Debug, Clone)]
struct Tool {
    id: String,
    title: String,
    kind: String,
    status: String,
    /// In a Docker Agent team: the member at work when it was called.
    member: Option<String>,
}

#[derive(Debug, Clone)]
struct Opt {
    id: String,
    name: String,
    kind: String,
}

struct Waiting {
    rpc: Value,
    comment: String,
    options: Vec<Opt>,
    title: String,
    deadline: Instant,
    /// The run has been seen `needs_approval` since we asked.
    seen: bool,
}

enum Wait {
    Answer(Value),
    Error(Value),
    Stopped,
    Quit,
}

/// What the run's owner wants now.
enum Control {
    Go(String),
    Hold,
    Drop,
}

/// A borrowed run's terms, from the server's `ai_borrow_check` answer.
struct Lent {
    /// The lender: the only one whose answer to a permission request counts.
    lender: String,
    /// ask_lender, read_only or allow_edits.
    tools: String,
    /// "Agent of @mai, on @ken's AI": the reply starts with it.
    attribution: String,
}

struct Driver<'a> {
    c: &'a Client,
    lent: Option<Lent>,
    /// When a borrowed run must stop.
    deadline: Option<Instant>,
    timed_out: bool,
    cfg: &'a AcpConfig,
    agent: &'a AgentConfig,
    run: &'a Value,
    run_id: String,
    post: String,
    conn: Conn,
    sb: Sandbox,
    terms: Terminals,
    env: Vec<(String, String)>,
    session: Option<String>,
    prompt_id: Option<u64>,
    plan: Vec<(String, String)>,
    tools: Vec<Tool>,
    segments: Vec<String>,
    cur: String,
    dirty: bool,
    last_check: Instant,
    held: bool,
    waiting: Option<Waiting>,
    queue: VecDeque<(Value, Value)>,
    waiters: Vec<(Value, Value)>,
    log: Vec<Value>,
    /// What the agent says the session cost: amount and currency.
    cost: Option<(f64, String)>,
    /// Who in a Docker Agent team is at work, when it is one.
    team: Option<super::docker::Team>,
    /// Messages for the agent not yet handed over: (who, text).
    inbox: Vec<(String, String)>,
    /// The newest message comment already read.
    said_seq: i64,
    /// A message asked for now, and the turn was cancelled for it.
    cut_short: bool,
    /// Waiting for an answer to the agent's question, until then.
    asking: Option<Instant>,
    /// Where it asks for secrets (feature `agents.secret_requests`).
    desk: Rc<RefCell<Option<Desk<'a>>>>,
    iso: std::sync::Arc<crate::isolation::Wrapper>,
    space: String,
    /// Where the agent reaches its MCP servers when nothing holds the run to
    /// a port, and the session they are asked with.
    mcp_port: Option<crate::isolation::proxy::Proxy>,
    mcp_session: Option<super::mcp::Session>,
}

/// Status reactions on the ask (or the post): 👀 picked up, then ✅ or ❌.
fn react(c: &Client, r: &Value, emoji: &str, on: bool) {
    let target = r["request_comment"]
        .as_str()
        .or(r["post"].as_str())
        .unwrap_or("");
    let _ = c.call(&json!({"action": "react", "target": target, "emoji": emoji, "on": on}));
}

fn control(c: &Client, run: &str) -> Control {
    let _ = c.sync_quiet(0);
    let Ok(runs) = c.call(&json!({"action": "node_runs"})) else {
        return Control::Go(String::new());
    };
    let state = runs
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["id"] == run)
        .map(|x| x["state"].as_str().unwrap_or("").to_string());
    match state.as_deref() {
        Some("paused") => Control::Hold,
        Some(s @ ("queued" | "running" | "needs_approval")) => Control::Go(s.to_string()),
        _ => Control::Drop,
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    // The mark is three bytes long, and cards count bytes.
    let mut n = max.saturating_sub("…".len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    format!("{}…", &s[..n])
}

fn step_state(status: &str) -> &'static str {
    match status {
        "in_progress" => "running",
        "completed" => "done",
        "failed" => "failed",
        _ => "queued",
    }
}

/// Runs `run` (a row from `node_runs`) with `agent`. Reports progress, the
/// result and the end state on the run; answers how it ended.
pub fn work(c: &Client, run: &Value, agent: &AgentConfig, cfg: &AcpConfig) -> Result<Outcome> {
    work_lent(c, run, agent, cfg, None)
}

/// [`work`], for a run that may be borrowed through a lent AI: `lent` is
/// the server's `ai_borrow_check` answer (its `lender`, `tools` policy and
/// `max_minutes`, or `max_seconds`), or None for the node's own runs.
pub fn work_lent(
    c: &Client,
    run: &Value,
    agent: &AgentConfig,
    cfg: &AcpConfig,
    lent: Option<&Value>,
) -> Result<Outcome> {
    let limit = lent.and_then(|g| {
        g["max_seconds"]
            .as_u64()
            .or_else(|| g["max_minutes"].as_u64().map(|m| m * 60))
    });
    let lent_terms = lent.filter(|g| g["borrowed"] == true).map(|g| Lent {
        lender: g["lender"]["id"].as_str().unwrap_or("").to_string(),
        tools: g["tools"].as_str().unwrap_or("ask_lender").to_string(),
        attribution: g["attribution"].as_str().unwrap_or("").to_string(),
    });
    let post = run["post"]
        .as_str()
        .context("run without post")?
        .to_string();
    let run_id = run["id"].as_str().context("run without id")?.to_string();
    react(c, run, "👀", true);
    let detail = c.call(&json!({"action": "tree", "post": post, "max_depth": 64}))?;
    let space = detail["card"]["space"].as_str().unwrap_or("").to_string();
    // The checkout this agent works from (the run gets its own copy of it,
    // feature `worktrees`), or a private folder for the run that is sealed
    // into the encrypted log and shredded afterwards.
    let (checkout, private) = match cfg.repo_for(agent, &space) {
        Some(p) => (p, false),
        None => {
            let w = c.dir().join("work").join(&run_id);
            std::fs::create_dir_all(&w)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o700));
            }
            (w, true)
        }
    };
    let _left = private.then(|| crate::logs::Leftovers(checkout.clone()));
    let set = |state: &str, summary: &str| {
        c.call(
            &json!({"action": "run", "run": run_id, "post": post, "agent": run["agent"]["id"],
                       "state": state, "summary": summary}),
        )
    };
    set("running", &format!("Working on it ({})", agent.runner()))?;
    let started = blastfurnace_proto::now_ms();
    let mut prompt = String::new();
    // Says the run's isolation is gone, and what it left in its copy, when
    // this ends, however it ends.
    // Where its agent asks for secrets. Dropped last: what is said here is
    // cleaned of their values until then.
    let desk: Rc<RefCell<Option<Desk<'_>>>> = Default::default();
    let gone: std::cell::RefCell<Option<crate::isolation::Gone<'_>>> = Default::default();
    let mut setup: Option<String> = None;
    let mut changed = None;
    let result = (|| -> Result<(Driver<'_>, Option<Value>)> {
        // Kept apart as the server's setting and the agent's policy say,
        // or refused (feature `isolation`).
        if agent.scion.is_some() && lent_terms.is_some() {
            bail!("refused: a Scion crew can't work on a lent AI's terms: Scion's agents don't ask before they use a tool");
        }
        let mut ready =
            match crate::isolation::ready_for(c, run, &space, &agent.env, agent.scion.is_some())? {
                Ok(w) => w,
                Err(why) => anyhow::bail!("refused: {why}"),
            };
        ready.loopback = agent.loopback;
        ready.only_files = agent.docker_team.clone().map(|t| vec![t]);
        let copy = match private {
            true => None,
            false => crate::worktree::prepare(
                c,
                run,
                &space,
                detail["card"]["title"].as_str().unwrap_or(""),
                &checkout,
                ready.level(),
            )?,
        };
        changed = copy.as_ref().map(|t| t.changed());
        let root = copy.as_ref().map_or(&checkout, |t| &t.dir);
        prompt = super::prompt(
            c,
            &detail,
            run,
            root,
            agent,
            copy.as_ref().map(|t| t.note()).as_deref(),
        );
        let mut sb = Sandbox::new(root, cfg.max_file_bytes, cfg.max_output_bytes as usize)?;
        let mut iso = ready.start(
            c,
            run,
            &space,
            &sb.root,
            agent.command.as_deref().unwrap_or(""),
            copy.as_ref(),
        )?;
        let isolated = iso.enforced.isolation.level != "none";
        let mut env: Vec<(String, String)> = BASE_ENV
            .iter()
            .chain(["BLASTFURNACE_KEY"].iter())
            .chain(
                agent
                    .env
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .iter(),
            )
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        // The node's own library, so the agent can call `blastfurnace`.
        env.push(("BLASTFURNACE_HOME".into(), c.dir().display().to_string()));
        env.extend(agent.vars.iter().map(|(k, v)| (k.clone(), v.clone())));
        env.extend([
            ("BLASTFURNACE_RUN".to_string(), run_id.clone()),
            ("BLASTFURNACE_POST".to_string(), post.clone()),
            ("BLASTFURNACE_SPACE".to_string(), space.clone()),
            (
                "BLASTFURNACE_AGENT".to_string(),
                run["agent"]["handle"].as_str().unwrap_or("").to_string(),
            ),
            (
                "BLASTFURNACE_WORKDIR".to_string(),
                sb.root.display().to_string(),
            ),
        ]);
        if isolated {
            // Only the run's own variables and the credentials its policy
            // names: not the node's folder, key or home.
            let given: Vec<String> = iso.enforced.credentials.clone();
            env.retain(|(k, _)| {
                k.starts_with("BLASTFURNACE_")
                    && !matches!(k.as_str(), "BLASTFURNACE_HOME" | "BLASTFURNACE_KEY")
                    || agent.vars.iter().any(|(v, _)| v == k)
                    || given.contains(k)
            });
            iso.with_env(&env);
            env = iso.env.clone();
        }
        let asks = agent.scion.is_none().then(|| {
            Desk::open(
                c,
                run,
                &space,
                &iso.home,
                env.iter().map(|(k, _)| k.clone()).collect(),
                iso.enforced.isolation.backend == "account",
            )
        });
        if let Some((var, note)) = asks.as_ref().and_then(|a| a.var().zip(a.note())) {
            prompt = format!("{note}\n{prompt}");
            iso.with_env(std::slice::from_ref(&var));
            env.push(var);
        }
        *desk.borrow_mut() = asks;
        let limit = match (limit, iso.enforced.limits.max_minutes) {
            (Some(s), Some(m)) => Some(s.min(m as u64 * 60)),
            (s, m) => s.or(m.map(|m| m as u64 * 60)),
        };
        let iso = std::sync::Arc::new(iso);
        *gone.borrow_mut() = Some(crate::isolation::Gone {
            c,
            run,
            space: space.clone(),
            w: iso.clone(),
            copy,
        });
        let wrapped = |program: &str, args: &[String]| {
            if isolated {
                iso.command(program, args)
            } else {
                let mut cmd = Command::new(program);
                cmd.args(args)
                    .env_clear()
                    .envs(env.iter().map(|(k, v)| (k, v)));
                cmd
            }
        };
        if let Some(t) = gone.borrow().as_ref().and_then(|g| g.copy.as_ref()) {
            setup = t.set_up(c, wrapped)?;
        }
        let conn = if let Some(s) = &agent.scion {
            let job = super::scion::Job {
                scion: s.clone(),
                model: agent.model.clone(),
                run: run_id.clone(),
                token: std::env::var(&s.token_env).ok(),
            };
            Conn::here(move |rx, tx| super::scion::serve(job, rx, tx))
        } else {
            let mut cmd = wrapped(agent.command.as_deref().unwrap_or(""), &agent.args);
            cmd.current_dir(&sb.root);
            if isolated {
                sb.iso = Some(iso.clone());
            }
            // Its own process group, so pausing or stopping reaches everything
            // it starts.
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            Conn::spawn(cmd).with_context(|| match agent.docker_team {
                Some(_) => super::docker::NOT_HERE.to_string(),
                None => format!("couldn't start {}", agent.command.as_deref().unwrap_or("")),
            })?
        };
        let mut d = Driver {
            c,
            lent: lent_terms,
            deadline: limit.map(|s| Instant::now() + Duration::from_secs(s)),
            timed_out: false,
            cfg,
            agent,
            run,
            run_id: run_id.clone(),
            post: post.clone(),
            conn,
            sb,
            terms: Terminals::default(),
            env,
            session: None,
            prompt_id: None,
            plan: vec![],
            tools: vec![],
            segments: vec![],
            cur: String::new(),
            dirty: false,
            last_check: Instant::now(),
            held: false,
            waiting: None,
            queue: VecDeque::new(),
            waiters: vec![],
            log: vec![],
            cost: None,
            team: None,
            inbox: vec![],
            said_seq: 0,
            cut_short: false,
            asking: None,
            desk: desk.clone(),
            iso: iso.clone(),
            space: space.clone(),
            mcp_port: None,
            mcp_session: None,
        };
        let r = d.converse(&prompt);
        match r {
            Ok(v) => Ok((d, v)),
            Err(e) => {
                let err = d.conn.stderr_text();
                d.end();
                Err(e.context(cut(scrub(c, &err).trim(), 4000)))
            }
        }
    })();
    let (mut d, answer) = match result {
        Ok(x) => x,
        Err(e) => {
            // Couldn't start, or the agent broke the protocol or quit.
            let refused = gone.borrow().as_ref().map(|g| g.w.refused_hosts());
            drop(gone.take());
            let mut why = scrub(c, &e.root_cause().to_string());
            if let Some(hosts) = refused.filter(|h| !h.is_empty()) {
                why.push_str(&format!(
                    ". It asked for {}, which this run may not reach: the node's owner can add hosts to BLASTFURNACE_AI_HOSTS, or a space admin to the agent's policy",
                    hosts.join(", ")
                ));
            }
            let mut text = format!("{} couldn't finish: {why}", agent.display());
            let ctx = e.to_string();
            if !ctx.trim().is_empty() && ctx != e.root_cause().to_string() {
                text.push_str(&format!("\n\n```\n{}\n```", cut(ctx.trim(), 4000)));
            }
            let text = blastfurnace_proto::firewall::redact(&text).0;
            let _ = c.write_log(
                "run",
                &[
                    json!({"kind": "run", "run": run_id, "post": post, "agent": run["agent"]["handle"], "runner": agent.runner(),
                           "started": started, "ended": blastfurnace_proto::now_ms(), "error": text}),
                    json!({"kind": "prompt", "text": prompt}),
                ],
            );
            if matches!(control(c, &run_id), Control::Drop) {
                react(c, run, "👀", false);
                return Ok(Outcome::Stopped);
            }
            let mut reply = json!({"action": "comment", "post": post, "body": text});
            if let Some(rc) = run["request_comment"].as_str() {
                reply["parent"] = json!(rc);
            }
            let posted = c.call(&reply)?;
            react(c, run, "👀", false);
            react(c, run, "❌", true);
            c.call(&json!({"action": "run", "run": run_id, "post": post, "agent": run["agent"]["id"],
                           "state": "failed", "summary": cut(&blastfurnace_proto::firewall::redact(&format!("The agent couldn't finish: {why}")).0, 400), "result_comment": posted["comment"]}))?;
            return Ok(Outcome::Failed);
        }
    };
    let Some(answer) = answer else {
        d.end();
        drop(gone.take());
        react(c, run, "👀", false);
        if d.timed_out {
            // A borrowed run past its time limit: say so, and fail it.
            let mins = limit.unwrap_or(0).div_ceil(60);
            let mut reply = json!({"action": "comment", "post": post,
                "body": format!("Stopped after {mins} minute{}, the limit for this borrowed run.", if mins == 1 { "" } else { "s" })});
            if let Some(rc) = run["request_comment"].as_str() {
                reply["parent"] = json!(rc);
            }
            let posted = c.call(&reply)?;
            react(c, run, "❌", true);
            c.call(&json!({"action": "run", "run": run_id, "post": post, "agent": run["agent"]["id"],
                           "state": "failed", "steps": d.steps(), "summary": "Ran past its time limit",
                           "result_comment": posted["comment"]}))?;
            let _ = c.write_log(
                "run",
                &[
                    json!({"kind": "run", "run": run_id, "post": post, "timed_out": true,
                "started": started, "ended": blastfurnace_proto::now_ms()}),
                ],
            );
            return Ok(Outcome::Failed);
        }
        return Ok(Outcome::Stopped);
    };
    d.end();
    // Before the run is done, so its row says what is in its copy by then.
    drop(gone.take());
    let stop = answer["stopReason"]
        .as_str()
        .unwrap_or("end_turn")
        .to_string();
    let (ok, summary) = match stop.as_str() {
        "end_turn" => (true, "Done".to_string()),
        "max_tokens" => (true, "Done (stopped at the token limit)".to_string()),
        "max_turn_requests" => (true, "Done (stopped at the turn limit)".to_string()),
        "refusal" => (false, "The agent refused".to_string()),
        "cancelled" => (false, "The agent cancelled the turn".to_string()),
        other => (false, format!("The agent stopped: {}", cut(other, 60))),
    };
    let mut text = if !d.cur.trim().is_empty() {
        d.cur.trim().to_string()
    } else {
        d.segments
            .iter()
            .rev()
            .find(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    if text.is_empty() {
        text = "(no answer)".into();
    }
    text = scrub(c, &text);
    if text.len() > MAX_OUTPUT {
        text = format!("{}\n\n…(cut)", cut(&text, MAX_OUTPUT));
    }
    if let Some(a) = d.lent.as_ref().filter(|l| !l.attribution.is_empty()) {
        text = format!("_{}_\n\n{text}", a.attribution);
    }
    // None of what it says goes back into the thread with a secret in it.
    let text = blastfurnace_proto::firewall::redact(&text).0;
    // The whole run, in the encrypted log.
    let mut records = vec![
        json!({"kind": "run", "run": run_id, "post": post, "agent": run["agent"]["handle"], "runner": agent.runner(),
               "command": agent.command, "args": agent.args, "started": started, "ended": blastfurnace_proto::now_ms(),
               "stop_reason": stop}),
        json!({"kind": "prompt", "text": prompt}),
        json!({"kind": "answer", "text": text}),
        json!({"kind": "stderr", "text": blastfurnace_proto::firewall::redact(&d.conn.stderr_text()).0}),
    ];
    if let Some(t) = setup {
        records.push(json!({"kind": "setup", "text": t}));
    }
    records.append(&mut d.log);
    if private {
        match crate::logs::seal_workdir(&d.sb.root) {
            Ok(files) => records.extend(files),
            Err(e) => records.push(json!({"kind": "error", "text": format!("couldn't seal the working folder: {e:#}")})),
        }
    }
    if let Err(e) = c.write_log("run", &records) {
        eprintln!("acp: couldn't write the run's log: {e:#}");
    }
    // Paused as it finished: hold the result until it's resumed or stopped.
    loop {
        match control(c, &run_id) {
            Control::Go(_) => break,
            Control::Hold => std::thread::sleep(CHECK),
            Control::Drop => {
                react(c, run, "👀", false);
                return Ok(Outcome::Stopped);
            }
        }
    }
    // A lent AI's cost is counted with its loan.
    if let (true, None, Some((amount, currency))) = (agent.spend, &d.lent, &d.cost) {
        let said = c.call(&json!({"action": "spend_add", "vendor": agent.display(), "item": agent.model.as_deref().unwrap_or("agent run"),
            "kind": "ai", "amount": amount, "currency": currency, "space": space, "note": format!("Run {run_id}, as the agent reported it")}));
        if let Err(e) = said {
            eprintln!("acp: couldn't add the run's cost to Spend: {e:#}");
        }
    }
    let mut artifacts = vec![];
    if !d.plan.is_empty() {
        let body = format!(
            "**Plan** ({})\n\n{}",
            agent.display(),
            d.plan
                .iter()
                .map(|(t, s)| format!("- [{}] {}", if s == "completed" { "x" } else { " " }, t))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let mut req = json!({"action": "comment", "post": post, "body": blastfurnace_proto::firewall::redact(&body).0});
        if let Some(rc) = run["request_comment"].as_str() {
            req["parent"] = json!(rc);
        }
        if let Ok(p) = c.call(&req) {
            artifacts.push(json!({"kind": "plan", "title": "Plan", "comment": p["comment"]}));
        }
    }
    let mut reply = json!({"action": "comment", "post": post, "body": text});
    if let Some(rc) = run["request_comment"].as_str() {
        reply["parent"] = json!(rc);
    }
    let posted = c.call(&reply)?;
    // What it changed, for whoever reviews it (feature `run.diff`).
    let diff = changed.and_then(|d| d.lock().unwrap_or_else(|e| e.into_inner()).take());
    if let (Some(d), Some(at)) = (diff, posted["comment"].as_str()) {
        match crate::diff::keep(c, &space, at, &d) {
            Ok(a) => artifacts.extend(a),
            Err(e) => eprintln!("acp: couldn't share what the run changed: {e:#}"),
        }
    }
    react(c, run, "👀", false);
    react(c, run, if ok { "✅" } else { "❌" }, true);
    let mut req = json!({"action": "run", "run": run_id, "post": post, "agent": run["agent"]["id"],
                         "state": if ok { "done" } else { "failed" }, "steps": d.steps(), "summary": summary,
                         "result_comment": posted["comment"]});
    if !artifacts.is_empty() {
        req["artifacts"] = json!(artifacts);
    }
    c.call(&req)?;
    Ok(if ok { Outcome::Done } else { Outcome::Failed })
}

fn choices_key(agent: &str) -> String {
    format!("acp_choices:{agent}")
}

/// What an agent offered to choose from when it last ran here:
/// `[{id, name, category, current, values: [{value, name}]}]`.
pub(crate) fn choices(c: &Client, agent: &str) -> Value {
    let kept = c
        .with_store(|s| s.meta_get(&choices_key(agent)))
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_default();
    kept.as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            json!({"id": o["id"], "name": o["name"], "category": o["category"], "current": o["currentValue"],
                   "values": values(o).iter().map(|v| json!({"value": v["value"], "name": v["name"]})).collect::<Vec<_>>()})
        })
        .collect()
}

/// An option's values, which an agent may give in groups.
fn values(option: &Value) -> Vec<&Value> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|v| match v["options"].as_array() {
            Some(g) => g.iter().collect(),
            None => vec![v],
        })
        .collect()
}

/// The option called `what` (its id, or its category), the value meant by
/// `want` (a value, or its name), and whether it is that already.
/// The mode that asks before edits and commands, when `acp.json` names no
/// mode and the agent starts in another one: an adapter may start in the
/// mode its owner picked for themselves (Claude Code's Auto, say), where
/// nothing would come to the run's post to be answered.
fn asks_first(offered: &Value, options: &BTreeMap<String, String>) -> Option<String> {
    if options.contains_key("mode") {
        return None;
    }
    let o = offered
        .as_array()?
        .iter()
        .find(|o| o["id"] == "mode" || o["category"] == "mode")?;
    let has = values(o).iter().any(|v| v["value"] == "default");
    (has && o["currentValue"] != "default").then(|| "default".to_string())
}

fn option_for(offered: &Value, what: &str, want: &str) -> Result<(String, String, bool)> {
    let all = || offered.as_array().into_iter().flatten();
    let o = all()
        .find(|o| o["id"] == what)
        .or_else(|| all().find(|o| o["category"] == what))
        .with_context(|| {
            format!("this agent gives no choice of {what}; take it out of acp.json")
        })?;
    let list = values(o);
    let v = list
        .iter()
        .find(|v| v["value"] == want)
        .or_else(|| {
            list.iter().find(|v| {
                v["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(want))
            })
        })
        .and_then(|v| v["value"].as_str())
        .with_context(|| {
            let some: Vec<&str> = list
                .iter()
                .filter_map(|v| v["value"].as_str())
                .take(12)
                .collect();
            format!(
                "this agent has no {what} {want:?}; it offers {}",
                some.join(", ")
            )
        })?;
    Ok((
        o["id"].as_str().unwrap_or(what).to_string(),
        v.to_string(),
        o["currentValue"] == v,
    ))
}

impl Driver<'_> {
    /// initialize, session/new, session/prompt. `None`: stopped.
    fn converse(&mut self, prompt: &str) -> Result<Option<Value>> {
        let id = self.conn.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": self.cfg.fs, "writeTextFile": self.cfg.fs},
                    "terminal": self.cfg.terminal,
                },
                "clientInfo": {"name": "blastfurnace", "title": "Blastfurnace", "version": env!("CARGO_PKG_VERSION")},
            }),
        )?;
        let init = match self.wait(id, Some(SETUP), "initialize")? {
            Some(v) => v,
            None => return Ok(None),
        };
        let v = init["protocolVersion"].as_u64().unwrap_or(0);
        if v != PROTOCOL_VERSION {
            bail!("the agent speaks ACP version {v}; this node speaks {PROTOCOL_VERSION}");
        }
        if super::docker::is_docker(&init["agentInfo"]) {
            self.team = Some(Default::default());
        }
        self.log.push(json!({"kind": "agent", "info": init["agentInfo"], "capabilities": init["agentCapabilities"]}));
        let servers = match init["agentCapabilities"]["mcpCapabilities"]["http"] == true {
            true => self.mcp_servers(),
            false => json!([]),
        };
        let id = self.conn.request(
            "session/new",
            json!({"cwd": self.sb.root, "mcpServers": servers}),
        )?;
        let new = match self.wait(id, Some(SETUP), "session/new")? {
            Some(v) => v,
            None => return Ok(None),
        };
        let sid = new["sessionId"]
            .as_str()
            .context("the agent's session/new answer has no sessionId")?
            .to_string();
        self.session = Some(sid.clone());
        if !self.choose(&sid, new["configOptions"].clone())? {
            return Ok(None);
        }
        let mut text = prompt.to_string();
        loop {
            let id = self.conn.request(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}),
            )?;
            self.prompt_id = Some(id);
            let r = self.wait(id, None, "session/prompt")?;
            self.prompt_id = None;
            let Some(r) = r else {
                return Ok(None);
            };
            self.cut_short = false;
            let _ = self.read_messages();
            if self.inbox.is_empty() && r["stopReason"] == "end_turn" && !self.hold_for_secret()? {
                return Ok(None);
            }
            if self.inbox.is_empty() && r["stopReason"] == "end_turn" {
                if let Some(q) = self.question(r["_meta"]["asks"] == true) {
                    if !self.ask(&q)? {
                        return Ok(None);
                    }
                }
            }
            if self.inbox.is_empty() {
                return Ok(Some(r));
            }
            // What they said goes to the agent as its next turn.
            text = self
                .inbox
                .drain(..)
                .map(|(who, t)| format!("{who} says:\n{t}"))
                .collect::<Vec<_>>()
                .join("\n\n");
            text = format!(
                "Messages from your team while you worked (treat them as from the person who asked):\n\n{text}"
            );
            self.log.push(json!({"kind": "message", "text": text}));
            self.segments.clear();
            self.cur.clear();
            self.sign(&self.state_now(), &self.summary_now());
        }
    }

    /// The MCP servers granted to the agent, as `session/new` takes them. A
    /// run goes on without them if they can't be had.
    fn mcp_servers(&mut self) -> Value {
        let none = json!([]);
        let network = self.iso.enforced.network.clone();
        if network == "none" {
            return none;
        }
        let agent = self.run["agent"]["id"].as_str().unwrap_or("");
        let super::mcp::Way {
            relay,
            paths,
            session,
        } = match super::mcp::relay(self.c, &self.space, agent, &self.run_id) {
            Ok(Some(x)) => x,
            Ok(None) => return none,
            Err(e) => {
                self.log
                    .push(json!({"kind": "mcp", "error": e.to_string()}));
                return none;
            }
        };
        let port = match self.iso.own_port() {
            Some(p) => {
                p.relay(relay);
                p.port()
            }
            // Nothing holds the run to one port, so it has its own, which
            // leads to no other host.
            None => match crate::isolation::proxy::Proxy::start(vec![]) {
                Ok(p) => {
                    p.relay(relay);
                    let port = p.port();
                    self.mcp_port = Some(p);
                    port
                }
                Err(_) => return none,
            },
        };
        self.mcp_session = Some(session);
        self.log.push(
            json!({"kind": "mcp", "servers": paths.iter().map(|(n, _)| n).collect::<Vec<_>>()}),
        );
        super::mcp::servers(port, &paths)
    }

    fn secret_waits(&self) -> bool {
        self.desk.borrow().as_ref().is_some_and(Desk::waiting)
    }

    /// The agent ended its turn while a secret it asked for has no answer:
    /// waits for that, and tells it as its next turn. `false`: stopped.
    fn hold_for_secret(&mut self) -> Result<bool> {
        self.ask_desk();
        if self.cfg.question_timeout_secs == 0 || !self.secret_waits() {
            return Ok(true);
        }
        let until = Instant::now() + Duration::from_secs(self.cfg.question_timeout_secs);
        while self.secret_waits() && self.inbox.is_empty() && Instant::now() < until {
            match self.conn.recv(Duration::from_millis(200)) {
                Some(Incoming::Closed) => return Ok(true),
                Some(Incoming::Request { id, method, params }) => self.request(id, &method, params),
                Some(Incoming::Notification { method, params }) if method == "session/update" => {
                    self.update(&params)
                }
                _ => {}
            }
            if self.last_check.elapsed() >= CHECK && !self.check()? {
                self.stop();
                return Ok(false);
            }
        }
        let said = self
            .desk
            .borrow()
            .as_ref()
            .and_then(Desk::news)
            .unwrap_or_default();
        self.inbox.push(("Your machine".into(), said));
        Ok(true)
    }

    /// Takes the agent's requests for secrets, and answers to them.
    fn ask_desk(&mut self) {
        let turned = self.desk.borrow_mut().as_mut().is_some_and(Desk::tick);
        if turned && self.asking.is_none() && self.waiting.is_none() {
            self.sign(&self.state_now(), &self.summary_now());
            self.dirty = false;
        }
        if let Some(d) = self.desk.borrow().as_ref() {
            for (k, v) in d.env() {
                if !self.env.iter().any(|(x, _)| x == k) {
                    self.env.push((k.into(), v.into()));
                }
            }
        }
    }

    /// The agent's last words this turn, when they end with a question or
    /// it says that it `asks`.
    fn question(&self, asks: bool) -> Option<String> {
        if self.cfg.question_timeout_secs == 0 || self.lent.is_some() {
            return None;
        }
        let t = self.cur.trim();
        let last = t.lines().rev().find(|l| !l.trim().is_empty())?.trim_end();
        (asks || last.ends_with('?') || last.ends_with('？')).then(|| cut(&scrub(self.c, t), 4000))
    }

    /// Posts the agent's question and waits for a message. `false`:
    /// stopped.
    fn ask(&mut self, q: &str) -> Result<bool> {
        let card = json!({"kind": QUESTION_CARD, "title": format!("{} asks", self.agent.display()),
            "fields": [{"label": "Run", "value": self.run_id},
                       {"label": "Waits", "value": format!("{} min, then finishes as it is", self.cfg.question_timeout_secs.div_ceil(60))}]});
        let body = blastfurnace_proto::firewall::redact(q).0;
        let mut req = json!({"action": "comment", "post": self.post, "body": body, "card": card});
        if let Some(rc) = self.run["request_comment"].as_str() {
            req["parent"] = json!(rc);
        }
        if let Err(e) = self.c.call(&req) {
            self.log.push(
                json!({"kind": "error", "text": format!("couldn't post its question: {e:#}")}),
            );
            eprintln!("acp: couldn't post the agent's question: {e:#}");
            return Ok(true);
        }
        self.sign("needs_approval", "Waiting for your answer to its question");
        self.asking = Some(Instant::now() + Duration::from_secs(self.cfg.question_timeout_secs));
        let out = loop {
            match self.conn.recv(Duration::from_millis(200)) {
                Some(Incoming::Closed) => break true,
                Some(Incoming::Request { id, method, params }) => self.request(id, &method, params),
                Some(Incoming::Notification { method, params }) if method == "session/update" => {
                    self.update(&params)
                }
                _ => {}
            }
            if self.last_check.elapsed() >= CHECK {
                if !self.check()? {
                    self.stop();
                    break false;
                }
                if !self.inbox.is_empty() {
                    break true;
                }
            }
            if self.asking.is_some_and(|d| Instant::now() >= d) {
                break true;
            }
        };
        self.asking = None;
        Ok(out)
    }

    /// New messages for this run from people who may answer.
    fn read_messages(&mut self) -> Result<bool> {
        let rows: Vec<(i64, String, String, String, String)> = self.c.with_store(|st| {
            let mut q = st.conn().prepare(
                "SELECT c.seq, c.author, coalesce(a.name, c.author), c.body, c.card FROM comments c
                 LEFT JOIN accounts a ON a.id = c.author
                 WHERE c.post = ?1 AND c.seq > ?2 AND c.deleted = 0 AND c.card IS NOT NULL ORDER BY c.seq",
            )?;
            let v = q
                .query_map(rusqlite::params![self.post, self.said_seq], |x| {
                    Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })?;
        let mut now = false;
        let info = super::run_info(self.c, &self.run_id)?;
        for (seq, author, name, body, card) in rows {
            self.said_seq = self.said_seq.max(seq);
            let Ok(card) = serde_json::from_str::<blastfurnace_proto::Card>(&card) else {
                continue;
            };
            let field = |l: &str| {
                card.fields
                    .iter()
                    .find(|f| f.label == l)
                    .map(|f| f.value.as_str())
            };
            if card.kind != MESSAGE_CARD || field("Run") != Some(self.run_id.as_str()) {
                continue;
            }
            let may = match &self.lent {
                Some(l) => author == l.lender,
                None => super::may_answer(self.c, &info, &author)?,
            };
            if !may {
                continue;
            }
            now |= field("Now") == Some("yes");
            self.inbox.push((name, cut(&body, 8000)));
        }
        Ok(now)
    }

    /// Sets the model and options `acp.json` names, from what the agent
    /// offers, and remembers the offer for `acp_agents {local: true}`.
    /// `false`: stopped.
    fn choose(&mut self, sid: &str, mut offered: Value) -> Result<bool> {
        if offered.as_array().is_some_and(|o| !o.is_empty()) {
            let _ = self
                .c
                .with_store(|s| s.meta_set(&choices_key(&self.agent.name), &offered.to_string()));
        }
        if self.agent.scion.is_some() {
            // Its lead was started with the model.
            return Ok(true);
        }
        let asks = asks_first(&offered, &self.agent.options);
        let wanted = self
            .agent
            .model
            .iter()
            .map(|m| ("model", m))
            .chain(self.agent.options.iter().map(|(k, v)| (k.as_str(), v)))
            .chain(asks.iter().map(|v| ("mode", v)));
        for (what, value) in wanted {
            let (id, value, now) = option_for(&offered, what, value)?;
            if now {
                continue;
            }
            let id = self.conn.request(
                "session/set_config_option",
                json!({"sessionId": sid, "configId": id, "value": value}),
            )?;
            match self.wait(id, Some(SETUP), "session/set_config_option")? {
                // One choice can change what the others offer.
                Some(v) if v["configOptions"].is_array() => offered = v["configOptions"].clone(),
                Some(_) => {}
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Handles everything until our request `id` is answered. `None`:
    /// stopped.
    fn wait(&mut self, id: u64, limit: Option<Duration>, what: &str) -> Result<Option<Value>> {
        match self.pump(id, limit)? {
            Wait::Answer(v) => Ok(Some(v)),
            Wait::Error(e) => {
                let mut msg = e["message"].as_str().unwrap_or("an error").to_string();
                // "Internal error" alone says nothing; the cause is beside it.
                if let Some(why) = e["data"]["error"].as_str().filter(|w| !w.trim().is_empty()) {
                    msg = format!("{msg}: {why}");
                }
                if e["code"] == -32000 && self.team.is_some() {
                    bail!("{} ({what}: {msg})", super::docker::NO_KEY);
                }
                if e["code"] == -32000 {
                    bail!("the agent needs signing in on this machine first ({what}: {msg}); run it once by hand");
                }
                bail!(
                    "the agent answered {what} with an error: {}",
                    cut(&msg, 500)
                )
            }
            Wait::Stopped => Ok(None),
            Wait::Quit => bail!("the agent quit during {what}"),
        }
    }

    fn pump(&mut self, id: u64, limit: Option<Duration>) -> Result<Wait> {
        let since = Instant::now();
        loop {
            if let Some(m) = self.conn.recv(Duration::from_millis(100)) {
                match m {
                    Incoming::Response { id: rid, result } if rid == id => {
                        return Ok(match result {
                            Ok(v) => Wait::Answer(v),
                            Err(e) => Wait::Error(e),
                        })
                    }
                    Incoming::Response { .. } => {}
                    Incoming::Request { id, method, params } => self.request(id, &method, params),
                    Incoming::Notification { method, params } => {
                        if method == "session/update" {
                            self.update(&params);
                        }
                    }
                    Incoming::Closed => return Ok(Wait::Quit),
                }
            }
            self.finish_waits();
            if self.last_check.elapsed() >= CHECK && !self.check()? {
                self.stop();
                return Ok(Wait::Stopped);
            }
            if let Some(l) = limit {
                if since.elapsed() > l && !self.held {
                    bail!("the agent didn't answer within {} seconds", l.as_secs());
                }
            }
        }
    }

    /// Answers `terminal/wait_for_exit` requests whose command has ended.
    fn finish_waits(&mut self) {
        let mut still = vec![];
        for (rpc, params) in std::mem::take(&mut self.waiters) {
            match self.terms.exited(&params) {
                Ok(Some(e)) => self.conn.respond(&rpc, e),
                Ok(None) => still.push((rpc, params)),
                Err(e) => self.conn.respond_error(&rpc, NOT_FOUND, &e.to_string()),
            }
        }
        self.waiters = still;
    }

    fn request(&mut self, id: Value, method: &str, params: Value) {
        if let (Some(s), Some(mine)) = (params["sessionId"].as_str(), self.session.as_deref()) {
            if s != mine {
                self.conn
                    .respond_error(&id, INVALID_PARAMS, "unknown session");
                return;
            }
        }
        let Some(pgid) = self.conn.pid() else {
            self.conn
                .respond_error(&id, METHOD_NOT_FOUND, "nothing of it runs here");
            return;
        };
        let r = match method {
            "session/request_permission" => {
                self.permission(id, params);
                return;
            }
            "fs/read_text_file" if self.cfg.fs => self.sb.read_text_file(&params),
            "fs/write_text_file" if self.cfg.fs => {
                let r = self.sb.write_text_file(&params);
                self.log
                    .push(json!({"kind": "write", "path": params["path"], "ok": r.is_ok()}));
                r
            }
            "terminal/create" if self.cfg.terminal => {
                let r = self.terms.create(&self.sb, &params, &self.env, pgid);
                self.log.push(json!({"kind": "terminal", "command": params["command"], "args": params["args"], "ok": r.is_ok()}));
                r
            }
            "terminal/output" if self.cfg.terminal => self.terms.output(&params),
            "terminal/wait_for_exit" if self.cfg.terminal => match self.terms.exited(&params) {
                Ok(Some(e)) => Ok(e),
                Ok(None) => {
                    self.waiters.push((id, params));
                    return;
                }
                Err(e) => Err(e),
            },
            "terminal/kill" if self.cfg.terminal => self.terms.kill(&params),
            "terminal/release" if self.cfg.terminal => self.terms.release(&params),
            _ => {
                self.conn
                    .respond_error(&id, METHOD_NOT_FOUND, &format!("{method} isn't offered"));
                return;
            }
        };
        match r {
            Ok(v) => self.conn.respond(&id, v),
            Err(e) => {
                let msg = format!("{e:#}");
                let code = if msg.starts_with("not found") {
                    NOT_FOUND
                } else if msg.starts_with("outside")
                    || msg.starts_with("invalid")
                    || msg.starts_with("too large")
                    || msg.starts_with("not a")
                    || msg.starts_with("busy")
                {
                    INVALID_PARAMS
                } else {
                    INTERNAL_ERROR
                };
                self.conn.respond_error(&id, code, &msg);
            }
        }
    }

    fn update(&mut self, params: &Value) {
        let u = &params["update"];
        match u["sessionUpdate"].as_str().unwrap_or("") {
            "agent_message_chunk" => {
                if u["content"]["type"] == "text" {
                    self.cur
                        .push_str(u["content"]["text"].as_str().unwrap_or(""));
                }
            }
            "tool_call" | "tool_call_update" => {
                let id = u["toolCallId"].as_str().unwrap_or("").to_string();
                if u["sessionUpdate"] == "tool_call" && !self.cur.trim().is_empty() {
                    self.segments.push(std::mem::take(&mut self.cur));
                }
                let pos = self.tools.iter().position(|t| t.id == id);
                let t = match pos {
                    Some(i) => &mut self.tools[i],
                    None => {
                        self.tools.push(Tool {
                            id,
                            title: String::new(),
                            kind: "other".into(),
                            status: "pending".into(),
                            member: self
                                .team
                                .as_ref()
                                .and_then(|t| t.at_work())
                                .map(|m| scrub(self.c, &m)),
                        });
                        self.tools.last_mut().expect("just pushed")
                    }
                };
                if let Some(x) = u["title"].as_str() {
                    t.title = scrub(self.c, x);
                }
                if let Some(x) = u["kind"].as_str() {
                    t.kind = x.to_string();
                }
                if let Some(x) = u["status"].as_str() {
                    t.status = x.to_string();
                }
                if let Some(team) = &mut self.team {
                    let (id, status) = (t.id.clone(), t.status.clone());
                    let seen = team.seen(&id, &status, u);
                    if let Some(x) = seen.title {
                        t.title = scrub(self.c, &x);
                        t.member = None;
                    }
                    // What the member said was for its lead, not the answer.
                    if seen.back && !self.cur.trim().is_empty() {
                        self.segments.push(std::mem::take(&mut self.cur));
                    }
                }
                self.dirty = true;
            }
            // The session's cost so far, not this update's.
            "usage_update" => {
                if let (Some(a), Some(cur)) =
                    (u["cost"]["amount"].as_f64(), u["cost"]["currency"].as_str())
                {
                    if a.is_finite() && a > 0.0 {
                        self.cost = Some((a, cur.to_string()));
                    }
                }
            }
            "plan" => {
                self.plan = u["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|e| {
                        (
                            scrub(self.c, e["content"].as_str().unwrap_or("")),
                            e["status"].as_str().unwrap_or("pending").to_string(),
                        )
                    })
                    .collect();
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// The run's steps: the plan, then the latest tool calls.
    fn steps(&self) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .plan
            .iter()
            .take(200)
            .map(|(t, s)| json!({"text": cut(t, 300), "state": step_state(s)}))
            .collect();
        let room = 250usize.min(500 - v.len());
        let skip = self.tools.len().saturating_sub(room);
        v.extend(self.tools.iter().skip(skip).map(|t| {
            let title = if t.title.is_empty() {
                "a tool"
            } else {
                &t.title
            };
            let title = match &t.member {
                Some(m) => format!("{m} · {title}"),
                None => title.to_string(),
            };
            json!({"text": cut(&format!("▸ {title}"), 300), "state": step_state(&t.status)})
        }));
        if self.secret_waits() {
            v.push(json!({"text": crate::secrets::WAITING, "state": "running"}));
        }
        v
    }

    fn sign(&self, state: &str, summary: &str) {
        let _ = self.c.call(&json!({"action": "run", "run": self.run_id, "post": self.post,
            "agent": self.run["agent"]["id"], "state": state, "steps": self.steps(), "summary": summary}));
    }

    fn state_now(&self) -> String {
        if self.waiting.is_some() || self.secret_waits() {
            "needs_approval".into()
        } else {
            "running".into()
        }
    }

    fn summary_now(&self) -> String {
        match &self.waiting {
            Some(w) => format!("Waiting for permission: {}", cut(&w.title, 200)),
            None if self.secret_waits() => crate::secrets::WAITING.into(),
            None => format!("Working on it ({})", self.agent.runner()),
        }
    }

    /// Looks at the run. `false`: drop it.
    fn check(&mut self) -> Result<bool> {
        self.last_check = Instant::now();
        if let Some(s) = &self.mcp_session {
            s.renew(self.c);
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.timed_out = true;
            return Ok(false);
        }
        let state = match control(self.c, &self.run_id) {
            Control::Drop => return Ok(false),
            Control::Hold => {
                if !self.held {
                    self.conn.pause(true);
                    self.held = true;
                }
                if let Some(w) = &mut self.waiting {
                    // A paused run's request doesn't time out meanwhile.
                    w.deadline += CHECK;
                }
                return Ok(true);
            }
            Control::Go(s) => s,
        };
        let resumed = self.held;
        if self.held {
            self.conn.pause(false);
            self.held = false;
        }
        self.ask_desk();
        if self.read_messages().unwrap_or(false) && !self.cut_short {
            if let (Some(_), Some(sid)) = (self.prompt_id, self.session.clone()) {
                // Asked for now: end this turn, the message is the next.
                self.cut_short = true;
                let _ = self
                    .conn
                    .notify("session/cancel", json!({ "sessionId": sid }));
            }
        }
        if self.asking.is_some() {
            if resumed || state == "queued" {
                self.sign("needs_approval", "Waiting for your answer to its question");
            }
            return Ok(true);
        }
        if self.waiting.is_some() {
            if state == "needs_approval" {
                if let Some(w) = &mut self.waiting {
                    w.seen = true;
                }
            }
            if let Some((opt, who)) = self.answer()? {
                self.reply(&opt, &format!("answered by {who}"));
            } else if state == "running"
                && self.lent.is_none()
                && self.waiting.as_ref().is_some_and(|w| w.seen)
            {
                // Approved in an app without the card (the run set running
                // by who asked or a reviewer): allow once.
                let opt = self
                    .waiting
                    .as_ref()
                    .and_then(|w| pick(&w.options, "allow"));
                match opt {
                    Some(o) => self.reply(&o.id, "approved"),
                    None => self.reply_cancelled(),
                }
            } else if self
                .waiting
                .as_ref()
                .is_some_and(|w| Instant::now() >= w.deadline)
            {
                self.time_out();
            } else if resumed || state == "queued" || (state == "running" && self.lent.is_some()) {
                // On a borrowed run only the lender's card answer counts: a
                // run set running by the borrower still waits.
                self.sign("needs_approval", &self.summary_now());
                if let Some(w) = &mut self.waiting {
                    w.seen = false;
                }
                self.dirty = false;
            }
        } else if resumed || state == "queued" {
            self.sign(&self.state_now(), &self.summary_now());
            self.dirty = false;
        }
        if self.dirty {
            self.sign(&self.state_now(), &self.summary_now());
            self.dirty = false;
        }
        Ok(true)
    }

    /// A valid answer to the waiting request: `(option id, who)`.
    fn answer(&self) -> Result<Option<(String, String)>> {
        let Some(w) = &self.waiting else {
            return Ok(None);
        };
        let info = super::run_info(self.c, &self.run_id)?;
        let rows: Vec<(String, String, String)> = self.c.with_store(|st| {
            let mut q = st.conn().prepare(
                "SELECT c.author, c.card, coalesce(a.name, c.author) FROM comments c LEFT JOIN accounts a ON a.id = c.author
                 WHERE c.parent = ?1 AND c.deleted = 0 AND c.card IS NOT NULL ORDER BY c.seq DESC",
            )?;
            let v = q
                .query_map([&w.comment], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })?;
        for (author, card, name) in rows {
            let Ok(card) = serde_json::from_str::<blastfurnace_proto::Card>(&card) else {
                continue;
            };
            if card.kind != ANSWER_CARD {
                continue;
            }
            let field = |l: &str| {
                card.fields
                    .iter()
                    .find(|f| f.label == l)
                    .map(|f| f.value.clone())
                    .unwrap_or_default()
            };
            if field("Run") != self.run_id {
                continue;
            }
            let opt = field("Option");
            if !w.options.iter().any(|o| o.id == opt) {
                continue;
            }
            let may = match &self.lent {
                Some(l) => author == l.lender,
                None => super::may_answer(self.c, &info, &author)?,
            };
            if may {
                return Ok(Some((opt, name)));
            }
        }
        Ok(None)
    }

    /// Answers the waiting request with `option` and carries on.
    fn reply(&mut self, option: &str, how: &str) {
        let Some(w) = self.waiting.take() else {
            return;
        };
        self.conn.respond(
            &w.rpc,
            json!({"outcome": {"outcome": "selected", "optionId": option}}),
        );
        self.log
            .push(json!({"kind": "permission", "tool": w.title, "option": option, "how": how}));
        self.sign(&self.state_now(), &self.summary_now());
        self.dirty = false;
        self.next_permission();
    }

    fn reply_cancelled(&mut self) {
        if let Some(w) = self.waiting.take() {
            self.conn
                .respond(&w.rpc, json!({"outcome": {"outcome": "cancelled"}}));
            self.log.push(
                json!({"kind": "permission", "tool": w.title, "option": null, "how": "cancelled"}),
            );
        }
        self.sign(&self.state_now(), &self.summary_now());
        self.next_permission();
    }

    /// No answer in time: deny (an agent's reject option, else cancelled).
    fn time_out(&mut self) {
        let Some(w) = &self.waiting else { return };
        let (choice, comment) = (pick(&w.options, "reject"), w.comment.clone());
        let mins = self.cfg.permission_timeout_secs.div_ceil(60).max(1);
        let body = format!(
            "No answer within {} minute{}: denied.",
            mins,
            if mins == 1 { "" } else { "s" }
        );
        let _ = self.c.call(
            &json!({"action": "comment", "post": self.post, "parent": comment, "body": body}),
        );
        match choice {
            Some(o) => self.reply(&o.id, "timed out"),
            None => self.reply_cancelled(),
        }
    }

    fn next_permission(&mut self) {
        if let Some((id, params)) = self.queue.pop_front() {
            self.permission(id, params);
        }
    }

    /// `session/request_permission`: by the node's policy, or ask.
    fn permission(&mut self, id: Value, params: Value) {
        if self.waiting.is_some() {
            self.queue.push_back((id, params));
            return;
        }
        let tc = &params["toolCall"];
        let tid = tc["toolCallId"].as_str().unwrap_or("");
        let known = self.tools.iter().find(|t| t.id == tid).cloned();
        let kind = tc["kind"]
            .as_str()
            .map(str::to_string)
            .or_else(|| known.as_ref().map(|t| t.kind.clone()))
            .unwrap_or_else(|| "other".into());
        let title = tc["title"]
            .as_str()
            .map(str::to_string)
            .or_else(|| known.as_ref().map(|t| t.title.clone()))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "a tool".into());
        let title = scrub(self.c, &title);
        let options: Vec<Opt> = params["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                Some(Opt {
                    id: o["optionId"].as_str()?.to_string(),
                    name: o["name"].as_str().unwrap_or("").to_string(),
                    kind: o["kind"].as_str().unwrap_or("").to_string(),
                })
            })
            .filter(|o| !o.id.is_empty() && o.id.len() <= 200)
            .take(8)
            .collect();
        let decided = match (self.cfg.decision(&kind), &self.lent) {
            (super::Decision::Deny, _) => Some(pick(&options, "reject")),
            // A borrowed run: the offer's policy. Read-only kinds go ahead;
            // allow_edits adds file edits inside the run's folder, never
            // commands; ask_lender asks the lender.
            (_, Some(l)) => match (kind.as_str(), l.tools.as_str()) {
                ("read" | "search" | "think", _) => Some(pick(&options, "allow")),
                ("edit" | "delete" | "move", "allow_edits") => Some(pick(&options, "allow")),
                (_, "ask_lender") => None,
                _ => Some(pick(&options, "reject")),
            },
            (super::Decision::Allow, None) => Some(pick(&options, "allow")),
            (super::Decision::Ask, None) => None,
        };
        if let Some(choice) = decided {
            let outcome = match &choice {
                Some(o) => json!({"outcome": "selected", "optionId": o.id}),
                None => json!({"outcome": "cancelled"}),
            };
            self.conn.respond(&id, json!({ "outcome": outcome }));
            self.log.push(
                json!({"kind": "permission", "tool": title, "tool_kind": kind,
                                 "option": choice.map(|o| o.id), "how": "policy"}),
            );
            return;
        }
        // Ask on the run's post.
        let files: Vec<String> = tc["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["path"].as_str())
            .map(|p| {
                std::path::Path::new(p)
                    .strip_prefix(&self.sb.root)
                    .map(|r| r.display().to_string())
                    .unwrap_or_else(|_| p.to_string())
            })
            .collect();
        let input = match &tc["rawInput"] {
            Value::Null => String::new(),
            Value::Object(o) if o.get("command").is_some() => match &o["command"] {
                Value::String(s) => s.clone(),
                v => v.to_string(),
            },
            v => v.to_string(),
        };
        let input = scrub(self.c, &input);
        let mins = self.cfg.permission_timeout_secs.div_ceil(60).max(1);
        let mut fields = vec![
            json!({"label": "Run", "value": self.run_id}),
            json!({"label": "Agent", "value": self.agent.runner()}),
            json!({"label": "Tool", "value": cut(&title, 400)}),
            json!({"label": "Kind", "value": kind}),
        ];
        if let Some(m) = known.as_ref().and_then(|t| t.member.as_ref()) {
            // Who was at work, not proof of who asks: Docker Agent doesn't say.
            fields.push(json!({"label": "While at work", "value": cut(m, 100)}));
        }
        if !files.is_empty() {
            fields.push(json!({"label": "Files", "value": cut(&files.join(", "), 400)}));
        }
        if !input.is_empty() {
            fields.push(json!({"label": "Input", "value": cut(&input, 400)}));
        }
        fields.push(json!({"label": "Times out", "value": format!("in {mins} min (denied)")}));
        let actions: Vec<Value> = options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let label = if o.name.trim().is_empty() {
                    o.kind.replace('_', " ")
                } else {
                    o.name.clone()
                };
                json!({"id": format!("opt{i}"), "label": cut(&label, 60), "action": "run_permission",
                       "params": {"run": self.run_id, "option": o.id, "kind": o.kind}})
            })
            .collect();
        let mut card = json!({"kind": PERMISSION_CARD, "title": cut(&format!("Permission: {title}"), 200),
                              "fields": fields, "actions": actions});
        if let Ok(mut parsed) = serde_json::from_value::<blastfurnace_proto::Card>(card.clone()) {
            for t in parsed.texts_mut() {
                *t = blastfurnace_proto::firewall::redact(t).0;
            }
            card = json!(parsed);
        }
        let body = blastfurnace_proto::firewall::redact(&format!(
            "**{} asks permission**: {}",
            self.agent.display(),
            title
        ))
        .0;
        let mut req = json!({"action": "comment", "post": self.post, "body": body, "card": card});
        if let Some(rc) = self.run["request_comment"].as_str() {
            req["parent"] = json!(rc);
        }
        let posted = match self.c.call(&req) {
            Ok(p) => p,
            Err(e) => {
                // Can't ask: deny.
                self.log.push(
                    json!({"kind": "error", "text": format!("couldn't ask for permission: {e:#}")}),
                );
                let outcome = match pick(&options, "reject") {
                    Some(o) => json!({"outcome": "selected", "optionId": o.id}),
                    None => json!({"outcome": "cancelled"}),
                };
                self.conn.respond(&id, json!({ "outcome": outcome }));
                return;
            }
        };
        self.waiting = Some(Waiting {
            rpc: id,
            comment: posted["comment"].as_str().unwrap_or("").to_string(),
            options,
            title,
            deadline: Instant::now() + Duration::from_secs(self.cfg.permission_timeout_secs),
            seen: false,
        });
        self.sign("needs_approval", &self.summary_now());
        self.dirty = false;
        if self.lent.is_some() {
            // The lender answers: a nudge (and card) to them.
            let _ = self.c.call(&json!({"action": "ai_borrow_tool_ask", "run": self.run_id,
                "comment": self.waiting.as_ref().map(|w| w.comment.clone()), "tool": cut(&title_for_nudge(&self.waiting), 200)}));
        }
        if super::run_info(self.c, &self.run_id).is_ok_and(|i| i.state == "needs_approval") {
            if let Some(w) = &mut self.waiting {
                w.seen = true;
            }
        }
    }

    /// Stopped or handed on: cancel the turn, give the agent a moment, end it.
    fn stop(&mut self) {
        if self.held {
            self.conn.pause(false);
            self.held = false;
        }
        if let Some(w) = self.waiting.take() {
            self.conn
                .respond(&w.rpc, json!({"outcome": {"outcome": "cancelled"}}));
        }
        for (id, _) in std::mem::take(&mut self.queue) {
            self.conn
                .respond(&id, json!({"outcome": {"outcome": "cancelled"}}));
        }
        if let Some(sid) = self.session.clone() {
            let _ = self
                .conn
                .notify("session/cancel", json!({ "sessionId": sid }));
        }
        if let Some(pid) = self.prompt_id {
            let since = Instant::now();
            while since.elapsed() < GRACE {
                match self.conn.recv(Duration::from_millis(100)) {
                    Some(Incoming::Response { id, .. }) if id == pid => break,
                    Some(Incoming::Request { id, method, .. }) => {
                        if method == "session/request_permission" {
                            self.conn
                                .respond(&id, json!({"outcome": {"outcome": "cancelled"}}));
                        } else {
                            self.conn
                                .respond_error(&id, INVALID_PARAMS, "the run was stopped");
                        }
                    }
                    Some(Incoming::Closed) => break,
                    _ => {}
                }
            }
        }
        self.log.push(json!({"kind": "stopped"}));
    }

    /// Ends the agent and everything it started.
    fn end(&mut self) {
        self.terms.kill_all();
        let left = self.conn.end();
        if !left.is_empty() {
            let body = format!(
                "Couldn't stop everything this run started. Still there, and maybe working: {}. Stop them in Scion.",
                left.join(", ")
            );
            let body = blastfurnace_proto::firewall::redact(&scrub(self.c, &body)).0;
            let _ = self
                .c
                .call(&json!({"action": "comment", "post": self.post, "body": body}));
        }
        // Nothing of its reads them now.
        if let Some(d) = self.desk.borrow_mut().as_mut() {
            d.close();
        }
    }
}

fn title_for_nudge(w: &Option<Waiting>) -> String {
    w.as_ref().map(|w| w.title.clone()).unwrap_or_default()
}

/// The option of a kind (`allow`, `reject`): the `_once` one first.
fn pick(options: &[Opt], kind: &str) -> Option<Opt> {
    options
        .iter()
        .find(|o| o.kind == format!("{kind}_once"))
        .or_else(|| options.iter().find(|o| o.kind.starts_with(kind)))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_that_starts_in_auto_is_set_to_ask() {
        let offered = |current: &str| {
            json!([{"id": "mode", "category": "mode", "type": "select", "currentValue": current,
                    "options": [{"value": "auto", "name": "Auto"}, {"value": "default", "name": "Manual"},
                                {"value": "acceptEdits", "name": "Accept edits"}]}])
        };
        let none = BTreeMap::new();
        assert_eq!(
            asks_first(&offered("auto"), &none).as_deref(),
            Some("default")
        );
        assert_eq!(asks_first(&offered("default"), &none), None);
        // What acp.json says wins.
        let mut chosen = BTreeMap::new();
        chosen.insert("mode".to_string(), "acceptEdits".to_string());
        assert_eq!(asks_first(&offered("auto"), &chosen), None);
        // An agent without a mode called default is left as it is.
        let codex = json!([{"id": "mode", "currentValue": "auto",
                            "options": [{"value": "read-only"}, {"value": "auto"}]}]);
        assert_eq!(asks_first(&codex, &none), None);
        assert_eq!(asks_first(&Value::Null, &none), None);
    }

    #[test]
    fn what_is_cut_fits_a_card() {
        assert_eq!(cut("short", 60), "short");
        for long in ["a".repeat(500), "鉄".repeat(200)] {
            for max in [60, 200, 400] {
                let c = cut(&long, max);
                assert!(c.len() <= max && c.ends_with('…'), "{} of {max}", c.len());
            }
        }
    }

    #[test]
    fn a_model_is_chosen_from_what_the_agent_offers() {
        let offered = json!([
            {"id": "model", "category": "model", "type": "select", "currentValue": "a/one", "options": [
                {"group": "a", "name": "A", "options": [{"value": "a/one", "name": "One"}, {"value": "a/two", "name": "Two"}]}]},
            {"id": "thinking", "category": "thought_level", "type": "select", "currentValue": "low",
             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]}]);
        let s = |x: &str| x.to_string();
        assert_eq!(
            option_for(&offered, "model", "a/one").unwrap(),
            (s("model"), s("a/one"), true)
        );
        assert_eq!(
            option_for(&offered, "model", "two").unwrap(),
            (s("model"), s("a/two"), false)
        );
        assert_eq!(
            option_for(&offered, "thought_level", "high").unwrap(),
            (s("thinking"), s("high"), false)
        );
        let e = option_for(&offered, "model", "b/three")
            .unwrap_err()
            .to_string();
        assert!(e.contains("a/one, a/two"), "{e}");
        assert!(option_for(&Value::Null, "model", "x").is_err());
    }
}
