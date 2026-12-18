// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace-conformance --server <url>`: check a Blastfurnace server
//! against the protocol spec, over HTTP, as any client would.

use blastfurnace_conformance::{run, vectors, Options};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
blastfurnace-conformance: check a Blastfurnace server against the protocol spec

Usage:
  blastfurnace-conformance --server <url> [--invite <code>]... [--peer <url>] [--json] [--timeout <seconds>] [--rate-limits]
  blastfurnace-conformance --vectors
  blastfurnace-conformance --check-vectors <file>

  --server <url>        The server to check, such as http://127.0.0.1:8640.
                        It makes accounts, spaces and posts: use a test server.
                        As the admin of a server with no mail set up, it
                        sets a test mail domain and email channel.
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
            "--json" => json = true,
            "--rate-limits" => rate_limits = true,
            "--timeout" => match take().and_then(|v| v.parse().ok()) {
                Some(t) => timeout = t,
                None => return usage("--timeout needs a number of seconds"),
            },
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
    let Some(server) = server.filter(|s| !s.is_empty()) else {
        return usage("--server is required");
    };
    let mut opts = Options::new(&server);
    opts.invites = invites;
    opts.rate_limits = rate_limits;
    opts.peer = peer.filter(|p| !p.is_empty());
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

fn usage(msg: &str) -> ExitCode {
    eprintln!("{msg}\n\n{USAGE}");
    ExitCode::from(2)
}
