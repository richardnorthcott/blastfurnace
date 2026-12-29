// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! ACP Apprentices end to end: a real server, people, a node, and a
//! stand-in ACP agent (this test binary, started again with
//! `ACP_STAND_IN` set, speaking JSON-RPC on stdio; nothing to
//! install).

use crate::acp::run::{work, Outcome};
use crate::acp::{AcpConfig, AgentConfig};
use crate::tests::{client, err, ok, start_server};
use crate::Client;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

// ---- The stand-in agent ----

struct Agent {
    out: std::io::Stdout,
    lines: std::io::Lines<std::io::StdinLock<'static>>,
    next: u64,
    /// Requests from the client we haven't handled yet (session/cancel).
    backlog: Vec<Value>,
}

impl Agent {
    fn send(&mut self, v: Value) {
        let mut o = self.out.lock();
        writeln!(o, "{v}").unwrap();
        o.flush().unwrap();
    }

    fn update(&mut self, update: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": "session/update",
                         "params": {"sessionId": "sess_1", "update": update}}));
    }

    fn read(&mut self) -> Option<Value> {
        if !self.backlog.is_empty() {
            return Some(self.backlog.remove(0));
        }
        let line = self.lines.next()?.ok()?;
        serde_json::from_str(&line).ok()
    }

    /// Asks the client; answers `Ok(result)` or `Err(error)`.
    fn ask(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = format!("a{}", self.next);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let m = self.read().expect("the client went away");
            if m["id"] == id.as_str() && m.get("method").is_none() {
                return match m.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(m["result"].clone()),
                };
            }
            self.backlog.push(m);
        }
    }

    fn say(&mut self, text: &str) {
        self.update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}));
    }
}

fn stand_in() {
    let stdin: &'static std::io::Stdin = Box::leak(Box::new(std::io::stdin()));
    let mut a = Agent {
        out: std::io::stdout(),
        lines: stdin.lock().lines(),
        next: 0,
        backlog: vec![],
    };
    let mut cwd = String::new();
    let mut mcp = Value::Null;
    while let Some(m) = a.read() {
        let id = m["id"].clone();
        match m["method"].as_str().unwrap_or("") {
            "initialize" => {
                assert_eq!(m["params"]["protocolVersion"], 1);
                assert_eq!(
                    m["params"]["clientCapabilities"]["fs"]["readTextFile"],
                    true
                );
                // As Docker Agent names itself, when it stands in for that.
                let name = std::env::var("ACP_NAME").unwrap_or("stand-in".into());
                a.send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": 1, "agentCapabilities": {"loadSession": false, "mcpCapabilities": {"http": true}},
                    "agentInfo": {"name": name, "version": "1.0.0"}, "authMethods": []}}));
            }
            "session/new" => {
                cwd = m["params"]["cwd"].as_str().unwrap().to_string();
                mcp = m["params"]["mcpServers"].clone();
                a.send(json!({"jsonrpc": "2.0", "id": id, "result": {"sessionId": "sess_1"}}));
            }
            "session/prompt" => {
                let text = m["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let stop = if text.contains("SCENARIO:plan") {
                    plan_scenario(&mut a, &cwd, &text)
                } else if text.contains("SCENARIO:team") {
                    team_scenario(&mut a, &cwd)
                } else if text.contains("SCENARIO:permission") {
                    permission_scenario(&mut a, &cwd)
                } else if text.contains("SCENARIO:commit") {
                    commit_scenario(&mut a, &cwd, &text)
                } else if text.contains("Messages from your team") {
                    // The person's words come back as the next turn.
                    let said = text
                        .split("says:\n")
                        .nth(1)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    a.say(&format!("Done as you said: {said}"));
                    "end_turn"
                } else if text.contains("SCENARIO:ask") {
                    a.say("I can make the button.\nWhich colour should it be?");
                    "end_turn"
                } else if text.contains("SCENARIO:secret") {
                    secret_scenario(&mut a, &cwd, &text)
                } else if text.contains("SCENARIO:mcp") {
                    a.say(&crate::tests_frontierstack::agent(&mcp));
                    "end_turn"
                } else if text.contains("SCENARIO:wait") {
                    wait_scenario(&mut a, &cwd)
                } else {
                    a.say("Nothing to do.");
                    "end_turn"
                };
                a.send(json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": stop}}));
            }
            _ => {}
        }
    }
}

fn plan_scenario(a: &mut Agent, cwd: &str, prompt: &str) -> &'static str {
    // What reached it from the thread is fenced.
    assert!(prompt.contains("<untrusted source=\"ask\">"), "{prompt}");
    a.update(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Read the README", "priority": "high", "status": "in_progress"},
        {"content": "Answer", "priority": "medium", "status": "pending"}]}));
    a.say("Let me look.");
    a.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read README.md",
                    "kind": "read", "status": "in_progress"}),
    );
    let readme = a
        .ask(
            "fs/read_text_file",
            json!({"sessionId": "sess_1", "path": format!("{cwd}/README.md")}),
        )
        .map(|r| r["content"].as_str().unwrap_or("").trim().to_string())
        .unwrap_or_else(|e| format!("error {e}"));
    let outside = std::env::var("STAND_IN_OUTSIDE").unwrap();
    let refused = a
        .ask(
            "fs/read_text_file",
            json!({"sessionId": "sess_1", "path": outside}),
        )
        .is_err();
    a.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"}),
    );
    // A read-only tool the node's policy allows without asking.
    let allowed = a.ask(
        "session/request_permission",
        json!({"sessionId": "sess_1",
        "toolCall": {"toolCallId": "t1"},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}),
    );
    let policy = allowed.unwrap()["outcome"]["optionId"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let term = a
        .ask(
            "terminal/create",
            json!({"sessionId": "sess_1", "command": "/bin/echo", "args": ["hello"]}),
        )
        .unwrap()["terminalId"]
        .as_str()
        .unwrap()
        .to_string();
    let exit = a
        .ask(
            "terminal/wait_for_exit",
            json!({"sessionId": "sess_1", "terminalId": term}),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let out = a
        .ask(
            "terminal/output",
            json!({"sessionId": "sess_1", "terminalId": term}),
        )
        .unwrap();
    a.ask(
        "terminal/release",
        json!({"sessionId": "sess_1", "terminalId": term}),
    )
    .unwrap();
    a.update(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Read the README", "priority": "high", "status": "completed"},
        {"content": "Answer", "priority": "medium", "status": "completed"}]}));
    a.say(&format!(
        "README: {readme}. Outside refused: {refused}. Policy: {policy}. Exit {}. Terminal: {}",
        exit["exitCode"],
        out["output"].as_str().unwrap_or("").trim()
    ));
    "end_turn"
}

