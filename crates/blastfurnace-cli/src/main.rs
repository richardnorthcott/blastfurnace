// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace`: the client from a terminal.
//!
//!     blastfurnace feed
//!     blastfurnace post space=s_123 title="Release 1.2" type=announcement
//!     blastfurnace '{"action": "comment", "post": "p_…", "body": "Looks good"}'
//!     echo '{"action":"lanes"}' | blastfurnace -
//!     blastfurnace upload ./plan.pdf --post p_…
//!
//!     blastfurnace worker name="Build Mac" runner=claude-code command='claude -p'
//!     blastfurnace worker name="Build Mac" runner=codex command='codex exec'
//!
//!     blastfurnace machine setup https://bf.example.com/join/CODE   # a t3os PC
//!
//!     blastfurnace skills sync --target both --dry-run
//!
//!     blastfurnace ui map                 # macOS: the Smithy app's UI map
//!     blastfurnace ui help mute a thread  # macOS: what the app's help says
//!     blastfurnace ui do feed.new_post --app jp.co.enfour.smithy
//!
//! Every action of the client core is available; output is the JSON
//! envelope, so agents can call it as a tool. The library is encrypted with
//! a key from BLASTFURNACE_KEY (64 hex digits) or `key` in the library folder
//! (owner-only), made on first use.

use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

mod machine;
mod tui;
mod worker;

#[derive(Parser)]
#[command(
    name = "blastfurnace",
    version,
    about = "Blastfurnace from the terminal. `blastfurnace help` lists actions."
)]
struct Cli {
    /// Library folder.
    #[arg(long, env = "BLASTFURNACE_HOME")]
    home: Option<PathBuf>,
    /// Pretty-print the result.
    #[arg(long, short)]
    pretty: bool,
    /// An action name followed by key=value pairs, a JSON object, or `-` to read JSON from stdin.
    // Options after the first word belong to it (`invite link --spaces …`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

impl Cli {
    /// `blastfurnace feed --pretty` works as well as `--pretty feed`.
    fn read(args: impl IntoIterator<Item = std::ffi::OsString>) -> Self {
        let mut cli = Cli::parse_from(args);
        if cli
            .args
            .last()
            .is_some_and(|a| a == "--pretty" || a == "-p")
            && cli.args.len() > 1
        {
            cli.args.pop();
            cli.pretty = true;
        }
        cli
    }
}

fn default_home() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        base.join("Library/Application Support/Blastfurnace CLI")
    } else {
        base.join(".local/share/blastfurnace")
    }
}

fn key(home: &Path) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let mut k = zeroize::Zeroizing::new([0u8; 32]);
    let hexkey = match std::env::var("BLASTFURNACE_KEY") {
        Ok(v) => v,
        Err(_) => {
            let path = home.join("key");
            if !path.exists() {
                std::fs::create_dir_all(home)?;
                let new = blastfurnace_proto::random_key();
                #[cfg(unix)]
                {
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&path)?;
                    f.write_all(hex::encode(&new[..]).as_bytes())?;
                }
                #[cfg(not(unix))]
                std::fs::write(&path, hex::encode(&new[..]))?;
            }
            std::fs::read_to_string(&path)?.trim().to_string()
        }
    };
    let v = hex::decode(hexkey.trim()).context("the library key is not hex")?;
    ensure!(v.len() == 32, "the library key must be 64 hex digits");
    k.copy_from_slice(&v);
    Ok(k)
}

/// The library, which cleans what it sends of the secrets given to the run
/// it's used in, if it is.
fn open_library(home: &Path, k: &[u8; 32]) -> Result<blastfurnace_client::Client> {
    let c = blastfurnace_client::Client::open(home, k)?;
    if let Some(dir) = std::env::var_os(blastfurnace_client::secrets::desk::VAR) {
        blastfurnace_client::secrets::desk::guard(&c, Path::new(&dir));
    }
    Ok(c)
}

/// `title="Build fails" priority=2 move=true labels='["ci"]'`
fn parse_value(v: &str) -> Value {
    match v {
        "true" => json!(true),
        "false" => json!(false),
        "null" => Value::Null,
        _ => {
            if let Ok(n) = v.parse::<i64>() {
                if !v.starts_with('0') || v == "0" {
                    return json!(n);
                }
            }
            if v.starts_with('[') || v.starts_with('{') {
                if let Ok(j) = serde_json::from_str(v) {
                    return j;
                }
            }
            json!(v)
        }
    }
}

