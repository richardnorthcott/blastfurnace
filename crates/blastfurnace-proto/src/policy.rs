// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! How an agent's runs are kept apart from everything else (feature
//! `isolation`): the isolation levels, an agent's policy, combining a
//! server's floor with a space's policy (the stricter always wins), and
//! the report a node signs of what it actually enforced.
//!
//! Events carry only integers, so sizes are whole CPUs and gigabytes.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// How strongly a run is kept apart, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// The agent can do anything its operating-system account can.
    None,
    /// A dedicated operating-system account for agents.
    Account,
    /// An operating-system sandbox around the agent's processes (macOS
    /// `sandbox-exec`): files and network limited, the same kernel and
    /// account.
    Process,
    /// Namespaces or a container: Linux bubblewrap with seccomp, Docker.
    Container,
    /// A virtual machine on the node: Apple's `container` tool, Windows
    /// Sandbox.
    Vm,
    /// A disposable machine at a cloud provider.
    Cloud,
}

pub const LEVELS: &[Level] = &[
    Level::None,
    Level::Account,
    Level::Process,
    Level::Container,
    Level::Vm,
    Level::Cloud,
];

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Account => "account",
            Level::Process => "process",
            Level::Container => "container",
            Level::Vm => "vm",
            Level::Cloud => "cloud",
        }
    }

    pub fn parse(s: &str) -> Result<Level> {
        LEVELS
            .iter()
            .copied()
            .find(|l| l.name() == s)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid: isolation is one of {}",
                    LEVELS
                        .iter()
                        .map(|l| l.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
    }
}

/// Where an agent may connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Network {
    Named(NetworkKind),
    /// Only these hosts.
    Hosts(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkKind {
    None,
    /// Only the agent's AI provider.
    AiOnly,
    Open,
}

impl Network {
    /// Stricter is smaller: none, then named hosts, then the AI only, then
    /// anywhere.
    fn rank(&self) -> u8 {
        match self {
            Network::Named(NetworkKind::None) => 0,
            Network::Hosts(_) => 1,
            Network::Named(NetworkKind::AiOnly) => 2,
            Network::Named(NetworkKind::Open) => 3,
        }
    }

    pub fn is_none(&self) -> bool {
        *self == Network::Named(NetworkKind::None)
    }

    pub fn describe(&self) -> String {
        match self {
            Network::Named(NetworkKind::None) => "none".into(),
            Network::Named(NetworkKind::AiOnly) => "ai_only".into(),
            Network::Named(NetworkKind::Open) => "open".into(),
            Network::Hosts(h) => h.join(", "),
        }
    }

    fn stricter(a: &Network, b: &Network) -> Network {
        match (a, b) {
            (Network::Hosts(x), Network::Hosts(y)) => {
                Network::Hosts(x.iter().filter(|h| y.contains(h)).cloned().collect())
            }
            _ if a.rank() <= b.rank() => a.clone(),
            _ => b.clone(),
        }
    }
}

/// Paths inside the run's checkout. `.` is all of it. Nothing outside it
/// is ever given: not the home folder, SSH keys, keychains or other
/// repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<Vec<String>>,
}

/// An agent's policy: what its runs may use. Left out means "no further
/// limit from here".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation_min: Option<Level>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Files>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
    /// The only credentials (environment variables, by name) the agent
    /// gets; none when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<i64>,
}

/// A path the policy may name: inside the checkout, plainly.
pub fn inside_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 500
        && !p.starts_with(['/', '~', '\\'])
        && !p.contains(['\\', ':', '\0', '$', '*', '?'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|c| !c.is_empty() && c != "..")
}

/// `p` is `under` or inside it.
fn within(p: &str, under: &str) -> bool {
    let p = p.trim_start_matches("./");
    let u = under.trim_start_matches("./");
    u == "." || p == u || p.starts_with(&format!("{u}/"))
}

fn stricter_paths(floor: &Option<Vec<String>>, mine: &Option<Vec<String>>) -> Option<Vec<String>> {
    match (floor, mine) {
        (None, m) => m.clone(),
        (f, None) => f.clone(),
        (Some(f), Some(m)) => Some(
            m.iter()
                .filter(|p| f.iter().any(|u| within(p, u)))
                .cloned()
                .collect(),
        ),
    }
}

