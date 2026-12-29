// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace worker`: make this machine a node that runs Apprentices.
//!
//!     blastfurnace worker name="Build Mac" runner=claude-code command='claude -p'
//!     blastfurnace worker name="Build Mac" runner=codex command='codex exec'
//!     blastfurnace worker name="GPU box" runner=ollama command='ollama run llama3' space=s_123
//!
//! The worker offers itself as a node, then waits for runs placed on it (by
//! anyone, from any app, or handed off from another node). For each run it
//! pipes the post and its thread to `command` on stdin, with BLASTFURNACE_RUN,
//! BLASTFURNACE_POST, BLASTFURNACE_SPACE and BLASTFURNACE_AGENT set, posts what the command
//! printed as a reply, and marks the run done or failed. The agent can be
//! anything that reads a prompt and prints an answer; it can also call
//! `blastfurnace` itself to do more. Progress is signed by this device, so only
//! this node can report on a run while it holds it.
//!
//! While a command runs the worker looks at the run every two seconds: when
//! it's paused (Forge Floor) the command's process group is suspended until
//! the run is queued again, and when it's stopped or handed on the command
//! is killed and nothing is reported.
//!
//! Whose runs it takes: the ones its own account asks for, in any space,
//! and everyone's in the spaces named with `space=s_1,s_2`. Its owner also
//! says which of the machine's variables an agent's policy may ask for
//! (`credentials=ANTHROPIC_API_KEY,…`; none otherwise) and the weakest
//! isolation it accepts (`min_isolation=none|account|process|container|vm`,
//! `account` otherwise). No server or space setting goes past these. On a
//! machine with nothing else on it, `whole_machine=on` gives runs all of it
//! wherever the server and the agent's policy allow no isolation.
//!
//! With `acp=goose,claude` (or `acp=all`) the node runs ACP agents instead
//! (or as well): coding agents that speak the Agent Client Protocol, listed
//! in `acp.json` in the Blastfurnace folder (or `acp_config=path`). They are
//! offered as runners `acp:<name>`; a run goes to the agent whose `handles`
//! name its Apprentice (or that has the Apprentice's name), else to
//! `command` when there is one, else to the first agent. See
//! `blastfurnace_client::acp`.
//!
//!     blastfurnace worker name="Build Mac" acp=all
//!
//! Lent AI (feature `ai.lend`): before it starts a run, the worker asks
//! the server (`ai_borrow_check`) whether it may. Runs its own account
//! asked for always may; a teammate's run may when it came through an
//! approved request on an offer of this node that still has room (once a
//! node is lent, others reach it only that way). A borrowed run is cut
//! off at the offer's `max_minutes`, its reply starts with "Agent of
//! @borrower, on @lender's AI", and the worker reports it finished
//! (`ai_borrow_done`). Keys and sign-ins never leave this machine.

use anyhow::{bail, Context, Result};
use blastfurnace_client::Client;
use serde_json::{json, Map, Value};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The most of a command's output that goes into a reply.
const MAX_OUTPUT: usize = 60_000;

fn call(c: &Client, req: Value) -> Result<Value> {
    c.call(&req)
}

