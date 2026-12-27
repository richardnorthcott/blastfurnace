// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The admin API and the tests against real, throwaway servers. Runs when
//! BLASTFURNACE_SERVER_BIN names a built `blastfurnace-server`:
//!
//!   BLASTFURNACE_SERVER_BIN=../../target/debug/blastfurnace-server cargo test -p pyrometer-core

use pyrometer_core::api::{parse_address, Api, Fault};
use pyrometer_core::checks::{self, Check, MessageTest, Outcome};
use serde_json::json;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    url: String,
    key: String,
    _dir: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn bin() -> Option<PathBuf> {
    let b = std::env::var_os("BLASTFURNACE_SERVER_BIN").map(PathBuf::from);
    if b.is_none() {
        eprintln!("skipped: BLASTFURNACE_SERVER_BIN isn't set");
    }
    b
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port()
}

async fn start(bin: &PathBuf) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let o = Command::new(bin)
            .arg("--data")
            .arg(dir.path())
            .args(args)
            .env("BLASTFURNACE_PASSWORD", "throwaway test password 7")
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    run(&["admin", "create", "--handle", "boss"]);
    let key = run(&["admin-key", "--name", "Pyrometer"])
        .split_whitespace()
        .find(|w| w.starts_with("bfadm_"))
        .unwrap()
        .to_string();
    let listen = format!("127.0.0.1:{}", free_port());
    let child = Command::new(bin)
        .arg("--data")
        .arg(dir.path())
        .args(["serve", "--listen", &listen, "--name", "Throwaway"])
        .args(["--no-bonjour", "--tailscale", "off"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let s = Server {
        child,
        url: format!("http://{listen}"),
        key,
        _dir: dir,
    };
    let a = api(&s, None);
    for _ in 0..120 {
        if a.well_known().await.is_ok() {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the server didn't start");
}

fn api(s: &Server, key: Option<&str>) -> Api {
    Api::new(parse_address(&s.url).unwrap(), key.map(Into::into)).unwrap()
}
fn outcome(l: &[Check], id: &str) -> Outcome {
    l.iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("no {id} in {l:#?}"))
        .outcome
}

#[tokio::test]
async fn a_healthy_server_a_wrong_key_and_a_stopped_server() {
    let Some(bin) = bin() else { return };
    let mut s = start(&bin).await;
    let good = api(&s, Some(&s.key));

    let r = checks::run(&good, MessageTest::default(), |_| {}).await;
    for id in [
        "address",
        "connect",
        "answers",
        "key",
        "strangers",
        "clock",
        "health",
        "latency",
        "together",
        "database",
    ] {
        assert_eq!(
            outcome(&r.checks, id),
            Outcome::Pass,
            "{id}: {:#?}",
            r.checks
        );
    }
    assert_eq!(outcome(&r.checks, "message"), Outcome::Skip);
    // A new server keeps its key beside its data, and says so.
    assert_eq!(
        outcome(&r.checks, "alert-key_beside_database"),
        Outcome::Warn
    );
    assert!(!r.checks.iter().any(|c| c.outcome == Outcome::Fail));

    assert!(good.dashboard(true).await.unwrap()["history"].is_object());
    assert!(good.logs("info", 10).await.unwrap().is_array());
    good.set_setting("digest_hour", json!(7)).await.unwrap();
    let st = good.settings().await.unwrap();
    let hour = st["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "digest_hour")
        .unwrap();
    assert_eq!(hour["value"], 7);

    let bad = api(&s, Some("bfadm_wrong"));
    assert!(matches!(bad.dashboard(false).await, Err(Fault::Refused(_))));
    let r = checks::run(&bad, MessageTest::default(), |_| {}).await;
    assert_eq!(outcome(&r.checks, "key"), Outcome::Fail);
    assert_eq!(outcome(&r.checks, "answers"), Outcome::Pass);

    s.child.kill().unwrap();
    s.child.wait().unwrap();
    assert!(matches!(
        good.dashboard(false).await,
        Err(Fault::Unreachable(_))
    ));
    let r = checks::run(&good, MessageTest::default(), |_| {}).await;
    assert_eq!(outcome(&r.checks, "connect"), Outcome::Fail);
    assert_eq!(outcome(&r.checks, "answers"), Outcome::Skip);
}

#[test]
fn addresses() {
    let ok = |a: &str| parse_address(a).unwrap().to_string();
    assert_eq!(ok("bf.example.com"), "https://bf.example.com/");
    assert_eq!(
        ok(" https://bf.example.com:8640/dashboard?x#y "),
        "https://bf.example.com:8640/"
    );
    assert_eq!(ok("http://127.0.0.1:8640"), "http://127.0.0.1:8640/");
    assert_eq!(ok("http://[::1]:8640"), "http://[::1]:8640/");
    for bad in [
        "",
        "http://bf.example.com",
        "http://192.168.1.4:8640",
        "https://me:pw@bf.example.com",
        "ftp://bf.example.com",
        "http://localhost.example.com",
    ] {
        assert!(parse_address(bad).is_err(), "{bad}");
    }
}
