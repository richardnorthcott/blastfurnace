// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Keeping an agent's run apart from the rest of the node (feature
//! `isolation`).
//!
//! A node finds which levels it can enforce ([`offers`]), picks one for
//! each run from the server's setting and the agent's policy ([`choose`]),
//! and wraps the agent's command so the operating system holds it to the
//! policy ([`Wrapper`]). What was actually enforced, gaps included, goes on
//! the run, signed by the node. It never quietly runs with less than the
//! run's minimum: it refuses instead.
//!
//! | Level | Backend here | Tried on a real machine |
//! | --- | --- | --- |
//! | `none` | the node's own account | yes |
//! | `account` | a dedicated macOS account through `sudo` ([`macos::Account`]) | no |
//! | `process` | macOS `sandbox-exec` ([`macos::SandboxExec`]) | yes, on macOS |
//! | `container` | Linux bubblewrap with seccomp ([`linux::Bubblewrap`]) | no |
//! | `vm` | Windows Sandbox (configuration only, [`windows`]) | no |
//! | `container`, `vm`, `cloud` | sandboxes: Docker, Apple's `container`, Boat (`crate::sandbox`) | stand-ins only |
//!
//! Containers, virtual machines and cloud machines are whole sandboxes with
//! their own lifecycle (create, run, delete): they sit behind
//! `crate::sandbox::Provider` and the server's sandboxes. The backends here
//! wrap one command on the node itself.

pub(crate) mod actions;
pub mod linux;
pub mod macos;
pub mod proxy;
pub mod windows;

use anyhow::{bail, Context, Result};
use blastfurnace_proto::policy::SCION;
pub use blastfurnace_proto::policy::{
    minimum, offer_gaps, Enforced, Files, Gap, Level, Limits, Network, NetworkKind, Offer, Policy,
    Settings,
};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Hosts an agent's AI is at, for `network: "ai_only"`, unless the node
/// says (`ai_hosts=` on the worker).
pub const AI_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "api.openai.com",
    "generativelanguage.googleapis.com",
    "api.mistral.ai",
];

/// Variables every run gets, from the node's own environment, when set.
const BASE_VARS: &[&str] = &["PATH", "LANG", "LC_ALL", "TERM", "SHELL"];

/// One run's surroundings.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The run's checkout, the only project folder it sees.
    pub checkout: PathBuf,
    /// Its own home folder (and temporary folder), deleted after.
    pub home: PathBuf,
    /// The policy, the server's floor and the space's together.
    pub policy: Policy,
    pub ai_hosts: Vec<String>,
    /// Folders outside the checkout it may read: the agent's own program.
    pub extra_read: Vec<PathBuf>,
    /// The agent talks to a helper of its own on localhost.
    pub loopback: bool,
}

/// What a backend sets up for one run.
pub struct Prepared {
    /// Put in front of the agent's command.
    pub prefix: Vec<String>,
    pub enforced: Enforced,
    /// Removed when the run ends.
    pub files: Vec<PathBuf>,
}

/// A way of keeping a run apart on this node.
pub trait Backend: Send + Sync {
    fn level(&self) -> Level;
    fn name(&self) -> &'static str;
    /// Whether it works here, and what it can't do.
    fn offer(&self) -> Offer;
    /// Whether it really enforces `network: "none"`.
    fn can_be_offline(&self) -> bool;
    /// Whether outbound connections can be held to one local port (the
    /// proxy), so `ai_only` and named hosts are enforced.
    fn can_hold_to_proxy(&self) -> bool;
    /// Sets up one run. `proxy` is the local port of the host filter.
    fn prepare(&self, plan: &Plan, scratch: &Path, proxy: Option<u16>) -> Result<Prepared>;
}

/// The node's own account, unchanged.
pub struct NoIsolation;

impl Backend for NoIsolation {
    fn level(&self) -> Level {
        Level::None
    }
    fn name(&self) -> &'static str {
        "none"
    }
    fn offer(&self) -> Offer {
        Offer {
            level: Level::None,
            backend: "none".into(),
            ready: true,
            reason: None,
            gaps: offer_gaps("none"),
        }
    }
    fn can_be_offline(&self) -> bool {
        false
    }
    fn can_hold_to_proxy(&self) -> bool {
        false
    }
    fn prepare(&self, plan: &Plan, _scratch: &Path, _proxy: Option<u16>) -> Result<Prepared> {
        Ok(Prepared {
            prefix: vec![],
            enforced: Enforced::expected(Level::None, "none", &plan.policy),
            files: vec![],
        })
    }
}

