// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Lending AI end to end (feature `ai.lend`): a real server, a lender with
//! a worker device (a stand-in doing what `blastfurnace worker` does), and
//! borrowers.

use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};

fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

/// The error's code and text, as "code: text".
fn msg(v: &Value) -> String {
    format!(
        "{}: {}",
        v["code"].as_str().unwrap_or(""),
        v["error"].as_str().unwrap_or("")
    )
}

/// What the worker stand-in sees for a run on its node, if anything.
fn on_node(node: &Client, run: &str) -> Option<String> {
    ok(node, json!({"action": "sync"}));
    ok(node, json!({"action": "node_runs"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .map(|r| r["state"].as_str().unwrap().to_string())
}

/// The worker stand-in takes a run the way `blastfurnace worker` does: it
/// asks first, works, replies (with the attribution), and reports.
fn work(node: &Client, run: &str, answer: &str) -> Value {
    assert_eq!(on_node(node, run).as_deref(), Some("queued"));
    let gate = ok(node, json!({"action": "ai_borrow_check", "run": run}));
    assert_eq!(gate["allowed"], true, "{gate}");
    let r = ok(node, json!({"action": "node_runs"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .unwrap();
    ok(
        node,
        json!({"action": "run", "run": run, "post": r["post"], "agent": r["agent"]["id"], "state": "running"}),
    );
    let body = format!("_{}_\n\n{answer}", gate["attribution"].as_str().unwrap());
    let c = ok(
        node,
        json!({"action": "comment", "post": r["post"], "parent": r["request_comment"], "body": body}),
    );
    ok(
        node,
        json!({"action": "run", "run": run, "post": r["post"], "agent": r["agent"]["id"], "state": "done",
               "result_comment": c["comment"]}),
    );
    ok(
        node,
        json!({"action": "ai_borrow_done", "run": run, "ok": true, "cost_usd": 0.25}),
    );
    gate
}

fn floor_run(c: &Client, run: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "runs", "limit": 200}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn lending_ai_end_to_end() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mai = client(&dir, "mai");
    let nora = client(&dir, "nora");
    let gus = client(&dir, "gus");
    let bot = client(&dir, "helper");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&mai, &url, "mai", false);
    register(&nora, &url, "nora", false);
    register(&gus, &url, "gus", false);
    register(&bot, &url, "helper", true);
    // Ken's Mac, where Claude Code is signed in: his second device.
    let mac = client(&dir, "ken-mac");
    ok(
        &mac,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "a long enough password"}),
    );

    let team = ok(
        &aiko,
        json!({"action": "create_space", "name": "Team", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for (h, role) in [
        ("ken", "member"),
        ("mai", "member"),
        ("nora", "member"),
        ("gus", "guest"),
        ("helper", "agent"),
    ] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": team, "handle": h, "role": role}),
        );
    }
    // A space of Ken's with Mai in it, which the offer won't cover, and
    // one of Aiko's that Ken isn't in.
    let side = ok(
        &ken,
        json!({"action": "create_space", "name": "Side", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &ken,
        json!({"action": "add_member", "space": side, "handle": "mai"}),
    );
    let private = ok(
        &aiko,
        json!({"action": "create_space", "name": "Private", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": private, "handle": "mai"}),
    );

    // The Mac takes work in Ken's spaces.
    ok(&mac, json!({"action": "sync"}));
    let node = ok(
        &mac,
        json!({"action": "offer_node", "name": "Ken's Mac", "runners": ["claude-code"]}),
    )["node"]
        .as_str()
        .unwrap()
        .to_string();

    // Agents can't lend; a node must be the lender's own.
    err(
        &bot,
        json!({"action": "ai_offer_set", "node": node, "to": {"people": ["mai"]}}),
    );
    err(
        &aiko,
        json!({"action": "ai_offer_set", "node": node, "to": {"people": ["mai"]}}),
    );
    // Ken lends it: to Mai and Gus by name, to the Team's members, only in
    // Team, two a day, one at a time, approved by itself.
    let offer = ok(
        &mac,
        json!({"action": "ai_offer_set", "node": "here", "label": "Claude Code on my Mac",
               "to": {"people": ["@mai", "gus"], "spaces": [team]},
               "limits": {"runs_per_day": 2, "max_concurrent": 1, "max_minutes": 20, "spaces": [team]},
               "approve": "auto"}),
    );
    let oid = offer["id"].as_str().unwrap().to_string();
    assert_eq!(offer["runner"], "claude-code");
    assert_eq!(offer["node"], node.as_str());
    assert_eq!(offer["limits"]["max_minutes"], 20);
    assert_eq!(offer["to"]["people"].as_array().unwrap().len(), 2);
    assert_eq!(offer["exclusive"], true);

    // Mai sees it, usable in Team only, without who else it's for.
    let mine = ok(&mai, json!({"action": "ai_offers"}));
    let avail = mine["available"].as_array().unwrap();
    assert_eq!(avail.len(), 1, "{mine}");
    assert_eq!(avail[0]["id"], oid.as_str());
    assert_eq!(avail[0]["spaces"][0]["id"], team.as_str());
    assert!(avail[0].get("to").is_none());
    assert!(ok(&ken, json!({"action": "ai_offers"}))["mine"][0]["to"].is_object());
    // An agent in Team isn't named, so it can't borrow.
    assert!(ok(&bot, json!({"action": "ai_offers"}))["available"]
        .as_array()
        .unwrap()
        .is_empty());
    let e = err(
        &bot,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "hi"}),
    );
    assert!(msg(&e).starts_with("forbidden"), "{e}");

    // Not in a space the offer doesn't cover, or that Ken can't see.
    let e = err(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": side, "prompt": "hi"}),
    );
    assert!(msg(&e).contains("doesn't cover this space"), "{e}");
    let e = err(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": private, "prompt": "hi"}),
    );
    assert!(msg(&e).contains("isn't in this space"), "{e}");

    // Auto-approved: a Request post, the ask with its card, a queued run on
    // Ken's Mac, asked for by Mai.
    let req = ok(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "@ken", "space": team,
               "prompt": "Fix the flaky login test", "repo": "enfour/app", "branch": "main"}),
    );
    assert_eq!(req["status"], "approved");
    assert_eq!(req["attribution"], "Agent of @mai, on @ken's AI");
    assert_eq!(req["pending"], false);
    let run1 = req["run"].as_str().unwrap().to_string();
    let tree = ok(&mai, json!({"action": "tree", "post": req["post"]}));
    assert_eq!(tree["card"]["post_type"], "request");
    let ask = &tree["comments"][0];
    assert_eq!(ask["card"]["kind"], "ai_borrow");
    assert_eq!(ask["card"]["title"], "Agent of @mai, on @ken's AI");
    // One at a time: a second waits until the first is done.
    let e = err(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "And another"}),
    );
    assert!(msg(&e).contains("limit:"), "{e}");

    // The Mac runs it: attributed, with the offer's time limit.
    let gate = work(&mac, &run1, "Fixed: the test waited on a timer.");
    assert_eq!(gate["borrowed"], true);
    assert_eq!(gate["max_minutes"], 20);
    assert_eq!(gate["borrower"]["handle"], "mai");
    let fr = floor_run(&mai, &run1);
    assert_eq!(fr["requested_by"]["handle"], "mai");
    assert_eq!(fr["agent"]["handle"], "ken");
    assert_eq!(fr["node"], node.as_str());
    assert_eq!(fr["state"], "review", "{fr}");
    let tree = ok(&mai, json!({"action": "tree", "post": req["post"]}));
    let result = tree["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == fr["result_comment"])
        .unwrap()
        .clone();
    assert!(result["body"]
        .as_str()
        .unwrap()
        .starts_with("_Agent of @mai, on @ken's AI_"));
    // Reviewable like any run.
    ok(
        &mai,
        json!({"action": "run_review", "run": run1, "verdict": "accept"}),
    );

    // Nora is a Team member but not named, and members of Team are: she
    // may borrow through the space. Gus is a guest, named: he may too.
    assert_eq!(
        ok(&nora, json!({"action": "ai_offers"}))["available"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Through agent_start's `on` the second run of the day (Gus's).
    ok(&gus, json!({"action": "sync"}));
    let g = ok(
        &gus,
        json!({"action": "agent_start", "space": team, "ask": "Summarise the thread", "on": "ken",
               "post": req["post"]}),
    );
    let run2 = g["runs"][0].as_str().unwrap().to_string();
    assert_eq!(g["status"], "approved");
    // Ken stops a borrower's run on his AI (from his own phone).
    ok(&ken, json!({"action": "sync"}));
    ok(
        &ken,
        json!({"action": "run_control", "run": run2, "do": "stop"}),
    );
    assert_eq!(on_node(&mac, &run2), None);
    // Gus hears about it (Bellows).
    let bell = ok(&gus, json!({"action": "bellows"}));
    assert!(
        bell.to_string()
            .contains("@ken stopped your agent run on their AI"),
        "{bell}"
    );
    // Two a day: the third is refused.
    let e = err(
        &nora,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Third"}),
    );
    assert!(msg(&e).contains("runs a day"), "{e}");

    // Now Ken wants to say yes each time, with more room.
    ok(
        &mac,
        json!({"action": "ai_offer_set", "offer": oid, "approve": "ask",
               "limits": {"runs_per_day": 20, "max_concurrent": 2, "max_minutes": 20, "spaces": [team]}}),
    );
    let req3 = ok(
        &nora,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Bump the SDK"}),
    );
    assert_eq!(req3["status"], "pending");
    let run3 = req3["run"].as_str().unwrap().to_string();
    assert_eq!(floor_run(&nora, &run3)["state"], "waiting");
    // The node doesn't start it, and the server wouldn't let it.
    assert_eq!(on_node(&mac, &run3).as_deref(), Some("needs_approval"));
    let gate = ok(&mac, json!({"action": "ai_borrow_check", "run": run3}));
    assert_eq!(gate["allowed"], false);
    assert_eq!(gate["wait"], true);
    // Ken has a card (and a nudge) with Approve and Decline.
    let inc = ok(
        &ken,
        json!({"action": "ai_borrow_requests", "dir": "incoming", "status": "pending"}),
    );
    let pend = inc["incoming"].as_array().unwrap();
    assert_eq!(pend.len(), 1, "{inc}");
    assert!(inc.get("outgoing").is_none());
    let card_post = pend[0]["card_post"].as_str().unwrap().to_string();
    ok(&ken, json!({"action": "sync"}));
    let card = ok(&ken, json!({"action": "tree", "post": card_post}));
    assert_eq!(card["card"]["card"]["kind"], "ai_borrow_request", "{card}");
    let bell = ok(&ken, json!({"action": "bellows"}));
    assert!(
        bell.to_string().contains("asks to run an agent on your AI"),
        "{bell}"
    );
    // Only Ken answers; approving asks first.
    let e = err(
        &nora,
        json!({"action": "ai_borrow_answer", "request": req3["request"], "approve": true}),
    );
    assert!(msg(&e).starts_with("forbidden"), "{e}");
    let e = err(
        &ken,
        json!({"action": "card_action", "target": card_post, "id": "approve"}),
    );
    assert!(msg(&e).contains("confirm"), "{e}");
    let a = ok(
        &ken,
        json!({"action": "card_action", "target": card_post, "id": "approve", "confirmed": true}),
    );
    assert_eq!(a["status"], "approved", "{a}");
    let bell = ok(&nora, json!({"action": "bellows"}));
    assert!(
        bell.to_string()
            .contains("@ken approved your agent run on their AI"),
        "{bell}"
    );
    // Pressing again does nothing more: the card lost its buttons.
    ok(&ken, json!({"action": "sync"}));
    let card = ok(&ken, json!({"action": "tree", "post": card_post}));
    assert!(card["card"]["card"]["actions"].is_null(), "{card}");
    work(&mac, &run3, "Bumped.");

    // Declined: the run stops.
    let req4 = ok(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Rewrite it in Zig"}),
    );
    let d = ok(
        &ken,
        json!({"action": "ai_borrow_answer", "request": req4["request"], "approve": false}),
    );
    assert_eq!(d["status"], "declined");
    let bell = ok(&mai, json!({"action": "bellows"}));
    assert!(
        bell.to_string()
            .contains("@ken declined your agent run on their AI"),
        "{bell}"
    );
    assert_eq!(
        floor_run(&mai, req4["run"].as_str().unwrap())["state"],
        "cancelled"
    );

    // A run placed on the lent node outside an offer is refused there.
    ok(&mai, json!({"action": "sync"}));
    let sneak = ok(
        &mai,
        json!({"action": "run", "post": req["post"], "agent": "ken", "state": "queued", "node": node}),
    )["run"]
        .as_str()
        .unwrap()
        .to_string();
    let gate = ok(&mac, json!({"action": "ai_borrow_check", "run": sneak}));
    assert_eq!(gate["allowed"], false);
    assert_eq!(gate["wait"], false);
    // So is approving yourself past the lender.
    let req5 = ok(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Sneaky"}),
    );
    let r5 = req5["run"].as_str().unwrap().to_string();
    let post5 = req5["post"].as_str().unwrap();
    ok(
        &mai,
        json!({"action": "run", "run": r5, "post": post5, "agent": "ken", "state": "queued"}),
    );
    let gate = ok(&mac, json!({"action": "ai_borrow_check", "run": r5}));
    assert_eq!(gate["allowed"], false);
    // Ken's own runs on his node are his.
    ok(&ken, json!({"action": "sync"}));
    let own = ok(
        &ken,
        json!({"action": "run", "post": post5, "agent": "ken", "state": "queued", "node": node}),
    )["run"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ok(&mac, json!({"action": "ai_borrow_check", "run": own}))["allowed"],
        true
    );

    // Expiry.
    let soon = blastfurnace_proto::now_ms() + 1_500;
    ok(
        &mac,
        json!({"action": "ai_offer_set", "offer": oid, "approve": "auto", "expires_at": soon}),
    );
    std::thread::sleep(std::time::Duration::from_millis(1_700));
    let e = err(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Late"}),
    );
    assert!(msg(&e).contains("expired"), "{e}");
    assert!(ok(&mai, json!({"action": "ai_offers"}))["available"]
        .as_array()
        .unwrap()
        .is_empty());
    ok(
        &mac,
        json!({"action": "ai_offer_set", "offer": oid, "expires_at": 0}),
    );

    // Withdrawn while a run is under way, stopping it.
    let req6 = ok(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Long job"}),
    );
    let r6 = req6["run"].as_str().unwrap().to_string();
    assert_eq!(on_node(&mac, &r6).as_deref(), Some("queued"));
    assert_eq!(
        ok(&mac, json!({"action": "ai_borrow_check", "run": r6}))["allowed"],
        true
    );
    let rv = ok(
        &ken,
        json!({"action": "ai_offer_revoke", "offer": oid, "running": "stop"}),
    );
    assert_eq!(rv["status"], "revoked");
    assert!(!rv["events"].as_array().unwrap().is_empty(), "{rv}");
    assert_eq!(on_node(&mac, &r6), None);
    assert_eq!(floor_run(&mai, &r6)["state"], "cancelled");
    let bell = ok(&mai, json!({"action": "bellows"}));
    assert!(
        bell.to_string()
            .contains("@ken stopped your agent run on their AI"),
        "{bell}"
    );
    let e = err(
        &mai,
        json!({"action": "ai_borrow_request", "lender": "ken", "space": team, "prompt": "Again"}),
    );
    assert!(msg(&e).starts_with("forbidden"), "{e}");

    // Both see usage.
    let lent = ok(&ken, json!({"action": "ai_usage", "as": "lender"}));
    assert!(lent.get("borrowed").is_none());
    let by_mai = lent["lent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["person"]["handle"] == "mai")
        .unwrap()
        .clone();
    assert_eq!(by_mai["cost_usd"], 0.25);
    let borrowed = ok(&nora, json!({"action": "ai_usage", "with": "ken"}));
    assert_eq!(borrowed["borrowed"][0]["approved"], 1, "{borrowed}");
    assert_eq!(borrowed["borrowed"][0]["cost_usd"], 0.25);

    // Grants, uses and withdrawals are in the audit log.
    let audit = ok(&aiko, json!({"action": "admin_audit"})).to_string();
    for a in [
        "ai_offer_set",
        "ai_borrow_request",
        "ai_borrow_approve",
        "ai_borrow_decline",
        "ai_lend_use",
        "ai_lend_done",
        "ai_offer_revoke",
    ] {
        assert!(audit.contains(a), "{a} missing");
    }
}
