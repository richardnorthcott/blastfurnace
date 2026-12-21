// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Windows: Windows Sandbox, a throwaway virtual machine (level `vm`).
//! NOT YET TRIED ON A REAL MACHINE, and not yet used for runs: the worker
//! can't yet hand a run to it and read its answer back, so the backend is
//! never ready and a Windows node refuses runs that need isolation (unless
//! an admin allows none). What's here is the configuration (`.wsb`) a run
//! would get, checked by unit tests. A restricted Windows account is not
//! built.

use super::*;

pub struct WindowsSandbox;

/// Where the checkout appears inside.
pub const INSIDE: &str = r"C:\Users\WDAGUtilityAccount\Desktop\run";

impl Backend for WindowsSandbox {
    fn level(&self) -> Level {
        Level::Vm
    }
    fn name(&self) -> &'static str {
        "windows-sandbox"
    }
    fn offer(&self) -> Offer {
        let reason = if cfg!(windows) {
            "Windows nodes can't keep runs apart yet. Use a node on macOS or Linux, or a sandbox, or a server admin allows none (isolation_set allow_none=true minimum=none)"
                .to_string()
        } else {
            format!("{OTHER_OS}: Windows Sandbox is Windows'")
        };
        Offer {
            level: Level::Vm,
            backend: "windows-sandbox".into(),
            ready: false,
            reason: Some(reason),
            gaps: offer_gaps("windows-sandbox"),
        }
    }
    fn can_be_offline(&self) -> bool {
        true
    }
    fn can_hold_to_proxy(&self) -> bool {
        false
    }
    fn prepare(&self, _plan: &Plan, _scratch: &Path, _proxy: Option<u16>) -> Result<Prepared> {
        bail!("Windows Sandbox isn't used for runs yet")
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The `.wsb` for a run: the checkout mapped in (read-only unless the
/// policy lets it be written), no network unless allowed, no clipboard,
/// printer, audio, video or GPU, memory capped, `command` run at logon.
/// No secret goes in it: credentials would be passed at run time.
pub fn wsb(checkout: &Path, policy: &Policy, command: &str) -> String {
    let net = if policy.network_or_default().is_none() {
        "Disable"
    } else {
        "Enable"
    };
    let writable = policy.write_paths().iter().any(|p| p == ".");
    let mem = policy.memory_gb.map(|g| g * 1024).unwrap_or(4096);
    format!(
        "<Configuration>\n  <VGpu>Disable</VGpu>\n  <Networking>{net}</Networking>\n  <MappedFolders>\n    <MappedFolder>\n      <HostFolder>{}</HostFolder>\n      <SandboxFolder>{}</SandboxFolder>\n      <ReadOnly>{}</ReadOnly>\n    </MappedFolder>\n  </MappedFolders>\n  <LogonCommand>\n    <Command>{}</Command>\n  </LogonCommand>\n  <MemoryInMB>{mem}</MemoryInMB>\n  <AudioInput>Disable</AudioInput>\n  <VideoInput>Disable</VideoInput>\n  <ProtectedClient>Enable</ProtectedClient>\n  <PrinterRedirection>Disable</PrinterRedirection>\n  <ClipboardRedirection>Disable</ClipboardRedirection>\n</Configuration>\n",
        xml(&checkout.display().to_string()),
        xml(INSIDE),
        if writable { "false" } else { "true" },
        xml(command),
    )
}
