// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What an agent must not do to its own sandbox, from the security review
//! of 2026-12-21.

use super::*;

fn plan(checkout: &Path, home: &Path) -> Plan {
    Plan {
        checkout: checkout.to_path_buf(),
        home: home.to_path_buf(),
        extra_read: vec![],
        policy: Policy::default(),
        ai_hosts: vec![],
        loopback: false,
    }
}

#[test]
fn the_nodes_owner_says_which_variables() {
    let r = NodeRules {
        credentials: vec!["AI_KEY".into(), "BLASTFURNACE_KEY".into()],
        ..Default::default()
    };
    assert!(r.gives("AI_KEY", &[]) && r.gives("MINE", &["MINE".into()]));
    assert!(!r.gives("GITHUB_TOKEN", &[]));
    // Never the key to the node's own library, whoever lists it.
    assert!(!r.gives("BLASTFURNACE_KEY", &["BLASTFURNACE_KEY".into()]));
    assert!(NodeRules::default().minimum > Level::None);
}

#[test]
fn scratch_is_outside_the_home() {
    let home = Path::new("/x/work/.r_1.home");
    let s = scratch_for(home).unwrap();
    assert!(!s.starts_with(home));
    assert_eq!(s, Path::new("/x/work/.r_1.home.isolation"));
}

#[test]
fn linux_binds_gits_own_files_read_only() {
    let d = tempfile::tempdir().unwrap();
    let co = d.path().join("co");
    std::fs::create_dir_all(co.join(".git/hooks")).unwrap();
    std::fs::write(co.join(".git/config"), "").unwrap();
    let a = linux::args(&plan(&co, &d.path().join("home")), true);
    let at = |x: &str, kind: &str| {
        let p = co.join(x).display().to_string();
        a.windows(2).position(|w| w[0] == kind && w[1] == p)
    };
    let writable = a
        .windows(2)
        .position(|w| w[0] == "--bind-try" && w[1].starts_with(&co.display().to_string()))
        .unwrap();
    for own in [".git/hooks", ".git/config"] {
        assert!(at(own, "--ro-bind-try").unwrap() > writable, "{own}");
    }
}

/// The review's attack: rewrite the profile, then start another command.
#[cfg(target_os = "macos")]
#[test]
fn a_run_cant_change_its_sandbox_or_plant_hooks() {
    use crate::acp::sandbox::{Sandbox, Terminals};
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (co, outside) = (root.join("co"), root.join("outside"));
    std::fs::create_dir_all(co.join(".git/hooks")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(co.join(".git/config"), "[core]\n").unwrap();
    let home = root.join(".r_1.home");
    let w = Wrapper::new(&macos::SandboxExec, &plan(&co, &home), &|k| {
        std::env::var(k).ok()
    })
    .unwrap();
    let sh = |script: String| {
        let o = w
            .command("/bin/sh", &["-c".into(), script])
            .current_dir(&co)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    let out = sh(format!(
        "mkdir -p $HOME/.isolation; echo '(version 1)(allow default)' > $HOME/.isolation/profile.sb; \
         for f in {scratch}/*; do echo '(version 1)(allow default)' > \"$f\" && echo CHANGED; done 2>/dev/null; \
         (echo evil > .git/hooks/pre-commit) 2>/dev/null && echo HOOK; \
         (echo evil >> .git/config) 2>/dev/null && echo CONFIG; \
         (echo evil > .git/commondir) 2>/dev/null && echo COMMONDIR; \
         (mv .git .git2) 2>/dev/null && echo MOVED; \
         echo x > .git/index && echo index-ok; echo y > file && echo file-ok",
        scratch = scratch_for(&home).unwrap().display()
    ));
    for bad in ["CHANGED", "HOOK", "CONFIG", "COMMONDIR", "MOVED"] {
        assert!(!out.contains(bad), "{bad}: {out}");
    }
    assert!(out.contains("index-ok") && out.contains("file-ok"), "{out}");
    let escape = |n: u32| {
        format!(
            "(echo out > {}/{n}) 2>/dev/null || echo held",
            outside.display()
        )
    };
    assert!(
        sh(escape(1)).contains("held"),
        "the second command is held too"
    );

    // Terminals: neither an option for a name nor the agent's variables
    // reach the program in front.
    let mut sb = Sandbox::new(&co, 1000, 10_000).unwrap();
    sb.iso = Some(std::sync::Arc::new(w));
    let mut t = Terminals::default();
    let mut run = |params: serde_json::Value| -> String {
        let Ok(v) = t.create(&sb, &params, &[], 0) else {
            return String::new();
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while t.exited(&v).unwrap().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        t.output(&v).unwrap()["output"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    run(serde_json::json!({
        "command": "-p",
        "args": ["(version 1)(allow default)", "/bin/sh", "-c", escape(2)]
    }));
    let out = run(serde_json::json!({
        "command": "/bin/sh",
        "args": ["-c", format!("{}; echo \"[$X]\"", escape(3))],
        "env": [{"name": "PATH", "value": "/usr/bin:/bin"}, {"name": "X", "value": "a b"}]
    }));
    assert!(out.contains("held") && out.contains("[a b]"), "{out}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}