/// `upload <path> [--post p_…] [--comment c_…] [--name n] [--mime t]`:
/// `file_upload`, attaching the file when a post or comment is given.
fn upload_request(args: &[String]) -> Result<Value> {
    let mut m = Map::new();
    m.insert("action".into(), json!("file_upload"));
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(k) = a.strip_prefix("--") {
            ensure!(
                matches!(k, "post" | "comment" | "name" | "mime"),
                "upload takes --post, --comment, --name and --mime"
            );
            let v = it.next().with_context(|| format!("--{k} needs a value"))?;
            m.insert(k.into(), json!(v));
        } else if let Some((k, v)) = a.split_once('=').filter(|(k, _)| !k.contains('/')) {
            m.insert(k.into(), json!(v));
        } else {
            ensure!(!m.contains_key("local_file"), "upload one file at a time");
            let p = std::fs::canonicalize(a).with_context(|| format!("no file {a}"))?;
            m.insert("local_file".into(), json!(p.to_string_lossy()));
        }
    }
    ensure!(
        m.contains_key("local_file"),
        "usage: blastfurnace upload <path> [--post p_…]"
    );
    Ok(Value::Object(m))
}

/// `blastfurnace ui map|state|do <id>|go <screen>|help [words…]
/// [--app <bundle id>]` (macOS): `ui_map`, `ui_state`, `ui_do`, `ui_go` and
/// `app_help`.
fn ui_request(args: &[String]) -> Result<Value> {
    const USAGE: &str =
        "usage: blastfurnace ui map|state|do <id>|go <screen>|help [words…] [--app <bundle id>]";
    let sub = args.first().context(USAGE)?;
    let (action, key) = match sub.as_str() {
        "map" => ("ui_map", None),
        "state" => ("ui_state", None),
        "do" => ("ui_do", Some("id")),
        "go" => ("ui_go", Some("screen")),
        "help" => ("app_help", Some("query")),
        _ => bail!("{USAGE}"),
    };
    let mut m = Map::new();
    m.insert("action".into(), json!(action));
    let mut positional = vec![];
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--app=") {
            m.insert("app".into(), json!(v));
        } else if a == "--app" {
            let v = it.next().context("--app needs a bundle id")?;
            m.insert("app".into(), json!(v));
        } else if a.starts_with("--") {
            bail!("ui {sub}: unknown option {a}");
        } else {
            positional.push(a.clone());
        }
    }
    match (key, positional.as_slice()) {
        (None, []) => {}
        (Some("query"), words) => {
            if !words.is_empty() {
                m.insert("query".into(), json!(words.join(" ")));
            }
        }
        (Some(k), [v]) => {
            m.insert(k.into(), json!(v));
        }
        _ => bail!("{USAGE}"),
    }
    Ok(Value::Object(m))
}

