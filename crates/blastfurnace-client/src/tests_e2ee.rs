// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End-to-end encrypted spaces (feature `e2ee`), end to end: real servers
//! on loopback ports, several people and devices.

use super::tests::{client, err, ok, start_server};
use super::*;
use blastfurnace_engine::LogEntry;
use serde_json::json;
use std::time::{Duration, Instant};

const SECRET: &str = "launch codes tango-foxtrot";

/// Every text value in every table of a server's database, decrypted with
/// its key: what the server could read.
pub(crate) fn server_text(dir: &std::path::Path) -> String {
    let s = blastfurnace_engine::Store::open(&dir.join("server.db"), &[9u8; 32]).unwrap();
    let tables: Vec<String> = s
        .conn()
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut out = String::new();
    for t in tables {
        let Ok(mut st) = s.conn().prepare(&format!("SELECT * FROM \"{t}\"")) else {
            continue;
        };
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            for i in 0..n {
                if let Ok(v) = r.get::<_, String>(i) {
                    out.push_str(&v);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Approves `new` in its account's device log from `trusted`, with a
/// recovery code (a password sign-in alone stays unapproved).
pub(crate) fn approve(trusted: &Client, new: &Client) {
    let code = ok(trusted, json!({"action": "device_recovery_code"}))["code"].clone();
    let t = ok(new, json!({"action": "device_recover", "code": code}));
    assert_eq!(t["state"], "ok", "{t}");
}

fn titles(c: &Client, space: &str) -> Vec<String> {
    let f = ok(c, json!({"action": "feed", "space": space, "limit": 100}));
    f.as_array()
        .unwrap()
        .iter()
        .map(|p| p["title"].as_str().unwrap_or("").to_string())
        .collect()
}

fn post_body(c: &Client, post: &str) -> String {
    c.with_store(|s| {
        Ok(s.conn()
            .query_row("SELECT body FROM posts WHERE id = ?1", [post], |r| r.get(0))?)
    })
    .unwrap()
}

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("timed out waiting for {what}");
}

fn sees(c: &Client, space: &str, title: &str) -> bool {
    let _ = c.sync(0);
    titles(c, space).iter().any(|t| t == title)
}

/// The host's log entry for a post's creation, as a replica would get it.
fn entry_of(url: &str, token: &str, space: &str, post: &str) -> LogEntry {
    let v: serde_json::Value = crate::tests::http()
        .get(format!("{url}/v1/spaces/{space}/events?since=0&limit=5000"))
        .bearer_auth(token)
        .send()
        .unwrap()
        .json()
        .unwrap();
    let entries: Vec<LogEntry> = serde_json::from_value(v["entries"].clone()).unwrap();
    entries
        .into_iter()
        .find(|e| matches!(&e.event.event.op, Op::PostCreate { post: p, .. } if p == post))
        .unwrap()
}

#[test]
fn encrypted_space_end_to_end() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let aiko2 = client(&dir, "aiko-ipad");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &aiko2,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "correct horse battery"}),
    );
    approve(&aiko, &aiko2);
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    // Both sides advertise the feature.
    let caps = ok(&aiko, json!({"action": "capabilities"}));
    assert!(caps["agreement"].to_string().contains("e2ee"), "{caps}");

    // An encrypted space; Ken joins it. Aiko's sync commits the group:
    // her iPad and Ken's device come in.
    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    );
    assert_eq!(sp["e2ee"], true);
    let space = sp["space"].as_str().unwrap().to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["e2ee"], true);
    assert_eq!(st["joined"], true);
    assert_eq!(st["devices"], 3, "{st}");
    assert_eq!(
        st["ciphersuite"],
        "MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519"
    );
    assert!(st["waiting"].as_array().unwrap().is_empty(), "{st}");

    // A post and a comment: every device reads them.
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Q3 plan", "body": SECRET}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    for c in [&aiko2, &ken] {
        ok(c, json!({"action": "sync"}));
        assert_eq!(titles(c, &space), vec!["Q3 plan"]);
        assert_eq!(post_body(c, &post), SECRET);
        let st = ok(c, json!({"action": "e2ee_status", "space": space}));
        assert_eq!(st["joined"], true, "{st}");
    }
    assert_eq!(post_body(&aiko, &post), SECRET);
    ok(
        &ken,
        json!({"action": "comment", "post": post, "body": "Agreed, tango it is"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let tree = ok(&aiko, json!({"action": "tree", "post": post}));
    assert_eq!(tree["comments"][0]["body"], "Agreed, tango it is");
    // Local search runs over the decrypted words.
    let hits = ok(&aiko2, json!({"action": "search", "query": "foxtrot"}));
    assert!(hits.to_string().contains(&post), "{hits}");

    // The server holds no words: titles, bodies and comments are sealed.
    let text = server_text(sd.path());
    assert!(!text.contains("tango"), "the server can read the space");
    assert!(!text.contains("Q3 plan"));
    assert!(text.contains("Board"), "space names stay visible");

    // The server can't be asked to read it, and its bot can't join.
    let e = err(
        &aiko,
        json!({"action": "ai_complete", "prompt": "summarise", "space": space}),
    );
    assert!(e.to_string().contains("end-to-end encrypted"), "{e}");
    let e = err(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea"}),
    );
    assert!(e.to_string().contains("end-to-end encrypted"), "{e}");
    let e = err(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    assert!(e.to_string().contains("end-to-end encrypted"), "{e}");
    // Words sent unsealed are refused by the host.
    let sess = aiko.require_session().unwrap();
    let plain = Event::new(
        &space,
        &sess.account,
        &sess.device,
        Op::PostCreate {
            post: blastfurnace_proto::new_id("p"),
            title: "Plain".into(),
            body: "words".into(),
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )
    .sign(&aiko.device_key().unwrap());
    let r = aiko
        .post(&sess, "/v1/events", &json!({"events": [plain]}))
        .unwrap();
    assert!(
        r["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("sealed"),
        "{r}"
    );

    // Keep a copy of Ken's MLS state as it is now: a removed device that
    // kept its keys must still not read what comes after.
    let ken_keys: Vec<(Vec<u8>, Vec<u8>)> = ken
        .with_store(|s| {
            let mut st = s.conn().prepare("SELECT k, v FROM mls_kv")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .unwrap();

    // Ken is removed. Aiko's next post first commits his device's removal.
    ok(
        &aiko,
        json!({"action": "remove_member", "space": space, "handle": "ken"}),
    );
    let after = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "After Ken", "body": "tango is off"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["devices"], 2, "{st}");
    assert!(st["pending_removals"].as_array().unwrap().is_empty());
    // Earlier words stay readable on the members' devices.
    assert_eq!(post_body(&aiko, &post), SECRET);
    ok(&aiko2, json!({"action": "sync"}));
    assert_eq!(post_body(&aiko2, &post), SECRET);
    assert_eq!(post_body(&aiko2, &after), "tango is off");
    // Ken's copy, with his old group, can't open the new post.
    let stolen = client(&dir, "ken-copy");
    stolen
        .with_store(|s| {
            for (k, v) in &ken_keys {
                s.conn().execute(
                    "INSERT INTO mls_kv(k, v) VALUES (?1, ?2)",
                    rusqlite::params![k, v],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let e = entry_of(&url, &sess.token, &space, &after);
    let crate::e2ee::Opened::Unreadable(opened) = stolen.e2ee_open(&e).unwrap() else {
        panic!("a removed device opened it");
    };
    match opened {
        Op::PostCreate { title, body, .. } => {
            assert_eq!(title, blastfurnace_proto::e2ee::UNREADABLE);
            assert_eq!(body, blastfurnace_proto::e2ee::UNREADABLE);
        }
        other => panic!("{other:?}"),
    }
    // And Ken's own device forgets the space.
    ok(&ken, json!({"action": "sync"}));
    assert!(err(&ken, json!({"action": "e2ee_status", "space": space}))
        .to_string()
        .contains("not found"));

    // A device added later reads from the point it joined.
    let aiko3 = client(&dir, "aiko-phone");
    ok(
        &aiko3,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "correct horse battery"}),
    );
    approve(&aiko, &aiko3);
    let st = ok(&aiko3, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["joined"], false);
    assert_eq!(
        post_body(&aiko3, &post),
        blastfurnace_proto::e2ee::UNREADABLE
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(&aiko3, json!({"action": "sync"}));
    let st = ok(&aiko3, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["joined"], true, "{st}");
    ok(
        &aiko2,
        json!({"action": "post", "space": space, "title": "Welcome, phone", "body": "hello"}),
    );
    wait("the phone reads the new post", || {
        sees(&aiko3, &space, "Welcome, phone")
    });
    // Status shows who can read.
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["devices"], 3, "{st}");
    let text = server_text(sd.path());
    assert!(!text.contains("tango"));
    assert!(!text.contains("Welcome, phone"));
}

#[test]
fn encrypted_space_shared_between_companies() {
    let (ua, sa) = start_server();
    let (ub, sb) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    ok(
        &aiko,
        json!({"action": "register", "server": ua, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": ub, "handle": "ken", "name": "Ken", "password": "another long password"}),
    );
    ok(
        &aiko,
        json!({"action": "federation_settings", "enabled": true, "domain": "alpha.test", "url": ua, "hosts": {"beta.test": ub}}),
    );
    ok(
        &ken,
        json!({"action": "federation_settings", "enabled": true, "domain": "beta.test", "url": ub, "hosts": {"alpha.test": ua}}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Joint board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Before the link", "body": "tango one"}),
    );
    let inv = ok(
        &aiko,
        json!({"action": "federation_invite", "space": space, "domain": "beta.test"}),
    );
    let link = inv["link"].as_str().unwrap().to_string();
    let reqs = ok(&ken, json!({"action": "federation_requests"}));
    assert_eq!(reqs["requests"][0]["rules"]["e2ee"], true, "{reqs}");
    ok(
        &ken,
        json!({"action": "federation_accept", "request": link}),
    );
    // Ken's server copies the (sealed) space; Aiko's device adds Ken's,
    // claiming its key package from Beta.
    wait("the copy at Beta", || {
        let _ = ken.sync(0);
        ken.with_store(|s| Ok(s.space_e2ee(&space)?.is_some()))
            .unwrap()
    });
    wait("Ken's device in the group", || {
        let _ = aiko.sync(0);
        let _ = ken.sync(0);
        ok(&ken, json!({"action": "e2ee_status", "space": space}))["joined"] == true
    });
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Shared plan", "body": "tango two"}),
    );
    wait("Ken reads Aiko's post", || {
        sees(&ken, &space, "Shared plan")
    });
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "From Beta", "body": "tango three"}),
    );
    wait("Aiko reads Ken's post", || sees(&aiko, &space, "From Beta"));
    // What Ken couldn't have read is marked, not shown.
    assert!(titles(&ken, &space).contains(&blastfurnace_proto::e2ee::UNREADABLE.to_string()));
    // Neither server holds the words.
    for d in [sa.path(), sb.path()] {
        let t = server_text(d);
        assert!(!t.contains("tango"));
        assert!(!t.contains("Shared plan"));
    }
    // Removing Beta takes Ken's device out of the group.
    ok(
        &aiko,
        json!({"action": "federation_disconnect", "link": link}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Alpha only", "body": "tango four"}),
    );
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["devices"], 1, "{st}");
    assert!(
        st["pending_removals"].as_array().unwrap().is_empty(),
        "{st}"
    );
}

fn last_warning(c: &Client) -> String {
    c.with_store(|s| s.meta_get("last_security_warning"))
        .unwrap()
        .unwrap_or_default()
}

/// A device that publishes a validly signed key package whose X-Wing init
/// key is too short (libcrux-kem 0.0.9 panicked decoding it,
/// RUSTSEC-2026-0331): the device adding it refuses it, and, with that
/// check off, the failure inside OpenMLS is caught, the key package
/// skipped and the group carries on.
#[test]
fn a_key_package_with_a_short_init_key_is_skipped() {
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
    ok(&ken, json!({"action": "sync"}));
    let hostile = |name: &str| {
        let c = client(&dir, name);
        ok(
            &c,
            json!({"action": "sign_in", "server": url, "handle": "ken", "password": "another long password"}),
        );
        approve(&ken, &c);
        // Signing in synced and stocked honest key packages; a full
        // upload of bad ones pushes those out (the server keeps the
        // newest 100).
        let bad = c.e2ee_short_key_package().unwrap();
        let sess = c.require_session().unwrap();
        c.put(
            &sess,
            "/v1/e2ee/key_packages",
            &json!({"packages": vec![bad.clone(); 100], "last_resort": bad}),
        )
        .unwrap();
        c
    };
    let _evil = hostile("ken-evil");

    let sp = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    );
    let space = sp["space"].as_str().unwrap().to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["devices"], 2, "Ken's honest device only: {st}");
    assert!(
        last_warning(&aiko).contains("malformed init key"),
        "{}",
        last_warning(&aiko)
    );
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "First", "body": SECRET}),
    );
    wait("Ken reads the first post", || sees(&ken, &space, "First"));

    // Without the length check the commit fails inside OpenMLS.
    let _evil2 = hostile("ken-evil-2");
    super::e2ee::SKIP_KEY_LENGTH_CHECK.with(|c| c.set(true));
    ok(&aiko, json!({"action": "sync"}));
    super::e2ee::SKIP_KEY_LENGTH_CHECK.with(|c| c.set(false));
    assert!(
        last_warning(&aiko).contains("was refused"),
        "{}",
        last_warning(&aiko)
    );
    let st = ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["devices"], 2, "{st}");
    // Nothing is poisoned: both keep sealing and opening.
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Second", "body": "still here"}),
    );
    wait("Ken reads the second post", || sees(&ken, &space, "Second"));
    let p = ok(
        &ken,
        json!({"action": "post", "space": space, "title": "From Ken", "body": "hello"}),
    );
    assert!(p["post"].is_string());
    wait("Aiko reads Ken's post", || sees(&aiko, &space, "From Ken"));
}

