// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

use super::*;
use std::io::{Read, Write};

fn policy(v: serde_json::Value) -> Policy {
    serde_json::from_value(v).unwrap()
}

/// A backend that says what it is, for choosing.
struct Fake(Level, bool, bool);

impl Backend for Fake {
    fn level(&self) -> Level {
        self.0
    }
    fn name(&self) -> &'static str {
        "fake"
    }
    fn offer(&self) -> Offer {
        Offer {
            level: self.0,
            backend: "fake".into(),
            ready: self.1,
            reason: (!self.1).then(|| "not here".into()),
            gaps: vec![],
        }
    }
    fn can_be_offline(&self) -> bool {
        self.2
    }
    fn can_hold_to_proxy(&self) -> bool {
        false
    }
    fn prepare(&self, _: &Plan, _: &Path, _: Option<u16>) -> Result<Prepared> {
        unreachable!()
    }
}

#[test]
fn a_node_that_cant_meet_the_minimum_refuses() {
    let all: Vec<Box<dyn Backend>> = vec![
        Box::new(Fake(Level::None, true, false)),
        Box::new(Fake(Level::Process, true, true)),
        Box::new(Fake(Level::Vm, false, true)),
    ];
    let s = Settings::default();
    // The strongest ready one by default.
    assert_eq!(
        choose(&all, &s, &Policy::default()).unwrap().level(),
        Level::Process
    );
    // A minimum above what's ready: refused, saying why.
    let p = policy(serde_json::json!({"isolation_min": "vm"}));
    let e = choose(&all, &s, &p).err().unwrap();
    assert!(
        e.contains("level vm or stronger") && e.contains("not here"),
        "{e}"
    );
    // The server's minimum counts the same.
    let s2 = Settings {
        minimum: Level::Container,
        ..Default::default()
    };
    assert!(choose(&all, &s2, &Policy::default()).is_err());
    // None only when an admin allowed it, and then only if asked for.
    let only_none: Vec<Box<dyn Backend>> = vec![Box::new(Fake(Level::None, true, false))];
    assert!(choose(&only_none, &s, &Policy::default()).is_err());
    let allow = Settings {
        minimum: Level::None,
        allow_none: true,
        default: None,
        ..Default::default()
    };
    assert_eq!(
        choose(&only_none, &allow, &Policy::default())
            .unwrap()
            .level(),
        Level::None
    );
    // network none needs a backend that really cuts it.
    let off = policy(serde_json::json!({"network": "none"}));
    assert!(choose(&only_none, &allow, &off).is_err());
    // A default the node has is used.
    let d = Settings {
        default: Some(Level::None),
        minimum: Level::None,
        allow_none: true,
        ..Default::default()
    };
    assert_eq!(
        choose(&all, &d, &Policy::default()).unwrap().level(),
        Level::None
    );
}

#[test]
fn credentials_only_those_named() {
    let env: std::collections::HashMap<&str, &str> = [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/Users/someone"),
        ("GITHUB_TOKEN", "fake-token-for-tests"),
        ("AWS_SECRET_ACCESS_KEY", "fake-other-for-tests"),
        ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
    ]
    .into_iter()
    .collect();
    let lookup = |k: &str| env.get(k).map(|v| v.to_string());
    let home = Path::new("/tmp/run-home");
    let (e, given) = run_env(&Policy::default(), home, &lookup);
    let names: Vec<&str> = e.iter().map(|(k, _)| k.as_str()).collect();
    assert!(!names.contains(&"GITHUB_TOKEN") && !names.contains(&"AWS_SECRET_ACCESS_KEY"));
    assert!(!names.contains(&"SSH_AUTH_SOCK") && given.is_empty());
    assert!(
        e.contains(&("HOME".into(), "/tmp/run-home".into())),
        "its own home, not the node's"
    );
    let p = policy(serde_json::json!({"credentials": ["GITHUB_TOKEN", "NOT_SET"]}));
    let (e, given) = run_env(&p, home, &lookup);
    assert_eq!(given, vec!["GITHUB_TOKEN".to_string()]);
    assert!(e.iter().any(|(k, _)| k == "GITHUB_TOKEN"));
    assert!(!e
        .iter()
        .any(|(k, _)| k == "AWS_SECRET_ACCESS_KEY" || k == "NOT_SET"));
    // A credential can't overwrite HOME.
    let p = policy(serde_json::json!({"credentials": ["HOME"]}));
    let (e, _) = run_env(&p, home, &lookup);
    assert_eq!(e.iter().filter(|(k, _)| k == "HOME").count(), 1);
}