/// Agents that Scion runs in containers of its own, here or elsewhere
/// (`crate::acp::scion`): this node wraps nothing and says so.
struct Scion;

impl Backend for Scion {
    fn level(&self) -> Level {
        Level::Container
    }
    fn name(&self) -> &'static str {
        SCION
    }
    fn offer(&self) -> Offer {
        Offer {
            level: Level::Container,
            backend: SCION.into(),
            ready: true,
            reason: None,
            gaps: offer_gaps(SCION),
        }
    }
    fn can_be_offline(&self) -> bool {
        false
    }
    fn can_hold_to_proxy(&self) -> bool {
        false
    }
    fn prepare(&self, plan: &Plan, _scratch: &Path, _proxy: Option<u16>) -> Result<Prepared> {
        Ok(Prepared {
            prefix: vec![],
            enforced: Enforced::expected(Level::Container, SCION, &plan.policy),
            files: vec![],
        })
    }
}

/// Every backend this node knows, weakest first.
pub fn backends() -> Vec<Box<dyn Backend>> {
    vec![
        Box::new(NoIsolation),
        Box::new(macos::Account::from_env()),
        Box::new(macos::SandboxExec),
        Box::new(linux::Bubblewrap),
        Box::new(windows::WindowsSandbox),
    ]
}

/// What this node can enforce, for `offer_node`: the backends meant for
/// this platform, ready or not.
pub fn offers() -> Vec<Offer> {
    backends()
        .iter()
        .map(|b| b.offer())
        .filter(|o| {
            o.ready
                || o.reason
                    .as_deref()
                    .is_some_and(|r| !r.starts_with(OTHER_OS))
        })
        .collect()
}

/// Reasons starting with this are left out of a node's offers.
pub(crate) const OTHER_OS: &str = "not on this operating system";

/// Picks the backend for a run, or says plainly why this node can't take
/// it.
pub fn choose<'a>(
    all: &'a [Box<dyn Backend>],
    settings: &Settings,
    policy: &Policy,
) -> std::result::Result<&'a dyn Backend, String> {
    let min = minimum(settings, policy);
    let network = policy.network_or_default();
    let fits = |b: &&dyn Backend| {
        b.level() >= min
            && (b.level() != Level::None || settings.allow_none)
            && (!network.is_none() || b.can_be_offline())
            && b.offer().ready
    };
    let ok: Vec<&'a dyn Backend> = all.iter().map(|b| b.as_ref()).filter(fits).collect();
    let by_default = settings
        .default
        .and_then(|d| ok.iter().copied().find(|b| b.level() == d));
    if let Some(b) = by_default.or_else(|| ok.iter().copied().max_by_key(|b| b.level())) {
        return Ok(b);
    }
    let why: Vec<String> = all
        .iter()
        .map(|b| b.offer())
        .filter(|o| o.level >= min && o.reason.as_deref().is_none_or(|r| !r.starts_with(OTHER_OS)))
        .map(|o| match o.reason {
            Some(r) => format!("{} ({}): {r}", o.backend, o.level.name()),
            None => format!(
                "{} ({}) can't keep it off the network",
                o.backend,
                o.level.name()
            ),
        })
        .collect();
    Err(format!(
        "this node can't keep the run apart at level {} or stronger{}{}",
        min.name(),
        if network.is_none() {
            " with no network"
        } else {
            ""
        },
        if why.is_empty() {
            String::new()
        } else {
            format!(": {}", why.join("; "))
        }
    ))
}

