// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! ACP Apprentices (feature `acp`): coding agents that speak the Agent
//! Client Protocol (<https://agentclientprotocol.com>, protocol version 1,
//! JSON-RPC 2.0 over stdio) run a node's runs.
//!
//! A node lists its agents in `acp.json` in its Blastfurnace folder (see
//! [`AcpConfig`]) and publishes them in its signed `node_set` as runners
//! named `acp:<name>`. For a run, [`run::work`] starts the agent in its own
//! process group, opens a session in the run's folder, sends the ask, turns
//! the agent's plan and tool calls into the run's steps, serves its file and
//! terminal requests inside that folder only, turns its permission requests
//! into approvals on the run's post, and posts its last message as the
//! result. The JSON-RPC subset is implemented here directly, with no ACP
//! library: it is small, and the node stays synchronous like the rest of
//! the client.

pub mod docker;
pub(crate) mod mcp;
pub(crate) mod rpc;
pub mod run;
pub(crate) mod sandbox;
pub mod scion;

use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The ACP protocol version this client speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// The card kind of a permission request on a run's post.
pub const PERMISSION_CARD: &str = "acp_permission";
/// The card kind of an answer to one.
pub const ANSWER_CARD: &str = "acp_permission_answer";
/// A message for a working agent (feature `run.chat`).
pub const MESSAGE_CARD: &str = "run_message";
/// A question an agent asked and waits on (feature `run.chat`).
pub const QUESTION_CARD: &str = "run_question";

/// What a node does with a kind of tool call when the agent asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Answer yes at once (the agent's "allow once" option).
    Allow,
    /// Ask who asked for the run, or a reviewer, on the run's post.
    Ask,
    /// Answer no at once.
    Deny,
}

/// One ACP agent this node can run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Its runner name is `acp:<name>`: 1 to 60 of a-z, 0-9, `.`, `_`, `-`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The program (found on PATH, or a path); filled in from the registry
    /// for `npx` and `uvx` agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Names of variables passed on from the node's environment (API keys,
    /// say). Nothing else of the node's environment reaches the agent but
    /// PATH, HOME, USER, LOGNAME, SHELL, TMPDIR, TERM and LANG.
    #[serde(default)]
    pub env: Vec<String>,
    /// Variables set to fixed values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// The checkout it works from, whatever the space (else `repos`, else a
    /// private folder for each run). In a Git repository each run gets a
    /// copy of its own (feature `worktrees`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Apprentices (agent handles) whose runs it takes; an agent also takes
    /// runs of the Apprentice with its own name.
    #[serde(default)]
    pub handles: Vec<String>,
    /// An ACP registry id (`claude-acp`, `codex-acp`, `goose`, …) to fill
    /// in command, args, vars and title from the registry file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// It talks to a helper of its own over this machine's loopback
    /// (OpenCode does). Kept apart, a run that may use some hosts may then
    /// also listen on localhost and connect to ports macOS picks (49152 and
    /// up), but not ones something was listening on before it started. Shown as a gap on the run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loopback: bool,
    /// The model to choose at the start of each session, by its value or
    /// name in the agent's own list (ACP's `model` option).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Other session options to set, by id (`effort`, `mode`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    /// A Scion project whose agents do the work instead of a program on
    /// this node: goes with `name`, `title`, `handles` and `model` only.
    /// See [`scion`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scion: Option<scion::ScionConfig>,
    /// A Docker Agent team (or single agent): the full path of its YAML or
    /// HCL file. Fills in `command` (Docker Agent, wherever Docker put it),
    /// `args` and `title`; a kept-apart run may read that one file.
    /// See [`docker`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_team: Option<PathBuf>,
    /// Add the cost the agent reports to the team's Spend. Off unless
    /// asked for: on a flat plan that cost isn't what anyone pays.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spend: bool,
}

impl AgentConfig {
    pub fn runner(&self) -> String {
        format!("acp:{}", self.name)
    }

    pub fn display(&self) -> String {
        self.title.clone().unwrap_or_else(|| self.name.clone())
    }
}

fn half_an_hour() -> u64 {
    1800
}

fn ten_minutes() -> u64 {
    600
}
fn yes() -> bool {
    true
}
fn mib() -> u64 {
    1 << 20
}