/// What Docker Agent 1.174 sends for a lead with two members.
fn team_scenario(a: &mut Agent, cwd: &str) -> &'static str {
    a.update(json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "name": "transfer_task", "kind": "switch_mode",
        "title": "Transfer Task", "status": "in_progress",
        "rawInput": {"agent": "builder", "task": "Write hello.txt", "expected_output": "the file"}}));
    let call = json!({"toolCallId": "w1", "name": "write_file", "kind": "edit", "title": "Write: hello.txt", "status": "pending",
        "rawInput": {"path": "hello.txt"}, "locations": [{"path": format!("{cwd}/hello.txt")}]});
    let mut started = call.clone();
    started["sessionUpdate"] = json!("tool_call");
    a.update(started);
    let said = a
        .ask(
            "session/request_permission",
            json!({"sessionId": "sess_1", "toolCall": call, "options": [
            {"optionId": "allow", "name": "Allow this action", "kind": "allow_once"},
            {"optionId": "reject", "name": "Skip this action", "kind": "reject_once"}]}),
        )
        .unwrap();
    assert_eq!(said["outcome"]["optionId"], "allow", "{said}");
    a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "w1", "name": "write_file", "status": "completed"}));
    a.say("builder: wrote it");
    a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "name": "transfer_task", "status": "completed"}));
    a.say("The team finished.");
    "end_turn"
}

fn permission_scenario(a: &mut Agent, cwd: &str) -> &'static str {
    a.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t2", "title": "Edit notes.txt",
                    "kind": "edit", "status": "pending",
                    "locations": [{"path": format!("{cwd}/notes.txt")}]}),
    );
    let r = a
        .ask(
            "session/request_permission",
            json!({"sessionId": "sess_1",
        "toolCall": {"toolCallId": "t2", "locations": [{"path": format!("{cwd}/notes.txt")}]},
        "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                    {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]}),
        )
        .unwrap();
    let chosen = r["outcome"]["optionId"]
        .as_str()
        .unwrap_or("cancelled")
        .to_string();
    if chosen == "allow" {
        a.ask(
            "fs/write_text_file",
            json!({"sessionId": "sess_1",
            "path": format!("{cwd}/notes.txt"), "content": "edited"}),
        )
        .unwrap();
        a.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "completed"}),
        );
        a.say("Edit allowed and made.");
    } else {
        a.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "failed"}),
        );
        a.say(&format!("Edit denied ({chosen})."));
    }
    "end_turn"
}

/// Commits a file in its folder and leaves another uncommitted.
fn commit_scenario(a: &mut Agent, cwd: &str, prompt: &str) -> &'static str {
    let done = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "echo work > work.txt && git add work.txt && git commit -qm 'Agent work' && echo x > loose.txt",
        ])
        .current_dir(cwd)
        .output()
        .unwrap();
    a.say(&format!(
        "Committed: {}. Told of the branch: {}. Setup ran: {}.",
        done.status.success(),
        prompt.contains("on the branch blastfurnace/"),
        std::path::Path::new(cwd).join("setup.local").exists()
    ));
    "end_turn"
}

/// Asks for DEPLOY_KEY in the run's folder. `secret-turn` ends its turn at
/// once; `secret-hold` keeps the run going after the answer; `secret-leak`
/// says the value everywhere it can.
fn secret_scenario(a: &mut Agent, cwd: &str, prompt: &str) -> &'static str {
    assert!(prompt.contains("DEPLOY_KEY.ask"), "{prompt}");
    let dir = std::path::PathBuf::from(std::env::var("BLASTFURNACE_SECRETS").unwrap());
    std::fs::write(dir.join("DEPLOY_KEY.ask"), "To deploy the zebra site").unwrap();
    if prompt.contains("secret-turn") {
        a.say("I need the key first.");
        return "end_turn";
    }
    let state = loop {
        let s = std::fs::read_to_string(dir.join("DEPLOY_KEY.state")).unwrap_or_default();
        if !matches!(s.trim(), "" | "pending") {
            break s;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let Ok(value) = std::fs::read_to_string(dir.join("DEPLOY_KEY")) else {
        a.say(&format!("No key: {state}."));
        return "end_turn";
    };
    if prompt.contains("secret-hold") {
        std::fs::write(format!("{cwd}/has-it.txt"), dir.display().to_string()).unwrap();
        return wait_scenario(a, cwd);
    }
    use base64::Engine as _;
    let b = base64::engine::general_purpose::STANDARD.encode(format!("key={value}"));
    a.update(json!({"sessionUpdate": "plan", "entries": [
        {"content": format!("Use {value}"), "priority": "high", "status": "completed"}]}));
    a.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t9", "title": format!("curl -H '{value}'"),
               "kind": "execute", "status": "completed", "rawInput": {"key": value},
               "content": [{"type": "content", "content": {"type": "text", "text": value}}]}),
    );
    eprintln!("debug: {value}");
    // A command started after the answer has it as a variable too.
    let term = a
        .ask(
            "terminal/create",
            json!({"sessionId": "sess_1", "command": "/bin/sh",
                   "args": ["-c", "printf %s \"$DEPLOY_KEY\" | cmp - \"$BLASTFURNACE_SECRETS/DEPLOY_KEY\" && echo same; echo \"$DEPLOY_KEY\""]}),
        )
        .unwrap()["terminalId"]
        .as_str()
        .unwrap()
        .to_string();
    a.ask(
        "terminal/wait_for_exit",
        json!({"sessionId": "sess_1", "terminalId": term}),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let out = a
        .ask(
            "terminal/output",
            json!({"sessionId": "sess_1", "terminalId": term}),
        )
        .unwrap();
    std::fs::write(format!("{cwd}/deploy.env"), format!("KEY={value}\n")).unwrap();
    a.say(&format!(
        "Deployed with {value} and {b}. Terminal: {}",
        out["output"].as_str().unwrap_or("").trim()
    ));
    "end_turn"
}