/// The variables a run's agent gets: the few every run needs, its own home,
/// and the credentials its policy names, from the node's environment.
/// Nothing else of the node's environment. Answers them and the names of
/// the credentials given.
pub fn run_env(
    policy: &Policy,
    home: &Path,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut env: Vec<(String, String)> = BASE_VARS
        .iter()
        .filter_map(|k| lookup(k).map(|v| (k.to_string(), v)))
        .collect();
    if !env.iter().any(|(k, _)| k == "PATH") {
        env.push(("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()));
    }
    let tmp = home.join("tmp");
    env.push(("HOME".into(), home.display().to_string()));
    env.push(("TMPDIR".into(), tmp.display().to_string()));
    env.push(("USER".into(), "agent".into()));
    env.push(("LOGNAME".into(), "agent".into()));
    let mut given = vec![];
    for name in policy.credentials.iter().flatten() {
        if env.iter().any(|(k, _)| k == name) {
            continue;
        }
        if let Some(v) = lookup(name) {
            env.push((name.clone(), v));
            given.push(name.clone());
        }
    }
    (env, given)
}

/// One run's isolation, set up: wraps every command the agent starts, and
/// cleans up after it (the run's home with any credential files in it, the
/// profile, the proxy).
pub struct Wrapper {
    prefix: Vec<String>,
    pub env: Vec<(String, String)>,
    pub enforced: Enforced,
    pub home: PathBuf,
    files: Vec<PathBuf>,
    scratch: PathBuf,
    _proxy: Option<proxy::Proxy>,
}

impl Wrapper {
    /// Sets up `plan` with the backend `choose` picked. `lookup` reads the
    /// node's environment for the policy's credentials.
    pub fn new(
        b: &dyn Backend,
        plan: &Plan,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        std::fs::create_dir_all(plan.home.join("tmp")).context("couldn't make the run's home")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&plan.home, std::fs::Permissions::from_mode(0o700));
        }
        let network = plan.policy.network_or_default();
        if network.is_none() && !b.can_be_offline() {
            bail!("{} can't keep a run off the network", b.name());
        }
        let hosts: Option<Vec<String>> = match &network {
            Network::Named(NetworkKind::AiOnly) => Some(plan.ai_hosts.clone()),
            Network::Hosts(h) => Some(h.clone()),
            _ => None,
        };
        let proxy = match &hosts {
            Some(h) if b.can_hold_to_proxy() => Some(proxy::Proxy::start(h.clone())?),
            _ => None,
        };
        let scratch = scratch_for(&plan.home)?;
        std::fs::create_dir_all(&scratch)?;
        let p = b.prepare(plan, &scratch, proxy.as_ref().map(|x| x.port()))?;
        let (mut env, given) = run_env(&plan.policy, &plan.home, lookup);
        if let Some(px) = &proxy {
            let url = format!("http://127.0.0.1:{}", px.port());
            for k in [
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "ALL_PROXY",
            ] {
                env.push((k.into(), url.clone()));
            }
            // Its own helper isn't asked for through the filter.
            let direct = match plan.loopback {
                true => "localhost,127.0.0.1,::1",
                false => "",
            };
            for k in ["NO_PROXY", "no_proxy"] {
                env.push((k.into(), direct.into()));
            }
        }
        let mut enforced = p.enforced;
        enforced.credentials = given;
        // The worker holds the run to its time.
        enforced.limits.max_minutes = plan.policy.max_minutes;
        enforced.note_unenforced(&plan.policy);
        Ok(Self {
            prefix: p.prefix,
            env,
            enforced,
            home: plan.home.clone(),
            files: p.files,
            scratch,
            _proxy: proxy,
        })
    }

    /// `program args…`, wrapped, with only the run's environment. The
    /// caller sets the folder, pipes and process group.
    pub fn command(&self, program: &str, args: &[String]) -> Command {
        let mut all: Vec<String> = self.prefix.clone();
        // A name like an option would be read as one by the program in
        // front (`sandbox-exec -p` takes a profile).
        all.push(match program.starts_with('-') {
            true => format!("./{program}"),
            false => program.to_string(),
        });
        all.extend(args.iter().cloned());
        let mut cmd = Command::new(&all[0]);
        cmd.args(&all[1..])
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        cmd
    }

    /// The run's environment with `extra` added (variables the node's own
    /// configuration gives, like the run's ids), for a caller that builds
    /// its own list.
    pub fn with_env(&mut self, extra: &[(String, String)]) {
        for (k, v) in extra {
            self.env.retain(|(x, _)| x != k);
            self.env.push((k.clone(), v.clone()));
        }
    }
}

