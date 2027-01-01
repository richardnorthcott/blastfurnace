// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: a real server on a loopback port, two clients.

use super::*;
use serde_json::json;

pub(crate) fn start_server() -> (String, tempfile::TempDir) {
    start_server_on(tempfile::tempdir().unwrap())
}

/// A server on a database already in `dir` (`server.db`), as an upgrade
/// opens it.
pub(crate) fn start_server_on(dir: tempfile::TempDir) -> (String, tempfile::TempDir) {
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    note_setup(&srv, &format!("http://{addr}"));
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), dir)
}

/// The setup tokens of the servers these tests start, by URL. The first
/// registration on each uses it and so becomes the server admin, as on a
/// real server (`blastfurnace_server::setup`).
fn setup_tokens() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

/// Makes a test server's setup token and keeps it for registering at `url`.
pub(crate) fn note_setup(srv: &blastfurnace_server::Shared, url: &str) {
    let t = srv
        .with_store(|s| blastfurnace_server::setup::issue_at(s, blastfurnace_proto::now_ms()))
        .unwrap();
    setup_tokens()
        .lock()
        .unwrap()
        .insert(url.trim_end_matches('/').to_string(), t);
}

/// A `register` request with its server's setup token added (the server
/// ignores it once it has an admin).
pub(crate) fn with_setup(mut req: serde_json::Value) -> serde_json::Value {
    if req["action"] == "register" && req.get("setup_token").is_none() {
        let url = req["server"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        if let Some(t) = setup_tokens().lock().unwrap().get(&url) {
            req["setup_token"] = json!(t);
        }
    }
    req
}

pub(crate) fn client(dir: &tempfile::TempDir, name: &str) -> Client {
    Client::open(&dir.path().join(name), &[3u8; 32]).unwrap()
}

/// For the tests' own requests: waits long enough for a busy machine, where
/// reqwest's 30 seconds run out.
pub(crate) fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap()
}

/// The code a sign-in page shows ("… Blastfurnace: 123 456").
pub(crate) fn shown_code(page: &str) -> String {
    let at = page.find("Blastfurnace: ").expect("a code on the page") + 14;
    page[at..]
        .chars()
        .take(7)
        .filter(char::is_ascii_digit)
        .collect()
}

pub(crate) fn http_get(url: impl reqwest::IntoUrl) -> reqwest::Result<reqwest::blocking::Response> {
    http().get(url).send()
}

pub(crate) fn ok(c: &Client, req: serde_json::Value) -> serde_json::Value {
    let req = with_setup(req);
    let out: serde_json::Value = serde_json::from_str(&c.call_json(&req.to_string())).unwrap();
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

pub(crate) fn err(c: &Client, req: serde_json::Value) -> serde_json::Value {
    let req = with_setup(req);
    let out: serde_json::Value = serde_json::from_str(&c.call_json(&req.to_string())).unwrap();
    assert_eq!(out["ok"], false, "{req} -> {out}");
    out
}

#[test]
fn two_people_collaborate() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");

    let reg = ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    assert_eq!(reg["admin"], true);
    // Weak passwords are refused.
    err(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "password": "short"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );

    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed", "project": true}),
    );
    let space = sp["space"].as_str().unwrap().to_string();
    assert_eq!(sp["pending"], false);
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    let p = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Build fails after the SQLCipher bump",
        "type": "question", "body": "Log:\n```\nld: library not found\n```"}),
    );
    let post = p["post"].as_str().unwrap().to_string();

    // Ken syncs, sees the post (with history from before he joined), replies and mentions Aiko.
    ok(&ken, json!({"action": "sync"}));
    let feed = ok(&ken, json!({"action": "feed"}));
    assert_eq!(feed[0]["id"], post.as_str());
    assert_eq!(feed[0]["post_type"], "question");
    let c1 = ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "Same on CI. @aiko which cache?"}),
    );
    let c1 = c1["comment"].as_str().unwrap().to_string();

    // Aiko gets a notification and the post needs her.
    let sync = ok(&aiko, json!({"action": "sync"}));
    let notes = sync["notifications"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["title"].as_str().unwrap().contains("mentioned you")),
        "{sync}"
    );
    let lanes = ok(&aiko, json!({"action": "lanes"}));
    assert_eq!(lanes["needs_you"][0]["card"]["id"], post.as_str());

    ok(
        &aiko,
        json!({"action": "comment", "post": post, "parent": c1, "body": "The SPM one. Fix:\n```diff\n-old\n+new\n```"}),
    );
    ok(
        &aiko,
        json!({"action": "task", "post": post, "comment": c1, "title": "Clear the cache key", "owner": "ken", "priority": 2}),
    );
    ok(&ken, json!({"action": "sync"}));
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert_eq!(tree["comments"].as_array().unwrap().len(), 2);
    assert_eq!(tree["comments"][1]["depth"], 1);
    assert_eq!(tree["comments"][1]["blocks"][0]["diff"], true);
    let tasks = ok(&ken, json!({"action": "tasks", "mine": true}));
    assert_eq!(tasks[0]["title"], "Clear the cache key");
    ok(
        &ken,
        json!({"action": "task_status", "task": tasks[0]["id"], "status": "done"}),
    );

    // Ken can't edit Aiko's post: the server refuses and the app says why.
    let e = err(
        &ken,
        json!({"action": "edit_post", "post": post, "title": "mine now"}),
    );
    assert_eq!(e["code"], "forbidden");

    // Search works on both sides, including code.
    assert_eq!(
        ok(
            &ken,
            json!({"action": "search", "query": "library not found"})
        )
        .as_array()
        .unwrap()
        .len(),
        1
    );

    // Branch the sub-thread into its own post.
    let b = ok(
        &aiko,
        json!({"action": "branch", "post": post, "comment": c1, "title": "CI cache cleanup", "move": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    let t2 = ok(&ken, json!({"action": "tree", "post": b["post"]}));
    assert_eq!(t2["card"]["title"], "CI cache cleanup");
    assert_eq!(t2["comments"].as_array().unwrap().len(), 1);

    // A third device can't send events as Ken.
    let status = ok(&ken, json!({"action": "status"}));
    assert_eq!(status["security_warnings"], 0);
    assert_eq!(status["pending"], 0);

    // Signing out with erase leaves nothing readable behind.
    ok(&ken, json!({"action": "sign_out", "erase": true}));
    assert_eq!(err(&ken, json!({"action": "feed"}))["code"], "signed_out");
}

#[test]
fn offline_outbox_then_send() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let a = client(&dir, "a");
    ok(
        &a,
        json!({"action": "register", "server": url, "handle": "solo", "password": "a long enough password"}),
    );
    let sp = ok(&a, json!({"action": "create_space", "name": "Notes"}));
    let p = ok(
        &a,
        json!({"action": "post", "space": sp["space"], "title": "Offline test"}),
    );
    // Point the session at a dead port to simulate being offline.
    let mut sess = a.session().unwrap().unwrap();
    let good = sess.server.clone();
    sess.server = "http://127.0.0.1:9".into();
    a.with_store(|s| s.meta_set("session", &serde_json::to_string(&sess)?))
        .unwrap();
    let c = ok(
        &a,
        json!({"action": "comment", "post": p["post"], "body": "written on the train"}),
    );
    assert_eq!(c["pending"], true);
    let tree = ok(&a, json!({"action": "tree", "post": p["post"]}));
    assert_eq!(tree["pending"][0]["body"], "written on the train");
    assert_eq!(err(&a, json!({"action": "sync"}))["code"], "offline");
    // Back online.
    sess.server = good;
    a.with_store(|s| s.meta_set("session", &serde_json::to_string(&sess)?))
        .unwrap();
    let s = ok(&a, json!({"action": "sync"}));
    assert_eq!(s["pushed"], 1);
    let tree = ok(&a, json!({"action": "tree", "post": p["post"]}));
    assert_eq!(tree["comments"][0]["body"], "written on the train");
    assert_eq!(tree["pending"].as_array().unwrap().len(), 0);
}

#[test]
fn server_addresses() {
    assert_eq!(
        normalize_server("blastfurnace.example.com").unwrap(),
        "https://blastfurnace.example.com"
    );
    assert_eq!(
        normalize_server("localhost:8640").unwrap(),
        "http://localhost:8640"
    );
    assert!(normalize_server("http://blastfurnace.example.com").is_err());
    assert!(normalize_server("ftp://x").is_err());
}

#[test]
fn every_action_is_documented() {
    // Ignore line breaks and indentation, so rustfmt's layout doesn't matter.
    let src: String = include_str!("actions.rs")
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    for (a, _, _) in ACTIONS {
        assert!(
            src.contains(&format!("\"{a}\" =>"))
                || src.contains(&format!("| \"{a}\""))
                || src.contains(&format!("\"{a}\" |")),
            "{a} has no handler"
        );
    }
}

/// Send a Gitea-style delivery, signed (or not) with the hook's secret.
pub(crate) fn deliver(
    base: &str,
    hook_url: &str,
    secret: Option<&str>,
    event: &str,
    body: &serde_json::Value,
) -> reqwest::StatusCode {
    use hmac::{Hmac, Mac};
    let path = &hook_url[hook_url.find("/hooks/").unwrap()..];
    let raw = body.to_string();
    let mut req = crate::tests::http()
        .post(format!("{base}{path}"))
        .header("content-type", "application/json")
        .header("x-gitea-event", event)
        .body(raw.clone());
    if let Some(secret) = secret {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(raw.as_bytes());
        req = req.header(
            "x-gitea-signature",
            hex::encode(mac.finalize().into_bytes()),
        );
    }
    req.send().unwrap().status()
}

#[test]
fn forge_pull_request_becomes_a_post() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea"}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap(),
        hook["secret"].as_str().unwrap(),
    );

    let pr = |action: &str, sha: &str, merged: bool| {
        json!({"action": action, "number": 42,
            "repository": {"full_name": "enfour/butter", "html_url": "https://git.example/enfour/butter"}, "sender": {"login": "ken"},
            "pull_request": {"number": 42, "title": "Fix duplicate sends", "body": "Records the id before DATA.",
                "html_url": "https://git.example/enfour/butter/pulls/42", "merged": merged,
                "user": {"login": "ken"}, "merged_by": {"login": "aiko"},
                "head": {"ref": "fix/outbox", "sha": sha}, "base": {"ref": "main"}}})
    };
    // Unsigned and wrongly signed deliveries are refused and change nothing.
    assert_eq!(
        deliver(
            &url,
            hook_url,
            None,
            "pull_request",
            &pr("opened", "aaaa", false)
        ),
        403
    );
    assert_eq!(
        deliver(
            &url,
            hook_url,
            Some("wrong secret"),
            "pull_request",
            &pr("opened", "aaaa", false)
        ),
        403
    );

    assert!(deliver(
        &url,
        hook_url,
        Some(secret),
        "pull_request",
        &pr("opened", "aaaa1111bbbb", false)
    )
    .is_success());
    assert!(deliver(
        &url,
        hook_url,
        Some(secret),
        "pull_request",
        &pr("synchronized", "cccc2222dddd", false)
    )
    .is_success());
    assert!(deliver(
        &url,
        hook_url,
        Some(secret),
        "pull_request",
        &pr("closed", "cccc2222dddd", true)
    )
    .is_success());

    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let posts = feed["posts"]
        .as_array()
        .or(feed.as_array())
        .unwrap()
        .clone();
    assert_eq!(posts.len(), 1, "one post for the PR: {feed}");
    let card = &posts[0];
    assert_eq!(card["post_type"], "change");
    assert_eq!(card["state"], "resolved");
    assert!(card["title"]
        .as_str()
        .unwrap()
        .starts_with("enfour/butter#42"));
    let tree = ok(&aiko, json!({"action": "tree", "post": card["id"]}));
    let notes: Vec<String> = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(notes.iter().any(|b| b.contains("cccc2222dd")), "{notes:?}");
    assert!(
        notes
            .iter()
            .any(|b| b.starts_with("Merged into `main` by aiko")),
        "{notes:?}"
    );
    assert_eq!(tree["card"]["author"]["handle"], "furnace");

    // The Forges section: a forge on this device, with the repository the
    // delivery named filed under it, and pages to open.
    ok(
        &aiko,
        json!({"action": "add_forge", "kind": "gitea", "url": "https://git.example", "name": "Enfour Gitea"}),
    );
    err(
        &aiko,
        json!({"action": "add_forge", "kind": "gitea", "url": "http://git.example"}),
    );
    let f = ok(&aiko, json!({"action": "forges"}));
    let forge = &f["forges"][0];
    assert_eq!(
        forge["pages"]["settings"],
        "https://git.example/user/settings"
    );
    let repo = &forge["repos"][0];
    assert_eq!(repo["repo"], "enfour/butter");
    assert_eq!(repo["space_name"], "Butter");
    assert_eq!(
        repo["pages"]["new_hook"],
        "https://git.example/enfour/butter/settings/hooks/gitea/new"
    );
    assert!(
        repo.get("secret").is_none() || repo["secret"].is_null(),
        "secrets never listed"
    );

    // A hook made for a known repository says where to paste it.
    let h2 = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "github", "repo_url": "https://github.com/enfour/syrup"}),
    );
    assert_eq!(
        h2["new_hook_page"],
        "https://github.com/enfour/syrup/settings/hooks/new"
    );
    let f = ok(&aiko, json!({"action": "forges"}));
    assert_eq!(f["other_repos"][0]["repo"], "enfour/syrup");

    // Disconnecting stops deliveries.
    ok(
        &aiko,
        json!({"action": "disconnect_forge", "hook": hook["id"]}),
    );
    assert_eq!(
        deliver(
            &url,
            hook_url,
            Some(secret),
            "pull_request",
            &pr("reopened", "cccc2222dddd", false)
        ),
        404
    );
    let fid = f["forges"][0]["id"].clone();
    ok(&aiko, json!({"action": "remove_forge", "forge": fid}));
    assert_eq!(
        ok(&aiko, json!({"action": "forges"}))["forges"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn server_and_app_agree_on_version_and_features() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let a = client(&dir, "a");
    let info = ok(&a, json!({"action": "server_info", "server": url}));
    assert_eq!(info["protocol"], "blastfurnace");
    assert!(info["software"]
        .as_str()
        .unwrap()
        .starts_with("blastfurnace-server/"));
    assert_eq!(info["features"]["posts"], 1);
    ok(
        &a,
        json!({"action": "register", "server": url, "handle": "solo", "password": "a long enough password"}),
    );
    let c = ok(&a, json!({"action": "capabilities"}));
    assert_eq!(c["fresh"], true);
    assert_eq!(
        c["agreement"]["version"],
        blastfurnace_proto::PROTOCOL_VERSION
    );
    assert_eq!(c["agreement"]["features"]["bellows"], 1);
    // A sync notices nothing new while the server stays the same.
    let s = ok(&a, json!({"action": "sync"}));
    assert_eq!(s["capabilities_changed"], false);
    // A changed digest (an upgraded server) is picked up on the next sync.
    a.with_store(|s| s.meta_set("capabilities_digest", "old"))
        .unwrap();
    let s = ok(&a, json!({"action": "sync"}));
    assert_eq!(s["capabilities_changed"], true);
}

#[test]
fn bellows_digest_arrives_as_a_message_from_furnace() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    );
    let space = sp["space"].as_str().unwrap().to_string();
    let p = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Glaze test plan"}),
    );
    let post = p["post"].as_str().unwrap().to_string();
    // Quiet hours, so this one waits for the digest; one set for a certain
    // time comes at that time all the same.
    let now_min = (blastfurnace_proto::now_ms() / 60_000) % 1440;
    let hm = |m: i64| {
        format!(
            "{:02}:{:02}",
            m.rem_euclid(1440) / 60,
            m.rem_euclid(1440) % 60
        )
    };
    ok(
        &aiko,
        json!({"action": "bellows_me", "quiet_start": hm(now_min - 60), "quiet_end": hm(now_min + 60), "tz_offset": 0}),
    );
    let at = blastfurnace_proto::now_ms() + 1_000;
    ok(
        &aiko,
        json!({"action": "remind", "post": post, "kind": "until_resolved", "every_minutes": 60, "text": "check the glaze results", "at": at}),
    );
    // Digest hour 0: the digest is due as soon as anything is waiting.
    // Each change says the zone too (this device's when left out), so the
    // quiet hours above stay in UTC wherever the test runs.
    ok(
        &aiko,
        json!({"action": "bellows_me", "digest_hour": 0, "tz_offset": 0}),
    );
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    // The server's own two-second round may fire it first; either way it
    // goes to the digest, and the digest goes out.
    ok(&aiko, json!({"action": "bellows_tick"}));
    let b = ok(&aiko, json!({"action": "bellows"}));
    assert_eq!(b["nudges"][0]["delivered"], "digest_sent", "{b}");
    // Only once a day.
    let t = ok(&aiko, json!({"action": "bellows_tick"}));
    assert_eq!(t["digests_sent"], 0, "{t}");

    ok(&aiko, json!({"action": "sync"}));
    let spaces = ok(&aiko, json!({"action": "spaces"}));
    let dm = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "dm")
        .unwrap_or_else(|| panic!("no DM from @furnace: {spaces}"));
    let feed = ok(&aiko, json!({"action": "feed", "space": dm["id"]}));
    let title = feed[0]["title"].as_str().unwrap();
    assert!(title.starts_with("Your Bellows digest"), "{title}");
    let tree = ok(&aiko, json!({"action": "tree", "post": feed[0]["id"]}));
    let body = tree["body"].as_str().unwrap_or_else(|| panic!("{tree}"));
    assert!(
        body.contains("check the glaze results") && body.contains(&post),
        "{body}"
    );
    let b = ok(&aiko, json!({"action": "bellows"}));
    assert_eq!(b["nudges"][0]["delivered"], "digest_sent");
}

#[test]
fn reminder_fires_when_the_build_turns_red() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea"}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap(),
        hook["secret"].as_str().unwrap(),
    );
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let opened = json!({"action": "opened", "number": 7,
        "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
        "pull_request": {"number": 7, "title": "Faster search", "html_url": "https://git.example/enfour/butter/pulls/7",
            "user": {"login": "ken"}, "head": {"ref": "fast-search", "sha": sha}, "base": {"ref": "main"}}});
    assert_eq!(
        deliver(&url, hook_url, Some(secret), "pull_request", &opened),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let post = ok(&aiko, json!({"action": "feed", "space": space}))[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // One reminder for this pull request, one for a commit it never builds.
    let mine = ok(
        &aiko,
        json!({"action": "remind", "post": post, "kind": "when_build", "ref": "enfour/butter#7", "text": "look at the search build"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "remind", "post": post, "kind": "when_build", "ref": "fedcba9876", "text": "another commit"}),
    );
    // Not fired by the clock.
    let t = ok(&aiko, json!({"action": "bellows_tick"}));
    assert_eq!(t["in_digest"], 0, "{t}");

    let status = json!({"sha": sha, "state": "failure", "context": "ci/test", "target_url": "https://ci.example/1",
        "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ci"}});
    assert_eq!(
        deliver(&url, hook_url, Some(secret), "status", &status),
        200
    );

    let b = ok(&aiko, json!({"action": "bellows"}));
    let why = b["nudges"][0]["why"]
        .as_str()
        .unwrap_or_else(|| panic!("{b}"));
    assert!(
        why.contains("build failed: ci/test") && why.contains("look at the search build"),
        "{why}"
    );
    let active: Vec<&str> = b["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(!active.contains(&mine.as_str()) && active.len() == 1, "{b}");
}

/// A stand-in forge API: answers every request with 201 and records it.
fn mock_forge() -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let (method, path) = (
                parts.next().unwrap_or("").to_string(),
                parts.next().unwrap_or("").to_string(),
            );
            let (mut len, mut auth) = (0usize, String::new());
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap_or((h, ""));
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => len = v.trim().parse().unwrap_or(0),
                    "authorization" => auth = v.trim().to_string(),
                    _ => {}
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            log.lock()
                .unwrap()
                .push(json!({"method": method, "path": path, "auth": auth,
                "body": serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default()}));
            let out = r#"{"id":555,"html_url":"https://git.example/c/555"}"#;
            let _ = write!(stream, "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}", out.len());
        }
    });
    (base, seen)
}

#[test]
fn act_on_a_pull_request_from_its_post() {
    let (url, _sd) = start_server();
    let (forge, seen) = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea", "repo_url": format!("{forge}/enfour/butter")}),
    );
    let (hook_id, hook_url, secret) = (
        hook["id"].as_str().unwrap().to_string(),
        hook["url"].as_str().unwrap(),
        hook["secret"].as_str().unwrap(),
    );
    let opened = json!({"action": "opened", "number": 7,
        "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
        "pull_request": {"number": 7, "title": "Faster search", "html_url": format!("{forge}/enfour/butter/pulls/7"),
            "user": {"login": "ken"}, "head": {"ref": "fast-search", "sha": "abc"}, "base": {"ref": "main"}}});
    assert_eq!(
        deliver(&url, hook_url, Some(secret), "pull_request", &opened),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let post = ok(&aiko, json!({"action": "feed", "space": space}))[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // No token anywhere yet.
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "comment", "body": "Looks good"}),
    );
    assert!(e["error"].to_string().contains("token"), "{e}");

    // With the connection's token, the comment says who wrote it.
    ok(
        &aiko,
        json!({"action": "forge_connection_token", "hook": hook_id, "token": "connection-token-1"}),
    );
    let r = ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "comment", "body": "Looks good"}),
    );
    assert_eq!(r["as"], "the connection");
    {
        let s = seen.lock().unwrap();
        let c = &s[0];
        assert_eq!(c["method"], "POST");
        assert_eq!(c["path"], "/api/v1/repos/enfour/butter/issues/7/comments");
        assert_eq!(c["auth"], "token connection-token-1");
        assert_eq!(
            c["body"]["body"],
            "**Aiko** (from Blastfurnace):\n\nLooks good"
        );
    }

    // The forge reports that comment back: it isn't echoed into the thread.
    let before = ok(&aiko, json!({"action": "tree", "post": post}))["comments"]
        .as_array()
        .map_or(0, |c| c.len());
    let echo = json!({"action": "created", "repository": {"full_name": "enfour/butter"}, "sender": {"login": "aiko"},
        "issue": {"number": 7, "pull_request": {}}, "comment": {"id": 555, "body": "Looks good"}});
    assert_eq!(
        deliver(&url, hook_url, Some(secret), "issue_comment", &echo),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let after = ok(&aiko, json!({"action": "tree", "post": post}))["comments"]
        .as_array()
        .map_or(0, |c| c.len());
    assert_eq!(before, after);

    // With her own token, she acts as herself.
    let host = forge.trim_start_matches("http://").to_string();
    ok(
        &aiko,
        json!({"action": "forge_token", "host": forge, "token": "aiko-own-token"}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "forge_tokens"}))[0]["host"],
        host.as_str()
    );
    let r = ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "close"}),
    );
    assert_eq!(r["as"], "you");
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "label", "labels": ["search", "perf"]}),
    );
    let s = seen.lock().unwrap();
    assert_eq!(s[1]["method"], "PATCH");
    assert_eq!(s[1]["path"], "/api/v1/repos/enfour/butter/issues/7");
    assert_eq!(s[1]["auth"], "token aiko-own-token");
    assert_eq!(s[1]["body"], json!({"state": "closed"}));
    assert_eq!(s[2]["body"], json!({"labels": ["search", "perf"]}));
}

#[test]
fn cards_on_posts_and_forge_changes() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // Anyone (an agent, say) can post a card; a bad one is refused before it's signed.
    let card = json!({"kind": "deploy", "title": "Staging deploy",
        "fields": [{"label": "Version", "value": "0.6.0"}],
        "actions": [{"id": "ok", "label": "Looks good", "action": "react", "params": {"emoji": "👍"}}]});
    let p = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Deploying", "card": card}),
    );
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    assert_eq!(feed[0]["id"], p["post"]);
    assert_eq!(feed[0]["card"], card);
    err(
        &aiko,
        json!({"action": "post", "space": space, "title": "x", "card": {"kind": "bad kind!", "title": "x"}}),
    );
    let c = ok(
        &aiko,
        json!({"action": "comment", "post": p["post"], "body": "Done", "card": {"kind": "build", "title": "Build 12 passed"}}),
    );
    let tree = ok(&aiko, json!({"action": "tree", "post": p["post"]}));
    assert_eq!(tree["comments"][0]["id"], c["comment"]);
    assert_eq!(tree["comments"][0]["card"]["title"], "Build 12 passed");

    // A pull request's post gets a card whose buttons act on the forge.
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea"}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap(),
        hook["secret"].as_str().unwrap(),
    );
    let pr = |action: &str| {
        json!({"action": action, "number": 9, "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
            "pull_request": {"number": 9, "title": "Threads", "html_url": "https://git.example/enfour/butter/pulls/9", "merged": false,
                "user": {"login": "ken"}, "head": {"ref": "threads", "sha": "abc"}, "base": {"ref": "main"}}})
    };
    assert_eq!(
        deliver(&url, hook_url, Some(secret), "pull_request", &pr("opened")),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let post = feed[0]["id"].as_str().unwrap().to_string();
    let card = &feed[0]["card"];
    assert_eq!(card["kind"], "pull_request");
    assert_eq!(card["title"], "enfour/butter#9");
    assert_eq!(
        card["fields"][0],
        json!({"label": "State", "value": "Open"})
    );
    let ids: Vec<&str> = card["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "comment",
            "approve",
            "request_changes",
            "merge",
            "label",
            "close"
        ]
    );
    assert_eq!(
        card["actions"][5]["params"],
        json!({"do": "close", "post": post})
    );

    assert_eq!(
        deliver(&url, hook_url, Some(secret), "pull_request", &pr("closed")),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let card = &tree["card"]["card"];
    assert_eq!(card["fields"][0]["value"], "Closed", "{tree}");
    assert_eq!(card["actions"][1]["id"], "reopen");
    // Updating the card isn't an edit of the post's text.
    assert!(tree["edited_at"].is_null(), "{tree}");
}

#[test]
fn read_state_follows_you_across_devices() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let mac = client(&dir, "aiko-mac");
    let phone = client(&dir, "aiko-phone");
    let ken = client(&dir, "ken");
    ok(
        &mac,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &phone,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &mac,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &mac,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let post = ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Kiln schedule"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let unread = |c: &Client| {
        ok(c, json!({"action": "sync"}));
        ok(c, json!({"action": "feed", "space": space}))[0]["unread"].clone()
    };
    assert_eq!(unread(&mac), true);
    assert_eq!(unread(&phone), true);

    // Read on the Mac: read on the phone too.
    ok(&mac, json!({"action": "mark_read", "post": post}));
    assert_eq!(unread(&mac), false);
    assert_eq!(unread(&phone), false);

    // Marked unread and snoozed on the phone, later: so on the Mac too.
    std::thread::sleep(std::time::Duration::from_millis(5));
    ok(&phone, json!({"action": "mark_unread", "post": post}));
    let until = blastfurnace_proto::now_ms() + 3_600_000;
    ok(
        &phone,
        json!({"action": "snooze", "post": post, "until": until}),
    );
    ok(
        &phone,
        json!({"action": "follow", "post": post, "on": false}),
    );
    ok(&phone, json!({"action": "sync"}));
    ok(&mac, json!({"action": "sync"}));
    // (A snoozed post leaves the feed, so look at the Mac's own records.)
    let (seen, snoozed, followed): (i64, Option<i64>, Option<bool>) = mac
        .with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT seen_seq, snoozed_until, followed FROM readstate WHERE post = ?1",
                [&post],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!((seen, snoozed, followed), (0, Some(until), Some(false)));

    // Ken never sees Aiko's marks.
    ok(&ken, json!({"action": "sync"}));
    let r = ken.with_store(|s| s.meta_get("readstate_rev")).unwrap();
    assert!(r.is_none() || r.as_deref() == Some("0"), "{r:?}");
}