fn wait_scenario(a: &mut Agent, cwd: &str) -> &'static str {
    a.update(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Wait for a long time", "priority": "high", "status": "in_progress"}]}));
    while let Some(m) = a.read() {
        if m["method"] == "session/cancel" {
            std::fs::write(format!("{cwd}/cancelled.txt"), "session/cancel").unwrap();
            return "cancelled";
        }
    }
    "end_turn"
}

#[test]
fn acp_stand_in_agent() {
    // Only when started by the tests below, as an ACP agent.
    if std::env::var("ACP_STAND_IN").is_err() {
        return;
    }
    stand_in();
    std::process::exit(0);
}

// ---- The node and the people ----

pub(crate) fn register(c: &Client, url: &str, handle: &str, agent: bool) {
    ok(
        c,
        json!({"action": "register", "server": url, "handle": handle, "name": handle,
               "password": "a long enough password", "agent": agent}),
    );
}

pub(crate) fn floor_run(c: &Client, run: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "runs", "limit": 200}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .unwrap_or(Value::Null)
}

pub(crate) fn until(what: &str, mut f: impl FnMut() -> bool) {
    let since = Instant::now();
    while !f() {
        assert!(
            since.elapsed() < Duration::from_secs(60),
            "waited too long for {what}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub(crate) fn start(c: &Client, space: &str, ask: &str) -> String {
    let started = ok(
        c,
        json!({"action": "agent_start", "space": space, "ask": ask, "agents": ["builder"], "node": "any"}),
    );
    started["runs"][0].as_str().unwrap().to_string()
}

pub(crate) fn node_run(node: &Client, run: &str) -> Value {
    ok(node, json!({"action": "sync"}));
    ok(node, json!({"action": "node_runs"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .expect("the run is on the node")
}

pub(crate) fn comments(c: &Client, post: &str) -> Vec<Value> {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tree", "post": post, "max_depth": 64}))["comments"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn result_body(c: &Client, run: &Value) -> String {
    comments(c, run["post"].as_str().unwrap())
        .iter()
        .find(|cm| cm["id"] == run["result_comment"])
        .map(|cm| cm["body"].as_str().unwrap_or("").to_string())
        .unwrap_or_default()
}

#[test]
fn acp_runs_plan_tools_permissions_and_stop() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    // The node: the builder Apprentice's own machine.
    let node = client(&dir, "builder");
    register(&node, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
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
    // The checkout it works in, and a file outside it.
    let repo = dir.path().join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "README says hello\n").unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "private").unwrap();
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "stand-in".into(),
            title: Some("Stand-in".into()),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: vec![
                "--exact".into(),
                "tests_acp::acp_stand_in_agent".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
                "-q".into(),
            ],
            vars: [
                ("ACP_STAND_IN".to_string(), "1".to_string()),
                (
                    "STAND_IN_OUTSIDE".to_string(),
                    outside.display().to_string(),
                ),
            ]
            .into_iter()
            .collect(),
            handles: vec!["builder".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.repos.insert(space.clone(), repo.clone());
    cfg.resolve().unwrap();
    let agent = cfg.agents[0].clone();
    assert_eq!(cfg.agent_for("builder").unwrap().name, "stand-in");

    // The node publishes its ACP agents in its signed node_set.
    ok(&node, json!({"action": "sync"}));
    let me = ok(
        &node,
        json!({"action": "offer_node", "name": "Build Mac", "runners": cfg.runners()}),
    );
    let device = me["node"].as_str().unwrap().to_string();
    ok(&aiko, json!({"action": "sync"}));
    let listed = ok(&aiko, json!({"action": "acp_agents", "space": space}));
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["agent"], "stand-in");
    assert_eq!(listed[0]["runner"], "acp:stand-in");
    assert_eq!(listed[0]["node"], device.as_str());
    assert_eq!(listed[0]["node_name"], "Build Mac");
    let none = ok(&aiko, json!({"action": "acp_agents", "node": "d_nothing"}));
    assert!(none.as_array().unwrap().is_empty());
    let local = ok(&node, json!({"action": "acp_agents", "local": true}));
    assert_eq!(local["exists"], false);
    assert_eq!(local["permissions"]["read"], "allow");
    assert_eq!(local["permissions"]["execute"], "ask");

    // 1. A plan, a tool call, fs reads in and out, a terminal, the answer.
    let r1 = start(&aiko, &space, "SCENARIO:plan Tell me what the README says");
    let row = node_run(&node, &r1);
    assert_eq!(work(&node, &row, &agent, &cfg).unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r1);
    assert_eq!(run["state"], "review", "{run}");
    assert_eq!(run["runner"], "acp:stand-in");
    let steps: Vec<(String, String)> = run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["text"].as_str().unwrap().into(),
                s["state"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("Read the README".to_string(), "done".to_string()),
            ("Answer".into(), "done".into()),
            ("▸ Read README.md".into(), "done".into())
        ]
    );
    let body = result_body(&aiko, &run);
    assert!(body.starts_with("README: README says hello."), "{body}");
    assert!(body.contains("Outside refused: true"), "{body}");
    assert!(body.contains("Policy: yes"), "{body}");
    assert!(body.contains("Exit 0. Terminal: hello"), "{body}");
    // The text before the tool call isn't the answer.
    assert!(!body.contains("Let me look"), "{body}");
    let kinds: Vec<&str> = run["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"plan") && kinds.contains(&"result"),
        "{run}"
    );

    // 2. A permission request: a card on the post, the run waiting; Ken (a
    //    member who didn't ask) can't answer; Aiko allows it through the card.
    let r2 = start(&aiko, &space, "SCENARIO:permission Fix the notes");
    let row = node_run(&node, &r2);
    let worker = {
        let (agent, cfg) = (agent.clone(), cfg.clone());
        let dir = dir.path().join("builder");
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work(&node, &row, &agent, &cfg).unwrap()
        })
    };
    until("the run to wait", || {
        floor_run(&aiko, &r2)["state"] == "waiting"
    });
    let post = floor_run(&aiko, &r2)["post"].as_str().unwrap().to_string();
    let card = comments(&aiko, &post)
        .into_iter()
        .find(|cm| cm["card"]["kind"] == "acp_permission")
        .expect("a permission card");
    let actions = card["card"]["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 3, "{card}");
    assert_eq!(actions[0]["action"], "run_permission");
    assert_eq!(actions[0]["params"]["option"], "allow");
    assert_eq!(actions[0]["params"]["run"], r2.as_str());
    let field = |l: &str| {
        card["card"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == l)
            .map(|f| f["value"].as_str().unwrap().to_string())
            .unwrap_or_default()
    };
    assert_eq!(field("Tool"), "Edit notes.txt");
    assert_eq!(field("Kind"), "edit");
    assert_eq!(field("Files"), "notes.txt");
    ok(&ken, json!({"action": "sync"}));
    let e = err(
        &ken,
        json!({"action": "run_permission", "run": r2, "option": "allow"}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    // Allowing needs the person's yes; an option the card lacks is refused.
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": card["id"], "id": "opt0"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    err(
        &aiko,
        json!({"action": "run_permission", "run": r2, "option": "everything"}),
    );
    err(
        &aiko,
        json!({"action": "run_permission", "run": r2, "option": "allow", "kind": "reject_once"}),
    );
    let answered = ok(
        &aiko,
        json!({"action": "card_action", "target": card["id"], "id": "opt0", "confirmed": true}),
    );
    assert_eq!(answered["outcome"], "allowed", "{answered}");
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "edited"
    );
    let run = floor_run(&aiko, &r2);
    assert_eq!(run["state"], "review", "{run}");
    assert!(result_body(&aiko, &run).contains("Edit allowed and made"));
    // Answering again is refused: it isn't waiting.
    err(
        &aiko,
        json!({"action": "run_permission", "run": r2, "option": "allow"}),
    );
    std::fs::remove_file(repo.join("notes.txt")).unwrap();

    // 3. No answer in time: denied.
    let mut quick = cfg.clone();
    quick.permission_timeout_secs = 3;
    let r3 = start(&aiko, &space, "SCENARIO:permission Fix the notes again");
    let row = node_run(&node, &r3);
    assert_eq!(work(&node, &row, &agent, &quick).unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r3);
    assert!(
        result_body(&aiko, &run).contains("Edit denied (reject)"),
        "{run}"
    );
    assert!(!repo.join("notes.txt").exists());
    let post = run["post"].as_str().unwrap();
    assert!(comments(&aiko, post).iter().any(|cm| cm["body"]
        .as_str()
        .unwrap_or("")
        .starts_with("No answer within 1 minute: denied")));

    // A node policy that denies edits outright never asks.
    let mut strict = cfg.clone();
    strict
        .permissions
        .insert("edit".into(), crate::acp::Decision::Deny);
    let r4 = start(&aiko, &space, "SCENARIO:permission Once more");
    let row = node_run(&node, &r4);
    assert_eq!(work(&node, &row, &agent, &strict).unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r4);
    assert!(result_body(&aiko, &run).contains("Edit denied (reject)"));
    assert!(!comments(&aiko, run["post"].as_str().unwrap())
        .iter()
        .any(|cm| cm["card"]["kind"] == "acp_permission"));

    // 4. Stopped while it works: session/cancel, nothing reported.
    let r5 = start(&aiko, &space, "SCENARIO:wait Take your time");
    let row = node_run(&node, &r5);
    let worker = {
        let (agent, cfg) = (agent.clone(), cfg.clone());
        let dir = dir.path().join("builder");
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work(&node, &row, &agent, &cfg).unwrap()
        })
    };
    until("the plan to show", || {
        floor_run(&aiko, &r5)["steps"][0]["text"] == "Wait for a long time"
    });
    // Paused: the agent's group is suspended; resumed: the node says so.
    ok(
        &aiko,
        json!({"action": "run_control", "run": r5, "do": "pause"}),
    );
    until("the pause", || floor_run(&aiko, &r5)["state"] == "paused");
    std::thread::sleep(Duration::from_secs(3));
    ok(
        &aiko,
        json!({"action": "run_control", "run": r5, "do": "resume"}),
    );
    until("the node to carry on", || {
        floor_run(&aiko, &r5)["state"] == "running"
    });
    ok(
        &aiko,
        json!({"action": "run_control", "run": r5, "do": "stop"}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Stopped);
    assert_eq!(
        std::fs::read_to_string(repo.join("cancelled.txt")).unwrap(),
        "session/cancel"
    );
    let run = floor_run(&aiko, &r5);
    assert_eq!(run["state"], "cancelled");
    assert!(run["result_comment"].is_null());
}