impl Drop for Wrapper {
    fn drop(&mut self) {
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir_all(&self.scratch);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// Where a run's profile or filter is kept: beside its home, never in it.
/// It is read again for each command the agent starts, so the agent must
/// not be able to write it.
fn scratch_for(home: &Path) -> Result<PathBuf> {
    let mut name = home
        .file_name()
        .context("the run's home has no name")?
        .to_os_string();
    name.push(".isolation");
    Ok(home.with_file_name(name))
}

/// git's own files in a checkout, which a run doesn't write: hooks and
/// configuration name programs that whoever uses git there next would run
/// outside the sandbox. None when the folder isn't a git checkout.
pub(crate) fn git_own(checkout: &Path) -> Option<PathBuf> {
    let git = checkout.join(".git");
    std::fs::symlink_metadata(&git).is_ok().then_some(git)
}

/// The full path of a program the wrapper itself uses. The agent chooses
/// variables for its commands, `PATH` among them, and must not choose the
/// program that holds it.
pub(crate) fn on_path(name: &str) -> Option<PathBuf> {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| d.starts_with('/'))
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// What the owner of this node allows, whatever a server or a space's
/// admin asks for. Kept in this device's own library.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeRules {
    /// No run with less than this.
    pub minimum: Level,
    /// The variables of the node's environment an agent's policy may name.
    #[serde(default)]
    pub credentials: Vec<String>,
    /// This machine is only for agents (a t3os PC, say): where the server's
    /// setting and the agent's policy allow no isolation, a run gets the
    /// whole machine, not the strongest isolation there is.
    #[serde(default)]
    pub whole_machine: bool,
}

impl Default for NodeRules {
    fn default() -> Self {
        Self {
            minimum: Level::Account,
            credentials: vec![],
            whole_machine: false,
        }
    }
}

const NODE_RULES: &str = "node_rules";

impl NodeRules {
    pub fn load(c: &crate::Client) -> Result<Self> {
        Ok(match c.with_store(|s| s.meta_get(NODE_RULES))? {
            Some(j) => serde_json::from_str(&j)?,
            None => Self::default(),
        })
    }

    pub fn save(&self, c: &crate::Client) -> Result<()> {
        let j = serde_json::to_string(self)?;
        c.with_store(|s| s.meta_set(NODE_RULES, &j))
    }

    /// Whether a run may get this variable; never one of Blastfurnace's own
    /// (the node's key opens its whole library).
    fn gives(&self, name: &str, own: &[String]) -> bool {
        !name.to_ascii_uppercase().starts_with("BLASTFURNACE_")
            && (own.iter().any(|n| n == name) || self.credentials.iter().any(|n| n == name))
    }
}

/// The agent's own program's folder when it sits where runs can't read
/// (the node's home folder, other home folders, volumes, temporary
/// folders), so it can still be read. Under the home folder, two levels up
/// from the program covers `bin/` and `versions/x/`, never the home folder
/// itself.
pub fn program_dir(program: &str, path_var: Option<&str>) -> Option<PathBuf> {
    let p = Path::new(program);
    let found = if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        path_var?
            .split(':')
            .map(|d| Path::new(d).join(program))
            .find(|c| c.is_file())
    }?;
    let real = found.canonicalize().ok()?;
    let home = std::env::var_os("HOME").and_then(|h| PathBuf::from(h).canonicalize().ok());
    if let Some(home) = home.filter(|h| real.starts_with(h)) {
        let dir = real.parent()?.parent()?.to_path_buf();
        return (dir != home && dir.starts_with(&home)).then_some(dir);
    }
    let hidden = [
        "/Users",
        "/home",
        "/Volumes",
        "/private/var/folders",
        "/var/folders",
    ];
    if hidden.iter().any(|h| real.starts_with(h)) {
        let dir = real.parent()?.to_path_buf();
        return (dir.components().count() > 3).then_some(dir);
    }
    None
}

