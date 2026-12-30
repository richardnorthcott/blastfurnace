// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The admin API and the tests against real, throwaway servers. Runs when
//! BLASTFURNACE_SERVER_BIN names a built `blastfurnace-server`:
//!
//!   BLASTFURNACE_SERVER_BIN=../../target/debug/blastfurnace-server cargo test -p pyrometer-core

use pyrometer_core::api::{
    parse_address, Api, Fault, TeamAct, AREAS, HOSTING, REPEATS, SMS, TRANSLATE, UPKEEP,
};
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
    run(&["user", "add", "--handle", "ben"]);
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
        // Backups go under it.
        .env("HOME", dir.path())
        .env_remove("BLASTFURNACE_BACKUP_DIR")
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

#[tokio::test]
async fn defaults_and_versions() {
    let Some(bin) = bin() else { return };
    let s = start(&bin).await;
    let a = api(&s, Some(&s.key));
    if a.well_known().await.unwrap()["features"][UPKEEP].is_null() {
        eprintln!("skipped: this server has no admin.upkeep");
        return;
    }
    let up = a.upkeep().await.unwrap();
    assert_eq!(up["update"]["automatic"], false);
    assert!(
        up["restart"]["possible"] == true || up["restart"]["by_hand"].is_string(),
        "{up}"
    );
    let value = |v: &serde_json::Value, key: &str| {
        let l = v["settings"].as_array().unwrap();
        let f = l.iter().find(|f| f["key"] == key).unwrap();
        (f["value"].clone(), f["default"].clone())
    };

    a.set_setting("digest_hour", json!(6)).await.unwrap();
    let now = a.settings().await.unwrap();
    assert_eq!(value(&now, "digest_hour"), (json!(6), json!(9)));
    a.restore_setting("digest_hour", false).await.unwrap();
    let now = a.settings().await.unwrap();
    assert_eq!(value(&now, "digest_hour").0, 9);

    // One that may cut an admin off asks first and changes nothing yet.
    let there = "https://forge.example";
    a.set_setting("public_url", json!(there)).await.unwrap();
    let r = a.restore_setting("public_url", false).await;
    assert!(
        matches!(&r, Err(Fault::Confirm(c)) if c["warnings"][0]["why"].is_string()),
        "{r:?}"
    );
    let now = a.settings().await.unwrap();
    assert_eq!(value(&now, "public_url").0, there);
    a.restore_setting("public_url", true).await.unwrap();
    let now = a.settings().await.unwrap();
    // Unset, it reads as the address the server listens on.
    assert_ne!(value(&now, "public_url").0, there);

    // Restarting is a person's: the key is fine, the act isn't.
    let r = a
        .call(
            reqwest::Method::POST,
            "/v1/admin/restart",
            Some(json!({"confirm": true})),
        )
        .await;
    assert!(matches!(r, Err(Fault::Forbidden(_))), "{r:?}");
}