#[test]
fn a_browser_signs_its_own_posts_and_reads_through_views() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let mac = client(&dir, "aiko-mac");
    let ken = client(&dir, "ken");
    ok(
        &mac,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &mac,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();

    // The browser: its own key, from the same code the page runs as WebAssembly.
    let web = |r: serde_json::Value| blastfurnace_wasm::call(&r).unwrap();
    let key = web(json!({"fn": "generate"}));
    let http = crate::tests::http();
    let login: serde_json::Value = http
        .post(format!("{url}/v1/login"))
        .json(
            &json!({"handle": "aiko", "password": "correct horse battery",
            "device": {"public": key["public"], "name": "Web browser"}}),
        )
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(login["device"], key["device"]);
    let token = login["token"].as_str().unwrap().to_string();
    let account = login["account"]["id"].as_str().unwrap().to_string();
    let get = |path: &str, token: &str| -> (u16, serde_json::Value) {
        let r = http
            .get(format!("{url}{path}"))
            .bearer_auth(token)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap_or_default())
    };

    let post = web(json!({"fn": "new_id", "prefix": "p"}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ev = web(
        json!({"fn": "sign", "secret": key["secret"], "event": {"space": space, "author": account,
        "ts": blastfurnace_proto::now_ms(),
        "op": {"kind": "post_create", "post": post, "title": "From the web", "body": "Signed in the browser"}}}),
    );
    let sent: serde_json::Value = http
        .post(format!("{url}/v1/events"))
        .bearer_auth(&token)
        .json(&json!({"events": [ev]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(sent["results"][0]["seq"].is_i64(), "{sent}");

    // The Mac checks the browser's signature like any other device's.
    ok(&mac, json!({"action": "sync"}));
    let feed = ok(&mac, json!({"action": "feed", "space": space}));
    assert_eq!(feed[0]["title"], "From the web");

    // The browser reads through the views.
    let (code, spaces) = get("/v1/view/spaces", &token);
    assert_eq!(code, 200);
    assert_eq!(spaces["spaces"][0]["name"], "Kiln");
    let (_, f) = get(&format!("/v1/view/feed?space={space}"), &token);
    assert_eq!(f["posts"][0]["id"], post);
    let (code, t) = get(&format!("/v1/view/post/{post}"), &token);
    assert_eq!(code, 200);
    assert_eq!(t["body"], "Signed in the browser");
    // A long back and forth: as many levels as the page asks for.
    let mut parent = ok(
        &mac,
        json!({"action": "comment", "post": post, "body": "Level 0"}),
    )["comment"]
        .clone();
    for i in 1..6 {
        parent = ok(&mac, json!({"action": "comment", "post": post, "parent": parent, "body": format!("Level {i}")}))["comment"].clone();
    }
    let (_, t) = get(&format!("/v1/view/post/{post}"), &token);
    assert_eq!(t["comments"].as_array().unwrap().len(), 4);
    assert_eq!(t["comments"][3]["hidden_replies"], 2);
    let (_, t) = get(&format!("/v1/view/post/{post}?depth=64"), &token);
    assert_eq!(t["comments"][5]["body"], "Level 5");

    let (_, f) = get(&format!("/v1/view/feed?whole=true&space={space}"), &token);
    assert_eq!(f["posts"][0]["body"], "Signed in the browser");

    // Someone outside the space sees nothing of it.
    let ken_key = web(json!({"fn": "generate"}));
    let kl: serde_json::Value = http
        .post(format!("{url}/v1/login"))
        .json(
            &json!({"handle": "ken", "password": "another long password",
            "device": {"public": ken_key["public"], "name": "Web browser"}}),
        )
        .send()
        .unwrap()
        .json()
        .unwrap();
    let kt = kl["token"].as_str().unwrap();
    let (code, _) = get(&format!("/v1/view/post/{post}"), kt);
    assert_eq!(code, 404);
    let (_, f) = get("/v1/view/feed", kt);
    assert_eq!(f["posts"].as_array().map(|a| a.len()), Some(0));

    // Who is in a space, for its members only.
    let members = format!("/v1/view/space/{space}/members");
    let (_, m) = get(&members, &token);
    assert_eq!(m["members"][0]["person"]["handle"], "aiko");
    assert_eq!(m["members"][0]["role"], "owner");
    assert_eq!(get(&members, kt).0, 404);

    // What needs you follows each person's own settings, which the host
    // keeps for everyone: Ken's keyword and mute are his alone.
    ok(
        &mac,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let needs = |t: &str| get("/v1/view/lanes", t).1["needs_you"].clone();
    assert_eq!(needs(kt), json!([]));
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "set_keywords", "keywords": ["glaze"]}),
    );
    ok(
        &mac,
        json!({"action": "comment", "post": post, "body": "The glaze is dry"}),
    );
    assert_eq!(needs(kt)[0]["card"]["id"], post);
    assert_eq!(needs(kt)[0]["reasons"][0], "mentions \"glaze\"");
    assert_eq!(needs(&token), json!([]));
    ok(&ken, json!({"action": "mute", "target": space}));
    assert_eq!(needs(kt), json!([]));
    let (_, s) = get("/v1/view/spaces", kt);
    assert_eq!(s["spaces"][0]["muted"], true);
    assert!(s["seq"].as_i64().unwrap() > 0);
    ok(
        &mac,
        json!({"action": "comment", "post": post, "body": "@ken please look"}),
    );
    assert_eq!(needs(kt).as_array().unwrap().len(), 1);
    let (_, s) = get("/v1/view/spaces", &token);
    assert!(s["spaces"][0]["muted"].is_null(), "{s}");

    // Search finds what's in your own spaces, short words too.
    let find = |q: &str, t: &str| get(&format!("/v1/view/search?q={q}"), t).1["hits"].clone();
    assert_eq!(find("glaze", kt)[0]["kind"], "comment");
    assert_eq!(find("glaze%20from:aiko%20in:%23kiln", kt)[0]["post"], post);
    assert_eq!(find("glaze%20from:ken", kt), json!([]));
    assert_eq!(find("is%20dr", kt)[0]["kind"], "comment");
    assert_eq!(find("no%20dr", kt), json!([]));
    assert_eq!(find("dr", kt)[0]["kind"], "comment");
    ok(
        &mac,
        json!({"action": "remove_member", "space": space, "handle": "ken"}),
    );
    assert_eq!(find("glaze", kt), json!([]));

    // A direct message says who it's with.
    ok(&mac, json!({"action": "sync"}));
    ok(&mac, json!({"action": "dm", "handles": ["ken"]}));
    let (_, s) = get("/v1/view/spaces", kt);
    let dm = s["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "dm")
        .unwrap()
        .clone();
    assert_eq!(dm["people"].as_array().unwrap().len(), 2);
    let (code, _) = get("/v1/view/feed", "not-a-token");
    assert_eq!(code, 401);

    // A browser can't sign as someone else's device.
    let ev = web(
        json!({"fn": "sign", "secret": key["secret"], "event": {"space": space, "author": "a_someone_else",
        "ts": 1, "op": {"kind": "react", "target": post, "emoji": "👍", "on": true}}}),
    );
    let sent: serde_json::Value = http
        .post(format!("{url}/v1/events"))
        .bearer_auth(&token)
        .json(&json!({"events": [ev]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(sent["results"][0]["error"]
        .as_str()
        .unwrap()
        .starts_with("forbidden"));
}

/// Sends a GitLab delivery (GitLab sends the secret itself as a token).
fn deliver_gitlab(
    base: &str,
    hook_url: &str,
    token: &str,
    event: &str,
    body: &serde_json::Value,
) -> u16 {
    let path = &hook_url[hook_url.find("/hooks/").unwrap()..];
    crate::tests::http()
        .post(format!("{base}{path}"))
        .header("x-gitlab-event", event)
        .header("x-gitlab-token", token)
        .json(body)
        .send()
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn gitlab_merge_requests_pipelines_and_write_back() {
    let (url, _sd) = start_server();
    let (forge, seen) = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitlab"}),
    );
    let (hook_id, hook_url, secret) = (
        hook["id"].as_str().unwrap().to_string(),
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    assert!(hook["events"].to_string().contains("merge_requests"));
    let project = json!({"path_with_namespace": "enfour/apps/butter", "web_url": format!("{forge}/enfour/apps/butter")});
    let mr = |action: &str, extra: serde_json::Value| {
        let mut o = json!({"iid": 12, "title": "Threads", "action": action, "url": format!("{forge}/enfour/apps/butter/-/merge_requests/12"),
            "source_branch": "threads", "target_branch": "main", "description": "Adds threads", "last_commit": {"id": "c0ffee1234567"}});
        for (k, v) in extra.as_object().unwrap() {
            o[k] = v.clone();
        }
        json!({"object_kind": "merge_request", "user": {"username": "ken"}, "project": project, "object_attributes": o})
    };

    // A wrong token is refused.
    assert_eq!(
        deliver_gitlab(
            &url,
            &hook_url,
            "wrong",
            "Merge Request Hook",
            &mr("open", json!({}))
        ),
        403
    );
    assert_eq!(
        deliver_gitlab(
            &url,
            &hook_url,
            &secret,
            "Merge Request Hook",
            &mr("open", json!({}))
        ),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let post = feed[0]["id"].as_str().unwrap().to_string();
    assert_eq!(feed[0]["title"], "enfour/apps/butter!12: Threads");
    assert_eq!(feed[0]["post_type"], "change");
    assert_eq!(feed[0]["card"]["fields"][0]["value"], "Open");

    // A reminder for when the pipeline finishes; it fails.
    ok(
        &aiko,
        json!({"action": "remind", "post": post, "kind": "when_build", "text": "check the threads MR"}),
    );
    let pipeline = json!({"object_kind": "pipeline", "user": {"username": "ken"}, "project": project,
        "object_attributes": {"id": 901, "ref": "threads", "sha": "c0ffee1234567", "status": "failed"}});
    assert_eq!(
        deliver_gitlab(&url, &hook_url, &secret, "Pipeline Hook", &pipeline),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let notes: Vec<&str> = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("Pipeline [#901]") && n.contains("failed")),
        "{notes:?}"
    );
    let b = ok(&aiko, json!({"action": "bellows"}));
    assert!(
        b["nudges"]
            .to_string()
            .contains("build failed: pipeline #901"),
        "{b}"
    );

    // Write-back goes to GitLab's API, with the project path encoded.
    ok(
        &aiko,
        json!({"action": "forge_connection_token", "hook": hook_id, "token": "gl-token"}),
    );
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "comment", "body": "On it"}),
    );
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "label", "labels": ["bug", "ui"]}),
    );
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post, "do": "close"}),
    );
    {
        let s = seen.lock().unwrap();
        assert_eq!(s[0]["method"], "POST");
        assert_eq!(
            s[0]["path"],
            "/api/v4/projects/enfour%2Fapps%2Fbutter/merge_requests/12/notes"
        );
        assert_eq!(s[0]["auth"], "Bearer gl-token");
        assert_eq!(s[1]["method"], "PUT");
        assert_eq!(s[1]["body"], json!({"add_labels": "bug,ui"}));
        assert_eq!(s[2]["body"], json!({"state_event": "close"}));
    }
    // GitLab reports our note back; it isn't duplicated.
    let note = json!({"object_kind": "note", "user": {"username": "aiko"}, "project": project,
        "merge_request": {"iid": 12}, "object_attributes": {"id": 555, "note": "On it", "noteable_type": "MergeRequest"}});
    assert_eq!(
        deliver_gitlab(&url, &hook_url, &secret, "Note Hook", &note),
        200
    );
    // Someone else's note is.
    let note = json!({"object_kind": "note", "user": {"username": "ken"}, "project": project,
        "merge_request": {"iid": 12}, "object_attributes": {"id": 556, "note": "Thanks", "noteable_type": "MergeRequest"}});
    assert_eq!(
        deliver_gitlab(&url, &hook_url, &secret, "Note Hook", &note),
        200
    );

    // Merged: resolved, and the card says so.
    assert_eq!(
        deliver_gitlab(
            &url,
            &hook_url,
            &secret,
            "Merge Request Hook",
            &mr("merge", json!({}))
        ),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let bodies = tree["comments"].to_string();
    assert!(!bodies.contains("**aiko** on GitLab"), "{bodies}");
    assert!(bodies.contains("**ken** on GitLab"));
    assert!(bodies.contains("Merged into `main` by ken"));
    assert_eq!(tree["card"]["card"]["fields"][0]["value"], "Merged");
    assert_eq!(tree["card"]["state"], "resolved");
}

/// A server with a name and its real address as its public URL, so it
/// publishes a company record.
fn start_named_server(name: &str) -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: name.into(),
            open_registration: true,
            public_url: url.clone(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    note_setup(&srv, &url);
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (url, dir)
}

struct FakeDns(Vec<(String, String)>);
impl crate::discover::Txt for FakeDns {
    fn txt(&self, name: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, t)| t.clone())
            .collect()
    }
}

#[test]
fn find_a_server_by_domain_address_or_company_name() {
    let (url, _sd) = start_named_server("Blue Kiln Pottery, Inc.");
    let (other, _sd2) = start_named_server("Someone Else");
    let company: serde_json::Value = crate::tests::http_get(format!("{url}/v1/company"))
        .unwrap()
        .json()
        .unwrap();
    let id = company["id"].as_str().unwrap().to_string();
    let host = url.trim_start_matches("http://").to_string();
    let none = FakeDns(vec![]);

    // By domain, with no DNS record: found, not verified.
    let f = crate::discover::find(&none, &host, &[], &[]);
    assert_eq!(f[0].url, url);
    assert_eq!(f[0].name, "Blue Kiln Pottery, Inc.");
    assert_eq!(f[0].company.as_deref(), Some(id.as_str()));
    assert_eq!(f[0].how, "well_known");
    assert!(!f[0].verified);

    // With a TXT record naming the company: verified.
    let dns = FakeDns(vec![(
        format!("_blastfurnace.{host}"),
        format!("v=blastfurnace1 id={id} url={url}"),
    )]);
    let f = crate::discover::find(&dns, &host, &[], &[]);
    assert_eq!(f[0].how, "dns");
    assert!(f[0].verified, "{f:?}");
    // A TXT record naming another company doesn't verify it.
    let wrong = FakeDns(vec![(
        format!("_blastfurnace.{host}"),
        "v=blastfurnace1 id=c_00".into(),
    )]);
    assert!(!crate::discover::find(&wrong, &host, &[], &[])[0].verified);

    // By company name: a server answers for its own name.
    let f = crate::discover::find(&none, "blue kiln pottery", std::slice::from_ref(&url), &[]);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].how, "dht_name");
    assert_eq!(f[0].url, url);
    assert!(!f[0].verified);
    assert!(
        crate::discover::find(&none, "blue kiln", &[url.clone(), other.clone()], &[]).is_empty()
    );

    // And for names filed with it: the other company files its record here
    // (as servers do with the nodes nearest their name), and it's found
    // through this server alone. A record whose signature fails is refused.
    let theirs: serde_json::Value = crate::tests::http_get(format!("{other}/v1/company"))
        .unwrap()
        .json()
        .unwrap();
    let http = crate::tests::http();
    let store = |record: &serde_json::Value| {
        http.post(format!("{url}/v1/dht"))
            .json(&json!({"op": "store_name", "record": record}))
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    let mut forged = theirs["record"].clone();
    forged["endpoints"] = json!(["https://evil.example"]);
    assert_ne!(store(&forged), 200);
    assert_eq!(store(&theirs["record"]), 200);
    let f = crate::discover::find(&none, "someone else", std::slice::from_ref(&url), &[]);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].url, other);

    // Through the client core, with no account.
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir, "new");
    let r = ok(
        &c,
        json!({"action": "find_server", "query": "Blue Kiln Pottery", "via": [url]}),
    );
    assert_eq!(r[0]["company"], id);
    assert_eq!(r[0]["verified"], false);
    assert!(r[0]["note"].as_str().unwrap().contains("anyone can claim"));
}

/// Runs jj in `dir` with a throwaway identity; None when jj isn't installed.
fn jj(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("jj")
        .current_dir(dir)
        .env("JJ_CONFIG", "/dev/null")
        .env("JJ_USER", "Test")
        .env("JJ_EMAIL", "test@example.invalid")
        .arg("--quiet")
        .args(args)
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "jj {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn pull_requests_keep_their_jj_change_across_rewrites() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea"}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    let pr = |action: &str, sha: &str| {
        json!({"action": action, "number": 4, "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
            "pull_request": {"number": 4, "title": "Threads", "html_url": "https://git.example/enfour/butter/pulls/4", "merged": false,
                "user": {"login": "ken"}, "head": {"ref": "threads", "sha": sha}, "base": {"ref": "main"}}})
    };

    // A jj repository with one change (the real jj when it's installed).
    let repo = tempfile::tempdir().unwrap();
    let have_jj = jj(repo.path(), &["git", "init", "."]).is_some();
    let (change, first, second) = if have_jj {
        std::fs::write(repo.path().join("a"), "a").unwrap();
        jj(repo.path(), &["describe", "-m", "Threads"]).unwrap();
        jj(
            repo.path(),
            &[
                "git",
                "remote",
                "add",
                "origin",
                "git@git.example:enfour/butter.git",
            ],
        )
        .unwrap();
        let v = ok(&aiko, json!({"action": "jj_changes", "path": repo.path()}));
        assert_eq!(v["repo"], "enfour/butter", "{v}");
        let c = v["changes"][0].clone();
        assert_eq!(c["title"], "Threads");
        let change = c["change"].as_str().unwrap().to_string();
        let first = c["commit"].as_str().unwrap().to_string();
        // Rewrite it: same change, new commit.
        std::fs::write(repo.path().join("a"), "b").unwrap();
        jj(repo.path(), &["describe", "-m", "Threads, take two"]).unwrap();
        let v = ok(&aiko, json!({"action": "jj_changes", "path": repo.path()}));
        assert_eq!(v["changes"][0]["change"], change.as_str());
        let second = v["changes"][0]["commit"].as_str().unwrap().to_string();
        assert_ne!(first, second);
        (change, first, second)
    } else {
        (
            "qpvuntsmwlqtsoxpnyzktlwyyxzrkmqk".to_string(),
            "1".repeat(40),
            "2".repeat(40),
        )
    };

    // The pull request opens at the first commit; nobody has said what change it is yet.
    assert_eq!(
        deliver(
            &url,
            &hook_url,
            Some(&secret),
            "pull_request",
            &pr("opened", &first)
        ),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let post = ok(&aiko, json!({"action": "feed", "space": space}))[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ok(&aiko, json!({"action": "changes", "post": post}))["changes"],
        json!([])
    );

    // Publishing the first commit links the post to its change.
    let seen = json!([{"change": change, "commit": first, "title": "Threads"}]);
    let r = ok(
        &aiko,
        json!({"action": "changes", "repo": "enfour/butter", "commit": first}),
    );
    assert!(r["change"].is_null());
    // (Publish the old commit by hand, as the repository has moved on.)
    let s = aiko_session_put(
        &aiko,
        &url,
        &json!({"repo": "enfour/butter", "changes": seen}),
    );
    assert_eq!(s["linked"], 1, "{s}");

    // The rewrite is pushed: publish, then the forge reports the new head.
    if have_jj {
        let r = ok(&aiko, json!({"action": "jj_publish", "path": repo.path()}));
        assert_eq!(r["repo"], "enfour/butter");
        assert_eq!(r["recorded"], 1, "{r}");
    } else {
        aiko_session_put(
            &aiko,
            &url,
            &json!({"repo": "enfour/butter", "changes": [{"change": change, "commit": second, "title": "Threads, take two"}]}),
        );
    }
    assert_eq!(
        deliver(
            &url,
            &hook_url,
            Some(&secret),
            "pull_request",
            &pr("synchronize", &second)
        ),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let note = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap_or(""))
        .find(|b| b.contains("pushed new commits"))
        .unwrap()
        .to_string();
    assert!(
        note.contains(&format!("change `{}`", &change[..12])),
        "{note}"
    );

    // The post still follows the change, now at its new commit.
    let r = ok(&aiko, json!({"action": "changes", "post": post}));
    let c = &r["changes"][0];
    assert_eq!(c["change"], change.as_str());
    assert_eq!(c["commit"], second.as_str(), "{r}");
    assert_eq!(c["history"].as_array().unwrap().len(), 2);
    assert_eq!(c["posts"], json!([post]));
    let r = ok(
        &aiko,
        json!({"action": "changes", "repo": "enfour/butter", "commit": first}),
    );
    assert_eq!(r["change"], change.as_str());

    // Any post can be linked by hand; bad ids are refused.
    let p = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Release notes"}),
    );
    ok(
        &aiko,
        json!({"action": "link_change", "post": p["post"], "repo": "enfour/butter", "change": change}),
    );
    err(
        &aiko,
        json!({"action": "link_change", "post": p["post"], "repo": "enfour/butter", "change": "ABC123"}),
    );
    let r = ok(
        &aiko,
        json!({"action": "changes", "repo": "enfour/butter", "change": change}),
    );
    assert_eq!(r["posts"].as_array().unwrap().len(), 2);
}

/// PUT /v1/changes as the signed-in account.
fn aiko_session_put(c: &Client, _url: &str, body: &serde_json::Value) -> serde_json::Value {
    let sess = c.require_session().unwrap();
    c.put(&sess, "/v1/changes", body).unwrap()
}

/// A stand-in for an AI on this machine: lists two models and records the
/// key it got.
fn mock_local_ai() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end().to_string();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("authorization:") {
                    log.lock()
                        .unwrap()
                        .push(format!("{} {}", line.trim(), v.trim()));
                }
            }
            let out = r#"{"object":"list","data":[{"id":"claude-sonnet-5-5","object":"model"},{"id":"gpt-5","object":"model"}]}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}", out.len());
        }
    });
    (port, seen)
}

#[test]
fn the_server_ai_can_be_an_ai_on_its_machine_by_port_alone() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let (port, seen) = mock_local_ai();
    let r = ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "custom", "port": port}),
    );
    assert_eq!(r["provider"], "custom", "{r}");
    assert_eq!(r["endpoint"], format!("http://127.0.0.1:{port}/v1"), "{r}");
    assert_eq!(r["local"], true, "{r}");
    assert_eq!(r["has_key"], false);
    let m = ok(&aiko, json!({"action": "server_ai_models"}));
    assert_eq!(m["models"], json!(["claude-sonnet-5-5", "gpt-5"]));
    // No key of yours: an AI on the machine gets a placeholder.
    let got = seen.lock().unwrap().clone();
    assert!(
        got.iter()
            .any(|l| l.starts_with("GET /v1/models") && l.ends_with("bearer local")),
        "{got:?}"
    );
    for bad in [
        json!({"action": "set_server_ai", "provider": "custom", "port": port, "endpoint": "http://127.0.0.1:1/v1"}),
        json!({"action": "set_server_ai", "provider": "openai", "port": port}),
        json!({"action": "set_server_ai", "provider": "custom", "port": 0}),
        json!({"action": "set_server_ai", "provider": "custom"}),
        json!({"action": "set_server_ai", "provider": "custom", "endpoint": "ftp://x"}),
        json!({"action": "set_server_ai", "provider": "magic"}),
        json!({"action": "set_server_ai", "provider": "openai", "relays": true}),
    ] {
        err(&aiko, bad);
    }

    // The provider name some servers were set to before 1.1.0 still works,
    // as the address it stood for.
    let r = ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "vibeproxy"}),
    );
    assert_eq!(r["provider"], "custom", "{r}");
    assert_eq!(r["endpoint"], "http://127.0.0.1:8317/v1", "{r}");
    // It passes prompts on to the internet, so it isn't a model on the
    // machine for spaces that allow only those.
    assert_eq!(r["relays"], true, "{r}");
    assert_eq!(r["local"], false, "{r}");
    let r = ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "custom", "port": port, "relays": true}),
    );
    assert_eq!(r["local"], false, "{r}");
    // One that relays still gets the placeholder key when none is set.
    seen.lock().unwrap().clear();
    ok(&aiko, json!({"action": "server_ai_models"}));
    let got = seen.lock().unwrap().clone();
    assert!(
        got.iter()
            .any(|l| l.starts_with("GET /v1/models") && l.ends_with("bearer local")),
        "{got:?}"
    );
}

pub(crate) type Handler = dyn Fn(
        &str,
        &str,
        &std::collections::HashMap<String, String>,
        &[u8],
    ) -> (u16, Vec<(String, String)>, String)
    + Send
    + Sync;

/// A tiny HTTP server for stand-ins; one request per connection.
pub(crate) fn tiny_server(handler: std::sync::Arc<Handler>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    return;
                }
                let mut parts = line.split_whitespace();
                let (method, path) = (
                    parts.next().unwrap_or("").to_string(),
                    parts.next().unwrap_or("").to_string(),
                );
                let mut headers = std::collections::HashMap::new();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let (code, hs, out) = handler(&method, &path, &headers, &body);
                let mut head = format!(
                    "HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                    out.len()
                );
                let mut has_type = false;
                for (k, v) in hs {
                    has_type |= k.eq_ignore_ascii_case("content-type");
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                if !has_type {
                    head.push_str("content-type: application/json\r\n");
                }
                let _ = write!(stream, "{head}\r\n{out}");
            });
        }
    });
    base
}

/// A remote MCP server that wants OAuth (discovery, registration, PKCE)
/// and has one tool, `zones`, answering over an event stream.
fn mock_mcp() -> String {
    mock_mcp_that(None)
}

/// The same; with `open`, one that answers everything but the tool without
/// a sign-in, as FrontierStack's does, and publishes metadata about the
/// resource at that path of it.
pub(crate) fn mock_mcp_that(open: Option<&'static str>) -> String {
    let base = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        let base = b2.lock().unwrap().clone();
        let j = |v: serde_json::Value| (200, vec![], v.to_string());
        match (method, path.split('?').next().unwrap_or("")) {
            ("GET", "/.well-known/oauth-protected-resource/mcp")
            | ("GET", "/.well-known/oauth-protected-resource") => j(
                json!({"resource": format!("{base}{}", open.unwrap_or("/mcp")), "authorization_servers": [base]}),
            ),
            ("GET", "/.well-known/oauth-authorization-server") => j(json!({
                "issuer": base, "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register"),
                "code_challenge_methods_supported": ["S256"]})),
            ("POST", "/register") => {
                let v: serde_json::Value = serde_json::from_slice(body).unwrap();
                assert_eq!(v["token_endpoint_auth_method"], "none");
                j(json!({"client_id": "cid-1"}))
            }
            ("POST", "/token") => {
                let f = String::from_utf8_lossy(body).to_string();
                if f.contains("code=code-1")
                    && f.contains("client_id=cid-1")
                    && f.contains("code_verifier=")
                {
                    j(
                        json!({"access_token": "tok-1", "refresh_token": "ref-1", "expires_in": 3600, "token_type": "Bearer"}),
                    )
                } else {
                    (400, vec![], json!({"error": "invalid_grant"}).to_string())
                }
            }
            ("POST", "/mcp") => {
                let asks = |m: &str| String::from_utf8_lossy(body).contains(m);
                let anyone = open.is_some() && !asks("tools/call");
                if !anyone && h.get("authorization").map(String::as_str) != Some("Bearer tok-1") {
                    return (401, vec![("www-authenticate".into(), format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""))], "{}".into());
                }
                let m: serde_json::Value = serde_json::from_slice(body).unwrap();
                match m["method"].as_str().unwrap_or("") {
                    "initialize" => (200, vec![("mcp-session-id".into(), "sess-9".into())],
                        json!({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock", "version": "1"}}}).to_string()),
                    "notifications/initialized" => (202, vec![], String::new()),
                    _ if h.get("mcp-session-id").map(String::as_str) != Some("sess-9") => (400, vec![], "{}".into()),
                    "tools/list" => j(json!({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [{"name": "zones", "description": "List zones", "inputSchema": {"type": "object"}}]}})),
                    "tools/call" => {
                        let ok = m["params"]["name"] == "zones";
                        let res = if ok {
                            json!({"jsonrpc": "2.0", "id": m["id"], "result": {"content": [{"type": "text", "text": "example.com"}], "isError": false}})
                        } else {
                            json!({"jsonrpc": "2.0", "id": m["id"], "result": {"content": [{"type": "text", "text": "no such tool"}], "isError": true}})
                        };
                        (200, vec![("content-type".into(), "text/event-stream".into())], format!("event: message\ndata: {res}\n\n"))
                    }
                    _ => (400, vec![], "{}".into()),
                }
            }
            _ => (404, vec![], "{}".into()),
        }
    });
    let url = tiny_server(handler);
    *base.lock().unwrap() = url.clone();
    format!("{url}/mcp")
}