/// A node's ACP setup, from `acp.json` in its Blastfurnace folder:
///
/// ```json
/// {
///   "agents": [
///     {"name": "goose", "command": "goose", "args": ["acp"], "env": ["GOOSE_PROVIDER", "ANTHROPIC_API_KEY"]},
///     {"name": "claude", "registry": "claude-acp", "env": ["ANTHROPIC_API_KEY"], "handles": ["builder"]}
///   ],
///   "registry": "/Users/aiko/.config/acp/registry.json",
///   "repos": {"s_…": "/Users/aiko/src/app"},
///   "permissions": {"read": "allow", "search": "allow", "think": "allow", "edit": "ask", "execute": "ask", "default": "ask"},
///   "permission_timeout_secs": 600,
///   "question_timeout_secs": 1800
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpConfig {
    #[serde(default)]
    pub agents: Vec<AgentConfig>,
    /// A local copy of the ACP registry (`registry.json`, as published at
    /// cdn.agentclientprotocol.com); never fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<PathBuf>,
    /// The checkout to work in for runs in a space, by space id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repos: BTreeMap<String, PathBuf>,
    /// By ACP tool kind (`read`, `edit`, `delete`, `move`, `search`,
    /// `execute`, `think`, `fetch`, `switch_mode`, `other`), and `default`
    /// for kinds not named. Unnamed `read`, `search` and `think` are
    /// allowed; anything else asks unless `default` says otherwise.
    #[serde(default)]
    pub permissions: BTreeMap<String, Decision>,
    /// How long a permission request waits for an answer before it is
    /// denied.
    #[serde(default = "ten_minutes")]
    pub permission_timeout_secs: u64,
    /// How long a run whose agent ended its turn with a question waits
    /// for an answer (`run_say`) before it finishes as it is; 0 doesn't
    /// wait (feature `run.chat`).
    #[serde(default = "half_an_hour")]
    pub question_timeout_secs: u64,
    /// Serve `fs/read_text_file` and `fs/write_text_file`.
    #[serde(default = "yes")]
    pub fs: bool,
    /// Serve `terminal/*`.
    #[serde(default = "yes")]
    pub terminal: bool,
    /// The largest file read or written for the agent.
    #[serde(default = "mib")]
    pub max_file_bytes: u64,
    /// The most output a terminal keeps (its end).
    #[serde(default = "mib")]
    pub max_output_bytes: u64,
}

impl Default for AcpConfig {
    fn default() -> Self {
        serde_json::from_value(json!({})).expect("defaults")
    }
}

fn good_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 60
        && n.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_' || b == b'-'
        })
}

impl AcpConfig {
    /// Where a client keeps it.
    pub fn path(c: &Client) -> PathBuf {
        c.dir().join("acp.json")
    }