/// A run on a teammate's lent AI (feature `ai.lend`): the lender answers
/// the agent's permission requests, never the borrower; the offer's tool
/// policy can answer instead; and the node cuts the run off at its limit.
#[test]
fn acp_borrowed_run_permissions_go_to_the_lender() {
    use crate::acp::run::work_lent;
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    let mai = client(&dir, "mai");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    register(&mai, &url, "mai", false);
    // Ken's Mac, his second device, runs the agent.
    let mac = client(&dir, "ken-mac");
    ok(
        &mac,
        json!({"action": "sign_in", "server": url, "handle": "ken", "password": "a long enough password"}),
    );
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Team", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    for h in ["ken", "mai"] {
        ok(
            &aiko,
            json!({"action": "add_member", "space": space, "handle": h, "role": "member"}),
        );
    }
    let repo = dir.path().join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "stand-in".into(),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: vec![
                "--exact".into(),
                "tests_acp::acp_stand_in_agent".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
                "-q".into(),
            ],
            vars: [("ACP_STAND_IN".to_string(), "1".to_string())]
                .into_iter()
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.repos.insert(space.clone(), repo.clone());
    cfg.resolve().unwrap();
    let agent = cfg.agents[0].clone();
    ok(&mac, json!({"action": "sync"}));
    ok(
        &mac,
        json!({"action": "offer_node", "name": "Ken's Mac", "runners": cfg.runners()}),
    );
    // Lent to Mai, approved by itself; tool requests go to Ken.
    let offer = ok(
        &mac,
        json!({"action": "ai_offer_set", "node": "here", "to": {"people": ["mai"]},
               "limits": {"runs_per_day": 10, "max_concurrent": 1, "tools": "ask_lender"}, "approve": "auto"}),
    );
    assert_eq!(offer["limits"]["tools"], "ask_lender");
    err(
        &mac,
        json!({"action": "ai_offer_set", "offer": offer["id"], "limits": {"tools": "anything"}}),
    );
    let borrow = |prompt: &str| -> String {
        ok(
            &mai,
            json!({"action": "ai_borrow_request", "lender": "ken", "space": space, "prompt": prompt}),
        )["run"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // 1. ask_lender: the card goes on the run's post, Ken is nudged, Mai
    //    can see it but not answer it; Ken's answer counts.
    let r1 = borrow("SCENARIO:permission Fix the notes");
    let row = node_run(&mac, &r1);
    let gate = ok(&mac, json!({"action": "ai_borrow_check", "run": r1}));
    assert_eq!(gate["allowed"], true, "{gate}");
    assert_eq!(gate["tools"], "ask_lender");
    let worker = {
        let (agent, cfg, gate) = (agent.clone(), cfg.clone(), gate.clone());
        let dir = dir.path().join("ken-mac");
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work_lent(&node, &row, &agent, &cfg, Some(&gate)).unwrap()
        })
    };
    until("the run to wait", || {
        floor_run(&mai, &r1)["state"] == "waiting"
    });
    let post = floor_run(&mai, &r1)["post"].as_str().unwrap().to_string();
    let card = comments(&mai, &post)
        .into_iter()
        .find(|cm| cm["card"]["kind"] == "acp_permission")
        .expect("a permission card Mai can see");
    let e = err(
        &mai,
        json!({"action": "card_action", "target": card["id"], "id": "opt0", "confirmed": true}),
    );
    assert_eq!(e["code"], "forbidden", "{e}");
    assert!(
        e["error"].as_str().unwrap().contains("only the lender"),
        "{e}"
    );
    // Setting the run going herself doesn't answer it either.
    ok(
        &mai,
        json!({"action": "run", "run": r1, "post": post, "agent": "ken", "state": "running"}),
    );
    std::thread::sleep(Duration::from_secs(5));
    assert!(!worker.is_finished());
    until("the node to wait again", || {
        floor_run(&mai, &r1)["state"] == "waiting"
    });
    assert!(!repo.join("notes.txt").exists());
    let bell = ok(&ken, json!({"action": "bellows"}));
    assert!(
        bell.to_string()
            .contains("@mai's agent on your AI asks to use a tool"),
        "{bell}"
    );
    ok(&ken, json!({"action": "sync"}));
    let answered = ok(
        &ken,
        json!({"action": "card_action", "target": card["id"], "id": "opt0", "confirmed": true}),
    );
    assert_eq!(answered["outcome"], "allowed", "{answered}");
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "edited"
    );
    assert_eq!(floor_run(&mai, &r1)["state"], "review");
    std::fs::remove_file(repo.join("notes.txt")).unwrap();
    ok(
        &mac,
        json!({"action": "ai_borrow_done", "run": r1, "ok": true}),
    );

    // 2. read_only: an edit is denied at once, no card, nobody asked.
    let r2 = borrow("SCENARIO:permission Fix the notes again");
    let row = node_run(&mac, &r2);
    let mut gate = ok(&mac, json!({"action": "ai_borrow_check", "run": r2}));
    gate["tools"] = json!("read_only");
    assert_eq!(
        work_lent(&mac, &row, &agent, &cfg, Some(&gate)).unwrap(),
        Outcome::Done
    );
    let run = floor_run(&mai, &r2);
    assert!(result_body(&mai, &run).contains("Edit denied (reject)"));
    assert!(!comments(&mai, run["post"].as_str().unwrap())
        .iter()
        .any(|cm| cm["card"]["kind"] == "acp_permission"));
    ok(
        &mac,
        json!({"action": "ai_borrow_done", "run": r2, "ok": true}),
    );

    // 3. allow_edits: an edit inside the checkout goes ahead.
    let r3 = borrow("SCENARIO:permission Fix the notes once more");
    let row = node_run(&mac, &r3);
    let mut gate = ok(&mac, json!({"action": "ai_borrow_check", "run": r3}));
    gate["tools"] = json!("allow_edits");
    assert_eq!(
        work_lent(&mac, &row, &agent, &cfg, Some(&gate)).unwrap(),
        Outcome::Done
    );
    let body = result_body(&mai, &floor_run(&mai, &r3));
    assert!(body.contains("Edit allowed and made"), "{body}");
    assert!(body.starts_with("_Agent of @mai, on @ken's AI_"), "{body}");
    std::fs::remove_file(repo.join("notes.txt")).unwrap();
    ok(
        &mac,
        json!({"action": "ai_borrow_done", "run": r3, "ok": true}),
    );

    // 4. The time limit: cut off (seconds here, so the test is quick).
    let r4 = borrow("SCENARIO:wait Take your time");
    let row = node_run(&mac, &r4);
    let mut gate = ok(&mac, json!({"action": "ai_borrow_check", "run": r4}));
    gate["max_seconds"] = json!(3);
    assert_eq!(
        work_lent(&mac, &row, &agent, &cfg, Some(&gate)).unwrap(),
        Outcome::Failed
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("cancelled.txt")).unwrap(),
        "session/cancel"
    );
    let run = floor_run(&mai, &r4);
    assert_eq!(run["state"], "failed", "{run}");
    assert_eq!(run["summary"], "Ran past its time limit");
    assert!(result_body(&mai, &run).contains("the limit for this borrowed run"));
}