#[test]
fn agents_use_remote_mcp_servers_they_are_granted() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Ops"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    // Adding it finds how to sign in, registers, and gives a PKCE link.
    let mcp_url = mock_mcp();
    err(
        &ken,
        json!({"action": "mcp_add", "space": space, "name": "Cloudflare", "url": mcp_url}),
    );
    let added = ok(
        &aiko,
        json!({"action": "mcp_add", "space": space, "name": "Cloudflare", "url": mcp_url}),
    );
    assert_eq!(added["status"], "needs sign-in", "{added}");
    let link = added["sign_in"].as_str().unwrap();
    assert!(
        link.contains("client_id=cid-1") && link.contains("code_challenge_method=S256"),
        "{link}"
    );
    let id = added["id"].as_str().unwrap().to_string();
    err(&aiko, json!({"action": "mcp_tools", "mcp": id}));

    // The browser comes back with a code; a forged state is refused.
    let state = link
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let state = state.replace("%2E", ".");
    let back = |st: &str| {
        crate::tests::http_get(format!("{url}/v1/mcp/oauth?code=code-1&state={st}"))
            .unwrap()
            .text()
            .unwrap()
    };
    assert!(back(&format!("{id}.forged")).contains("didn't work"));
    assert!(
        back(&format!("{state}x")).contains("didn't work"),
        "a state that isn't the link's"
    );
    let said = back(&state);
    assert!(
        said.contains("Aiko")
            && said.contains("(@aiko) started this")
            && said.contains("Cloudflare"),
        "{said}"
    );
    assert!(back(&state).contains("didn't work"), "a link works once");
    // Nothing is connected until whoever started it types the code: not
    // someone else, and not a guess.
    let status =
        || ok(&aiko, json!({"action": "mcp_servers", "space": space}))[0]["status"].clone();
    assert_eq!(status(), "needs sign-in");
    let code = shown_code(&said);
    let wrong = if code == "000000" { "000001" } else { "000000" };
    err(
        &ken,
        json!({"action": "mcp_sign_in", "mcp": id, "code": code}),
    );
    err(
        &aiko,
        json!({"action": "mcp_sign_in", "mcp": id, "code": wrong}),
    );
    assert_eq!(status(), "needs sign-in");
    let done = ok(
        &aiko,
        json!({"action": "mcp_sign_in", "mcp": id, "code": code}),
    );
    assert_eq!(done["status"], "connected");
    err(
        &aiko,
        json!({"action": "mcp_sign_in", "mcp": id, "code": code}),
    );
    let list = ok(&ken, json!({"action": "mcp_servers", "space": space}));
    assert_eq!(list[0]["status"], "connected");
    let text = list.to_string();
    assert!(!text.contains("tok-1") && !text.contains("ref-1"), "{text}");

    // Ken may only use it once it's granted to him.
    err(&ken, json!({"action": "mcp_tools", "mcp": id}));
    ok(
        &aiko,
        json!({"action": "mcp_grant", "mcp": id, "account": "@ken"}),
    );
    let tools = ok(&ken, json!({"action": "mcp_tools", "mcp": id}));
    assert_eq!(tools[0]["name"], "zones");
    let r = ok(
        &ken,
        json!({"action": "mcp_call", "mcp": id, "tool": "zones"}),
    );
    assert_eq!(r["content"][0]["text"], "example.com");
    let r = ok(
        &ken,
        json!({"action": "mcp_call", "mcp": id, "tool": "nope"}),
    );
    assert_eq!(r["is_error"], true);

    // Every tool call is on record.
    let calls = ok(&aiko, json!({"action": "mcp_calls", "mcp": id}));
    assert_eq!(calls.as_array().unwrap().len(), 2, "{calls}");
    assert_eq!(calls[0]["tool"], "nope");
    assert_eq!(calls[0]["ok"], false);
    assert_eq!(calls[1]["ok"], true);
    assert_eq!(calls[1]["server"], "Cloudflare");

    // A config for Claude Code or Codex goes through Blastfurnace.
    let cfg = ok(&ken, json!({"action": "mcp_config", "space": space}));
    let u = cfg["mcpServers"]["cloudflare"]["url"].as_str().unwrap();
    assert!(u.ends_with(&format!("/v1/mcp/{id}/rpc")), "{cfg}");

    ok(
        &aiko,
        json!({"action": "mcp_grant", "mcp": id, "account": "@ken", "on": false}),
    );
    err(&ken, json!({"action": "mcp_tools", "mcp": id}));
    ok(&aiko, json!({"action": "mcp_remove", "mcp": id}));
    assert_eq!(ok(&aiko, json!({"action": "mcp_servers"})), json!([]));
}

#[test]
fn basecamp_todos_and_messages_become_posts() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // Launchpad and the Basecamp API, stood in for.
    type Shared = std::sync::Arc<std::sync::Mutex<serde_json::Value>>;
    let state: Shared = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "Todo": [], "Message": [], "Comment": [], "sent": []})));
    let base = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let (st, b2) = (state.clone(), base.clone());
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        let base = b2.lock().unwrap().clone();
        let authed = h.get("authorization").map(String::as_str) == Some("Bearer bt-1");
        let (p, q) = path.split_once('?').unwrap_or((path, ""));
        match (method, p) {
            ("POST", "/authorization/token")
                if q.contains("code=code-b") && q.contains("client_secret=shh") =>
            {
                (
                    200,
                    vec![],
                    json!({"access_token": "bt-1", "refresh_token": "br-1", "expires_in": 1209600})
                        .to_string(),
                )
            }
            ("GET", "/authorization.json") if authed => (
                200,
                vec![],
                json!({"accounts": [
                {"product": "campfire", "id": 1, "name": "Chat", "href": format!("{base}/1")},
                {"product": "bc3", "id": 99, "name": "Acme", "href": format!("{base}/99")}]})
                .to_string(),
            ),
            ("GET", "/99/projects/recordings.json") if authed => {
                let t = q.split("type=").nth(1).unwrap().split('&').next().unwrap();
                (200, vec![], st.lock().unwrap()[t].to_string())
            }
            ("POST", "/99/buckets/7/todos/11/completion.json") if authed => {
                st.lock().unwrap()["sent"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("complete"));
                (204, vec![], String::new())
            }
            ("POST", "/99/buckets/7/recordings/11/comments.json") if authed => {
                let v: serde_json::Value = serde_json::from_slice(body).unwrap();
                st.lock().unwrap()["sent"]
                    .as_array_mut()
                    .unwrap()
                    .push(v["content"].clone());
                (201, vec![], json!({"id": 500}).to_string())
            }
            _ => (404, vec![], "{}".into()),
        }
    });
    let lp = tiny_server(handler);
    *base.lock().unwrap() = lp.clone();
    let todo = |done: bool, at: &str| {
        json!({"id": 11, "title": "Pick the paper stock", "app_url": "https://3.basecamp.com/99/buckets/7/todos/11",
        "bucket": {"id": 7, "name": "Spring catalogue"}, "parent": {"title": "Printing"}, "assignees": [{"name": "Ken"}],
        "due_on": "2027-01-10", "completed": done, "completion": {"creator": {"name": "Ken"}}, "updated_at": at,
        "description": "<div>Matte, <strong>not</strong> gloss &amp; recycled</div>"})
    };
    {
        let mut s = state.lock().unwrap();
        s["Todo"] = json!([todo(false, "2026-12-17T01:00:00Z")]);
        s["Message"] = json!([{"id": 21, "subject": "Kickoff", "title": "Kickoff", "content": "<div>Welcome!</div>",
            "bucket": {"id": 7, "name": "Spring catalogue"}, "creator": {"name": "Mia"}, "updated_at": "2026-12-17T01:00:00Z",
            "app_url": "https://3.basecamp.com/99/buckets/7/messages/21"}]);
        s["Comment"] = json!([{"id": 31, "content": "<div>Ordered samples</div>", "creator": {"name": "Ken"},
            "parent": {"id": 11, "type": "Todo"}, "updated_at": "2026-12-17T01:05:00Z"}]);
    }

    let added = ok(
        &aiko,
        json!({"action": "connect_basecamp", "space": space, "client_id": "bcid", "client_secret": "shh", "launchpad": lp}),
    );
    assert_eq!(added["status"], "needs sign-in");
    let link = added["sign_in"].as_str().unwrap();
    assert!(
        link.starts_with(&format!(
            "{lp}/authorization/new?type=web_server&client_id=bcid"
        )),
        "{link}"
    );
    let st8 = link.split("state=").nth(1).unwrap().replace("%2E", ".");
    let page = crate::tests::http_get(format!("{url}/v1/basecamp/oauth?code=code-b&state={st8}"))
        .unwrap()
        .text()
        .unwrap();
    assert!(page.contains("Acme on Basecamp"), "{page}");
    let basecamp = added["id"].clone();
    // Five wrong codes, and it has to start again.
    let code = shown_code(&page);
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..5 {
        err(
            &aiko,
            json!({"action": "basecamp_sign_in", "basecamp": basecamp, "code": wrong}),
        );
    }
    err(
        &aiko,
        json!({"action": "basecamp_sign_in", "basecamp": basecamp, "code": code}),
    );
    let link = ok(
        &aiko,
        json!({"action": "basecamp_sign_in", "basecamp": basecamp}),
    )["sign_in"]
        .as_str()
        .unwrap()
        .to_string();
    let st8 = link.split("state=").nth(1).unwrap().replace("%2E", ".");
    let page = crate::tests::http_get(format!("{url}/v1/basecamp/oauth?code=code-b&state={st8}"))
        .unwrap()
        .text()
        .unwrap();
    let done = ok(
        &aiko,
        json!({"action": "basecamp_sign_in", "basecamp": basecamp, "code": shown_code(&page)}),
    );
    assert_eq!(done["status"], "connected");
    let list = ok(&aiko, json!({"action": "basecamps", "space": space}));
    assert_eq!(list[0]["status"], "connected", "{list}");
    assert!(!list.to_string().contains("bt-1"));

    // The first sync ran on sign-in: a to-do, a message and a comment.
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let by_title = |t: &str| {
        feed.as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == t)
            .cloned()
            .unwrap_or_else(|| panic!("no {t} in {feed}"))
    };
    let todo_post = by_title("Pick the paper stock");
    assert_eq!(todo_post["card"]["kind"], "basecamp_todo");
    assert_eq!(
        todo_post["card"]["fields"][0],
        json!({"label": "State", "value": "Open"})
    );
    let post = todo_post["id"].as_str().unwrap().to_string();
    assert_eq!(
        todo_post["card"]["actions"][1]["params"],
        json!({"do": "complete", "post": post})
    );
    assert_eq!(by_title("Kickoff")["card"]["kind"], "basecamp_message");
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert!(
        tree["body"]
            .as_str()
            .unwrap()
            .contains("Matte, not gloss & recycled"),
        "{tree}"
    );
    assert!(tree["comments"][0]["body"]
        .as_str()
        .unwrap()
        .contains("Ordered samples"));

    // Commenting and completing from the post write back to Basecamp.
    ok(
        &aiko,
        json!({"action": "basecamp_action", "post": post, "do": "comment", "body": "Thanks <3"}),
    );
    ok(
        &aiko,
        json!({"action": "basecamp_action", "post": post, "do": "complete"}),
    );
    let sent = state.lock().unwrap()["sent"].clone();
    assert!(sent[0].as_str().unwrap().contains("Thanks &lt;3"), "{sent}");
    assert_eq!(sent[1], "complete");
    let message = by_title("Kickoff")["id"].as_str().unwrap().to_string();
    err(
        &aiko,
        json!({"action": "basecamp_action", "post": message, "do": "complete"}),
    );

    // Basecamp then reports the completion and our comment: no duplicates.
    {
        let mut s = state.lock().unwrap();
        s["Todo"] = json!([todo(true, "2026-12-17T02:00:00Z")]);
        let mine = json!({"id": 500, "content": "<div>Thanks</div>", "creator": {"name": "Aiko"},
            "parent": {"id": 11, "type": "Todo"}, "updated_at": "2026-12-17T02:00:00Z"});
        s["Comment"].as_array_mut().unwrap().insert(0, mine);
    }
    let bc = list[0]["id"].as_str().unwrap();
    ok(&aiko, json!({"action": "basecamp_sync", "basecamp": bc}));
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");
    let bodies: Vec<&str> = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        bodies
            .iter()
            .filter(|b| b.contains("Ordered samples"))
            .count(),
        1
    );
    assert!(
        !bodies.iter().any(|b| b.contains("**Aiko** on Basecamp")),
        "{bodies:?}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("completed it in Basecamp")),
        "{bodies:?}"
    );
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let card = &feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == post.as_str())
        .unwrap()["card"];
    assert_eq!(card["fields"][0]["value"], "Done", "{card}");
    assert_eq!(card["actions"][1]["id"], "reopen");

    ok(
        &aiko,
        json!({"action": "disconnect_basecamp", "basecamp": bc}),
    );
    assert_eq!(ok(&aiko, json!({"action": "basecamps"})), json!([]));
}

/// The posts in a space whose card is of `kind`, by title.
fn tool_post(c: &Client, space: &str, title: &str) -> serde_json::Value {
    let feed = ok(c, json!({"action": "feed", "space": space}));
    feed.as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == title)
        .cloned()
        .unwrap_or_else(|| panic!("no {title} in {feed}"))
}

pub(crate) fn comment_bodies(c: &Client, post: &str) -> Vec<String> {
    let tree = ok(c, json!({"action": "tree", "post": post}));
    tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap_or("").to_string())
        .collect()
}

pub(crate) fn card_field(post: &serde_json::Value, label: &str) -> String {
    post["card"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .map(|f| f["value"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

#[test]
fn linear_issues_become_posts_and_write_back() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Product"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // Linear's GraphQL API, stood in for.
    type Shared = std::sync::Arc<std::sync::Mutex<serde_json::Value>>;
    let issue = |id: &str, title: &str, state: (&str, &str, &str), at: &str| {
        json!({"id": id, "identifier": format!("ENG-{}", &id[3..]), "title": title,
            "description": "Safari only", "url": format!("https://linear.app/acme/issue/{id}"),
            "priority": 2, "priorityLabel": "High", "dueDate": null, "updatedAt": at,
            "state": {"id": state.0, "name": state.1, "type": state.2}, "assignee": null,
            "labels": {"nodes": [{"name": "Bug"}]},
            "comments": {"nodes": []}})
    };
    let state: Shared = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "issues": [
            issue("is-12", "Fix sign-in", ("st-todo", "Todo", "unstarted"), "2026-12-17T01:00:00.000Z"),
            issue("is-9", "Old thing", ("st-done", "Done", "completed"), "2026-12-01T01:00:00.000Z")],
        "sent": [], "filters": []})));
    state.lock().unwrap()["issues"][0]["comments"]["nodes"] = json!([{"id": "cm-1", "body": "Seen on iOS too", "user": {"name": "mia", "displayName": "Mia"}}]);
    let states = json!({"st-todo": ["Todo", "unstarted"], "st-doing": ["In Progress", "started"], "st-done": ["Done", "completed"]});
    let st = state.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        if method != "POST" || path != "/graphql" {
            return (404, vec![], "{}".into());
        }
        if h.get("authorization").map(String::as_str) != Some("lin_api_test") {
            return (
                200,
                vec![],
                json!({"errors": [{"message": "Authentication required, not authenticated"}]})
                    .to_string(),
            );
        }
        let req: serde_json::Value = serde_json::from_slice(body).unwrap();
        let q = req["query"].as_str().unwrap();
        let v = &req["variables"];
        let mut s = st.lock().unwrap();
        let find = |s: &serde_json::Value, id: &str| {
            s["issues"]
                .as_array()
                .unwrap()
                .iter()
                .position(|i| i["id"] == id)
        };
        let data = if q.contains("teams(") {
            json!({"teams": {"nodes": [{"id": "team-1", "key": "ENG", "name": "Engineering"}]}})
        } else if q.contains("states(") {
            json!({"team": {"states": {"nodes": [
                {"id": "st-done", "name": "Done", "type": "completed", "position": 3},
                {"id": "st-todo", "name": "Todo", "type": "unstarted", "position": 1},
                {"id": "st-doing", "name": "In Progress", "type": "started", "position": 2}]}}})
        } else if q.contains("members(") {
            json!({"team": {"members": {"nodes": [{"id": "u-ken", "name": "ken", "displayName": "Ken", "email": "ken@acme.test"}]}}})
        } else if q.contains("issues(") {
            assert_eq!(v["f"]["team"]["id"]["eq"], "team-1");
            s["filters"].as_array_mut().unwrap().push(v["f"].clone());
            let since = v["f"]["updatedAt"]["gt"].as_str().unwrap_or("").to_string();
            let nodes: Vec<serde_json::Value> = s["issues"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| since.is_empty() || i["updatedAt"].as_str().unwrap() > since.as_str())
                .cloned()
                .collect();
            json!({"issues": {"nodes": nodes, "pageInfo": {"hasNextPage": false, "endCursor": null}}})
        } else if q.contains("projects(") {
            json!({"projects": {"nodes": []}})
        } else if q.contains("cycles(") {
            json!({"cycles": {"nodes": []}})
        } else if q.contains("commentCreate") {
            let i = find(&s, v["i"]["issueId"].as_str().unwrap()).unwrap();
            let b = v["i"]["body"].clone();
            s["sent"].as_array_mut().unwrap().push(b.clone());
            s["issues"][i]["comments"]["nodes"].as_array_mut().unwrap().push(
                json!({"id": "cm-ours", "body": b, "user": {"name": "aiko", "displayName": "Aiko"}}));
            json!({"commentCreate": {"success": true, "comment": {"id": "cm-ours"}}})
        } else if q.contains("issueUpdate") {
            let i = find(&s, v["id"].as_str().unwrap()).unwrap();
            let input = v["i"].clone();
            s["sent"].as_array_mut().unwrap().push(input.clone());
            if let Some(sid) = input["stateId"].as_str() {
                s["issues"][i]["state"] =
                    json!({"id": sid, "name": states[sid][0], "type": states[sid][1]});
            }
            if input.get("assigneeId").is_some() {
                s["issues"][i]["assignee"] = if input["assigneeId"] == "u-ken" {
                    json!({"id": "u-ken", "name": "ken", "displayName": "Ken"})
                } else {
                    serde_json::Value::Null
                };
            }
            if input.get("dueDate").is_some() {
                s["issues"][i]["dueDate"] = input["dueDate"].clone();
            }
            json!({"issueUpdate": {"success": true}})
        } else if q.contains("issue(id") {
            let i = find(&s, v["id"].as_str().unwrap()).unwrap();
            json!({"issue": s["issues"][i].clone()})
        } else {
            panic!("unexpected query {q}");
        };
        (200, vec![], json!({"data": data}).to_string())
    });
    let base = format!("{}/graphql", tiny_server(handler));

    let bad = err(
        &aiko,
        json!({"action": "tool_projects", "space": space, "tool": "linear", "token": "nope", "base": base}),
    );
    assert!(bad.to_string().contains("refused the token"), "{bad}");
    let teams = ok(
        &aiko,
        json!({"action": "tool_projects", "space": space, "tool": "linear", "token": "lin_api_test", "base": base}),
    );
    assert_eq!(
        teams,
        json!([{"id": "team-1", "name": "Engineering", "extra": "ENG"}])
    );
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "linear", "token": "lin_api_test", "project": "eng", "base": base}),
    );
    assert_eq!(
        added["project"],
        json!({"id": "team-1", "name": "Engineering"})
    );
    let conn = added["id"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "tool_sync", "connection": conn}));
    let list = ok(&aiko, json!({"action": "tool_connections", "space": space}));
    assert_eq!(list[0]["tool"], "linear");
    assert_eq!(list[0]["error"], serde_json::Value::Null, "{list}");
    assert!(!list.to_string().contains("lin_api_test"));

    // The open issue is a post with its card and comment; the finished one
    // from before we followed the team isn't.
    ok(&aiko, json!({"action": "sync"}));
    let p = tool_post(&aiko, &space, "Fix sign-in");
    let post = p["id"].as_str().unwrap().to_string();
    assert_eq!(p["card"]["kind"], "linear_issue");
    assert_eq!(card_field(&p, "Key"), "ENG-12");
    assert_eq!(card_field(&p, "Status"), "Todo");
    assert_eq!(card_field(&p, "Priority"), "High");
    assert_eq!(card_field(&p, "Labels"), "Bug");
    assert_eq!(
        p["card"]["actions"][1]["params"]["statuses"][0]["name"],
        "Todo"
    );
    assert_eq!(
        p["card"]["actions"][4]["params"],
        json!({"do": "close", "post": post})
    );
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    assert!(!feed.to_string().contains("Old thing"));
    assert!(comment_bodies(&aiko, &post)
        .iter()
        .any(|b| b.contains("**Mia** on Linear") && b.contains("Seen on iOS too")));

    let statuses = ok(&aiko, json!({"action": "tool_statuses", "post": post}));
    let names: Vec<&str> = statuses
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Todo", "In Progress", "Done"]);
    assert_eq!(
        ok(&aiko, json!({"action": "tool_people", "post": post})),
        json!([{"id": "u-ken", "name": "Ken", "extra": "ken@acme.test"}])
    );

    // Writing back.
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "comment", "body": "Thanks <3"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "status", "status": "in progress"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "assign", "assignee": "ken@acme.test"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "due", "due": "2027-01-10"}),
    );
    err(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "due", "due": "soon"}),
    );
    err(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "status", "status": "Shipped"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "close"}),
    );
    let sent = state.lock().unwrap()["sent"].clone();
    assert!(
        sent[0]
            .as_str()
            .unwrap()
            .starts_with("Thanks <3\n\n— Aiko, from Blastfurnace"),
        "{sent}"
    );
    assert_eq!(sent[1], json!({"stateId": "st-doing"}));
    assert_eq!(sent[2], json!({"assigneeId": "u-ken"}));
    assert_eq!(sent[3], json!({"dueDate": "2027-01-10"}));
    assert_eq!(sent[4], json!({"stateId": "st-done"}));
    ok(&aiko, json!({"action": "sync"}));
    let p = tool_post(&aiko, &space, "Fix sign-in");
    assert_eq!(card_field(&p, "Status"), "Done");
    assert_eq!(card_field(&p, "Assignee"), "Ken");
    assert_eq!(card_field(&p, "Due"), "2027-01-10");
    assert_eq!(p["card"]["actions"][4]["id"], "reopen");
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");

    // Linear reports our own changes and comment: nothing twice. Then
    // someone reopens it in Linear.
    {
        let mut s = state.lock().unwrap();
        s["issues"][0]["updatedAt"] = json!("2099-01-01T00:00:00.000Z");
    }
    ok(&aiko, json!({"action": "tool_sync", "connection": conn}));
    {
        let mut s = state.lock().unwrap();
        s["issues"][0]["state"] = json!({"id": "st-todo", "name": "Todo", "type": "unstarted"});
        s["issues"][0]["updatedAt"] = json!("2099-01-02T00:00:00.000Z");
    }
    ok(&aiko, json!({"action": "tool_sync", "connection": conn}));
    let f = state.lock().unwrap()["filters"].clone();
    assert!(
        f.as_array().unwrap().last().unwrap()["updatedAt"]["gt"].is_string(),
        "{f}"
    );
    ok(&aiko, json!({"action": "sync"}));
    let bodies = comment_bodies(&aiko, &post);
    assert!(
        !bodies
            .iter()
            .any(|b| b.contains("on Linear") && b.contains("Thanks")),
        "{bodies:?}"
    );
    assert_eq!(
        bodies
            .iter()
            .filter(|b| b.contains("Seen on iOS too"))
            .count(),
        1
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("Aiko moved it to Done in Linear")),
        "{bodies:?}"
    );
    assert_eq!(
        bodies.iter().filter(|b| b.contains("Moved to")).count(),
        1,
        "{bodies:?}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("Moved to Todo in Linear (was Done)")),
        "{bodies:?}"
    );
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["state"], "open", "{tree}");

    ok(
        &aiko,
        json!({"action": "disconnect_tool", "connection": conn}),
    );
    assert_eq!(ok(&aiko, json!({"action": "tool_connections"})), json!([]));
}

#[test]
fn jira_issues_become_posts_and_write_back() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Ops"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // Jira Cloud's REST API, stood in for.
    type Shared = std::sync::Arc<std::sync::Mutex<serde_json::Value>>;
    let status = |id: &str, name: &str, cat: &str| json!({"id": id, "name": name, "statusCategory": {"key": cat}});
    let state: Shared = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "issue": {"id": "10042", "key": "OPS-7", "fields": {
            "summary": "Renew the certificate",
            "description": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "Before Friday"}]}]},
            "status": status("1", "To Do", "new"), "assignee": null, "priority": {"name": "High"},
            "duedate": null, "labels": ["infra"], "updated": "2026-12-17T01:00:00.000+0000"}},
        "comments": [{"id": "9000", "author": {"displayName": "Mia"},
            "body": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Ordered it"}]}]}}],
        "sent": [], "jql": []})));
    let st = state.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        if h.get("authorization").map(String::as_str) != Some("Basic YWlrb0BhY21lLnRlc3Q6anQtMQ==")
        {
            return (401, vec![], "{}".into());
        }
        let (p, _q) = path.split_once('?').unwrap_or((path, ""));
        let mut s = st.lock().unwrap();
        let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let out = match (method, p) {
            ("GET", "/rest/api/3/project/search") => {
                json!({"values": [{"id": "10000", "key": "OPS", "name": "Operations"}], "isLast": true})
            }
            ("GET", "/rest/api/3/project/10000/statuses") => json!([{"name": "Task", "statuses": [
                {"id": "1", "name": "To Do", "statusCategory": {"key": "new"}},
                {"id": "3", "name": "In Progress", "statusCategory": {"key": "indeterminate"}},
                {"id": "5", "name": "Done", "statusCategory": {"key": "done"}}]}]),
            ("POST", "/rest/api/3/search/jql") => {
                s["jql"].as_array_mut().unwrap().push(body["jql"].clone());
                json!({"issues": [s["issue"].clone()], "isLast": true})
            }
            ("GET", "/rest/api/3/issue/10042") => s["issue"].clone(),
            ("GET", "/rest/api/3/issue/10042/comment") => {
                json!({"comments": s["comments"].clone()})
            }
            ("POST", "/rest/api/3/issue/10042/comment") => {
                s["sent"].as_array_mut().unwrap().push(body["body"].clone());
                let mine = json!({"id": "9001", "author": {"displayName": "Aiko"}, "body": body["body"].clone()});
                s["comments"].as_array_mut().unwrap().push(mine);
                return (201, vec![], json!({"id": "9001"}).to_string());
            }
            ("GET", "/rest/api/3/issue/10042/transitions") => json!({"transitions": [
                {"id": "21", "to": {"id": "3", "name": "In Progress", "statusCategory": {"key": "indeterminate"}}},
                {"id": "31", "to": {"id": "5", "name": "Done", "statusCategory": {"key": "done"}}}]}),
            ("POST", "/rest/api/3/issue/10042/transitions") => {
                let t = body["transition"]["id"].as_str().unwrap().to_string();
                s["sent"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(format!("transition {t}")));
                s["issue"]["fields"]["status"] = if t == "31" {
                    json!({"id": "5", "name": "Done", "statusCategory": {"key": "done"}})
                } else {
                    json!({"id": "3", "name": "In Progress", "statusCategory": {"key": "indeterminate"}})
                };
                return (204, vec![], String::new());
            }
            ("GET", "/rest/api/3/user/assignable/search") => {
                json!([{"accountId": "acc-ken", "displayName": "Ken", "emailAddress": "ken@acme.test"}])
            }
            ("PUT", "/rest/api/3/issue/10042/assignee") => {
                s["sent"].as_array_mut().unwrap().push(body.clone());
                s["issue"]["fields"]["assignee"] =
                    json!({"accountId": "acc-ken", "displayName": "Ken"});
                return (204, vec![], String::new());
            }
            ("PUT", "/rest/api/3/issue/10042") => {
                s["sent"].as_array_mut().unwrap().push(body.clone());
                s["issue"]["fields"]["duedate"] = body["fields"]["duedate"].clone();
                return (204, vec![], String::new());
            }
            _ => return (404, vec![], "{}".into()),
        };
        (200, vec![], out.to_string())
    });
    let base = tiny_server(handler);
    err(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "jira", "token": "jt-1", "project": "OPS", "base": base}),
    );
    let added = ok(
        &aiko,
        json!({"action": "connect_tool", "space": space, "tool": "jira", "token": "jt-1", "email": "aiko@acme.test", "project": "OPS", "base": base}),
    );
    let conn = added["id"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "tool_sync", "connection": conn}));
    ok(&aiko, json!({"action": "sync"}));
    let p = tool_post(&aiko, &space, "Renew the certificate");
    let post = p["id"].as_str().unwrap().to_string();
    assert_eq!(p["card"]["kind"], "jira_issue");
    assert_eq!(card_field(&p, "Key"), "OPS-7");
    assert_eq!(card_field(&p, "Status"), "To Do");
    assert_eq!(card_field(&p, "Link"), format!("{base}/browse/OPS-7"));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["body"], "Before Friday");
    assert!(comment_bodies(&aiko, &post)
        .iter()
        .any(|b| b.contains("**Mia** on Jira:\n\nOrdered it")));

    let st = ok(&aiko, json!({"action": "tool_statuses", "post": post}));
    assert_eq!(st[1], json!({"id": "5", "name": "Done", "done": true}));
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "comment", "body": "Renewed.\nAll good"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "assign", "assignee": "Ken"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "due", "due": "2027-01-10"}),
    );
    ok(
        &aiko,
        json!({"action": "tool_action", "post": post, "do": "close"}),
    );
    let sent = state.lock().unwrap()["sent"].clone();
    assert_eq!(
        sent[0]["content"][0]["content"][0]["text"], "Renewed.",
        "{sent}"
    );
    assert_eq!(sent[0]["content"][1]["content"][0]["text"], "All good");
    assert_eq!(sent[1], json!({"accountId": "acc-ken"}));
    assert_eq!(sent[2], json!({"fields": {"duedate": "2027-01-10"}}));
    assert_eq!(sent[3], "transition 31");

    // The next sync sees our comment and changes: no duplicates.
    state.lock().unwrap()["issue"]["fields"]["updated"] = json!("2099-01-01T00:00:00.000+0000");
    ok(&aiko, json!({"action": "tool_sync", "connection": conn}));
    let jql = state.lock().unwrap()["jql"].clone();
    assert!(
        jql.as_array()
            .unwrap()
            .last()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("updated >= -"),
        "{jql}"
    );
    ok(&aiko, json!({"action": "sync"}));
    let p = tool_post(&aiko, &space, "Renew the certificate");
    assert_eq!(card_field(&p, "Status"), "Done");
    assert_eq!(card_field(&p, "Assignee"), "Ken");
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["state"], "resolved");
    let bodies = comment_bodies(&aiko, &post);
    assert!(
        !bodies
            .iter()
            .any(|b| b.contains("Renewed") && b.contains("on Jira")),
        "{bodies:?}"
    );
    assert!(!bodies.iter().any(|b| b.contains("Moved to")), "{bodies:?}");
}