/// `p` with the node's home folder written `~`, for what a run shows.
pub(crate) fn tilde(p: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.and_then(|h| p.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

/// The checkout's folders a policy names, as absolute paths; `.` is all of
/// it.
pub(crate) fn under(checkout: &Path, rel: &[String]) -> Vec<PathBuf> {
    rel.iter()
        .map(|r| {
            let r = r.trim_start_matches("./");
            if r == "." {
                checkout.to_path_buf()
            } else {
                checkout.join(r)
            }
        })
        .collect()
}

/// What a run may not write in its checkout's `.git`: Git runs commands
/// that these name, and the node's owner may use Git there, outside the
/// run's isolation. Committing needs none of them.
pub(crate) const GIT_KEPT: &[&str] = &["hooks", "config", "config.worktree", "commondir"];

/// The checkout's own repository, when it is there as a folder.
pub(crate) fn git_dir(checkout: &Path) -> Option<PathBuf> {
    let dot = checkout.join(".git");
    std::fs::symlink_metadata(&dot)
        .is_ok_and(|m| m.is_dir())
        .then_some(dot)
}

/// What a run gets on this node: the policy, and the backend chosen for it.
/// Nothing is set up yet.
pub struct Ready {
    backend: Box<dyn Backend>,
    policy: Policy,
    /// Variables the policy names and this node's owner doesn't give.
    withheld: Vec<String>,
    /// The agent needs localhost for a helper of its own.
    pub loopback: bool,
    /// Files outside the checkout the agent reads, and its program is one
    /// file: these and the program's file are readable, not the folder the
    /// program is in.
    pub only_files: Option<Vec<PathBuf>>,
}

/// Each of `files` where it really is, if it is one file: a folder, or a
/// link to one, would open everything in it, so those are left out.
pub(crate) fn single_files(files: Vec<PathBuf>) -> Vec<PathBuf> {
    files
        .into_iter()
        .filter_map(|f| f.canonicalize().ok())
        .filter(|f| f.is_file())
        .collect()
}

/// Picks a run's isolation on this node: the server's setting and the
/// agent's policy are fetched and a backend is chosen. `Ok(Err(why))` when
/// this node can't meet the run's minimum: the run is refused, never run
/// with less. `own_env` names the node's configuration gives this agent,
/// given when the policy names no credentials of its own.
pub fn ready(
    c: &crate::Client,
    run: &serde_json::Value,
    space: &str,
    own_env: &[String],
) -> Result<std::result::Result<Ready, String>> {
    ready_for(c, run, space, own_env, false)
}

/// [`ready`], for a run whose agents Scion runs when `scion` is set.
pub(crate) fn ready_for(
    c: &crate::Client,
    run: &serde_json::Value,
    space: &str,
    own_env: &[String],
    scion: bool,
) -> Result<std::result::Result<Ready, String>> {
    // A server without the feature has no limits to give: the strict
    // default. One that has it must answer, or the run is refused: a limit
    // that couldn't be read is never taken for no limit.
    let old = c
        .with_store(|s| s.meta_get("server_capabilities"))?
        .and_then(|x| serde_json::from_str::<serde_json::Value>(&x).ok())
        .is_some_and(|x| x["features"]["isolation"].as_u64().unwrap_or(0) == 0);
    let agent = run["agent"]["id"].as_str().unwrap_or("");
    let asked = || -> Result<(Settings, Policy)> {
        let s = c.call(&serde_json::json!({"action": "isolation_settings"}))?;
        let p =
            c.call(&serde_json::json!({"action": "agent_policy", "agent": agent, "space": space}))?;
        Ok((
            serde_json::from_value(s)?,
            serde_json::from_value(p["effective"].clone())?,
        ))
    };
    let (mut settings, mut policy) = match asked() {
        Ok(x) => x,
        Err(_) if old => Default::default(),
        Err(e) => {
            return Ok(Err(format!(
                "couldn't read this agent's isolation policy from the server: {e}"
            )))
        }
    };
    if policy.credentials.is_none() {
        policy.credentials = Some(own_env.to_vec());
    }
    let rules = NodeRules::load(c)?;
    let mut withheld = vec![];
    if let Some(names) = &mut policy.credentials {
        names.retain(|n| {
            let ok = rules.gives(n, own_env);
            if !ok {
                withheld.push(n.clone());
            }
            ok
        });
    }
    policy.isolation_min = Some(minimum(&settings, &policy).max(rules.minimum));
    if rules.whole_machine {
        // Only a preference: `choose` still holds to every minimum.
        settings.default = Some(Level::None);
    }
    let mut all = backends();
    if scion {
        if !settings.allow_scion {
            return Ok(Err(
                "a server admin hasn't allowed Scion crews (isolation_set allow_scion=true). Blastfurnace can't check how Scion keeps its agents apart, so their runs don't count as isolated until an admin accepts Scion's word for it".into(),
            ));
        }
        // Scion gives its agents their credentials; this node none.
        policy.credentials = Some(vec![]);
        withheld.clear();
        all = vec![Box::new(Scion)];
    }
    let name = match choose(&all, &settings, &policy) {
        Ok(b) => b.name(),
        Err(why) => return Ok(Err(why)),
    };
    let i = all.iter().position(|b| b.name() == name);
    Ok(Ok(Ready {
        backend: all.swap_remove(i.context("no backend")?),
        policy,
        withheld,
        loopback: false,
        only_files: None,
    }))
}

impl Ready {
    pub fn level(&self) -> Level {
        self.backend.level()
    }

    /// Sets it up around `checkout`, the run's folder, for `program` (the
    /// agent's command). `name` names its home folder, deleted after.
    pub fn wrap(
        self,
        c: &crate::Client,
        name: &str,
        checkout: &Path,
        program: &str,
    ) -> Result<Wrapper> {
        let home = c.dir().join("work").join(format!(".{name}.home"));
        let ai_hosts = std::env::var("BLASTFURNACE_AI_HOSTS")
            .ok()
            .map(|h| {
                h.split([',', ' '])
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| AI_HOSTS.iter().map(|h| h.to_string()).collect());
        let plan = Plan {
            checkout: checkout.to_path_buf(),
            home,
            // The agent's own program, and folders the node's owner names
            // (`BLASTFURNACE_ISOLATION_READ`, separated by `:`), say for a
            // runtime under the home folder.
            extra_read: match self.only_files {
                Some(mut files) => {
                    files.extend(Path::new(program).is_absolute().then(|| program.into()));
                    single_files(files)
                }
                None => program_dir(program, std::env::var("PATH").ok().as_deref())
                    .into_iter()
                    .collect(),
            }
            .into_iter()
            .chain(
                std::env::var("BLASTFURNACE_ISOLATION_READ")
                    .unwrap_or_default()
                    .split(':')
                    .filter(|p| p.starts_with('/'))
                    .map(PathBuf::from),
            )
            .collect(),
            policy: self.policy,
            ai_hosts,
            loopback: self.loopback,
        };
        let mut w = Wrapper::new(self.backend.as_ref(), &plan, &|k| std::env::var(k).ok())?;
        if self.backend.level() > Level::None && self.backend.name() != SCION {
            w.enforced.gaps.push(Gap::because(
                "the agent can't call blastfurnace itself",
                "the node's own folder and key stay outside the sandbox",
            ));
        }
        if !self.withheld.is_empty() {
            w.enforced.gaps.push(Gap::because(
                format!("credentials: not given: {}", self.withheld.join(", ")),
                "this node's owner hasn't allowed them (worker credentials=…)",
            ));
        }
        Ok(w)
    }

    /// [`Ready::wrap`] for the run's agent, announced on the run with its
    /// working `copy`, when it has one.
    pub fn start(
        self,
        c: &crate::Client,
        run: &serde_json::Value,
        space: &str,
        checkout: &Path,
        program: &str,
        copy: Option<&crate::worktree::Copy>,
    ) -> Result<Wrapper> {
        let run_id = run["id"].as_str().context("run without id")?;
        let w = self.wrap(c, run_id, checkout, program)?;
        w.announce(c, run, space, "running", copy.map(|t| t.row()));
        Ok(w)
    }
}

/// [`ready`] and [`Ready::start`] together, for a run that works in
/// `checkout` itself.
pub fn for_run(
    c: &crate::Client,
    run: &serde_json::Value,
    space: &str,
    checkout: &Path,
    program: &str,
    own_env: &[String],
    loopback: bool,
) -> Result<std::result::Result<Wrapper, String>> {
    match ready(c, run, space, own_env)? {
        Ok(mut r) => {
            r.loopback = loopback;
            r.start(c, run, space, checkout, program, None).map(Ok)
        }
        Err(why) => Ok(Err(why)),
    }
}

/// What a node calls the isolation of a run it keeps apart itself.
pub(crate) fn sandbox_id(run: &str) -> String {
    format!("iso_{}", run.trim_start_matches("r_"))
}

/// On a run this device has taken and offers no programs for
/// (`offer_node {runs_programs: false}`): signs that as what was enforced,
/// once.
pub(crate) fn say_no_programs(c: &crate::Client, run: &str, space: &str) -> Result<()> {
    use blastfurnace_proto::policy::NO_PROGRAMS;
    let sess = c.require_session()?;
    let mine = c.with_store(|st| {
        let r = st.run(run)?;
        let here = r.as_ref().and_then(|r| r.node.as_deref()) == Some(sess.device.as_str());
        let said = st
            .conn()
            .query_row(
                "SELECT count(*) FROM run_sandboxes WHERE run = ?1",
                [run],
                |q| q.get::<_, i64>(0),
            )
            .map(|n| n > 0)?;
        let offers = st
            .nodes(&sess.account, Some(space))?
            .into_iter()
            .find(|n| n.device == sess.device)
            .map(|n| n.isolation)
            .unwrap_or_default();
        Ok(here && !said && offers.len() == 1 && offers[0].backend == NO_PROGRAMS)
    })?;
    if !mine {
        return Ok(());
    }
    let mut enforced = Enforced::expected(Level::None, NO_PROGRAMS, &Policy::default());
    enforced.gaps.push(Gap::new("max_minutes: not enforced"));
    c.submit_now(
        space,
        blastfurnace_proto::Op::RunSandbox {
            run: run.into(),
            sandbox: sandbox_id(run),
            name: "This node (runs no programs)".into(),
            local: true,
            state: "gone".into(),
            ends_at: None,
            skills: vec![],
            left: None,
            enforced: Some(enforced),
            // Nothing works in a folder, so there is no copy.
            worktree: None,
        },
    )?;
    Ok(())
}

/// When dropped (the agent has ended), looks at what the run left in its
/// working copy and says that its isolation is gone.
pub struct Gone<'a> {
    pub c: &'a crate::Client,
    pub run: &'a serde_json::Value,
    pub space: String,
    pub w: std::sync::Arc<Wrapper>,
    pub copy: Option<crate::worktree::Copy>,
}

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        let left = self.copy.as_ref().map(|t| t.finish(self.c));
        self.w.announce(self.c, self.run, &self.space, "gone", left);
    }
}

