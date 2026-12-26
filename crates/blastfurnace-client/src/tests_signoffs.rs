// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sign-offs end to end: a real server and several people's devices.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

fn text(v: &Value) -> String {
    v.as_str().unwrap().to_string()
}

fn get(c: &Client, id: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "signoffs", "signoff": id}))[0].clone()
}

fn answer(c: &Client, id: &str, decision: &str) -> String {
    let digest = get(c, id)["digest"].clone();
    text(
        &ok(
            c,
            json!({"action": "signoff_answer", "signoff": id, "decision": decision, "digest": digest}),
        )["state"],
    )
}

#[test]
fn signoffs_end_to_end() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let people = ["aiko", "ken", "mai", "yuki"];
    let [aiko, ken, mai, yuki] = people.map(|h| {
        let c = client(&dir, h);
        ok(
            &c,
            json!({"action": "register", "server": url, "handle": h, "name": h,
                   "password": "a long enough password"}),
        );
        c
    });
    let space = text(
        &ok(
            &aiko,
            json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
        )["space"],
    );
    for (h, role) in [("ken", "reviewer"), ("mai", "member"), ("yuki", "member")] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": role}),
        );
    }
    for c in [&ken, &mai, &yuki] {
        ok(c, json!({"action": "sync"}));
    }
    ok(
        &aiko,
        json!({"action": "usergroup", "handle": "design", "name": "Design", "members": ["mai", "ken"]}),
    );
    let post = text(
        &ok(
            &yuki,
            json!({"action": "post", "space": space, "title": "Release 2", "body": "What's new"}),
        )["post"],
    );

    // Everyone in Design, and any one Artisan or Master Smith.
    let id = text(
        &ok(
            &yuki,
            json!({"action": "signoff_request", "post": post, "ask": "Ship it?", "due_in_days": 2, "rules": [
                {"group": "@design"}, {"label": "Lead", "roles": ["reviewer", "admin"], "need": "any"}]}),
        )["signoff"],
    );
    ok(&ken, json!({"action": "sync"}));
    let waiting = ok(&ken, json!({"action": "signoffs", "waiting": true}));
    assert_eq!(waiting[0]["id"], id.as_str());
    assert_eq!(
        waiting[0]["rules"][0]["people"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        waiting[0]["rules"][1]["people"].as_array().unwrap().len(),
        2
    );
    let lanes = ok(&ken, json!({"action": "lanes"}));
    assert_eq!(lanes["needs_you"][0]["card"]["id"], post.as_str());

    // Ken is in both; Mai completes it.
    assert_eq!(answer(&ken, &id, "approve"), "open");
    let read = get(&mai, &id)["digest"].clone();
    ok(
        &yuki,
        json!({"action": "edit_post", "post": post, "body": "What's really new"}),
    );
    let e = err(
        &mai,
        json!({"action": "signoff_answer", "signoff": id, "decision": "approve", "digest": read}),
    );
    assert!(e.to_string().contains("changed"), "{e}");
    assert_eq!(answer(&mai, &id, "approve"), "open");
    assert_eq!(answer(&ken, &id, "approve"), "approved");
    let done = get(&yuki, &id);
    assert_eq!(
        (&done["state"], &done["round"]),
        (&json!("approved"), &json!(2))
    );
    assert_eq!(done["history"][0]["answers"][0]["handle"], "ken");
    assert!(done["rules"][0]["people"][0]["event"]
        .as_str()
        .unwrap()
        .starts_with("e_"));

    // Saved rules: only an admin saves them.
    let rules = json!([{"everyone": true, "need": 2}]);
    let e = err(
        &yuki,
        json!({"action": "signoff_policy", "space": space, "name": "Small", "rules": rules}),
    );
    assert!(e.to_string().contains("only space admins"), "{e}");
    ok(&aiko, json!({"action": "sync"}));
    let pol = text(
        &ok(
            &aiko,
            json!({"action": "signoff_policy", "space": space, "name": "Small", "rules": rules, "due_days": 1}),
        )["policy"],
    );
    ok(&yuki, json!({"action": "sync"}));
    assert_eq!(
        ok(&yuki, json!({"action": "signoff_policies", "space": space}))[0]["name"],
        "Small"
    );
    let two = text(
        &ok(
            &yuki,
            json!({"action": "signoff_request", "post": post, "policy": pol}),
        )["signoff"],
    );
    let i = get(&aiko, &two);
    assert_eq!(
        (&i["policy_name"], &i["ask"]),
        (&json!("Small"), &json!("Release 2"))
    );
    assert_eq!(answer(&mai, &two, "reject"), "open");
    assert_eq!(answer(&ken, &two, "reject"), "rejected");
    // Someone who only reads can't call it off; whoever asked can.
    let e = err(
        &mai,
        json!({"action": "signoff_change", "signoff": two, "cancel": true}),
    );
    assert!(e.to_string().contains("only whoever asked"), "{e}");
    ok(
        &yuki,
        json!({"action": "signoff_change", "signoff": two, "cancel": true}),
    );
    assert_eq!(get(&mai, &two)["state"], "cancelled");

    // An agent working over MCP may ask, never answer.
    assert!(crate::capability::never("signoff_answer"));
    assert!(!crate::capability::never("signoff_request"));
}