/// `blastfurnace run check|evidence|checks …` (feature `run.checks`):
///
///     blastfurnace run check r_… --name "Unit tests" --kind test --status pass \
///         [--id k_…] [--summary …] [--command "cargo test"] \
///         [--passed 41 --failed 0 --skipped 2] [--evidence ./run.mp4 …]
///     blastfurnace run evidence r_… k_… ./walkthrough.mp4 [--kind video] \
///         [--title …] [--duration-ms 42000] [--marker 1200:Sign-in:pass …] [--device …]
///     blastfurnace run checks r_…
///
/// Plain `blastfurnace run key=value…` stays the `run` action.
fn run_request(args: &[String]) -> Result<Option<Value>> {
    const USAGE: &str = "usage: blastfurnace run check RUN --name N --kind K --status S | run evidence RUN CHECK FILE | run checks RUN";
    let Some(sub) = args.first() else {
        return Ok(None);
    };
    let action = match sub.as_str() {
        "check" => "run_check",
        "evidence" => "attach_evidence",
        "checks" => "run_checks",
        _ => return Ok(None),
    };
    let path = |a: &str| -> Result<String> {
        let p = std::fs::canonicalize(a).with_context(|| format!("no file {a}"))?;
        Ok(p.to_string_lossy().to_string())
    };
    let mut m = Map::new();
    m.insert("action".into(), json!(action));
    let mut positional = vec![];
    let mut counts = Map::new();
    let mut evidence = vec![];
    let mut markers = vec![];
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let Some(flag) = a.strip_prefix("--") else {
            positional.push(a.clone());
            continue;
        };
        let (k, inline) = match flag.split_once('=') {
            Some((k, v)) => (k.replace('-', "_"), Some(v.to_string())),
            None => (flag.replace('-', "_"), None),
        };
        let v = match inline {
            Some(v) => v,
            None => it
                .next()
                .with_context(|| format!("--{flag} needs a value"))?
                .clone(),
        };
        match (action, k.as_str()) {
            ("run_check", "name" | "kind" | "status" | "id" | "summary" | "command") => {
                m.insert(k, json!(v));
            }
            ("run_check", "started_at" | "finished_at") => {
                m.insert(
                    k,
                    json!(v.parse::<i64>().context("a time is ms since 1970")?),
                );
            }
            ("run_check", "passed" | "failed" | "skipped") => {
                counts.insert(k, json!(v.parse::<u64>().context("a count is a number")?));
            }
            ("run_check", "evidence") => evidence.push(json!({"local_file": path(&v)?})),
            ("attach_evidence", "kind" | "title" | "mime" | "device" | "poster" | "url") => {
                let v = if k == "poster" && !v.starts_with("f_") {
                    path(&v)?
                } else {
                    v
                };
                m.insert(k, json!(v));
            }
            ("attach_evidence", "duration_ms") => {
                m.insert(k, json!(v.parse::<u64>().context("duration is ms")?));
            }
            ("attach_evidence", "marker") => {
                // t_ms:label[:pass|fail]
                let mut parts = v.splitn(3, ':');
                let t: u64 = parts
                    .next()
                    .unwrap_or("")
                    .parse()
                    .context("a marker is t_ms:label[:pass|fail]")?;
                let label = parts.next().context("a marker is t_ms:label[:pass|fail]")?;
                let mut mk = json!({"t_ms": t, "label": label});
                if let Some(st) = parts.next() {
                    mk["status"] = json!(st);
                }
                markers.push(mk);
            }
            _ => bail!("run {sub}: unknown option --{flag}"),
        }
    }
    match (action, positional.as_slice()) {
        ("run_check", [run]) | ("run_checks", [run]) => {
            m.insert("run".into(), json!(run));
        }
        ("attach_evidence", [run, check, rest @ ..]) if rest.len() <= 1 => {
            m.insert("run".into(), json!(run));
            m.insert("check".into(), json!(check));
            match rest {
                [f] if f.starts_with("f_") => {
                    m.insert("file".into(), json!(f));
                }
                [f] => {
                    m.insert("local_file".into(), json!(path(f)?));
                }
                _ => ensure!(m.contains_key("url"), "{USAGE}"),
            }
        }
        _ => bail!("{USAGE}"),
    }
    if !counts.is_empty() {
        m.insert("counts".into(), Value::Object(counts));
    }
    if !evidence.is_empty() {
        m.insert("evidence".into(), json!(evidence));
    }
    if !markers.is_empty() {
        m.insert("markers".into(), json!(markers));
    }
    Ok(Some(Value::Object(m)))
}

fn request(args: &[String]) -> Result<Value> {
    let Some(first) = args.first() else {
        return Ok(json!({"action": "help"}));
    };
    if first == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        return Ok(serde_json::from_str(&s)?);
    }
    if first.trim_start().starts_with('{') {
        return Ok(serde_json::from_str(first)?);
    }
    if first == "skills" {
        if let Some(r) = skills_request(&args[1..])? {
            return Ok(r);
        }
    }
    if first == "upload" {
        return upload_request(&args[1..]);
    }
    if first == "ui" {
        return ui_request(&args[1..]);
    }
    if first == "run" {
        if let Some(r) = run_request(&args[1..])? {
            return Ok(r);
        }
    }
    if matches!(first.as_str(), "join" | "pair" | "invite" | "email" | "git") {
        if let Some(r) = onboarding_request(first, &args[1..])? {
            return Ok(r);
        }
    }
    let mut m = Map::new();
    m.insert("action".into(), json!(first));
    for a in &args[1..] {
        let Some((k, v)) = a.split_once('=') else {
            bail!("expected key=value, got {a:?}")
        };
        m.insert(k.to_string(), parse_value(v));
    }
    // A secret isn't typed on the command line, which others here can read
    // and the shell remembers.
    if first == "secret_answer" && !m.contains_key("value") {
        if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            eprintln!("Type or paste the value (it shows here), then press Ctrl-D on a new line:");
        }
        let mut v = String::new();
        std::io::stdin().read_to_string(&mut v)?;
        m.insert("value".into(), json!(v.trim_end_matches(['\n', '\r'])));
    }
    // Read a password from the environment rather than the command line.
    if matches!(first.as_str(), "sign_in" | "register" | "invite_accept")
        && !m.contains_key("password")
    {
        if let Ok(p) = std::env::var("BLASTFURNACE_PASSWORD") {
            m.insert("password".into(), json!(p));
        }
    }
    Ok(Value::Object(m))
}