/// A panic inside an MLS call becomes an error and leaves the state usable.
#[test]
fn a_panic_inside_mls_is_an_error_not_a_poisoned_lock() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir, "solo");
    let r: anyhow::Result<()> = c.e2ee_with_mls_for_test(|| panic!("boom"));
    let e = r.unwrap_err();
    assert!(e.is::<super::e2ee::MlsPanic>(), "{e}");
    assert!(e.to_string().contains("boom"), "{e}");
    assert!(c.e2ee_with_mls_for_test(|| ()).is_ok());
    assert!(!c.mls.is_poisoned());
}

/// Whatever a commit or welcome brought into the group, nothing is sealed
/// while a leaf in it isn't a member's own device, still signed in.
#[test]
fn nothing_is_sealed_to_a_leaf_that_doesnt_check_out() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let status = || ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(status()["devices"], 2);
    assert_eq!(status()["held"], json!([]));

    let me = aiko.session().unwrap().unwrap();
    let plain = blastfurnace_proto::Event::new(
        &space,
        &me.account,
        &me.device,
        blastfurnace_proto::Op::PostCreate {
            post: "p_sealed".into(),
            title: "Plan".into(),
            body: SECRET.into(),
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )
    .sign(&aiko.device_key().unwrap());
    aiko.e2ee_seal(&plain).unwrap();

    let kens = ken.session().unwrap().unwrap();
    let sql = |q: &str, a: &[&str]| {
        aiko.with_store(|s| Ok(s.conn().execute(q, rusqlite::params_from_iter(a))?))
            .unwrap()
    };
    let key: String = aiko
        .with_store(|s| Ok(s.device(&kens.device)?.unwrap().public))
        .unwrap();
    let another = aiko.device_key().unwrap().public().to_b64();
    let held = |why: &str| {
        let e = aiko.e2ee_seal(&plain).unwrap_err().to_string();
        assert!(e.starts_with("e2ee_wait") && e.contains(why), "{e}");
        assert!(status()["held"].to_string().contains(why));
    };
    // Signed out.
    sql(
        "UPDATE devices SET revoked = 1 WHERE id = ?1",
        &[&kens.device],
    );
    held("was signed out");
    sql(
        "UPDATE devices SET revoked = 0 WHERE id = ?1",
        &[&kens.device],
    );
    // The leaf isn't that device's own, though it was found good before.
    sql(
        "UPDATE devices SET public = ?2 WHERE id = ?1",
        &[&kens.device, &another],
    );
    held("credential doesn't check out");
    sql(
        "UPDATE devices SET public = ?2 WHERE id = ?1",
        &[&kens.device, &key],
    );
    aiko.e2ee_seal(&plain).unwrap();
    // Not a member's any more.
    sql(
        "DELETE FROM members WHERE space = ?1 AND account = ?2",
        &[&space, &kens.account],
    );
    held("isn't a member's");
    // Not in the directory.
    sql("DELETE FROM devices WHERE id = ?1", &[&kens.device]);
    held("isn't in the directory");
}