#[test]
fn members_ask_the_servers_ai_through_a_plan_or_any_key() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();

    // The groups and order the apps show.
    let p = ok(&ken, json!({"action": "server_ai_providers"}));
    let subs: Vec<&str> = p["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(subs, ["claude-code", "codex"]);
    let keys: Vec<&str> = p["api_keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 30);
    assert_eq!(&keys[..4], ["openai", "anthropic", "google", "xai"]);
    assert_eq!(keys[29], "hostingerRouter");

    // No AI set yet.
    err(&aiko, json!({"action": "ai_complete", "prompt": "hi"}));

    // Claude Code signed in on the server's machine (a stand-in here).
    let bin = tempfile::tempdir().unwrap();
    let log = bin.path().join("log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{0}'\ninput=$(cat)\nprintf 'stdin:%s\\n' \"$input\" >> '{0}'\necho \"From your plan: $input\"\n",
        log.display()
    );
    for name in ["claude", "codex"] {
        let p = bin.path().join(name);
        std::fs::write(&p, &script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("BLASTFURNACE_AI_PATH", bin.path());
    err(
        &aiko,
        json!({"action": "set_server_ai", "provider": "claude-code", "endpoint": "http://x"}),
    );
    let r = ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "claude-code", "model": "sonnet"}),
    );
    assert_eq!(r["endpoint"], "", "{r}");
    // Ken isn't in a space yet.
    err(&ken, json!({"action": "ai_complete", "prompt": "hi"}));
    let a = ok(
        &aiko,
        json!({"action": "ai_complete", "system": "Be brief.", "prompt": "Name a colour", "space": space}),
    );
    assert_eq!(a["text"], "From your plan: Name a colour", "{a}");
    assert_eq!(a["provider"], "claude-code");
    let seen = std::fs::read_to_string(&log).unwrap();
    assert!(seen.contains("-p --output-format text --tools  --setting-sources  --no-session-persistence --system-prompt Be brief. --model sonnet"), "{seen}");

    ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "codex"}),
    );
    let a = ok(
        &aiko,
        json!({"action": "ai_complete", "prompt": "Count to two"}),
    );
    assert!(a["text"].as_str().unwrap().ends_with("Count to two"), "{a}");
    assert!(std::fs::read_to_string(&log)
        .unwrap()
        .contains("exec --skip-git-repo-check --sandbox read-only --color never -"));

    // An API-key provider from the list, here with its address overridden.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let groq = tiny_server(std::sync::Arc::new(move |m, p, h, body| {
        s2.lock().unwrap().push(format!(
            "{m} {p} {}",
            h.get("authorization").cloned().unwrap_or_default()
        ));
        let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let said = v["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        (200, vec![], json!({"model": v["model"], "choices": [{"message": {"content": format!("Groq: {said}")}}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}).to_string())
    }));
    ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "groq", "model": "llama-4", "endpoint": format!("{groq}/openai/v1"), "key": "gsk_test"}),
    );
    let a = ok(
        &aiko,
        json!({"action": "ai_complete", "prompt": "Hello", "space": space}),
    );
    assert_eq!(a["text"], "Groq: Hello");
    assert_eq!(a["vendor"], "Groq");
    assert_eq!(
        seen.lock().unwrap()[0],
        "POST /openai/v1/chat/completions Bearer gsk_test"
    );
    // Ken joins and can ask too; nothing he sees shows the key.
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(
        ok(&ken, json!({"action": "ai_complete", "prompt": "Hi"}))["text"],
        "Groq: Hi"
    );
    let s = ok(&aiko, json!({"action": "server_ai"}));
    assert_eq!(s["provider"], "groq");
    assert!(!s.to_string().contains("gsk_test"));
}

#[test]
fn claude_connects_to_one_workspace_with_oauth() {
    use base64::Engine;
    use sha2::Digest;
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let studio = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let other = ok(&aiko, json!({"action": "create_space", "name": "Private"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let first = ok(
        &aiko,
        json!({"action": "post", "space": studio, "title": "Paper stock", "body": "Matte?"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let secret_post = ok(
        &aiko,
        json!({"action": "post", "space": other, "title": "Salaries", "body": "…"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    let mcp_url = ok(&aiko, json!({"action": "connector_url", "space": studio}))["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(mcp_url, format!("{url}/mcp?space={studio}"));

    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap();
    // Without a token: where to sign in.
    let r = http.post(format!("{url}/mcp")).body("{}").send().unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .contains("/.well-known/oauth-protected-resource"));
    let meta: serde_json::Value = http
        .get(format!("{url}/.well-known/oauth-authorization-server"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert!(meta["registration_endpoint"]
        .as_str()
        .unwrap()
        .ends_with("/oauth/register"));
    assert_eq!(meta["code_challenge_methods_supported"], json!(["S256"]));

    // Claude registers, sends Aiko to sign in, and swaps the code.
    let reg: serde_json::Value = http
        .post(format!("{url}/oauth/register"))
        .json(&json!({"client_name": "Claude", "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let cid = reg["client_id"].as_str().unwrap().to_string();
    let verifier = "v".repeat(50);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let q = [
        ("response_type", "code"),
        ("client_id", cid.as_str()),
        ("redirect_uri", "https://claude.ai/api/mcp/auth_callback"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", "st8"),
        ("resource", mcp_url.as_str()),
    ];
    let page = http
        .get(format!("{url}/oauth/authorize"))
        .query(&q)
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(
        page.contains("<b>Claude</b> wants to work in the <b>Studio</b> workspace"),
        "{page}"
    );
    let mut form: Vec<(&str, &str)> = q.to_vec();
    form.push(("space", studio.as_str()));
    form.push(("handle", "aiko"));
    form.push(("password", "wrong"));
    let bad = http
        .post(format!("{url}/oauth/authorize"))
        .form(&form)
        .send()
        .unwrap();
    assert_eq!(bad.status(), 200);
    assert!(bad.text().unwrap().contains("Wrong handle or password"));
    form.pop();
    form.push(("password", "correct horse battery"));
    let r = http
        .post(format!("{url}/oauth/authorize"))
        .form(&form)
        .send()
        .unwrap();
    assert!(r.status().is_redirection(), "{}", r.status());
    let to = r.headers()["location"].to_str().unwrap().to_string();
    assert!(
        to.starts_with("https://claude.ai/api/mcp/auth_callback?code=")
            && to.ends_with("&state=st8"),
        "{to}"
    );
    let code = to
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let swap = |verifier: &str| {
        http.post(format!("{url}/oauth/token"))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", "https://claude.ai/api/mcp/auth_callback"),
                ("client_id", cid.as_str()),
                ("code_verifier", verifier),
            ])
            .send()
            .unwrap()
    };
    let tok: serde_json::Value = swap(&verifier).json().unwrap();
    let access = tok["access_token"].as_str().expect("token").to_string();
    // A code works once.
    assert_eq!(swap(&verifier).status(), 400);

    let rpc = |body: serde_json::Value| -> serde_json::Value {
        http.post(format!("{url}/mcp"))
            .bearer_auth(&access)
            .json(&body)
            .send()
            .unwrap()
            .json()
            .unwrap()
    };
    let init = rpc(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "blastfurnace");
    let tools = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"comment") && names.contains(&"feed"),
        "{names:?}"
    );
    assert!(
        !names.contains(&"lanes")
            && !names.contains(&"memory_write")
            && !names.contains(&"sign_out")
    );
    let call = |id: i64, name: &str, args: serde_json::Value| {
        rpc(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}))["result"].clone()
    };
    // The space is filled in, and only this workspace shows.
    let feed = call(3, "feed", json!({}));
    assert_eq!(feed["isError"], false, "{feed}");
    assert!(feed["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Paper stock"));
    assert!(!feed["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Salaries"));
    let spaces = call(4, "spaces", json!({}));
    assert!(!spaces.to_string().contains("Private"), "{spaces}");
    assert_eq!(call(5, "feed", json!({"space": other}))["isError"], true);
    assert_eq!(
        call(6, "tree", json!({"post": secret_post}))["isError"],
        true
    );
    // It replies as Aiko, from its own device.
    let c = call(
        7,
        "comment",
        json!({"post": first, "body": "Matte, recycled."}),
    );
    assert_eq!(c["isError"], false, "{c}");
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": first}));
    assert_eq!(tree["comments"][0]["body"], "Matte, recycled.");
    assert_eq!(tree["comments"][0]["author"]["handle"], "aiko");

    // It shows as a connector; signing it out ends it at once.
    let list = ok(&aiko, json!({"action": "connectors"}));
    assert_eq!(list[0]["name"], "Claude (Studio)");
    assert_eq!(list[0]["live"], true);
    ok(
        &aiko,
        json!({"action": "disconnect_connector", "connector": list[0]["id"]}),
    );
    let r = http
        .post(format!("{url}/mcp"))
        .bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 401);
    // And refreshing doesn't bring it back.
    let r = http
        .post(format!("{url}/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", tok["refresh_token"].as_str().unwrap()),
        ])
        .send()
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[test]
fn admins_see_health_change_settings_and_hand_out_admin_keys() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    // Only server admins (Aiko, the first account).
    err(&ken, json!({"action": "admin_health"}));
    err(&ken, json!({"action": "admin_settings"}));

    let h = ok(&aiko, json!({"action": "admin_health"}));
    assert!(
        matches!(h["status"].as_str(), Some("ok" | "warning")),
        "{h}"
    );
    let ids: Vec<&str> = h["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    for want in [
        "version", "uptime", "accounts", "spaces", "runs", "mcp", "basecamp", "ai", "audit",
        "errors",
    ] {
        assert!(ids.contains(&want), "{want} missing from {ids:?}");
    }
    let accounts = h["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "accounts")
        .unwrap();
    assert_eq!(accounts["value"], 2);

    let st = ok(&aiko, json!({"action": "admin_settings"}));
    let field = |st: &serde_json::Value, k: &str| {
        st["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == k)
            .cloned()
            .unwrap_or_else(|| panic!("no {k}"))
    };
    assert_eq!(field(&st, "registration")["value"], "open");
    assert_eq!(field(&st, "registration")["restart"], false);
    assert_eq!(field(&st, "log_retention_days")["value"], 90);
    assert_eq!(field(&st, "signpost")["value"], false);
    // Logs and who may join apply now; the name at the next start.
    let r = ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"log_retention_days": 30}}),
    );
    assert_eq!(r["restart_needed"], false);
    let r = ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"name": "Studio server", "registration": "invite"}}),
    );
    assert_eq!(r["restart_needed"], true);
    let st = ok(&aiko, json!({"action": "admin_settings"}));
    assert_eq!(field(&st, "log_retention_days")["value"], 30);
    assert_eq!(field(&st, "name")["value"], "Studio server");
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"registration": "everyone"}}),
    );
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"bogus": 1}}),
    );
    // Limits.
    assert_eq!(field(&st, "upload_limit_mb")["value"], 4);
    assert_eq!(field(&st, "digest_hour")["group"], "Bellows");
    assert_eq!(field(&st, "digest_hour")["max"], 23);
    assert_eq!(field(&st, "upload_limit_mb")["min"], 1);
    let r = ok(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"sign_in_attempts": 25, "ai_asks_per_hour": 100, "upload_limit_mb": 8}}),
    );
    assert_eq!(r["restart_needed"], true);
    let st = ok(&aiko, json!({"action": "admin_settings"}));
    assert_eq!(field(&st, "sign_in_attempts")["value"], 25);
    assert_eq!(field(&st, "ai_asks_per_hour")["value"], 100);
    assert_eq!(field(&st, "upload_limit_mb")["value"], 8);
    assert!(field(&st, "name").get("flag").is_none());
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"digest_hour": 30}}),
    );
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"upload_limit_mb": 0}}),
    );
    err(
        &aiko,
        json!({"action": "set_admin_settings", "values": {"https_listen": "not an address"}}),
    );

    // Anchoring: the command stays what the server's machine set.
    ok(
        &aiko,
        json!({"action": "set_admin_anchor", "chain": "btc", "every_minutes": 30}),
    );
    let a = ok(&aiko, json!({"action": "admin_anchor"}));
    assert_eq!(a["chain"], "btc");
    assert_eq!(a["every_minutes"], 30);
    let http = crate::tests::http();
    let sess = aiko.session().unwrap().unwrap();
    http.put(format!("{url}/v1/admin/anchor"))
        .bearer_auth(&sess.token)
        .json(&json!({"chain": "btc", "command": "/bin/sh -c evil", "every_minutes": 30, "explorer": ""}))
        .send()
        .unwrap();
    assert_eq!(ok(&aiko, json!({"action": "admin_anchor"}))["command"], "");

    let audit = ok(&aiko, json!({"action": "admin_audit"}));
    assert!(audit.to_string().contains("setting_changed"), "{audit}");
    let logs = ok(&aiko, json!({"action": "admin_logs", "limit": 5}));
    assert!(logs.is_array());

    // An admin key reaches the admin API and nothing else.
    let k = ok(
        &aiko,
        json!({"action": "create_admin_key", "name": "Syrup agent"}),
    );
    let key = k["key"].as_str().unwrap().to_string();
    assert!(key.starts_with("bfadm_"));
    let get = |path: &str| {
        http.get(format!("{url}{path}"))
            .bearer_auth(&key)
            .send()
            .unwrap()
    };
    assert_eq!(get("/v1/admin/health").status(), 200);
    assert_eq!(get("/v1/admin/settings").status(), 200);
    assert_eq!(get("/v1/admin/firewall").status(), 200);
    assert_eq!(get("/v1/admin/ai/providers").status(), 200);
    assert_eq!(get("/v1/me").status(), 403);
    assert_eq!(get("/v1/connectors").status(), 403);
    // It can't make more keys.
    let r = http
        .post(format!("{url}/v1/admin/keys"))
        .bearer_auth(&key)
        .json(&json!({"name": "x"}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 403);
    let keys = ok(&aiko, json!({"action": "admin_keys"}));
    assert_eq!(keys[0]["name"], "Syrup agent");
    assert!(!keys.to_string().contains(&key));
    ok(&aiko, json!({"action": "revoke_admin_key", "key": k["id"]}));
    assert_eq!(get("/v1/admin/health").status(), 401);
}