/// Getting in, and bringing people in, as client actions:
///
///     blastfurnace join URL [--handle H] [--name N]
///     blastfurnace pair start | claim URL | claim SERVER CODE | status [--wait N] | approve "123 456" | reject
///     blastfurnace invite send EMAIL… [--spaces a,b] [--role guest|member] [--note T] [--days N] [--add-furnace]
///     blastfurnace invite link [--spaces a,b] [--role …] [--days N] [--uses N] [--add-furnace]
///     blastfurnace invite list [--all] | revoke ID
///     blastfurnace email start SERVER EMAIL | verify SERVER EMAIL CODE
///     blastfurnace git verify SERVER HOST | people REPO
///
/// The password comes from `BLASTFURNACE_PASSWORD` and a Git token from
/// `BLASTFURNACE_GIT_TOKEN`, never the command line. The plain actions
/// (`blastfurnace join space=…`, `blastfurnace invite`) stay.
fn onboarding_request(first: &str, args: &[String]) -> Result<Option<Value>> {
    let mut m = Map::new();
    let mut pos: Vec<String> = vec![];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(flag) = a.strip_prefix("--") else {
            pos.push(a.clone());
            continue;
        };
        let (k, inline) = match flag.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (flag, None),
        };
        let k = k.replace('-', "_");
        if k == "all" || k == "add_furnace" {
            m.insert(k, json!(true));
            continue;
        }
        let v = match inline {
            Some(v) => v,
            None => it
                .next()
                .with_context(|| format!("--{} needs a value", k.replace('_', "-")))?
                .clone(),
        };
        let v = match k.as_str() {
            "spaces" => json!(v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()),
            "days" | "uses" | "wait" => json!(v
                .parse::<u64>()
                .with_context(|| format!("--{k} needs a number"))?),
            // Text stays text, even when it looks like a number.
            _ => json!(v),
        };
        m.insert(k, v);
    }
    let words: Vec<&str> = pos.iter().map(String::as_str).collect();
    let mut set = |k: &str, v: Value| {
        m.insert(k.into(), v);
    };
    let action = match (first, words.as_slice()) {
        ("join", [url]) if url.contains("://") => {
            set("url", json!(url));
            if let Ok(p) = std::env::var("BLASTFURNACE_PASSWORD") {
                set("password", json!(p));
            }
            "invite_accept"
        }
        ("pair", ["start"]) => "pair_start",
        ("pair", ["claim", url]) if url.contains("://") => {
            set("url", json!(url));
            "pair_claim"
        }
        ("pair", ["claim", server, code]) => {
            set("server", json!(server));
            set("code", json!(code));
            "pair_claim"
        }
        ("pair", ["status"]) => "pair_status",
        // `123 456` with or without quotes.
        ("pair", ["approve", n @ ..]) if !n.is_empty() => {
            set("number", json!(n.join(" ")));
            "pair_approve"
        }
        ("pair", ["reject"]) => "pair_reject",
        ("invite", ["send", people @ ..]) if !people.is_empty() => {
            set(
                "people",
                json!(people
                    .iter()
                    .map(|e| json!({"email": e}))
                    .collect::<Vec<_>>()),
            );
            "invites_send"
        }
        ("invite", ["link"]) => "invite_link",
        ("invite", ["list"]) => "invites",
        ("invite", ["revoke", id]) => {
            set("invite", json!(id));
            "invite_revoke"
        }
        ("email", ["start", server, email]) => {
            set("server", json!(server));
            set("email", json!(email));
            "email_start"
        }
        ("email", ["verify", server, email, code @ ..]) if !code.is_empty() => {
            set("server", json!(server));
            set("email", json!(email));
            set("code", json!(code.join("")));
            "email_verify"
        }
        ("git", ["verify", server, host]) => {
            set("server", json!(server));
            set("host", json!(host));
            set(
                "token",
                json!(std::env::var("BLASTFURNACE_GIT_TOKEN")
                    .context("put the token in BLASTFURNACE_GIT_TOKEN")?),
            );
            "git_verify"
        }
        ("git", ["people", repo]) => {
            set("repo", json!(repo));
            if let Ok(t) = std::env::var("BLASTFURNACE_GIT_TOKEN") {
                set("token", json!(t));
            }
            "git_people"
        }
        ("pair", _) => bail!("usage: blastfurnace pair start | claim URL | claim SERVER CODE | status [--wait N] | approve NUMBER | reject"),
        ("email", _) => bail!("usage: blastfurnace email start SERVER EMAIL | verify SERVER EMAIL CODE"),
        ("git", _) => bail!("usage: blastfurnace git verify SERVER HOST | people REPO"),
        ("invite", ["send" | "revoke", ..]) => bail!("usage: blastfurnace invite send EMAIL… | link | list | revoke ID"),
        // `join space=…` and `invite`.
        _ => return Ok(None),
    };
    m.insert("action".into(), json!(action));
    Ok(Some(Value::Object(m)))
}