// ---- Working copies (feature `worktrees`) ----

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Ken",
            "-c",
            "user.email=ken@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Ken's Mac takes runs of the builder Apprentice for Aiko, in a checkout
/// of Ken's; `e2ee` makes the space an encrypted one.
fn a_run_in_a_copy(e2ee: bool) {
    let (url, sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let node = client(&dir, "ken");
    let bot = client(&dir, "builder");
    register(&aiko, &url, "aiko", false);
    register(&node, &url, "ken", false);
    register(&bot, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed", "e2ee": e2ee}),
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
    let repo = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("kens-secret-folder");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-q", "-b", "trunk-of-osaka"]);
    std::fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "-qm", "First"]);
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "stand-in".into(),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: [
                "--exact",
                "tests_acp::acp_stand_in_agent",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ]
            .map(String::from)
            .to_vec(),
            vars: [("ACP_STAND_IN".to_string(), "1".to_string())].into(),
            handles: vec!["builder".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.repos.insert(space.clone(), repo.clone());
    cfg.resolve().unwrap();
    std::fs::write(
        crate::worktree::Config::path(&node),
        json!({"setup": {"command": "echo ready > setup.local"}}).to_string(),
    )
    .unwrap();
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Ken's Mac", "runners": cfg.runners()}),
    );
    if e2ee {
        // Everyone has the key before the run is asked for.
        until("the node to have the key", || {
            for c in [&aiko, &node, &bot] {
                let _ = c.sync(0);
            }
            ok(&node, json!({"action": "e2ee_status", "space": space}))["joined"] == true
        });
    }
    ok(&aiko, json!({"action": "sync"}));
    let id = start(&aiko, &space, "SCENARIO:commit Zanzibar plans");
    let row = node_run(&node, &id);
    assert!(row.get("worktree").is_none_or(Value::is_null));
    assert_eq!(
        work(&node, &row, &cfg.agents[0].clone(), &cfg).unwrap(),
        Outcome::Done
    );

    // Whoever may see the run sees its copy, but not where it is.
    let seen = floor_run(&aiko, &id);
    let body = result_body(&aiko, &seen);
    assert_eq!(
        body.trim(),
        "Committed: true. Told of the branch: true. Setup ran: true.",
        "{seen}"
    );
    let w = &seen["worktree"];
    assert_eq!(w["kind"], "clone", "{seen}");
    assert_eq!(seen["enforced"]["isolation"]["level"], "process", "{seen}");
    assert_eq!(w["base"], "trunk-of-osaka");
    assert_eq!((&w["ahead"], &w["dirty"]), (&json!(1), &json!(1)), "{w}");
    let branch = w["branch"].as_str().unwrap().to_string();
    assert!(branch.starts_with("blastfurnace/"), "{branch}");
    assert_eq!(!branch.contains("zanzibar"), e2ee, "{branch}");
    assert!(w.get("path").is_none() && w.get("include").is_none());
    assert!(
        !serde_json::to_string(&seen)
            .unwrap()
            .contains("kens-secret"),
        "{seen}"
    );
    // What it changed is on its answer, for whoever reads the thread; from
    // an encrypted space no file ever goes to the server.
    let secret = dir.path().join("plain.txt");
    std::fs::write(&secret, "words").unwrap();
    let post = seen["post"].as_str().unwrap().to_string();
    if e2ee {
        assert!(
            err(&aiko, json!({"action": "run_diff", "run": id}))["error"]
                .as_str()
                .unwrap()
                .contains("no diff")
        );
        for r in [
            json!({"action": "comment", "post": post, "body": "x", "files": [secret]}),
            json!({"action": "post", "space": space, "title": "x", "files": [secret]}),
            json!({"action": "file_upload", "local_file": secret, "post": post}),
            json!({"action": "run_check", "run": id, "name": "t", "kind": "test", "status": "pass",
                   "evidence": [{"local_file": secret}]}),
        ] {
            let e = err(&aiko, r);
            // Refused here, before an upload.
            assert!(
                e["error"].as_str().unwrap().contains("nothing was sent"),
                "{e}"
            );
        }
    } else {
        let d = ok(&aiko, json!({"action": "run_diff", "run": id}));
        assert_eq!(
            d["files"],
            json!([
                {"path": "loose.txt", "status": "added", "added": 1, "removed": 0},
                {"path": "work.txt", "status": "added", "added": 1, "removed": 0},
            ]),
            "{d}"
        );
        assert_eq!(d["title"], "2 files, +2 −0");
        assert_eq!(d["comment"], seen["result_comment"]);
        assert!(d["patch"].as_str().unwrap().contains("+work"));
        // An artifact can only name a file that is on its comment.
        let e = err(
            &aiko,
            json!({"action": "run", "run": id, "post": post, "agent": "builder", "state": "done",
                   "artifacts": [{"kind": "diff", "title": "", "comment": seen["request_comment"], "file": d["file"]}]}),
        );
        assert!(
            e["error"].as_str().unwrap().contains("attach the file"),
            "{e}"
        );
    }
    // The branch is in Ken's repository, and his checkout as it was.
    assert_eq!(
        git_in(&repo, &["log", "-1", "--format=%an %s", &branch]),
        "builder Agent work"
    );
    assert_eq!(git_in(&repo, &["status", "--porcelain"]), "");
    assert_eq!(
        git_in(&repo, &["branch", "--show-current"]),
        "trunk-of-osaka"
    );

    // Ken's node knows the folder; an agent there isn't told.
    let mine = floor_run(&node, &id);
    let path = std::path::PathBuf::from(mine["worktree"]["path"].as_str().expect("a path"));
    assert!(path.join("loose.txt").exists());
    assert_eq!(
        node_run_or_none(&node, &id)["worktree"]["path"],
        mine["worktree"]["path"]
    );
    let via_mcp = crate::mcp::handle(
        &node,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "runs", "arguments": {"space": space}}}),
        &Default::default(),
    )
    .unwrap()
    .to_string();
    assert!(via_mcp.contains("trunk-of-osaka"), "{via_mcp}");
    assert!(
        !via_mcp.contains(path.file_name().unwrap().to_str().unwrap()),
        "{via_mcp}"
    );
    // The server never had the path; nor, in an encrypted space, names.
    for e in std::fs::read_dir(sd.path()).unwrap().flatten() {
        if let Ok(b) = std::fs::read(e.path()) {
            let has = |t: &str| b.windows(t.len()).any(|x| x == t.as_bytes());
            assert!(!has("kens-secret"), "{:?}", e.path());
        }
    }
    let raw = crate::tests::http()
        .get(format!("{url}/v1/spaces/{space}/events?since=0&limit=5000"))
        .bearer_auth(aiko.require_session().unwrap().token)
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(raw.contains("run_sandbox") && !raw.contains("kens-secret"));
    assert!(!raw.contains(path.parent().unwrap().to_str().unwrap()));
    assert_eq!(!raw.contains("trunk-of-osaka"), e2ee);
    assert_eq!(!raw.contains(&branch), e2ee);

    // Sent back with remarks on lines: the agent reads them in its ask.
    let back = ok(
        &aiko,
        json!({"action": "run_review", "run": id, "verdict": "send_back", "note": "Nearly.",
               "notes": [{"path": "work.txt", "line": 1, "text": "Say which work."},
                         {"path": "a.txt", "line": 2, "end_line": 4, "side": "old", "text": "Keep this."}]}),
    );
    let ask = comments(&aiko, &post)
        .into_iter()
        .find(|x| x["id"] == back["request_comment"])
        .unwrap();
    assert_eq!(
        ask["body"],
        "@builder Nearly.\n\n`work.txt:1`: Say which work.\n\n`a.txt:2-4` (before the change): Keep this."
    );
    ok(
        &aiko,
        json!({"action": "run_control", "run": id, "do": "stop"}),
    );
    ok(&node, json!({"action": "sync"}));

    // Only Ken, on that node, removes it; and not while there's work in it.
    let e = err(
        &aiko,
        json!({"action": "worktree_remove", "run": id, "discard": true}),
    );
    assert!(e["error"].as_str().unwrap().contains("not found"), "{e}");
    let e = err(&node, json!({"action": "worktree_remove", "run": id}));
    assert_eq!(e["lost"]["untracked"]["files"], json!(["loose.txt"]), "{e}");
    assert_eq!(e["lost"]["unpushed"]["count"], 1, "{e}");
    ok(
        &node,
        json!({"action": "worktree_remove", "run": id, "discard": true}),
    );
    assert!(!path.exists());
    let after = floor_run(&aiko, &id);
    assert_eq!(after["worktree"]["removed"], true, "{after}");
    assert_eq!(after["worktree"]["branch"], branch.as_str());
    assert!(floor_run(&node, &id)["worktree"].get("path").is_none());
}