fn min_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

impl Policy {
    pub fn validate(&self) -> Result<()> {
        if let Some(f) = &self.files {
            for p in f.read.iter().chain(f.write.iter()).flatten() {
                ensure!(
                    inside_path(p),
                    "invalid: file paths are inside the run's checkout, like src or ., not {p}"
                );
            }
            ensure!(
                f.read
                    .iter()
                    .chain(f.write.iter())
                    .map(Vec::len)
                    .sum::<usize>()
                    <= 100,
                "invalid: at most 100 paths"
            );
        }
        if let Some(Network::Hosts(h)) = &self.network {
            ensure!(h.len() <= 50, "invalid: at most 50 hosts");
            for x in h {
                ensure!(
                    !x.is_empty()
                        && x.len() <= 253
                        && x.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._:*".contains(&b)),
                    "invalid: {x} isn't a host name"
                );
            }
        }
        if let Some(c) = &self.credentials {
            ensure!(c.len() <= 50, "invalid: at most 50 credentials");
            for n in c {
                ensure!(
                    !n.is_empty()
                        && n.len() <= 100
                        && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid: credentials are variable names, like GITHUB_TOKEN"
                );
            }
        }
        for (name, v, max) in [
            ("max_minutes", self.max_minutes, 7 * 24 * 60),
            ("cpus", self.cpus, 256),
            ("memory_gb", self.memory_gb, 4096),
            ("disk_gb", self.disk_gb, 65536),
            ("processes", self.processes, 1_000_000),
        ] {
            if let Some(v) = v {
                ensure!((1..=max).contains(&v), "invalid: {name} is 1 to {max}");
            }
        }
        Ok(())
    }

    /// The two together: each limit is the stricter of the two, so a
    /// space can tighten a server's floor but never loosen it.
    pub fn stricter(floor: &Policy, mine: &Policy) -> Policy {
        Policy {
            isolation_min: floor.isolation_min.max(mine.isolation_min),
            files: match (&floor.files, &mine.files) {
                (None, m) => m.clone(),
                (f, None) => f.clone(),
                (Some(f), Some(m)) => Some(Files {
                    read: stricter_paths(&f.read, &m.read),
                    write: stricter_paths(&f.write, &m.write),
                }),
            },
            network: match (&floor.network, &mine.network) {
                (None, m) => m.clone(),
                (f, None) => f.clone(),
                (Some(f), Some(m)) => Some(Network::stricter(f, m)),
            },
            credentials: match (&floor.credentials, &mine.credentials) {
                (None, m) => m.clone(),
                (f, None) => f.clone(),
                (Some(f), Some(m)) => Some(m.iter().filter(|x| f.contains(x)).cloned().collect()),
            },
            max_minutes: min_opt(floor.max_minutes, mine.max_minutes),
            cpus: min_opt(floor.cpus, mine.cpus),
            memory_gb: min_opt(floor.memory_gb, mine.memory_gb),
            disk_gb: min_opt(floor.disk_gb, mine.disk_gb),
            processes: min_opt(floor.processes, mine.processes),
        }
    }

    /// The network a run gets: the AI only, unless the policy says.
    pub fn network_or_default(&self) -> Network {
        self.network
            .clone()
            .unwrap_or(Network::Named(NetworkKind::AiOnly))
    }

    /// Folders to read and to write, inside the checkout: all of it unless
    /// the policy says.
    pub fn read_paths(&self) -> Vec<String> {
        self.files
            .as_ref()
            .and_then(|f| f.read.clone())
            .unwrap_or_else(|| vec![".".into()])
    }

    pub fn write_paths(&self) -> Vec<String> {
        self.files
            .as_ref()
            .and_then(|f| f.write.clone())
            .unwrap_or_else(|| vec![".".into()])
    }
}

