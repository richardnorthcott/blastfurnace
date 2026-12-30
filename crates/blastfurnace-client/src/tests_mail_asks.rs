// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Asking a person's mail app for an email (feature `mail.asks`) end to
//! end: people and an agent on one side, a mail app's token on the other.

use crate::integrations_tests::token_for;
use crate::local_paths_tests::connector_token;
use crate::tests::{client, err, ok, start_server};
use crate::tests_acp::{register, start};
use crate::Client;
use serde_json::{json, Value};

const PW: &str = "a long enough password";

struct World {
    url: String,
    _sd: tempfile::TempDir,
    _dir: tempfile::TempDir,
    aiko: Client,
    ken: Client,
    builder: Client,
    space: String,
    post: String,
    http: reqwest::blocking::Client,
}

fn world() -> World {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, ken, builder) = (
        client(&dir, "aiko"),
        client(&dir, "ken"),
        client(&dir, "builder"),
    );
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&builder, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Studio", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("ken", "member"), ("builder", "agent")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    let post = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Kiln delivery"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));
    for c in [&ken, &builder] {
        ok(c, json!({"action": "sync"}));
    }
    World {
        url,
        _sd: sd,
        _dir: dir,
        aiko,
        ken,
        builder,
        space,
        post,
        http: reqwest::blocking::Client::new(),
    }
}

impl World {
    fn inbox(&self, tok: &str, by: &str) -> (u16, Value) {
        let r = self
            .http
            .get(format!("{}/v1/integration/mail?by={by}", self.url))
            .bearer_auth(tok)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap())
    }

    fn report(&self, tok: &str, id: &str, b: Value) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/v1/integration/mail/{id}", self.url))
            .bearer_auth(tok)
            .json(&b)
            .send()
            .unwrap();
        (r.status().as_u16(), r.json().unwrap())
    }

    fn of(&self, c: &Client, id: &str) -> Value {
        ok(c, json!({"action": "mail_asks", "post": self.post}))
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id)
            .cloned()
            .unwrap_or_default()
    }
}

#[test]
fn a_person_asks_and_sees_what_became_of_it() {
    let w = world();
    let (tok, _) = token_for(&w.aiko, &[&w.space], &["mail"]);
    let at = blastfurnace_proto::now_ms() + 3_600_000;
    let ask = json!({"action": "mail_ask", "id": format!("ma_{}", "a1".repeat(12)), "post": w.post,
        "to": "\"Mori Kilns\" <sales@mori.example.com>", "bcc": ["boss@example.com"],
        "subject": "Delivery\r\nBcc: x@example.com", "body": "When does it come?", "send_at": at});
    let a = ok(&w.aiko, ask.clone());
    assert_eq!(a["state"], "waiting", "{a}");
    assert_eq!(a["send"], true);
    assert_eq!(a["by_agent"], false);
    assert_eq!(a["subject"], "Delivery Bcc: x@example.com", "one line");
    assert_eq!(
        a["mail"]["to"],
        json!(["Mori Kilns <sales@mori.example.com>"])
    );
    // A retry asks once; someone else can't use the same id.
    assert_eq!(ok(&w.aiko, ask.clone())["id"], a["id"]);
    err(&w.ken, ask);
    let id = a["id"].as_str().unwrap();

    // Ken sees that there is one, and no address or text.
    let k = w.of(&w.ken, id);
    assert_eq!(k["state"], "waiting");
    assert_eq!(k["yours"], false);
    for hidden in ["mori.example.com", "boss@", "When does it"] {
        assert!(!k.to_string().contains(hidden), "{k}");
    }
    assert_eq!(ok(&w.ken, json!({"action": "mail_asks"})), json!([]));
    err(&w.ken, json!({"action": "mail_ask_withdraw", "id": id}));

    // The mail app of Aiko's fetches it. Ken's app has nothing.
    let (st, v) = w.inbox(&tok, "Mini");
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["asks"][0]["id"], id);
    assert_eq!(v["asks"][0]["taken"], "no");
    assert_eq!(v["asks"][0]["post_title"], "Kiln delivery");
    assert_eq!(v["asks"][0]["space_name"], "Studio");
    assert_eq!(v["asks"][0]["mail"]["bcc"], json!(["boss@example.com"]));
    let (kens, _) = token_for(&w.ken, &[&w.space], &["mail"]);
    assert_eq!(w.inbox(&kens, "x").1["asks"], json!([]));
    assert_eq!(w.report(&kens, id, json!({"state": "sent"})).0, 404);
    let (post_only, _) = token_for(&w.aiko, &[&w.space], &["post"]);
    assert_eq!(w.inbox(&post_only, "x").0, 403);
    assert_eq!(w.report(&post_only, id, json!({"state": "sent"})).0, 403);

    // One Mac takes it; the other may only take over a draft, on purpose.
    let (st, v) = w.report(&tok, id, json!({"state": "draft", "by": "Mini"}));
    assert_eq!((st, &v["app"]), (200, &json!("Mini")), "{v}");
    assert_eq!(w.inbox(&tok, "Air").1["asks"][0]["taken"], "elsewhere");
    let sched =
        |by: &str, take: bool| json!({"state": "scheduled", "at": at, "by": by, "take": take});
    assert_eq!(w.report(&tok, id, sched("Air", false)).0, 400);
    assert_eq!(w.report(&tok, id, sched("Air", true)).0, 200);
    assert_eq!(
        w.report(&tok, id, sched("Mini", true)).0,
        400,
        "scheduled there, it would go out twice"
    );
    assert_eq!(
        w.report(&tok, id, json!({"state": "scheduled", "by": "Air"}))
            .0,
        400
    );
    let s = w.of(&w.aiko, id);
    assert_eq!(
        (&s["state"], &s["due_at"]),
        (&json!("scheduled"), &json!(at))
    );

    // Withdrawn while scheduled: the app that has it hears of it, and still
    // says so if it had already left.
    assert_eq!(
        ok(&w.aiko, json!({"action": "mail_ask_withdraw", "id": id}))["state"],
        "withdrawn"
    );
    assert_eq!(w.inbox(&tok, "Air").1["asks"][0]["state"], "withdrawn");
    assert_eq!(w.inbox(&tok, "Mini").1["asks"], json!([]));
    assert_eq!(
        w.report(&tok, id, json!({"state": "draft", "by": "Air"})).0,
        400
    );
    assert_eq!(
        w.report(&tok, id, json!({"state": "sent", "by": "Air"})).0,
        200
    );
    assert_eq!(w.of(&w.ken, id)["state"], "sent");
    err(&w.aiko, json!({"action": "mail_ask_withdraw", "id": id}));

    // What can't be asked.
    for bad in [
        json!({"to": "nobody"}),
        json!({"to": ["a@example.com\nBcc: b@example.com"], "subject": "x"}),
        json!({"send": true, "subject": "x"}),
        json!({"to": "a@example.com"}),
        json!({"to": "a@example.com", "subject": "x", "send_at": 5}),
        json!({"to": vec!["a@example.com"; 51], "subject": "x"}),
        json!({"subject": "x", "in_reply_to": "a b"}),
    ] {
        let mut r = bad.clone();
        r["action"] = json!("mail_ask");
        r["post"] = json!(w.post);
        let e = err(&w.aiko, r);
        assert!(
            e["error"].as_str().unwrap().contains("invalid"),
            "{bad} {e}"
        );
    }
}

