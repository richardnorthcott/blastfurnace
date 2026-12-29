// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Hidden admins (feature `accounts.hidden`), end to end: what the team
//! sees, what other admins see, signing in, and coming back.

use crate::tests::{client, err, ok, start_server, start_server_on};
use crate::Client;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn register(c: &Client, url: &str, handle: &str, name: &str) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": name, "password": PW}),
    );
}

fn sign_in(url: &str, handle: &str) -> Value {
    json!({"action": "sign_in", "server": url, "handle": handle, "password": PW})
}

/// What a signed-in device reads from the server, as text.
fn read(c: &Client, path: &str) -> String {
    let sess = c.require_session().unwrap();
    c.get(&sess, path, std::time::Duration::from_secs(20))
        .unwrap()
        .to_string()
}

/// The names in a list of people or members.
fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let p = if p["person"].is_object() {
                &p["person"]
            } else {
                p
            };
            p["name"].as_str().unwrap().to_string()
        })
        .collect()
}

fn has(v: &Value, name: &str) -> bool {
    names(v).iter().any(|n| n == name)
}

struct Team {
    url: String,
    sd: tempfile::TempDir,
    dir: tempfile::TempDir,
    boss: Client,
    ken: Client,
    space: String,
    post: String,
}

/// Rikkado (the server's first account, so its admin) and Ken in one space
/// Rikkado made, with a post of Rikkado's.
fn team() -> Team {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (boss, ken) = (client(&dir, "boss"), client(&dir, "ken"));
    register(&boss, &url, "rikkado", "Rikkado Boss");
    register(&ken, &url, "ken", "Ken");
    let space = ok(
        &boss,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &boss,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    let post = ok(
        &boss,
        json!({"action": "post", "space": space, "title": "Plan", "body": "x"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&ken, json!({"action": "sync"}));
    Team {
        url,
        sd,
        dir,
        boss,
        ken,
        space,
        post,
    }
}

fn hide(c: &Client, on: bool) -> Value {
    ok(c, json!({"action": "account_hide", "on": on}))
}

#[test]
fn the_team_no_longer_sees_a_hidden_admin() {
    let t = team();
    let (boss, ken) = (&t.boss, &t.ken);
    let members = json!({"action": "members", "space": t.space});
    assert!(has(&ok(ken, members.clone()), "Rikkado Boss"));

    // Direct messages with the admin, one of them a group with its own name.
    register(&client(&t.dir, "mei"), &t.url, "mei", "Mei");
    ok(ken, json!({"action": "sync"}));
    ok(ken, json!({"action": "dm", "handles": ["rikkado"]}));
    ok(
        ken,
        json!({"action": "dm", "handles": ["rikkado", "mei"], "name": "Launch crew"}),
    );

    // What Ken wrote comes back once; after this there is no news.
    ok(ken, json!({"action": "sync"}));

    // Only server admins may.
    assert_eq!(
        ok(ken, json!({"action": "account_hidden"}))["can_hide"],
        false
    );
    let e = err(ken, json!({"action": "account_hide", "on": true}));
    assert!(e.to_string().contains("server admin"), "{e}");

    let v = hide(boss, true);
    assert_eq!(v["hidden"], true);
    assert_eq!(v["signs_in_as"], "rikkado");
    assert_eq!(v["shown_as"]["handle"], "server-admin");
    // Ken's app is told, though nothing was written.
    let r = ok(ken, json!({"action": "sync"}));
    assert_eq!(
        (&r["people_changed"], &r["applied"]),
        (&json!(true), &json!(0)),
        "{r}"
    );
    assert_eq!(ok(ken, json!({"action": "sync"}))["people_changed"], false);

    // Ken's device finds the admin in no list, and what the admin wrote is
    // a stand-in's.
    assert_eq!(names(&ok(ken, members.clone())), ["Ken"]);
    let people = ok(ken, json!({"action": "people"}));
    assert!(!has(&people, "Rikkado Boss") && !has(&people, "Server admin"));
    let tree = ok(ken, json!({"action": "tree", "post": t.post})).to_string();
    assert!(
        tree.contains("Server admin") && !tree.contains("ikkado"),
        "{tree}"
    );
    // Nor does the server give the name away on any of these.
    for path in [
        "/v1/directory".to_string(),
        "/v1/status".into(),
        "/v1/view/spaces".into(),
        "/v1/view/lanes".into(),
        "/v1/view/feed".into(),
        format!("/v1/view/post/{}", t.post),
        format!("/v1/view/space/{}/members", t.space),
        format!("/v1/spaces/{}/roles", t.space),
    ] {
        let r = read(ken, &path);
        assert!(!r.contains("ikkado"), "{path}: {r}");
    }
    assert!(!read(ken, "/v1/status").contains("server-admin"));

    // But Ken can tell that an admin is there without being listed.
    let v = ok(ken, json!({"action": "account_hidden", "space": t.space}));
    assert_eq!(
        (&v["unlisted_admins"], &v["unlisted_here"], &v["hidden"]),
        (&json!(1), &json!(1), &json!(false))
    );
    assert!(v.get("signs_in_as").is_none());

    // The name isn't free for someone else, nor is the stand-in's.
    for h in ["rikkado", "server-admin"] {
        let c = client(&t.dir, h);
        let e = err(
            &c,
            json!({"action": "register", "server": t.url, "handle": h, "name": "X", "password": PW}),
        );
        assert!(e.to_string().contains("taken"), "{e}");
    }

    // Direct messages from before say who they're with by the new name, also
    // on a device that reads them for the first time.
    let phone = client(&t.dir, "phone");
    ok(&phone, sign_in(&t.url, "ken"));
    ok(&phone, json!({"action": "sync"}));
    for c in [ken, &phone] {
        for action in ["spaces", "lanes", "activity"] {
            let v = ok(c, json!({"action": action})).to_string();
            assert!(!v.contains("ikkado"), "{action}: {v}");
        }
        let v = ok(c, json!({"action": "spaces"})).to_string();
        assert!(v.contains(r#""name":"Server admin""#), "{v}");
        assert!(v.contains("Launch crew"), "{v}");
    }
    let v = read(ken, "/v1/view/spaces");
    assert!(!v.contains("ikkado"), "{v}");

    // Shown again, everything is as it was, and an app that waits for news
    // hears it at once. (The phone's sign-in was news too.)
    ok(ken, json!({"action": "sync"}));
    let began = std::time::Instant::now();
    let r = std::thread::scope(|s| {
        let waits = s.spawn(|| ken.sync(20).unwrap());
        std::thread::sleep(std::time::Duration::from_secs(1));
        hide(boss, false);
        waits.join().unwrap()
    });
    assert_eq!(r["people_changed"], true, "{r}");
    let took = began.elapsed().as_secs();
    assert!((1..10).contains(&took), "it took {took} s");
    let v = ok(ken, json!({"action": "spaces"})).to_string();
    assert!(
        v.contains(r#""name":"Rikkado Boss""#) && !v.contains("Server admin"),
        "{v}"
    );
    assert!(has(&ok(ken, members), "Rikkado Boss"));
    assert_eq!(
        ok(ken, json!({"action": "account_hidden", "space": t.space}))["unlisted_here"],
        0
    );
    let e = err(
        &client(&t.dir, "again"),
        json!({"action": "register", "server": t.url, "handle": "server-admin", "name": "X", "password": PW}),
    );
    assert!(e.to_string().contains("taken"), "{e}");
}

#[test]
fn a_hidden_admin_can_be_reached_and_keeps_working() {
    let t = team();
    hide(&t.boss, true);
    ok(&t.ken, json!({"action": "sync"}));
    ok(&t.boss, json!({"action": "sync"}));
    // Mentioning the stand-in reaches the admin.
    ok(
        &t.ken,
        json!({"action": "comment", "post": t.post, "body": "@server-admin please look"}),
    );
    ok(&t.ken, json!({"action": "sync"}));
    let r = ok(&t.boss, json!({"action": "sync"}));
    assert!(
        r["notifications"].to_string().contains("Ken mentioned you"),
        "{r}"
    );
    // A direct message lists both, the admin under the stand-in's name.
    let dm = ok(&t.ken, json!({"action": "dm", "handles": ["server-admin"]}))["space"].clone();
    ok(&t.ken, json!({"action": "sync"}));
    let m = ok(&t.ken, json!({"action": "members", "space": dm}));
    assert!(has(&m, "Server admin") && has(&m, "Ken"), "{m}");
    assert_eq!(
        ok(&t.ken, json!({"action": "account_hidden", "space": dm}))["unlisted_here"],
        0
    );
    // The admin still goes by their own handle to themselves; to Ken it's nobody's.
    let task = json!({"action": "task", "space": t.space, "title": "Valves", "owner": "@rikkado"});
    ok(&t.boss, task.clone());
    err(&t.ken, task);
    let presence = json!({"action": "presence", "handles": ["rikkado"]});
    let v = ok(&t.boss, presence.clone());
    assert_eq!(v.as_array().map(Vec::len), Some(1), "{v}");
    let v = ok(&t.ken, presence);
    assert_eq!(v.as_array().map(Vec::len), Some(0), "{v}");
    // Writing while hidden goes out under the stand-in's name.
    ok(
        &t.boss,
        json!({"action": "comment", "post": t.post, "body": "Done"}),
    );
    ok(&t.boss, json!({"action": "sync"}));
    let r = ok(&t.ken, json!({"action": "sync"}));
    assert!(!r.to_string().contains("ikkado"), "{r}");
}

#[test]
fn a_hidden_admin_signs_in_with_their_own_handle() {
    let t = team();
    hide(&t.boss, true);
    // The stand-in's handle signs nobody in.
    err(&client(&t.dir, "guess"), sign_in(&t.url, "server-admin"));
    let phone = client(&t.dir, "phone");
    let v = ok(&phone, sign_in(&t.url, "rikkado"));
    assert_eq!(
        (&v["handle"], &v["name"]),
        (&json!("rikkado"), &json!("Rikkado Boss"))
    );
    // They see themselves in the lists, marked.
    let m = ok(&phone, json!({"action": "members", "space": t.space}));
    let me = m
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["person"]["name"] == "Rikkado Boss")
        .unwrap();
    assert_eq!(me["person"]["hidden"], true);
    // A password typed again, and changed, is still theirs.
    ok(&phone, json!({"action": "reauthenticate", "password": PW}));
    ok(
        &phone,
        json!({"action": "change_password", "old": PW, "new": "another good password"}),
    );
}

#[test]
fn other_admins_still_see_who_is_hidden_and_it_ends_with_the_role() {
    let t = team();
    let mei = client(&t.dir, "mei");
    register(&mei, &t.url, "mei", "Mei");
    let db = |sql: &str| {
        blastfurnace_engine::Store::open(&t.sd.path().join("server.db"), &[9u8; 32])
            .unwrap()
            .conn()
            .execute(sql, [])
            .unwrap()
    };
    db("UPDATE srv_accounts SET admin = 1 WHERE id = (SELECT id FROM accounts WHERE handle = 'mei')");
    hide(&t.boss, true);
    ok(&mei, json!({"action": "sync"}));
    let people = ok(&mei, json!({"action": "people"}));
    let p = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Rikkado Boss")
        .unwrap();
    assert_eq!(p["hidden"], true);
    // The audit log says it happened.
    assert!(read(&mei, "/v1/admin/audit").contains("account_hidden"));

    // Someone who is no admin any more isn't hidden after a restart.
    db("UPDATE srv_accounts SET admin = 0 WHERE id IN (SELECT account FROM srv_hidden_accounts)");
    let (url, _sd) = start_server_on(t.sd);
    let ken = client(&t.dir, "ken2");
    ok(&ken, sign_in(&url, "ken"));
    assert!(has(&ok(&ken, json!({"action": "people"})), "Rikkado Boss"));
}
