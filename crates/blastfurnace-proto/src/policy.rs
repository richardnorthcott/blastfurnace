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
    /// Scion crews may run at all: Blastfurnace can't check how Scion keeps
    /// its agents apart, so its word counts only once an admin says so.
    #[serde(default)]
    pub allow_scion: bool,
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
            allow_scion: false,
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

/// The backend of a node that starts no programs for a run: it sends the
/// thread to an AI and posts the answer, so there is nothing to keep apart.
/// Its level is `none`, and it meets every minimum.
pub const NO_PROGRAMS: &str = "no_programs";

/// The backend of a run whose agents Scion runs in containers of its own.
pub const SCION: &str = "scion";

/// Which of a node's offers a run would get, or why it can't run there.
pub fn choose_offer(
    offers: &[Offer],
    settings: &Settings,
    policy: &Policy,
) -> std::result::Result<Offer, String> {
    let min = minimum(settings, policy);
    let offline = policy.network_or_default().is_none();
    let fits = |o: &&Offer| {
        let apart = o.backend == NO_PROGRAMS
            || o.level >= min && (o.level != Level::None || settings.allow_none);
        apart && (!offline || can_be_offline(&o.backend))
    };
    let ok: Vec<&Offer> = offers.iter().filter(|o| o.ready).filter(fits).collect();
    if let Some(o) = settings
        .default
        .and_then(|d| ok.iter().find(|o| o.level == d))
        .or_else(|| ok.iter().max_by_key(|o| o.level))
    {
        return Ok((*o).clone());
    }
    // What isn't ready says what to do about it.
    let why: Vec<String> = offers
        .iter()
        .filter(|o| !o.ready)
        .filter(fits)
        .filter_map(|o| {
            let r = o.reason.as_deref()?;
            Some(format!("{} ({}): {r}", o.backend, o.level.name()))
        })
        .collect();
    Err(format!(
        "no node here can keep the run apart at level {} or stronger{}{}{}",
        min.name(),
        if offline { " with no network" } else { "" },
        if why.is_empty() { "" } else { ": " },
        why.join("; ")
    ))
}

/// Whether a backend really keeps a run off the network.
pub fn can_be_offline(backend: &str) -> bool {
    !matches!(
        backend,
        "none" | "account" | "container" | "boat" | NO_PROGRAMS | SCION
    )
}

/// Whether a backend holds a run to the network the policy asks for.
fn holds_network(backend: &str, n: &Network) -> bool {
    backend == "sandbox-exec" || n.is_none() && can_be_offline(backend)
}

/// The most processes a Docker sandbox runs at once.
pub const SANDBOX_PIDS: i64 = 1024;

const CAPPABLE: &[&str] = &["cpus", "memory", "disk", "processes"];

/// Which of [`CAPPABLE`] a backend can cap.
fn can_cap(backend: &str, what: &str) -> bool {
    let has: &[&str] = match backend {
        "bubblewrap" => &["cpus", "memory", "processes"],
        "docker" => &["cpus", "memory", "processes"],
        "container" | "boat" => &["cpus", "memory"],
        "windows-sandbox" => &["memory"],
        _ => &[],
    };
    has.contains(&what)
}

/// What bears on a sandbox's gaps.
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxFacts {
    pub offline: bool,
    /// Only the provider can reach it (cloud).
    pub inbound_closed: bool,
    pub minutes: Option<i64>,
    pub cpus: f64,
    pub memory_gb: f64,
}