/// The team `id` in the list once `f` holds for it.
async fn team_when(a: &Api, id: &str, f: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    let mut last = json!(null);
    for _ in 0..240 {
        let l = a.teams().await.unwrap();
        let all = l["teams"].as_array().unwrap();
        last = all.iter().find(|t| t["id"] == id).unwrap().clone();
        if f(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("never: {last}");
}

#[tokio::test]
async fn a_hosted_team_from_new_to_paused() {
    let Some(bin) = bin() else { return };
    let s = start(&bin).await;
    let a = api(&s, Some(&s.key));
    if a.well_known().await.unwrap()["features"][HOSTING].is_null() {
        eprintln!("skipped: this server hosts no teams");
        return;
    }
    assert_eq!(a.teams().await.unwrap()["teams"][0]["main"], true);

    let made = a.new_team("Red", None).await.unwrap();
    assert!(made["setup_link"].as_str().unwrap().contains("/join/"));
    let id = made["team"]["id"].as_str().unwrap();
    let again = a.new_team("Red", None).await;
    assert!(matches!(again, Err(Fault::Answered(409, _))), "{again:?}");

    let t = team_when(&a, id, |t| {
        t["state"] == "running" && t["people"].is_number()
    })
    .await;
    assert_eq!(t["needs_admin"], true);
    // The main server's key opens nothing in the team.
    let theirs = Api::new(
        parse_address(t["url"].as_str().unwrap()).unwrap(),
        Some(s.key.clone()),
    )
    .unwrap();
    assert!(theirs.well_known().await.unwrap()["features"][HOSTING].is_null());
    let r = theirs.dashboard(false).await;
    assert!(matches!(r, Err(Fault::Refused(_))), "{r:?}");

    let link = a.team_do(id, TeamAct::SetupLink).await.unwrap();
    assert_ne!(link["setup_link"], made["setup_link"]);
    let listed = t["listed"] == true;
    a.list_team(id, !listed).await.unwrap();
    team_when(&a, id, |t| t["listed"] == !listed).await;
    a.team_do(id, TeamAct::Backup).await.unwrap();
    team_when(&a, id, |t| {
        t["backup"]["ok"] == true && t["backup"]["checked"] == true
    })
    .await;
    a.team_do(id, TeamAct::Restart).await.unwrap();
    team_when(&a, id, |t| {
        t["state"] == "running" && t["people"].is_number()
    })
    .await;
    a.team_do(id, TeamAct::Pause).await.unwrap();
    team_when(&a, id, |t| t["state"] == "paused").await;
}

#[tokio::test]
async fn a_member_limited_with_a_key() {
    let Some(bin) = bin() else { return };
    let s = start(&bin).await;
    let a = api(&s, Some(&s.key));
    if a.well_known().await.unwrap()["features"][AREAS].is_null() {
        eprintln!("skipped: this server limits nobody");
        return;
    }
    let choices = a.access().await.unwrap();
    assert!(choices["presets"][0]["areas"].is_array(), "{choices}");

    let l = a.members("be", None).await.unwrap();
    assert_eq!((&l["total"], &l["next"]), (&json!(1), &json!(null)));
    let ben = &l["members"][0];
    assert_eq!(
        (&ben["handle"], &ben["areas"]),
        (&json!("ben"), &json!(null))
    );
    let ben = ben["id"].as_str().unwrap();

    let only = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let r = a.set_access(ben, &only(&["support"]), false).await.unwrap();
    assert_eq!(r["areas"], json!(["support"]));
    let r = a
        .set_access(ben, &only(&["support", "calendar"]), false)
        .await;
    assert!(matches!(r, Err(Fault::Forbidden(_))), "{r:?}");
    let l = a.members("", None).await.unwrap();
    let l = l["members"].as_array().unwrap();
    let who = |h: &str| l.iter().find(|m| m["handle"] == h).unwrap();
    assert_eq!(who("ben")["areas"], json!(["support"]));

    let boss = who("boss")["id"].as_str().unwrap();
    let r = a.set_access(boss, &only(&["support"]), false).await;
    assert!(matches!(r, Err(Fault::Answered(400, _))), "{r:?}");

    let i = a.invite(Some(&only(&["calendar"]))).await.unwrap();
    assert_eq!(i["areas"], json!(["calendar"]));
    assert!(
        i["code"].is_string() && i["expires_in_days"].is_number(),
        "{i}"
    );
    assert!(a.invite(None).await.unwrap()["code"].is_string());
}

/// A stand-in that gives one answer, for what released servers don't do yet.
async fn canned(status: &str, body: serde_json::Value) -> (Api, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let asked = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut got = String::new();
        let mut buf = [0u8; 4096];
        while !got.contains("}") {
            let n = s.read(&mut buf).await.unwrap();
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        s.write_all((head + &body).as_bytes()).await.unwrap();
        got
    });
    let api = Api::new(parse_address(&url).unwrap(), Some("bfadm_x".into())).unwrap();
    (api, asked)
}

#[tokio::test]
async fn a_risky_default_asks_first() {
    let why = json!({"error": "confirm_needed: look", "code": "confirm_needed",
        "warnings": [{"key": "public_url", "why": "You reached the server there."}]});
    let (api, asked) = canned("409 Conflict", why.clone()).await;
    let r = api.restore_setting("public_url", false).await;
    assert_eq!(r, Err(Fault::Confirm(why)));
    let asked = asked.await.unwrap();
    assert!(asked.starts_with("POST /v1/admin/settings/restore "));
    assert!(asked.contains(r#"{"confirm":false,"keys":["public_url"]}"#));

    let (api, _) = canned("200 OK", json!({"restart_needed": true, "warnings": []})).await;
    let r = api.restore_setting("public_url", true).await.unwrap();
    assert_eq!(r["restart_needed"], true);
}

#[tokio::test]
async fn a_limit_names_the_workspaces_first() {
    let areas = ["support".to_string()];
    let still = json!({"error": "still in 1 other workspace", "code": "in_other_spaces",
        "spaces": [{"id": "s_1", "name": "Engine", "kind": "team", "blocked": null}], "can_leave": true});
    let (api, asked) = canned("409 Conflict", still.clone()).await;
    let r = api.set_access("p_1", &areas, false).await;
    assert_eq!(r, Err(Fault::Confirm(still)));
    let asked = asked.await.unwrap();
    assert!(asked.starts_with("PUT /v1/admin/members/p_1/access "));
    assert!(asked.contains(r#"{"areas":["support"]}"#));

    let no = json!({"error": "forbidden: a person gives access back", "code": "needs_person"});
    let (api, _) = canned("403 Forbidden", no).await;
    let r = api.set_access("p_1", &areas, true).await;
    assert_eq!(
        r,
        Err(Fault::Forbidden("a person gives access back".into()))
    );
}

#[tokio::test]
async fn an_id_from_a_server_stays_one_part_of_the_path() {
    let api = Api::new(parse_address("http://127.0.0.1:9").unwrap(), None).unwrap();
    for id in ["", "../keys", "a/b", "a?b", "a%2fb"] {
        let r = api.team_do(id, TeamAct::Pause).await;
        assert!(matches!(r, Err(Fault::Answered(..))), "{id}: {r:?}");
    }
}

fn setting<'a>(v: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    let l = v["settings"].as_array().unwrap();
    l.iter().find(|f| f["key"] == key).unwrap()
}

#[tokio::test]
async fn open_and_hidden_with_their_warnings() {
    let Some(bin) = bin() else { return };
    let s = start(&bin).await;
    let a = api(&s, Some(&s.key));
    if a.well_known().await.unwrap()["features"]["server.hidden"].is_null() {
        eprintln!("skipped: this server can't be hidden");
        return;
    }
    let before = a.settings().await.unwrap();
    let new = setting(&before, "registration");
    assert_eq!(
        (&new["value"], &new["restart"]),
        (&json!("invite"), &json!(false))
    );
    assert!(new["confirm"]["open"]
        .as_str()
        .unwrap()
        .contains("without an invite"));
    let hidden = setting(&before, "hidden");
    assert_eq!(
        (&hidden["value"], &hidden["default"]),
        (&json!(false), &json!(false))
    );
    assert!(hidden["confirm"]["true"].is_string());

    let r = a.set_setting("registration", json!("open")).await.unwrap();
    assert_eq!(r["restart_needed"], false);
    a.set_setting("hidden", json!(true)).await.unwrap();
    let now = a.settings().await.unwrap();
    assert_eq!(setting(&now, "registration")["value"], "open");
    assert_eq!(setting(&now, "hidden")["value"], true);
    assert_eq!(a.teams().await.unwrap()["teams"][0]["hidden"], true);
    for k in ["registration", "hidden"] {
        a.restore_setting(k, false).await.unwrap();
    }
    let now = a.settings().await.unwrap();
    assert_eq!(setting(&now, "registration")["value"], "invite");
    assert_eq!(setting(&now, "hidden")["value"], false);
    assert!(a.upkeep().await.unwrap()["needs"].is_array());
}

#[tokio::test]
async fn translation_texts_and_repeats() {
    let Some(bin) = bin() else { return };
    let s = start(&bin).await;
    let a = api(&s, Some(&s.key));
    let has = a.well_known().await.unwrap()["features"].take();
    let at_least = |f: &str, v: u64| has[f].as_u64().is_some_and(|n| n >= v);

    if at_least(TRANSLATE, 2) {
        let l = a.ai_providers().await.unwrap();
        for group in ["subscriptions", "local", "api_keys"] {
            assert!(l[group][0]["id"].is_string(), "{l}");
        }
        let t = a.translate_ai().await.unwrap();
        assert_eq!((&t["provider"], &t["has_key"]), (&json!(""), &json!(false)));
        let own = json!({"provider": "custom", "model": "small", "endpoint": "http://127.0.0.1:9/v1", "key": "made-up"});
        let t = a.set_translate_ai(&own).await.unwrap();
        assert_eq!(
            (&t["has_key"], &t["uses"]["on"]),
            (&json!(true), &json!(true))
        );
        // Without a key the server keeps its own.
        let own =
            json!({"provider": "custom", "model": "other", "endpoint": "http://127.0.0.1:9/v1"});
        assert_eq!(a.set_translate_ai(&own).await.unwrap()["has_key"], true);
        for p in ["off", ""] {
            let t = json!({"provider": p, "model": "", "endpoint": ""});
            let t = a.set_translate_ai(&t).await.unwrap();
            assert_eq!(
                (&t["uses"]["on"], &t["has_key"]),
                (&json!(false), &json!(false))
            );
        }
    } else {
        eprintln!("skipped: this server's translation has no AI of its own");
    }

    if at_least(SMS, 2) {
        let l = a.channels().await.unwrap();
        for kind in ["sms", "ntt_cpaas", "vonage", "plivo", "aws_sms", "solapi"] {
            let c = l.as_array().unwrap().iter().find(|c| c["kind"] == kind);
            assert_eq!(c.unwrap()["configured"], false, "{kind}");
        }
        // Off, it is saved without asking the provider.
        let new = json!({"enabled": false, "api_key": "k", "api_secret": "made-up", "from": "+15550100",
            "countries": ["+1"], "api_send": true, "opt_out": "provider"});
        let c = a.set_channel("vonage", &new).await.unwrap();
        assert_eq!(c["secrets_set"], json!(["api_secret"]));
        assert_eq!(c["config"]["countries"], json!(["+1"]));
        assert!(!c.to_string().contains("made-up"));
        let less = json!({"enabled": false, "countries": "", "opt_out": ""});
        let c = a.set_channel("vonage", &less).await.unwrap();
        assert!(c["config"]["countries"].is_null() && c["config"]["opt_out"].is_null());
        assert_eq!(c["secrets_set"], json!(["api_secret"]));
    } else {
        eprintln!("skipped: this server sends texts through one provider");
    }

    if at_least(REPEATS, 1) {
        let l = a.members("ben", None).await.unwrap();
        let ben = l["members"][0]["id"].as_str().unwrap();
        assert_eq!(a.pause_repeats(ben).await.unwrap()["paused"], 0);
    } else {
        eprintln!("skipped: nothing repeats on this server");
    }
}
