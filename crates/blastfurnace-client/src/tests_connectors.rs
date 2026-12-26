// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What an MCP connector may do: reading and posting at first, the rest only
//! while its person's grant lasts, and some things never.

use super::*;
use crate::capability::{self, Cap, Permission};
use crate::local_paths_tests::{connector_token, start_server};
use crate::ACTIONS;
use serde_json::{json, Value};

const PW: &str = "correct horse battery";

fn call(c: &Client, req: Value) -> Value {
    let req = crate::tests::with_setup(req);
    serde_json::from_str(&c.call_json(&req.to_string())).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

fn err(c: &Client, req: Value) -> String {
    let out = call(c, req.clone());
    assert_eq!(out["ok"], false, "{req} -> {out}");
    out["error"].as_str().unwrap_or("").to_string()
}

/// A connector's calls to `/mcp`.
struct Mcp {
    http: reqwest::blocking::Client,
    url: String,
    token: String,
}

impl Mcp {
    fn rpc(&self, method: &str, params: Value) -> Value {
        let out: Value = self
            .http
            .post(format!("{}/mcp", self.url))
            .bearer_auth(&self.token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .unwrap()
            .json()
            .unwrap();
        out["result"].clone()
    }

    fn tools(&self) -> Vec<String> {
        self.rpc("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// Whether it worked, and what it said.
    fn call(&self, name: &str, args: Value) -> (bool, String) {
        let r = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        (
            r["isError"] == false,
            r["content"][0]["text"].as_str().unwrap_or("").to_string(),
        )
    }

    fn refused(&self, name: &str, args: Value) -> String {
        let (worked, text) = self.call(name, args);
        assert!(!worked, "{name} ran: {text}");
        text
    }
}

#[test]
fn a_connector_does_more_only_while_its_grant_lasts() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = Client::open(&dir.path().join("aiko"), &[3u8; 32]).unwrap();
    let ken = Client::open(&dir.path().join("ken"), &[4u8; 32]).unwrap();
    for (c, handle) in [(&aiko, "aiko"), (&ken, "ken")] {
        ok(
            c,
            json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": PW}),
        );
    }
    let space = ok(&aiko, json!({"action": "create_space", "name": "Kiln"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    // A card whose buttons do what a connector may not do itself.
    let card = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Deploying", "card": {"kind": "deploy", "title": "Staging",
            "actions": [
                {"id": "ok", "label": "Looks good", "action": "react", "params": {"emoji": "🎉"}},
                {"id": "close", "label": "Close", "action": "forge_action", "params": {"do": "close"}},
                {"id": "allow", "label": "Allow", "action": "run_permission", "params": {"run": "r_x", "option": "yes"}}]}}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));

    let mcp = Mcp {
        http: crate::tests::http(),
        url: url.clone(),
        token: connector_token(&url, "aiko", PW),
    };
    let task = json!({"space": space, "title": "Order clay"});

    // At first: exactly what needs no grant.
    let tools = mcp.tools();
    for (a, _, caps) in ACTIONS {
        assert_eq!(
            tools.iter().any(|t| t == a),
            caps.iter()
                .all(|c| c.permission() == Permission::Scoped && !c.local()),
            "{a} {caps:?}"
        );
    }
    let (worked, text) = mcp.call("post", json!({"space": space, "title": "Hello"}));
    assert!(worked, "{text}");
    let text = mcp.refused("task", task.clone());
    assert!(
        text.starts_with("forbidden:") && text.contains("tasks"),
        "{text}"
    );

    // A card's button is no way round.
    let press = |id: &str| json!({"target": card, "id": id, "confirmed": true});
    let (worked, text) = mcp.call("card_action", press("ok"));
    assert!(worked, "{text}");
    for id in ["close", "allow"] {
        let text = mcp.refused("card_action", press(id));
        assert!(text.starts_with("forbidden:"), "{id}: {text}");
    }

    // The person's screen: what can be given, and what never is.
    let can = ok(&aiko, json!({"action": "connector_permissions"}));
    let names = |k: &str| -> Vec<String> {
        can[k]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(names("always").contains(&"read".to_string()), "{can}");
    assert!(names("grantable").contains(&"tasks".to_string()), "{can}");
    assert!(names("never").contains(&"credentials".to_string()), "{can}");
    let list = ok(&aiko, json!({"action": "connectors"}));
    let connector = list[0]["id"].as_str().unwrap_or_else(|| panic!("{list}"));
    assert_eq!(list[0]["grants"], json!([]), "{list}");
    let give = |c: &Client, grants: Value| {
        call(
            c,
            json!({"action": "connector_grants", "connector": connector, "grants": grants}),
        )
    };

    // Given, it works from the next call; taken back, it stops.
    let out = give(&aiko, json!(["tasks"]));
    assert_eq!(out["result"]["grants"], json!(["tasks"]), "{out}");
    assert!(mcp.tools().iter().any(|t| t == "task"));
    let (worked, text) = mcp.call("task", task.clone());
    assert!(worked, "{text}");
    // One grant doesn't bring another.
    let text = mcp.refused("card_action", press("close"));
    assert!(text.starts_with("forbidden:"), "{text}");
    assert_eq!(give(&aiko, json!([]))["ok"], true);
    assert!(!mcp.tools().iter().any(|t| t == "task"));
    mcp.refused("task", task);

    // What a server can never give, someone else's connector, and the
    // connector itself.
    for never in [
        "read_files",
        "commands",
        "credentials",
        "person",
        "nonsense",
    ] {
        let out = give(&aiko, json!([never]));
        assert_eq!(out["ok"], false, "{never} -> {out}");
    }
    assert_eq!(give(&ken, json!(["tasks"]))["ok"], false);
    let text = mcp.refused(
        "connector_grants",
        json!({"connector": connector, "grants": ["tasks"]}),
    );
    assert!(text.contains("no tool called"), "{text}");
    let list = ok(&aiko, json!({"action": "connectors"}));
    assert_eq!(list[0]["grants"], json!([]), "{list}");
    assert!(err(
        &aiko,
        json!({"action": "connector_grants", "connector": "nope", "grants": []})
    )
    .contains("no such connector"));
}

/// Even with everything a person can give, some actions aren't there.
#[test]
fn never_actions_stay_out_of_every_connection() {
    let all = crate::mcp::tools();
    let names: Vec<&str> = all.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for (a, _, caps) in ACTIONS {
        assert_eq!(names.contains(a), !capability::never(a), "{a} {caps:?}");
    }
    for a in [
        "sign_out",
        "change_password",
        "create_admin_key",
        "run_permission",
        "ai_borrow_answer",
        "connector_grants",
    ] {
        assert!(!names.contains(&a), "{a}");
    }
    assert!(capability::of("connector_grants").contains(&Cap::ManageAccount));
}