/// What a backend never holds a run to, whatever its policy. The one list
/// for a node's offers, `sandbox_check` and what runs show, so they agree.
pub fn standing_gaps(backend: &str, f: &SandboxFacts) -> Vec<Gap> {
    let mut v = vec![];
    match backend {
        NO_PROGRAMS => v.push(Gap::because(
            "this node says it runs no programs; it signs that, and nobody else checks it",
            "the thread goes to its AI and the answer is posted",
        )),
        SCION => {
            v.push(Gap::because(
                "Scion keeps its agents in containers; this node can't check how",
                "they run on Scion's machines, with Scion's settings",
            ));
            v.push(Gap::new(
                "the ask and its thread go to Scion, where the project's members can read them",
            ));
            v.push(Gap::new(
                "its agents don't ask before they use a tool, and get their credentials from Scion",
            ));
        }
        "none" => v.push(Gap::new(
            "no isolation: the agent can do anything this node's account can (an admin allowed none)",
        )),
        "account" => v.push(Gap::new(
            "files: what every account on this computer can read, the agent can read too",
        )),
        "sandbox-exec" => {
            v.push(Gap::because(
                "files: outside the checkout, whether a file exists, its size and dates can be seen (not its contents)",
                "programs need them to start",
            ));
            v.push(Gap::new(
                "same kernel and account: a macOS sandbox flaw would reach this node's account",
            ));
        }
        "bubblewrap" => v.push(Gap::new("same kernel: a kernel flaw could reach the node")),
        "docker" | "container" => {
            if backend == "docker" {
                v.push(Gap::new("same kernel: a kernel flaw could reach the node"));
            }
            if !f.offline {
                v.push(Gap::because(
                    "network: the sandbox can reach the internet, this node and the node's local network",
                    "blocking private addresses needs firewall rules only an administrator (root) of the node can set",
                ));
            }
        }
        "boat" => {
            v.push(Gap::because(
                "network: outbound is open; the agent can reach any host and send out what it can read",
                "the agent needs its AI and package registries",
            ));
            if !f.inbound_closed {
                v.push(Gap::because(
                    "network: inbound isn't closed; a program in the sandbox could open a port to the internet",
                    "the plan or key doesn't allow closing it",
                ));
            }
            v.push(Gap::new(
                "the code and the ask leave this server for the provider's machines",
            ));
            v.push(Gap::because(
                "credentials: the agent can read the server's AI key, and could send it out",
                "its AI runs inside the sandbox; use a separate key with a spending limit",
            ));
        }
        _ => {}
    }
    let untried = match backend {
        "account" | "bubblewrap" | "windows-sandbox" => {
            "its configuration is checked by unit tests only"
        }
        "docker" | "container" | "boat" => "tested against a stand-in only",
        _ => return v,
    };
    v.push(Gap::because("not yet tried on a real machine", untried));
    v
}

/// What a node's offer says a backend can't do: the standing gaps, and the
/// limits it can't hold at all.
pub fn offer_gaps(backend: &str) -> Vec<Gap> {
    let mut v = standing_gaps(backend, &SandboxFacts::default());
    v.extend(cant_cap(backend, CAPPABLE));
    if !holds_network(backend, &Network::Named(NetworkKind::AiOnly)) {
        v.push(Gap::new(if can_be_offline(backend) {
            "network: only none is enforced; ai_only and named hosts aren't"
        } else {
            "network: no limit on it is enforced"
        }));
    }
    v
}