#[test]
fn proxy_allows_only_named_hosts() {
    let hosts = vec![
        "api.anthropic.com".to_string(),
        "*.example.org".into(),
        "localhost:8080".into(),
    ];
    assert!(proxy::allowed(&hosts, "api.anthropic.com", 443));
    assert!(proxy::allowed(&hosts, "API.Anthropic.com.", 443));
    assert!(!proxy::allowed(&hosts, "api.anthropic.com", 80));
    assert!(!proxy::allowed(&hosts, "evil-api.anthropic.com", 443));
    assert!(proxy::allowed(&hosts, "a.example.org", 443));
    assert!(!proxy::allowed(&hosts, "example.org.evil.net", 443));
    assert!(proxy::allowed(&hosts, "localhost", 8080));
    // A real tunnel to an allowed local port, and a refusal.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let _ = s.write_all(b"hello");
        }
    });
    let px = proxy::Proxy::start(vec![format!("127.0.0.1:{port}")]).unwrap();
    let mut c = std::net::TcpStream::connect(("127.0.0.1", px.port())).unwrap();
    write!(c, "CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).unwrap();
    assert!(
        got.starts_with("HTTP/1.1 200") && got.ends_with("hello"),
        "{got}"
    );
    let mut c = std::net::TcpStream::connect(("127.0.0.1", px.port())).unwrap();
    write!(c, "CONNECT 127.0.0.1:1 HTTP/1.1\r\n\r\n").unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).unwrap();
    assert!(got.starts_with("HTTP/1.1 403"), "{got}");
    let mut c = std::net::TcpStream::connect(("127.0.0.1", px.port())).unwrap();
    write!(c, "GET http://127.0.0.1:{port}/ HTTP/1.1\r\n\r\n").unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).unwrap();
    assert!(got.starts_with("HTTP/1.1 403"), "only tunnels: {got}");
    // Each is remembered once, by name.
    assert_eq!(
        px.refused(),
        ["127.0.0.1:1".to_string(), format!("127.0.0.1:{port}")]
    );
}

#[test]
fn seccomp_filter_refuses_what_it_lists() {
    use linux::seccomp::*;
    for (arch, deny, allowed) in [
        (AUDIT_ARCH_X86_64, DENY_X86_64, [0u32, 1, 2, 59, 60, 231]),
        (AUDIT_ARCH_AARCH64, DENY_AARCH64, [63, 64, 56, 221, 93, 94]),
    ] {
        let prog = for_arch(arch).unwrap();
        assert_eq!(prog.len() % 8, 0);
        for nr in deny {
            assert_eq!(run(&prog, arch, *nr), RET_EPERM, "{nr}");
        }
        for nr in allowed {
            assert_eq!(run(&prog, arch, nr), RET_ALLOW, "{nr}");
        }
        // Another processor kind is killed, not let through.
        assert_eq!(run(&prog, 0x4000_0003, 101), RET_KILL);
    }
    let x = for_arch(AUDIT_ARCH_X86_64).unwrap();
    assert_eq!(
        run(&x, AUDIT_ARCH_X86_64, 0x4000_0000),
        RET_EPERM,
        "x32 calls refused"
    );
    assert!(for_arch(0x1234).is_none());
}

fn plan(checkout: &Path, home: &Path, p: Policy) -> Plan {
    Plan {
        checkout: checkout.to_path_buf(),
        home: home.to_path_buf(),
        policy: p,
        ai_hosts: vec!["api.anthropic.com".into()],
        extra_read: vec![],
        loopback: false,
    }
}

