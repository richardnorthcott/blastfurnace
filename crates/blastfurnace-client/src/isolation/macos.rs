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

/// What `sandbox-exec` can't do, always said on the run.
const SBX_GAPS: &[&str] = &[
    "sandbox-exec can't cap memory, CPUs or processes; the time limit is the worker's",
    "outside the checkout, whether a file exists, its size and dates can still be read (not its contents)",
    "same kernel and account: a macOS sandbox flaw would reach this node's account",
];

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
            gaps: SBX_GAPS.iter().map(|g| g.to_string()).collect(),
        }
    }
    fn can_be_offline(&self) -> bool {
        true
    }
    fn can_hold_to_proxy(&self) -> bool {
        true
    }
    fn prepare(&self, plan: &Plan, scratch: &Path, proxy: Option<u16>) -> Result<Prepared> {
        let text = profile(plan, proxy)?;
        let file = scratch.join("profile.sb");
        std::fs::write(&file, text)?;
        let network = plan.policy.network_or_default();
        let mut gaps: Vec<String> = SBX_GAPS.iter().map(|g| g.to_string()).collect();
        for d in &plan.extra_read {
            gaps.push(format!(
                "readable outside the checkout: {} (the agent's own program)",
                tilde(d)
            ));
        }
        Ok(Prepared {
            prefix: vec![SANDBOX_EXEC.into(), "-f".into(), file.display().to_string()],
            enforced: enforced(
                Level::Process,
                "sandbox-exec",
                &match (&network, proxy) {
                    (Network::Named(NetworkKind::Open), _) => "open".to_string(),
                    (n, _) if n.is_none() => "none".into(),
                    (n, Some(_)) => n.describe(),
                    (_, None) => "none".into(),
                },
                Files {
                    read: Some(plan.policy.read_paths()),
                    write: Some(plan.policy.write_paths()),
                },
                Limits::default(),
                gaps,
            ),
            files: vec![file],
        })
    }
}

/// A string in a profile.
fn q(p: &Path) -> String {
    let s = p.display().to_string();
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The run's profile.
pub fn profile(plan: &Plan, proxy: Option<u16>) -> Result<String> {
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
    s.push_str(")\n; Writing: only the run's folders.\n(deny file-write*)\n(allow file-write*");
    for p in &write {
        write!(s, "\n  (subpath {})", q(p))?;
    }
    s.push_str(
        "\n  (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\")\n  (regex #\"^/dev/tty\") (regex #\"^/dev/fd/\"))\n",
    );
    s.push_str(
        "; No keychain, no pasteboard, no signals outside.\n(deny mach-lookup\n  (global-name \"com.apple.SecurityServer\")\n  (global-name \"com.apple.securityd.xpc\")\n  (global-name \"com.apple.security.agent\")\n  (global-name \"com.apple.pasteboard.1\"))\n(deny signal (target others))\n",
    );
    let network = plan.policy.network_or_default();
    match (&network, proxy) {
        (Network::Named(NetworkKind::Open), _) => s.push_str(
            "; Network open, but no Unix sockets but name lookup.\n(deny network-outbound (remote unix-socket))\n(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
        ),
        (n, Some(port)) if !n.is_none() => {
            write!(
                s,
                "; Network: only the host filter.\n(deny network*)\n(allow network-outbound (remote tcp \"localhost:{port}\"))\n"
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

const ACCOUNT_GAPS: &[&str] = &[
    "a dedicated account: files other accounts can read (world-readable ones) it can read too",
    "network: open; a separate account doesn't limit the network",
    "no limits on memory, CPUs or processes; the time limit is the worker's",
    "not yet tried on a real machine",
];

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
            gaps: ACCOUNT_GAPS.iter().map(|g| g.to_string()).collect(),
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
            enforced: enforced(
                Level::Account,
                "account",
                "open",
                Files {
                    read: Some(vec![".".into()]),
                    write: Some(vec![".".into()]),
                },
                Limits::default(),
                ACCOUNT_GAPS.iter().map(|g| g.to_string()).collect(),
            ),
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