pub fn run(c: &Client, args: &Map<String, Value>) -> Result<()> {
    use blastfurnace_client::acp::AcpConfig;
    let get = |k: &str| args.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let command = get("command");
    // ACP agents: all of acp.json, or the ones named.
    let acp = match get("acp") {
        Some(names) => {
            let path = get("acp_config")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| AcpConfig::path(c));
            let mut cfg = AcpConfig::load(&path)?;
            if names != "all" {
                let want: Vec<&str> = names.split([',', ' ']).filter(|x| !x.is_empty()).collect();
                for w in &want {
                    if !cfg.agents.iter().any(|a| a.name == *w) {
                        bail!("{} has no ACP agent named {w}", path.display());
                    }
                }
                cfg.agents.retain(|a| want.contains(&a.name.as_str()));
            }
            if cfg.agents.is_empty() {
                bail!("{} lists no ACP agents", path.display());
            }
            Some(cfg)
        }
        None => None,
    };
    // Containers for runs given a sandbox (feature `sandboxes`).
    let sandbox = blastfurnace_client::sandbox::local::Config::from_args(&get)?;
    let terminals_only = args.get("terminals").is_some();
    // Searches from the owner's other machines (feature `machines.search`):
    // on when `machine_search_set` turned them on here.
    let searches = blastfurnace_client::machines::is_on(c)
        && !args.get("once").and_then(|v| v.as_bool()).unwrap_or(false);
    if command.is_none() && acp.is_none() && sandbox.is_none() && !terminals_only && !searches {
        bail!("worker needs command='…' (what to run for each job), acp=<agents>|all (ACP agents from acp.json) or sandbox=docker|container|auto with sandbox_image=… and sandbox_command=…")
    }
    let name = get("name").unwrap_or_else(|| "Worker".into());
    let runner = get("runner").unwrap_or_else(|| "shell".into());
    let once = args.get("once").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut runners = acp.as_ref().map(AcpConfig::runners).unwrap_or_default();
    if command.is_some() {
        runners.push(runner);
    }
    if let Some(s) = &sandbox {
        runners.push(s.runner());
    }
    let list = |k: &str| -> Vec<String> {
        get(k)
            .unwrap_or_default()
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    };
    // What this machine's owner allows, whatever a server or a space asks.
    let whole_machine = args
        .get("whole_machine")
        .is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("on")));
    let rules = blastfurnace_client::isolation::NodeRules {
        whole_machine,
        minimum: match get("min_isolation") {
            Some(l) => blastfurnace_proto::policy::Level::parse(&l)?,
            None if whole_machine => blastfurnace_proto::policy::Level::None,
            None => blastfurnace_client::isolation::NodeRules::default().minimum,
        },
        credentials: list("credentials"),
    };
    rules.save(c)?;
    // Anyone can add this account to a space of theirs, so without
    // `space=` it takes its own account's runs only (and approved
    // borrowed ones).
    let spaces = list("space");
    let account = c.session()?.context("sign in first")?.account;
    // Terminals (feature `terminals`): its owner's shells, when turned on.
    let terminals = args
        .get("terminals")
        .map(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("on")))
        .unwrap_or(false)
        && cfg!(unix)
        && !once;
    // A machine only for terminals takes no runs.
    let takes_runs = command.is_some() || acp.is_some() || sandbox.is_some();
    // Jobs its owner writes to themself on other devices (feature
    // `machines.jobs`): on when `jobs_here` turned them on.
    let takes_jobs = takes_runs && !once && blastfurnace_client::jobs::is_on(c);
    let offer = json!({"action": "offer_node", "name": name, "runners": runners, "accepting": takes_runs,
                       "terminals": blastfurnace_client::terminal::offer(terminals)});
    let offers: Vec<Value> = if spaces.is_empty() {
        vec![offer]
    } else {
        spaces
            .iter()
            .map(|s| {
                let mut o = offer.clone();
                o["space"] = json!(s);
                o
            })
            .collect()
    };
    let (mut node, mut count) = (String::from("?"), 0);
    for o in offers {
        let me = call(c, o)?;
        node = me["node"].as_str().unwrap_or("?").to_string();
        count += me["spaces"].as_array().map_or(0, |a| a.len());
    }
    eprintln!("blastfurnace worker: node {node} is taking work in {count} space(s)");
    if spaces.is_empty() {
        eprintln!("blastfurnace worker: only runs you ask for yourself; name spaces (space=s_…,s_…) to take everyone's there");
    }
    let sandbox_node = match sandbox {
        Some(cfg) => Some(blastfurnace_client::sandbox::local::Node::offer(c, cfg)?),
        None => None,
    };
    // Secrets given to runs whose worker was killed.
    if let Err(e) = blastfurnace_client::secrets::desk::sweep(c) {
        eprintln!("blastfurnace worker: couldn't remove what an earlier worker left: {e:#}");
    }
    // A mistake in worktrees.json shows now, not at the first run.
    blastfurnace_client::worktree::Config::load(c)?;
    std::thread::scope(|scope| {
        if terminals {
            eprintln!(
                "blastfurnace worker: terminals are on: devices you allow here can open your shell"
            );
            scope.spawn(|| {
                if let Err(e) = blastfurnace_client::terminal::serve(c) {
                    eprintln!("blastfurnace worker: terminals stopped: {e:#}");
                }
            });
        }
        if searches {
            eprintln!(
                "blastfurnace worker: devices you allow here can search what this machine shares"
            );
            scope.spawn(|| {
                if let Err(e) = blastfurnace_client::machines::serve(c) {
                    eprintln!("blastfurnace worker: searches stopped: {e:#}");
                }
            });
        }
        if takes_jobs {
            eprintln!(
                "blastfurnace worker: starts the jobs you write to yourself on your other devices"
            );
            scope.spawn(|| {
                if let Err(e) = blastfurnace_client::jobs::serve(c) {
                    eprintln!("blastfurnace worker: jobs to yourself stopped: {e:#}");
                }
            });
        }
        work_loop(
            c,
            once,
            &account,
            &spaces,
            sandbox_node.as_ref(),
            acp.as_ref(),
            command.as_deref(),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn work_loop(
    c: &Client,
    once: bool,
    account: &str,
    spaces: &[String],
    sandbox: Option<&blastfurnace_client::sandbox::local::Node>,
    acp: Option<&blastfurnace_client::acp::AcpConfig>,
    command: Option<&str>,
) -> Result<()> {
    if command.is_none() && acp.is_none() && sandbox.is_none() {
        // Terminals only: nothing else to do here.
        if once {
            return Ok(());
        }
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    let mut last_wipe = 0i64;
    // Borrowed runs waiting to start (feature ai.lend): when to ask again.
    let mut waiting: std::collections::HashMap<String, i64> = Default::default();
    loop {
        // Shred logs past their retention, and tidy up, at most hourly.
        if blastfurnace_proto::now_ms() - last_wipe > 3_600_000 {
            last_wipe = blastfurnace_proto::now_ms();
            let _ = c.log_wipe(c.retention_days());
            // Runs' copies with nothing to lose, past the time the node's
            // owner set (feature `worktrees`).
            match blastfurnace_client::worktree::tidy(c) {
                Ok(gone) if !gone.is_empty() => eprintln!(
                    "blastfurnace worker: removed {} run(s)' working copies with nothing to lose",
                    gone.len()
                ),
                Ok(_) => {}
                Err(e) => eprintln!("blastfurnace worker: couldn't tidy working copies: {e:#}"),
            }
        }
        let _ = call(
            c,
            json!({"action": "sync", "wait": if once { 0 } else { 25 }}),
        );
        let runs = call(c, json!({"action": "node_runs"}))?;
        for r in runs.as_array().cloned().unwrap_or_default() {
            if r["state"] != "queued" {
                continue;
            }
            let id = r["id"].as_str().unwrap_or("").to_string();
            let now = blastfurnace_proto::now_ms();
            if waiting.get(&id).is_some_and(|t| *t > now) {
                continue;
            }
            // Someone else's run on this node: only through an offer of
            // this AI that the server says has room (feature ai.lend).
            let gate = match call(
                c,
                json!({"action": "ai_borrow_check", "run": id, "sandbox": sandbox.is_some()}),
            ) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("blastfurnace worker: run {id}: couldn't check it: {e:#}");
                    waiting.insert(id, now + 15_000);
                    continue;
                }
            };
            if gate["allowed"] != true {
                if gate["wait"] == true {
                    waiting.insert(id, now + 15_000);
                } else {
                    let why = gate["reason"]
                        .as_str()
                        .unwrap_or("not allowed on this node");
                    eprintln!("blastfurnace worker: run {id} refused: {why}");
                    let _ = set(c, &r, "failed", Some(&format!("Refused: {why}")), None);
                }
                continue;
            }
            waiting.remove(&id);
            if gate["borrowed"] != true
                && r["requested_by"]["id"] != account
                && !open_to(c, &r, spaces)
            {
                let why = "this node takes only its owner's runs here; its owner adds the space to the worker (space=…) to take others'";
                eprintln!("blastfurnace worker: run {id} refused: {why}");
                let _ = set(c, &r, "failed", Some(&format!("Refused: {why}")), None);
                continue;
            }
            if let Some(node) = &sandbox {
                match blastfurnace_client::sandbox::local::work(c, &r, node) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("blastfurnace worker: run {id}: {e:#}");
                        continue;
                    }
                }
            }
            let lent = (gate["borrowed"] == true).then_some(&gate);
            let handle = r["agent"]["handle"].as_str().unwrap_or("");
            let agent = acp.as_ref().and_then(|a| {
                a.agent_for(handle)
                    .or_else(|| command.is_none().then(|| a.agents.first()).flatten())
            });
            let done = match (agent, &command) {
                (Some(agent), _) => {
                    let cfg = acp.as_ref().expect("an ACP agent comes from the config");
                    blastfurnace_client::acp::run::work_lent(c, &r, agent, cfg, lent).map(|_| ())
                }
                (None, Some(command)) => work(c, &r, command, lent),
                (None, None) => Ok(()),
            };
            if let Some(g) = lent {
                // What the borrower's run took, for both to see.
                let _ = call(
                    c,
                    json!({"action": "ai_borrow_done", "run": id, "ok": done.is_ok(), "request": g["request"]}),
                );
            }
            if let Err(e) = done {
                eprintln!("blastfurnace worker: run {}: {e:#}", r["id"]);
            }
        }
        if once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Whether the run is in one of the spaces whose runs this node takes from
/// everyone.
fn open_to(c: &Client, r: &Value, spaces: &[String]) -> bool {
    !spaces.is_empty()
        && call(
            c,
            json!({"action": "tree", "post": r["post"], "max_depth": 1}),
        )
        .is_ok_and(|t| spaces.iter().any(|s| t["card"]["space"] == s.as_str()))
}

fn set(
    c: &Client,
    r: &Value,
    state: &str,
    summary: Option<&str>,
    result_comment: Option<&str>,
) -> Result<()> {
    let mut req = json!({"action": "run", "run": r["id"], "post": r["post"], "agent": r["agent"]["id"], "state": state});
    if let Some(s) = summary {
        req["summary"] = json!(s);
    }
    if let Some(rc) = result_comment {
        req["result_comment"] = json!(rc);
    }
    call(c, req).map(|_| ())
}

fn prompt(detail: &Value, request_comment: Option<&str>) -> String {
    let mut p = format!(
        "# {}\n\n{}\n",
        detail["card"]["title"].as_str().unwrap_or(""),
        detail["body"].as_str().unwrap_or("")
    );
    for cm in detail["comments"].as_array().into_iter().flatten() {
        let who = cm["author"]["name"].as_str().unwrap_or("someone");
        let mark = if cm["id"].as_str() == request_comment {
            " (asking you)"
        } else {
            ""
        };
        p.push_str(&format!(
            "\n---\n{who}{mark}:\n{}\n",
            cm["body"].as_str().unwrap_or("")
        ));
    }
    p
}

/// Status reactions on the ask (or the post): 👀 picked up, then ✅ or ❌.
pub fn react(c: &Client, r: &Value, emoji: &str, on: bool) {
    let target = r["request_comment"]
        .as_str()
        .or(r["post"].as_str())
        .unwrap_or("");
    let _ = call(
        c,
        json!({"action": "react", "target": target, "emoji": emoji, "on": on}),
    );
}

/// A reason, as a run's summary carries it.
fn short(t: &str) -> String {
    blastfurnace_proto::firewall::redact(t)
        .0
        .chars()
        .take(500)
        .collect()
}

/// Where run `r` works: its folder, its copy of a checkout if it has one,
/// and whether the folder is a private one to seal and shred afterwards.
fn folder(
    c: &Client,
    r: &Value,
    space: &str,
    title: &str,
    level: blastfurnace_client::isolation::Level,
) -> Result<(
    std::path::PathBuf,
    Option<blastfurnace_client::worktree::Copy>,
    bool,
)> {
    use blastfurnace_client::worktree::{prepare, Config};
    let cfg = Config::load(c)?;
    if let Some(repo) = cfg.repo_for(space) {
        return Ok(match prepare(c, r, space, title, &repo, level)? {
            Some(t) => (t.dir.clone(), Some(t), false),
            None => (repo, None, false),
        });
    }
    let workdir = c.dir().join("work").join(r["id"].as_str().unwrap_or("run"));
    std::fs::create_dir_all(&workdir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&workdir, std::fs::Permissions::from_mode(0o700));
    }
    Ok((workdir, None, true))
}

/// Runs `command` for run `r`. `lent` is the server's answer for a run
/// borrowed through an offer of this AI: its time limit and who it's for.
fn work(c: &Client, r: &Value, command: &str, lent: Option<&Value>) -> Result<()> {
    let post = r["post"].as_str().context("run without post")?;
    react(c, r, "👀", true);
    let detail = call(c, json!({"action": "tree", "post": post, "max_depth": 64}))?;
    set(c, r, "running", Some("Working on it"), None)?;
    let run_id = r["id"].as_str().unwrap_or("run").to_string();
    let started = blastfurnace_proto::now_ms();
    let mut sent_prompt = String::new();
    let refuse = |why: &str| {
        react(c, r, "👀", false);
        react(c, r, "❌", true);
        set(c, r, "failed", Some(why), None)
    };
    // Kept apart as the server's setting and the agent's policy say, or
    // refused (feature `isolation`). Only the run's own variables and the
    // credentials the policy names reach the command.
    let space = detail["card"]["space"].as_str().unwrap_or("").to_string();
    let ready = match blastfurnace_client::isolation::ready(c, r, &space, &[])? {
        Ok(x) => x,
        Err(why) => return refuse(&format!("Refused: {why}")),
    };
    // The run's own copy of the checkout `worktrees.json` names for the
    // space (feature `worktrees`), or a private working folder; whatever
    // the run leaves in that is sealed into this device's encrypted log
    // and the files are shredded.
    let title = detail["card"]["title"].as_str().unwrap_or("");
    let (workdir, copy, private) = match folder(c, r, &space, title, ready.level()) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("blastfurnace worker: run {run_id}: {e:#}");
            return refuse(&short(&format!("{e:#}")));
        }
    };
    let mut iso = ready.start(c, r, &space, &workdir, "/bin/sh", copy.as_ref())?;
    iso.with_env(&[
        ("BLASTFURNACE_WORKDIR".into(), workdir.display().to_string()),
        (
            "BLASTFURNACE_RUN".into(),
            r["id"].as_str().unwrap_or("").into(),
        ),
        ("BLASTFURNACE_POST".into(), post.into()),
        ("BLASTFURNACE_SPACE".into(), space.clone()),
        (
            "BLASTFURNACE_AGENT".into(),
            r["agent"]["handle"].as_str().unwrap_or("").into(),
        ),
    ]);
    // Where its agent asks for secrets (feature `agents.secret_requests`).
    // Dropped last: what is said here is cleaned of their values until then.
    let mut desk = blastfurnace_client::secrets::desk::Desk::open(
        c,
        r,
        &space,
        &iso.home,
        iso.env.iter().map(|(k, _)| k.clone()).collect(),
        iso.enforced.isolation.backend == "account",
    );
    if let Some(var) = desk.var() {
        iso.with_env(&[var]);
    }
    let iso = std::sync::Arc::new(iso);
    let gone = blastfurnace_client::isolation::Gone {
        c,
        run: r,
        space: space.clone(),
        w: iso.clone(),
        copy,
    };
    let mut setup = None;
    if let Some(t) = &gone.copy {
        match t.set_up(c, |program, args| iso.command(program, args)) {
            Ok(said) => setup = said,
            Err(e) => {
                drop(gone);
                eprintln!("blastfurnace worker: run {run_id}: {e:#}");
                return refuse(&short(&format!("{e:#}")));
            }
        }
    }
    let mut cmd = iso.command("/bin/sh", &["-c".to_string(), command.to_string()]);
    // Its own process group, so pausing or stopping reaches everything it starts.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .current_dir(&workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't start the command")?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut p = String::new();
        // What the team and this machine remember, ahead of the thread.
        if let Ok(m) = call(c, json!({"action": "memory_context"})) {
            if let Some(ctx) = m["context"].as_str().filter(|x| !x.trim().is_empty()) {
                p.push_str(&format!("# Memory\n{ctx}\n\n"));
            }
        }
        // The team's approved skills granted to this Apprentice, by name;
        // the agent fetches one with skill_get when it needs it.
        if let Ok(list) = call(c, json!({"action": "skills_list", "run": run_id})) {
            let rows: Vec<String> = list
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| {
                    format!(
                        "- {}: {}",
                        x["name"].as_str().unwrap_or(""),
                        x["description"].as_str().unwrap_or("")
                    )
                })
                .collect();
            if !rows.is_empty() {
                p.push_str(&format!(
                    "# Skills\nThe team's skills you may use. Read one with `blastfurnace skill_get name=…` (or the skill_get tool).\n{}\n\n",
                    rows.join("\n")
                ));
            }
        }
        if let Some(t) = &gone.copy {
            p.push_str(&format!("# Your folder\n{}\n\n", t.note()));
        }
        if let Some(note) = desk.note() {
            p.push_str(&format!("{note}\n"));
        }
        // What the asker's other machines know about it (`machines.search`).
        if lent.is_none() {
            let found = blastfurnace_client::machines::for_run(c, r, &detail);
            if !found.is_empty() {
                p.push_str(&format!(
                    "{}\n\n{found}\n",
                    blastfurnace_proto::untrusted::NOTE
                ));
            }
        }
        p.push_str(&prompt(&detail, r["request_comment"].as_str()));
        // The firewall: no secret from the thread reaches the agent's command.
        let p = blastfurnace_proto::firewall::redact(&p).0;
        let _ = stdin.write_all(p.as_bytes());
        sent_prompt = p;
    }
    let limit = [
        lent.and_then(|g| g["max_minutes"].as_u64()),
        iso.enforced.limits.max_minutes.map(|m| m as u64),
    ]
    .into_iter()
    .flatten()
    .min()
    .map(|m| Duration::from_secs(m * 60));
    let out = watch(c, r, child, limit, &mut desk);
    // Nothing of its reads the values now.
    desk.close();
    // Before the run is done, so its row says what is in its copy by then.
    drop(gone);
    let Some(out) = out? else {
        // Stopped (or handed on) while it ran: say nothing more.
        react(c, r, "👀", false);
        eprintln!("blastfurnace worker: run {run_id} was stopped");
        return Ok(());
    };
    // The whole run, in the encrypted log (secrets redacted here too).
    let mut records = vec![
        json!({"kind": "run", "run": run_id, "post": post, "agent": r["agent"]["handle"], "command": command, "started": started, "ended": blastfurnace_proto::now_ms(), "exit": out.status.code()}),
        json!({"kind": "prompt", "text": sent_prompt}),
        json!({"kind": "stdout", "text": blastfurnace_proto::firewall::redact(&String::from_utf8_lossy(&out.stdout)).0}),
        json!({"kind": "stderr", "text": blastfurnace_proto::firewall::redact(&String::from_utf8_lossy(&out.stderr)).0}),
    ];
    if let Some(t) = setup {
        records.push(json!({"kind": "setup", "text": t}));
    }
    if private {
        match blastfurnace_client::logs::seal_workdir(&workdir) {
            Ok(files) => records.extend(files),
            Err(e) => records.push(
                json!({"kind": "error", "text": format!("couldn't seal the working folder: {e:#}")}),
            ),
        }
    }
    if let Err(e) = c.write_log("run", &records) {
        eprintln!("worker: couldn't write the run's log: {e:#}");
    }
    let clean = |b: &[u8]| c.without_secrets(&String::from_utf8_lossy(b));
    let mut text = clean(&out.stdout).trim().to_string();
    if !out.status.success() {
        let err = clean(&out.stderr);
        text = format!("{text}\n\n```\n{}\n```", err.trim());
    }
    // Before the text is cut: a sign-in the run couldn't use.
    let signed_out = !out.status.success() && claude_signed_out(&text);
    if signed_out {
        text = SIGN_IN_NOTE.into();
    }
    if text.len() > MAX_OUTPUT {
        let mut cut = MAX_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n\n…(cut)");
    }
    if text.trim().is_empty() {
        text = "(no output)".into();
    }
    if out.timed_out {
        text = format!(
            "{text}\n\n(Stopped after {} minutes, the limit for this run.)",
            limit.map_or(0, |l| l.as_secs() / 60)
        );
    }
    // Whose agent this was, and on whose AI (feature ai.lend).
    if let Some(a) = lent.and_then(|g| g["attribution"].as_str()) {
        text = format!("_{a}_\n\n{text}");
    }
    // …and none it prints goes back into the thread.
    let text = blastfurnace_proto::firewall::redact(&text).0;
    let mut reply = json!({"action": "comment", "post": post, "body": text});
    if let Some(rc) = r["request_comment"].as_str() {
        reply["parent"] = json!(rc);
    }
    // Paused as it finished: hold the result until it's resumed or stopped.
    loop {
        match control(c, &run_id) {
            Control::Go => break,
            Control::Hold => std::thread::sleep(Duration::from_secs(2)),
            Control::Drop => {
                react(c, r, "👀", false);
                return Ok(());
            }
        }
    }
    let posted = call(c, reply)?;
    let ok = out.status.success() && !out.timed_out;
    react(c, r, "👀", false);
    react(c, r, if ok { "✅" } else { "❌" }, true);
    set(
        c,
        r,
        if ok { "done" } else { "failed" },
        Some(if out.timed_out {
            "Ran past its time limit"
        } else if ok {
            "Done"
        } else if signed_out {
            "Claude Code couldn't use a sign-in"
        } else {
            "The command failed"
        }),
        posted["comment"].as_str(),
    )
}