fn cant_cap(backend: &str, of: &[&str]) -> Option<Gap> {
    let l: Vec<&str> = of
        .iter()
        .copied()
        .filter(|w| !can_cap(backend, w))
        .collect();
    (!l.is_empty()).then(|| {
        Gap::because(
            format!("{}: not capped", l.join(", ")),
            format!("{backend} can't cap them"),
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
    pub gaps: Vec<Gap>,
}

impl Offer {
    /// What a node that starts no programs for a run offers.
    pub fn no_programs() -> Self {
        Offer {
            level: Level::None,
            backend: NO_PROGRAMS.into(),
            ready: true,
            reason: None,
            gaps: standing_gaps(NO_PROGRAMS, &SandboxFacts::default()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.backend.len() <= 64
                && self.reason.as_ref().is_none_or(|r| r.len() <= 500)
                && self.gaps.len() <= 30
                && self.gaps.iter().all(Gap::fits),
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

/// At most 500 bytes, whole characters: what an event takes.
fn clip(s: String) -> String {
    if s.len() <= 500 {
        return s;
    }
    let mut n = 497;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    format!("{}…", &s[..n])
}

impl Gap {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: clip(text.into()),
            reason: None,
        }
    }

    fn fits(&self) -> bool {
        self.text.len() <= 500 && self.reason.as_ref().is_none_or(|r| r.len() <= 500)
    }

    /// Whether it is about `what`: named before the colon.
    pub fn about(&self, what: &str) -> bool {
        self.text
            .split_once(':')
            .is_some_and(|(h, _)| h.split(", ").any(|x| x == what))
    }

    pub fn because(text: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            text: clip(text.into()),
            reason: Some(clip(reason.into())),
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

    /// What a backend on a node holds a run with this policy to, with its
    /// standing gaps: what a node starts from, and what `sandbox_check`
    /// expects of it. [`Enforced::note_unenforced`] says the rest.
    pub fn expected(level: Level, backend: &str, p: &Policy) -> Self {
        if backend == NO_PROGRAMS {
            // No files, no credentials, no limits to hold a program to.
            let mut e = Self::new(level, backend, "ai_only");
            e.files = Files {
                read: Some(vec![]),
                write: Some(vec![]),
            };
            e.gaps = standing_gaps(backend, &SandboxFacts::default());
            return e;
        }
        let n = p.network_or_default();
        let network = if holds_network(backend, &n) {
            clip(n.describe())
        } else {
            "open".into()
        };
        let mut e = Self::new(level, backend, &network);
        let own = matches!(backend, "sandbox-exec" | "bubblewrap");
        if backend == SCION {
            // Nothing of this node's.
            e.files = Files {
                read: Some(vec![]),
                write: Some(vec![]),
            };
        } else if level != Level::None {
            let all = || vec![".".to_string()];
            e.files = Files {
                read: Some(if own { p.read_paths() } else { all() }),
                write: Some(if own { p.write_paths() } else { all() }),
            };
        }
        e.limits = Limits {
            max_minutes: p.max_minutes,
            cpus: p.cpus.filter(|_| can_cap(backend, "cpus")),
            memory_gb: p.memory_gb.filter(|_| can_cap(backend, "memory")),
            processes: p.processes.filter(|_| can_cap(backend, "processes")),
            ..Default::default()
        };
        e.gaps = standing_gaps(backend, &SandboxFacts::default());
        e
    }

    /// What a sandbox (a container or a cloud machine) holds its run to.
    pub fn sandbox(level: Level, backend: &str, f: &SandboxFacts) -> Self {
        let mut e = Self::new(level, backend, if f.offline { "none" } else { "open" });
        e.files = Files {
            read: Some(vec![".".into()]),
            write: Some(vec![".".into()]),
        };
        // An unknown size is no cap.
        let size = |x: f64| (x > 0.0).then_some(x.ceil() as i64);
        e.limits = Limits {
            max_minutes: f.minutes,
            cpus: size(f.cpus),
            memory_gb: size(f.memory_gb),
            disk_gb: None,
            processes: can_cap(backend, "processes").then_some(SANDBOX_PIDS),
        };
        e.gaps = standing_gaps(backend, f);
        e
    }

    /// Adds a gap for everything that isn't enforced and that no gap is
    /// about yet, asked for or not, so nothing goes unsaid.
    pub fn note_unenforced(&mut self, asked: &Policy) {
        let b = self.isolation.backend.clone();
        if b == NO_PROGRAMS {
            if asked.max_minutes.is_some() {
                self.gaps.push(Gap::new("max_minutes: not enforced"));
            }
            return;
        }
        let l = self.limits.clone();
        let open: Vec<&str> = [
            ("cpus", l.cpus),
            ("memory", l.memory_gb),
            ("disk", l.disk_gb),
            ("processes", l.processes),
        ]
        .iter()
        .filter(|(w, got)| got.is_none() && !self.gaps.iter().any(|g| g.about(w)))
        .map(|(w, _)| *w)
        .collect();
        self.gaps.extend(cant_cap(&b, &open));
        let unset: Vec<&str> = open.iter().copied().filter(|w| can_cap(&b, w)).collect();
        if !unset.is_empty() {
            self.gaps.push(Gap::because(
                format!("{}: not capped", unset.join(", ")),
                "the policy sets no limit",
            ));
        }
        if b == "bubblewrap" {
            if l.cpus.is_some() {
                self.gaps.push(Gap::new(
                    "cpus: held to that many cores, and to that many cores' worth of CPU time for the run",
                ));
            }
            if l.memory_gb.is_some() {
                self.gaps
                    .push(Gap::new("memory: capped for each process, not in total"));
            }
            if l.processes.is_some() {
                self.gaps.push(Gap::new(
                    "processes: the cap counts every process of this node's account",
                ));
            }
        }
        if asked.max_minutes.is_some() && l.max_minutes.is_none() {
            self.gaps.push(Gap::new("max_minutes: not enforced"));
        }
        let n = asked.network_or_default();
        if self.network == "open" {
            self.gaps.push(match &n {
                Network::Named(NetworkKind::Open) => {
                    Gap::because("network: open", "the policy allows it")
                }
                _ => Gap::because(
                    format!("network: open; {} isn't enforced", n.describe()),
                    format!("{b} can't hold a run to it"),
                ),
            });
        }
        // Folders narrower than the checkout.
        for (name, want, got) in [
            ("read", asked.read_paths(), &self.files.read),
            ("write", asked.write_paths(), &self.files.write),
        ] {
            if want != ["."] && got.as_ref() != Some(&want) {
                self.gaps.push(Gap::because(
                    format!("files: {name} isn't held to {}", want.join(", ")),
                    format!("{b} gives the run its whole checkout"),
                ));
            }
        }
    }

    /// What is neither enforced nor said not to be. Always empty after
    /// [`Enforced::note_unenforced`]; tests walk every backend with it.
    pub fn unsaid(&self) -> Vec<&'static str> {
        let l = &self.limits;
        [
            ("cpus", l.cpus.is_some()),
            ("memory", l.memory_gb.is_some()),
            ("disk", l.disk_gb.is_some()),
            ("processes", l.processes.is_some()),
            ("network", self.network != "open"),
        ]
        .into_iter()
        .filter(|(w, held)| !held && !self.gaps.iter().any(|g| g.about(w)))
        .map(|(w, _)| w)
        .collect()
    }

    pub fn validate(&self) -> Result<()> {
        Level::parse(&self.isolation.level)?;
        ensure!(
            self.isolation.backend.len() <= 64 && self.network.len() <= 2000,
            "invalid: enforced is too long"
        );
        ensure!(
            self.gaps.len() <= 30 && self.gaps.iter().all(Gap::fits),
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

    /// Every backend, with a policy that asks for everything, one that asks
    /// for nothing and one with no network: whatever isn't enforced is said.
    #[test]
    fn every_backend_says_what_it_doesnt_enforce() {
        let all = p(serde_json::json!({
            "network": ["example.org"], "files": {"read": ["src", "docs"], "write": ["src"]},
            "max_minutes": 30, "cpus": 2, "memory_gb": 4, "disk_gb": 10, "processes": 50}));
        let long = Policy {
            network: Some(Network::Hosts(
                (0..50)
                    .map(|i| format!("{i}.{}", "x".repeat(200)))
                    .collect(),
            )),
            ..Default::default()
        };
        let off = p(serde_json::json!({"network": "none"}));
        let open = p(serde_json::json!({"network": "open"}));
        let has = |e: &Enforced, s: &str| e.gaps.iter().any(|g| g.text.contains(s));
        for (level, b) in [
            (Level::None, "none"),
            (Level::Account, "account"),
            (Level::Process, "sandbox-exec"),
            (Level::Container, "bubblewrap"),
            (Level::Vm, "windows-sandbox"),
        ] {
            assert!(!offer_gaps(b).is_empty(), "{b}");
            for pol in [&all, &long, &off, &open, &Policy::default()] {
                let mut e = Enforced::expected(level, b, pol);
                e.note_unenforced(pol);
                assert!(e.unsaid().is_empty(), "{b}: {:?} {e:?}", e.unsaid());
                e.validate().unwrap();
            }
            let mut e = Enforced::expected(level, b, &all);
            e.note_unenforced(&all);
            // Sizes nothing here can hold (bubblewrap holds cores).
            assert_eq!(e.limits.cpus.is_some(), b == "bubblewrap", "{b}");
            assert!(e.limits.disk_gb.is_none());
            assert!(e.gaps.iter().any(|g| g.about("cpus")), "{b}");
            assert!(e.gaps.iter().any(|g| g.about("disk")), "{b}");
            // Named hosts are held by sandbox-exec's filter only.
            assert_eq!(
                has(&e, "example.org isn't enforced"),
                b != "sandbox-exec",
                "{b}"
            );
            // Folders by sandbox-exec and bubblewrap.
            let own = matches!(b, "sandbox-exec" | "bubblewrap");
            assert_eq!(has(&e, "write isn't held to src"), !own, "{b}");
        }
        for (level, b) in [
            (Level::Container, "docker"),
            (Level::Vm, "container"),
            (Level::Cloud, "boat"),
        ] {
            for offline in [false, true] {
                let f = SandboxFacts {
                    offline,
                    minutes: Some(30),
                    cpus: 2.0,
                    memory_gb: 4.0,
                    ..Default::default()
                };
                for pol in [&all, &long, &open, &Policy::default()] {
                    let mut e = Enforced::sandbox(level, b, &f);
                    e.note_unenforced(pol);
                    assert!(e.unsaid().is_empty(), "{b}: {:?} {e:?}", e.unsaid());
                    e.validate().unwrap();
                    assert!(e.gaps.iter().any(|g| g.about("disk")), "{b}");
                    if b == "boat" {
                        assert!(has(&e, "outbound is open"));
                        assert!(has(&e, "inbound isn't closed"));
                        assert!(has(&e, "AI key"));
                    } else {
                        assert_eq!(has(&e, "local network"), !offline, "{b}");
                    }
                }
                let mut e = Enforced::sandbox(level, b, &f);
                e.note_unenforced(&all);
                assert!(has(&e, "write isn't held to src"), "{b}");
                assert_eq!(has(&e, "example.org isn't enforced"), !offline, "{b}");
            }
        }
    }

    #[test]
    fn a_node_that_runs_no_programs_meets_every_level_but_not_no_network() {
        let o = [Offer::no_programs()];
        let s = Settings {
            minimum: Level::Vm,
            ..Default::default()
        };
        let ask = p(serde_json::json!({"cpus": 1, "files": {"read": ["src"]}, "max_minutes": 5}));
        assert_eq!(choose_offer(&o, &s, &ask).unwrap().backend, NO_PROGRAMS);
        let off = p(serde_json::json!({"network": "none"}));
        assert!(choose_offer(&o, &s, &off).is_err(), "it still asks its AI");
        // Nothing to cap, so no gap says a cap is missing; the time is one.
        let mut e = Enforced::expected(Level::None, NO_PROGRAMS, &ask);
        e.note_unenforced(&ask);
        assert_eq!(e.gaps.len(), 2, "{e:?}");
        assert!(e.gaps[1].about("max_minutes"));
        assert_eq!(e.files.read, Some(vec![]));
    }

    #[test]
    fn a_node_that_cant_do_it_says_how_to_fix_it() {
        let offer = |level, b: &str, ready, reason: Option<&str>| Offer {
            level,
            backend: b.into(),
            ready,
            reason: reason.map(Into::into),
            gaps: vec![],
        };
        let s = Settings::default();
        let e = choose_offer(
            &[
                offer(Level::None, "none", true, None),
                offer(
                    Level::Container,
                    "bubblewrap",
                    false,
                    Some("install bubblewrap"),
                ),
            ],
            &s,
            &Policy::default(),
        )
        .unwrap_err();
        assert!(e.contains("install bubblewrap"), "{e}");
        // A backend that leaves the network open doesn't do for none.
        let off = p(serde_json::json!({"network": "none"}));
        let acc = [offer(Level::Account, "account", true, None)];
        assert!(choose_offer(&acc, &s, &Policy::default()).is_ok());
        assert!(choose_offer(&acc, &s, &off)
            .unwrap_err()
            .contains("no network"));
    }
}