/// The server's setting (`isolation_settings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Which level to use when several meet the minimum; absent: the
    /// strongest the node can enforce.
    #[serde(default)]
    pub default: Option<Level>,
    #[serde(default = "account")]
    pub minimum: Level,
    /// `none` may be used at all: an admin's explicit choice.
    #[serde(default)]
    pub allow_none: bool,
}

fn account() -> Level {
    Level::Account
}

impl Default for Settings {
    /// What a new server has: anything but none, the strongest the node
    /// can do.
    fn default() -> Self {
        Self {
            default: None,
            minimum: Level::Account,
            allow_none: false,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.minimum != Level::None || self.allow_none,
            "invalid: a minimum of none needs allow_none"
        );
        if let Some(d) = self.default {
            ensure!(
                d >= self.minimum,
                "invalid: the default is below the minimum"
            );
            ensure!(
                d != Level::None || self.allow_none,
                "invalid: a default of none needs allow_none"
            );
        }
        Ok(())
    }
}

/// The level a run needs at least: the server's minimum or the policy's,
/// whichever is stronger, and never none unless an admin allowed it.
pub fn minimum(settings: &Settings, policy: &Policy) -> Level {
    let min = settings
        .minimum
        .max(policy.isolation_min.unwrap_or(Level::None));
    if min == Level::None && !settings.allow_none {
        Level::Account
    } else {
        min
    }
}

/// Which of a node's offers a run would get, or why it can't run there.
pub fn choose_offer(
    offers: &[Offer],
    settings: &Settings,
    policy: &Policy,
) -> std::result::Result<Offer, String> {
    let min = minimum(settings, policy);
    let ok: Vec<&Offer> = offers
        .iter()
        .filter(|o| o.ready && o.level >= min && (o.level != Level::None || settings.allow_none))
        .collect();
    settings
        .default
        .and_then(|d| ok.iter().find(|o| o.level == d))
        .or_else(|| ok.iter().max_by_key(|o| o.level))
        .map(|o| (*o).clone())
        .ok_or_else(|| {
            format!(
                "no node here can keep the run apart at level {} or stronger",
                min.name()
            )
        })
}

/// One isolation level a node offers, as nodes show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub level: Level,
    pub backend: String,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<String>,
}

impl Offer {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.backend.len() <= 64
                && self.reason.as_ref().is_none_or(|r| r.len() <= 500)
                && self.gaps.len() <= 30
                && self.gaps.iter().all(|g| g.len() <= 500),
            "invalid: a node's isolation is too long"
        );
        Ok(())
    }
}

/// The level and what gave it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    /// A [`Level`] name.
    pub level: String,
    /// What did it: `sandbox-exec`, `bubblewrap`, `docker`, `boat`…
    pub backend: String,
}

/// Limits as enforced; one left out isn't enforced (a gap says so).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<i64>,
}

/// Something not enforced, plainly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub text: String,
    /// Why, when it isn't obvious from the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Gap {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            reason: None,
        }
    }

    pub fn because(text: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            reason: Some(reason.into()),
        }
    }
}

/// What a node actually enforced on a run, signed with the run's
/// `run_sandbox` event. `gaps` says plainly what wasn't.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enforced {
    pub isolation: Placement,
    /// `none`, `ai_only`, `open` or the hosts, as enforced.
    pub network: String,
    #[serde(default)]
    pub files: Files,
    #[serde(default)]
    pub limits: Limits,
    /// The credentials it was given, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Gap>,
}

impl Enforced {
    pub fn new(level: Level, backend: &str, network: &str) -> Self {
        Self {
            isolation: Placement {
                level: level.name().into(),
                backend: backend.into(),
            },
            network: network.into(),
            ..Default::default()
        }
    }