    /// Reads and checks a config file, filling agents in from the registry.
    pub fn load(path: &Path) -> Result<AcpConfig> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        let mut cfg: AcpConfig = serde_json::from_str(&text)
            .with_context(|| format!("{} isn't a valid ACP config", path.display()))?;
        cfg.resolve()?;
        Ok(cfg)
    }

    /// Fills agents in from the registry and checks them.
    pub fn resolve(&mut self) -> Result<()> {
        let registry: Option<Value> = match &self.registry {
            Some(p) => Some(
                serde_json::from_str(
                    &std::fs::read_to_string(p)
                        .with_context(|| format!("couldn't read the registry {}", p.display()))?,
                )
                .context("the ACP registry isn't JSON")?,
            ),
            None => None,
        };
        let mut seen = std::collections::HashSet::new();
        for a in &mut self.agents {
            scion::check(a)?;
            if let Some(id) = a.registry.clone() {
                let reg = registry.as_ref().ok_or_else(|| {
                    anyhow!(
                        "agent {}: registry needs \"registry\": a local copy of registry.json",
                        a.name
                    )
                })?;
                fill_from_registry(a, reg, &id)?;
            }
            if a.docker_team.is_some() {
                ensure!(
                    a.registry.is_none(),
                    "agent {}: registry and docker_team can't go together",
                    a.name
                );
                docker::fill(a)?;
            }
            ensure!(
                good_name(&a.name),
                "agent name {:?}: use 1 to 60 of a-z, 0-9, ., _ and -",
                a.name
            );
            ensure!(
                seen.insert(a.name.clone()),
                "two agents are named {}",
                a.name
            );
            ensure!(
                a.scion.is_some() || a.command.as_deref().is_some_and(|c| !c.trim().is_empty()),
                "agent {} needs a command",
                a.name
            );
            if let Some(cwd) = &a.cwd {
                ensure!(cwd.is_absolute(), "agent {}: cwd must be absolute", a.name);
            }
            for k in a.env.iter().chain(a.vars.keys()) {
                ensure!(
                    !k.is_empty() && !k.contains('=') && !k.starts_with("BLASTFURNACE_"),
                    "agent {}: bad variable name {k:?}",
                    a.name
                );
            }
        }
        ensure!(self.agents.len() <= 30, "at most 30 ACP agents a node");
        for p in self.repos.values() {
            ensure!(p.is_absolute(), "repos: {} isn't absolute", p.display());
        }
        Ok(())
    }

    /// The agent that takes a run of the Apprentice `handle`.
    pub fn agent_for(&self, handle: &str) -> Option<&AgentConfig> {
        let h = handle.trim_start_matches('@').to_ascii_lowercase();
        self.agents
            .iter()
            .find(|a| {
                a.handles
                    .iter()
                    .any(|x| x.trim_start_matches('@').to_ascii_lowercase() == h)
            })
            .or_else(|| self.agents.iter().find(|a| a.name == h))
    }

    /// What to do when the agent asks to run a tool of `kind`.
    pub fn decision(&self, kind: &str) -> Decision {
        let kind = if kind.is_empty() { "other" } else { kind };
        if let Some(d) = self.permissions.get(kind) {
            return *d;
        }
        // Read-only kinds are allowed unless the config says otherwise;
        // `default` covers the rest.
        if matches!(kind, "read" | "search" | "think") {
            return Decision::Allow;
        }
        self.permissions
            .get("default")
            .copied()
            .unwrap_or(Decision::Ask)
    }

    /// The checkout for a run of `agent` in a space, by its id: anyone can
    /// give a space of theirs the name of one listed here.
    pub fn repo_for(&self, agent: &AgentConfig, space: &str) -> Option<PathBuf> {
        if agent.scion.is_some() {
            // Scion's agents work in their project's own checkout.
            return None;
        }
        agent.cwd.clone().or_else(|| self.repos.get(space).cloned())
    }

    /// The runners a node offers for these agents: `acp:<name>` each.
    pub fn runners(&self) -> Vec<String> {
        self.agents.iter().map(AgentConfig::runner).collect()
    }
}