#[test]
fn meeting_minutes_become_posts_and_their_action_items_to_dos() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko Tanaka", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken Sato", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    // Granola and Fireflies, stood in for.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let mock = tiny_server(std::sync::Arc::new(move |m, p, h, body| {
        let auth = h.get("authorization").cloned().unwrap_or_default();
        s2.lock().unwrap().push(format!("{m} {p} {auth}"));
        let (path, _) = p.split_once('?').unwrap_or((p, ""));
        match (m, path, auth.as_str()) {
            ("GET", "/v1/notes", "Bearer grn_test") => (200, vec![], json!({"notes": [
                {"id": "not_AAAAAAAAAAAAAA", "object": "note", "title": "Catalogue kickoff", "created_at": "2026-12-16T01:00:00Z", "updated_at": "2026-12-16T02:00:00Z", "deleted_at": null}
            ], "hasMore": false, "cursor": null}).to_string()),
            ("GET", "/v1/notes/not_AAAAAAAAAAAAAA", "Bearer grn_test") => (200, vec![], json!({
                "id": "not_AAAAAAAAAAAAAA", "title": "Catalogue kickoff", "created_at": "2026-12-16T01:00:00Z",
                "web_url": "https://notes.granola.ai/d/abc", "attendees": [{"name": "Aiko Tanaka"}, {"name": "Ken Sato"}],
                "summary_markdown": "## Decisions\n- Matte paper\n\n## Action items\n- Ken: get printer quotes\n- Book the photographer (Aiko)\n- Draft the copy"
            }).to_string()),
            ("POST", "/graphql", "Bearer ff_test") => {
                let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
                assert!(v["query"].as_str().unwrap().contains("transcripts"));
                (200, vec![], json!({"data": {"transcripts": [{
                    "id": "ff1", "title": "Weekly sync", "date": 1797400000000.0, "transcript_url": "https://app.fireflies.ai/view/ff1",
                    "participants": ["aiko@example.com", "ken@example.com"],
                    "summary": {"overview": "We reviewed the schedule.", "action_items": "**Ken Sato**\nSend the deck (03:10)\n\n**Aiko**\nCall the venue (10:02)"}
                }]}}).to_string())
            }
            _ => (401, vec![], "{}".into()),
        }
    }));

    // Ken isn't a space admin.
    err(
        &ken,
        json!({"action": "connect_meetings", "space": space, "provider": "granola", "api_key": "grn_test", "base": mock}),
    );
    err(
        &aiko,
        json!({"action": "connect_meetings", "space": space, "provider": "otter", "api_key": "x"}),
    );
    let g = ok(
        &aiko,
        json!({"action": "connect_meetings", "space": space, "provider": "granola", "api_key": "grn_test", "base": mock}),
    );
    assert_eq!(g["meetings"], 1, "{g}");
    let f = ok(
        &aiko,
        json!({"action": "connect_meetings", "space": space, "provider": "fireflies", "api_key": "ff_test", "base": mock}),
    );
    assert_eq!(f["meetings"], 1, "{f}");
    // Read again: nothing twice.
    assert_eq!(
        ok(
            &aiko,
            json!({"action": "meetings_sync", "meetings": g["id"]})
        )["meetings"],
        0
    );
    let list = ok(&aiko, json!({"action": "meeting_sources", "space": space}));
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("grn_test"));

    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let find = |t: &str| {
        feed.as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == t)
            .cloned()
            .unwrap_or_else(|| panic!("no {t} in {feed}"))
    };
    let kickoff = find("Catalogue kickoff");
    assert_eq!(kickoff["card"]["kind"], "meeting");
    let fields = kickoff["card"]["fields"].to_string();
    assert!(
        fields.contains("Granola") && fields.contains("• get printer quotes (Ken)"),
        "{fields}"
    );
    let action = &kickoff["card"]["actions"][0];
    assert_eq!(action["action"], "meeting_tasks");
    assert_eq!(action["params"]["post"], kickoff["id"]);
    assert_eq!(action["params"]["items"].as_array().unwrap().len(), 3);
    let weekly = find("Weekly sync");
    assert!(
        weekly["card"]["fields"]
            .to_string()
            .contains("• Send the deck (Ken Sato)"),
        "{weekly}"
    );

    // One step: to-dos, assigned by name.
    let post = kickoff["id"].as_str().unwrap();
    let made = ok(&aiko, json!({"action": "meeting_tasks", "post": post}));
    let owners: Vec<serde_json::Value> = made["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["owner"].clone())
        .collect();
    assert_eq!(
        owners,
        vec![json!("ken"), json!("aiko"), serde_json::Value::Null]
    );
    ok(&aiko, json!({"action": "sync"}));
    let tasks = ok(
        &ken,
        json!({"action": "tasks", "space": space, "mine": true}),
    );
    ok(&ken, json!({"action": "sync"}));
    let tasks = if tasks.as_array().is_some_and(|a| a.is_empty()) {
        ok(
            &ken,
            json!({"action": "tasks", "space": space, "mine": true}),
        )
    } else {
        tasks
    };
    assert!(tasks.to_string().contains("get printer quotes"), "{tasks}");

    // Chosen items, one to a person by handle.
    let made = ok(
        &aiko,
        json!({"action": "meeting_tasks", "post": weekly["id"], "items": [{"text": "Call the venue", "owner": "ken"}]}),
    );
    assert_eq!(made["tasks"].as_array().unwrap().len(), 1);

    // Minutes from anywhere else.
    let imp = ok(
        &ken,
        json!({"action": "meeting_import", "space": space, "title": "Zoom: budget", "source": "Zoom", "id": "z1",
               "minutes": "Summary of the call.\n\nNext steps:\n- Aiko: approve the budget\n- File the invoice"}),
    );
    assert_eq!(imp["action_items"], 2, "{imp}");
    let again = ok(
        &ken,
        json!({"action": "meeting_import", "space": space, "title": "Zoom: budget", "source": "Zoom", "id": "z1", "minutes": "Same"}),
    );
    assert_eq!(again["post"], imp["post"]);

    ok(
        &aiko,
        json!({"action": "disconnect_meetings", "meetings": f["id"]}),
    );
    assert_eq!(
        ok(&aiko, json!({"action": "meeting_sources"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn log_retention_reads_back_and_escrow_holders_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir, "solo");
    assert!(
        ok(&c, json!({"action": "log_retention"}))["days"]
            .as_i64()
            .unwrap()
            > 0
    );
    ok(&c, json!({"action": "log_retention", "days": 45}));
    assert_eq!(ok(&c, json!({"action": "log_retention"}))["days"], 45);
    assert_eq!(ok(&c, json!({"action": "log_escrow"})), json!([]));
    err(&c, json!({"action": "log_escrow", "remove": "nope"}));
}

#[test]
fn gantt_goals_and_portfolios() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let caps = ok(&aiko, json!({"action": "capabilities"}));
    for f in ["goals", "portfolios", "tasks.dependencies"] {
        assert!(caps.to_string().contains(f), "{caps}");
    }
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Beta", "kind": "closed", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let other = ok(
        &aiko,
        json!({"action": "create_space", "name": "Secret", "kind": "closed", "project": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Beta plan"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let day = 86_400_000i64;
    let now = blastfurnace_proto::now_ms();
    let design = ok(
        &aiko,
        json!({"action": "task", "post": post, "title": "Design", "start": now - 2 * day, "due": now + day}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    let build = ok(
        &aiko,
        json!({"action": "task", "post": post, "title": "Build", "owner": "ken", "start": now + day, "due": now + 4 * day,
               "depends_on": [{"task": design, "lag_days": 1}]}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    let beta = ok(
        &aiko,
        json!({"action": "task", "post": post, "title": "Beta out", "milestone": true, "due": now + 5 * day}),
    )["task"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "task_depend", "task": beta, "waits_for": build}),
    );
    // Design waiting for the milestone would be a loop.
    let e = err(
        &aiko,
        json!({"action": "task_depend", "task": design, "waits_for": beta}),
    );
    assert!(e.to_string().contains("loop"), "{e}");
    // Changing the status (as an older app would) keeps the plan.
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "task_status", "task": design, "status": "done"}),
    );
    ok(&aiko, json!({"action": "sync"}));

    let g = ok(&ken, json!({"action": "gantt", "space": space}));
    let tasks = g["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3, "{g}");
    let find = |id: &str| tasks.iter().find(|t| t["id"] == id).unwrap().clone();
    assert_eq!(find(&design)["start"], now - 2 * day);
    assert_eq!(find(&design)["status"], "done");
    assert_eq!(find(&build)["depends_on"][0]["task"], design.as_str());
    assert_eq!(find(&build)["depends_on"][0]["lag_days"], 1);
    assert_eq!(find(&build)["owner"]["handle"], "ken");
    assert_eq!(find(&beta)["milestone"], true);
    assert_eq!(find(&beta)["waiting"], true);
    assert_eq!(find(&beta)["depends_on"][0]["task"], build.as_str());
    // Task answers carry the plan too.
    let mine = ok(&ken, json!({"action": "tasks", "mine": true}));
    assert_eq!(mine[0]["start"], now + day);
    // Clearing a start.
    ok(
        &aiko,
        json!({"action": "task", "task": build, "post": post, "title": "Build", "owner": "ken", "due": now + 4 * day, "start": null}),
    );
    let g = ok(&aiko, json!({"action": "gantt", "space": space}));
    assert!(g["tasks"].to_string().contains(&build));
    let b = g["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == build.as_str())
        .unwrap()
        .clone();
    assert!(b["start"].is_null(), "{b}");
    assert_eq!(b["depends_on"][0]["task"], design.as_str());

    // Goals.
    let goal = ok(
        &aiko,
        json!({"action": "goal", "space": space, "title": "Ship the beta", "target": now + 5 * day, "owner": "ken"}),
    )["goal"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "goal_link", "goal": goal, "target": post}),
    );
    err(
        &aiko,
        json!({"action": "goal_link", "goal": goal, "target": "t_nothing"}),
    );
    ok(&ken, json!({"action": "sync"}));
    let gs = ok(&ken, json!({"action": "goals", "space": space}));
    assert_eq!(gs[0]["title"], "Ship the beta");
    assert_eq!(gs[0]["tasks_total"], 3);
    assert_eq!(gs[0]["tasks_done"], 1);
    assert_eq!(gs[0]["progress"], 33);
    assert_eq!(gs[0]["owner"]["handle"], "ken");
    // Change only the status; the rest keeps.
    ok(
        &ken,
        json!({"action": "goal", "goal": goal, "status": "at_risk"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let gs = ok(&aiko, json!({"action": "goals", "goal": goal}));
    assert_eq!(gs[0]["status"], "at_risk");
    assert_eq!(gs[0]["target"], now + 5 * day);
    assert_eq!(gs[0]["owner"]["handle"], "ken");
    let g = ok(&aiko, json!({"action": "gantt", "space": space}));
    assert_eq!(g["goals"][0]["id"], goal.as_str());
    assert!(g["tasks"][0]["goals"].to_string().contains(&goal));

    // Portfolios.
    err(
        &ken,
        json!({"action": "set_portfolio", "name": "Not mine", "spaces": [other]}),
    );
    let pf = ok(
        &aiko,
        json!({"action": "set_portfolio", "name": "Launches", "spaces": [space, other], "shared": true}),
    )["portfolio"]
        .as_str()
        .unwrap()
        .to_string();
    let p = ok(&aiko, json!({"action": "portfolio", "portfolio": pf}));
    assert_eq!(p["spaces"].as_array().unwrap().len(), 2, "{p}");
    let beta_row = &p["spaces"][0];
    assert_eq!(beta_row["name"], "Beta");
    assert_eq!(beta_row["open"], 2);
    assert_eq!(beta_row["done"], 1);
    assert_eq!(beta_row["milestones"][0]["task"], beta.as_str());
    assert_eq!(beta_row["goals"]["at_risk"], 1);
    assert_eq!(beta_row["heat"], "hot");
    assert_eq!(beta_row["risk"], "at_risk");
    assert_eq!(p["totals"]["open"], 2);
    // Ken sees the shared portfolio, but only the space he's in.
    let list = ok(&ken, json!({"action": "portfolios"}));
    assert_eq!(list["portfolios"][0]["name"], "Launches");
    assert_eq!(list["portfolios"][0]["hidden"], 1);
    let p = ok(&ken, json!({"action": "portfolio", "portfolio": pf}));
    assert_eq!(p["spaces"].as_array().unwrap().len(), 1);
    assert!(!p.to_string().contains("Secret"));
    // Only its maker changes or removes it.
    err(
        &ken,
        json!({"action": "set_portfolio", "portfolio": pf, "name": "Mine now"}),
    );
    ok(
        &aiko,
        json!({"action": "set_portfolio", "portfolio": pf, "name": "Launches 2027"}),
    );
    let list = ok(&aiko, json!({"action": "portfolios"}));
    assert_eq!(list["portfolios"][0]["name"], "Launches 2027");
    assert_eq!(list["portfolios"][0]["spaces"].as_array().unwrap().len(), 2);
    ok(
        &aiko,
        json!({"action": "set_portfolio", "portfolio": pf, "remove": true}),
    );
    let list = ok(&ken, json!({"action": "portfolios"}));
    assert!(list["portfolios"].as_array().unwrap().is_empty());
}

/// Solves (or, with `fail`, deliberately misses) a proof-of-work stamp.
fn solve_stamp(stamp: &str, bits: u32, fail: bool) -> String {
    use sha2::Digest;
    let zeros = |h: &[u8]| {
        let mut n = 0;
        for b in h {
            if *b == 0 {
                n += 8;
            } else {
                return n + b.leading_zeros();
            }
        }
        n
    };
    (0u64..)
        .map(|i| i.to_string())
        .find(|n| (zeros(&sha2::Sha256::digest(format!("{stamp}:{n}").as_bytes())) >= bits) != fail)
        .unwrap()
}

/// Waits for a comment on a post whose body contains `text`.
fn wait_for_comment(c: &Client, post: &str, text: &str) -> serde_json::Value {
    for _ in 0..40 {
        ok(c, json!({"action": "sync"}));
        let tree = ok(c, json!({"action": "tree", "post": post}));
        if let Some(x) = tree["comments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["body"].as_str().unwrap_or("").contains(text))
        {
            return x.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("no comment with “{text}” on {post}");
}

#[test]
fn intake_forms_turn_answers_into_work() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "IT", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let fields = json!([
        {"id": "what", "label": "What do you need?", "kind": "short_text", "required": true},
        {"id": "os", "label": "Computer", "kind": "choice", "options": ["Mac", "PC"]},
        {"id": "ok", "label": "My manager agrees", "kind": "checkbox", "required": true}
    ]);
    let laptops = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Laptop requests"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    // @furnace writes the responses, so it must be in the space.
    let e = err(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "IT request", "fields": fields, "target": {"kind": "task", "post": laptops}}),
    );
    assert!(e["error"].as_str().unwrap().contains("@furnace"), "{e}");
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    // Only space admins make forms.
    err(
        &ken,
        json!({"action": "form_create", "space": space, "title": "IT request", "fields": fields, "target": {"kind": "post"}}),
    );
    err(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "IT request", "fields": [{"label": "Pick", "kind": "choice"}], "target": {"kind": "post"}}),
    );

    // An internal form: each response is a task on a post.
    let it = ok(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "IT request", "description": "Ask IT for kit.",
               "fields": fields, "target": {"kind": "task", "post": laptops, "owner": "aiko"}}),
    );
    let it_id = it["id"].as_str().unwrap().to_string();
    assert!(it["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{url}/form/")));
    // Anyone signed in to the server may answer, even outside the space.
    err(
        &ken,
        json!({"action": "form_submit", "form": it_id, "answers": {"what": "A laptop"}}),
    );
    err(
        &ken,
        json!({"action": "form_submit", "form": it_id, "answers": {"what": "A laptop", "os": "Amiga", "ok": true}}),
    );
    let r = ok(
        &ken,
        json!({"action": "form_submit", "form": it_id, "answers": {"what": "A laptop", "os": "Mac", "ok": true}}),
    );
    assert_eq!(r["post"], laptops.as_str());
    let c = wait_for_comment(&aiko, &laptops, "A laptop");
    assert_eq!(c["author"]["handle"], "furnace");
    assert_eq!(c["card"]["kind"], "form_submission");
    assert_eq!(c["card"]["fields"][0]["label"], "What do you need?");
    assert_eq!(c["card"]["fields"][0]["value"], "A laptop");
    assert_eq!(c["card"]["fields"][2]["value"], "Yes");
    assert_eq!(c["card"]["actions"][0]["action"], "form_submissions");
    let tasks = ok(&aiko, json!({"action": "tasks", "space": space}));
    assert!(
        tasks.to_string().contains("IT request: A laptop"),
        "{tasks}"
    );

    // A public form: each response is a Request post, behind the Counter's
    // abuse controls.
    let fb = ok(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "Feedback", "public": true, "pow_bits": 8,
               "confirmation": "Thank you!",
               "fields": [{"id": "name", "label": "Your name", "kind": "short_text", "required": true},
                          {"id": "say", "label": "Tell us", "kind": "long_text"},
                          {"id": "mail", "label": "Email", "kind": "email"}],
               "target": {"kind": "post", "title": "Feedback from {{answers.name}}"}}),
    );
    let fb_id = fb["id"].as_str().unwrap().to_string();
    let slug = fb["slug"].as_str().unwrap().to_string();
    // A workflow answers each response to this form.
    let wf = ok(
        &aiko,
        json!({"action": "workflow_save", "space": space, "name": "Thank feedback",
               "workflow": {"trigger": {"on": "form_submitted", "form": fb_id},
                            "steps": [{"do": "comment", "body": "Thanks {{submission.answers.name}}, we read every note."}]}}),
    );
    let wf_id = wf["id"].as_str().unwrap().to_string();

    let http = crate::tests::http();
    let api = format!("{url}/v1/public/form/{slug}");
    let page: serde_json::Value = http.get(&api).send().unwrap().json().unwrap();
    assert_eq!(page["title"], "Feedback");
    assert!(page.get("id").is_none(), "{page}");
    let stamp = |http: &reqwest::blocking::Client| -> (String, u32) {
        let s: serde_json::Value = http
            .get(format!("{api}/stamp"))
            .send()
            .unwrap()
            .json()
            .unwrap();
        (
            s["stamp"].as_str().unwrap().to_string(),
            s["bits"].as_u64().unwrap() as u32,
        )
    };
    let answers = json!({"name": "Mika", "say": "Love it. cc @aiko", "mail": "mika@example.com"});
    // A stamp whose work isn't done is refused.
    let (st, bits) = stamp(&http);
    let bad = http
        .post(&api)
        .json(&json!({"answers": answers, "stamp": st, "nonce": solve_stamp(&st, bits, true)}))
        .send()
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(bad.text().unwrap().contains("work isn't done"));
    // So is a forged one.
    let bad = http
        .post(&api)
        .json(&json!({"answers": answers, "stamp": "1.abcd", "nonce": "1"}))
        .send()
        .unwrap();
    assert_eq!(bad.status(), 400);
    // A valid stamp goes through, once.
    let (st, bits) = stamp(&http);
    let body = json!({"answers": answers, "stamp": st, "nonce": solve_stamp(&st, bits, false)});
    let good = http.post(&api).json(&body).send().unwrap();
    assert_eq!(good.status(), 200);
    let good: serde_json::Value = good.json().unwrap();
    assert_eq!(good["confirmation"], "Thank you!");
    assert!(
        good.get("post").is_none(),
        "the public doesn't see inside: {good}"
    );
    let again = http.post(&api).json(&body).send().unwrap();
    assert_eq!(again.status(), 400);
    assert!(again.text().unwrap().contains("used already"));
    // A bot that fills the hidden field looks accepted, and nothing is kept.
    let (st, bits) = stamp(&http);
    let trap = http
        .post(&api)
        .json(&json!({"answers": answers, "stamp": st, "nonce": solve_stamp(&st, bits, false), "website": "spam.example"}))
        .send()
        .unwrap();
    assert_eq!(trap.status(), 200);
    // An internal form isn't there for the public.
    let it_slug = it["slug"].as_str().unwrap();
    assert_eq!(
        http.get(format!("{url}/v1/public/form/{it_slug}"))
            .send()
            .unwrap()
            .status(),
        404
    );

    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let posts = feed["posts"]
        .as_array()
        .or(feed.as_array())
        .unwrap()
        .clone();
    let req = posts
        .iter()
        .find(|p| p["title"] == "Feedback from Mika")
        .unwrap_or_else(|| panic!("{feed}"));
    assert_eq!(req["post_type"], "request");
    assert_eq!(req["card"]["kind"], "form_submission");
    let req_id = req["id"].as_str().unwrap().to_string();
    let tree = ok(&aiko, json!({"action": "tree", "post": req_id}));
    let text = tree["body"].as_str().unwrap();
    assert!(
        text.contains("cc ＠aiko") && !text.contains(" @aiko"),
        "public answers mention no one: {text}"
    );
    // The workflow fired for the response.
    let thanks = wait_for_comment(&aiko, &req_id, "Thanks Mika");
    assert_eq!(thanks["author"]["handle"], "furnace");
    let subs = ok(&aiko, json!({"action": "form_submissions", "form": fb_id}));
    assert_eq!(subs["responses"].as_array().unwrap().len(), 1, "{subs}");
    assert_eq!(subs["responses"][0]["via"], "public");
    assert_eq!(subs["responses"][0]["answers"]["name"], "Mika");
    err(&ken, json!({"action": "form_submissions", "form": fb_id}));

    // Simulating: the most recent response, without acting.
    let sim = ok(&aiko, json!({"action": "workflow_simulate", "id": wf_id}));
    assert_eq!(sim["source"], "recent", "{sim}");
    assert_eq!(sim["matched"], true);
    assert_eq!(sim["would_act"], true);
    assert_eq!(sim["steps"][0]["would_run"], true);
    assert_eq!(
        sim["steps"][0]["resolved"]["body"],
        "Thanks Mika, we read every note."
    );
    // A draft with a condition, against an event given by hand.
    let sim = ok(
        &aiko,
        json!({"action": "workflow_simulate", "space": space,
               "workflow": {"trigger": {"on": "post"}, "when": [{"field": "post.title", "op": "contains", "value": "outage"}],
                            "steps": [{"do": "comment", "body": "Paging on-call for {{post.title}}"}]},
               "event": {"post": laptops}}),
    );
    assert_eq!(sim["matched"], false, "{sim}");
    assert_eq!(sim["conditions"][0]["have"], "Laptop requests");
    assert_eq!(sim["conditions"][0]["matched"], false);
    assert_eq!(sim["steps"][0]["would_run"], false);
    assert_eq!(
        sim["steps"][0]["resolved"]["body"],
        "Paging on-call for Laptop requests"
    );
    // A step that would fail says why.
    let sim = ok(
        &aiko,
        json!({"action": "workflow_simulate", "space": space,
               "workflow": {"trigger": {"on": "manual"}, "steps": [{"do": "comment", "body": "hi"}, {"do": "react", "emoji": "👍"}]}}),
    );
    assert_eq!(sim["matched"], true);
    assert_eq!(sim["steps"][0]["would_run"], false);
    assert!(sim["steps"][0]["error"]
        .as_str()
        .unwrap()
        .contains("no post"));
    assert_eq!(sim["steps"][1]["would_run"], false);
    let runs = ok(&aiko, json!({"action": "workflow_runs", "id": wf_id}));
    assert_eq!(
        runs.as_array().unwrap().len(),
        1,
        "simulating ran nothing: {runs}"
    );
    err(&ken, json!({"action": "workflow_simulate", "id": wf_id}));

    // A Bellows trigger: the level of a post changing.
    ok(
        &aiko,
        json!({"action": "workflow_save", "space": space, "name": "Stoke",
               "workflow": {"trigger": {"on": "bellows_level"}, "when": [{"field": "level.to", "op": "equals", "value": "full"}],
                            "steps": [{"do": "comment", "body": "Bellows now {{level.to}} (was {{level.from}}), set by {{author.name}}"}]}}),
    );
    ok(
        &aiko,
        json!({"action": "bellows_set", "post": laptops, "level": "full"}),
    );
    wait_for_comment(&aiko, &laptops, "Bellows now full (was off), set by Aiko");
    err(
        &aiko,
        json!({"action": "workflow_save", "space": space, "name": "Bad",
               "workflow": {"trigger": {"on": "post", "form": fb_id}, "steps": [{"do": "react", "emoji": "x"}]}}),
    );

    // A form whose responses open tickets in the space's Counter.
    err(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "Support", "fields": fields, "target": {"kind": "ticket"}}),
    );
    ok(
        &aiko,
        json!({"action": "counter_setup", "space": space, "slug": "it-desk", "name": "IT desk"}),
    );
    err(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "Support", "fields": fields, "target": {"kind": "ticket"}}),
    );
    let sup = ok(
        &aiko,
        json!({"action": "form_create", "space": space, "title": "Support", "target": {"kind": "ticket", "ticket_kind": "bug"},
               "fields": [{"id": "what", "label": "What broke?", "kind": "short_text", "required": true},
                          {"id": "mail", "label": "Email", "kind": "email", "required": true}]}),
    );
    let t = ok(
        &ken,
        json!({"action": "form_submit", "form": sup["id"], "answers": {"what": "Printer jammed", "mail": "ken@example.com"}}),
    );
    assert!(t["ticket"].as_i64().unwrap() >= 1000, "{t}");
    assert!(t["follow"].as_str().unwrap().contains("/desk/it-desk#t="));
    let desk = ok(&aiko, json!({"action": "counter", "space": space}));
    let tk = &desk["tickets"][0];
    assert_eq!(tk["kind"], "bug");
    assert_eq!(tk["email"], "ken@example.com");
    assert!(tk["subject"].as_str().unwrap().contains("Printer jammed"));

    // The builder page, and its grant reaching only its own space.
    let b = ok(&aiko, json!({"action": "form_builder", "space": space}));
    let burl = b["url"].as_str().unwrap();
    assert!(burl.starts_with(&format!("{url}/forms/builder#space={space}&k=")));
    let grant = burl.split("&k=").nth(1).unwrap();
    let html = http.get(format!("{url}/forms/builder")).send().unwrap();
    assert!(html.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    let listed: serde_json::Value = http
        .get(format!("{url}/v1/forms?space={space}"))
        .header("x-blastfurnace-grant", grant)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(listed["forms"].as_array().unwrap().len(), 3, "{listed}");
    assert_eq!(listed["counter"], true);
    let other = ok(&aiko, json!({"action": "create_space", "name": "Other"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        http.get(format!("{url}/v1/forms?space={other}"))
            .header("x-blastfurnace-grant", grant)
            .send()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        http.post(format!("{url}/v1/forms/{it_id}/submit"))
            .header("x-blastfurnace-grant", grant)
            .json(&json!({"answers": {"what": "x", "ok": true}}))
            .send()
            .unwrap()
            .status(),
        403
    );
    err(&ken, json!({"action": "form_builder", "space": space}));
    // A fill-in link for an internal form shows it to its holder only.
    let o = ok(&ken, json!({"action": "form_open", "form": it_id}));
    let k = o["url"]
        .as_str()
        .unwrap()
        .split("#k=")
        .nth(1)
        .unwrap()
        .to_string();
    let seen: serde_json::Value = http
        .get(format!("{url}/v1/public/form/{it_slug}"))
        .header("x-blastfurnace-grant", &k)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(seen["id"], it_id.as_str());
    assert_eq!(seen["signed_in"], true);

    // Closing and deleting.
    ok(
        &aiko,
        json!({"action": "form_update", "form": fb_id, "open": false}),
    );
    let (st, bits) = stamp(&http);
    let closed = http
        .post(&api)
        .json(&json!({"answers": answers, "stamp": st, "nonce": solve_stamp(&st, bits, false)}))
        .send()
        .unwrap();
    assert_eq!(closed.status(), 400);
    assert!(closed.text().unwrap().contains("isn't taking responses"));
    let forms = ok(&aiko, json!({"action": "forms", "space": space}));
    let f = forms["forms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == fb_id.as_str())
        .unwrap();
    assert_eq!(f["form"]["open"], false);
    assert_eq!(f["responses"], 1);
    ok(&aiko, json!({"action": "form_delete", "form": fb_id}));
    assert_eq!(
        ok(&aiko, json!({"action": "forms", "space": space}))["forms"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

/// A form body as pairs (the Slack stand-in reads what we send).
fn form_of(body: &[u8]) -> std::collections::HashMap<String, String> {
    let dec = |s: &str| {
        let b = s.as_bytes();
        let mut out = vec![];
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (dec(k), dec(v)))
        .collect()
}

#[test]
fn slack_channels_bridge_both_ways() {
    use hmac::Mac;
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );

    // Slack's Web API, stood in for: it remembers what we sent.
    type Shared = std::sync::Arc<std::sync::Mutex<serde_json::Value>>;
    let state: Shared = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "sent": [], "updated": [], "limited": false, "next": 500, "history": []})));
    let st = state.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        let f = form_of(body);
        let mut s = st.lock().unwrap();
        let j = |v: serde_json::Value| (200, vec![], v.to_string());
        let authed = h.get("authorization").map(String::as_str) == Some("Bearer xoxb-test-1");
        if method != "POST" || !authed {
            return j(json!({"ok": false, "error": "not_authed"}));
        }
        match path {
            "/api/auth.test" => j(json!({"ok": true, "team_id": "T1", "team": "Acme",
                "url": "https://acme.slack.com/", "user_id": "UBOT", "bot_id": "BBOT"})),
            "/api/conversations.info" if f["channel"] == "C0123ABCDE" => j(json!({"ok": true,
                "channel": {"id": "C0123ABCDE", "name": "general", "is_member": true, "is_private": false}})),
            "/api/users.info" => {
                let u = f["user"].clone();
                let name = if u == "U1" { "Mia" } else { "Ken K" };
                j(
                    json!({"ok": true, "user": {"id": u, "name": name.to_lowercase(), "profile": {
                    "display_name": name, "image_72": "https://avatars.test/m.png",
                    "email": format!("{}@acme.test", name.to_lowercase().replace(' ', ""))}}}),
                )
            }
            "/api/chat.postMessage" => {
                // The first send is limited for a second: we must wait.
                if !s["limited"].as_bool().unwrap() && f["channel"] == "C0123ABCDE" {
                    s["limited"] = json!(true);
                    return (
                        429,
                        vec![("retry-after".into(), "1".into())],
                        json!({"ok": false, "error": "ratelimited"}).to_string(),
                    );
                }
                let n = s["next"].as_i64().unwrap() + 1;
                s["next"] = json!(n);
                let ts = format!("1700000{n}.000100");
                s["sent"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"form": f, "ts": ts}));
                j(json!({"ok": true, "channel": f["channel"], "ts": ts}))
            }
            "/api/chat.update" => {
                s["updated"].as_array_mut().unwrap().push(json!(f));
                j(json!({"ok": true}))
            }
            "/api/conversations.history" => {
                j(json!({"ok": true, "messages": s["history"], "has_more": false}))
            }
            "/api/conversations.replies" => j(json!({"ok": true, "messages": [
                {"type": "message", "user": "U1", "text": "Old question", "ts": "1690000000.000100", "thread_ts": "1690000000.000100", "reply_count": 1},
                {"type": "message", "user": "U1", "text": "Old answer", "ts": "1690000000.000200", "thread_ts": "1690000000.000100"}]})),
            _ => j(json!({"ok": false, "error": "unknown_method"})),
        }
    });
    let api = format!("{}/api", tiny_server(handler));

    // Only server admins connect Slack; tokens are never answered.
    let secret = "s3cr3tSigningSecret0123456789ab";
    err(
        &ken,
        json!({"action": "slack_connect", "bot_token": "xoxb-test-1", "signing_secret": secret, "api": api}),
    );
    err(
        &aiko,
        json!({"action": "slack_connect", "bot_token": "nope", "signing_secret": secret, "api": api}),
    );
    let conn = ok(
        &aiko,
        json!({"action": "slack_connect", "bot_token": "xoxb-test-1", "signing_secret": secret, "api": api}),
    );
    assert_eq!(conn["team"], "T1");
    assert_eq!(conn["bot_user"], "UBOT");
    assert!(conn["events_url"]
        .as_str()
        .unwrap()
        .ends_with("/v1/slack/events"));
    let status = ok(&ken, json!({"action": "slack_status"}));
    assert_eq!(status["connected"], true);
    assert!(!status.to_string().contains("xoxb") && !status.to_string().contains(secret));
    err(
        &ken,
        json!({"action": "slack_link", "space": space, "channel": "C0123ABCDE"}),
    );
    let link = ok(
        &aiko,
        json!({"action": "slack_link", "space": space, "channel": "C0123ABCDE"}),
    );
    assert_eq!(link["channel_name"], "general");
    let link_id = link["id"].as_str().unwrap().to_string();
    assert_eq!(
        ok(&ken, json!({"action": "slack_links", "space": space}))[0]["channel"],
        "C0123ABCDE"
    );

    // Signed deliveries to the events endpoint.
    let http = crate::tests::http();
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    };
    let deliver = |body: &serde_json::Value, ts: i64, key: &str| {
        let body = body.to_string();
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(format!("v0:{ts}:{body}").as_bytes());
        let sig = format!("v0={}", hex::encode(mac.finalize().into_bytes()));
        let r = http
            .post(format!("{url}/v1/slack/events"))
            .header("content-type", "application/json")
            .header("x-slack-request-timestamp", ts.to_string())
            .header("x-slack-signature", sig)
            .body(body)
            .send()
            .unwrap();
        let code = r.status().as_u16();
        (code, r.json::<serde_json::Value>().unwrap_or_default())
    };
    let event = |id: &str, ev: serde_json::Value| {
        json!({"type": "event_callback", "team_id": "T1", "api_app_id": "A1", "event_id": id,
            "event_time": now(), "event": ev})
    };

    let (code, v) = deliver(
        &json!({"type": "url_verification", "token": "x", "challenge": "c-123"}),
        now(),
        secret,
    );
    assert_eq!((code, v["challenge"].as_str()), (200, Some("c-123")));
    // A wrong secret, and a replayed old request, are refused.
    let hello = event(
        "Ev0",
        json!({"type": "message", "channel": "C0123ABCDE", "user": "U1",
        "text": "Forged", "ts": "1700000000.000050", "channel_type": "channel"}),
    );
    assert_eq!(deliver(&hello, now(), "wrong-secret").0, 403);
    assert_eq!(deliver(&hello, now() - 600, secret).0, 403);

    // A message becomes a post; a thread reply a comment on it.
    let root_ts = "1700000000.000100";
    let first = event(
        "Ev1",
        json!({"type": "message", "channel": "C0123ABCDE", "user": "U1",
        "text": "Launch *plan* for <@U1>\nDetails <https://docs.test/p|here>", "ts": root_ts,
        "channel_type": "channel", "files": [{"name": "plan.pdf", "permalink": "https://acme.slack.com/files/U1/F1/plan.pdf"}]}),
    );
    assert_eq!(deliver(&first, now(), secret).0, 200);
    assert_eq!(deliver(&first, now(), secret).0, 200); // Slack's retry: once only.
    deliver(
        &event(
            "Ev2",
            json!({"type": "message", "channel": "C0123ABCDE", "user": "U2",
            "text": "Looks good", "ts": "1700000000.000200", "thread_ts": root_ts, "channel_type": "channel"}),
        ),
        now(),
        secret,
    );
    ok(&ken, json!({"action": "sync"}));
    let feed = ok(&ken, json!({"action": "feed", "space": space}));
    let posts: Vec<&serde_json::Value> = feed
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["card"]["kind"] == "slack_message")
        .collect();
    assert_eq!(posts.len(), 1, "{feed}");
    let p = posts[0];
    assert_eq!(p["title"], "Launch plan for Mia");
    assert_eq!(
        p["card"]["fields"],
        json!([{"label": "Source", "value": "Slack"}, {"label": "Channel", "value": "#general"},
            {"label": "From", "value": "Mia"},
            {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1700000000000100"}])
    );
    let post = p["id"].as_str().unwrap().to_string();
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    let body = tree["body"].as_str().unwrap();
    assert!(
        body.contains("[here](https://docs.test/p)")
            && body.contains("📎 [plan.pdf](https://acme.slack.com/files/U1/F1/plan.pdf)"),
        "{body}"
    );
    assert_eq!(tree["comments"].as_array().unwrap().len(), 1, "{tree}");
    assert_eq!(tree["comments"][0]["body"], "Looks good");
    assert_eq!(tree["comments"][0]["card"]["fields"][2]["value"], "Ken K");

    // An edit in Slack edits the post.
    deliver(
        &event(
            "Ev3",
            json!({"type": "message", "subtype": "message_changed", "channel": "C0123ABCDE",
            "hidden": true, "ts": "1700000000.000900", "channel_type": "channel",
            "message": {"type": "message", "user": "U1", "text": "Launch plan v2", "ts": root_ts,
                "edited": {"user": "U1", "ts": "1700000000.000900"}},
            "previous_message": {"type": "message", "user": "U1", "text": "Launch *plan*", "ts": root_ts}}),
        ),
        now(),
        secret,
    );
    // A reaction is mirrored.
    deliver(
        &event(
            "Ev4",
            json!({"type": "reaction_added", "user": "U2", "reaction": "thumbsup",
            "item": {"type": "message", "channel": "C0123ABCDE", "ts": root_ts}, "item_user": "U1"}),
        ),
        now(),
        secret,
    );
    ok(&ken, json!({"action": "sync"}));
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert_eq!(tree["body"], "Launch plan v2");
    let feed = ok(&ken, json!({"action": "feed", "space": space}));
    let p = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == post.as_str())
        .unwrap();
    assert_eq!(p["reactions"][0]["emoji"], "👍", "{p}");
    assert_eq!(p["title"], "Launch plan v2");

    // A comment written here goes to the thread, under the writer's name,
    // after waiting out Slack's Retry-After.
    ok(&aiko, json!({"action": "sync"}));
    let started = std::time::Instant::now();
    let c = ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "Ship it **today** & tell @ken"}),
    );
    let comment = c["comment"].as_str().unwrap().to_string();
    let mut sent = json!(null);
    for _ in 0..100 {
        sent = state.lock().unwrap()["sent"][0].clone();
        if !sent.is_null() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    assert_eq!(sent["form"]["thread_ts"], root_ts, "{sent}");
    assert_eq!(sent["form"]["username"], "Aiko");
    assert_eq!(sent["form"]["text"], "Ship it *today* &amp; tell @ken");
    // Slack tells us about our own message: it isn't filed again.
    let ours = sent["ts"].as_str().unwrap().to_string();
    deliver(
        &event(
            "Ev5",
            json!({"type": "message", "subtype": "bot_message", "channel": "C0123ABCDE",
            "bot_id": "BBOT", "username": "Aiko", "text": "Ship it *today*", "ts": ours,
            "thread_ts": root_ts, "channel_type": "channel"}),
        ),
        now(),
        secret,
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    let comments = tree["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2, "{tree}");
    assert_eq!(comments[1]["id"], comment.as_str());
    // Editing it here updates it in Slack.
    ok(
        &aiko,
        json!({"action": "edit_comment", "comment": comment, "body": "Ship it tomorrow"}),
    );
    let mut upd = json!(null);
    for _ in 0..100 {
        upd = state.lock().unwrap()["updated"][0].clone();
        if !upd.is_null() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(upd["ts"], ours.as_str(), "{upd}");
    assert_eq!(upd["text"], "Ship it tomorrow");

    // A delete in Slack marks the comment deleted in Slack.
    deliver(
        &event(
            "Ev6",
            json!({"type": "message", "subtype": "message_deleted", "channel": "C0123ABCDE",
            "hidden": true, "deleted_ts": "1700000000.000200", "ts": "1700000001.000000",
            "channel_type": "channel", "previous_message": {"ts": "1700000000.000200", "user": "U2"}}),
        ),
        now(),
        secret,
    );
    ok(&ken, json!({"action": "sync"}));
    let tree = ok(&ken, json!({"action": "tree", "post": post}));
    assert_eq!(tree["comments"][0]["body"], "_Deleted in Slack._");

    // Ken links his Slack identity with a one-time code sent to the app.
    let code = ok(&ken, json!({"action": "slack_link_me"}));
    let code = code["code"].as_str().unwrap().to_string();
    deliver(
        &event(
            "Ev7",
            json!({"type": "message", "channel": "D1", "user": "U2", "text": code,
            "ts": "1700000002.000100", "channel_type": "im"}),
        ),
        now(),
        secret,
    );
    let people = ok(&aiko, json!({"action": "slack_people"}));
    let k = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["user"] == "U2")
        .unwrap();
    assert_eq!(k["handle"], "ken", "{people}");
    assert_eq!(k["email"], "kenk@acme.test");
    err(&ken, json!({"action": "slack_people"}));
    let dm = state.lock().unwrap()["sent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["form"]["channel"] == "D1")
        .cloned()
        .unwrap();
    assert!(dm["form"]["text"].as_str().unwrap().contains("@ken"));
    // An admin confirms Mia as Aiko (their emails match, say).
    ok(
        &aiko,
        json!({"action": "slack_confirm", "user": "U1", "account": "@aiko"}),
    );

    // Backfill imports older history once.
    state.lock().unwrap()["history"] = json!([
        {"type": "message", "user": "U1", "text": "Old question", "ts": "1690000000.000100", "thread_ts": "1690000000.000100", "reply_count": 1},
        {"type": "message", "subtype": "channel_join", "user": "U2", "text": "joined", "ts": "1680000000.000100"}]);
    err(&ken, json!({"action": "slack_backfill", "link": link_id}));
    let b = ok(&aiko, json!({"action": "slack_backfill", "link": link_id}));
    assert_eq!(
        (b["posts"].as_i64(), b["comments"].as_i64()),
        (Some(1), Some(1)),
        "{b}"
    );
    let b = ok(&aiko, json!({"action": "slack_backfill", "link": link_id}));
    assert_eq!(
        (b["posts"].as_i64(), b["comments"].as_i64()),
        (Some(0), Some(0)),
        "{b}"
    );

    ok(&aiko, json!({"action": "slack_unlink", "link": link_id}));
    assert_eq!(ok(&aiko, json!({"action": "slack_links"})), json!([]));
    ok(&aiko, json!({"action": "slack_disconnect"}));
    assert_eq!(
        ok(&aiko, json!({"action": "slack_status"}))["connected"],
        false
    );
}

/// Waits for a stand-in to have heard a request matching `f`; answers it.
fn wait_for_sent(
    sent: &std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    what: &str,
    f: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    for _ in 0..80 {
        if let Some(v) = sent.lock().unwrap().iter().find(|v| f(v)) {
            return v.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("nothing sent: {what}; sent {:?}", sent.lock().unwrap());
}

/// A server address from a channel's public webhook URL (the test server's
/// public_url has no port).
fn hook_path(webhook_url: &serde_json::Value) -> String {
    let u = webhook_url.as_str().unwrap();
    u[u.find("/v1/channels/hook/").unwrap()..].to_string()
}

/// Sets up a person, a space with @furnace in it, and a post; Bellows
/// quiet hours off, UTC.
fn tuyere_setup(url: &str, dir: &tempfile::TempDir) -> (Client, String, String) {
    let aiko = client(dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Glaze test plan"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "bellows_me", "quiet_start": "00:00", "quiet_end": "00:00", "tz_offset": 0}),
    );
    (aiko, space, post)
}

/// A reminder on `post`, fired by a Bellows pass.
/// Sets a reminder and lets it fire. The server's own round may be the one
/// that sends it, so what the tick counts says nothing.
fn fire_reminder(c: &Client, post: &str, text: &str) {
    let at = blastfurnace_proto::now_ms() + 1_000;
    ok(
        c,
        json!({"action": "remind", "post": post, "text": text, "at": at}),
    );
    std::thread::sleep(std::time::Duration::from_millis(1_300));
    ok(c, json!({"action": "bellows_tick"}));
}

#[test]
fn ntt_cpaas_carries_only_urgent_texts_to_people_who_opted_in_within_the_cap() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, post) = tuyere_setup(&url, &dir);

    // NTT CPaaS's SMS API, stood in for.
    let sent: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
    let s2 = sent.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        assert_eq!(
            h.get("authorization").map(String::as_str),
            Some("App test-ntt-key"),
            "{path}"
        );
        match (method, path) {
            ("GET", p) if p.starts_with("/sms/3/logs") => {
                (200, vec![], json!({"results": []}).to_string())
            }
            ("POST", "/sms/3/messages") => {
                let b: serde_json::Value = serde_json::from_slice(body).unwrap();
                let mut v = s2.lock().unwrap();
                v.push(b);
                let id = format!("m{}", v.len());
                (
                    200,
                    vec![],
                    json!({"bulkId": "b1", "messages": [{"messageId": id,
                        "status": {"groupName": "PENDING", "name": "PENDING_ACCEPTED"}}]})
                    .to_string(),
                )
            }
            _ => (404, vec![], json!({"errorCode": "E404"}).to_string()),
        }
    });
    let ntt = tiny_server(handler);

    // Set up, it stays off until an admin turns it on.
    let a = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "ntt_cpaas", "api_key": "test-ntt-key",
            "api_host": "t1.ibapi.nttcpaas.com", "sender": "0312345678", "base": ntt,
            "monthly_cap_yen": 20, "yen_per_message": 10}),
    );
    assert_eq!(a["enabled"], false, "{a}");
    assert_eq!(a["monthly_cap_yen"], 20);
    let pw = a["show_once"]["webhook_password"]
        .as_str()
        .unwrap()
        .to_string();
    err(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "ntt_cpaas", "api_host": "evil.example.com"}),
    );
    // An app (Syrup) that takes every incoming text.
    let got: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
    let g2 = got.clone();
    // The app fails the first try, as if it were restarting.
    let tries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let t2 = tries.clone();
    let app: std::sync::Arc<Handler> = std::sync::Arc::new(move |_m, _p, h, body| {
        if t2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return (503, vec![], String::new());
        }
        let mut b: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        b["headers"] = json!(h);
        b["raw"] = json!(String::from_utf8_lossy(body));
        g2.lock().unwrap().push(b);
        (204, vec![], String::new())
    });
    let app = tiny_server(app);
    let a = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "ntt_cpaas", "enabled": true, "events_url": app}),
    );
    assert_eq!(a["enabled"], true);
    let events_secret = a["show_once"]["events_secret"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(events_secret.starts_with("whsec_"));
    let hook = format!("{url}{}", hook_path(&a["webhook_url"]));
    let basic = |p: &str| {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("blastfurnace:{p}"))
        )
    };

    // Opting in: Aiko texts her link code. Without the password, refused.
    let code = ok(
        &aiko,
        json!({"action": "channel_link_code", "kind": "ntt_cpaas"}),
    )["code"]
        .as_str()
        .unwrap()
        .to_string();
    let http = crate::tests::http();
    let inbound = json!({"results": [{"messageId": "in1", "from": "819012345678",
        "to": "81312345678", "text": code, "receivedAt": "2026-12-25T10:00:00.000+0900"}]});
    let r = http
        .post(&hook)
        .header("authorization", basic("wrong"))
        .json(&inbound)
        .send()
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = http
        .post(&hook)
        .header("authorization", basic(&pw))
        .json(&inbound)
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    let ids = ok(&aiko, json!({"action": "channel_identities"}));
    assert_eq!(ids["identities"][0]["external"], "+819012345678", "{ids}");
    // The app got the text too, as butter-events-1, on the second try (the
    // loop wakes every 15 seconds; a retry waits 30).
    let b = (0..240)
        .find_map(|_| {
            let v = got.lock().unwrap().first().cloned();
            if v.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            v
        })
        .expect("the text was handed on after a failed try");
    assert_eq!(b["events"][0]["data"]["body"], code.as_str());
    assert_eq!(b["type"], "butter.events");
    {
        use base64::Engine as _;
        use hmac::Mac as _;
        let h = &b["headers"];
        let (id, ts) = (
            h["webhook-id"].as_str().unwrap(),
            h["webhook-timestamp"].as_str().unwrap(),
        );
        let key = base64::engine::general_purpose::STANDARD
            .decode(events_secret.strip_prefix("whsec_").unwrap())
            .unwrap();
        let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).unwrap();
        m.update(format!("{id}.{ts}.{}", b["raw"].as_str().unwrap()).as_bytes());
        let want = format!(
            "v1,{}",
            base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
        );
        assert_eq!(h["webhook-signature"], want.as_str());
        assert_eq!(
            h["authorization"],
            format!("Bearer {events_secret}").as_str()
        );
    }
    assert_eq!(b["events"][0]["type"], "text.received");
    assert_eq!(b["events"][0]["data"]["from"], "+819012345678");

    // An everyday reminder doesn't go out by NTT CPaaS.
    fire_reminder(&aiko, &post, "Check the glaze");
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    assert!(
        sent.lock().unwrap().is_empty(),
        "{:?}",
        sent.lock().unwrap()
    );

    // An app's urgent text does, with a server admin's sms token.
    let token = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "Syrup", "spaces": [space], "scopes": ["sms"]}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let read_only = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "Reader", "spaces": [space], "scopes": ["read"]}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let send = |tok: &str, b: serde_json::Value| {
        let r = http
            .post(format!("{url}/v1/channels/sms/messages"))
            .bearer_auth(tok)
            .json(&b)
            .send()
            .unwrap();
        (
            r.status().as_u16(),
            r.json::<serde_json::Value>().unwrap_or_default(),
        )
    };
    let alert =
        json!({"to": "+819012345678", "body": "Kiln 3 is over temperature", "urgent": true});
    let (st, _) = send(&read_only, alert.clone());
    assert_eq!(st, 403);
    let (st, v) = send(&token, alert.clone());
    assert_eq!(st, 201, "{v}");
    assert_eq!(
        (
            v["provider"].as_str(),
            v["channel"].as_str(),
            v["parts"].as_i64()
        ),
        (Some("ntt_cpaas"), Some("sms"), Some(1))
    );
    {
        let got = sent.lock().unwrap();
        let m = &got[0]["messages"][0];
        assert_eq!(m["destinations"][0]["to"], "819012345678");
        assert_eq!(m["sender"], "0312345678");
        assert_eq!(m["content"]["text"], "Kiln 3 is over temperature");
    }
    // Not urgent, or to someone who didn't opt in: not by NTT CPaaS.
    let (st, v) = send(&token, json!({"to": "+819012345678", "body": "Lunch?"}));
    assert_eq!(st, 404, "{v}");
    let (st, _) = send(
        &token,
        json!({"to": "+819099999999", "body": "Kiln 3", "urgent": true}),
    );
    assert_eq!(st, 404);
    assert_eq!(sent.lock().unwrap().len(), 1);

    // The cap: 20 yen at 10 a message is two; the third is refused.
    let (st, _) = send(&token, alert.clone());
    assert_eq!(st, 201);
    let (st, v) = send(&token, alert);
    assert_eq!(st, 429, "{v}");
    assert!(v["error"].as_str().unwrap().contains("cap"), "{v}");
    assert_eq!(sent.lock().unwrap().len(), 2);
    let listed = ok(&aiko, json!({"action": "channel_adapters"}));
    let n = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "ntt_cpaas")
        .unwrap();
    assert_eq!(n["month_spent_yen"], 20, "{n}");
    assert!(!listed.to_string().contains("test-ntt-key") && !listed.to_string().contains(&pw));
}