/// What the thread gets instead of Claude Code's own "run /login", which
/// would be wrong advice: its person may well be signed in on the machine.
const SIGN_IN_NOTE: &str = "Claude Code had no sign-in it could use in this run. Runs are kept apart from this machine's home folder and keychain, so a sign-in there doesn't reach them, even if Claude Code works in a terminal.\n\nTo let runs use your account, run `claude setup-token` on this machine and put the token it shows in `CLAUDE_CODE_OAUTH_TOKEN` where the worker starts. Start the worker with `credentials=CLAUDE_CODE_OAUTH_TOKEN`, and name the same variable in the agent's policy (`agent_policy_set`).\n\nA worker with `whole_machine=on` uses the normal sign-in instead, where the server and the policy allow runs that aren't kept apart. Such a run can read and change everything on the machine.";

/// Whether this is all a failed Claude Code had to say: it isn't signed in.
/// Only a short answer counts, so an agent writing about it isn't replaced.
fn claude_signed_out(text: &str) -> bool {
    text.len() < 400 && text.contains("Not logged in") && text.contains("/login")
}

/// Says that the run is under way, or waits for a secret its agent asked
/// for.
fn at_work(
    c: &Client,
    r: &Value,
    desk: &blastfurnace_client::secrets::desk::Desk<'_>,
) -> Result<()> {
    if !desk.waiting() {
        return set(c, r, "running", Some("Working on it"), None);
    }
    use blastfurnace_client::secrets::WAITING;
    call(
        c,
        json!({"action": "run", "run": r["id"], "post": r["post"], "agent": r["agent"]["id"], "state": "needs_approval",
               "summary": WAITING, "steps": [{"text": WAITING, "state": "running"}]}),
    )
    .map(|_| ())
}

