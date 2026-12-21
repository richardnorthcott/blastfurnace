// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace-conformance --server <url>`: check a Blastfurnace server
//! against the protocol spec, over HTTP, as any client would.

use blastfurnace_conformance::{openapi, openapi_diff, openapi_live, run, vectors, Options};
use serde_json::Value;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
blastfurnace-conformance: check a Blastfurnace server against the protocol spec

Usage:
  blastfurnace-conformance --server <url> [--setup-token <t>] [--invite <code>]... [--peer <url>] [--json] [--timeout <seconds>] [--rate-limits]
  blastfurnace-conformance --vectors
  blastfurnace-conformance --check-vectors <file>
  blastfurnace-conformance --openapi [--root <dir>]
  blastfurnace-conformance --openapi-diff <old.json> <new.json>
  blastfurnace-conformance --server <url> --openapi-live <spec.json>

  --server <url>        The server to check, such as http://127.0.0.1:8640.
                        It makes accounts, spaces and posts: use a test server.
                        As the admin of a server with no mail set up, it
                        sets a test mail domain and email channel.
  --setup-token <t>     A fresh server's setup token, or the path of its
                        setup-token file: the suite's first account
                        registers with it and becomes the server admin.
  --peer-setup-token <t>  The same for --peer.
  --invite <code>       An invite code, for a server without open registration.
                        Give two for the checks that need a second account,
                        three for the skills check's agent account.
  --peer <url>          A second server, for the federation checks. They run
                        when both advertise federation; the suite shares a
                        space between them (it turns federation on with .test
                        domains when it is off and it is the admin of both),
                        and with federation version 2 sends files both ways
                        and links a community with its fork.
  --json                Print the report as JSON.
  --timeout <seconds>   How long one request may take; at least 30, the
                        default, for the long-poll checks.
  --rate-limits         Also check that sign-in is rate-limited (429). This
                        uses up the limit for your address for some minutes.
  --vectors             Print the spec's test vectors (docs/spec/vectors.json).
  --check-vectors <f>   Check a test vector file with the reference code.
  --openapi             Print the server's OpenAPI description
                        (docs/reference/openapi.json), made from the Rust
                        source of the repository at --root (default: .).
  --openapi-diff <old> <new>
                        List the breaking changes from one OpenAPI
                        description to another; exit 1 if there are any.
  --openapi-live <f>    With --server: call a sample of the GET routes the
                        description gives and check auth, status and the
                        answers' field types. Makes an account.

Exit status: 0 when no check failed, 1 when one did, 2 for a usage error.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut server = None;
    let mut invites = Vec::new();
    let mut json = false;
    let mut rate_limits = false;
    let mut peer = None;
    let mut timeout = 30u64;
    let mut root = String::from(".");
    let mut want_openapi = false;
    let mut live = None;
    let mut setup_token = None;
    let mut peer_setup_token = None;
    let mut i = 0;
    let value = |i: usize| args.get(i + 1).cloned();
    while i < args.len() {
        let a = args[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a, None),
        };
        let mut take = || -> Option<String> {
            if inline.is_some() {
                inline.clone()
            } else {
                i += 1;
                value(i - 1)
            }
        };
        match flag {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--server" => server = take(),
            "--invite" => match take() {
                Some(v) => invites.push(v),
                None => return usage("--invite needs a code"),
            },
            "--peer" => peer = take(),
            "--setup-token" => setup_token = take().map(|t| read_token(&t)),
            "--peer-setup-token" => peer_setup_token = take().map(|t| read_token(&t)),
            "--json" => json = true,
            "--rate-limits" => rate_limits = true,
            "--timeout" => match take().and_then(|v| v.parse().ok()) {
                Some(t) => timeout = t,
                None => return usage("--timeout needs a number of seconds"),
            },
            "--root" => match take() {
                Some(v) => root = v,
                None => return usage("--root needs a directory"),
            },
            "--openapi" => want_openapi = true,
            "--openapi-live" => match take() {
                Some(v) => live = Some(v),
                None => return usage("--openapi-live needs a file"),
            },
            "--openapi-diff" => {
                let (Some(old), Some(new)) = (args.get(i + 1), args.get(i + 2)) else {
                    return usage("--openapi-diff needs two files");
                };
                let (old_spec, new_spec) = match (read_json(old), read_json(new)) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => {
                        eprintln!("{e:#}");
                        return ExitCode::from(2);
                    }
                };
                let found = openapi_diff::breaking(&old_spec, &new_spec);
                if found.is_empty() {
                    println!("{new}: no breaking changes from {old}");
                    return ExitCode::SUCCESS;
                }
                println!("{} breaking change(s) from {old} to {new}:", found.len());
                for f in found {
                    println!("  {f}");
                }
                return ExitCode::from(1);
            }
            "--vectors" => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&vectors::generate()).expect("JSON")
                );
                return ExitCode::SUCCESS;
            }
            "--check-vectors" => {
                let Some(path) = take() else {
                    return usage("--check-vectors needs a file");
                };
                let checked = std::fs::read_to_string(&path)
                    .map_err(anyhow::Error::from)
                    .and_then(|t| Ok(serde_json::from_str(&t)?))
                    .and_then(|v| vectors::verify(&v));
                return match checked {
                    Ok(n) => {
                        println!("{path}: {n} vectors check out");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("{path}: {e:#}");
                        ExitCode::from(1)
                    }
                };
            }
            other => return usage(&format!("unknown argument {other}")),
        }
        i += 1;
    }
    if want_openapi {
        let (spec, _) = openapi::generate(std::path::Path::new(&root), env!("CARGO_PKG_VERSION"));
        print!("{}", openapi::to_text(&spec));
        return ExitCode::SUCCESS;
    }
    let Some(server) = server.filter(|s| !s.is_empty()) else {
        return usage("--server is required");
    };
    if let Some(file) = live {
        let spec = match read_json(&file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{e:#}");
                return ExitCode::from(2);
            }
        };
        return match openapi_live::check(&server, &spec, 80, setup_token.as_deref()) {
            Ok(o) => {
                for c in &o.checked {
                    println!("ok    {c}");
                }
                for u in &o.unavailable {
                    println!("skip  {u}");
                }
                for p in &o.problems {
                    println!("FAIL  {p}");
                }
                if o.problems.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(e) => {
                eprintln!("{e:#}");
                ExitCode::from(1)
            }
        };
    }
    let mut opts = Options::new(&server);
    opts.invites = invites;
    opts.rate_limits = rate_limits;
    opts.peer = peer.filter(|p| !p.is_empty());
    opts.setup_token = setup_token;
    opts.peer_setup_token = peer_setup_token;
    opts.timeout = Duration::from_secs(timeout.max(1));
    let report = run(&opts);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.to_json()).expect("JSON")
        );
    } else {
        print!("{}", report.to_text());
    }
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// A setup token as given, or read from the file it names.
fn read_token(v: &str) -> String {
    match std::fs::read_to_string(v) {
        Ok(t) if !v.starts_with("bfsetup_") => t.trim().to_string(),
        _ => v.trim().to_string(),
    }
}

fn read_json(path: &str) -> anyhow::Result<Value> {
    let text = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{path}: {e}"))
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("{msg}\n\n{USAGE}");
    ExitCode::from(2)
}
