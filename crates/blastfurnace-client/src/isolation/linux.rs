// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Linux: bubblewrap (unprivileged namespaces) with a seccomp filter
//! (level `container`). NOT YET TRIED ON A REAL MACHINE: the arguments and
//! the filter are made and checked by unit tests (the filter by running it
//! in a small BPF interpreter), and every run says so in its gaps.
//!
//! The run sees a read-only system (`/usr`, `/etc` essentials), fresh
//! `/proc`, `/dev` and `/tmp`, its checkout (writable where the policy
//! says) and its own home; no home folder, no other users, no host
//! processes. `network: "none"` unshares the network. Processes and
//! memory per process are capped with `prlimit` when it's there.

use super::*;

pub const BWRAP: &str = "bwrap";

pub struct Bubblewrap;

/// Says what to do: a Linux node without it refuses runs.
pub const NO_BWRAP: &str = "bubblewrap isn't installed on this node. Install it (apt install bubblewrap, or dnf install bubblewrap) and restart the worker, or a server admin allows a weaker level (isolation_set allow_none=true minimum=none)";

impl Backend for Bubblewrap {
    fn level(&self) -> Level {
        Level::Container
    }
    fn name(&self) -> &'static str {
        "bubblewrap"
    }
    fn offer(&self) -> Offer {
        let (ready, reason) = if !cfg!(target_os = "linux") {
            (false, Some(format!("{OTHER_OS}: bubblewrap is Linux's")))
        } else if seccomp::ARCH.is_none() {
            (
                false,
                Some("no seccomp filter for this processor yet".into()),
            )
        } else if on_path(BWRAP).is_none() {
            (false, Some(NO_BWRAP.into()))
        } else {
            (true, None)
        };
        Offer {
            level: Level::Container,
            backend: "bubblewrap".into(),
            ready,
            reason,
            gaps: offer_gaps("bubblewrap"),
        }
    }
    fn can_be_offline(&self) -> bool {
        true
    }
    fn can_hold_to_proxy(&self) -> bool {
        // A new network namespace can't reach the host's 127.0.0.1, and
        // sharing it lets the agent connect anywhere.
        false
    }
    fn prepare(&self, plan: &Plan, scratch: &Path, _proxy: Option<u16>) -> Result<Prepared> {
        let filter = scratch.join("seccomp.bpf");
        std::fs::write(
            &filter,
            seccomp::program().context("no seccomp filter for this processor")?,
        )?;
        let offline = plan.policy.network_or_default().is_none();
        let mut prefix = vec![];
        // Cores first (taskset), then the per-process caps (prlimit).
        let cores = plan
            .policy
            .cpus
            .and_then(|n| on_path("taskset").map(|t| (t, n)));
        if let Some((t, n)) = &cores {
            prefix.extend(taskset(*n, available_cores()).into_iter().skip(1));
            prefix.insert(0, t.display().to_string());
        }
        let limiter = on_path("prlimit");
        let has_prlimit = limiter.is_some();
        if let Some(p) = &limiter {
            let mut v = prlimit(&plan.policy);
            v[0] = p.display().to_string();
            prefix.extend(v);
        }
        if let Some(git) = super::git_own(&plan.checkout).filter(|g| g.is_dir()) {
            // There to be bound read-only (see `args`).
            let _ = std::fs::create_dir(git.join("hooks"));
        }
        // bwrap reads the filter from descriptor 3, opened by a shell.
        prefix.extend([
            "/bin/sh".to_string(),
            "-c".into(),
            format!(
                "exec \"$0\" \"$@\" 3< {}",
                shell_quote(&filter.display().to_string())
            ),
            on_path(BWRAP)
                .context("bubblewrap isn't installed")?
                .display()
                .to_string(),
        ]);
        prefix.extend(args(plan, offline));
        let mut enforced = Enforced::expected(Level::Container, "bubblewrap", &plan.policy);
        if plan.policy.cpus.is_some() && cores.is_none() {
            enforced.limits.cpus = None;
            enforced.gaps.push(Gap::because(
                "cpus: not capped",
                "taskset isn't installed on this node (util-linux)",
            ));
        }
        if !has_prlimit {
            enforced.limits.memory_gb = None;
            enforced.limits.processes = None;
            enforced.gaps.push(Gap::because(
                "memory, processes: not capped",
                "prlimit isn't installed on this node (util-linux)",
            ));
        } else if plan.policy.disk_gb.is_some() {
            enforced.gaps.push(Gap::because(
                "disk: only the size of each file is capped, not the total",
                "bubblewrap has no disk quota",
            ));
        }
        if !plan.extra_read.is_empty() {
            let l: Vec<String> = plan.extra_read.iter().map(|d| tilde(d)).collect();
            enforced.gaps.push(Gap::because(
                format!("files: readable outside the checkout: {}", l.join(", ")),
                "the agent's own program, and folders the node's owner named",
            ));
        }
        Ok(Prepared {
            prefix,
            enforced,
            files: vec![filter],
        })
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The cores this machine has.
fn available_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// `taskset` in front: the run may use only its first `n` cores (of the
/// `have` this machine has).
pub fn taskset(n: i64, have: usize) -> Vec<String> {
    let n = (n.max(1) as usize).min(have.max(1));
    vec!["taskset".into(), "-c".into(), format!("0-{}", n - 1)]
}

/// `prlimit` in front, for the policy's caps. With `cpus` and
/// `max_minutes`, CPU time is capped too: that many cores for that long,
/// so a run can't spin past its share however its time is spent.
pub fn prlimit(p: &Policy) -> Vec<String> {
    let mut v = vec!["prlimit".to_string()];
    if let (Some(c), Some(m)) = (p.cpus, p.max_minutes) {
        v.push(format!("--cpu={}", c.max(1) * m.max(1) * 60));
    }
    if let Some(n) = p.processes {
        v.push(format!("--nproc={n}"));
    }
    if let Some(g) = p.memory_gb {
        v.push(format!("--as={}", g * 1024 * 1024 * 1024));
    }
    if let Some(d) = p.disk_gb {
        v.push(format!("--fsize={}", d * 1024 * 1024 * 1024));
    }
    v.push("--".into());
    v
}

/// bubblewrap's arguments, up to the agent's command.
pub fn args(plan: &Plan, offline: bool) -> Vec<String> {
    let mut a: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/sbin",
        "/sbin",
        "--symlink",
        "usr/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--ro-bind-try",
        "/etc/ssl",
        "/etc/ssl",
        "--ro-bind-try",
        "/etc/ca-certificates",
        "/etc/ca-certificates",
        "--ro-bind-try",
        "/etc/resolv.conf",
        "/etc/resolv.conf",
        "--ro-bind-try",
        "/etc/hosts",
        "/etc/hosts",
        "--ro-bind-try",
        "/etc/alternatives",
        "/etc/alternatives",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if offline {
        a.push("--unshare-net".into());
    }
    let co = plan.checkout.display().to_string();
    // The checkout read-only where the policy lets it be read, writable
    // where it lets it be written (later binds win).
    for r in super::under(&plan.checkout, &plan.policy.read_paths()) {
        let r = r.display().to_string();
        a.extend(["--ro-bind-try".into(), r.clone(), r]);
    }
    for w in super::under(&plan.checkout, &plan.policy.write_paths()) {
        let w = w.display().to_string();
        a.extend(["--bind-try".into(), w.clone(), w]);
    }
    if let Some(git) = super::git_own(&plan.checkout) {
        // Not what Git runs commands from. Only what is there can be bound:
        // for the rest see `worktree::Copy::finish`. A `.git` file points
        // elsewhere.
        let own = match git.is_dir() {
            true => super::GIT_KEPT.iter().map(|p| git.join(p)).collect(),
            false => vec![git],
        };
        for g in own {
            let g = g.display().to_string();
            a.extend(["--ro-bind-try".into(), g.clone(), g]);
        }
    }
    for d in &plan.extra_read {
        let d = d.display().to_string();
        a.extend(["--ro-bind-try".into(), d.clone(), d]);
    }
    let home = plan.home.display().to_string();
    a.extend([
        "--bind".into(),
        home.clone(),
        home,
        "--chdir".into(),
        co,
        "--seccomp".into(),
        "3".into(),
        "--".into(),
    ]);
    a
}

/// A seccomp filter (classic BPF, as `bwrap --seccomp` takes it) that
/// refuses, with EPERM, the calls a run never needs and that reach past
/// it: debugging other processes, mounting, kernel modules and keys,
/// namespaces, BPF, perf, `userfaultfd`, reading other processes' memory,
/// rebooting. Any other processor kind is killed.
pub mod seccomp {
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JGE_K: u16 = 0x35;
    const RET_K: u16 = 0x06;
    pub const RET_ALLOW: u32 = 0x7fff_0000;
    pub const RET_EPERM: u32 = 0x0005_0001;
    pub const RET_KILL: u32 = 0x8000_0000;
    pub const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
    pub const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;

    /// x86-64 numbers of the refused calls.
    pub const DENY_X86_64: &[u32] = &[
        101, // ptrace
        165, // mount
        166, // umount2
        155, // pivot_root
        167, // swapon
        168, // swapoff
        169, // reboot
        170, // sethostname
        171, // setdomainname
        175, // init_module
        176, // delete_module
        246, // kexec_load
        320, // kexec_file_load
        248, // add_key
        249, // request_key
        250, // keyctl
        272, // unshare
        308, // setns
        313, // finit_module
        321, // bpf
        298, // perf_event_open
        323, // userfaultfd
        304, // open_by_handle_at
        310, // process_vm_readv
        311, // process_vm_writev
        135, // personality
        163, // acct
        172, // iopl
        173, // ioperm
        428, // open_tree
        429, // move_mount
        430, // fsopen
        431, // fsconfig
        432, // fsmount
        433, // fspick
    ];

    /// aarch64 numbers of the same calls (it has no iopl or ioperm).
    pub const DENY_AARCH64: &[u32] = &[
        117, // ptrace
        40,  // mount
        39,  // umount2
        41,  // pivot_root
        224, // swapon
        225, // swapoff
        142, // reboot
        161, // sethostname
        162, // setdomainname
        105, // init_module
        106, // delete_module
        104, // kexec_load
        294, // kexec_file_load
        217, // add_key
        218, // request_key
        219, // keyctl
        97,  // unshare
        268, // setns
        273, // finit_module
        280, // bpf
        241, // perf_event_open
        282, // userfaultfd
        265, // open_by_handle_at
        270, // process_vm_readv
        271, // process_vm_writev
        92,  // personality
        89,  // acct
        428, // open_tree
        429, // move_mount
        430, // fsopen
        431, // fsconfig
        432, // fsmount
        433, // fspick
    ];

    /// This machine's processor, when there's a filter for it.
    pub const ARCH: Option<u32> = if cfg!(target_arch = "x86_64") {
        Some(AUDIT_ARCH_X86_64)
    } else if cfg!(target_arch = "aarch64") {
        Some(AUDIT_ARCH_AARCH64)
    } else {
        None
    };

    fn ins(code: u16, jt: u8, jf: u8, k: u32) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[0..2].copy_from_slice(&code.to_le_bytes());
        b[2] = jt;
        b[3] = jf;
        b[4..8].copy_from_slice(&k.to_le_bytes());
        b
    }

    /// The filter for `arch`, as bytes.
    pub fn for_arch(arch: u32) -> Option<Vec<u8>> {
        let deny = match arch {
            AUDIT_ARCH_X86_64 => DENY_X86_64,
            AUDIT_ARCH_AARCH64 => DENY_AARCH64,
            _ => return None,
        };
        let mut p: Vec<[u8; 8]> = vec![
            ins(LD_W_ABS, 0, 0, 4), // arch
            ins(JEQ_K, 1, 0, arch),
            ins(RET_K, 0, 0, RET_KILL),
            ins(LD_W_ABS, 0, 0, 0), // nr
        ];
        // Index of the EPERM return: after the checks and the ALLOW.
        let x32 = arch == AUDIT_ARCH_X86_64;
        let checks = deny.len() + usize::from(x32);
        let eperm = p.len() + checks + 1;
        if x32 {
            // x32 calls (nr >= 0x40000000) are refused.
            let at = p.len();
            p.push(ins(JGE_K, (eperm - at - 1) as u8, 0, 0x4000_0000));
        }
        for nr in deny {
            let at = p.len();
            p.push(ins(JEQ_K, (eperm - at - 1) as u8, 0, *nr));
        }
        p.push(ins(RET_K, 0, 0, RET_ALLOW));
        p.push(ins(RET_K, 0, 0, RET_EPERM));
        debug_assert_eq!(p.len(), eperm + 1);
        Some(p.concat())
    }

    /// The filter for this machine.
    pub fn program() -> Option<Vec<u8>> {
        for_arch(ARCH?)
    }

    /// Runs `prog` for one call, as the kernel would: for tests.
    pub fn run(prog: &[u8], arch: u32, nr: u32) -> u32 {
        let mut a: u32 = 0;
        let mut pc = 0usize;
        loop {
            let i = &prog[pc * 8..pc * 8 + 8];
            let code = u16::from_le_bytes([i[0], i[1]]);
            let (jt, jf) = (i[2] as usize, i[3] as usize);
            let k = u32::from_le_bytes([i[4], i[5], i[6], i[7]]);
            pc += 1;
            match code {
                LD_W_ABS => a = if k == 4 { arch } else { nr },
                JEQ_K => pc += if a == k { jt } else { jf },
                JGE_K => pc += if a >= k { jt } else { jf },
                RET_K => return k,
                _ => panic!("unknown instruction {code:#x}"),
            }
        }
    }
}