#[test]
fn bubblewrap_arguments() {
    let pl = plan(
        Path::new("/srv/work/run1"),
        Path::new("/srv/work/run1-home"),
        policy(
            serde_json::json!({"files": {"read": ["."], "write": ["src"]}, "processes": 64, "memory_gb": 2}),
        ),
    );
    let a = linux::args(&pl, true);
    let s = a.join(" ");
    assert!(s.contains("--unshare-net"));
    assert!(s.contains("--ro-bind-try /srv/work/run1 /srv/work/run1"));
    assert!(s.contains("--bind-try /srv/work/run1/src /srv/work/run1/src"));
    assert!(s.contains("--bind /srv/work/run1-home /srv/work/run1-home"));
    assert!(s.contains("--seccomp 3") && s.ends_with("--"));
    assert!(!s.contains("/home") && !s.contains("/root") && !s.contains("--bind / "));
    assert!(
        s.contains("--cap-drop ALL")
            && s.contains("--die-with-parent")
            && s.contains("--unshare-pid")
    );
    // The ro bind of the checkout comes before the writable one, so it wins.
    let ro = a.iter().position(|x| x == "/srv/work/run1").unwrap();
    let rw = a.iter().position(|x| x == "/srv/work/run1/src").unwrap();
    assert!(ro < rw);
    assert!(!linux::args(&pl, false).contains(&"--unshare-net".to_string()));
    let lim = linux::prlimit(&pl.policy).join(" ");
    assert_eq!(lim, "prlimit --nproc=64 --as=2147483648 --");
    let mut cpu = pl.policy.clone();
    cpu.cpus = Some(2);
    cpu.max_minutes = Some(10);
    assert!(linux::prlimit(&cpu)
        .join(" ")
        .starts_with("prlimit --cpu=1200 "));
    assert_eq!(linux::taskset(2, 8).join(" "), "taskset -c 0-1");
    // Never more cores than the machine has, never none.
    assert_eq!(linux::taskset(64, 4).join(" "), "taskset -c 0-3");
    assert_eq!(linux::taskset(0, 4).join(" "), "taskset -c 0-0");
}

#[test]
fn bubblewrap_keeps_what_git_runs_commands_from_read_only() {
    let root = tempfile::tempdir().unwrap();
    let hooks = root.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let pl = plan(
        root.path(),
        Path::new("/srv/home"),
        policy(serde_json::json!({})),
    );
    let a = linux::args(&pl, true);
    let co = root.path().display().to_string();
    let at = |flag: &str, p: &str| a.windows(2).position(|w| w[0] == flag && w[1] == p);
    let rw = at("--bind-try", &co).unwrap();
    for p in [hooks, root.path().join(".git/config")] {
        assert!(at("--ro-bind-try", p.to_str().unwrap()).unwrap() > rw);
    }
}

/// The real backends, not only the shared list: what each one's `prepare`
/// reports, for a policy asking for everything and for one asking nothing.
#[test]
fn every_backend_here_says_what_it_doesnt_enforce() {
    let d = tempfile::tempdir().unwrap();
    for v in [
        serde_json::json!({"network": ["example.org"], "cpus": 1, "memory_gb": 1, "disk_gb": 1,
                           "processes": 9, "max_minutes": 5, "files": {"write": ["src"]}}),
        serde_json::json!({}),
    ] {
        let mut pl = plan(&d.path().join("co"), &d.path().join("home"), policy(v));
        pl.extra_read = vec!["/opt/agent".into()];
        for b in backends() {
            assert!(!b.offer().gaps.is_empty(), "{}", b.name());
            // The account needs its group on this machine; Windows isn't
            // used for runs. Their lists are walked in the protocol crate.
            let Ok(p) = b.prepare(&pl, d.path(), b.can_hold_to_proxy().then_some(1)) else {
                assert!(
                    matches!(b.name(), "account" | "windows-sandbox" | "bubblewrap"),
                    "{}",
                    b.name()
                );
                continue;
            };
            let mut e = p.enforced;
            e.note_unenforced(&pl.policy);
            assert!(e.unsaid().is_empty(), "{}: {:?}", b.name(), e.unsaid());
            e.validate().unwrap();
            assert_eq!(
                blastfurnace_proto::policy::can_be_offline(b.name()),
                b.can_be_offline(),
                "{}",
                b.name()
            );
            if b.level() > Level::None && b.name() != "account" {
                assert!(e.gaps.iter().any(|g| g.text.contains("/opt/agent")));
            }
        }
    }
    assert!(linux::NO_BWRAP.contains("Install it") && linux::NO_BWRAP.contains("isolation_set"));
}

