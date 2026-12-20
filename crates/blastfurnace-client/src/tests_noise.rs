// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: Reduce noise (feature `noise`). Real server, real clients:
//! each level's effect on Needs you, agent reports, feed and activity
//! marks, push wake-ups and deliveries off the app (a stand-in email
//! relay), `until`, suggestions and their privacy, apply and undo, and the
//! digest of what was missed.

use super::tests::{client, ok, tiny_server, Handler};
use super::*;
use hmac::Mac;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn start() -> (String, blastfurnace_server::Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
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
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    let s2 = srv.clone();
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(s2, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), srv, dir)
}

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

fn id(v: &Value, k: &str) -> String {
    v[k].as_str()
        .unwrap_or_else(|| panic!("no {k} in {v}"))
        .to_string()
}

fn post(c: &Client, space: &str, title: &str) -> String {
    id(
        &ok(c, json!({"action": "post", "space": space, "title": title})),
        "post",
    )
}

fn comment(c: &Client, post: &str, body: &str) {
    ok(c, json!({"action": "comment", "post": post, "body": body}));
}

/// Needs you: post id → its reasons.
fn needs(c: &Client) -> Vec<(String, Vec<String>)> {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "lanes"}))["needs_you"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                id(&i["card"], "id"),
                i["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect()
}

fn reasons(n: &[(String, Vec<String>)], post: &str) -> Vec<String> {
    n.iter()
        .find(|(p, _)| p == post)
        .map(|(_, r)| r.clone())
        .unwrap_or_default()
}

fn reports(c: &Client) -> Vec<String> {
    ok(c, json!({"action": "lanes"}))["agent_reports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| id(&i["card"], "id"))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn feed_mark(c: &Client, space: &str, post: &str) -> Value {
    let f = ok(c, json!({"action": "feed", "space": space}));
    f.as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == post)
        .unwrap_or_else(|| panic!("{post} not in {f}"))["noise"]
        .clone()
}

#[test]
fn noise_levels_shape_needs_you_reports_and_feed() {
    let (url, _srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let builder = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&builder, &url, "builder", true);
    let space = id(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
        ),
        "space",
    );
    for (h, role) in [("ken", "member"), ("builder", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    let p1 = post(&aiko, &space, "Release plan");
    let p2 = post(&aiko, &space, "Glaze notes");
    let p3 = post(&aiko, &space, "Fix the login test");
    let p4 = post(&aiko, &space, "Tidy the docs");
    let p5 = post(&aiko, &space, "Deploy the site");
    let p6 = post(&aiko, &space, "Draft the notes");
    let p7 = post(&aiko, &space, "Sort the photos");
    for c in [&ken, &builder] {
        ok(c, json!({"action": "sync"}));
    }
    // A mention, a reply, a task, agent progress, two runs and a reaction.
    comment(&ken, &p1, "@aiko can you check the dates?");
    comment(&ken, &p2, "Looks right to me");
    ok(
        &ken,
        json!({"action": "task", "post": p2, "title": "Fire the test tiles", "owner": "aiko"}),
    );
    comment(&builder, &p2, "Step 1 of 3: reading the notes");
    comment(&builder, &p7, "Step 1 of 2: looking at the photos");
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "run", "run": "r_fail", "post": p3, "agent": "builder", "state": "queued"}),
    );
    ok(
        &aiko,
        json!({"action": "run", "run": "r_done", "post": p4, "agent": "builder", "state": "queued"}),
    );
    ok(&builder, json!({"action": "sync"}));
    let b_id = id(&ok(&builder, json!({"action": "status"}))["account"], "id");
    ok(
        &builder,
        json!({"action": "run", "run": "r_fail", "post": p3, "agent": b_id, "state": "failed"}),
    );
    ok(
        &builder,
        json!({"action": "run", "run": "r_done", "post": p4, "agent": b_id, "state": "done"}),
    );
    // One run waits for approval, one finished run for review.
    ok(
        &aiko,
        json!({"action": "run", "run": "r_ask", "post": p5, "agent": "builder", "state": "queued"}),
    );
    ok(
        &aiko,
        json!({"action": "run", "run": "r_review", "post": p6, "agent": "builder", "state": "queued"}),
    );
    ok(&builder, json!({"action": "sync"}));
    ok(
        &builder,
        json!({"action": "run", "run": "r_ask", "post": p5, "agent": b_id, "state": "needs_approval"}),
    );
    let result = id(
        &ok(
            &builder,
            json!({"action": "comment", "post": p6, "body": "Here is the draft"}),
        ),
        "comment",
    );
    ok(
        &builder,
        json!({"action": "run", "run": "r_review", "post": p6, "agent": b_id, "state": "done", "result_comment": result}),
    );
    ok(
        &ken,
        json!({"action": "react", "target": p1, "emoji": "👍"}),
    );

    // Level all (the default): everything, as before.
    let v = ok(&aiko, json!({"action": "noise_get"}));
    assert_eq!(v["level"], "all", "{v}");
    assert_eq!(v["effective"]["bots"], "all");
    let n = needs(&aiko);
    assert!(
        reasons(&n, &p1).iter().any(|r| r == "ken mentioned you"),
        "{n:?}"
    );
    let r2 = reasons(&n, &p2);
    assert!(r2.iter().any(|r| r == "ken gave you a task"), "{r2:?}");
    assert!(
        r2.iter().any(|r| r == "builder answered your post"),
        "{r2:?}"
    );
    let rep = reports(&aiko);
    assert!(rep.contains(&p3) && rep.contains(&p4), "{rep:?}");
    assert!(feed_mark(&aiko, &space, &p2).is_null());

    // Less: agent progress and reactions fold, results still show.
    let v = ok(&aiko, json!({"action": "noise_set", "level": "less"}));
    assert_eq!(v["effective"]["agents"], "results", "{v}");
    assert_eq!(v["effective"]["bots"], "digest");
    assert_eq!(v["effective"]["reactions"], false);
    let n = needs(&aiko);
    let r2 = reasons(&n, &p2);
    assert!(r2.iter().any(|r| r == "ken answered your post"), "{r2:?}");
    assert!(!r2.iter().any(|r| r.starts_with("builder")), "{r2:?}");
    let rep = reports(&aiko);
    assert!(rep.contains(&p3) && rep.contains(&p4), "{rep:?}");
    // p7 has nothing but agent progress; p2 needs her for Ken's sake, so
    // it isn't folded away.
    assert!(feed_mark(&aiko, &space, &p2).is_null());
    assert_eq!(
        feed_mark(&aiko, &space, &p7),
        json!({"fold": "agent_progress"})
    );
    let acts = ok(&aiko, json!({"action": "activity"}));
    let h = acts["happenings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"] == "reacted")
        .cloned()
        .unwrap_or_else(|| panic!("{acts}"));
    assert_eq!(h["noise"], json!({"fold": "reaction"}), "{h}");

    // Essential: the mention, the task, the approval, the review and the
    // failed run.
    ok(&aiko, json!({"action": "noise_set", "level": "essential"}));
    let mut essential = vec![p3.clone(), p6.clone()];
    essential.sort();
    let n = needs(&aiko);
    assert_eq!(
        reasons(&n, &p1),
        vec!["ken mentioned you".to_string()],
        "{n:?}"
    );
    assert_eq!(reasons(&n, &p2), vec!["ken gave you a task".to_string()]);
    assert_eq!(
        reasons(&n, &p5),
        vec!["builder needs your approval".to_string()]
    );
    assert_eq!(n.len(), 3, "{n:?}");
    // Their feed rows aren't hidden; the plain result's is.
    for p in [&p1, &p2, &p3, &p5, &p6] {
        assert!(feed_mark(&aiko, &space, p).is_null(), "{p}");
    }
    assert_eq!(reports(&aiko), essential.clone());
    assert_eq!(feed_mark(&aiko, &space, &p4), json!({"hide": true}));
    assert_eq!(ok(&aiko, json!({"action": "needs_you_count"})), json!(3));

    // The same on another device of Aiko's, from the server.
    let aiko2 = client(&dir, "aiko-phone");
    ok(
        &aiko2,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "password": "a long enough password"}),
    );
    ok(&aiko2, json!({"action": "personal"}));
    assert_eq!(reports(&aiko2), essential.clone());
    assert_eq!(needs(&aiko2).len(), 3);

    // Until: essential for a moment, then back to less, offline too.
    ok(&aiko, json!({"action": "noise_set", "level": "less"}));
    let until = blastfurnace_proto::now_ms() + 6_000;
    let v = ok(
        &aiko,
        json!({"action": "noise_set", "level": "essential", "until": until}),
    );
    assert_eq!(v["previous"]["level"], "less", "{v}");
    assert_eq!(reports(&aiko), essential.clone());
    std::thread::sleep(std::time::Duration::from_millis(6_200));
    // No sync: the library's copy of the setting knows when it ends.
    let rep = reports(&aiko);
    assert!(rep.contains(&p4), "{rep:?}");
    let v = ok(&aiko, json!({"action": "noise_get"}));
    assert_eq!(v["effective"]["level"], "less", "{v}");
    assert_eq!(v["expired"], true);

    // Changing one part of a timed level leaves it timed.
    let until = blastfurnace_proto::now_ms() + 600_000;
    ok(
        &aiko,
        json!({"action": "noise_set", "level": "essential", "until": until}),
    );
    let v = ok(
        &aiko,
        json!({"action": "noise_set", "threads_i_follow_only": true}),
    );
    assert_eq!(v["until"], until, "{v}");
    assert_eq!(v["previous"]["level"], "less", "{v}");

    // Bad input is refused.
    for bad in [
        json!({"action": "noise_set", "level": "silent"}),
        json!({"action": "noise_set", "bots": "sometimes"}),
        json!({"action": "noise_set", "until": 5}),
    ] {
        let out: Value = serde_json::from_str(&aiko.call_json(&bad.to_string())).unwrap();
        assert_eq!(out["ok"], false, "{bad} -> {out}");
    }
}