    /// Adds a gap for each limit the policy asks for that isn't enforced.
    pub fn note_unenforced(&mut self, asked: &Policy) {
        let l = &self.limits;
        for (name, want, got) in [
            ("max_minutes", asked.max_minutes, l.max_minutes),
            ("cpus", asked.cpus, l.cpus),
            ("memory_gb", asked.memory_gb, l.memory_gb),
            ("disk_gb", asked.disk_gb, l.disk_gb),
            ("processes", asked.processes, l.processes),
        ] {
            if want.is_some() && got.is_none() {
                self.gaps.push(Gap::because(
                    format!("{name} isn't enforced"),
                    format!("{} can't enforce it", self.isolation.backend),
                ));
            }
        }
        // Folders narrower than the checkout.
        for (name, want, got) in [
            ("read", asked.read_paths(), &self.files.read),
            ("write", asked.write_paths(), &self.files.write),
        ] {
            if want != ["."] && got.as_ref() != Some(&want) {
                self.gaps.push(Gap::because(
                    format!("files: {name} isn't held to {}", want.join(", ")),
                    format!(
                        "{} gives the run its whole checkout",
                        self.isolation.backend
                    ),
                ));
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        Level::parse(&self.isolation.level)?;
        ensure!(
            self.isolation.backend.len() <= 64 && self.network.len() <= 2000,
            "invalid: enforced is too long"
        );
        ensure!(
            self.gaps.len() <= 30
                && self.gaps.iter().all(
                    |g| g.text.len() <= 500 && g.reason.as_ref().is_none_or(|r| r.len() <= 500)
                ),
            "invalid: at most 30 gaps of 500 bytes"
        );
        ensure!(
            self.credentials.len() <= 50,
            "invalid: at most 50 credentials"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: serde_json::Value) -> Policy {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_space_tightens_a_floor_but_never_loosens_it() {
        let floor = p(
            serde_json::json!({"isolation_min": "process", "network": "ai_only",
            "files": {"write": ["src"]}, "credentials": ["GITHUB_TOKEN"], "max_minutes": 60, "memory_gb": 8}),
        );
        let loose = p(
            serde_json::json!({"isolation_min": "none", "network": "open",
            "files": {"write": [".", "src/app", "docs"]}, "credentials": ["GITHUB_TOKEN", "AWS_SECRET"],
            "max_minutes": 600, "memory_gb": 64, "cpus": 2}),
        );
        let e = Policy::stricter(&floor, &loose);
        assert_eq!(e.isolation_min, Some(Level::Process));
        assert_eq!(e.network, Some(Network::Named(NetworkKind::AiOnly)));
        assert_eq!(e.files.unwrap().write, Some(vec!["src/app".to_string()]));
        assert_eq!(e.credentials, Some(vec!["GITHUB_TOKEN".to_string()]));
        assert_eq!(
            (e.max_minutes, e.memory_gb, e.cpus),
            (Some(60), Some(8), Some(2))
        );
        // Tighter is kept.
        let tight =
            p(serde_json::json!({"isolation_min": "vm", "network": "none", "max_minutes": 5}));
        let e = Policy::stricter(&floor, &tight);
        assert_eq!(e.isolation_min, Some(Level::Vm));
        assert!(e.network.unwrap().is_none());
        assert_eq!(e.max_minutes, Some(5));
        // Hosts: only those both allow.
        let a = p(serde_json::json!({"network": ["a.example", "b.example"]}));
        let b = p(serde_json::json!({"network": ["b.example", "c.example"]}));
        assert_eq!(
            Policy::stricter(&a, &b).network,
            Some(Network::Hosts(vec!["b.example".into()]))
        );
    }

    #[test]
    fn paths_stay_inside_the_checkout() {
        for bad in [
            "/etc",
            "~/.ssh",
            "../other",
            "a/../../b",
            "$HOME",
            "C:\\x",
            "",
        ] {
            let x = p(serde_json::json!({"files": {"read": [bad]}}));
            assert!(x.validate().is_err(), "{bad}");
        }
        assert!(
            p(serde_json::json!({"files": {"read": ["."], "write": ["src", "docs/api"]}}))
                .validate()
                .is_ok()
        );
        assert!(p(serde_json::json!({"credentials": ["A=B"]}))
            .validate()
            .is_err());
        assert!(p(serde_json::json!({"max_minutes": 0})).validate().is_err());
        assert!(
            Level::None < Level::Account
                && Level::Process < Level::Container
                && Level::Vm < Level::Cloud
        );
    }
}