#[test]
fn an_agent_asks_the_person_its_run_works_for() {
    let w = world();
    ok(
        &w.builder,
        json!({"action": "offer_node", "name": "Build Mac", "runners": []}),
    );
    ok(&w.aiko, json!({"action": "sync"}));
    let run = start(&w.aiko, &w.space, "Write to the kiln maker");
    let row = {
        ok(&w.aiko, json!({"action": "sync"}));
        ok(&w.aiko, json!({"action": "runs", "limit": 20}))
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == run.as_str())
            .cloned()
            .unwrap()
    };
    let post = row["post"].as_str().unwrap().to_string();
    ok(&w.builder, json!({"action": "sync"}));
    let ask = json!({"action": "mail_ask", "post": post, "run": run, "to": ["sales@mori.example.com"],
        "subject": "Delivery", "body": "When?", "send": true});
    // Not before the run is under way, not without a run, not by others.
    err(&w.builder, ask.clone());
    ok(
        &w.builder,
        json!({"action": "run", "run": run, "post": post, "agent": row["agent"]["id"], "state": "running"}),
    );
    ok(&w.builder, json!({"action": "sync"}));
    let mut plain = ask.clone();
    plain.as_object_mut().unwrap().remove("run");
    err(&w.builder, plain);
    let e = err(&w.ken, ask.clone());
    assert!(
        e["error"].as_str().unwrap().contains("only the agent"),
        "{e}"
    );

    let a = ok(&w.builder, ask);
    assert_eq!(a["by_agent"], true, "{a}");
    assert_eq!(a["yours"], false);
    assert_eq!(a["person"]["handle"], "aiko");
    let id = a["id"].as_str().unwrap();
    // Aiko is told, with nothing of the text.
    let nudges = ok(&w.aiko, json!({"action": "bellows"})).to_string();
    assert!(nudges.contains("wants you to send an email"), "{nudges}");
    assert!(!nudges.contains("mori.example.com"), "{nudges}");

    let (tok, _) = token_for(&w.aiko, &[&w.space], &["mail"]);
    assert_eq!(w.inbox(&tok, "Mini").1["asks"][0]["by_agent"], true);
    let (st, _) = w.report(
        &tok,
        id,
        json!({"state": "declined", "by": "Mini", "note": "Too early"}),
    );
    assert_eq!(st, 200);
    let seen = ok(&w.builder, json!({"action": "mail_asks"}));
    assert_eq!(seen[0]["state"], "declined");
    assert_eq!(seen[0]["note"], "Too early");
    assert_eq!(
        w.report(&tok, id, json!({"state": "sent", "by": "Mini"})).0,
        400
    );
}

#[test]
fn a_connector_needs_the_persons_leave() {
    let w = world();
    let tok = connector_token(&w.url, "aiko", PW);
    let (st, v) = w.inbox(&tok, "Mini");
    assert_eq!(st, 403, "{v}");
    let list = ok(&w.aiko, json!({"action": "connectors"}));
    let id = list[0]["id"].as_str().unwrap();
    ok(
        &w.aiko,
        json!({"action": "connector_grants", "connector": id, "grants": ["outside"]}),
    );
    assert_eq!(w.inbox(&tok, "Mini").0, 200);

    // An AI using her sign-in: the person is told that an AI wrote it.
    let r: Value = w
        .http
        .post(format!("{}/mcp", w.url))
        .bearer_auth(&tok)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "mail_ask", "arguments": {"post": w.post, "to": ["a@example.com"], "subject": "Hello"}}}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(r["result"]["isError"], false, "{r}");
    let (_, v) = w.inbox(&tok, "Mini");
    assert_eq!(v["asks"][0]["by_agent"], true, "{v}");
    assert_eq!(v["asks"][0]["via"]["name"], "Claude", "{v}");
}