/// Only devices their owner's device log approves go into encrypted
/// spaces (`devices.log`); a server that shows a log that isn't an
/// extension of the one pinned here holds sealing.
#[test]
fn only_devices_their_owners_approved_read_encrypted_spaces() {
    use blastfurnace_proto::devicelog::{Basis, Signed};
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    for (c, h) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
    }
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let status = || ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(status()["devices"], 2);

    // A password sign-in isn't approved: it stays out.
    let ken2 = client(&dir, "ken-laptop");
    ok(
        &ken2,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "correct horse battery"}),
    );
    let ken2_id = ken2.require_session().unwrap().device;
    ok(&ken2, json!({"action": "sync"}));
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["devices"], 2, "{}", status());
    let p = ok(&aiko, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["state"], "ok", "{p}");
    assert_eq!(p[0]["unapproved"], json!([ken2_id]), "{p}");
    ok(&ken2, json!({"action": "sync"}));
    let st = ok(&ken2, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(st["joined"], false, "{st}");

    // Approved with Ken's recovery code: it comes in.
    approve(&ken, &ken2);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["devices"], 3, "{}", status());
    wait("the laptop joins", || {
        let _ = ken2.sync(0);
        ok(&ken2, json!({"action": "e2ee_status", "space": space}))["joined"] == true
    });
    let p = ok(&aiko, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["unapproved"], json!([]), "{p}");

    // The server tampers with Ken's log.
    let me = aiko.session().unwrap().unwrap();
    let plain = blastfurnace_proto::Event::new(
        &space,
        &me.account,
        &me.device,
        blastfurnace_proto::Op::PostCreate {
            post: "p_sealed".into(),
            title: "Plan".into(),
            body: SECRET.into(),
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )
    .sign(&aiko.device_key().unwrap());
    aiko.e2ee_seal(&plain).unwrap();
    let kens = ken.require_session().unwrap();
    let host = blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32]).unwrap();
    let bump = || {
        let v: i64 = host
            .meta_get("directory_version")
            .unwrap()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        host.meta_set("directory_version", &(v + 1).to_string())
            .unwrap();
    };
    let (n, last): (i64, String) = host
        .conn()
        .query_row(
            "SELECT n, json FROM srv_device_logs WHERE account = ?1 ORDER BY n DESC LIMIT 1",
            [&kens.account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    // Shorter: the copy here is kept, with a note; nothing is held.
    host.conn()
        .execute(
            "DELETE FROM srv_device_logs WHERE account = ?1 AND n = ?2",
            rusqlite::params![kens.account, n],
        )
        .unwrap();
    bump();
    ok(&aiko, json!({"action": "sync"}));
    let p = ok(&aiko, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["state"], "ok", "{p}");
    assert!(
        p[0]["note"].as_str().unwrap().contains("this device has"),
        "{p}"
    );
    aiko.e2ee_seal(&plain).unwrap();
    // Another entry in its place, validly signed by Ken's own device: a
    // fork of the log here. Everything shared with Ken is held.
    let old: Signed = serde_json::from_str(&last).unwrap();
    let mut e = old.entry.clone();
    e.by = kens.device.clone();
    e.basis = Basis::Paired;
    e.ts += 1;
    let forged = e.sign(&ken.device_key().unwrap()).unwrap();
    host.conn()
        .execute(
            "INSERT INTO srv_device_logs(account, n, gen, head, json) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                kens.account,
                n,
                forged.entry.gen as i64,
                forged.entry.head().unwrap(),
                serde_json::to_string(&forged).unwrap()
            ],
        )
        .unwrap();
    bump();
    ok(&aiko, json!({"action": "sync"}));
    let p = ok(&aiko, json!({"action": "people_keys", "account": "ken"}));
    assert_eq!(p[0]["state"], "conflict", "{p}");
    let e = aiko.e2ee_seal(&plain).unwrap_err().to_string();
    assert!(
        e.starts_with("e2ee_wait") && e.contains("in conflict"),
        "{e}"
    );
    let e = err(
        &aiko,
        json!({"action": "keys_accept", "account": "ken", "head": p[0]["log"]["head"]}),
    );
    assert!(e.to_string().contains("conflict"), "{e}");
    assert!(
        last_warning(&aiko).contains("doesn't match"),
        "{}",
        last_warning(&aiko)
    );
}