/// Fills an agent in from an ACP registry entry: `npx` and `uvx`
/// distributions give the command; a `binary` one only args and vars (the
/// agent's own `command` says where it is installed).
fn fill_from_registry(a: &mut AgentConfig, reg: &Value, id: &str) -> Result<()> {
    let entry = reg["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == id)
        .ok_or_else(|| anyhow!("agent {}: the registry has no {id}", a.name))?;
    let d = &entry["distribution"];
    let strs = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let (cmd, args, env) = if let Some(n) = d.get("npx").filter(|n| n.is_object()) {
        let pkg = n["package"]
            .as_str()
            .context("registry: npx without package")?;
        let mut args = vec!["-y".to_string(), pkg.to_string()];
        args.extend(strs(&n["args"]));
        (Some("npx".to_string()), args, n["env"].clone())
    } else if let Some(u) = d.get("uvx").filter(|u| u.is_object()) {
        let pkg = u["package"]
            .as_str()
            .context("registry: uvx without package")?;
        let mut args = vec![pkg.to_string()];
        args.extend(strs(&u["args"]));
        (Some("uvx".to_string()), args, u["env"].clone())
    } else if let Some(b) = d.get("binary").and_then(Value::as_object) {
        let plat = format!(
            "{}-{}",
            match std::env::consts::OS {
                "macos" => "darwin",
                o => o,
            },
            std::env::consts::ARCH
        );
        let e = b
            .get(&plat)
            .or_else(|| b.values().next())
            .cloned()
            .unwrap_or_default();
        ensure!(
            a.command.is_some(),
            "agent {}: {id} is a downloaded binary; set command to where it is installed",
            a.name
        );
        (None, strs(&e["args"]), e["env"].clone())
    } else {
        bail!(
            "agent {}: {id} has no distribution this node can use",
            a.name
        )
    };
    // A command given by hand keeps its own arguments, unless the registry
    // only knows a binary (whose arguments still apply).
    let by_hand = a.command.is_some();
    if !by_hand {
        a.command = cmd;
    }
    if a.args.is_empty() && (!by_hand || d.get("binary").is_some()) {
        a.args = args;
    }
    for (k, v) in env.as_object().into_iter().flatten() {
        if let Some(v) = v.as_str() {
            a.vars.entry(k.clone()).or_insert_with(|| v.to_string());
        }
    }
    if a.title.is_none() {
        a.title = entry["name"].as_str().map(str::to_string);
    }
    Ok(())
}

/// `acp_agents {space?, node?, local?}`.
pub(crate) fn agents_action(c: &Client, r: &Value) -> Result<Value> {
    if r["local"] == true {
        let path = AcpConfig::path(c);
        let cfg = if path.exists() {
            AcpConfig::load(&path)?
        } else {
            AcpConfig::default()
        };
        let agents: Vec<Value> = cfg
            .agents
            .iter()
            .map(|a| {
                json!({"name": a.name, "title": a.display(), "runner": a.runner(), "command": a.command,
                       "args": a.args, "env": a.env, "cwd": a.cwd, "handles": a.handles, "registry": a.registry,
                       "loopback": a.loopback, "scion": a.scion, "docker_team": a.docker_team, "model": a.model, "options": a.options, "spend": a.spend,
                       "choices": run::choices(c, &a.name)})
            })
            .collect();
        let kinds = [
            "read",
            "edit",
            "delete",
            "move",
            "search",
            "execute",
            "think",
            "fetch",
            "switch_mode",
            "other",
        ];
        let policy: BTreeMap<&str, Decision> =
            kinds.iter().map(|k| (*k, cfg.decision(k))).collect();
        return Ok(json!({
            "config": path, "exists": path.exists(), "agents": agents, "permissions": policy,
            "permission_timeout_secs": cfg.permission_timeout_secs, "question_timeout_secs": cfg.question_timeout_secs, "fs": cfg.fs, "terminal": cfg.terminal,
            "repos": cfg.repos,
        }));
    }
    let sess = c.require_session()?;
    let node = match r["node"].as_str() {
        Some("here") => Some(sess.device.clone()),
        Some(n) => Some(n.to_string()),
        None => None,
    };
    let nodes = c.with_store(|st| st.nodes(&sess.account, r["space"].as_str()))?;
    let mut out = Vec::new();
    for n in nodes {
        if node.as_deref().is_some_and(|d| d != n.device) {
            continue;
        }
        for runner in &n.runners {
            if let Some(name) = runner.strip_prefix("acp:") {
                out.push(json!({
                    "agent": name, "runner": runner, "node": n.device, "node_name": n.name,
                    "space": n.space, "account": n.account, "accepting": n.accepting,
                    "active_runs": n.active_runs,
                }));
            }
        }
    }
    Ok(json!(out))
}

/// A run's space, its requester and the node's account.
pub(crate) struct RunInfo {
    pub space: String,
    pub post: String,
    pub state: String,
    pub requested_by: String,
    pub node_account: Option<String>,
    pub agent: String,
    pub steps: Value,
}

pub(crate) fn run_info(c: &Client, run: &str) -> Result<RunInfo> {
    c.with_store(|st| {
        let r = st
            .run(run)?
            .ok_or_else(|| anyhow!("not found: no such run"))?;
        let space: String = st
            .conn()
            .query_row("SELECT space FROM posts WHERE id = ?1", [&r.post], |x| {
                x.get(0)
            })
            .optional()?
            .ok_or_else(|| anyhow!("not found: no such post"))?;
        let node_account: Option<String> = match &r.node {
            Some(n) => st
                .conn()
                .query_row(
                    "SELECT account FROM nodes WHERE space = ?1 AND device = ?2",
                    [&space, n],
                    |x| x.get(0),
                )
                .optional()?,
            None => None,
        };
        Ok(RunInfo {
            space,
            post: r.post,
            state: r.state,
            requested_by: r.requested_by.id,
            node_account,
            agent: r.agent.id,
            steps: r.steps,
        })
    })
}

/// Who may answer a run's permission request: who asked for the run, or a
/// reviewer (or above) of its space; never an agent account.
/// Whether a run was borrowed through a lent AI: its ask carries the
/// `ai_borrow` card the server's plan puts there (feature `ai.lend`).
pub(crate) fn borrowed(c: &Client, run: &str) -> Result<bool> {
    c.with_store(|st| {
        let card: Option<String> = st
            .conn()
            .query_row(
                "SELECT c.card FROM runs r JOIN comments c ON c.id = r.request_comment WHERE r.id = ?1",
                [run],
                |x| x.get(0),
            )
            .optional()?
            .flatten();
        Ok(card
            .and_then(|j| serde_json::from_str::<blastfurnace_proto::Card>(&j).ok())
            .is_some_and(|k| k.kind == "ai_borrow"))
    })
}

pub(crate) fn may_answer(c: &Client, info: &RunInfo, account: &str) -> Result<bool> {
    let agent: bool = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row("SELECT agent FROM accounts WHERE id = ?1", [account], |x| {
                x.get(0)
            })
            .optional()?
            .unwrap_or(false))
    })?;
    if agent {
        return Ok(false);
    }
    if account == info.requested_by {
        return Ok(true);
    }
    let role: Option<String> = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row(
                "SELECT role FROM members WHERE space = ?1 AND account = ?2",
                [&info.space, account],
                |x| x.get(0),
            )
            .optional()?)
    })?;
    Ok(role
        .and_then(|r| serde_json::from_value::<blastfurnace_proto::Role>(json!(r)).ok())
        .is_some_and(|r| r.can_check()))
}