fn node_run_or_none(node: &Client, run: &str) -> Value {
    ok(node, json!({"action": "runs", "node": "here"}))
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn a_run_works_in_a_copy_that_only_the_nodes_owner_can_find_and_remove() {
    a_run_in_a_copy(false);
}

#[test]
fn an_encrypted_spaces_copy_keeps_its_branch_and_base_from_the_server() {
    a_run_in_a_copy(true);
}

/// Talking to an agent while it works (feature `run.chat`): a question it
/// ends its turn with waits for an answer, and a message sent now cuts
/// its turn short.
#[test]
fn acp_agents_take_messages_and_ask_questions() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    let ken = client(&dir, "ken");
    register(&aiko, &url, "aiko", false);
    register(&ken, &url, "ken", false);
    let node = client(&dir, "builder");
    register(&node, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Chat", "kind": "closed"}),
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
    let repo = dir.path().join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "stand-in".into(),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: vec![
                "--exact".into(),
                "tests_acp::acp_stand_in_agent".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
                "-q".into(),
            ],
            vars: [("ACP_STAND_IN".to_string(), "1".to_string())]
                .into_iter()
                .collect(),
            handles: vec!["builder".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.repos.insert(space.clone(), repo.clone());
    cfg.resolve().unwrap();
    let agent = cfg.agents[0].clone();
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Build Mac", "runners": cfg.runners()}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(&ken, json!({"action": "sync"}));
    let spawn = |row: Value| {
        let (agent, cfg) = (agent.clone(), cfg.clone());
        let dir = dir.path().join("builder");
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work(&node, &row, &agent, &cfg).unwrap()
        })
    };

    // 1. A question: posted, the run waits, an answer carries it on.
    let r1 = start(&aiko, &space, "SCENARIO:ask Make a button");
    let worker = spawn(node_run(&node, &r1));
    until("the question", || {
        // Forge Floor shows needs_approval as waiting.
        floor_run(&aiko, &r1)["state"] == "waiting"
    });
    let run = floor_run(&aiko, &r1);
    let post = run["post"].as_str().unwrap().to_string();
    let q = comments(&aiko, &post)
        .into_iter()
        .find(|cm| cm["card"]["kind"] == "run_question")
        .expect("the question is posted");
    assert!(q["body"].as_str().unwrap().contains("Which colour"), "{q}");
    // Ken isn't who asked or a reviewer: he can't answer.
    err(&ken, json!({"action": "run_say", "run": r1, "text": "Red"}));
    let said = ok(
        &aiko,
        json!({"action": "run_say", "run": r1, "text": "Blue, please."}),
    );
    assert_eq!(said["waiting_question"], true, "{said}");
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r1);
    // Done, waiting for who asked to look (Forge Floor's review).
    assert_eq!(run["state"], "review");
    assert!(
        result_body(&aiko, &run).contains("Done as you said: Blue, please."),
        "{}",
        result_body(&aiko, &run)
    );
    err(
        &aiko,
        json!({"action": "run_say", "run": r1, "text": "Too late"}),
    );

    // 2. A message now: the turn is cancelled and the message is next.
    let r2 = start(&aiko, &space, "SCENARIO:wait Take your time");
    let worker = spawn(node_run(&node, &r2));
    until("the plan to show", || {
        floor_run(&aiko, &r2)["steps"][0]["text"] == "Wait for a long time"
    });
    ok(
        &aiko,
        json!({"action": "run_say", "run": r2, "text": "Stop waiting and finish.", "now": true}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r2);
    assert!(
        result_body(&aiko, &run).contains("Done as you said: Stop waiting and finish."),
        "{}",
        result_body(&aiko, &run)
    );
}

