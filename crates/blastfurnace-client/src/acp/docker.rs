// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docker Agent teams (<https://docs.docker.com/ai/docker-agent/>): several
//! agents in one YAML file, a lead that hands out work and members that do
//! it. Docker Agent speaks ACP (`docker agent serve acp team.yaml`), so a
//! team is one ACP agent and one Apprentice here. This module finds Docker
//! Agent on the node and works out from its tool calls which member is at
//! work, so a run's steps say so.

use super::AgentConfig;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) const NOT_HERE: &str = "couldn't start Docker Agent: it comes with Docker Desktop 4.63 and later, or install it by itself (brew install docker-agent)";

pub(super) const NO_KEY: &str = "Docker Agent has no key for one of the team's AI models: name the key's variable in this agent's env in acp.json, and set it where the worker runs";

/// Where Docker keeps its command line plugins, besides PATH. The plugin is
/// started directly, not as `docker agent`: a kept-apart run has a home
/// folder of its own, where `docker` finds no plugins.
fn plugin_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::env::var_os("HOME")
        .map(|h| Path::new(&h).join(".docker/cli-plugins"))
        .into_iter()
        .collect();
    v.extend(
        [
            "/usr/local/lib/docker/cli-plugins",
            "/usr/local/libexec/docker/cli-plugins",
            "/usr/lib/docker/cli-plugins",
            "/usr/libexec/docker/cli-plugins",
            "/opt/homebrew/lib/docker/cli-plugins",
            "/Applications/Docker.app/Contents/Resources/cli-plugins",
        ]
        .map(PathBuf::from),
    );
    v
}

fn find(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return p.canonicalize().ok();
    }
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| d.starts_with('/'))
        .map(PathBuf::from)
        .chain(plugin_dirs())
        .map(|d| d.join(program))
        .find(|f| f.is_file())
        // The file itself: a run may read it, but not a link beside it.
        .and_then(|f| f.canonicalize().ok())
}

/// Fills in what a `docker_team` agent leaves out. Docker Agent missing is
/// no error here (the node's other agents still work); a run says it.
pub(super) fn fill(a: &mut AgentConfig) -> Result<()> {
    let Some(team) = a.docker_team.clone() else {
        return Ok(());
    };
    let ext = team.extension().and_then(|e| e.to_str()).unwrap_or("");
    ensure!(
        team.is_absolute() && matches!(ext, "yaml" | "yml" | "hcl"),
        "agent {}: docker_team is the full path of a .yaml, .yml or .hcl file. For a team in a registry, run docker agent share pull first and give the file it saves",
        a.name
    );
    let program = a.command.as_deref().unwrap_or("docker-agent");
    a.command = Some(find(program).map_or_else(|| program.into(), |p| p.display().to_string()));
    let mut args = vec!["serve".into(), "acp".into(), team.display().to_string()];
    args.append(&mut a.args);
    a.args = args;
    // Docker Agent reports usage to Docker unless told not to.
    a.vars
        .entry("TELEMETRY_ENABLED".into())
        .or_insert_with(|| "false".into());
    if a.title.is_none() {
        a.title = team.file_stem().map(|s| s.to_string_lossy().into_owned());
    }
    Ok(())
}

/// Whether an ACP agent's `agentInfo` is Docker Agent's.
pub(super) fn is_docker(info: &Value) -> bool {
    info["name"] == "docker agent"
}

/// Who is at work in a team. A lead hands a task to a member with the tool
/// `transfer_task` and gets it back when the call ends; `handoff` gives a
/// member the conversation for good. Docker Agent doesn't say who makes a
/// call, so with several at work at once nobody is named.
#[derive(Debug, Default)]
pub(super) struct Team {
    /// Tasks handed out and not back yet: the call's id and the member.
    out: Vec<(String, String)>,
    /// A `handoff` under way: the call's id and the member.
    passing: Option<(String, String)>,
    /// Who has the conversation since the last `handoff`.
    holder: Option<String>,
    /// Members were started in the background.
    background: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Seen {
    /// The step's text, when the call is the team's own.
    pub title: Option<String>,
    /// A task came back from its member.
    pub back: bool,
}

impl Team {
    /// The member at work, when that is sure to be one.
    pub fn at_work(&self) -> Option<String> {
        match (self.background, self.out.as_slice()) {
            (true, _) => None,
            (false, []) => self.holder.clone(),
            (false, [(_, m)]) => Some(m.clone()),
            _ => None,
        }
    }