#[test]
fn windows_sandbox_configuration() {
    let p =
        policy(serde_json::json!({"network": "none", "memory_gb": 8, "files": {"write": ["."]}}));
    let w = windows::wsb(Path::new(r"C:\work\run & <1>"), &p, "agent.exe --ask \"x\"");
    assert!(w.contains("<Networking>Disable</Networking>"));
    assert!(w.contains("<MemoryInMB>8192</MemoryInMB>"));
    assert!(w.contains(r"<HostFolder>C:\work\run &amp; &lt;1&gt;</HostFolder>"));
    assert!(w.contains("<ReadOnly>false</ReadOnly>"));
    assert!(w.contains("<Command>agent.exe --ask &quot;x&quot;</Command>"));
    assert!(w.contains("<ClipboardRedirection>Disable</ClipboardRedirection>"));
    let ro = windows::wsb(
        Path::new("C:\\w"),
        &policy(serde_json::json!({"files": {"write": ["src"]}})),
        "a",
    );
    assert!(
        ro.contains("<ReadOnly>true</ReadOnly>") && ro.contains("<Networking>Enable</Networking>")
    );
    let o = windows::WindowsSandbox.offer();
    assert!(!o.ready && o.gaps.iter().any(|g| g.text.contains("not yet tried")));
}

#[test]
fn sandbox_exec_profile_text() {
    let pl = plan(
        Path::new("/nonexistent/co\"x"),
        Path::new("/nonexistent/home"),
        policy(serde_json::json!({"network": "ai_only"})),
    );
    let p = macos::profile(&pl, Some(4242), &[]).unwrap();
    assert!(
        p.contains("(subpath \"/nonexistent/co\\\"x\")"),
        "quotes escaped: {p}"
    );
    assert!(p.contains("(remote tcp \"localhost:4242\")"));
    assert!(p.contains("(deny file-write*)") && p.contains("com.apple.SecurityServer"));
    let off = plan(
        Path::new("/a"),
        Path::new("/b"),
        policy(serde_json::json!({"network": "none"})),
    );
    let p = macos::profile(&off, None, &[]).unwrap();
    assert!(p.contains("(deny network*)") && !p.contains("remote tcp"));
}