#[test]
fn apps_send_rcs_cards_through_twilio_only_when_the_admin_lets_them() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, _post) = tuyere_setup(&url, &dir);

    // Twilio's Messaging and Content APIs, stood in for.
    let seen: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
    let s2 = seen.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, _h, body| {
        let mut v = s2.lock().unwrap();
        match (method, path) {
            ("GET", p) if p.starts_with("/2010-04-01/Accounts/AC1") => {
                (200, vec![], json!({"sid": "AC1"}).to_string())
            }
            ("POST", "/v1/Content") => {
                let b: serde_json::Value = serde_json::from_slice(body).unwrap();
                v.push(json!({"content": b}));
                (
                    201,
                    vec![],
                    json!({"sid": format!("HX{}", v.len())}).to_string(),
                )
            }
            ("POST", "/2010-04-01/Accounts/AC1/Messages.json") => {
                let m: serde_json::Map<String, serde_json::Value> = form_of(body)
                    .into_iter()
                    .map(|(k, x)| (k, json!(x)))
                    .collect();
                v.push(json!({"message": m}));
                (
                    201,
                    vec![],
                    json!({"sid": format!("SM{}", v.len())}).to_string(),
                )
            }
            _ => (404, vec![], json!({"message": "no"}).to_string()),
        }
    });
    let tw = tiny_server(handler);
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "sms", "account_sid": "AC1", "auth_token": "test-twilio-token",
            "messaging_service_sid": "MG1", "rcs": true, "base": tw}),
    );
    let token = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "Syrup", "spaces": [space], "scopes": ["sms"]}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let http = crate::tests::http();
    let send = |b: serde_json::Value| {
        let r = http
            .post(format!("{url}/v1/channels/sms/messages"))
            .bearer_auth(&token)
            .json(&b)
            .send()
            .unwrap();
        (
            r.status().as_u16(),
            r.json::<serde_json::Value>().unwrap_or_default(),
        )
    };
    let card = json!({"to": "+15550001111", "body": "Kiln 3 is over temperature", "rcs": true,
        "card": {"title": "Kiln 3", "media": "https://bf.example/k3.png", "actions": [
            {"type": "reply", "title": "On my way", "value": "ack:k3"},
            {"type": "url", "title": "Dashboard", "value": "https://bf.example/k3"}]}});

    // Apps can't text through Twilio until the admin says so.
    let (st, v) = send(card.clone());
    assert_eq!(st, 404, "{v}");
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "sms", "api_send": true}),
    );
    let (st, v) = send(card.clone());
    assert_eq!(st, 201, "{v}");
    assert_eq!(
        (
            v["provider"].as_str(),
            v["channel"].as_str(),
            v["provider_id"].as_str()
        ),
        (Some("twilio"), Some("rcs"), Some("SM2"))
    );
    {
        let s = seen.lock().unwrap();
        let types = &s[0]["content"]["types"];
        assert_eq!(types["twilio/card"]["title"], "Kiln 3");
        assert_eq!(types["twilio/card"]["actions"][1]["type"], "URL");
        assert!(types["twilio/text"]["body"]
            .as_str()
            .unwrap()
            .contains("https://bf.example/k3"));
        assert_eq!(s[1]["message"]["ContentSid"], "HX1");
        assert_eq!(s[1]["message"]["To"], "+15550001111");
        assert!(s[1]["message"].get("ContentVariables").is_none());
    }
    // The same card again reuses its template.
    let (st, _) = send(card);
    assert_eq!(st, 201);
    assert_eq!(seen.lock().unwrap().len(), 3);
    // A reply leaves from the number the person texted, if it's the channel's.
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "sms", "numbers": ["+15550002222", "+15550003333"]}),
    );
    let (st, v) = send(json!({"to": "+15550001111", "body": "Thanks", "from": "+15550003333"}));
    assert_eq!(st, 201, "{v}");
    {
        let s = seen.lock().unwrap();
        let m = &s.last().unwrap()["message"];
        assert_eq!(
            (m["From"].as_str(), m["MessagingServiceSid"].as_str()),
            (Some("+15550003333"), Some("MG1"))
        );
    }
    let (st, v) = send(json!({"to": "+15550001111", "body": "Thanks", "from": "+15559999999"}));
    assert_eq!(st, 400, "{v}");
    assert_eq!(seen.lock().unwrap().len(), 4);
    // Cards need RCS, and are checked before anything goes out.
    let (st, v) = send(json!({"to": "+15550001111", "body": "x", "card": {"title": "t"}}));
    assert_eq!(st, 400, "{v}");
    let (st, _) = send(json!({"to": "+15550001111", "body": "x", "rcs": true,
        "card": {"media": "http://bf.example/a.png"}}));
    assert_eq!(st, 400);
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn apps_text_through_the_provider_for_the_country_and_never_to_a_number_that_said_stop() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, _post) = tuyere_setup(&url, &dir);

    // Twilio, Plivo and SOLAPI, stood in for by one server.
    let seen: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
    let s2 = seen.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        let mut v = s2.lock().unwrap();
        match (method, path) {
            ("GET", p) if p.starts_with("/2010-04-01/Accounts/AC1") => {
                (200, vec![], json!({"sid": "AC1"}).to_string())
            }
            ("POST", "/2010-04-01/Accounts/AC1/Messages.json") => {
                v.push(json!({"by": "twilio", "to": form_of(body)["To"]}));
                (201, vec![], json!({"sid": "SM1"}).to_string())
            }
            ("GET", "/v1/Account/MAPLIVOTEST0001/") => (
                200,
                vec![],
                json!({"auth_id": "MAPLIVOTEST0001"}).to_string(),
            ),
            ("POST", "/v1/Account/MAPLIVOTEST0001/Message/") => {
                let b: serde_json::Value = serde_json::from_slice(body).unwrap();
                let auth = h.get("authorization").cloned();
                v.push(json!({"by": "plivo", "body": b, "auth": auth}));
                (202, vec![], json!({"message_uuid": ["pl-1"]}).to_string())
            }
            ("POST", "/messages/v4/send-many/detail") => {
                let b: serde_json::Value = serde_json::from_slice(body).unwrap();
                let auth = h.get("authorization").cloned();
                v.push(json!({"by": "solapi", "body": b, "auth": auth}));
                (
                    200,
                    vec![],
                    json!({"messageList": [{"messageId": "so-1"}], "failedMessageList": []})
                        .to_string(),
                )
            }
            _ => (404, vec![], json!({"message": "no"}).to_string()),
        }
    });
    let fake = tiny_server(handler);
    let tw = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "sms", "account_sid": "AC1", "auth_token": "test-twilio-token",
            "from": "+15550002222", "api_send": true, "base": fake}),
    );
    // Plivo for the US, SOLAPI for Korea; Twilio takes the rest.
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "plivo", "auth_id": "MAPLIVOTEST0001", "auth_token": "test-plivo-token",
            "from": "+15550004444", "api_send": true, "countries": ["+1"], "base": fake}),
    );
    err(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "plivo", "opt_out": "nobody"}),
    );
    err(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "solapi", "api_key": "K", "api_secret": "S",
            "from": "+15550004444", "api_send": true, "base": fake}),
    );
    let so = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "solapi", "api_key": "TESTKEY", "api_secret": "test-solapi-secret",
            "from": "+8221234567", "api_send": true, "countries": ["+82"], "opt_out": "provider", "base": fake}),
    );
    assert_eq!(
        (&so["inbound"], &so["capabilities"]["inbound"]),
        (&json!(false), &json!("none")),
        "{so}"
    );
    err(
        &aiko,
        json!({"action": "channel_link_code", "kind": "solapi"}),
    );
    err(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "plivo", "countries": ["82"]}),
    );
    let listed = ok(&aiko, json!({"action": "channel_adapters"})).to_string();
    for secret in [
        "test-twilio-token",
        "test-plivo-token",
        "test-solapi-secret",
    ] {
        assert!(!listed.contains(secret), "{secret}");
    }

    let token = ok(
        &aiko,
        json!({"action": "integration_token_create", "name": "Syrup", "spaces": [space], "scopes": ["sms"]}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let http = crate::tests::http();
    let send = |b: serde_json::Value| {
        let r = http
            .post(format!("{url}/v1/channels/sms/messages"))
            .bearer_auth(&token)
            .json(&b)
            .send()
            .unwrap();
        (
            r.status().as_u16(),
            r.json::<serde_json::Value>().unwrap_or_default(),
        )
    };
    // Plivo doesn't tell this server about STOP replies: not until the
    // admin says the account stops those texts itself.
    let (st, v) = send(json!({"to": "+14155550123", "body": "Not yet"}));
    assert_eq!((st, v["provider"].as_str()), (201, Some("twilio")), "{v}");
    let (st, v) = send(json!({"to": "+14155550123", "body": "x", "provider": "plivo"}));
    assert_eq!(st, 404, "{v}");
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "plivo", "opt_out": "provider"}),
    );
    let by = |v: &serde_json::Value| {
        (
            v["provider"].as_str().map(str::to_string),
            v["provider_id"].as_str().map(str::to_string),
        )
    };
    let (st, v) = send(json!({"to": "+14155550123", "body": "Your order shipped"}));
    assert_eq!(st, 201, "{v}");
    assert_eq!(by(&v), (Some("plivo".into()), Some("pl-1".into())));
    let (st, v) = send(json!({"to": "+821012345678", "body": "배송되었습니다"}));
    assert_eq!(st, 201, "{v}");
    assert_eq!(by(&v), (Some("solapi".into()), Some("so-1".into())));
    let (st, v) = send(json!({"to": "+819012345678", "body": "発送しました"}));
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["provider"], "twilio");
    // The app may name the provider.
    let (st, v) = send(json!({"to": "+14155550123", "body": "Again", "provider": "twilio"}));
    assert_eq!((st, v["provider"].as_str()), (201, Some("twilio")), "{v}");
    let (st, v) = send(json!({"to": "+819012345678", "body": "No", "provider": "solapi"}));
    assert_eq!(st, 404, "{v}");
    let (st, _) = send(json!({"to": "+14155550123", "body": "No", "provider": "carrier-pigeon"}));
    assert_eq!(st, 400);
    {
        let s = seen.lock().unwrap();
        let p = s.iter().find(|x| x["by"] == "plivo").unwrap();
        assert_eq!(
            p["body"],
            json!({"src": "+15550004444", "dst": "+14155550123", "text": "Your order shipped"})
        );
        assert!(p["auth"].as_str().unwrap().starts_with("Basic "));
        let k = s.iter().find(|x| x["by"] == "solapi").unwrap();
        assert_eq!(
            k["body"]["messages"][0],
            json!({"to": "01012345678", "from": "021234567", "text": "배송되었습니다"})
        );
        assert!(k["auth"]
            .as_str()
            .unwrap()
            .starts_with("HMAC-SHA256 apiKey=TESTKEY, date="));
    }

    // Someone texts STOP to the Twilio number: no app texts to them by
    // any provider, until they text START.
    let hook = format!("{url}{}", hook_path(&tw["webhook_url"]));
    let public = tw["webhook_url"].as_str().unwrap().to_string();
    let text_in = |body: &str| {
        let f: Vec<(String, String)> = [
            ("From", "+14155550123"),
            ("To", "+15550002222"),
            ("Body", body),
            ("MessageSid", &format!("SMin{body}")),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let sig = blastfurnace_server::tuyeres::twilio::signature("test-twilio-token", &public, &f);
        let r = http
            .post(&hook)
            .header("x-twilio-signature", sig)
            .form(&f)
            .send()
            .unwrap();
        assert_eq!(r.status(), 200);
    };
    text_in("STOP");
    let before = seen.lock().unwrap().len();
    for provider in [None, Some("twilio"), Some("plivo")] {
        let mut b = json!({"to": "+14155550123", "body": "Sale today"});
        if let Some(p) = provider {
            b["provider"] = json!(p);
        }
        let (st, v) = send(b);
        assert_eq!(st, 403, "{v}");
        assert!(v["error"].as_str().unwrap().contains("STOP"), "{v}");
    }
    assert_eq!(seen.lock().unwrap().len(), before);
    // Others still get theirs.
    let (st, _) = send(json!({"to": "+14155550999", "body": "Sale today"}));
    assert_eq!(st, 201);
    text_in("START");
    let (st, v) = send(json!({"to": "+14155550123", "body": "Welcome back"}));
    assert_eq!(st, 201, "{v}");
}

#[test]
fn telegram_links_by_code_delivers_nudges_and_takes_replies() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _space, post) = tuyere_setup(&url, &dir);

    // The Bot API, stood in for.
    type Sent = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;
    let sent: Sent = Default::default();
    let next_id = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(100));
    let (s2, n2) = (sent.clone(), next_id.clone());
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, _h, body| {
        let Some(m) = path.strip_prefix("/bot123:abc/") else {
            return (
                404,
                vec![],
                json!({"ok": false, "description": "Not Found"}).to_string(),
            );
        };
        assert_eq!(method, "POST");
        let b: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        s2.lock().unwrap().push(json!({"method": m, "body": b}));
        let result = match m {
            "getMe" => {
                json!({"id": 1, "is_bot": true, "first_name": "Kiln", "username": "kiln_bot"})
            }
            "setWebhook" => json!(true),
            "sendMessage" => {
                let id = n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                json!({"message_id": id, "chat": {"id": b["chat_id"].as_str().unwrap().parse::<i64>().unwrap()}, "text": b["text"]})
            }
            _ => return (404, vec![], json!({"ok": false}).to_string()),
        };
        (
            200,
            vec![],
            json!({"ok": true, "result": result}).to_string(),
        )
    });
    let tg = tiny_server(handler);

    // An admin sets it up: the server checks the token and sets the webhook.
    let a = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "telegram", "token": "123:abc", "base": tg}),
    );
    let secret = a["show_once"]["webhook_secret"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(a["config"]["bot_username"], "kiln_bot");
    assert_eq!(a["secrets_set"], json!(["token", "webhook_secret"]));
    let hook = format!("{url}{}", hook_path(&a["webhook_url"]));
    let set = wait_for_sent(&sent, "setWebhook", |v| v["method"] == "setWebhook");
    assert_eq!(set["body"]["secret_token"], secret.as_str());
    let listed = ok(&aiko, json!({"action": "channel_adapters"}));
    assert!(!listed.to_string().contains("123:abc") && !listed.to_string().contains(&secret));
    let tgl = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "telegram")
        .unwrap();
    assert_eq!(tgl["capabilities"]["buttons"], true);

    let http = crate::tests::http();
    let update = |secret: &str, u: serde_json::Value| {
        http.post(&hook)
            .header("x-telegram-bot-api-secret-token", secret)
            .json(&u)
            .send()
            .unwrap()
    };

    // A wrong secret token is refused, and nothing is read.
    let code = ok(
        &aiko,
        json!({"action": "channel_link_code", "kind": "telegram"}),
    );
    let code = code["code"].as_str().unwrap().to_string();
    let from = json!({"id": 4242, "is_bot": false, "first_name": "Aiko"});
    let chat = json!({"id": 4242, "type": "private"});
    let r = update(
        "not-the-secret",
        json!({"update_id": 1, "message": {"message_id": 1, "from": from, "chat": chat, "text": format!("/start {code}")}}),
    );
    assert_eq!(r.status(), 401);
    assert_eq!(
        ok(&aiko, json!({"action": "channel_identities"}))["identities"],
        json!([])
    );

    // Linking: the bot's inbound message with the code links Aiko.
    let r = update(
        &secret,
        json!({"update_id": 2, "message": {"message_id": 2, "from": from, "chat": chat, "text": format!("/start {code}")}}),
    );
    assert_eq!(r.status(), 200);
    wait_for_sent(&sent, "the link answer", |v| {
        v["method"] == "sendMessage"
            && v["body"]["text"]
                .as_str()
                .unwrap()
                .contains("Linked to @aiko")
    });
    let ids = ok(&aiko, json!({"action": "channel_identities"}));
    assert_eq!(ids["identities"][0]["kind"], "telegram");
    assert_eq!(ids["identities"][0]["external"], "4242");
    // The same update again (Telegram retries) does nothing twice, and the
    // code is used up.
    update(
        &secret,
        json!({"update_id": 2, "message": {"message_id": 2, "from": from, "chat": chat, "text": format!("/start {code}")}}),
    );

    // She writes in a group the bot is in too, and did before the update,
    // when that sent everything there: what goes to her goes to her.
    set_address(&sd, "-100");
    update(
        &secret,
        json!({"update_id": 20, "message": {"message_id": 1, "from": from, "text": "hello all",
            "chat": {"id": -100, "type": "supergroup", "title": "Kiln club"}}}),
    );

    // A reminder goes out on Telegram, with Done and Snooze buttons.
    fire_reminder(&aiko, &post, "check the glaze results");
    let msg = wait_for_sent(&sent, "the reminder", |v| {
        v["method"] == "sendMessage"
            && v["body"]["text"]
                .as_str()
                .unwrap()
                .contains("check the glaze results")
    });
    assert_eq!(msg["body"]["chat_id"], "4242");
    let buttons = &msg["body"]["reply_markup"]["inline_keyboard"][0];
    assert_eq!(buttons[0]["text"], "Done");
    let done_data = buttons[0]["callback_data"].as_str().unwrap().to_string();
    // Which message was it? The stand-in numbered them in order.
    let all = sent.lock().unwrap().clone();
    let pos = all
        .iter()
        .filter(|v| v["method"] == "sendMessage")
        .position(|v| v == &msg)
        .unwrap() as i64;
    let mid = 100 + pos;

    // A reply to it becomes a comment on the post, under the nudge.
    update(
        &secret,
        json!({"update_id": 3, "message": {"message_id": 3, "from": from, "chat": chat, "text": "Glaze is even on all six tiles",
            "reply_to_message": {"message_id": mid, "chat": chat}}}),
    );
    let c = wait_for_comment(&aiko, &post, "Glaze is even on all six tiles");
    assert_eq!(c["author"]["handle"], "furnace");
    assert_eq!(c["card"]["kind"], "channel_message");
    let field = |l: &str| {
        c["card"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == l)
            .unwrap()["value"]
            .clone()
    };
    assert_eq!(field("Source"), "Telegram");
    assert_eq!(field("From"), "@aiko");
    assert!(c["parent"].is_string(), "under the nudge: {c}");
    wait_for_sent(&sent, "the posted answer", |v| {
        v["body"]["text"]
            .as_str()
            .unwrap_or("")
            .starts_with("Posted to")
    });

    // The Done button answers the person's own nudge.
    let r = update(
        &secret,
        json!({"update_id": 4, "callback_query": {"id": "cq-1", "from": from, "message": {"message_id": mid, "chat": chat}, "data": done_data}}),
    );
    assert!(r.text().unwrap().contains("answerCallbackQuery"));
    wait_for_sent(&sent, "marked done", |v| {
        v["body"]["text"] == "Marked done."
    });
    let b = ok(&aiko, json!({"action": "bellows"}));
    assert_eq!(b["nudges"][0]["done"], true, "{b}");

    // Quiet hours: nothing goes out while it's quiet for Aiko.
    let now_min = (blastfurnace_proto::now_ms() / 60_000) % 1440;
    let hm = |m: i64| {
        format!(
            "{:02}:{:02}",
            m.rem_euclid(1440) / 60,
            m.rem_euclid(1440) % 60
        )
    };
    ok(
        &aiko,
        json!({"action": "set_delivery_prefs", "quiet_start": hm(now_min - 60), "quiet_end": hm(now_min + 60), "tz_offset": 0}),
    );
    let before = sent.lock().unwrap().len();
    // The reminder she set comes on its post at its time, but not by Telegram.
    fire_reminder(&aiko, &post, "unload the kiln");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        !sent.lock().unwrap()[before..]
            .iter()
            .any(|v| v["body"]["text"]
                .as_str()
                .unwrap_or("")
                .contains("unload the kiln")),
        "sent in quiet hours"
    );

    // Receipts, newest first.
    let rc = ok(&aiko, json!({"action": "delivery_receipts", "limit": 20}));
    let mut reminders = rc
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["purpose"] == "reminder");
    // This one waits for the end of the quiet hours.
    assert_eq!(reminders.next().unwrap()["status"], "queued");
    let reminder = reminders.next().unwrap();
    assert_eq!(reminder["status"], "sent");
    assert_eq!(reminder["kind"], "telegram");
    let p = ok(&aiko, json!({"action": "delivery_prefs"}));
    assert_eq!(p["kinds"]["nudges"], true);
    assert_eq!(p["quiet_start"], hm(now_min - 60));

    // The kill switch: a switched-off channel's webhook is gone.
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "telegram", "enabled": false}),
    );
    assert_eq!(update(&secret, json!({"update_id": 9})).status(), 404);
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "telegram", "enabled": true}),
    );

    // Saying stop unlinks.
    update(
        &secret,
        json!({"update_id": 5, "message": {"message_id": 5, "from": from, "chat": chat, "text": "stop"}}),
    );
    for _ in 0..40 {
        if ok(&aiko, json!({"action": "channel_identities"}))["identities"] == json!([]) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(
        ok(&aiko, json!({"action": "channel_identities"}))["identities"],
        json!([])
    );
}