    /// A tool call's update `u`, for the call `id`, now at `status`.
    pub fn seen(&mut self, id: &str, status: &str, u: &Value) -> Seen {
        let ended = matches!(status, "completed" | "failed");
        let mut s = Seen::default();
        let input = &u["rawInput"];
        let member = input["agent"].as_str().unwrap_or("").trim();
        let task = input["task"].as_str().unwrap_or("");
        let task = task.split_whitespace().collect::<Vec<_>>().join(" ");
        if !member.is_empty() {
            let member = member.to_string();
            match u["name"].as_str().unwrap_or("") {
                "transfer_task" => {
                    s.title = Some(format!("{member}: {task}"));
                    // It may still be waiting for a yes: not at work yet.
                    if status == "in_progress" && !self.out.iter().any(|(i, _)| i == id) {
                        self.out.push((id.into(), member));
                    }
                }
                "run_background_agent" => {
                    s.title = Some(format!("{member} (in the background): {task}"));
                    self.background |= status != "pending";
                }
                "handoff" => {
                    s.title = Some(format!("Over to {member}"));
                    self.passing = Some((id.into(), member));
                }
                _ => {}
            }
        }
        if ended {
            let before = self.out.len();
            self.out.retain(|(i, _)| i != id);
            s.back = self.out.len() < before;
            if self.passing.as_ref().is_some_and(|(i, _)| i == id) {
                let (_, to) = self.passing.take().expect("just seen");
                if status == "completed" {
                    self.holder = Some(to);
                }
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, member: &str) -> Value {
        json!({"name": name, "rawInput": {"agent": member, "task": "Write\n hello.txt"}})
    }

    #[test]
    fn a_team_names_its_member_only_when_sure() {
        let mut t = Team::default();
        assert_eq!(t.at_work(), None);
        let s = t.seen("1", "in_progress", &call("transfer_task", "builder"));
        assert_eq!(s.title.as_deref(), Some("builder: Write hello.txt"));
        assert_eq!(t.at_work().as_deref(), Some("builder"));
        // Two at once: either could make the next call.
        t.seen("2", "in_progress", &call("transfer_task", "checker"));
        assert_eq!(t.at_work(), None);
        assert!(
            t.seen("1", "completed", &json!({"name": "transfer_task"}))
                .back
        );
        assert_eq!(t.at_work().as_deref(), Some("checker"));
        assert!(t.seen("2", "failed", &json!({})).back);
        assert_eq!(t.at_work(), None);
        // A task that wasn't allowed never started.
        t.seen("3", "pending", &call("transfer_task", "builder"));
        assert_eq!(t.at_work(), None);
        assert!(!t.seen("3", "failed", &json!({})).back);
        // Other tools are left alone.
        assert_eq!(
            t.seen("4", "completed", &json!({"name": "write_file"})),
            Seen::default()
        );
        // A refused handoff changes nothing; a good one lasts.
        t.seen("5", "in_progress", &call("handoff", "writer"));
        t.seen("5", "failed", &json!({}));
        assert_eq!(t.at_work(), None);
        t.seen("6", "in_progress", &call("handoff", "writer"));
        t.seen("6", "completed", &json!({}));
        assert_eq!(t.at_work().as_deref(), Some("writer"));
        t.seen("7", "in_progress", &call("run_background_agent", "checker"));
        t.seen("7", "completed", &json!({}));
        assert_eq!(t.at_work(), None);
    }

    #[test]
    fn a_docker_team_fills_in_its_command() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().canonicalize().unwrap().join("docker-agent");
        std::fs::write(&program, "").unwrap();
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&program, &link).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&program, &link).unwrap();
        let agent = |team: &str| {
            serde_json::from_value::<super::super::AcpConfig>(json!({"agents": [
                {"name": "dev", "docker_team": team, "command": link, "args": ["--session-db", "/x.db"]}]}))
            .unwrap()
        };
        let mut cfg = agent("/teams/dev team.yaml");
        cfg.resolve().unwrap();
        let a = &cfg.agents[0];
        #[cfg(unix)]
        assert_eq!(a.command.as_deref(), program.to_str());
        assert_eq!(
            a.args,
            [
                "serve",
                "acp",
                "/teams/dev team.yaml",
                "--session-db",
                "/x.db"
            ]
        );
        assert_eq!(a.title.as_deref(), Some("dev team"));
        assert_eq!(a.vars["TELEMETRY_ENABLED"], "false");
        for bad in ["team.yaml", "myorg/team:latest", "/teams/notes.txt"] {
            let e = agent(bad).resolve().unwrap_err().to_string();
            assert!(e.contains("docker agent share pull"), "{e}");
        }
    }
}