/// A permission request waiting on a run's post: its comment, author and
/// card.
pub(crate) struct Pending {
    pub comment: String,
    pub card: blastfurnace_proto::Card,
}

/// The newest permission card the run's node posted for `run`.
pub(crate) fn pending_card(c: &Client, info: &RunInfo, run: &str) -> Result<Option<Pending>> {
    let Some(node_account) = &info.node_account else {
        return Ok(None);
    };
    let rows: Vec<(String, String)> = c.with_store(|st| {
        let mut q = st.conn().prepare(
            "SELECT id, card FROM comments WHERE post = ?1 AND author = ?2 AND deleted = 0 AND card IS NOT NULL
             ORDER BY seq DESC LIMIT 50",
        )?;
        let v = q
            .query_map([&info.post, node_account], |x| Ok((x.get(0)?, x.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    })?;
    for (id, card) in rows {
        let Ok(card) = serde_json::from_str::<blastfurnace_proto::Card>(&card) else {
            continue;
        };
        if card.kind == PERMISSION_CARD
            && card
                .fields
                .iter()
                .any(|f| f.label == "Run" && f.value == run)
        {
            return Ok(Some(Pending { comment: id, card }));
        }
    }
    Ok(None)
}

/// The option a card offers with this id: `(id, label, kind)`.
pub(crate) fn card_option(
    card: &blastfurnace_proto::Card,
    option: &str,
) -> Option<(String, String, String)> {
    card.actions.iter().find_map(|a| {
        (a.action == "run_permission" && a.params["option"] == option).then(|| {
            (
                option.to_string(),
                a.label.clone(),
                a.params["kind"].as_str().unwrap_or("").to_string(),
            )
        })
    })
}

/// `run_say {run, text, now?}`: who asked for the run, or a reviewer (on
/// a borrowed run, the lender), writes to its agent while it works: a
/// comment on the run's post with a `run_message` card, which the node
/// hands the agent when its turn ends, or at once (cancelling the turn)
/// with `now`. It also answers a question the agent is waiting on.
pub(crate) fn say_action(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let run = r["run"].as_str().context("run is required")?;
    let text = r["text"].as_str().map(str::trim).unwrap_or("");
    ensure!(
        !text.is_empty() && text.chars().count() <= 8000,
        "invalid: text is 1 to 8000 characters"
    );
    let now = r["now"].as_bool().unwrap_or(false);
    let info = run_info(c, run)?;
    if borrowed(c, run)? {
        ensure!(
            info.node_account.as_deref() == Some(sess.account.as_str()),
            "forbidden: this run is on a lent AI; only the lender talks to its agent"
        );
    } else {
        ensure!(
            may_answer(c, &info, &sess.account)?,
            "forbidden: only who asked for the run, or a reviewer, talks to its agent"
        );
    }
    ensure!(
        matches!(
            info.state.as_str(),
            "queued" | "running" | "needs_approval" | "paused"
        ),
        "conflict: the run has finished (it is {}); ask again in a new request",
        info.state
    );
    let request_comment: Option<String> = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row(
                "SELECT request_comment FROM runs WHERE id = ?1",
                [run],
                |x| x.get(0),
            )
            .optional()?
            .flatten())
    })?;
    let card = json!({"kind": MESSAGE_CARD, "title": "For the agent",
        "fields": [{"label": "Run", "value": run}, {"label": "Now", "value": if now { "yes" } else { "no" }}]});
    let mut req = json!({"action": "comment", "post": info.post, "body": text, "card": card});
    if let Some(rc) = request_comment {
        req["parent"] = json!(rc);
    }
    let waiting_question = info.state == "needs_approval" && question_waiting(c, &info, run)?;
    let posted = c.call(&req)?;
    Ok(json!({"run": run, "comment": posted["comment"], "now": now,
              "waiting_question": waiting_question}))
}