/// The real thing, on this Mac: a write outside the checkout fails, a
/// read of a file beside it fails, and with `network: "none"` nothing
/// connects, not even to 127.0.0.1; with `ai_only`, only the host filter.
#[test]
fn a_helper_on_localhost_only_when_asked_and_never_what_listened_before() {
    // Whatever address something listens at, and however it asked for it.
    let held = [
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        std::net::TcpListener::bind("0.0.0.0:0").unwrap(),
        std::net::TcpListener::bind("[::1]:0").unwrap(),
        std::net::TcpListener::bind("[::]:0").unwrap(),
    ];
    let found = macos::taken().unwrap();
    for l in &held {
        assert!(found.contains(&l.local_addr().unwrap().port()), "{l:?}");
    }
    assert!(found.is_sorted());
    let d = tempfile::tempdir().unwrap();
    let mut pl = plan(d.path(), &d.path().join("home"), Policy::default());
    pl.policy.network = Some(Network::Named(NetworkKind::AiOnly));
    let shut = macos::profile(&pl, Some(4242), &[8640]).unwrap();
    assert!(!shut.contains("localhost:*"), "{shut}");
    pl.loopback = true;
    let p = macos::profile(&pl, Some(4242), &[8640, 50000, 65535]).unwrap();
    // Only single ports: with "localhost:*" beside them they aren't exact.
    assert!(!p.contains("(remote tcp \"localhost:*\")"));
    for (port, open) in [
        (4242, true),
        (49152, true),
        (49999, true),
        (65534, true),
        (8640, false),
        (4096, false),
        (49151, false),
        (50000, false),
        (65535, false),
    ] {
        assert_eq!(
            p.contains(&format!("(remote tcp \"localhost:{port}\")")),
            open,
            "{port}"
        );
    }
    // No network is no network.
    pl.policy.network = Some(Network::Named(NetworkKind::None));
    assert!(!macos::profile(&pl, None, &[])
        .unwrap()
        .contains("localhost"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_helper_on_localhost_really_works() {
    if !Path::new(macos::SANDBOX_EXEC).exists() {
        eprintln!("no sandbox-exec here; skipped");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let co = root_path.join("checkout");
    std::fs::create_dir_all(&co).unwrap();
    // Many: sandbox-exec has been seen to hold some ports and not others.
    let before: Vec<_> = (0..40)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let taken = before
        .iter()
        .map(|l| l.local_addr().unwrap().port().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    // A port that's free now, for the helper.
    let own = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let script = format!(
        "/usr/bin/nc -l 127.0.0.1 {own} >/dev/null 2>&1 & h=$!; r=helper-blocked; \
         for i in 1 2 3 4 5 6 7 8 9 10; do /usr/bin/nc -z -w 2 127.0.0.1 {own} 2>/dev/null && r=helper-works && break; sleep 0.5; done; echo $r; \
         kill $h 2>/dev/null; \
         for p in {taken}; do /usr/bin/nc -z -w 2 127.0.0.1 $p 2>/dev/null && echo reached-another; done; echo others-tried"
    );
    for (loopback, helper) in [(true, "helper-works"), (false, "helper-blocked")] {
        let mut pl = plan(
            &co,
            &root_path.join(format!("home{loopback}")),
            Policy {
                network: Some(Network::Named(NetworkKind::AiOnly)),
                ..Default::default()
            },
        );
        pl.loopback = loopback;
        let w = Wrapper::new(&macos::SandboxExec, &pl, &|k| std::env::var(k).ok()).unwrap();
        let out = w
            .command("/bin/sh", &["-c".into(), script.clone()])
            .current_dir(&co)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            said.contains(helper)
                && said.contains("others-tried")
                && !said.contains("reached-another"),
            "loopback {loopback}: {said} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            w.enforced
                .gaps
                .iter()
                .any(|g| g.reason.as_deref().is_some_and(|r| r.contains("localhost"))),
            loopback
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn sandbox_exec_really_blocks() {
    if !Path::new(macos::SANDBOX_EXEC).exists() {
        eprintln!("no sandbox-exec here; skipped");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let co = root_path.join("checkout");
    let outside = root_path.join("outside");
    std::fs::create_dir_all(&co).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "not for the agent").unwrap();
    // Something listening, to try to reach.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || for _ in l.incoming() {});
    let mut p = Policy {
        network: Some(Network::Named(NetworkKind::None)),
        ..Default::default()
    };
    // The test's temporary folder may be under the deny list (per-user
    // temporary folders): the run's own folders are allowed back.
    let pl = plan(&co, &root_path.join("home"), p.clone());
    let w = Wrapper::new(&macos::SandboxExec, &pl, &|k| std::env::var(k).ok()).unwrap();
    let script = format!(
        "echo in > inside.txt && echo wrote-inside; \
         (echo out > {o}/escape.txt) 2>/dev/null || echo blocked-write; \
         (cat {o}/secret.txt) 2>/dev/null || echo blocked-read; \
         (cat $HOME/../../../../etc/hosts >/dev/null) && echo system-readable; \
         (/usr/bin/nc -z -w 2 127.0.0.1 {port}) 2>/dev/null && echo connected || echo blocked-net",
        o = outside.display()
    );
    let out = w
        .command("/bin/sh", &["-c".into(), script.clone()])
        .current_dir(&co)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("wrote-inside"), "{text}");
    assert!(text.contains("blocked-write"), "{text}");
    assert!(text.contains("blocked-read"), "{text}");
    assert!(text.contains("blocked-net"), "{text}");
    assert!(!outside.join("escape.txt").exists());
    assert_eq!(
        std::fs::read_to_string(co.join("inside.txt")).unwrap(),
        "in\n"
    );
    assert_eq!(w.enforced.network, "none");
    // Without the sandbox the same connection works: the test is real.
    let plain = Command::new("/usr/bin/nc")
        .args(["-z", "-w", "2", "127.0.0.1", &port.to_string()])
        .status()
        .unwrap();
    assert!(plain.success());
    // File requests this process does for the agent keep to its folders too.
    let mut w = w;
    w.enforced.files.write = Some(vec!["src".into()]);
    let mut sb = crate::acp::sandbox::Sandbox::new(&co, 1000, 1000).unwrap();
    sb.iso = Some(std::sync::Arc::new(w));
    let base = sb.root.clone();
    let path = |p: &str| base.join(p).display().to_string();
    assert!(sb.for_read(&path("inside.txt")).is_ok());
    assert!(sb.for_write(&path("inside.txt")).is_err());
    assert!(sb.for_write(&path("new/a.txt")).is_err());
    assert!(!base.join("new").exists());
    assert!(sb.for_write(&path("src/a.txt")).is_ok());
    drop(sb);
    assert!(
        !root_path.join("home").exists(),
        "the run's home is removed after"
    );
    // ai_only: the host filter is the only way out, and it refuses others.
    p.network = Some(Network::Named(NetworkKind::AiOnly));
    let pl = plan(&co, &root_path.join("home2"), p);
    let w = Wrapper::new(&macos::SandboxExec, &pl, &|k| std::env::var(k).ok()).unwrap();
    let px = w
        .env
        .iter()
        .find(|(k, _)| k == "HTTPS_PROXY")
        .unwrap()
        .1
        .clone();
    let px_port = px.rsplit(':').next().unwrap().to_string();
    let script = format!(
        "(/usr/bin/nc -z -w 2 127.0.0.1 {port}) 2>/dev/null && echo direct || echo blocked-direct; \
         (/usr/bin/nc -z -w 2 127.0.0.1 {px_port}) 2>/dev/null && echo proxy-reachable"
    );
    let out = w
        .command("/bin/sh", &["-c".into(), script])
        .current_dir(&co)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("blocked-direct") && text.contains("proxy-reachable"),
        "{text}"
    );
    assert_eq!(w.enforced.network, "ai_only");
}

/// A file named to read (a Docker Agent team's) is readable, and nothing
/// else in its folder is.
#[test]
fn sandbox_exec_lets_one_file_be_read_not_its_folder() {
    if !Path::new(macos::SANDBOX_EXEC).exists() {
        eprintln!("no sandbox-exec here; skipped");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let co = root_path.join("checkout");
    let teams = root_path.join("teams");
    std::fs::create_dir_all(&co).unwrap();
    std::fs::create_dir_all(&teams).unwrap();
    std::fs::write(teams.join("dev.yaml"), "agents: {}").unwrap();
    std::fs::write(teams.join("other.yaml"), "not for the agent").unwrap();
    let mut pl = plan(&co, &root_path.join("home"), Policy::default());
    pl.extra_read = vec![teams.join("dev.yaml")];
    let w = Wrapper::new(&macos::SandboxExec, &pl, &|k| std::env::var(k).ok()).unwrap();
    let script = format!(
        "(cat {t}/dev.yaml) 2>/dev/null && echo; (cat {t}/other.yaml) 2>/dev/null || echo blocked-sibling; \
         (ls {t}) >/dev/null 2>&1 && echo listed",
        t = teams.display()
    );
    let out = w
        .command("/bin/sh", &["-c".into(), script])
        .current_dir(&co)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("agents: {}"), "{text}");
    assert!(text.contains("blocked-sibling"), "{text}");
    assert!(!text.contains("not for the agent"), "{text}");
    // Its folder opens (Docker Agent does that), showing names only.
    assert!(text.contains("listed"), "{text}");
    // Nothing below the folder but the file.
    std::fs::create_dir(teams.join("deeper")).unwrap();
    std::fs::write(teams.join("deeper/x.txt"), "deeper secret").unwrap();
    let out = w
        .command(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "cat {}/deeper/x.txt || echo blocked-deeper",
                    teams.display()
                ),
            ],
        )
        .current_dir(&co)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("blocked-deeper") && !text.contains("deeper secret"),
        "{text}"
    );
}

/// Only real single files are opened for reading: not a folder named like a
/// team file, nor a link to a folder.
#[cfg(unix)]
#[test]
fn only_single_files_are_opened() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path().canonicalize().unwrap();
    std::fs::write(r.join("dev.yaml"), "agents: {}").unwrap();
    std::fs::create_dir(r.join("dir.yaml")).unwrap();
    std::os::unix::fs::symlink(&r, r.join("home.yaml")).unwrap();
    std::os::unix::fs::symlink(r.join("dev.yaml"), r.join("link.yaml")).unwrap();
    let got = super::single_files(vec![
        r.join("dev.yaml"),
        r.join("dir.yaml"),
        r.join("home.yaml"),
        r.join("link.yaml"),
        r.join("missing.yaml"),
    ]);
    assert_eq!(got, vec![r.join("dev.yaml"), r.join("dev.yaml")]);
}

/// The CPU time cap really stops a program that spins, on this machine.
#[cfg(unix)]
#[test]
fn cpu_time_cap_stops_a_spinning_program() {
    let p: Policy =
        serde_json::from_value(serde_json::json!({"cpus": 1, "max_minutes": 1})).unwrap();
    assert_eq!(macos::cpu_seconds(&p), Some(60));
    let started = std::time::Instant::now();
    let st = std::process::Command::new(&macos::cpu_time_prefix(1)[0])
        .args(&macos::cpu_time_prefix(1)[1..])
        .args(["/bin/sh", "-c", "while :; do :; done"])
        .status()
        .unwrap();
    assert!(!st.success());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_whole_machine_is_only_a_preference() {
    // What `ready` asks for on a node with `whole_machine`.
    let whole = |minimum, allow_none| Settings {
        default: Some(Level::None),
        minimum,
        allow_none,
        ..Default::default()
    };
    let all: Vec<Box<dyn Backend>> = vec![
        Box::new(Fake(Level::None, true, false)),
        Box::new(Fake(Level::Process, true, true)),
    ];
    let level = |s: &Settings, p: &Policy| choose(&all, s, p).unwrap().level();
    let any = Policy::default();
    assert_eq!(level(&whole(Level::None, true), &any), Level::None);
    // The server says no, or asks for more.
    assert_ne!(level(&whole(Level::None, false), &any), Level::None);
    assert!(level(&whole(Level::Process, true), &any) >= Level::Process);
    // So does the agent's policy in a space.
    let min = policy(serde_json::json!({"isolation_min": "process"}));
    assert!(level(&whole(Level::None, true), &min) >= Level::Process);
}

/// The filter's port answers for the run too, however the agent's program
/// asks, and still leads nowhere else.
#[test]
fn the_filters_port_answers_for_the_run() {
    use super::proxy::{Asked, Proxy, Relay, Told};
    use std::io::{Read, Write};
    let p = Proxy::start(vec![]).unwrap();
    let ask = |t: String| {
        let mut c = std::net::TcpStream::connect(("127.0.0.1", p.port())).unwrap();
        c.write_all(t.as_bytes()).unwrap();
        let mut s = String::new();
        let _ = c.read_to_string(&mut s);
        s
    };
    let post = |target: &str, rest: &str| format!("POST {target} HTTP/1.1\r\nHost: x\r\n{rest}");
    assert!(ask(post("/mcp/s/1", "Content-Length: 2\r\n\r\nhi")).contains(" 403 "));
    p.relay(Relay::new(16, |a: &Asked| {
        (a.path == "/mcp/s/1").then(|| Told {
            status: 200,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: [b"got ", a.body.as_slice()].concat(),
        })
    }));
    let own = format!("http://127.0.0.1:{}/mcp/s/1", p.port());
    for target in ["/mcp/s/1", own.as_str()] {
        assert!(ask(post(target, "Content-Length: 2\r\n\r\nhi")).ends_with("got hi"));
    }
    assert!(ask(post(
        "/mcp/s/1",
        "Transfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n1\r\n!\r\n0\r\n\r\n"
    ))
    .ends_with("got hi!"));
    assert!(ask(post("/mcp/s/1", "Content-Length: 17\r\n\r\n")).contains(" 400 "));
    assert!(ask(post(
        "/mcp/s/1",
        "Transfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n"
    ))
    .contains(" 400 "));
    assert!(ask(post("/mcp/x/1", "Content-Length: 0\r\n\r\n")).contains(" 404 "));
    assert!(ask(post(
        "http://example.com/mcp/s/1",
        "Content-Length: 0\r\n\r\n"
    ))
    .contains(" 403 "));
    assert!(ask("CONNECT example.com:443 HTTP/1.1\r\n\r\n".into()).contains(" 403 "));
}