/// `blastfurnace skills sync|list|publish|pull …` as client actions:
///
///     blastfurnace skills sync [--target claude|codex|both] [--dir DIR] [--dry-run]
///     blastfurnace skills list
///     blastfurnace skills publish FOLDER [--space s_…] [--note …] [--merge-of a,b]
///     blastfurnace skills pull NAME [--target …] [--dir DIR] [--dry-run]
///
/// Plain `blastfurnace skills key=value…` stays the `skills` action.
fn skills_request(args: &[String]) -> Result<Option<Value>> {
    let Some(sub) = args.first() else {
        return Ok(None);
    };
    let action = match sub.as_str() {
        "sync" => "skills_sync",
        "list" => "skills",
        "publish" => "skill_propose",
        "pull" => "skill_pull",
        _ => return Ok(None),
    };
    let mut m = Map::new();
    m.insert("action".into(), json!(action));
    let mut positional = vec![];
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        if let Some(flag) = a.strip_prefix("--") {
            let (k, inline) = match flag.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (flag, None),
            };
            let k = k.replace('-', "_");
            if k == "dry_run" {
                m.insert(k, json!(true));
                continue;
            }
            ensure!(
                matches!(k.as_str(), "target" | "dir" | "space" | "note" | "merge_of"),
                "skills {sub}: unknown option --{flag}"
            );
            let v = match inline {
                Some(v) => v,
                None => it
                    .next()
                    .with_context(|| format!("--{flag} needs a value"))?
                    .clone(),
            };
            m.insert(k, json!(v));
        } else if let Some((k, v)) = a.split_once('=') {
            m.insert(k.to_string(), parse_value(v));
        } else {
            positional.push(a.clone());
        }
    }
    match (action, positional.as_slice()) {
        ("skill_propose", [folder]) => {
            m.insert("dir".into(), json!(folder));
        }
        ("skill_pull", [name]) => {
            m.insert("skill".into(), json!(name));
        }
        ("skills_sync" | "skills", []) => {}
        ("skill_propose", _) => bail!("usage: blastfurnace skills publish FOLDER [--space s_…]"),
        ("skill_pull", _) => {
            bail!("usage: blastfurnace skills pull NAME [--target claude|codex|both] [--dir DIR]")
        }
        _ => bail!("skills {sub}: unexpected {}", positional.join(" ")),
    }
    Ok(Some(Value::Object(m)))
}