#[test]
fn line_checks_signatures_and_turns_quoted_replies_into_comments() {
    use base64::Engine as _;
    use hmac::{Hmac, Mac};
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _space, post) = tuyere_setup(&url, &dir);

    // The Messaging API, stood in for.
    type Sent = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;
    let sent: Sent = Default::default();
    let n = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(1));
    let (s2, n2) = (sent.clone(), n.clone());
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, h, body| {
        if h.get("authorization").map(String::as_str) != Some("Bearer line-token") {
            return (
                401,
                vec![],
                json!({"message": "Authentication failed"}).to_string(),
            );
        }
        let b: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        match (method, path) {
            ("GET", "/v2/bot/info") => (
                200,
                vec![],
                json!({"userId": "Ubot", "basicId": "@kiln", "displayName": "Kiln"}).to_string(),
            ),
            ("POST", "/v2/bot/message/push") | ("POST", "/v2/bot/message/reply") => {
                if path.ends_with("push") {
                    assert!(h.contains_key("x-line-retry-key"));
                }
                let id = format!("s{}", n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
                s2.lock()
                    .unwrap()
                    .push(json!({"path": path, "body": b, "id": id}));
                (
                    200,
                    vec![],
                    json!({"sentMessages": [{"id": id, "quoteToken": "q"}]}).to_string(),
                )
            }
            _ => (404, vec![], "{}".into()),
        }
    });
    let line = tiny_server(handler);
    let a = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "line", "channel_access_token": "line-token", "channel_secret": "line-secret", "base": line}),
    );
    assert_eq!(a["config"]["basic_id"], "@kiln");
    let hook = format!("{url}{}", hook_path(&a["webhook_url"]));
    let http = crate::tests::http();
    let event = |secret: &str, events: serde_json::Value| {
        let raw = json!({"destination": "Ubot", "events": events}).to_string();
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(raw.as_bytes());
        let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        http.post(&hook)
            .header("content-type", "application/json")
            .header("x-line-signature", sig)
            .body(raw)
            .send()
            .unwrap()
            .status()
    };
    let text = |id: &str, t: &str, quoted: Option<&str>| {
        let mut m = json!({"type": "text", "id": id, "text": t, "quoteToken": "qq"});
        if let Some(q) = quoted {
            m["quotedMessageId"] = json!(q);
        }
        json!([{"type": "message", "message": m, "webhookEventId": format!("ev-{id}"), "deliveryContext": {"isRedelivery": false},
            "timestamp": 1, "source": {"type": "user", "userId": "Uaiko"}, "replyToken": format!("rt-{id}"), "mode": "active"}])
    };

    // Linking by code; a bad signature is refused.
    let code = ok(
        &aiko,
        json!({"action": "channel_link_code", "kind": "line"}),
    );
    assert!(code["how"].as_str().unwrap().contains("@kiln"));
    let code = code["code"].as_str().unwrap().to_string();
    assert_eq!(event("wrong-secret", text("m1", &code, None)), 401);
    assert_eq!(event("line-secret", text("m2", &code, None)), 200);
    let linked = wait_for_sent(&sent, "the link answer", |v| {
        v["body"]["messages"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Linked to @aiko")
    });
    // Answers to someone who just wrote use their (free) reply token.
    assert_eq!(linked["path"], "/v2/bot/message/reply");
    assert_eq!(linked["body"]["replyToken"], "rt-m2");

    // A reminder is pushed; a quoted reply comments, "snooze 2h" snoozes.
    fire_reminder(&aiko, &post, "photograph the test tiles");
    let pushed = wait_for_sent(&sent, "the reminder", |v| {
        v["path"] == "/v2/bot/message/push"
            && v["body"]["messages"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("photograph the test tiles")
    });
    assert_eq!(pushed["body"]["to"], "Uaiko");
    let sid = pushed["id"].as_str().unwrap().to_string();
    assert_eq!(
        event(
            "line-secret",
            text("m3", "Photos are in the shared folder", Some(&sid))
        ),
        200
    );
    let c = wait_for_comment(&aiko, &post, "Photos are in the shared folder");
    assert_eq!(c["card"]["kind"], "channel_message");
    assert!(c["card"]["fields"].to_string().contains("LINE"));
    assert_eq!(
        event("line-secret", text("m4", "snooze 2h", Some(&sid))),
        200
    );
    wait_for_sent(&sent, "snoozed", |v| {
        v["body"]["messages"][0]["text"] == "Snoozed for 2 hours."
    });
    let b = ok(&aiko, json!({"action": "bellows"}));
    assert!(b["nudges"][0]["snoozed_until"].as_i64().unwrap() > blastfurnace_proto::now_ms());

    // Inbound text goes through the secret firewall like everything else.
    ok(&aiko, json!({"action": "set_firewall", "mode": "block"}));
    let leak = format!(
        "the deploy key is ghp_{}",
        "q7Rk2LmX9vTz4NwB8cYd1HsJ6pFa3UeG5iKo"
    );
    assert_eq!(event("line-secret", text("m5", &leak, Some(&sid))), 200);
    wait_for_sent(&sent, "refused", |v| {
        v["body"]["messages"][0]["text"]
            .as_str()
            .unwrap_or("")
            .starts_with("Not posted")
    });
    assert!(!comment_bodies(&aiko, &post)
        .iter()
        .any(|b| b.contains("ghp_")));
}

#[test]
fn card_buttons_run_only_safe_actions_on_their_own_post() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Kiln"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let other = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Another post"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();

    // A card can't name an action that isn't safe as a button.
    for bad in ["delete", "sign_out", "remove_member", "set_firewall"] {
        let e = err(
            &aiko,
            json!({"action": "post", "space": space, "title": "Click", "card": {"kind": "trap", "title": "Click",
                "actions": [{"id": "go", "label": "Go", "action": bad, "params": {"target": other}}]}}),
        );
        assert!(e["error"].as_str().unwrap().contains("can't run"), "{e}");
    }

    let card = json!({"kind": "deploy", "title": "Staging",
        "actions": [
            {"id": "ok", "label": "Looks good", "action": "react", "params": {"emoji": "🎉", "target": other}},
            {"id": "done", "label": "Done", "action": "resolve", "params": {"post": other}},
            {"id": "close", "label": "Close", "action": "forge_action", "params": {"do": "close", "post": other}}]});
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Deploying", "card": card}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();

    // A press acts on the card's own post, whatever the params say.
    ok(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "ok"}),
    );
    ok(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "done"}),
    );
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["reactions"][0]["emoji"], "🎉", "{tree}");
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");
    let tree = ok(&aiko, json!({"action": "tree", "post": other}));
    assert!(
        tree["card"]["reactions"]
            .as_array()
            .is_none_or(|r| r.is_empty()),
        "{tree}"
    );
    assert_eq!(tree["card"]["state"], "open", "{tree}");

    // Closing an issue outside needs the person's yes first.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "close"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    // Unknown buttons and posts without cards are refused.
    err(
        &aiko,
        json!({"action": "card_action", "target": post, "id": "nope"}),
    );
    err(
        &aiko,
        json!({"action": "card_action", "target": other, "id": "ok"}),
    );
}

#[test]
fn deleted_words_and_cards_stay_gone_and_redactions_verify() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let mio = client(&dir, "mio");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &mio,
        json!({"action": "register", "server": url, "handle": "mio", "name": "Mio", "password": "another long password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Salary list", "body": "private numbers",
            "card": {"kind": "hr", "title": "card secret", "fields": [{"label": "Pay", "value": "card field secret"}]}}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let comment = ok(
        &aiko,
        json!({"action": "comment", "post": post, "body": "comment secret",
            "card": {"kind": "hr", "title": "comment card secret"}}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "edit_comment", "comment": comment, "body": "edited secret"}),
    );
    ok(&aiko, json!({"action": "delete", "target": post}));
    // Mio joins afterwards: her replica backfills the redacted history.
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "mio"}),
    );
    ok(&mio, json!({"action": "sync"}));
    let status = ok(&mio, json!({"action": "status"}));
    assert_eq!(status["security_warnings"], 0, "{status}");
    let tree = ok(&mio, json!({"action": "tree", "post": post}));
    assert_eq!(tree["card"]["deleted"], true, "{tree}");
    let text = tree.to_string();
    for words in [
        "private numbers",
        "card secret",
        "card field secret",
        "comment secret",
        "edited secret",
    ] {
        assert!(!text.contains(words), "{words}: {text}");
    }
    // Nor are they in Mio's copy of the log.
    let log: Vec<String> = mio
        .with_store(|s| {
            let mut st = s.conn().prepare("SELECT json FROM events")?;
            let rows = st
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(log.iter().all(|j| !j.contains("secret")), "{log:?}");
    assert!(mio
        .with_store(|s| s.unconfirmed_redactions())
        .unwrap()
        .is_empty());
}

/// Radicle: a stand-in radicle-httpd (shapes as radicle-httpd 0.28.0
/// answers them) and a stand-in `rad` that records what it was asked.
#[cfg(unix)]
#[test]
fn radicle_patches_and_issues_become_posts_and_write_back() {
    use std::os::unix::fs::PermissionsExt;
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Heartwood"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();

    let rid = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
    let (patch_id, issue_id, old_id) = (
        "c7befa3a5a0056e43fae50a879fde825ddf6ff29",
        "fc087e00df8abcce89e0a26f62e2580ffdd4352e",
        "3f83c31d00000000000000000000000000000000",
    );
    let did = |alias: &str| json!({"id": format!("did:key:z6Mk{alias}"), "alias": alias});
    let comment = |id: &str, who: &str, body: &str, at: i64| {
        json!({"id": id, "author": did(who), "body": body, "edits": [], "embeds": [], "reactions": [],
            "timestamp": at, "replyTo": null, "location": null, "resolved": false})
    };
    let revision = |id: &str, oid: &str, at: i64, discussions: serde_json::Value| {
        json!({"id": id, "author": did("levitte"), "description": "Support relative worktrees", "edits": [],
            "reactions": [], "base": "7b36bd5426690d814614921a08870d5f56a4fadc", "oid": oid,
            "refs": [format!("refs/heads/patches/{id}")], "discussions": discussions, "timestamp": at, "reviews": []})
    };
    let now = blastfurnace_proto::now_ms() / 1000;
    type Shared = std::sync::Arc<std::sync::Mutex<serde_json::Value>>;
    let state: Shared = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "patches": [
            {"id": patch_id, "author": did("levitte"), "title": "cli/inspect: Support relative worktrees",
             "state": {"status": "open"}, "target": "delegates", "labels": ["cli"], "merges": [], "assignees": [],
             "revisions": [revision(patch_id, "2236c5fe79af988c75ff75cc47804af15e8e783c", now - 60, json!([]))]},
            // Merged long before the connection: left out.
            {"id": old_id, "author": did("lorenz"), "title": "Ancient history", "state": {"status": "merged"},
             "target": "delegates", "labels": [], "merges": [], "assignees": [],
             "revisions": [revision(old_id, "1111111111111111111111111111111111111111", 1_700_000_000, json!([]))]}],
        "issues": [
            {"id": issue_id, "author": did("lftherios"), "title": "A blocked key is both a node and an author",
             "state": {"status": "open"}, "assignees": [], "labels": [], "discussion": [
                comment(issue_id, "lftherios", "Blocking the user's key leaves their node connected.", now - 50),
                comment("00c68c84aa43211738c1b415cdbac12d0e22f637", "lorenz", "Good catch", now - 40)]}],
        "asked": []})));
    let st = state.clone();
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(move |method, path, _h, _body| {
        let (p, q) = path.split_once('?').unwrap_or((path, ""));
        let s = st.lock().unwrap();
        let base = "/api/v1/repos/rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        if method != "GET" {
            return (405, vec![], "{}".into());
        }
        let later_page = q
            .split('&')
            .any(|kv| kv.starts_with("page=") && kv != "page=0");
        match p.strip_prefix(base) {
            Some("") => (
                200,
                vec![],
                json!({"rid": "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5", "payloads": {"xyz.radicle.project":
                    {"data": {"name": "heartwood", "defaultBranch": "main", "description": "Radicle"}, "meta": {}}}})
                .to_string(),
            ),
            Some("/patches") | Some("/issues") if later_page => (200, vec![], "[]".into()),
            Some("/patches") => (200, vec![], s["patches"].to_string()),
            Some("/issues") => (200, vec![], s["issues"].to_string()),
            Some(rest) if rest.starts_with("/patches/") => {
                let id = &rest["/patches/".len()..];
                match s["patches"].as_array().unwrap().iter().find(|p| p["id"] == id) {
                    Some(p) => (200, vec![], p.to_string()),
                    None => (404, vec![], json!({"error": "not found", "code": 404}).to_string()),
                }
            }
            _ => (404, vec![], json!({"error": "not found", "code": 404}).to_string()),
        }
    });
    let httpd = tiny_server(handler);

    // The stand-in rad: writes its arguments, one per line, to a log.
    let bin = tempfile::tempdir().unwrap();
    let log = bin.path().join("rad.log");
    let rad = bin.path().join("rad");
    std::fs::write(
        &rad,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\necho ---- >> '{}'\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&rad, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Plain http elsewhere than loopback is refused, as is a bad RID.
    err(
        &aiko,
        json!({"action": "connect_radicle", "space": space, "rid": rid, "httpd": "http://seed.example"}),
    );
    err(
        &aiko,
        json!({"action": "connect_radicle", "space": space, "rid": "rad:nope/..", "httpd": httpd}),
    );
    let conn = ok(
        &aiko,
        json!({"action": "connect_radicle", "space": space, "rid": rid, "httpd": format!("{httpd}/api/v1/"),
            "web": "https://app.radicle.xyz/nodes/seed.example", "rad_cli": rad.to_str().unwrap()}),
    );
    assert!(conn["error"].is_null(), "{conn}");
    assert!(conn["events"].as_i64().unwrap() > 0, "{conn}");
    let hook = conn["hook"].as_str().unwrap().to_string();

    // A patch and an issue appeared; the old merged patch didn't.
    ok(&aiko, json!({"action": "sync"}));
    let patch = tool_post(
        &aiko,
        &space,
        "heartwood c7befa3: cli/inspect: Support relative worktrees",
    );
    let issue = tool_post(
        &aiko,
        &space,
        "heartwood fc087e0: A blocked key is both a node and an author",
    );
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    assert!(!feed.to_string().contains("Ancient history"), "{feed}");
    assert_eq!(patch["card"]["kind"], "radicle_patch");
    assert_eq!(patch["card"]["title"], "heartwood patch c7befa3");
    assert_eq!(card_field(&patch, "State"), "Open");
    assert_eq!(card_field(&patch, "Author"), "levitte");
    assert_eq!(card_field(&patch, "Revision"), "1 (c7befa3)");
    assert_eq!(card_field(&patch, "Base/Head"), "7b36bd54 → 2236c5fe");
    assert_eq!(
        card_field(&patch, "Link"),
        format!("https://app.radicle.xyz/nodes/seed.example/{rid}/patches/{patch_id}")
    );
    let patch_post = patch["id"].as_str().unwrap().to_string();
    assert_eq!(
        patch["card"]["actions"][3]["params"],
        json!({"do": "close", "post": patch_post})
    );
    assert_eq!(
        patch["card"]["actions"][1]["params"],
        json!({"do": "review", "event": "approve", "confirm": true, "post": patch_post})
    );
    assert_eq!(issue["card"]["kind"], "radicle_issue");
    let issue_post = issue["id"].as_str().unwrap().to_string();
    let tree = ok(&aiko, json!({"action": "tree", "post": issue_post}));
    assert!(
        tree["body"]
            .as_str()
            .unwrap()
            .contains("leaves their node connected"),
        "{tree}"
    );
    assert_eq!(
        comment_bodies(&aiko, &issue_post),
        ["**lorenz** on Radicle:\n\nGood catch"]
    );

    // Reading again adds nothing.
    let again = ok(&aiko, json!({"action": "forge_sync", "hook": hook}));
    assert_eq!(again["events"], 0, "{again}");

    // A new revision and a comment on the patch.
    {
        let mut s = state.lock().unwrap();
        let p = &mut s["patches"][0];
        p["revisions"][0]["discussions"] = json!([comment(
            "7ab927dc1f38894e29b20ea0f6337efa441a1ff6",
            "defelo",
            "Bump to 1.9.4 too?",
            now - 30
        )]);
        p["revisions"].as_array_mut().unwrap().push(revision(
            "9b6c9644b9c22cdceba53f4cc166697e27b505be",
            "404453db006f56735bf4d658052aabf950f39510",
            now - 20,
            json!([]),
        ));
    }
    ok(&aiko, json!({"action": "forge_sync", "hook": hook}));
    ok(&aiko, json!({"action": "sync"}));
    let bodies = comment_bodies(&aiko, &patch_post);
    assert!(
        bodies
            .iter()
            .any(|b| b == "**defelo** on Radicle:\n\nBump to 1.9.4 too?"),
        "{bodies:?}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b
                .starts_with("levitte pushed revision 2 (`9b6c964`); head is now `404453db00`")),
        "{bodies:?}"
    );
    let patch = tool_post(
        &aiko,
        &space,
        "heartwood c7befa3: cli/inspect: Support relative worktrees",
    );
    assert_eq!(card_field(&patch, "Revision"), "2 (9b6c964)");
    assert_eq!(card_field(&patch, "Base/Head"), "7b36bd54 → 404453db");
    assert_eq!(
        ok(&aiko, json!({"action": "forge_sync", "hook": hook}))["events"],
        0
    );

    // A comment from the post goes out through rad, on the latest revision.
    ok(
        &aiko,
        json!({"action": "forge_action", "post": patch_post, "do": "comment", "body": "-- looks right"}),
    );
    let asked = std::fs::read_to_string(&log).unwrap();
    let sent = "**Aiko** (from Blastfurnace):\n\n-- looks right";
    assert!(
        asked.starts_with(&format!(
            "patch\ncomment\n9b6c9644b9c22cdceba53f4cc166697e27b505be\n--message={sent}\n--repo\n{rid}\n----\n"
        )),
        "{asked}"
    );
    // ... and isn't posted twice when the seed reports it.
    state.lock().unwrap()["patches"][0]["revisions"][1]["discussions"] = json!([comment(
        "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e",
        "blastfurnace",
        sent,
        now - 10
    )]);
    ok(&aiko, json!({"action": "forge_sync", "hook": hook}));
    ok(&aiko, json!({"action": "sync"}));
    let bodies = comment_bodies(&aiko, &patch_post);
    assert!(
        !bodies.iter().any(|b| b.contains("looks right")),
        "{bodies:?}"
    );
    err(
        &aiko,
        json!({"action": "forge_action", "post": patch_post, "do": "label", "labels": ["x"]}),
    );

    // Reviews go through `rad patch review`; there's no merge on Radicle.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": patch_post, "id": "approve"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": patch_post, "id": "approve", "confirmed": true, "body": "Ship it"}),
    );
    assert_eq!(r["action"], "review", "{r}");
    let asked = std::fs::read_to_string(&log).unwrap();
    assert!(
        asked.ends_with(&format!(
            "patch\nreview\n{patch_id}\n--revision=9b6c9644b9c22cdceba53f4cc166697e27b505be\n--accept\n--message=**Aiko** (from Blastfurnace):\n\nShip it\n--repo\n{rid}\n----\n"
        )),
        "{asked}"
    );
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": patch_post, "do": "merge"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no merge command"),
        "{e}"
    );
    let prs = ok(&aiko, json!({"action": "pull_requests", "space": space}));
    assert_eq!(prs[0]["forge"], "radicle", "{prs}");
    assert_eq!(prs[0]["number"], "c7befa3", "{prs}");
    assert_eq!(prs[0]["review"], "approved", "{prs}");

    // Merged: the post resolves and the card says so.
    {
        let mut s = state.lock().unwrap();
        let p = &mut s["patches"][0];
        p["state"] = json!({"status": "merged", "revision": "9b6c9644b9c22cdceba53f4cc166697e27b505be",
            "commit": "404453db006f56735bf4d658052aabf950f39510"});
        p["merges"] = json!([{"author": did("lorenz"), "commit": "404453db006f56735bf4d658052aabf950f39510",
            "timestamp": now, "revision": "9b6c9644b9c22cdceba53f4cc166697e27b505be"}]);
    }
    ok(&aiko, json!({"action": "forge_sync", "hook": hook}));
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": patch_post}));
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");
    assert!(comment_bodies(&aiko, &patch_post)
        .iter()
        .any(|b| b == "Merged on Radicle by lorenz"));
    let patch = tool_post(
        &aiko,
        &space,
        "heartwood c7befa3: cli/inspect: Support relative worktrees",
    );
    assert_eq!(card_field(&patch, "State"), "Merged");
    assert_eq!(patch["card"]["actions"].as_array().unwrap().len(), 1);

    // Closing the issue from its post: rad, then the seed agrees, no echo.
    ok(
        &aiko,
        json!({"action": "forge_action", "post": issue_post, "do": "close"}),
    );
    let asked = std::fs::read_to_string(&log).unwrap();
    assert!(
        asked.ends_with(&format!(
            "issue\nstate\n{issue_id}\n--closed\n--repo\n{rid}\n----\n"
        )),
        "{asked}"
    );
    state.lock().unwrap()["issues"][0]["state"] = json!({"status": "closed", "reason": "other"});
    assert_eq!(
        ok(&aiko, json!({"action": "forge_sync", "hook": hook}))["events"],
        0
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": issue_post}));
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");
    let issue = tool_post(
        &aiko,
        &space,
        "heartwood fc087e0: A blocked key is both a node and an author",
    );
    assert_eq!(card_field(&issue, "State"), "Closed");
    assert_eq!(issue["card"]["actions"][1]["id"], "reopen");
    // Reopened on Radicle: the post reopens.
    state.lock().unwrap()["issues"][0]["state"] = json!({"status": "open"});
    ok(&aiko, json!({"action": "forge_sync", "hook": hook}));
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": issue_post}));
    assert_eq!(tree["card"]["state"], "open", "{tree}");
    assert!(comment_bodies(&aiko, &issue_post)
        .iter()
        .any(|b| b == "Reopened on Radicle"));

    // Listed with the other forges; disconnecting stops it.
    let list = ok(
        &aiko,
        json!({"action": "radicle_connections", "space": space}),
    );
    assert_eq!(list[0]["name"], "heartwood", "{list}");
    assert_eq!(list[0]["write"], true);
    assert!(list[0]["error"].is_null(), "{list}");
    let f = ok(&aiko, json!({"action": "forges"}));
    assert_eq!(f["other_repos"][0]["forge"], "radicle", "{f}");
    assert_eq!(
        f["other_repos"][0]["pages"]["repo"],
        format!("https://app.radicle.xyz/nodes/seed.example/{rid}")
    );
    ok(&aiko, json!({"action": "disconnect_forge", "hook": hook}));
    assert_eq!(
        ok(&aiko, json!({"action": "radicle_connections"})),
        json!([])
    );
    err(&aiko, json!({"action": "forge_sync", "hook": hook}));
}

mod t3code;

fn deliver_github(
    base: &str,
    hook_url: &str,
    secret: &str,
    event: &str,
    body: &serde_json::Value,
) -> reqwest::StatusCode {
    use hmac::{Hmac, Mac};
    let path = &hook_url[hook_url.find("/hooks/").unwrap()..];
    let raw = body.to_string();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(raw.as_bytes());
    crate::tests::http()
        .post(format!("{base}{path}"))
        .header("content-type", "application/json")
        .header("x-github-event", event)
        .header(
            "x-hub-signature-256",
            format!("sha256={}", hex::encode(mac.finalize().into_bytes())),
        )
        .body(raw)
        .send()
        .unwrap()
        .status()
}

pub(crate) type Shared<T> = std::sync::Arc<std::sync::Mutex<T>>;