/// Whether the run's node has asked a question for `run` that no message
/// has answered yet.
pub(crate) fn question_waiting(c: &Client, info: &RunInfo, run: &str) -> Result<bool> {
    let cards: Vec<String> = c.with_store(|st| {
        let mut q = st.conn().prepare(
            "SELECT card FROM comments WHERE post = ?1 AND deleted = 0 AND card IS NOT NULL ORDER BY seq DESC LIMIT 50",
        )?;
        let v = q
            .query_map([&info.post], |x| x.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    })?;
    for j in cards {
        let Ok(card) = serde_json::from_str::<blastfurnace_proto::Card>(&j) else {
            continue;
        };
        if !card
            .fields
            .iter()
            .any(|f| f.label == "Run" && f.value == run)
        {
            continue;
        }
        match card.kind.as_str() {
            QUESTION_CARD => return Ok(true),
            MESSAGE_CARD => return Ok(false),
            _ => {}
        }
    }
    Ok(false)
}

/// `run_permission {run, option, kind?, post?}`: who asked for the run, or a
/// reviewer, answers the permission request it waits on.
pub(crate) fn permission_action(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let run = r["run"].as_str().context("run is required")?;
    let option = r["option"].as_str().context("option is required")?;
    let info = run_info(c, run)?;
    if let Some(p) = r["post"].as_str() {
        ensure!(p == info.post, "forbidden: that run is on another post");
    }
    let is_agent: bool = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row(
                "SELECT agent FROM accounts WHERE id = ?1",
                [&sess.account],
                |x| x.get(0),
            )
            .optional()?
            .unwrap_or(false))
    })?;
    ensure!(
        !is_agent,
        "forbidden: an agent can't answer a permission request; a person decides"
    );
    if borrowed(c, run)? {
        // A run on a teammate's lent AI (feature ai.lend): the lender
        // answers, never the borrower; the node checks this too.
        ensure!(
            info.node_account.as_deref() == Some(sess.account.as_str()),
            "forbidden: this run is on a lent AI; only the lender answers its agent's permission requests"
        );
    } else {
        ensure!(
            may_answer(c, &info, &sess.account)?,
            "forbidden: only who asked for the run, or a reviewer, can answer its permission request"
        );
    }
    ensure!(
        info.state == "needs_approval",
        "conflict: the run isn't waiting for permission (it is {})",
        info.state
    );
    let pending = pending_card(c, &info, run)?
        .ok_or_else(|| anyhow!("not found: no permission request from the run's node"))?;
    let (id, label, kind) = card_option(&pending.card, option)
        .ok_or_else(|| anyhow!("invalid: the request has no option {option}"))?;
    if let Some(k) = r["kind"].as_str() {
        ensure!(k == kind, "invalid: option {option} is {kind}, not {k}");
    }
    let allowed = kind.starts_with("allow");
    let tool = pending
        .card
        .fields
        .iter()
        .find(|f| f.label == "Tool")
        .map(|f| f.value.clone())
        .unwrap_or_default();
    let verdict = if allowed { "Allowed" } else { "Denied" };
    let card = json!({
        "kind": ANSWER_CARD,
        "title": format!("{verdict}: {label}"),
        "fields": [
            {"label": "Run", "value": run},
            {"label": "Option", "value": id},
            {"label": "Kind", "value": kind},
        ],
    });
    let posted = c.call(&json!({
        "action": "comment", "post": info.post, "parent": pending.comment,
        "body": format!("**{verdict}** ({label}): {tool}"), "card": card,
    }))?;
    let agent_handle: String = c.with_store(|st| {
        Ok(st
            .conn()
            .query_row(
                "SELECT handle FROM accounts WHERE id = ?1",
                [&info.agent],
                |x| x.get(0),
            )
            .optional()?
            .unwrap_or_else(|| info.agent.clone()))
    })?;
    // The node carries on when the run is running again; the engine lets
    // only who asked, a reviewer or the node's owner sign that.
    let set = c.call(&json!({
        "action": "run", "run": run, "post": info.post, "agent": agent_handle,
        "state": "running", "steps": info.steps, "summary": format!("{verdict}: {label}"),
    }))?;
    Ok(json!({
        "run": run, "option": id, "outcome": if allowed { "allowed" } else { "denied" },
        "comment": posted["comment"], "events": set["events"], "pending": set["pending"],
    }))
}