fn main() {
    let cli = Cli::read(std::env::args_os());
    let home = cli.home.unwrap_or_else(default_home);
    // Agents run in their own folder, where a relative one means another.
    let home = std::path::absolute(&home).unwrap_or(home);
    let interactive = cli.args.is_empty()
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
        && std::io::IsTerminal::is_terminal(&std::io::stdout());
    if interactive || cli.args.first().map(String::as_str) == Some("tui") {
        let run = || -> Result<()> {
            let k = key(&home)?;
            tui::run(open_library(&home, &k)?)
        };
        if let Err(e) = run() {
            eprintln!("blastfurnace: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    // `blastfurnace anchor-check FILE`: checks a `.bfproof` package (GET
    // /v1/anchor/export) or a saved GET /v1/anchor answer without its
    // server or an account. Exit 0: verified; 1: not; 2: unreadable.
    if cli.args.first().map(String::as_str) == Some("anchor-check") {
        let run = || -> Result<i32> {
            let path = cli.args.get(1).context(
                "usage: blastfurnace anchor-check FILE (a .bfproof, or a saved GET /v1/anchor?post=)",
            )?;
            let v: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
            if v.get("bfproof").is_some() {
                let c = blastfurnace_proto::anchor::check_bfproof(&v);
                println!("{}", serde_json::to_string_pretty(&c)?);
                return Ok(if c["ok"] == true { 0 } else { 1 });
            }
            let mut out = vec![];
            let mut all_good = true;
            for snap in v["anchors"].as_array().into_iter().flatten() {
                let c = blastfurnace_proto::anchor::check_snapshot(snap, None);
                all_good &=
                    c["verified_receipts"].as_u64().unwrap_or(0) > 0 && c["leaf_matches"] == true;
                out.push(json!({"post": snap["post"], "upto_seq": snap["upto_seq"], "check": c}));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"snapshots": out,
                "note": "This answer doesn't carry the thread's events, so the leaf is taken as given; export a .bfproof to check the thread itself. Look up each block hash on an explorer or your own node: an export can't prove a block is on the chain."}))?
            );
            Ok(if all_good && !out.is_empty() { 0 } else { 1 })
        };
        match run() {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("blastfurnace: {e:#}");
                std::process::exit(2);
            }
        }
    }
    // Inside a run, an agent asks for a secret through the run's own folder
    // (feature `agents.secret_requests`): isolated, it has no library.
    if let (Some("secret_request"), Some(dir)) = (
        cli.args.first().map(String::as_str),
        std::env::var_os(blastfurnace_client::secrets::desk::VAR),
    ) {
        let run = || -> Result<Value> {
            let r = request(&cli.args)?;
            let text = |k: &str| r[k].as_str().with_context(|| format!("{k}=… is required"));
            blastfurnace_client::secrets::desk::ask_in(
                Path::new(&dir),
                text("name")?,
                text("purpose")?,
                std::time::Duration::from_secs(r["wait"].as_u64().unwrap_or(0).min(3600)),
            )
        };
        let out = match run() {
            Ok(v) => json!({"ok": true, "result": v}),
            Err(e) => blastfurnace_client::error_json(&e),
        };
        println!("{out}");
        std::process::exit(if out["ok"] == true { 0 } else { 1 });
    }
    if cli.args.first().map(String::as_str) == Some("tui-snapshot") {
        let run = || -> Result<String> {
            let req = request(&cli.args[1..].iter().map(String::as_str).fold(
                vec!["x".to_string()],
                |mut v, a| {
                    v.push(a.to_string());
                    v
                },
            ))?;
            let k = key(&home)?;
            tui::snapshot(
                open_library(&home, &k)?,
                req["width"].as_u64().unwrap_or(100) as u16,
                req["height"].as_u64().unwrap_or(32) as u16,
                req["keys"].as_str().unwrap_or(""),
            )
        };
        match run() {
            Ok(s) => print!("{s}"),
            Err(e) => {
                eprintln!("blastfurnace: {e:#}");
                std::process::exit(1);
            }
        }
        return;
    }
    if cli.args.first().map(String::as_str) == Some("mcp") {
        let run = || -> Result<()> {
            let k = key(&home)?;
            let client = open_library(&home, &k)?;
            let stdin = std::io::stdin();
            // space=… keeps the session to one workspace.
            let scope = cli.args[1..]
                .iter()
                .find_map(|a| a.strip_prefix("space="))
                .map(str::to_string);
            if let Some(sp) = &scope {
                let _ = client.call(&serde_json::json!({"action": "sync"}));
                let known = client.call(&serde_json::json!({"action": "spaces"}))?;
                anyhow::ensure!(
                    known
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x["id"] == sp.as_str())),
                    "you're not in a space {sp}"
                );
            }
            // grant=tasks,read_code opens what an agent isn't given by
            // default. Only what's typed here counts, never what it asks.
            let named = cli.args[1..]
                .iter()
                .filter_map(|a| a.strip_prefix("grant="))
                .flat_map(|g| g.split(','));
            let access = blastfurnace_client::mcp::Access {
                space: scope,
                grants: blastfurnace_client::capability::Grants::parse(named, true)?,
                only: None,
            };
            blastfurnace_client::mcp::serve(&client, stdin.lock(), std::io::stdout(), &access)
        };
        if let Err(e) = run() {
            eprintln!("blastfurnace mcp: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    if cli.args.first().map(String::as_str) == Some("imessage") {
        // Your own iMessage conversations, both ways, from this Mac.
        let run = || -> Result<()> {
            let req = request(&cli.args)?;
            let args = req.as_object().context("bad arguments")?;
            if args.get("list").is_some() {
                let db = blastfurnace_client::imessage::open_db(
                    &blastfurnace_client::imessage::default_db(),
                )?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&blastfurnace_client::imessage::chats(&db)?)?
                );
                return Ok(());
            }
            let k = key(&home)?;
            let client = open_library(&home, &k)?;
            blastfurnace_client::imessage::run(&client, std::path::Path::new(&home), args)
        };
        if let Err(e) = run() {
            eprintln!("blastfurnace imessage: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    if cli.args.first().map(String::as_str) == Some("machine") {
        let open = || open_library(&home, &*key(&home)?);
        if let Err(e) = machine::run(&cli.args[1..], &home, &open) {
            eprintln!("blastfurnace machine: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    if cli.args.first().map(String::as_str) == Some("worker") {
        let run = || -> Result<()> {
            let req = request(&cli.args)?;
            let k = key(&home)?;
            let client = open_library(&home, &k)?;
            worker::run(&client, req.as_object().context("bad arguments")?)
        };
        if let Err(e) = run() {
            eprintln!("blastfurnace worker: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let out = (|| -> Result<String> {
        let req = request(&cli.args)?;
        let k = key(&home)?;
        let client = open_library(&home, &k)?;
        Ok(client.call_json(&req.to_string()))
    })()
    .unwrap_or_else(|e| {
        json!({"ok": false, "error": e.to_string(), "code": "invalid"}).to_string()
    });
    let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    if cli.pretty {
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or(out));
    } else {
        println!("{out}");
    }
    if v["ok"] != true {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn options_after_the_first_word_belong_to_it() {
        let read = |a: &[&str]| Cli::read(a.iter().map(std::ffi::OsString::from));
        let c = read(&["bf", "invite", "link", "--spaces", "s_1", "--uses", "1"]);
        assert_eq!(
            request(&c.args).unwrap(),
            json!({"action": "invite_link", "spaces": ["s_1"], "uses": 1})
        );
        assert!(!c.pretty);
        let c = read(&["bf", "--home", "/tmp/x", "feed", "--pretty"]);
        assert_eq!(c.args, ["feed"]);
        assert!(c.pretty && c.home.is_some());
        assert_eq!(read(&["bf", "-p", "-"]).args, ["-"]);
    }

    #[test]
    fn skills_subcommands_become_actions() {
        let r = request(&args(&[
            "skills",
            "sync",
            "--target",
            "codex",
            "--dir=/tmp/h",
            "--dry-run",
        ]))
        .unwrap();
        assert_eq!(
            r,
            json!({"action": "skills_sync", "target": "codex", "dir": "/tmp/h", "dry_run": true})
        );
        let r = request(&args(&[
            "skills",
            "publish",
            "./sql-style",
            "--space",
            "s_1",
        ]))
        .unwrap();
        assert_eq!(
            r,
            json!({"action": "skill_propose", "dir": "./sql-style", "space": "s_1"})
        );
        let r = request(&args(&["skills", "pull", "sql-style"])).unwrap();
        assert_eq!(r, json!({"action": "skill_pull", "skill": "sql-style"}));
        assert_eq!(
            request(&args(&["skills", "list"])).unwrap(),
            json!({"action": "skills"})
        );
        // The plain action still works.
        assert_eq!(
            request(&args(&["skills", "space=s_1"])).unwrap(),
            json!({"action": "skills", "space": "s_1"})
        );
        assert!(request(&args(&["skills", "sync", "--force"])).is_err());
        assert!(request(&args(&["skills", "publish"])).is_err());
    }

    #[test]
    fn run_check_subcommands_become_actions() {
        // Any file that exists stands in for a recording.
        let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let vp = std::fs::canonicalize(&video)
            .unwrap()
            .to_string_lossy()
            .to_string();
        let r = request(&args(&[
            "run",
            "check",
            "r_1",
            "--name",
            "Unit tests",
            "--kind",
            "test",
            "--status",
            "pass",
            "--passed",
            "41",
            "--skipped=2",
            "--evidence",
            &vp,
        ]))
        .unwrap();
        assert_eq!(
            r,
            json!({"action": "run_check", "run": "r_1", "name": "Unit tests", "kind": "test",
                   "status": "pass", "counts": {"passed": 41, "skipped": 2},
                   "evidence": [{"local_file": vp}]})
        );
        let r = request(&args(&[
            "run",
            "evidence",
            "r_1",
            "k_1",
            &vp,
            "--duration-ms",
            "4200",
            "--marker",
            "1200:Signed in:pass",
        ]))
        .unwrap();
        assert_eq!(
            r,
            json!({"action": "attach_evidence", "run": "r_1", "check": "k_1", "local_file": vp,
                   "duration_ms": 4200, "markers": [{"t_ms": 1200, "label": "Signed in", "status": "pass"}]})
        );
        assert_eq!(
            request(&args(&["run", "checks", "r_1"])).unwrap(),
            json!({"action": "run_checks", "run": "r_1"})
        );
        // The plain action still works.
        assert_eq!(
            request(&args(&["run", "post=p_1"])).unwrap(),
            json!({"action": "run", "post": "p_1"})
        );
        assert!(request(&args(&["run", "check"])).is_err());
        assert!(request(&args(&["run", "check", "r_1", "--force", "x"])).is_err());
        assert!(request(&args(&["run", "evidence", "r_1", "k_1", "/no/such/file"])).is_err());
    }

    #[test]
    fn ui_subcommands_become_actions() {
        assert_eq!(
            request(&args(&["ui", "map"])).unwrap(),
            json!({"action": "ui_map"})
        );
        assert_eq!(
            request(&args(&["ui", "state", "--app", "jp.co.enfour.butter"])).unwrap(),
            json!({"action": "ui_state", "app": "jp.co.enfour.butter"})
        );
        assert_eq!(
            request(&args(&["ui", "do", "feed.new_post"])).unwrap(),
            json!({"action": "ui_do", "id": "feed.new_post"})
        );
        assert_eq!(
            request(&args(&["ui", "go", "--app=a.b", "settings/general"])).unwrap(),
            json!({"action": "ui_go", "screen": "settings/general", "app": "a.b"})
        );
        assert_eq!(
            request(&args(&["ui", "help"])).unwrap(),
            json!({"action": "app_help"})
        );
        assert_eq!(
            request(&args(&["ui", "help", "mute", "a", "thread", "--app=a.b"])).unwrap(),
            json!({"action": "app_help", "query": "mute a thread", "app": "a.b"})
        );
        for bad in [
            &["ui"][..],
            &["ui", "click", "x"],
            &["ui", "do"],
            &["ui", "go", "a", "b"],
            &["ui", "map", "x"],
            &["ui", "map", "--force"],
            &["ui", "map", "--app"],
        ] {
            assert!(request(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn onboarding_commands() {
        let r = |a: &[&str]| request(&args(a));
        assert_eq!(
            r(&[
                "invite",
                "send",
                "ken@example.com",
                "mei@example.com",
                "--spaces",
                "s_1,s_2",
                "--days=3",
                "--note",
                "42",
                "--add-furnace"
            ])
            .unwrap(),
            json!({"action": "invites_send", "people": [{"email": "ken@example.com"}, {"email": "mei@example.com"}],
                "spaces": ["s_1", "s_2"], "days": 3, "note": "42", "add_furnace": true})
        );
        assert_eq!(
            r(&["invite", "link", "--uses", "5"]).unwrap(),
            json!({"action": "invite_link", "uses": 5})
        );
        assert_eq!(
            r(&["pair", "claim", "https://bf.example.com", "ABCDE-FGHJK"]).unwrap(),
            json!({"action": "pair_claim", "server": "https://bf.example.com", "code": "ABCDE-FGHJK"})
        );
        assert_eq!(
            r(&["pair", "approve", "012", "345"]).unwrap(),
            json!({"action": "pair_approve", "number": "012 345"})
        );
        // A code keeps its leading zeros.
        assert_eq!(
            r(&[
                "email",
                "verify",
                "https://bf.example.com",
                "ken@example.com",
                "0012",
                "3456"
            ])
            .unwrap()["code"],
            "00123456"
        );
        assert_eq!(
            r(&["join", "https://bf.example.com/join/abc", "--handle", "ken"]).unwrap()["action"],
            "invite_accept"
        );
        assert!(r(&["pair"]).is_err());
        assert!(r(&["invite", "send"]).is_err());
        // The plain actions still work.
        assert_eq!(r(&["invite"]).unwrap(), json!({"action": "invite"}));
        assert_eq!(
            r(&["join", "space=s_1"]).unwrap(),
            json!({"action": "join", "space": "s_1"})
        );
    }
}