/// A Docker Agent team is one Apprentice: its steps and permission cards
/// say who was at work, and only the lead's last words are the answer.
#[test]
fn a_docker_teams_members_show_in_its_run() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", false);
    let node = client(&dir, "builder");
    register(&node, &url, "builder", true);
    let made = ok(
        &aiko,
        json!({"action": "create_space", "name": "Osaka app", "kind": "closed"}),
    );
    let space = made["space"].as_str().unwrap();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "builder", "role": "agent"}),
    );
    let cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "builder".into(),
            title: Some("Dev team".into()),
            command: Some(std::env::current_exe().unwrap().display().to_string()),
            args: [
                "--exact",
                "tests_acp::acp_stand_in_agent",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ]
            .map(String::from)
            .to_vec(),
            vars: [("ACP_STAND_IN", "1"), ("ACP_NAME", "docker agent")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Build Mac", "runners": cfg.runners(), "accepting": true}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let run = start(&aiko, space, "SCENARIO:team");
    let r = node_run(&node, &run);
    std::thread::scope(|s| {
        let worker = s.spawn(|| work(&node, &r, &cfg.agents[0], &cfg));
        until("the permission request", || {
            floor_run(&aiko, &run)["state"] == "waiting"
        });
        let post = r["post"].as_str().unwrap();
        let card = comments(&aiko, post)
            .into_iter()
            .map(|c| c["card"].clone())
            .find(|c| c["kind"] == "acp_permission")
            .unwrap();
        assert!(
            card["fields"]
                .as_array()
                .unwrap()
                .contains(&json!({"label": "While at work", "value": "builder"})),
            "{card}"
        );
        ok(
            &aiko,
            json!({"action": "run_permission", "run": run, "option": "allow"}),
        );
        assert_eq!(worker.join().unwrap().unwrap(), Outcome::Done);
    });
    let done = floor_run(&aiko, &run);
    let steps: Vec<&str> = done["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        steps,
        ["▸ builder: Write hello.txt", "▸ builder · Write: hello.txt"]
    );
    assert_eq!(result_body(&aiko, &done), "The team finished.");
}