impl Wrapper {
    /// The port a sandboxed run reaches this machine on, when it reaches
    /// only that.
    pub(crate) fn own_port(&self) -> Option<&proxy::Proxy> {
        self._proxy.as_ref()
    }

    /// Hosts the agent asked for and the policy doesn't allow.
    pub fn refused_hosts(&self) -> Vec<String> {
        self._proxy
            .as_ref()
            .map(|p| p.refused())
            .unwrap_or_default()
    }

    /// Signs on the run what this node enforces, how it stands, and its
    /// working copy (but not where that is).
    pub fn announce(
        &self,
        c: &crate::Client,
        run: &serde_json::Value,
        space: &str,
        state: &str,
        worktree: Option<blastfurnace_proto::RunWorktree>,
    ) {
        let run_id = run["id"].as_str().unwrap_or("");
        let op = blastfurnace_proto::Op::RunSandbox {
            run: run_id.into(),
            sandbox: sandbox_id(run_id),
            name: match self.enforced.isolation.backend.as_str() {
                SCION => "Scion".into(),
                b => format!("This node ({b})"),
            },
            local: true,
            state: state.into(),
            ends_at: None,
            skills: vec![],
            left: None,
            enforced: Some(self.enforced.clone()),
            worktree: worktree.filter(|_| crate::worktree::told(c)),
        };
        if let Err(e) = c.submit_now(space, op) {
            eprintln!("blastfurnace worker: couldn't say how run {run_id} is isolated: {e:#}");
        }
    }
}

#[cfg(test)]
mod security_tests;
#[cfg(test)]
mod tests;