/// What a command left: its output, and whether it was cut off at its
/// time limit.
struct Finished {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
}

/// What the run's owner wants now (feature `floor`): a node sees pause and
/// stop on its next poll of `node_runs`.
enum Control {
    /// Queued or running: go on (after a resume, say so again).
    Go,
    /// Paused: hold the work where it is.
    Hold,
    /// Stopped, finished or handed to another node: drop it.
    Drop,
}

fn control(c: &Client, run: &str) -> Control {
    let _ = call(c, json!({"action": "sync", "wait": 0}));
    let Ok(runs) = call(c, json!({"action": "node_runs"})) else {
        return Control::Go;
    };
    let state = runs
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["id"] == run)
        .map(|x| x["state"].as_str().unwrap_or("").to_string());
    match state.as_deref() {
        Some("paused") => Control::Hold,
        Some("queued") | Some("running") | Some("needs_approval") => Control::Go,
        _ => Control::Drop,
    }
}

/// Signals the command's whole process group.
fn signal(child: &std::process::Child, sig: &str) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args([&format!("-{sig}"), "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = (child, sig);
}

/// Waits for the command, checking every two seconds whether the run was
/// paused (the command is suspended until it's resumed) or stopped (the
/// command is killed: `None`).
fn watch(
    c: &Client,
    r: &Value,
    mut child: std::process::Child,
    limit: Option<Duration>,
    desk: &mut blastfurnace_client::secrets::desk::Desk<'_>,
) -> Result<Option<Finished>> {
    use std::io::Read;
    let run = r["id"].as_str().unwrap_or("").to_string();
    let read = |p: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut b);
            }
            b
        })
    };
    let out = read(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = read(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let mut held = false;
    let mut checked = std::time::Instant::now();
    let began = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        // A borrowed run's time limit (paused time counts too).
        if limit.is_some_and(|l| began.elapsed() >= l) {
            signal(&child, "CONT");
            signal(&child, "KILL");
            let _ = child.kill();
            timed_out = true;
            break child.wait()?;
        }
        if checked.elapsed() >= Duration::from_secs(2) {
            checked = std::time::Instant::now();
            match control(c, &run) {
                Control::Hold if !held => {
                    signal(&child, "STOP");
                    held = true;
                }
                Control::Go if held => {
                    signal(&child, "CONT");
                    held = false;
                    desk.tick();
                    let _ = at_work(c, r, desk);
                }
                Control::Go => {
                    if desk.tick() {
                        let _ = at_work(c, r, desk);
                    }
                }
                Control::Drop => {
                    signal(&child, "CONT");
                    signal(&child, "KILL");
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(None);
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    Ok(Some(Finished {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        timed_out,
    }))
}

#[cfg(test)]
mod tests {
    use super::claude_signed_out;

    #[test]
    fn only_claude_codes_own_words_count_as_signed_out() {
        assert!(claude_signed_out(
            "Not logged in · Please run /login\n\n```\n\n```"
        ));
        assert!(!claude_signed_out("The tests fail: 2 of 14."));
        let long = format!("{} Not logged in, so I ran /login.", "Report. ".repeat(80));
        assert!(!claude_signed_out(&long));
    }
}