/// The email relay: what the server sends.
fn catcher() -> (String, Arc<Mutex<Vec<Value>>>) {
    let got: Arc<Mutex<Vec<Value>>> = Arc::default();
    let g = got.clone();
    let handler: Arc<Handler> = Arc::new(move |_m, _p, _h, body| {
        g.lock()
            .unwrap()
            .push(serde_json::from_slice(body).unwrap_or_default());
        (200, vec![], "{}".into())
    });
    (tiny_server(handler), got)
}

#[test]
fn noise_applies_to_push_and_email() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    let space = id(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Kiln", "kind": "closed"}),
        ),
        "space",
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "ken"}),
    );
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    let me = id(&ok(&aiko, json!({"action": "status"}))["account"], "id");
    let p = post(&aiko, &space, "Kiln schedule");
    ok(&ken, json!({"action": "sync"}));
    // Quiet hours off, so nothing waits.
    ok(
        &aiko,
        json!({"action": "bellows_me", "quiet_start": "00:00", "quiet_end": "00:00", "tz_offset": 0}),
    );

    // Push: Aiko's phone, registered with the hub (the test stands in for
    // the registration). Wake-ups go only when something gets through.
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO hub_push(device, account, platform, handle, at) VALUES ('d_phone', ?1, 'apns', 'h_phone', 0)",
            [&me],
        )?;
        Ok(())
    })
    .unwrap();
    let last = || {
        srv.with_store(|s| {
            Ok(s.conn()
                .query_row("SELECT max(seq) FROM events", [], |r| r.get::<_, i64>(0))?)
        })
        .unwrap()
    };
    let wakes = |after: i64| {
        srv.with_store(|s| blastfurnace_server::hub::wake_targets(s, after))
            .unwrap()
    };
    let before = last();
    comment(&ken, &p, "Kiln is warm");
    assert_eq!(
        wakes(before),
        vec![("d_phone".to_string(), "h_phone".to_string())]
    );
    ok(&aiko, json!({"action": "noise_set", "level": "less"}));
    let before = last();
    ok(&ken, json!({"action": "react", "target": p, "emoji": "🔥"}));
    assert!(wakes(before).is_empty(), "a reaction folds at less");
    ok(&aiko, json!({"action": "noise_set", "level": "essential"}));
    let before = last();
    comment(&ken, &p, "Cooling now");
    assert!(wakes(before).is_empty(), "a plain comment at essential");
    let before = last();
    comment(&ken, &p, "@aiko the kiln is done");
    assert_eq!(
        wakes(before).len(),
        1,
        "a direct mention wakes at essential"
    );
    let before = last();
    ok(
        &ken,
        json!({"action": "task", "post": p, "title": "Unload the kiln", "owner": "aiko"}),
    );
    assert_eq!(
        wakes(before).len(),
        1,
        "work given to you wakes at essential"
    );

    // Email: Aiko links her address on the email channel.
    let (relay, sent) = catcher();
    let chan = ok(
        &aiko,
        json!({"action": "set_channel_adapter", "kind": "email", "send_url": format!("{relay}/send"), "from": "furnace@mail.example.com"}),
    );
    let secret = id(&chan["show_once"], "inbound_secret");
    let code = id(
        &ok(
            &aiko,
            json!({"action": "channel_link_code", "kind": "email"}),
        ),
        "code",
    );
    let hook = chan["webhook_url"].as_str().unwrap();
    let hook = format!("{url}{}", &hook[hook.find("/v1/").unwrap()..]);
    let link =
        json!({"from": "Aiko <aiko@example.net>", "text": code, "message_id": "<l@example.net>"})
            .to_string();
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(link.as_bytes());
    let r = reqwest::blocking::Client::new()
        .post(&hook)
        .header("content-type", "application/json")
        .header(
            "x-blastfurnace-signature",
            format!("sha256={}", hex::encode(m.finalize().into_bytes())),
        )
        .body(link)
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    // The scan (here or the server's own loop) catches up with the mention
    // made before the link, which may or may not have gone out.
    blastfurnace_server::tuyeres::scan_mentions(&srv).unwrap();
    let queued = |purpose: &str| -> i64 {
        srv.with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT count(*) FROM srv_tuyere_outbox WHERE account = ?1 AND purpose = ?2",
                rusqlite::params![me, purpose],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };

    // At essential a direct mention still goes out by email...
    let before = queued("mention");
    comment(&ken, &p, "@aiko one more thing about the kiln");
    blastfurnace_server::tuyeres::scan_mentions(&srv).unwrap();
    assert_eq!(queued("mention"), before + 1);
    let mail = {
        let mut got = None;
        for _ in 0..80 {
            if let Some(v) = sent
                .lock()
                .unwrap()
                .iter()
                .find(|v| v["text"].as_str().unwrap_or("").contains("one more thing"))
            {
                got = Some(v.clone());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        got.unwrap_or_else(|| panic!("no mention mail: {:?}", sent.lock().unwrap()))
    };
    assert_eq!(mail["to"], "aiko@example.net");
    // ...a missed SLA and her own reminders too; a bot's nudge and a
    // digest stay in the app.
    let (sla, nudge, digest, reminder) = srv
        .with_store(|s| {
            use blastfurnace_proto::noise::Signal;
            let sla = blastfurnace_server::tuyeres::nudge_as(
                s,
                &me,
                "ng_1",
                "SLA missed",
                &space,
                Some(&p),
                None,
                false,
                Signal::SlaBreach,
            )?;
            let nudge = blastfurnace_server::tuyeres::nudge(
                s,
                &me,
                "ng_2",
                "This task went cold",
                &space,
                Some(&p),
                None,
                false,
            )?;
            let digest =
                blastfurnace_server::tuyeres::digest(s, &me, &space, &p, "Your digest", "…")?;
            let reminder = blastfurnace_server::tuyeres::nudge(
                s,
                &me,
                "ng_3",
                "Check the kiln",
                &space,
                Some(&p),
                None,
                true,
            )?;
            Ok((sla, nudge, digest, reminder))
        })
        .unwrap();
    assert_eq!((sla, nudge, digest, reminder), (1, 0, 0, 1));
    // At less a bot's nudge folds into the digest; the digest itself goes.
    ok(&aiko, json!({"action": "noise_set", "level": "less"}));
    let (nudge, digest) = srv
        .with_store(|s| {
            Ok((
                blastfurnace_server::tuyeres::nudge(
                    s,
                    &me,
                    "ng_4",
                    "This task went cold",
                    &space,
                    Some(&p),
                    None,
                    false,
                )?,
                blastfurnace_server::tuyeres::digest(s, &me, &space, &p, "Your digest", "…")?,
            ))
        })
        .unwrap();
    assert_eq!((nudge, digest), (0, 1));
    // Bots on: the nudge goes again.
    ok(&aiko, json!({"action": "noise_set", "bots": "all"}));
    let nudge = srv
        .with_store(|s| {
            blastfurnace_server::tuyeres::nudge(
                s,
                &me,
                "ng_5",
                "This task went cold",
                &space,
                Some(&p),
                None,
                false,
            )
        })
        .unwrap();
    assert_eq!(nudge, 1);
}

#[test]
fn noise_suggestions_apply_undo_digest_and_privacy() {
    let (url, srv, _sd) = start();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let builder = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&builder, &url, "builder", true);
    let mk = |name: &str| {
        let sp = id(
            &ok(
                &aiko,
                json!({"action": "create_space", "name": name, "kind": "closed"}),
            ),
            "space",
        );
        for (h, role) in [
            ("ken", "member"),
            ("builder", "agent"),
            ("furnace", "agent"),
        ] {
            ok(
                &aiko,
                json!({"action": "add_member", "space": sp, "handle": h, "role": role}),
            );
        }
        sp
    };
    let noisy = mk("Random");
    let core = mk("Core");
    let bots = mk("Bots");
    for c in [&ken, &builder] {
        ok(c, json!({"action": "sync"}));
    }
    // Ken chatters in Random; Aiko never opens it.
    for i in 0..6 {
        post(&ken, &noisy, &format!("Lunch idea {i}"));
    }
    // In Core, Aiko reads and answers.
    let c1 = post(&ken, &core, "Kiln firmware");
    let c2 = post(&ken, &core, "Glaze recipe");
    let c3 = post(&ken, &core, "Shelf layout");
    ok(&aiko, json!({"action": "sync"}));
    for p in [&c1, &c2, &c3] {
        ok(&aiko, json!({"action": "mark_read", "post": p}));
    }
    comment(&aiko, &c1, "Ship it");
    // A thread Aiko started that the agent keeps talking in.
    let busy = post(&aiko, &core, "Nightly build");
    ok(&builder, json!({"action": "sync"}));
    for i in 0..4 {
        comment(&builder, &busy, &format!("Build {i} passed"));
    }
    // A workflow that comments whenever it's run.
    let wf = id(
        &ok(
            &aiko,
            json!({"action": "workflow_save", "space": bots, "name": "Echo",
                   "workflow": {"trigger": {"on": "manual"}, "steps": [{"do": "comment", "body": "Echo"}]}}),
        ),
        "id",
    );
    let target = post(&aiko, &bots, "Echo chamber");
    for _ in 0..3 {
        ok(
            &aiko,
            json!({"action": "workflow_run", "id": wf, "post": target}),
        );
    }
    ok(&aiko, json!({"action": "sync"}));

    let sug = ok(&aiko, json!({"action": "noise_suggestions", "days": 14}));
    let list = sug.as_array().unwrap();
    let find = |t: &str| list.iter().find(|x| x["target"] == t).cloned();
    assert_eq!(list[0]["target"], noisy, "{sug}");
    assert_eq!(list[0]["kind"], "space");
    assert_eq!(list[0]["suggest"], "mute");
    assert_eq!(list[0]["opened"], 0);
    assert!(list[0]["volume"].as_i64().unwrap() >= 6, "{sug}");
    assert!(list[0]["reason"].as_str().unwrap().contains("in 14 days"));
    // Ranked: score goes down the list.
    let scores: Vec<f64> = list.iter().map(|x| x["score"].as_f64().unwrap()).collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    let b_id = id(&ok(&builder, json!({"action": "status"}))["account"], "id");
    let b = find(&b_id).unwrap_or_else(|| panic!("no builder in {sug}"));
    assert_eq!(
        (b["kind"].as_str(), b["suggest"].as_str()),
        (Some("agent"), Some("results_only"))
    );
    let w = find(&wf).unwrap_or_else(|| panic!("no workflow in {sug}"));
    assert_eq!(
        (w["kind"].as_str(), w["volume"].as_i64()),
        (Some("workflow"), Some(3))
    );
    let t = find(&busy).unwrap_or_else(|| panic!("no thread in {sug}"));
    assert_eq!(t["suggest"], "unfollow");
    // Core is read and answered: if it shows at all, below Random.
    if let Some(c) = find(&core) {
        assert!(c["opened"].as_i64().unwrap() >= 3, "{c}");
    }

    // Privacy: Ken's suggestions count only Ken's reads. Aiko read Core,
    // Ken didn't, and nothing lets Ken ask for Aiko's.
    let ks = ok(
        &ken,
        json!({"action": "noise_suggestions", "account": "aiko", "days": 14}),
    );
    for x in ks.as_array().unwrap() {
        assert_eq!(x["opened"], 0, "{x}");
    }

    // Apply four suggestions in one batch; undo puts all of it back.
    let rules_before = ok(&aiko, json!({"action": "noise_get"}))["rules"].clone();
    let followed = |c: &Client, p: &str| -> bool {
        ok(c, json!({"action": "sync"}));
        ok(c, json!({"action": "tree", "post": p}))["card"]["followed"] == true
    };
    assert!(followed(&aiko, &busy));
    let a = ok(
        &aiko,
        json!({"action": "noise_apply", "items": [
            {"target": noisy, "kind": "space", "action": "mute"},
            {"target": b_id, "kind": "agent", "action": "results_only"},
            {"target": busy, "kind": "post", "action": "unfollow"},
            {"target": wf, "kind": "workflow", "action": "mute"}]}),
    );
    let batch = id(&a, "id");
    assert_eq!(a["applied"].as_array().unwrap().len(), 4);
    let mutes = ok(&aiko, json!({"action": "mutes"}));
    assert!(
        mutes
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["target"] == noisy),
        "{mutes}"
    );
    let g = ok(&aiko, json!({"action": "noise_get"}));
    assert_eq!(g["rules"][&b_id], "results_only", "{g}");
    assert_eq!(g["rules"][&wf], "mute");
    assert!(!followed(&aiko, &busy));
    // Muted: Random's posts leave the lanes.
    let lanes = ok(&aiko, json!({"action": "lanes"}));
    assert!(
        !lanes["everything_else"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["space"] == noisy),
        "{lanes}"
    );
    // Wrong pairs are refused; nothing is half done.
    let out: Value = serde_json::from_str(
        &aiko.call_json(
            &json!({"action": "noise_apply", "items": [{"target": core, "kind": "space", "action": "results_only"}]})
                .to_string(),
        ),
    )
    .unwrap();
    assert_eq!(out["ok"], false, "{out}");
    // Ken can't undo Aiko's batch.
    let out: Value = serde_json::from_str(
        &ken.call_json(&json!({"action": "noise_undo", "id": batch}).to_string()),
    )
    .unwrap();
    assert_eq!(out["ok"], false, "{out}");

    let u = ok(&aiko, json!({"action": "noise_undo", "id": batch}));
    assert_eq!(u["undone"], 4);
    let mutes = ok(&aiko, json!({"action": "mutes"}));
    assert!(
        !mutes
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["target"] == noisy),
        "{mutes}"
    );
    assert_eq!(
        ok(&aiko, json!({"action": "noise_get"}))["rules"],
        rules_before
    );
    assert!(followed(&aiko, &busy));
    let out: Value = serde_json::from_str(
        &aiko.call_json(&json!({"action": "noise_undo", "id": batch}).to_string()),
    )
    .unwrap();
    assert_eq!(out["ok"], false, "undone once only: {out}");

    // The digest: what less folded today, by kind and by space.
    ok(&aiko, json!({"action": "noise_set", "level": "less"}));
    let since = blastfurnace_proto::now_ms() - 1;
    comment(&builder, &busy, "Build 5 passed");
    ok(
        &aiko,
        json!({"action": "workflow_run", "id": wf, "post": target}),
    );
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "react", "target": busy, "emoji": "🎉"}),
    );
    let d = ok(&aiko, json!({"action": "noise_digest", "since": since}));
    let count = |k: &str| {
        d["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["kind"] == k)
            .map(|g| g["count"].as_i64().unwrap())
            .unwrap_or(0)
    };
    assert_eq!(count("agent_progress"), 1, "{d}");
    assert_eq!(count("bot"), 1, "{d}");
    assert_eq!(count("reaction"), 1, "{d}");
    assert_eq!(d["total"], 3);
    let core_row = d["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["space"] == core)
        .cloned()
        .unwrap_or_else(|| panic!("{d}"));
    assert_eq!(core_row["count"], 2);
    assert_eq!(core_row["top"][0]["post"], busy);
    assert_eq!(core_row["top"][0]["count"], 2);
    // The same, as the daily digest's text.
    let me = id(&ok(&aiko, json!({"action": "status"}))["account"], "id");
    let text = srv
        .with_store(|s| blastfurnace_server::everyday::noise::digest_text(s, &me, since))
        .unwrap()
        .unwrap();
    assert!(text.contains("What you missed: 3 things"), "{text}");
    assert!(text.contains("Nightly build"), "{text}");

    // It goes out in the daily digest, and isn't counted as missed itself.
    ok(
        &aiko,
        json!({"action": "bellows_me", "digest_hour": 0, "quiet_start": "00:00", "quiet_end": "00:00", "tz_offset": 0}),
    );
    srv.with_store(|s| srv.send_digests(s, blastfurnace_proto::now_ms()))
        .unwrap();
    ok(&aiko, json!({"action": "sync"}));
    let feed = ok(&aiko, json!({"action": "feed"}));
    let sent = feed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            p["title"]
                .as_str()
                .unwrap()
                .starts_with("Your Bellows digest")
        })
        .unwrap_or_else(|| panic!("no digest in {feed}"));
    assert!(
        sent["preview"]
            .as_str()
            .unwrap()
            .contains("What you missed"),
        "{sent}"
    );
    let d = ok(&aiko, json!({"action": "noise_digest", "since": since}));
    assert_eq!(d["total"], 3, "{d}");
}
