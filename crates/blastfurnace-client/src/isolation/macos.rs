// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! macOS: `sandbox-exec` with a profile made for each run (level
//! `process`), and a dedicated account an admin made once (level
//! `account`).
//!
//! The profile denies reading the home folder, other users' folders,
//! external volumes, per-user temporary folders and keychains, except the
//! run's checkout, its own home and the agent's own program; denies every
//! write except those; denies the keychain service and the pasteboard;
//! denies signals to processes outside the sandbox; and holds the network
//! to nothing, to the local host filter only, or leaves it open (Unix
//! sockets closed except name lookup).

use super::*;
use std::fmt::Write as _;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

pub struct SandboxExec;

impl Backend for SandboxExec {
    fn level(&self) -> Level {
        Level::Process
    }
    fn name(&self) -> &'static str {
        "sandbox-exec"
    }
    fn offer(&self) -> Offer {
        let (ready, reason) = if !cfg!(target_os = "macos") {
            (false, Some(format!("{OTHER_OS}: sandbox-exec is macOS's")))
        } else if !Path::new(SANDBOX_EXEC).exists() {
            (false, Some("this Mac has no /usr/bin/sandbox-exec".into()))
        } else {
            (true, None)
        };
        Offer {
            level: Level::Process,
            backend: "sandbox-exec".into(),
            ready,
            reason,
            gaps: offer_gaps("sandbox-exec"),
        }
    }
    fn can_be_offline(&self) -> bool {
        true
    }
    fn can_hold_to_proxy(&self) -> bool {
        true
    }
    fn prepare(&self, plan: &Plan, scratch: &Path, proxy: Option<u16>) -> Result<Prepared> {
        // Only a run held to the host filter needs localhost opened: with
        // the network open it is already, and with none it stays shut.
        let open_loopback = plan.loopback && proxy.is_some();
        let taken = match open_loopback {
            true => taken()?,
            false => vec![],
        };
        let text = profile(plan, proxy, &taken)?;
        let file = scratch.join("profile.sb");
        std::fs::write(&file, text)?;
        let network = plan.policy.network_or_default();
        let mut enforced = Enforced::expected(Level::Process, "sandbox-exec", &plan.policy);
        // Without the host filter nothing connects.
        if proxy.is_none() && network != Network::Named(NetworkKind::Open) {
            enforced.network = "none".into();
        }
        if open_loopback {
            enforced.gaps.push(Gap::because(
                "network: this Mac's own services started during the run are reachable",
                "the agent talks to a helper of its own on localhost (loopback in acp.json)",
            ));
        }
        if !plan.extra_read.is_empty() {
            let l: Vec<String> = plan.extra_read.iter().map(|d| tilde(d)).collect();
            enforced.gaps.push(Gap::because(
                format!("files: readable outside the checkout: {}", l.join(", ")),
                "the agent's own program, and folders the node's owner named",
            ));
        }
        let mut prefix = vec![];
        // macOS can't hold a process to some cores, but it can to an
        // amount of CPU time: that many cores for the run's minutes.
        if let Some(secs) = cpu_seconds(&plan.policy) {
            prefix.extend(cpu_time_prefix(secs));
            enforced.gaps.push(Gap::because(
                format!(
                    "cpus: not held to cores; CPU time is capped at {} minutes",
                    secs / 60
                ),
                "macOS has no way to keep a process to some cores",
            ));
        }
        prefix.extend([SANDBOX_EXEC.into(), "-f".into(), file.display().to_string()]);
        Ok(Prepared {
            prefix,
            enforced,
            files: vec![file],
        })
    }
}

/// CPU seconds a run may use: its cores times its minutes, when both
/// are set.
pub fn cpu_seconds(p: &Policy) -> Option<i64> {
    Some(p.cpus?.max(1) * p.max_minutes?.max(1) * 60)
}

/// A shell in front that sets the CPU time limit (`ulimit -t`), which every
/// process the run starts inherits, then runs the rest.
pub fn cpu_time_prefix(secs: i64) -> Vec<String> {
    vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("ulimit -t {secs} && exec \"$0\" \"$@\""),
    ]
}

/// A string in a profile.
fn q(p: &Path) -> String {
    let s = p.display().to_string();
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A path inside a profile's `#"…"` regular expression.
fn regex_quote(p: &Path) -> String {
    let mut o = String::new();
    for c in p.display().to_string().chars() {
        match c {
            // A quote would end the literal: any one character instead.
            '"' => o.push('.'),
            c if c.is_alphanumeric() || matches!(c, '/' | '_' | '-' | ' ') || !c.is_ascii() => {
                o.push(c)
            }
            c => {
                o.push('\\');
                o.push(c);
            }
        }
    }
    o
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Where the ports start that macOS gives a listener that asks for any.
const EPHEMERAL: u16 = 49152;

/// The ports from [`EPHEMERAL`] up that something on this Mac has, whoever
/// runs it, at any of its addresses, in order: the ones that can't be bound.
/// `netstat` says nothing, and no error, when a program Apple hasn't signed
/// starts it (macOS 27), and `lsof` leaves out other accounts'.
pub(crate) fn taken() -> Result<Vec<u16>> {
    use socket2::{Domain, Socket, Type};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let free = |p: u16| -> std::io::Result<()> {
        let s = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, p)).into())?;
        let s = Socket::new(Domain::IPV6, Type::STREAM, None)?;
        s.set_only_v6(true)?;
        s.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, p)).into())
    };
    let l: Vec<u16> = (EPHEMERAL..=u16::MAX)
        .filter(|p| free(*p).is_err())
        .collect();
    anyhow::ensure!(
        l.len() < usize::from(u16::MAX - EPHEMERAL),
        "couldn't find a free port on localhost for the agent's helper"
    );
    Ok(l)
}

