// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Tools Down (feature `tools_down`), end to end: what stops, what goes on,
//! the notice and its new wording, a restart, and lifting it.

use crate::tests::{client, comment_bodies, err, http, ok, start_server, start_server_on};
use crate::Client;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW, "agent": agent}),
    );
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn state(c: &Client, run: &str) -> String {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "runs", "limit": 200}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .map(|r| r["state"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

fn refused(v: &Value) {
    assert!(v.to_string().contains("tools down"), "{v}");
}

fn notice(c: &Client) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tools_down", "cached": true}))
}

/// The direct messages from the server's account titled "Tools down".
fn told(c: &Client) -> Vec<(String, String)> {
    ok(c, json!({"action": "sync"}));
    let q = "SELECT id, body FROM posts WHERE title = 'Tools down' ORDER BY created_at";
    c.with_store(|s| {
        let v = s
            .conn()
            .prepare(q)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    })
    .unwrap()
}

struct Team {
    aiko: Client,
    ken: Client,
    scout: Client,
    space: String,
    post: String,
}

/// Aiko (server admin), Ken, and the agent Scout, in one space.
fn team(url: &str, dir: &tempfile::TempDir) -> Team {
    let (aiko, ken, scout) = (
        client(dir, "aiko"),
        client(dir, "ken"),
        client(dir, "scout"),
    );
    register(&aiko, url, "aiko", false);
    register(&ken, url, "ken", false);
    register(&scout, url, "scout", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("ken", "member"), ("scout", "agent"), ("furnace", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Work", "body": "x"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    for c in [&aiko, &ken, &scout] {
        ok(c, json!({"action": "sync"}));
    }
    ok(
        &scout,
        json!({"action": "offer_node", "name": "Build Mac", "runners": []}),
    );
    Team {
        aiko,
        ken,
        scout,
        space,
        post,
    }
}

impl Team {
    fn start(&self) -> String {
        ok(&self.ken, json!({"action": "sync"}));
        ok(
            &self.ken,
            json!({"action": "agent_start", "space": self.space, "post": self.post, "ask": "Look", "agents": ["scout"]}),
        )["runs"][0]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn set(&self, run: &str, state: &str) -> Value {
        json!({"action": "run", "run": run, "post": self.post, "agent": "scout", "state": state})
    }
}

#[test]
fn tools_down_stops_all_automated_work_and_people_go_on() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let (running, queued, held) = (t.start(), t.start(), t.start());
    ok(&t.scout, json!({"action": "sync"}));
    ok(&t.scout, t.set(&running, "running"));
    // Ken paused this one himself, before.
    ok(&t.ken, json!({"action": "sync"}));
    ok(
        &t.ken,
        json!({"action": "run_control", "run": held, "do": "pause"}),
    );
    let wf = ok(
        &t.aiko,
        json!({"action": "workflow_save", "space": t.space, "name": "Greet",
               "workflow": {"trigger": {"on": "post"}, "steps": [{"do": "comment", "body": "Hello from a workflow"}]}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_string();
    let token = ok(
        &t.aiko,
        json!({"action": "integration_token_create", "name": "n8n", "spaces": [t.space], "scopes": ["post", "read"]}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    // Time enough to schedule both and give the order on a busy machine.
    let soon = blastfurnace_proto::now_ms() + 30_000;
    for (c, title) in [(&t.scout, "From the agent"), (&t.ken, "From Ken")] {
        ok(
            c,
            json!({"action": "schedule", "space": t.space, "title": title, "at": soon}),
        );
    }

    // Only a server admin, and never an agent.
    for c in [&t.ken, &t.scout] {
        err(c, json!({"action": "tools_down_order", "message": "Stop"}));
    }
    assert_eq!(notice(&t.ken)["on"], false);
    let v = ok(&t.aiko, json!({"action": "tools_down_order"}));
    assert_eq!((&v["on"], &v["can_change"]), (&json!(true), &json!(true)));
    assert_eq!(v["paused_runs"], 2, "{v}");

    for r in [&running, &queued, &held] {
        assert_eq!(state(&t.scout, r), "paused");
    }
    // The agent can neither go on, finish, write, nor be started.
    refused(&err(&t.scout, t.set(&running, "running")));
    refused(&err(&t.scout, t.set(&running, "done")));
    refused(&err(
        &t.scout,
        json!({"action": "comment", "post": t.post, "body": "Still here"}),
    ));
    refused(&err(
        &t.ken,
        json!({"action": "agent_start", "space": t.space, "post": t.post, "ask": "More", "agents": ["scout"]}),
    ));
    refused(&err(
        &t.ken,
        json!({"action": "run_control", "run": running, "do": "resume"}),
    ));
    refused(&err(
        &t.aiko,
        json!({"action": "workflow_run", "id": wf, "post": t.post}),
    ));
    // An integration's token only reads.
    let r = http()
        .post(format!("{url}/v1/spaces/{}/posts", t.space))
        .bearer_auth(&token)
        .json(&json!({"title": "From n8n"}))
        .send()
        .unwrap();
    assert_eq!(r.status(), 503);
    assert!(r.headers().contains_key("retry-after"));

    // People go on, and no workflow answers them.
    let during = ok(
        &t.ken,
        json!({"action": "post", "space": t.space, "title": "By hand", "body": "y"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let feed = || {
        ok(&t.aiko, json!({"action": "sync"}));
        ok(&t.aiko, json!({"action": "feed"})).to_string()
    };
    wait_for("Ken's scheduled post", || feed().contains("From Ken"));
    assert!(!feed().contains("From the agent"));

    // Lifted: the two go on, the one Ken paused stays, and what happened
    // meanwhile starts nothing.
    let v = ok(&t.aiko, json!({"action": "tools_down_lift"}));
    assert_eq!((&v["on"], &v["resumed_runs"]), (&json!(false), &json!(2)));
    assert_eq!(state(&t.scout, &running), "queued");
    assert_eq!(state(&t.scout, &queued), "queued");
    assert_eq!(state(&t.scout, &held), "paused");
    ok(&t.scout, t.set(&running, "running"));
    wait_for("the agent's scheduled post", || {
        feed().contains("From the agent")
    });
    let after = ok(
        &t.ken,
        json!({"action": "post", "space": t.space, "title": "Afterwards", "body": "z"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let greeted = |p: &str| {
        ok(&t.aiko, json!({"action": "sync"}));
        comment_bodies(&t.aiko, p)
            .iter()
            .any(|b| b == "Hello from a workflow")
    };
    wait_for("the workflow", || greeted(&after));
    assert!(!greeted(&during));
}

#[test]
fn everyone_sees_the_notice_and_its_new_words() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    err(
        &t.aiko,
        json!({"action": "tools_down_notice", "message": "Too early"}),
    );
    ok(
        &t.aiko,
        json!({"action": "tools_down_order", "message": "A key leaked."}),
    );
    let n = notice(&t.ken);
    assert_eq!(
        (&n["on"], &n["message"], &n["by"]["handle"]),
        (&json!(true), &json!("A key leaked."), &json!("aiko")),
        "{n}"
    );
    wait_for("the message to Ken", || told(&t.ken).len() == 1);
    wait_for("the message to Aiko", || told(&t.aiko).len() == 1);
    let (id, body) = told(&t.ken).remove(0);
    assert!(body.starts_with("A key leaked."), "{body}");

    // Someone waiting for news hears the new words at once.
    err(
        &t.ken,
        json!({"action": "tools_down_notice", "message": "No"}),
    );
    std::thread::scope(|s| {
        let ken = &t.ken;
        let h = s.spawn(move || {
            let at = std::time::Instant::now();
            loop {
                let v = ok(ken, json!({"action": "sync", "wait": 20}));
                if v["tools_down_changed"] == true || at.elapsed().as_secs() > 15 {
                    return (v, at.elapsed());
                }
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(700));
        ok(
            &t.aiko,
            json!({"action": "tools_down_notice", "message": "Fixed by 15:00."}),
        );
        let (v, took) = h.join().unwrap();
        assert_eq!(v["tools_down_changed"], true, "{v}");
        assert!(took.as_secs() < 10, "{took:?}");
    });
    let n = notice(&t.ken);
    assert_eq!(n["message"], "Fixed by 15:00.");
    assert_eq!(n["edited_by"]["handle"], "aiko", "{n}");
    // The same message, reworded; not a second one.
    wait_for("the reworded message", || {
        let v = told(&t.ken);
        v.len() == 1 && v[0].0 == id && v[0].1.starts_with("Fixed by 15:00.")
    });
    err(
        &t.aiko,
        json!({"action": "tools_down_notice", "message": "x".repeat(2_001)}),
    );
    ok(&t.aiko, json!({"action": "tools_down_lift"}));
    assert_eq!(notice(&t.ken)["on"], false);
    wait_for("the end of it", || {
        ok(&t.ken, json!({"action": "sync"}));
        comment_bodies(&t.ken, &id)
            .iter()
            .any(|b| b.contains("is over"))
    });
}

#[test]
fn tools_stay_down_after_a_restart_until_a_person_lifts_them() {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let t = team(&url, &dir);
    let run = t.start();
    ok(
        &t.aiko,
        json!({"action": "tools_down_order", "message": "Stop."}),
    );

    // An agent that administers the server still isn't a person.
    blastfurnace_engine::Store::open(&sd.path().join("server.db"), &[9u8; 32])
        .unwrap()
        .conn()
        .execute(
            "UPDATE srv_accounts SET admin = 1 WHERE id = (SELECT id FROM accounts WHERE handle = 'scout')",
            [],
        )
        .unwrap();
    let (url2, _sd) = start_server_on(sd);
    let aiko2 = client(&dir, "aiko2");
    let scout2 = client(&dir, "scout2");
    for (c, h) in [(&aiko2, "aiko"), (&scout2, "scout")] {
        ok(
            c,
            json!({"action": "sign_in", "server": url2, "handle": h, "password": PW}),
        );
    }
    let n = notice(&aiko2);
    assert_eq!((&n["on"], &n["message"]), (&json!(true), &json!("Stop.")));
    assert_eq!(state(&scout2, &run), "paused");
    refused(&err(
        &scout2,
        json!({"action": "run", "run": run, "post": t.post, "agent": "scout", "state": "running"}),
    ));
    err(&scout2, json!({"action": "tools_down_lift"}));
    err(&t.ken, json!({"action": "tools_down_lift"}));
    assert_eq!(notice(&aiko2)["on"], true);

    // Lifted without going on: the run waits for someone to resume it.
    let v = ok(
        &aiko2,
        json!({"action": "tools_down_lift", "resume": false}),
    );
    assert_eq!(v["resumed_runs"], 0, "{v}");
    assert_eq!(state(&scout2, &run), "paused");
    ok(
        &aiko2,
        json!({"action": "run_control", "run": run, "do": "resume"}),
    );
    assert_eq!(state(&scout2, &run), "queued");
}