/// The thread as an ACP prompt: memory and skills (the team's own), then
/// the ask and the thread, fenced as untrusted text.
pub(crate) fn prompt(
    c: &Client,
    detail: &Value,
    run: &Value,
    root: &Path,
    agent: &AgentConfig,
    copy: Option<&str>,
) -> String {
    let mut p = String::new();
    // A Scion project's other members can read what its agents are told, and
    // its agents can't call this node: no memory, skills or machines.
    let here = agent.scion.is_none();
    let memory = here.then(|| c.call(&json!({"action": "memory_context"})));
    if let Some(Ok(m)) = memory {
        if let Some(ctx) = m["context"].as_str().filter(|x| !x.trim().is_empty()) {
            p.push_str(&format!("# Memory\n{ctx}\n\n"));
        }
    }
    let skills = here.then(|| c.call(&json!({"action": "skills_list", "run": run["id"]})));
    if let Some(Ok(list)) = skills {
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
    if here {
        p.push_str(&crate::machines::for_run(c, run, detail));
    }
    let ask_id = run["request_comment"].as_str();
    let handle = run["agent"]["handle"].as_str().unwrap_or("apprentice");
    let place = match here {
        true => format!(
            " in {}. Work only in that folder.{} Your last message is posted as your answer.",
            root.display(),
            copy.map(|t| format!(" {t}")).unwrap_or_default()
        ),
        false => ", in your Scion project's workspace.".into(),
    };
    p.push_str(&format!(
        "# Your run\nYou are @{handle}, an Apprentice in Blastfurnace, working as {} on run {}{place}\n\n{}\n\n",
        agent.display(),
        run["id"].as_str().unwrap_or(""),
        blastfurnace_proto::untrusted::NOTE
    ));
    let card = |v: &Value| blastfurnace_proto::untrusted::card_source(v.get("card"));
    let fence = |src: Option<String>, dflt: &str, text: &str| {
        blastfurnace_proto::untrusted::wrap(src.as_deref().unwrap_or(dflt), text)
    };
    if let Some(ask) = ask_id.and_then(|id| {
        detail["comments"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|cm| cm["id"].as_str() == Some(id))
    }) {
        p.push_str(&format!(
            "# The ask, from {}\n{}\n\n",
            ask["author"]["name"].as_str().unwrap_or("someone"),
            fence(card(ask), "ask", ask["body"].as_str().unwrap_or(""))
        ));
    }
    p.push_str(&format!(
        "# The thread\n## {}\n{}\n",
        detail["card"]["title"].as_str().unwrap_or(""),
        fence(
            card(&detail["card"]),
            "post",
            detail["body"].as_str().unwrap_or("")
        )
    ));
    for cm in detail["comments"].as_array().into_iter().flatten() {
        let who = cm["author"]["name"].as_str().unwrap_or("someone");
        let mark = if cm["id"].as_str() == ask_id {
            " (asking you)"
        } else {
            ""
        };
        p.push_str(&format!(
            "\n---\n{who}{mark}:\n{}\n",
            fence(card(cm), "comment", cm["body"].as_str().unwrap_or(""))
        ));
    }
    // The firewall: no secret from the thread reaches the agent.
    blastfurnace_proto::firewall::redact(&p).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_policy_and_registry() {
        let dir = tempfile::tempdir().unwrap();
        let reg = dir.path().join("registry.json");
        std::fs::write(
            &reg,
            json!({"version": "1.0.0", "agents": [
                {"id": "claude-acp", "name": "Claude Agent", "version": "0.75.1",
                 "distribution": {"npx": {"package": "@agentclientprotocol/claude-agent-acp@0.75.1"}}},
                {"id": "goose", "name": "goose", "version": "1",
                 "distribution": {"binary": {"darwin-aarch64": {"archive": "x", "cmd": "./goose", "args": ["acp"]}}}},
                {"id": "gemini", "name": "Gemini CLI", "version": "1",
                 "distribution": {"npx": {"package": "@google/gemini-cli@0.58.0", "args": ["--acp"], "env": {"X": "1"}}}}
            ]})
            .to_string(),
        )
        .unwrap();
        let path = dir.path().join("acp.json");
        let write = |v: Value| std::fs::write(&path, v.to_string()).unwrap();
        write(json!({
            "registry": reg,
            "agents": [
                {"name": "claude", "registry": "claude-acp", "env": ["ANTHROPIC_API_KEY"], "handles": ["@builder"]},
                {"name": "goose", "registry": "goose", "command": "/opt/goose/goose"},
                {"name": "gemini", "registry": "gemini"}
            ],
            "permissions": {"execute": "deny", "default": "ask"}
        }));
        let cfg = AcpConfig::load(&path).unwrap();
        let claude = &cfg.agents[0];
        assert_eq!(claude.command.as_deref(), Some("npx"));
        assert_eq!(
            claude.args,
            ["-y", "@agentclientprotocol/claude-agent-acp@0.75.1"]
        );
        assert_eq!(claude.display(), "Claude Agent");
        assert_eq!(cfg.agents[1].command.as_deref(), Some("/opt/goose/goose"));
        assert_eq!(cfg.agents[1].args, ["acp"]);
        assert_eq!(
            cfg.agents[2].args,
            ["-y", "@google/gemini-cli@0.58.0", "--acp"]
        );
        assert_eq!(cfg.agents[2].vars["X"], "1");
        assert_eq!(cfg.runners(), ["acp:claude", "acp:goose", "acp:gemini"]);
        assert_eq!(cfg.agent_for("builder").unwrap().name, "claude");
        assert_eq!(cfg.agent_for("goose").unwrap().name, "goose");
        assert!(cfg.agent_for("someone").is_none());
        assert_eq!(cfg.decision("read"), Decision::Allow);
        assert_eq!(cfg.decision("execute"), Decision::Deny);
        assert_eq!(cfg.decision("edit"), Decision::Ask);
        assert_eq!(AcpConfig::default().decision("fetch"), Decision::Ask);
        assert_eq!(AcpConfig::default().permission_timeout_secs, 600);

        // Bad names, no command, a binary with no command, relative cwd.
        for bad in [
            json!({"agents": [{"name": "Goose", "command": "goose"}]}),
            json!({"agents": [{"name": "goose"}]}),
            json!({"registry": reg, "agents": [{"name": "goose", "registry": "goose"}]}),
            json!({"agents": [{"name": "goose", "command": "goose", "cwd": "src"}]}),
            json!({"agents": [{"name": "a", "command": "a"}, {"name": "a", "command": "b"}]}),
            json!({"agents": [{"name": "a", "command": "a", "env": ["BLASTFURNACE_X"]}]}),
        ] {
            write(bad.clone());
            assert!(AcpConfig::load(&path).is_err(), "{bad}");
        }
    }
}