/// The run's profile. `taken` are the ports of localhost it may not reach
/// when its agent has loopback opened, in order.
pub fn profile(plan: &Plan, proxy: Option<u16>, taken: &[u16]) -> Result<String> {
    let checkout = real(&plan.checkout);
    let home = real(&plan.home);
    let user_home = std::env::var_os("HOME").map(|h| real(Path::new(&h)));
    let mut deny_read: Vec<PathBuf> = vec![
        "/Users".into(),
        "/Volumes".into(),
        "/private/var/folders".into(),
        "/Library/Keychains".into(),
        "/private/var/root".into(),
    ];
    if let Some(h) = &user_home {
        deny_read.push(h.clone());
    }
    let mut read = super::under(&checkout, &plan.policy.read_paths());
    read.push(home.clone());
    read.extend(plan.extra_read.iter().map(|p| real(p)));
    let mut write = super::under(&checkout, &plan.policy.write_paths());
    write.push(home.clone());
    let mut s = String::new();
    s.push_str("(version 1)\n(allow default)\n");
    s.push_str("; Reading: nothing in home folders, volumes or keychains...\n(deny file-read-data");
    for p in &deny_read {
        write!(s, "\n  (subpath {})", q(p))?;
    }
    s.push_str(")\n; ...but the run's own folders.\n(allow file-read-data");
    for p in &read {
        write!(s, "\n  (subpath {})", q(p))?;
    }
    // A single file named to read: its folder may be opened (Docker Agent
    // opens a team file's folder first), which shows the names in it but
    // not what the other files hold.
    let mut folders: Vec<PathBuf> = read
        .iter()
        .filter(|p| p.is_file())
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    folders.sort();
    folders.dedup();
    for p in &folders {
        write!(s, "\n  (literal {})", q(p))?;
    }
    s.push_str(")\n; Writing: only the run's folders.\n(deny file-write*)\n(allow file-write*");
    for p in &write {
        write!(s, "\n  (subpath {})", q(p))?;
    }
    s.push_str(
        "\n  (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\")\n  (regex #\"^/dev/tty\") (regex #\"^/dev/fd/\"))\n",
    );
    if let Some(dot) = super::git_dir(&checkout) {
        // Not the folder itself either: it could be moved away and another
        // put in its place.
        write!(
            s,
            "; Nor what Git runs commands from.\n(deny file-write*\n  (literal {})",
            q(&dot)
        )?;
        for p in super::GIT_KEPT {
            write!(s, "\n  (subpath {})", q(&dot.join(p)))?;
        }
        s.push_str(")\n");
    }
    s.push_str(
        "; No keychain, no pasteboard, no signals outside.\n(deny mach-lookup\n  (global-name \"com.apple.SecurityServer\")\n  (global-name \"com.apple.securityd.xpc\")\n  (global-name \"com.apple.security.agent\")\n  (global-name \"com.apple.pasteboard.1\"))\n(deny signal (target others))\n",
    );
    s.push_str(
        "; Nothing that asks a program outside to do it: opening files and apps, Apple events, jobs.\n(deny lsopen)\n(deny appleevent-send)\n(deny job-creation)\n",
    );
    if let Some(git) = super::git_own(&checkout) {
        // Submodules' and worktrees' own hooks and configuration too.
        let base = regex_quote(&git);
        write!(
            s,
            "; Not git's hooks and configuration, which run programs for whoever uses git here next.\n(deny file-write*\n  (literal {})\n  (regex #\"^{base}/(.*/)?(hooks|hooks/.*|config|config\\.worktree|commondir|gitdir)$\"))\n",
            q(&git)
        )?;
    }
    let network = plan.policy.network_or_default();
    match (&network, proxy) {
        (Network::Named(NetworkKind::Open), _) => s.push_str(
            "; Network open, but no Unix sockets but name lookup.\n(deny network-outbound (remote unix-socket))\n(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
        ),
        (n, Some(port)) if !n.is_none() => {
            write!(
                s,
                "; Network: only the host filter.\n(deny network*)\n"
            )?;
            if plan.loopback {
                s.push_str("; ...and the agent's own helper on localhost, not what listened before.\n(allow network-bind (local tcp \"localhost:*\"))\n(allow network-inbound (local tcp \"localhost:*\"))\n");
                // Each port by itself: next to a rule for "localhost:*",
                // sandbox-exec misses about half of the rules for single
                // ports, so "all but these" can't be said that way. A port
                // the system picks for a listener is one of these.
                let free: Vec<u16> = (EPHEMERAL..=u16::MAX)
                    .filter(|p| taken.binary_search(p).is_err())
                    .collect();
                // It takes no more than a few thousand in one rule.
                for some in free.chunks(200) {
                    s.push_str("(allow network-outbound");
                    for p in some {
                        write!(s, " (remote tcp \"localhost:{p}\")")?;
                    }
                    s.push_str(")\n");
                }
            }
            // Last, so nothing above closes it.
            writeln!(
                s,
                "(allow network-outbound (remote tcp \"localhost:{port}\"))"
            )?;
        }
        _ => s.push_str("; No network.\n(deny network*)\n"),
    }
    Ok(s)
}

