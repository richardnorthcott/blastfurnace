// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace machine`: turns a Linux PC that is only for agents into a
//! node, as one command and a service that starts with the PC. Made for
//! t3os (<https://github.com/pingdotgg/t3os>), where Claude Code, Codex and
//! Node are there already; any Linux with systemd and Node 22 will do.
//!
//!     blastfurnace machine setup https://bf.example.com/join/CODE
//!     blastfurnace machine status
//!     blastfurnace machine remove
//!
//! `setup` signs the PC in with an account of its own (an agent account,
//! never its owner's: every agent on such a PC can read every file, the
//! node's key too), finds the coding agents that are signed in there, gets
//! their ACP adapters, writes `acp.json` and `machine.json` in the library
//! folder and a systemd user service. It can be run again at any time.
//!
//! The service runs `blastfurnace machine run`, which looks again at every
//! start for Node and for the AI sign-ins, and becomes `blastfurnace
//! worker`. No key is copied: Claude Code's stays in its own settings.
//!
//! Runs are kept apart (bubblewrap) unless `whole_machine=on` hands them
//! the whole PC, which a server admin must allow too.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_client::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SERVICE: &str = "blastfurnace-machine.service";
/// The ACP adapters this was tried with; `adapters=latest` takes the newest.
const ADAPTERS: &[(&str, &str)] = &[
    ("@agentclientprotocol/claude-agent-acp", "0.120.1"),
    ("@agentclientprotocol/codex-acp", "2.18.0"),
];
/// How Claude Code can be signed in by variables, in the environment or in
/// `env` in its `settings.json` (where t3os's setup puts them).
const CLAUDE_VARS: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];
const CODEX_VARS: &[&str] = &["OPENAI_API_KEY", "OPENAI_BASE_URL"];
/// Where t3os puts its tools, under the home folder: a service doesn't get
/// a login shell's PATH.
const TOOL_DIRS: &[&str] = &[
    ".local/bin",
    ".cargo/bin",
    ".local/share/vite-plus/bin",
    ".local/share/pnpm/bin",
    ".bun/bin",
    ".opencode/bin",
    ".vite-plus/bin",
];
const USAGE: &str = "usage: blastfurnace machine setup INVITE-LINK [handle=…] [name=…] [space=s_…,s_…] [repo=~/Code/app] [ask=off] [whole_machine=on] [adapters=latest] | status | remove";

/// `machine.json`: what `setup` was told, for `run`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Config {
    name: String,
    /// The spaces whose runs it takes, fixed when it was set up: being added
    /// to another one later doesn't open the PC to it.
    spaces: Vec<String>,
    #[serde(default)]
    whole_machine: bool,
}

/// How a coding agent is signed in on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignIn {
    /// By a variable: works in a run that is kept apart.
    Variable,
    /// By a file in the home folder, which such a run can't read.
    File,
    No,
}

fn user_home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .context("HOME isn't set")
}

/// `Alpha Release 0.0.8`-like words from t3os's own record of its installs
/// and updates; None on any other system.
fn t3os_version(history: &str) -> Option<String> {
    // A power cut can leave half a line at the end.
    let v: Value = history
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str(l).ok())?;
    let version = v["version"].as_str().unwrap_or("before 0.0.1");
    Some(match v["stage"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => format!("{version} ({s})"),
        None => version.to_string(),
    })
}

fn t3os() -> Option<String> {
    std::fs::read_to_string("/var/lib/t3os/history.jsonl")
        .ok()
        .and_then(|h| t3os_version(&h))
}

/// PATH with the folders t3os puts its tools in.
fn tool_path(home: &Path, now: &str) -> String {
    let mut dirs: Vec<String> = TOOL_DIRS
        .iter()
        .map(|d| home.join(d).display().to_string())
        .collect();
    let now = match now.is_empty() {
        true => "/usr/local/bin:/usr/bin:/bin",
        false => now,
    };
    for d in now.split(':').filter(|d| d.starts_with('/')) {
        if !dirs.iter().any(|x| x == d) {
            dirs.push(d.to_string());
        }
    }
    dirs.join(":")
}

