// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Automatic routing (feature `routing`) against a stand-in AI.

use crate::tests::{client, err, ok, start_server, tiny_server};
use crate::Client;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

/// Waits until the space has `n` routing decisions; the newest first.
fn decisions(aiko: &Client, space: &str, n: usize) -> Vec<Value> {
    for _ in 0..80 {
        let d = ok(aiko, json!({"action": "routing_decisions", "space": space}));
        let v = d.as_array().cloned().unwrap_or_default();
        if v.len() >= n {
            return v;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    panic!("fewer than {n} routing decisions");
}

#[test]
fn an_untagged_message_goes_to_one_agent_or_none() {
    // The stand-in: deploys are for @scout; anything "slow" takes longer
    // than routing waits; the rest, nobody.
    let ai = tiny_server(std::sync::Arc::new(move |_m, _p, _h, body| {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        let said = v["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let data: Value = serde_json::from_str(&said).unwrap_or_default();
        let msg = data["message"].as_str().unwrap_or("").to_lowercase();
        if msg.contains("slow") {
            std::thread::sleep(std::time::Duration::from_secs(9));
        }
        let answer = if msg.contains("deploy") {
            json!({"agent": "scout", "confidence": 0.9})
        } else if msg.contains("maybe") {
            json!({"agent": "scout", "confidence": 0.4})
        } else if msg.contains("root") {
            json!({"agent": "root", "confidence": 1.0})
        } else {
            json!({"agent": null, "confidence": 0.1})
        };
        (200, vec![], json!({"model": "small", "choices": [{"message": {"content": answer.to_string()}}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}).to_string())
    }));
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let scout = client(&dir, "scout");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    ok(
        &ken,
        json!({"action": "register", "server": url, "handle": "ken", "name": "Ken", "password": PW}),
    );
    ok(
        &scout,
        json!({"action": "register", "server": url, "handle": "scout", "name": "Scout the deployer", "password": "an agent's long password", "agent": true}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Ops", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [("furnace", "agent"), ("scout", "agent"), ("ken", "member")] {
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

    // Off by default; members see only the mode and can't change it.
    let st = ok(&aiko, json!({"action": "routing_settings", "space": space}));
    assert_eq!(st["mode"], "off");
    assert_eq!(st["threshold"], 0.6);
    assert_eq!(st["ready"], false, "no AI yet: {st}");
    assert!(st["notice"].as_str().unwrap().contains("AI provider"));
    ok(&ken, json!({"action": "sync"}));
    assert_eq!(
        ok(&ken, json!({"action": "routing_settings", "space": space})),
        json!({"mode": "off"})
    );
    err(
        &ken,
        json!({"action": "routing_set", "space": space, "mode": "auto"}),
    );
    err(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "loud"}),
    );
    err(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "auto", "threshold": 2.0}),
    );
    // No AI provider yet: turning it on is refused, saying why.
    let no = err(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "auto"}),
    );
    assert!(no.to_string().contains("AI provider"), "{no}");
    // Every agent in the space is listed, picked or not.
    ok(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "off", "agents": ["nobody"]}),
    );
    let st = ok(&aiko, json!({"action": "routing_settings", "space": space}));
    assert_eq!(
        st["candidates"],
        json!([{"handle": "scout", "name": "Scout the deployer", "picked": false}]),
        "{st}"
    );
    ok(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "off", "agents": []}),
    );

    // Off: nothing is decided.
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Please deploy the site"}),
    );
    ok(
        &aiko,
        json!({"action": "set_server_ai", "provider": "groq", "model": "small", "endpoint": format!("{ai}/openai/v1"), "key": "gsk_test"}),
    );
    let st = ok(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "auto"}),
    );
    assert_eq!(st["mode"], "auto");
    let st = ok(&aiko, json!({"action": "routing_settings", "space": space}));
    assert_eq!(st["ready"], true, "{st}");
    assert_eq!(
        st["candidates"][0]["handle"], "scout",
        "@furnace isn't a candidate: {st}"
    );

    // A person's untagged request: one run for @scout, on the message.
    let p = ok(
        &ken,
        json!({"action": "post", "space": space, "title": "Can someone deploy the docs?"}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    let d = decisions(&aiko, &space, 1);
    assert_eq!(
        d.len(),
        1,
        "the post made while off wasn't decided later: {d:?}"
    );
    assert_eq!(
        (
            d[0]["outcome"].as_str(),
            d[0]["agent"].as_str(),
            d[0]["post"].as_str()
        ),
        (Some("picked"), Some("scout"), Some(p.as_str()))
    );
    let run = d[0]["run"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "sync"}));
    let runs = ok(&aiko, json!({"action": "runs", "space": space}));
    let r = runs
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == run.as_str())
        .unwrap_or_else(|| panic!("{runs}"));
    assert!(
        matches!(r["state"].as_str(), Some("queued" | "running")),
        "{r}"
    );
    assert_eq!(r["routed"], true, "the runs list says it was routed: {r}");

    // Ken wrote the message, so he may stop the run routing started.
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "run_control", "run": run, "do": "stop"}),
    );

    // Below the threshold, nobody; a handle not in the list, nobody.
    ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "maybe also the blog"}),
    );
    let d = decisions(&aiko, &space, 2);
    assert_eq!(
        (d[0]["outcome"].as_str(), d[0]["run"].as_str()),
        (Some("none"), None),
        "{:?}",
        d[0]
    );
    ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "ask root"}),
    );
    let d = decisions(&aiko, &space, 3);
    assert_eq!(d[0]["outcome"], "none", "{:?}", d[0]);

    // Tagging someone, an agent's own message: not looked at.
    ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "@scout deploy it now"}),
    );
    ok(&scout, json!({"action": "sync"}));
    ok(
        &scout,
        json!({"action": "comment", "post": p, "body": "I will deploy"}),
    );
    // A slow AI: nobody, and nothing later.
    ok(
        &ken,
        json!({"action": "comment", "post": p, "body": "slow deploy please"}),
    );
    let d = decisions(&aiko, &space, 4);
    std::thread::sleep(std::time::Duration::from_secs(1));
    let d2 = ok(
        &aiko,
        json!({"action": "routing_decisions", "space": space}),
    );
    assert_eq!(
        d2.as_array().unwrap().len(),
        4,
        "mentions and agents aren't routed: {d2}"
    );
    assert_eq!(d[0]["outcome"], "timeout", "{:?}", d[0]);
    let runs = ok(&aiko, json!({"action": "runs", "space": space}));
    assert_eq!(
        runs.as_array()
            .unwrap()
            .iter()
            .filter(|x| x["summary"]
                .as_str()
                .is_some_and(|s| s.starts_with("Chosen automatically")))
            .count(),
        1,
        "{runs}"
    );

    // Off again: nothing.
    ok(
        &aiko,
        json!({"action": "routing_set", "space": space, "mode": "off"}),
    );
    ok(
        &ken,
        json!({"action": "post", "space": space, "title": "deploy again"}),
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(
        ok(
            &aiko,
            json!({"action": "routing_decisions", "space": space})
        )
        .as_array()
        .unwrap()
        .len(),
        4
    );
    err(&ken, json!({"action": "routing_decisions", "space": space}));
}