/// A stand-in pull request API: Gitea under /api/v1, GitHub Enterprise
/// under /api/v3. Pull requests are read from `prs` (by number); a merge
/// of an open one marks it merged. Every request is logged.
pub(crate) fn mock_pr_forge() -> (
    String,
    Shared<serde_json::Value>,
    Shared<Vec<serde_json::Value>>,
) {
    let prs: Shared<serde_json::Value> = std::sync::Arc::new(std::sync::Mutex::new(json!({})));
    let seen: Shared<Vec<serde_json::Value>> = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let (p2, s2) = (prs.clone(), seen.clone());
    let handler: std::sync::Arc<Handler> = std::sync::Arc::new(
        move |method, path, headers, body| {
            let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
            s2.lock()
                .unwrap()
                .push(json!({"method": method, "path": path,
            "auth": headers.get("authorization").cloned().unwrap_or_default(), "body": body}));
            let github = path.starts_with("/api/v3/");
            let rest = path[7..].to_string();
            let parts: Vec<&str> = rest.split('/').collect();
            // /repos/{o}/{r}/pulls/{n}[/merge|/reviews] or /repos/{o}/{r}/git/refs/heads/…
            if parts.len() >= 6 && parts[4] == "pulls" {
                let n = parts[5];
                let mut prs = p2.lock().unwrap();
                let Some(pr) = prs.get_mut(n) else {
                    return (404, vec![], r#"{"message":"not found"}"#.into());
                };
                match (method, parts.get(6).copied()) {
                    ("GET", None) => return (200, vec![], pr.to_string()),
                    ("PUT" | "POST", Some("merge")) => {
                        if pr["state"] != "open" || pr["merged"] == true {
                            return (
                                405,
                                vec![],
                                r#"{"message":"Pull Request is not mergeable"}"#.into(),
                            );
                        }
                        pr["state"] = json!("closed");
                        pr["merged"] = json!(true);
                        return if github {
                            (200, vec![], r#"{"sha":"m3rg3d","merged":true,"message":"Pull Request successfully merged"}"#.into())
                        } else {
                            (200, vec![], String::new())
                        };
                    }
                    ("POST", Some("reviews")) => {
                        return (
                            200,
                            vec![],
                            format!(
                                r#"{{"id":77,"html_url":"https://git.example/pulls/{n}#review-77"}}"#
                            ),
                        )
                    }
                    _ => {}
                }
            }
            if method == "DELETE" && rest.contains("/git/refs/heads/") {
                return (204, vec![], String::new());
            }
            (404, vec![], r#"{"message":"no such route"}"#.into())
        },
    );
    (tiny_server(handler), prs, seen)
}

pub(crate) fn pr_payload(
    forge: &str,
    n: i64,
    sha: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut pr = json!({"number": n, "title": format!("Change {n}"), "html_url": format!("https://git.example/pulls/{n}"),
        "user": {"login": "ken"}, "head": {"ref": format!("feature/{n}"), "sha": sha}, "base": {"ref": "main"}, "merged": false});
    for (k, v) in extra.as_object().unwrap() {
        pr[k] = v.clone();
    }
    json!({"action": "opened", "number": n, "repository": {"full_name": forge}, "sender": {"login": "ken"}, "pull_request": pr})
}

pub(crate) fn forge_pr(
    state: &str,
    sha: &str,
    head_repo: &str,
    mergeable: bool,
) -> serde_json::Value {
    json!({"state": state, "merged": false, "mergeable": mergeable,
        "head": {"ref": "feature/x", "sha": sha, "repo": {"full_name": head_repo}},
        "base": {"ref": "main", "repo": {"full_name": "enfour/butter"}}})
}

pub(crate) fn post_titled(c: &Client, space: &str, title: &str) -> String {
    ok(c, json!({"action": "feed", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == title)
        .unwrap_or_else(|| panic!("no post {title}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn merge_review_and_list_pull_requests_on_gitea() {
    let (url, _sd) = start_server();
    let (forge, prs, seen) = mock_pr_forge();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea", "repo_url": format!("{forge}/enfour/butter")}),
    );
    let (hook_id, hook_url, secret) = (
        hook["id"].as_str().unwrap().to_string(),
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    ok(
        &aiko,
        json!({"action": "forge_connection_token", "hook": hook_id, "token": "connection-token-1"}),
    );
    {
        let mut p = prs.lock().unwrap();
        for (n, state, mergeable) in [
            (7, "open", true),
            (8, "open", true),
            (9, "closed", true),
            (10, "open", true),
            (11, "open", false),
            (12, "open", true),
        ] {
            p[n.to_string()] = forge_pr(state, &format!("sha{n}"), "enfour/butter", mergeable);
        }
    }
    for n in 7..=12 {
        let extra = if n == 11 {
            json!({"mergeable": false})
        } else {
            json!({})
        };
        assert_eq!(
            deliver(
                &url,
                &hook_url,
                Some(&secret),
                "pull_request",
                &pr_payload("enfour/butter", n, &format!("sha{n}"), extra)
            ),
            200
        );
    }
    let mut closed = pr_payload("enfour/butter", 9, "sha9", json!({}));
    closed["action"] = json!("closed");
    deliver(&url, &hook_url, Some(&secret), "pull_request", &closed);
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));

    // An open pull request's card offers to settle it.
    let tree = ok(&aiko, json!({"action": "tree", "post": post(7)}));
    let card = &tree["card"]["card"];
    let ids: Vec<&str> = card["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "comment",
            "approve",
            "request_changes",
            "merge",
            "label",
            "close"
        ]
    );
    assert_eq!(
        card["actions"][3]["params"],
        json!({"do": "merge", "confirm": true, "post": post(7)})
    );

    // Merging from the card needs the person's yes.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post(7), "id": "merge", "method": "squash"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    assert!(seen.lock().unwrap().is_empty());
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": post(7), "id": "merge", "confirmed": true, "method": "squash", "delete_branch": true}),
    );
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(r["branch_deleted"], true, "{r}");
    assert_eq!(r["as"], "the connection");
    {
        let s = seen.lock().unwrap();
        assert_eq!(s[0]["method"], "GET");
        assert_eq!(s[0]["path"], "/api/v1/repos/enfour/butter/pulls/7");
        assert_eq!(s[1]["method"], "POST");
        assert_eq!(s[1]["path"], "/api/v1/repos/enfour/butter/pulls/7/merge");
        assert_eq!(s[1]["auth"], "token connection-token-1");
        assert_eq!(
            s[1]["body"],
            json!({"Do": "squash", "delete_branch_after_merge": true, "head_commit_id": "sha7"})
        );
    }
    // The post shows it merged at once...
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post(7)}));
    assert_eq!(tree["card"]["state"], "resolved", "{tree}");
    assert_eq!(tree["card"]["card"]["fields"][0]["value"], "Merged");
    assert_eq!(tree["card"]["card"]["actions"][1]["id"], "reopen");
    let notes = comment_bodies(&aiko, &post(7));
    assert!(
        notes
            .iter()
            .any(|b| b == "Aiko merged it into `main` from Blastfurnace (squash)"),
        "{notes:?}"
    );
    // ... and the forge's webhook adds nothing more.
    let mut merged = pr_payload(
        "enfour/butter",
        7,
        "sha7",
        json!({"merged": true, "merged_by": {"login": "aiko"}}),
    );
    merged["action"] = json!("closed");
    assert_eq!(
        deliver(&url, &hook_url, Some(&secret), "pull_request", &merged),
        200
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(comment_bodies(&aiko, &post(7)).len(), notes.len());

    // Each method.
    for (n, method) in [(8, None), (10, Some("rebase"))] {
        let mut req = json!({"action": "forge_action", "post": post(n), "do": "merge"});
        if let Some(m) = method {
            req["method"] = json!(m);
        }
        ok(&aiko, req);
        let s = seen.lock().unwrap();
        assert_eq!(
            s.last().unwrap()["body"],
            json!({"Do": method.unwrap_or("merge"), "delete_branch_after_merge": false, "head_commit_id": format!("sha{n}")})
        );
    }
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(8), "do": "merge", "method": "octopus"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("already merged"),
        "{e}"
    );
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(12), "do": "merge", "method": "octopus"}),
    );
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("method is merge, squash or rebase"),
        "{e}"
    );

    // Closed, or not mergeable: refused before anything changes.
    let before = seen.lock().unwrap().len();
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(9), "do": "merge"}),
    );
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("enfour/butter#9 is closed"),
        "{e}"
    );
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(11), "do": "merge"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("can't be merged"),
        "{e}"
    );
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.len(), before + 2, "only the two reads");
        assert!(s[before..].iter().all(|c| c["method"] == "GET"));
    }

    // Reviews: approve and request changes, each asked first.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post(12), "id": "approve"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": post(12), "id": "approve", "confirmed": true}),
    );
    assert_eq!(r["event"], "approve", "{r}");
    {
        let s = seen.lock().unwrap();
        let c = s.last().unwrap();
        assert_eq!(c["path"], "/api/v1/repos/enfour/butter/pulls/12/reviews");
        assert_eq!(
            c["body"],
            json!({"event": "APPROVED", "body": "**Aiko** (from Blastfurnace)"})
        );
    }
    err(
        &aiko,
        json!({"action": "card_action", "target": post(12), "id": "request_changes", "confirmed": true}),
    );
    ok(
        &aiko,
        json!({"action": "card_action", "target": post(12), "id": "request_changes", "confirmed": true, "body": "Add a test"}),
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap()["body"],
        json!({"event": "REQUEST_CHANGES", "body": "**Aiko** (from Blastfurnace):\n\nAdd a test"})
    );
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(9), "do": "review", "event": "approve"}),
    );
    assert!(e["error"].as_str().unwrap().contains("closed"), "{e}");

    // CI from the forge.
    let status = json!({"sha": "sha12", "state": "success", "context": "ci/test", "target_url": "",
        "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ci"}});
    assert_eq!(
        deliver(&url, &hook_url, Some(&secret), "status", &status),
        200
    );
    let status = json!({"sha": "sha11", "state": "pending", "context": "ci/test",
        "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ci"}});
    assert_eq!(
        deliver(&url, &hook_url, Some(&secret), "status", &status),
        200
    );

    // The list, by state.
    let open = ok(&aiko, json!({"action": "pull_requests", "state": "open"}));
    let nums: Vec<i64> = open
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["number"].as_i64().unwrap())
        .collect();
    assert_eq!(nums, [12, 11], "{open}");
    let p12 = &open[0];
    assert_eq!(p12["post"], post(12).as_str());
    assert_eq!(p12["space"], space.as_str());
    assert_eq!(p12["space_name"], "Butter");
    assert_eq!(p12["forge"], "gitea");
    assert_eq!(p12["repo"], "enfour/butter");
    assert_eq!(p12["title"], "Change 12");
    assert_eq!(p12["author"], "ken");
    assert_eq!(p12["state"], "open");
    assert_eq!(p12["checks"], "passed");
    assert_eq!(p12["review"], "changes_requested");
    assert_eq!(p12["url"], "https://git.example/pulls/12");
    assert!(p12["updated_at"].as_i64().unwrap() > 0);
    assert_eq!(open[1]["checks"], "pending");
    assert_eq!(open[1]["mergeable"], false);
    let merged = ok(
        &aiko,
        json!({"action": "pull_requests", "state": "merged", "space": space}),
    );
    let mut nums: Vec<i64> = merged
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["number"].as_i64().unwrap())
        .collect();
    nums.sort();
    assert_eq!(nums, [7, 8, 10], "{merged}");
    let closed = ok(&aiko, json!({"action": "pull_requests", "state": "closed"}));
    assert_eq!(closed.as_array().unwrap().len(), 1);
    assert_eq!(closed[0]["number"], 9);
    assert_eq!(
        ok(&aiko, json!({"action": "pull_requests", "limit": 2}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    err(&aiko, json!({"action": "pull_requests", "state": "draft"}));

    // Someone outside the space sees none of them.
    let ken = client(&dir, "ken");
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "correct horse battery"}),
    );
    assert_eq!(ok(&ken, json!({"action": "pull_requests"})), json!([]));
    err(&ken, json!({"action": "pull_requests", "space": space}));
}

#[test]
fn merge_and_review_pull_requests_on_github() {
    let (url, _sd) = start_server();
    let (forge, prs, seen) = mock_pr_forge();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "github", "repo_url": format!("{forge}/enfour/butter")}),
    );
    let (hook_url, secret) = (
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    // Her own token: she acts as herself, so nothing is signed.
    ok(
        &aiko,
        json!({"action": "forge_token", "host": forge, "token": "aiko-own-token"}),
    );
    {
        let mut p = prs.lock().unwrap();
        p["1"] = forge_pr("open", "sha1", "enfour/butter", true);
        p["2"] = forge_pr("open", "sha2", "ken/butter", true);
        p["3"] = forge_pr("open", "sha3", "enfour/butter", true);
        p["4"] = forge_pr("open", "sha4", "enfour/butter", true);
        p["5"] = forge_pr("closed", "sha5", "enfour/butter", true);
    }
    for n in 1..=5 {
        assert_eq!(
            deliver_github(
                &url,
                &hook_url,
                &secret,
                "pull_request",
                &pr_payload("enfour/butter", n, &format!("sha{n}"), json!({}))
            ),
            200
        );
    }
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));

    // Rebase, deleting the branch afterwards.
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": post(1), "id": "merge", "confirmed": true, "method": "rebase", "delete_branch": true}),
    );
    assert_eq!(r["sha"], "m3rg3d", "{r}");
    assert_eq!(r["branch_deleted"], true, "{r}");
    assert_eq!(r["as"], "you");
    {
        let s = seen.lock().unwrap();
        assert_eq!(s[0]["path"], "/api/v3/repos/enfour/butter/pulls/1");
        assert_eq!(s[1]["method"], "PUT");
        assert_eq!(s[1]["path"], "/api/v3/repos/enfour/butter/pulls/1/merge");
        assert_eq!(s[1]["auth"], "Bearer aiko-own-token");
        assert_eq!(
            s[1]["body"],
            json!({"merge_method": "rebase", "sha": "sha1"})
        );
        assert_eq!(s[2]["method"], "DELETE");
        assert_eq!(
            s[2]["path"],
            "/api/v3/repos/enfour/butter/git/refs/heads/feature/x"
        );
    }
    // A fork's branch isn't ours to delete.
    let r = ok(
        &aiko,
        json!({"action": "forge_action", "post": post(2), "do": "merge", "delete_branch": true}),
    );
    assert_eq!(r["branch_deleted"], false, "{r}");
    assert!(r["branch_error"].as_str().unwrap().contains("fork"), "{r}");
    assert_eq!(
        seen.lock().unwrap().last().unwrap()["body"],
        json!({"merge_method": "merge", "sha": "sha2"})
    );
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post(3), "do": "merge", "method": "squash"}),
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap()["body"],
        json!({"merge_method": "squash", "sha": "sha3"})
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post(3)}));
    assert_eq!(
        tree["card"]["card"]["fields"][0]["value"], "Merged",
        "{tree}"
    );
    // GitHub's webhook for it adds nothing.
    let n = comment_bodies(&aiko, &post(3)).len();
    let mut merged = pr_payload("enfour/butter", 3, "sha3", json!({"merged": true}));
    merged["action"] = json!("closed");
    deliver_github(&url, &hook_url, &secret, "pull_request", &merged);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(comment_bodies(&aiko, &post(3)).len(), n);

    // Closed: refused.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post(5), "id": "merge", "confirmed": true}),
    );
    assert!(e["error"].as_str().unwrap().contains("closed"), "{e}");

    // Reviews.
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post(4), "do": "review", "event": "approve"}),
    );
    {
        let s = seen.lock().unwrap();
        let c = s.last().unwrap();
        assert_eq!(c["path"], "/api/v3/repos/enfour/butter/pulls/4/reviews");
        assert_eq!(c["body"], json!({"event": "APPROVE"}));
    }
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post(4), "do": "review", "event": "request_changes", "body": "Needs tests"}),
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap()["body"],
        json!({"event": "REQUEST_CHANGES", "body": "Needs tests"})
    );
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post(4), "do": "review", "event": "comment", "body": "Hmm"}),
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap()["body"]["event"],
        "COMMENT"
    );
    // A check run failing shows in the list; an approval from GitHub too.
    let run = json!({"action": "completed", "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ci"},
        "check_run": {"status": "completed", "conclusion": "failure", "head_sha": "sha4", "name": "test",
            "html_url": "https://git.example/runs/1", "check_suite": {"head_branch": "feature/4"}}});
    assert_eq!(
        deliver_github(&url, &hook_url, &secret, "check_run", &run),
        200
    );
    let review = json!({"action": "submitted", "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
        "pull_request": {"number": 4}, "review": {"state": "approved", "body": ""}});
    assert_eq!(
        deliver_github(&url, &hook_url, &secret, "pull_request_review", &review),
        200
    );
    let open = ok(&aiko, json!({"action": "pull_requests", "state": "open"}));
    let p4 = open
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["number"] == 4)
        .unwrap();
    assert_eq!(p4["forge"], "github");
    assert_eq!(p4["checks"], "failed", "{p4}");
    assert_eq!(p4["review"], "approved", "{p4}");
}

#[test]
#[cfg(unix)]
fn coderabbit_review_sends_the_tools_findings() {
    use std::os::unix::fs::PermissionsExt;
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Code"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Fix the parser", "body": "PR"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    // A checkout, and a stand-in for the tool that prints what it would.
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let tool = dir.path().join("coderabbit");
    std::fs::write(
        &tool,
        "#!/bin/sh\n[ \"$1 $2 $3 $4 $5\" = \"review --agent --committed --base trunk\" ] || exit 3\necho '{\"type\":\"finding\",\"severity\":\"trivial\",\"fileName\":\"src/p.rs\",\"startLine\":9,\"title\":\"Name\",\"comment\":\"Rename x\",\"suggestions\":[\"let y = 1;\"]}'\necho '{\"type\":\"complete\",\"status\":\"review_completed\",\"findings\":1}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("BLASTFURNACE_CODERABBIT", &tool);
    let r = ok(
        &aiko,
        json!({"action": "coderabbit_review", "post": post, "dir": repo, "base": "trunk"}),
    );
    std::env::remove_var("BLASTFURNACE_CODERABBIT");
    assert_eq!(r["state"], "reviewed", "{r}");
    let f = &r["findings"][0];
    assert_eq!(f["id"], "cli:1", "{r}");
    assert_eq!(f["severity"], "nit");
    assert_eq!(f["file"], "src/p.rs");
    assert_eq!(f["line"], 9);
    assert_eq!(f["suggestion"], "let y = 1;");
    assert!(r["summary"].as_str().unwrap().contains("@aiko"), "{r}");
    // Not a checkout: refused before anything runs.
    let e = err(
        &aiko,
        json!({"action": "coderabbit_review", "post": post, "dir": dir.path().join("nope")}),
    );
    assert!(e.to_string().contains("git checkout"), "{e}");
}

/// A workflow acts on its owner's say. Whoever saves it becomes its owner,
/// and it is turned off before it acts once its owner can no longer manage
/// the space; the space's admins hear from @furnace.
#[test]
fn workflows_act_only_for_an_owner_who_still_runs_the_space() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    // The first account is the server's admin, who may run any space.
    let root = client(&dir, "root");
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&root, "root"), (&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let space = |c: &Client, name: &str| {
        let id = ok(
            c,
            json!({"action": "create_space", "name": name, "kind": "closed"}),
        )["space"]
            .as_str()
            .unwrap()
            .to_string();
        ok(
            c,
            json!({"action": "add_member", "space": id, "handle": "furnace", "role": "agent"}),
        );
        id
    };
    let a = space(&aiko, "Shop floor");
    let b = space(&ken, "Board");
    ok(
        &aiko,
        json!({"action": "add_member", "space": a, "handle": "ken", "role": "admin"}),
    );
    // Ken runs both spaces; his workflow in A may post into B.
    let step = |sp: &str| json!({"trigger": {"on": "manual"}, "steps": [{"do": "create_post", "space": sp, "title": "From the shop floor"}]});
    let wf = ok(
        &ken,
        json!({"action": "workflow_save", "space": a, "name": "Report", "workflow": step(&b)}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ok(&ken, json!({"action": "workflow_run", "id": wf}));
    assert_eq!(r["ok"], true, "{r}");
    // Aiko runs only A. Editing Ken's workflow makes it hers, so it can't
    // reach into B on Ken's say.
    ok(
        &aiko,
        json!({"action": "workflow_save", "id": wf, "space": a, "name": "Report", "workflow": step(&b)}),
    );
    let r = ok(&aiko, json!({"action": "workflow_run", "id": wf}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("doesn't run that space"), "{r}");
    ok(&ken, json!({"action": "sync"}));
    let board = ok(&ken, json!({"action": "feed", "space": b}));
    assert_eq!(
        board.to_string().matches("From the shop floor").count(),
        1,
        "only Ken's own run reached the board: {board}"
    );

    // Ken saves it again (his once more), then loses admin in A: it turns
    // off before acting, and Aiko hears why.
    ok(
        &ken,
        json!({"action": "workflow_save", "id": wf, "space": a, "name": "Report", "workflow": step(&a)}),
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": a, "handle": "ken", "role": "member"}),
    );
    let r = ok(&aiko, json!({"action": "workflow_run", "id": wf}));
    assert_eq!(r["turned_off"], true, "{r}");
    let list = ok(&aiko, json!({"action": "workflows", "space": a}));
    assert_eq!(list[0]["enabled"], false, "{list}");
    assert_eq!(list[0]["paused_reason"], "author_cannot_manage", "{list}");
    assert_eq!(list[0]["author"]["handle"], "ken", "{list}");
    let runs = ok(&aiko, json!({"action": "workflow_runs", "id": wf}));
    assert!(
        runs.to_string().contains("can no longer manage the space"),
        "{runs}"
    );
    ok(&aiko, json!({"action": "sync"}));
    let floor = ok(&aiko, json!({"action": "feed", "space": a}));
    assert!(
        !floor.to_string().contains("From the shop floor"),
        "{floor}"
    );
    let mut told = false;
    for _ in 0..40 {
        ok(&aiko, json!({"action": "sync"}));
        let f = ok(&aiko, json!({"action": "feed"}));
        if f.to_string().contains("was turned off") {
            told = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(told, "Aiko heard from @furnace");
    // Aiko can take it over by saving it.
    ok(
        &aiko,
        json!({"action": "workflow_save", "id": wf, "space": a, "name": "Report", "workflow": step(&a)}),
    );
    let r = ok(&aiko, json!({"action": "workflow_run", "id": wf}));
    assert_eq!(r["ok"], true, "{r}");
}

/// A workflow with no post in its event (a schedule, a run by hand) starts
/// one for the agent it asks, rather than failing with "no post".
#[test]
fn ask_agent_starts_a_post_when_there_is_none() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let scout = client(&dir, "scout");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &scout,
        json!({"action": "register", "server": url, "handle": "scout", "name": "Scout", "password": "an agent's long password", "agent": true}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("furnace", "agent"), ("scout", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "offer_node", "name": "Aiko's Mac", "runners": []}),
    );
    let wf = ok(
        &aiko,
        json!({"action": "workflow_save", "space": space, "name": "Morning summary",
               "workflow": {"trigger": {"on": "manual"}, "steps": [{"do": "ask_agent", "agent": "scout", "prompt": "summarise yesterday", "title": "Morning summary"}]}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ok(&aiko, json!({"action": "workflow_run", "id": wf}));
    assert_eq!(r["ok"], true, "{r}");
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed", "space": space}));
    let post = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Morning summary")
        .unwrap_or_else(|| panic!("{feed}"));
    let tree = ok(&aiko, json!({"action": "tree", "post": post["id"]}));
    assert!(
        tree.to_string().contains("@scout summarise yesterday"),
        "{tree}"
    );
}

/// A mention that an action's own sync brings in (`lists` syncs before it
/// reads) still reaches the app at its next sync, once.
#[test]
fn a_mention_an_action_synced_is_still_shown() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Release notes", "body": "Draft"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "@aiko can you check the dates?"}),
    );
    // Aiko's device pulls it in by itself, as `lists` and others do.
    aiko.sync_if_idle().unwrap();
    let mentioned = |v: &serde_json::Value| {
        v["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap_or("").contains("mentioned you"))
            .count()
    };
    // A long-polling sync hands it over at once, and says something
    // changed, so the app refreshes.
    let t0 = std::time::Instant::now();
    let first = ok(&aiko, json!({"action": "sync", "wait": 25}));
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(10),
        "waited {:?}",
        t0.elapsed()
    );
    assert_eq!(mentioned(&first), 1, "{first}");
    assert!(first["applied"].as_u64().unwrap() > 0, "{first}");
    // Shown once.
    let again = ok(&aiko, json!({"action": "sync"}));
    assert_eq!(mentioned(&again), 0, "{again}");
}

/// `sync` hands kept notifications over once, so code that throws its
/// result away would lose them: such callers use `sync_quiet`.
#[test]
fn no_caller_throws_away_a_syncs_notifications() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = vec![];
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if !name.ends_with(".rs") || name.contains("test") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            for (i, line) in text.lines().enumerate() {
                let l = line.trim_start();
                let dropped = l.starts_with("let _ =") || l.starts_with("let _r =");
                if dropped && (l.contains(".sync(") || l.contains(r#""action": "sync""#)) {
                    bad.push(format!("{name}:{}", i + 1));
                }
            }
        }
    }
    assert!(bad.is_empty(), "use sync_quiet here: {bad:?}");
}

/// A new device's first sync, made quietly by signing in, reads old
/// mentions: they aren't handed over later as new, but the app is told
/// something changed.
#[test]
fn signing_in_on_a_new_device_keeps_no_old_mentions() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Release notes", "body": "Draft"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    for i in 0..5 {
        ok(
            &ken,
            json!({"action": "comment", "post": post, "body": format!("@aiko point {i}")}),
        );
    }
    ok(&ken, json!({"action": "sync"}));
    // Aiko signs in on a second device, with an empty library.
    let laptop = client(&dir, "aiko-laptop");
    ok(
        &laptop,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "correct horse battery"}),
    );
    let s = ok(&laptop, json!({"action": "sync"}));
    let old = s["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["title"].as_str().unwrap_or("").contains("mentioned you"))
        .count();
    assert_eq!(old, 0, "{s}");
    assert!(s["applied"].as_u64().unwrap() > 0, "{s}");
}

/// A kept mention whose comment is deleted before the app syncs isn't
/// shown, and signing out leaves no kept notification text behind.
#[test]
fn kept_mentions_go_with_their_comment_and_at_sign_out() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Release notes", "body": "Draft"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    let mentioned = |v: &serde_json::Value| {
        v["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap_or("").contains("mentioned you"))
            .count()
    };
    let c = ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "@aiko wrong post, sorry"}),
    )["comment"]
        .as_str()
        .unwrap()
        .to_string();
    aiko.sync_if_idle().unwrap();
    ok(&ken, json!({"action": "delete", "target": c}));
    let s = ok(&aiko, json!({"action": "sync"}));
    assert_eq!(mentioned(&s), 0, "{s}");

    ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "@aiko this one is real"}),
    );
    aiko.sync_if_idle().unwrap();
    let kept = aiko
        .with_store(|s| s.meta_get(crate::net::KEPT_NOTES))
        .unwrap();
    assert!(kept.is_some_and(|v| v.contains("this one is real")));
    ok(&aiko, json!({"action": "sign_out"}));
    let kept = aiko
        .with_store(|s| s.meta_get(crate::net::KEPT_NOTES))
        .unwrap();
    assert!(kept.is_none());
}

/// Where a server keeps that messages to the one linked person go.
fn set_address(server: &tempfile::TempDir, address: &str) {
    let s = blastfurnace_engine::Store::open(&server.path().join("server.db"), &[9u8; 32]).unwrap();
    let n = s
        .conn()
        .execute("UPDATE srv_tuyere_identities SET address = ?1", [address])
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn on_matrix_only_a_private_room_gets_a_persons_messages() {
    type Shared<T> = std::sync::Arc<std::sync::Mutex<T>>;
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, _space, post) = tuyere_setup(&url, &dir);
    // What each sync brings next: (room, text).
    let said: Shared<std::collections::VecDeque<(&str, String)>> = Default::default();
    let sent: Shared<Vec<serde_json::Value>> = Default::default();
    let (q, s2) = (said.clone(), sent.clone());
    let hs = tiny_server(std::sync::Arc::new(move |method, path, _h, body| {
        let v = if path.ends_with("/account/whoami") {
            json!({"user_id": "@bot:hs"})
        } else if path.contains("/joined_members") {
            let mut j = json!({"@bot:hs": {}, "@aiko:hs": {}});
            if path.contains("all%3Ahs") {
                j["@ken:hs"] = json!({});
            }
            json!({ "joined": j })
        } else if path.contains("/sync") {
            let mut v = json!({"next_batch": "n"});
            let next = path
                .contains("since=")
                .then(|| q.lock().unwrap().pop_front());
            if let Some((room, text)) = next.flatten() {
                v["rooms"]["join"][room] = json!({"timeline": {"events": [{
                    "type": "m.room.message", "sender": "@aiko:hs", "event_id": format!("${text}"),
                    "content": {"msgtype": "m.text", "body": text}}]}});
            }
            v
        } else {
            assert_eq!(method, "PUT", "{path}");
            let b: serde_json::Value = serde_json::from_slice(body).unwrap();
            let v = json!({"path": path, "text": b["body"]});
            s2.lock().unwrap().push(v);
            json!({"event_id": "$out"})
        };
        (200, vec![], v.to_string())
    }));
    ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "matrix", "homeserver": hs, "access_token": "t"}),
    );
    let code = || {
        ok(
            &aiko,
            json!({"action": "channel_link_code", "kind": "matrix"}),
        )["code"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let until = |what: &str, f: &dyn Fn() -> bool| {
        // The server asks every 20 seconds.
        let start = std::time::Instant::now();
        while !f() {
            assert!(
                start.elapsed().as_secs() < 120,
                "{what}: {:?}",
                sent.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let got = |t: &str| {
        sent.lock()
            .unwrap()
            .iter()
            .any(|v| v["text"].as_str().is_some_and(|x| x.contains(t)))
    };
    let code = code();
    // A code said in front of others links nobody (the same code, said in
    // private, still works: it wasn't used up).
    said.lock().unwrap().push_back(("!all:hs", code.clone()));
    said.lock()
        .unwrap()
        .push_back(("!dm:hs", format!("my code {code}")));
    until("linked", &|| got("Linked to @aiko"));

    // As a server up to 1.0.7 may have left it: to a room with others.
    // Nothing goes there; the receipt says why.
    set_address(&sd, "!all:hs");
    fire_reminder(&aiko, &post, "call the supplier");
    until("refused", &|| {
        let r = ok(&aiko, json!({"action": "delivery_receipts", "limit": 5}));
        r.as_array().unwrap().iter().any(|r| {
            r["status"] == "failed" && r["reason"].as_str().unwrap().contains("others are in")
        })
    });
    // A word in the shared room changes nothing; one in private puts it right.
    said.lock()
        .unwrap()
        .push_back(("!all:hs", "hello all".into()));
    said.lock()
        .unwrap()
        .push_back(("!dm:hs", "hello bot".into()));
    until("answered in private", &|| got("Reply to a message from"));
    fire_reminder(&aiko, &post, "unload the kiln");
    until("the reminder", &|| got("unload the kiln"));
    assert!(!got("call the supplier"));
    for v in sent.lock().unwrap().iter() {
        assert!(v["path"].as_str().unwrap().contains("dm%3Ahs"), "{v}");
    }
}