/// A dedicated account for agents, made once by an admin (see RUNNING.md),
/// used through `sudo -n -u`. Found, never made.
pub struct Account {
    pub name: String,
    /// The group this account and the node's share, which owns each run's
    /// folders.
    pub group: String,
}

impl Account {
    /// The account named by `BLASTFURNACE_AGENT_ACCOUNT`, or
    /// `blastfurnace-agent`.
    pub fn from_env() -> Self {
        let ok = |n: &String| {
            !n.is_empty()
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        Self {
            name: std::env::var("BLASTFURNACE_AGENT_ACCOUNT")
                .ok()
                .filter(ok)
                .unwrap_or_else(|| "blastfurnace-agent".into()),
            group: std::env::var("BLASTFURNACE_AGENT_GROUP")
                .ok()
                .filter(ok)
                .unwrap_or_else(|| "blastfurnace".into()),
        }
    }

    /// The node's own account is in the shared group.
    fn in_group(&self) -> bool {
        Command::new("/usr/bin/id")
            .arg("-Gn")
            .output()
            .is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .any(|g| g == self.group)
            })
    }

    fn exists(&self) -> bool {
        Command::new("/usr/bin/id")
            .arg("-u")
            .arg(&self.name)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// `sudo` lets this account run commands as it without a password and
    /// keeping the environment it's given.
    fn sudo_works(&self) -> bool {
        Command::new("/usr/bin/sudo")
            .args(["-n", "-E", "-u", &self.name, "--", "/usr/bin/true"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

impl Backend for Account {
    fn level(&self) -> Level {
        Level::Account
    }
    fn name(&self) -> &'static str {
        "account"
    }
    fn offer(&self) -> Offer {
        let (ready, reason) = if !cfg!(target_os = "macos") {
            (false, Some(format!("{OTHER_OS}: built for macOS")))
        } else if !self.exists() {
            (
                false,
                Some(format!(
                    "no account {} on this Mac; an admin makes it once (RUNNING.md, Isolation)",
                    self.name
                )),
            )
        } else if !self.in_group() {
            (
                false,
                Some(format!(
                    "this account isn't in the group {} that it shares with {}; see RUNNING.md, Isolation",
                    self.group, self.name
                )),
            )
        } else if !self.sudo_works() {
            (
                false,
                Some(format!(
                    "sudo won't run commands as {} without a password; see RUNNING.md, Isolation",
                    self.name
                )),
            )
        } else {
            (true, None)
        };
        Offer {
            level: Level::Account,
            backend: "account".into(),
            ready,
            reason,
            gaps: offer_gaps("account"),
        }
    }
    fn can_be_offline(&self) -> bool {
        false
    }
    fn can_hold_to_proxy(&self) -> bool {
        false
    }
    fn prepare(&self, plan: &Plan, _scratch: &Path, _proxy: Option<u16>) -> Result<Prepared> {
        // The checkout and the run's home belong to the agents' group,
        // which this account and the node's are both in (RUNNING.md).
        share_with_group(&plan.checkout, &self.group)?;
        share_with_group(&plan.home, &self.group)?;
        Ok(Prepared {
            prefix: vec![
                "/usr/bin/sudo".into(),
                "-n".into(),
                "-E".into(),
                "-u".into(),
                self.name.clone(),
                "--".into(),
            ],
            enforced: Enforced::expected(Level::Account, "account", &plan.policy),
            files: vec![],
        })
    }
}

/// Gives `dir` and what's in it to `group`, readable and writable by it
/// and no one else but the owner.
fn share_with_group(dir: &Path, group: &str) -> Result<()> {
    let ok = Command::new("/usr/bin/chgrp")
        .arg("-R")
        .arg(group)
        .arg(dir)
        .status()?
        .success()
        && Command::new("/bin/chmod")
            .args(["-R", "g+rwX,o-rwx"])
            .arg(dir)
            .status()?
            .success();
    anyhow::ensure!(ok, "couldn't share the run's folder with the group {group}");
    Ok(())
}