/// High-security spaces (`e2ee.high_security`): turned on only when the
/// admin verified every member; then a device joins only when its owner's
/// log approves it and an admin vouched for that log.
#[test]
fn high_security_spaces_admit_only_vouched_members() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let [aiko, ken, mia, bo] = ["aiko", "ken", "mia", "bo"].map(|h| {
        let c = client(&dir, h);
        ok(
            &c,
            json!({"action": "register", "server": url, "handle": h, "name": h, "password": "correct horse battery"}),
        );
        c
    });
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for h in ["ken", "mia"] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h}),
        );
    }
    ok(&aiko, json!({"action": "sync"}));
    let status = || ok(&aiko, json!({"action": "e2ee_status", "space": space}));
    assert_eq!(status()["devices"], 3);

    // Not until Aiko has verified everyone.
    let r = ok(
        &aiko,
        json!({"action": "space_security", "space": space, "high_security": true}),
    );
    assert_eq!(r["ready"], false, "{r}");
    assert_eq!(r["missing"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(status()["high_security"], false);
    let verify = |who: &str| {
        let n = ok(&aiko, json!({"action": "verify_show", "account": who}))["number"].clone();
        ok(
            &aiko,
            json!({"action": "verify_confirm", "account": who, "number": n}),
        );
    };
    verify("ken");
    verify("mia");
    let r = ok(
        &aiko,
        json!({"action": "space_security", "space": space, "high_security": true}),
    );
    assert_eq!(r["high_security"], true, "{r}");
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["high_security"], true);
    assert_eq!(status()["devices"], 3, "{}", status());
    ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Merger", "body": SECRET}),
    );
    wait("Ken reads it", || sees(&ken, &space, "Merger"));

    // Ken's laptop, approved in his log, comes in: he was vouched for.
    let ken2 = client(&dir, "ken-laptop");
    ok(
        &ken2,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "correct horse battery"}),
    );
    approve(&ken, &ken2);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["devices"], 4, "{}", status());

    // Bo joins the space, but nobody vouched for him: he stays out.
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "bo"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["devices"], 4, "{}", status());
    let e = err(
        &aiko,
        json!({"action": "member_verify", "space": space, "account": "bo"}),
    );
    assert!(e.to_string().contains("verify them first"), "{e}");
    verify("bo");
    ok(
        &aiko,
        json!({"action": "member_verify", "space": space, "account": "bo"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(status()["devices"], 5, "{}", status());
    wait("Bo joins", || {
        let _ = bo.sync(0);
        ok(&bo, json!({"action": "e2ee_status", "space": space}))["joined"] == true
    });

    // A vouch this device doesn't have (as if the host made one up, or
    // dropped one): sealing waits.
    let mias = mia.require_session().unwrap();
    aiko.with_store(|s| {
        Ok(s.conn().execute(
            "DELETE FROM member_keys WHERE space = ?1 AND account = ?2",
            [&space, &mias.account],
        )?)
    })
    .unwrap();
    let me = aiko.require_session().unwrap();
    let plain = blastfurnace_proto::Event::new(
        &space,
        &me.account,
        &me.device,
        blastfurnace_proto::Op::PostCreate {
            post: "p_hs".into(),
            title: "Plan".into(),
            body: SECRET.into(),
            post_type: Default::default(),
            no_bump: false,
            card: None,
        },
    )
    .sign(&aiko.device_key().unwrap());
    let e = aiko.e2ee_seal(&plain).unwrap_err().to_string();
    assert!(e.starts_with("e2ee_wait") && e.contains("vouched"), "{e}");
    // Only a space admin vouches.
    let n = ok(&ken, json!({"action": "verify_show", "account": "bo"}))["number"].clone();
    ok(
        &ken,
        json!({"action": "verify_confirm", "account": "bo", "number": n}),
    );
    let e = err(
        &ken,
        json!({"action": "member_verify", "space": space, "account": "bo"}),
    );
    assert!(e.to_string().contains("admins"), "{e}");
}