/// The folder of the real Node program. Vite+ and fnm put a small program
/// in front that looks in the home folder, which a run can't see.
fn node_dir(path: &str) -> Result<PathBuf> {
    let out = Command::new("/usr/bin/env")
        .args([
            "node",
            "-p",
            "process.execPath + '\\n' + process.versions.node",
        ])
        .env("PATH", path)
        .output()?;
    ensure!(
        out.status.success(),
        "Node isn't installed on this PC (it needs version 22 or later)"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let program = PathBuf::from(lines.next().unwrap_or(""));
    let version = lines.next().unwrap_or("");
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    ensure!(
        major >= 22,
        "the agents' adapters need Node 22 or later; this PC has {version}"
    );
    let dir = program.parent().filter(|d| d.is_absolute());
    Ok(dir.context("couldn't tell where Node is")?.to_path_buf())
}

/// The adapters' own folder, outside the library: runs may read it.
fn adapters_dir(home: &Path) -> PathBuf {
    home.join(".local/share/blastfurnace-agents")
}

/// The values of `names` in this environment, else in `env` in Claude
/// Code's settings.
fn claude_vars(home: &Path, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let settings: Value = std::fs::read_to_string(home.join(".claude/settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    CLAUDE_VARS
        .iter()
        .filter_map(|k| {
            lookup(k)
                .or_else(|| settings["env"][k].as_str().map(str::to_string))
                .filter(|v| !v.trim().is_empty())
                .map(|v| (k.to_string(), v))
        })
        .collect()
}

/// The same for Codex, whose `codex login --with-api-key` keeps the key in
/// `auth.json`. A ChatGPT sign-in isn't given to runs: it renews itself, and
/// a copy renewed in a run would sign this PC out.
fn codex_vars(home: &Path, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let auth = codex_auth(home);
    CODEX_VARS
        .iter()
        .filter_map(|k| {
            lookup(k)
                .or_else(|| auth[k].as_str().map(str::to_string))
                .filter(|v| !v.trim().is_empty())
                .map(|v| (k.to_string(), v))
        })
        .collect()
}

fn codex_auth(home: &Path) -> Value {
    std::fs::read_to_string(home.join(".codex/auth.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn claude_sign_in(home: &Path, vars: &[(String, String)]) -> SignIn {
    if vars.iter().any(|(k, _)| k != "ANTHROPIC_BASE_URL") {
        SignIn::Variable
    } else if home.join(".claude/.credentials.json").is_file() {
        SignIn::File
    } else {
        SignIn::No
    }
}

fn codex_sign_in(home: &Path, vars: &[(String, String)]) -> SignIn {
    if vars.iter().any(|(k, _)| k == "OPENAI_API_KEY") {
        SignIn::Variable
    } else if codex_auth(home)["tokens"].is_object() {
        SignIn::File
    } else {
        SignIn::No
    }
}

/// The agents this PC can offer, and why not the others.
fn agents(
    home: &Path,
    whole: bool,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> (Vec<Value>, Vec<Value>) {
    let modules = adapters_dir(home).join("node_modules");
    let found = [
        (
            "claude",
            "Claude Code",
            claude_sign_in(home, &claude_vars(home, lookup)),
            CLAUDE_VARS,
            // Its own default is Auto, where a model answers in place of the
            // people in the space.
            "default",
            "run `claude setup-token` and put the token under env in ~/.claude/settings.json as CLAUDE_CODE_OAUTH_TOKEN, as t3os's setup does",
        ),
        (
            "codex",
            "Codex",
            codex_sign_in(home, &codex_vars(home, lookup)),
            CODEX_VARS,
            // Its own sandbox can't start inside ours: it leaves the walls to
            // us and asks before what it doesn't trust. With whole_machine
            // too, as the server or a space may still ask for walls.
            "external-sandbox",
            "sign Codex in with an API key (`codex login --with-api-key`); a ChatGPT sign-in works only with whole_machine=on",
        ),
    ];
    let (mut yes, mut no) = (vec![], vec![]);
    for ((name, title, how, vars, mode, fix), (package, _)) in found.into_iter().zip(ADAPTERS) {
        let why = match how {
            SignIn::Variable => None,
            SignIn::File if whole => None,
            SignIn::File => Some(format!(
                "its sign-in is a file that a run kept apart can't read: {fix}"
            )),
            SignIn::No => Some(format!("it isn't signed in here: {fix}")),
        };
        match why {
            None => {
                let mut a = json!({"name": name, "title": title, "command": "node",
                    "args": [modules.join(package).join("dist/index.js")], "env": vars,
                    "options": {"mode": mode}});
                if name == "codex" {
                    // An empty home has no sign-in: use the key without
                    // being asked to.
                    a["vars"] = json!({"DEFAULT_AUTH_REQUEST": r#"{"methodId":"api-key"}"#,
                        "CODEX_ACP_EXTERNAL_SANDBOX": "true"});
                }
                yes.push(a)
            }
            Some(why) => no.push(json!({"name": name, "why": why})),
        }
    }
    (yes, no)
}

/// `acp.json` with our agents in it. What its owner wrote there stays,
/// agents with these names too, unless they start our adapters.
fn merge(mut acp: Value, home: &Path, ours: &[Value], config: &Choices) -> Result<Value> {
    let root = adapters_dir(home).display().to_string();
    let top = acp.as_object_mut().context("acp.json isn't an object")?;
    let mut list = match top.remove("agents") {
        Some(Value::Array(a)) => a,
        None => vec![],
        Some(_) => bail!("agents in acp.json isn't a list"),
    };
    let made_here = |a: &Value| {
        a["args"][0]
            .as_str()
            .is_some_and(|p| p.starts_with(&format!("{root}/")))
    };
    let kept: Vec<Value> = list.iter().filter(|a| made_here(a)).cloned().collect();
    list.retain(|a| !made_here(a));
    for a in ours {
        if list.iter().any(|x| x["name"] == a["name"]) {
            continue;
        }
        // Handles, a model and the like, added to one of ours by hand.
        let mut a = a.clone();
        if let Some(old) = kept.iter().find(|x| x["name"] == a["name"]) {
            for (k, v) in old.as_object().into_iter().flatten() {
                if a.get(k).is_none() {
                    a[k.as_str()] = v.clone();
                }
            }
            for (k, v) in old["options"].as_object().into_iter().flatten() {
                a["options"][k.as_str()] = v.clone();
            }
            for (k, v) in old["vars"].as_object().into_iter().flatten() {
                if a["vars"].get(k).is_none() {
                    a["vars"][k.as_str()] = v.clone();
                }
            }
        }
        list.push(a);
    }
    top.insert("agents".into(), json!(list));
    if let Some(repo) = &config.repo {
        let repos = top.entry("repos").or_insert_with(|| json!({}));
        for s in &config.spaces {
            repos[s.as_str()] = json!(repo);
        }
    }
    if let Some(ask) = config.ask {
        let p = top.entry("permissions").or_insert_with(|| json!({}));
        p["default"] = json!(if ask { "ask" } else { "allow" });
    }
    Ok(acp)
}

struct Choices {
    spaces: Vec<String>,
    repo: Option<PathBuf>,
    ask: Option<bool>,
}

/// One argument of an `ExecStart=`.
fn unit_word(s: &str) -> String {
    let s = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{s}\"")
}

fn unit(program: &Path, library: &Path) -> String {
    format!(
        "# Written by `blastfurnace machine setup`; run it again to change this.\n\
         [Unit]\n\
         Description=Blastfurnace agent machine\n\
         StartLimitIntervalSec=0\n\n\
         [Service]\n\
         ExecStart={} --home {} machine run\n\
         Restart=always\n\
         RestartSec=10\n\
         # An agent that runs out of memory ends alone, not with every other run.\n\
         OOMPolicy=continue\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        unit_word(&program.display().to_string()),
        unit_word(&library.display().to_string()),
    )
}

/// Writes a file only its owner reads, whole or not at all.
fn write_private(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    use std::io::Write;
    let mut f = o.open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("couldn't write {}", path.display()))
}

fn ran(cmd: &mut Command, what: &str) -> Result<String> {
    let out = cmd.output().with_context(|| format!("couldn't {what}"))?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        let end: Vec<&str> = e.trim().lines().rev().take(8).collect();
        bail!(
            "couldn't {what}: {}",
            end.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn systemctl(args: &[&str], what: &str) -> Result<String> {
    ran(Command::new("systemctl").arg("--user").args(args), what)
}

fn say(t: &str) {
    eprintln!("blastfurnace machine: {t}");
}

/// Whether bubblewrap is here and may make a namespace.
fn bwrap_works() -> bool {
    Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--unshare-user",
            "--unshare-pid",
            "true",
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn need_bwrap(on_t3os: bool) -> Result<()> {
    if bwrap_works() {
        return Ok(());
    }
    // On t3os agents install what they miss, and sudo needs no password.
    if on_t3os && !Path::new("/usr/bin/bwrap").exists() {
        say("installing bubblewrap, which keeps runs apart");
        ran(
            Command::new("sudo").args(["-n", "apt-get", "install", "-y", "bubblewrap"]),
            "install bubblewrap",
        )?;
    }
    ensure!(
        bwrap_works(),
        "bubblewrap, which keeps runs apart, isn't installed or may not make namespaces here. Install it (sudo apt install bubblewrap); on Ubuntu, AppArmor may need a profile that allows it"
    );
    Ok(())
}

fn install_adapters(home: &Path, path: &str, latest: bool) -> Result<()> {
    let dir = adapters_dir(home);
    std::fs::create_dir_all(&dir)?;
    say("getting the adapters for Claude Code and Codex");
    let mut cmd = Command::new("/usr/bin/env");
    cmd.args(["npm", "install", "--no-audit", "--no-fund"])
        // Neither needs one, and an install script would run as this user.
        .arg("--ignore-scripts")
        .arg("--prefix")
        .arg(&dir)
        .args(ADAPTERS.iter().map(|(p, v)| {
            let v = if latest { "latest" } else { v };
            format!("{p}@{v}")
        }))
        .env("PATH", path);
    ran(&mut cmd, "get the agents' adapters with npm")?;
    Ok(())
}

/// A handle from the PC's name.
fn handle_of(name: &str) -> String {
    let h: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let h = h.trim_matches('-').chars().take(30).collect::<String>();
    if h.is_empty() {
        "machine".into()
    } else {
        h
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_string())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "machine".into())
}

fn text<'a>(args: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str)
}

/// `k=on` or `k=off` (or true, false); None when it isn't there.
fn switch(args: &Map<String, Value>, k: &str) -> Result<Option<bool>> {
    Ok(match args.get(k) {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) if s == "on" => Some(true),
        Some(Value::String(s)) if s == "off" => Some(false),
        Some(v) => bail!("{k} is on or off, not {v}"),
    })
}

/// Signs this PC in with an account of its own.
fn sign_in(c: &Client, library: &Path, url: Option<&str>, handle: &str, name: &str) -> Result<()> {
    if c.session()?.is_some() {
        let me = c.call(&json!({"action": "people"}))?;
        let sess = c.session()?.context("sign in first")?;
        let agent = me
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["id"] == sess.account.as_str() && p["agent"] == true);
        ensure!(
            agent,
            "@{} is a person's account. Every agent on this PC could act as that person, so it needs an account of its own: sign out here (blastfurnace sign_out) and run setup again with an invite link",
            sess.handle
        );
        if let Some(url) = url {
            c.call(&json!({"action": "invite_accept", "url": url}))?;
        }
        return Ok(());
    }
    let url = url.context("give the invite link a server admin made for this PC: blastfurnace machine setup https://…/join/CODE")?;
    // Nobody types it. It stays beside the library's key, for signing in
    // again if this PC is off for longer than its sign-in lasts.
    let password = hex::encode(&blastfurnace_proto::random_key()[..]);
    write_private(&library.join("machine-password"), &password)?;
    c.call(
        &json!({"action": "invite_accept", "url": url, "handle": handle, "name": name,
                    "password": password, "agent": true}),
    )?;
    say(&format!("signed in as @{handle}"));
    Ok(())
}

fn setup(c: &Client, library: &Path, url: Option<&str>, args: &Map<String, Value>) -> Result<()> {
    const KNOWN: &[&str] = &[
        "handle",
        "name",
        "space",
        "repo",
        "ask",
        "whole_machine",
        "adapters",
    ];
    if let Some(k) = args.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        bail!("unknown option {k}. {USAGE}");
    }
    ensure!(
        cfg!(target_os = "linux"),
        "machine setup is for Linux. On a Mac, run `blastfurnace worker`"
    );
    let home = user_home()?;
    let os = t3os();
    match &os {
        Some(v) => say(&format!("this is t3os {v}")),
        None => say("this isn't t3os; going on, as on any Linux with systemd"),
    }
    let old: Config = std::fs::read_to_string(library.join("machine.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let whole = switch(args, "whole_machine")?.unwrap_or(old.whole_machine);
    let latest = match text(args, "adapters") {
        None => false,
        Some("latest") => true,
        Some(_) => bail!("adapters is latest, or left out"),
    };
    let repo = match text(args, "repo") {
        None => None,
        Some(r) => {
            let p = match r.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(r),
            };
            Some(
                p.canonicalize()
                    .with_context(|| format!("there is no folder {}", p.display()))?,
            )
        }
    };
    // Everything that can say no comes before the sign-in, which uses up
    // the invite.
    let path = tool_path(&home, &std::env::var("PATH").unwrap_or_default());
    let node = node_dir(&path)?;
    let path = format!("{}:{path}", node.display());
    let env = |k: &str| std::env::var(k).ok();
    let (ours, missing) = agents(&home, whole, &env);
    let acp_path = library.join("acp.json");
    let acp: Value = match std::fs::read_to_string(&acp_path) {
        Ok(t) => serde_json::from_str(&t)
            .with_context(|| format!("{} isn't JSON", acp_path.display()))?,
        Err(_) => json!({}),
    };
    for m in &missing {
        say(&format!(
            "leaving out {}: {}",
            m["name"].as_str().unwrap_or(""),
            m["why"].as_str().unwrap_or("")
        ));
    }
    ensure!(
        !ours.is_empty() || acp["agents"].as_array().is_some_and(|a| !a.is_empty()),
        "no coding agent here can take runs yet"
    );
    systemctl(&["show-environment"], "reach your user's systemd")?;
    if !whole {
        need_bwrap(os.is_some())?;
    }
    if !ours.is_empty() {
        install_adapters(&home, &path, latest)?;
    }

    let name = text(args, "name")
        .map(str::to_string)
        .or_else(|| Some(old.name.clone()).filter(|n| !n.is_empty()))
        .unwrap_or_else(hostname);
    let handle = text(args, "handle")
        .map(str::to_string)
        .unwrap_or_else(|| handle_of(&name));
    sign_in(c, library, url, &handle, &name)?;
    let _ = c.call(&json!({"action": "sync", "wait": 0}));
    let mine: Vec<String> = c
        .call(&json!({"action": "spaces"}))?
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(str::to_string))
        .collect();
    let spaces: Vec<String> = match text(args, "space") {
        Some(list) => list
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        None if url.is_none() && !old.spaces.is_empty() => old.spaces.clone(),
        None => mine.clone(),
    };
    ensure!(
        !spaces.is_empty(),
        "this PC isn't in any space yet. Add @{} to one, then run setup again",
        c.session()?.map(|s| s.handle).unwrap_or(handle)
    );
    if let Some(s) = spaces.iter().find(|s| !mine.contains(s)) {
        bail!("this PC's account isn't in the space {s}");
    }
    if whole {
        let s = c.call(&json!({"action": "isolation_settings"}))?;
        if s["allow_none"] != true || s["minimum"] != "none" {
            say("whole_machine is on here, but the server doesn't allow it: runs are kept apart until a server admin does (isolation_set allow_none=true minimum=none)");
            // They still can be only with bubblewrap.
            need_bwrap(os.is_some())?;
        }
    }
    let choices = Choices {
        spaces: spaces.clone(),
        repo,
        ask: switch(args, "ask")?,
    };
    let acp = merge(acp, &home, &ours, &choices)?;
    write_private(&acp_path, &serde_json::to_string_pretty(&acp)?)?;
    blastfurnace_client::acp::AcpConfig::load(&acp_path)?;
    let config = Config {
        name,
        spaces,
        whole_machine: whole,
    };
    write_private(
        &library.join("machine.json"),
        &serde_json::to_string_pretty(&config)?,
    )?;

    let units = home.join(".config/systemd/user");
    std::fs::create_dir_all(&units)?;
    let program = std::env::current_exe()?;
    std::fs::write(units.join(SERVICE), unit(&program, library))?;
    // The service runs with nobody signed in. t3os has this on already.
    let user = ran(Command::new("id").arg("-un"), "tell who this is")?;
    if !Path::new("/var/lib/systemd/linger").join(&user).exists() {
        ran(
            Command::new("loginctl").args(["enable-linger", &user]),
            "let services run while you're signed out (loginctl enable-linger)",
        )?;
    }
    systemctl(&["daemon-reload"], "read the new service")?;
    systemctl(&["enable", SERVICE], "turn the service on")?;
    systemctl(&["restart", SERVICE], "start the service")?;
    say("done: this PC takes runs now, and after every restart");
    println!("{}", json!({"ok": true, "result": status_of(c, library)?}));
    Ok(())
}

fn status_of(c: &Client, library: &Path) -> Result<Value> {
    let home = user_home()?;
    let config: Option<Config> = std::fs::read_to_string(library.join("machine.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let active = systemctl(&["is-active", SERVICE], "ask").unwrap_or_else(|_| "stopped".into());
    let env = |k: &str| std::env::var(k).ok();
    let whole = config.as_ref().is_some_and(|x| x.whole_machine);
    let (_, missing) = agents(&home, whole, &env);
    let acp = library.join("acp.json");
    let offered: Vec<String> = match acp.exists() {
        true => blastfurnace_client::acp::AcpConfig::load(&acp)?
            .agents
            .iter()
            .map(|a| a.name.clone())
            .collect(),
        false => vec![],
    };
    let missing: Vec<Value> = missing
        .into_iter()
        .filter(|m| !offered.iter().any(|o| m["name"] == o.as_str()))
        .collect();
    Ok(json!({
        "t3os": t3os(),
        "service": active,
        "account": c.session()?.map(|s| s.handle),
        "server": c.session()?.map(|s| s.server),
        "name": config.as_ref().map(|x| x.name.clone()),
        "spaces": config.as_ref().map(|x| x.spaces.clone()),
        "whole_machine": whole,
        "agents": offered,
        "left_out": missing,
    }))
}

/// What the service runs: finds Node and the AI sign-ins afresh, and
/// becomes the worker.
fn start(library: &Path) -> Result<()> {
    let config: Config = serde_json::from_str(
        &std::fs::read_to_string(library.join("machine.json"))
            .context("run `blastfurnace machine setup` first")?,
    )?;
    ensure!(
        !config.spaces.is_empty(),
        "machine.json names no spaces: run `blastfurnace machine setup` again"
    );
    let home = user_home()?;
    let path = tool_path(&home, &std::env::var("PATH").unwrap_or_default());
    let node = node_dir(&path)?;
    let env = |k: &str| std::env::var(k).ok();
    let mut read = vec![adapters_dir(&home).display().to_string()];
    read.extend(env("BLASTFURNACE_ISOLATION_READ"));
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--home")
        .arg(library)
        .args(["worker", "acp=all"])
        .arg(format!("name={}", config.name))
        .arg(format!("space={}", config.spaces.join(",")))
        .env("PATH", format!("{}:{path}", node.display()))
        .env("BLASTFURNACE_ISOLATION_READ", read.join(":"))
        .envs(claude_vars(&home, &env))
        .envs(codex_vars(&home, &env));
    if config.whole_machine {
        cmd.arg("whole_machine=on");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec()).context("couldn't start the worker")
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
        bail!("machine is for Linux")
    }
}

fn remove(c: &Client, library: &Path) -> Result<()> {
    let _ = systemctl(&["disable", "--now", SERVICE], "stop the service");
    let file = user_home()?.join(".config/systemd/user").join(SERVICE);
    if file.exists() {
        std::fs::remove_file(&file)?;
        let _ = systemctl(&["daemon-reload"], "forget the service");
    }
    // Nothing more is placed here. What it wrote and its account stay.
    let config: Config = std::fs::read_to_string(library.join("machine.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    for s in &config.spaces {
        let _ = c.call(
            &json!({"action": "offer_node", "name": config.name, "runners": [],
                               "accepting": false, "space": s}),
        );
    }
    println!(
        "{}",
        json!({"ok": true, "result": {"removed": true,
        "account": c.session()?.map(|s| s.handle),
        "note": "The PC takes no more runs. A server admin can remove its account."}})
    );
    Ok(())
}

/// `args` after `machine`; `open` opens the library.
pub fn run(args: &[String], library: &Path, open: &dyn Fn() -> Result<Client>) -> Result<()> {
    let (mut words, mut m) = (vec![], Map::new());
    for a in args {
        match a.split_once('=').filter(|_| !a.contains("://")) {
            Some((k, v)) => {
                m.insert(k.to_string(), super::parse_value(v));
            }
            None => words.push(a.as_str()),
        }
    }
    // Names stay text, also when they look like numbers.
    for k in ["name", "handle"] {
        if let Some(v) = m.get(k).filter(|v| !v.is_string()).map(|v| v.to_string()) {
            m.insert(k.into(), json!(v));
        }
    }
    match words.as_slice() {
        ["setup"] => setup(&open()?, library, None, &m),
        ["setup", url] => setup(&open()?, library, Some(url), &m),
        ["status"] => {
            let c = open()?;
            println!("{}", json!({"ok": true, "result": status_of(&c, library)?}));
            Ok(())
        }
        ["remove"] => remove(&open()?, library),
        ["run"] => start(library),
        _ => bail!("{USAGE}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bf-machine-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".claude")).unwrap();
        std::fs::create_dir_all(d.join(".codex")).unwrap();
        d
    }
    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn t3os_is_known_by_its_own_record() {
        let h = "{\"version\":\"0.0.7\",\"stage\":\"alpha\"}\n{\"version\":\"0.0.8\",\"stage\":\"alpha\",\"commit\":\"d40d76f\"}\n{\"vers";
        assert_eq!(t3os_version(h).as_deref(), Some("0.0.8 (alpha)"));
        assert_eq!(t3os_version(""), None);
        assert_eq!(t3os_version("half a line"), None);
    }

    #[test]
    fn sign_ins_that_reach_a_run_and_those_that_dont() {
        let h = home("signin");
        let names = |v: &[Value]| -> Vec<String> {
            v.iter()
                .map(|a| a["name"].as_str().unwrap().to_string())
                .collect()
        };
        // Nobody is signed in.
        let (yes, no) = agents(&h, false, &none);
        assert!(yes.is_empty());
        assert_eq!(names(&no), ["claude", "codex"]);
        // An address alone is no sign-in.
        let settings = h.join(".claude/settings.json");
        std::fs::write(
            &settings,
            r#"{"env": {"ANTHROPIC_BASE_URL": "http://10.0.0.2"}}"#,
        )
        .unwrap();
        assert!(agents(&h, false, &none).0.is_empty());
        // The token where t3os puts it, and Codex signed in with ChatGPT.
        std::fs::write(
            &settings,
            r#"{"env": {"CLAUDE_CODE_OAUTH_TOKEN": "fake-token", "OTHER": "x"}}"#,
        )
        .unwrap();
        std::fs::write(
            h.join(".codex/auth.json"),
            r#"{"OPENAI_API_KEY": null, "tokens": {"access_token": "fake"}}"#,
        )
        .unwrap();
        let (yes, no) = agents(&h, false, &none);
        assert_eq!(names(&yes), ["claude"]);
        assert!(no[0]["why"].as_str().unwrap().contains("whole_machine=on"));
        assert!(!json!(yes).to_string().contains("fake-token"));
        assert_eq!(
            claude_vars(&h, &none),
            [("CLAUDE_CODE_OAUTH_TOKEN".into(), "fake-token".into())]
        );
        // The whole machine is theirs: both work.
        assert_eq!(names(&agents(&h, true, &none).0), ["claude", "codex"]);
        // A key in auth.json reaches a run.
        std::fs::write(
            h.join(".codex/auth.json"),
            r#"{"OPENAI_API_KEY": "fake-key"}"#,
        )
        .unwrap();
        assert_eq!(names(&agents(&h, false, &none).0), ["claude", "codex"]);
        std::fs::remove_dir_all(h).unwrap();
    }

    #[test]
    fn setup_again_keeps_what_its_owner_wrote() {
        let h = Path::new("/home/octo");
        let ours = |name: &str| {
            json!({"name": name, "command": "node",
            "args": [adapters_dir(h).join("node_modules/x/dist/index.js")], "env": ["A"]})
        };
        let c = Choices {
            spaces: vec!["s_1".into()],
            repo: Some("/home/octo/Code/app".into()),
            ask: Some(false),
        };
        let mut old = ours("claude");
        old["handles"] = json!(["builder"]);
        old["args"] = json!([adapters_dir(h).join("node_modules/older.js")]);
        let acp = json!({"agents": [old, {"name": "codex", "command": "my-codex"}, {"name": "goose", "command": "goose"}],
                         "repos": {"s_2": "/home/octo/Code/b"}, "permissions": {"delete": "deny"}});
        let out = merge(acp, h, &[ours("claude"), ours("codex")], &c).unwrap();
        let find = |n: &str| {
            out["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["name"] == n)
                .cloned()
                .unwrap()
        };
        assert_eq!(out["agents"].as_array().unwrap().len(), 3);
        assert_eq!(find("codex")["command"], "my-codex");
        assert_eq!(find("claude")["handles"], json!(["builder"]));
        assert!(find("claude")["args"][0]
            .as_str()
            .unwrap()
            .ends_with("x/dist/index.js"));
        assert_eq!(
            out["repos"],
            json!({"s_1": "/home/octo/Code/app", "s_2": "/home/octo/Code/b"})
        );
        assert_eq!(
            out["permissions"],
            json!({"delete": "deny", "default": "allow"})
        );
        // An agent that can't take runs any more goes.
        let gone = merge(json!({"agents": [ours("codex")]}), h, &[ours("claude")], &c).unwrap();
        assert_eq!(gone["agents"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn options_changed_by_hand_stay() {
        let home = Path::new("/home/a");
        let key = |k: &str| (k == "OPENAI_API_KEY").then(|| "sk-test".to_string());
        let set = |acp: Value| {
            let config = Choices {
                spaces: vec![],
                repo: None,
                ask: None,
            };
            merge(acp, home, &agents(home, false, &key).0, &config).unwrap()
        };
        let mut acp = set(json!({}));
        assert_eq!(acp["agents"][0]["options"]["mode"], "external-sandbox");
        acp["agents"][0]["options"] = json!({"mode": "read-only", "effort": "high"});
        acp["agents"][0]["vars"]["CODEX_CONFIG"] = json!("{}");
        assert_eq!(set(acp.clone()), acp);
    }

    #[test]
    fn paths_and_names_in_the_service() {
        let u = unit(
            Path::new("/home/o c/bin/blast%furnace"),
            Path::new("/home/o c/$x"),
        );
        assert!(u.contains(
            "ExecStart=\"/home/o c/bin/blast%%furnace\" --home \"/home/o c/$$x\" machine run"
        ));
        assert_eq!(handle_of("Mini-Forum_1.local"), "mini-forum-1-local");
        assert_eq!(handle_of("机"), "machine");
        let p = tool_path(Path::new("/home/o"), "/usr/bin:relative:/home/o/.local/bin");
        assert!(p.starts_with("/home/o/.local/bin:") && p.ends_with(":/usr/bin"));
        assert_eq!(p.matches("/home/o/.local/bin").count(), 1);
    }
}
