// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Scion crews end to end: a real server, a person, a node, and a stand-in
//! Scion hub that answers as a real one did (Scion ddc7dc85).

use crate::acp::run::{work, Outcome};
use crate::acp::scion::ScionConfig;
use crate::acp::{AcpConfig, AgentConfig};
use crate::tests::{client, ok, start_server};
use crate::tests_acp::{comments, floor_run, node_run, register, result_body, start, until};
use crate::Client;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Hub {
    agents: Vec<Value>,
    said: Vec<Value>,
    /// Every changing call: "POST path".
    calls: Vec<String>,
    /// Requests still to be answered 503.
    busy: u32,
    clock: u32,
}

impl Hub {
    fn set(&mut self, id: &str, fields: Value) {
        self.clock += 1;
        let at = format!("t{}", self.clock);
        if let Some(a) = self.agents.iter_mut().find(|a| a["id"] == id) {
            for (k, v) in fields.as_object().unwrap() {
                a[k] = v.clone();
            }
            a["lastActivityEvent"] = json!(at);
        }
    }

    fn say(&mut self, id: &str, text: &str) {
        let n = self.said.len();
        self.said.push(
            json!({"id": format!("m{n}"), "senderId": id, "msg": text, "channel": "web", "type": "instruction"}),
        );
    }

    fn add(&mut self, id: &str, name: &str, ancestry: Value) {
        self.agents.push(
            json!({"id": id, "name": name, "phase": "running", "activity": "thinking",
                                "ancestry": ancestry, "message": "", "lastActivityEvent": "t0"}),
        );
    }

    fn answer(&mut self, method: &str, target: &str, body: Value) -> (u16, Value) {
        if self.busy > 0 {
            self.busy -= 1;
            return (503, json!({"error": {"message": "busy"}}));
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let path = path.trim_start_matches("/api/v1/").to_string();
        if method == "POST" {
            self.calls.push(path.clone());
        }
        let p: Vec<&str> = path.split('/').collect();
        match (method, p.as_slice()) {
            ("GET", ["auth", "me"]) => (
                200,
                json!({"id": "u1", "email": "aiko@example.com", "credentialScope": "project:p1"}),
            ),
            ("GET", ["projects", "p1"]) => (200, json!({"id": "p1", "slug": "crew"})),
            ("POST", ["projects", "p1", "agents"]) => {
                let name = body["name"].as_str().unwrap().to_string();
                if self.agents.iter().any(|a| a["name"] == name.as_str()) {
                    return (409, json!({"error": {"message": "taken"}}));
                }
                let id = format!("a{}", self.agents.len());
                self.add(&id, &name, json!(["u1"]));
                let task = body["task"].as_str().unwrap();
                assert!(
                    task.contains("scion message 'user:aiko@example.com'"),
                    "{task}"
                );
                if task.contains("SCENARIO:crew") {
                    self.busy = 2;
                    self.add("b1", "builder", json!(["u1", id]));
                    self.set(
                        "b1",
                        json!({"activity": "completed", "taskSummary": "Built it"}),
                    );
                    self.say(&id, "Starting a builder.");
                    // The hub's own notices aren't the lead's words.
                    self.said.push(json!({"id": "n1", "senderId": id, "msg": "builder COMPLETED", "channel": ""}));
                    self.say(&id, "RESULT\nThe crew built it.");
                    self.say(&id, "Second part.");
                    self.set(&id, json!({"activity": "completed", "taskSummary": "Done"}));
                } else if task.contains("SCENARIO:ask") {
                    self.say(&id, "Pick a colour");
                    self.set(
                        &id,
                        json!({"activity": "waiting_for_input", "message": "Pick a colour"}),
                    );
                } else if task.contains("SCENARIO:broken") {
                    self.set(&id, json!({"phase": "error", "message": "no such image"}));
                }
                (
                    201,
                    json!({"agent": self.agents.iter().find(|a| a["id"] == id.as_str())}),
                )
            }
            ("GET", ["projects", "p1", "agents"]) => {
                let lead = query
                    .split('&')
                    .find_map(|q| q.strip_prefix("ancestorId="))
                    .unwrap_or("");
                let all: Vec<&Value> = self
                    .agents
                    .iter()
                    .filter(|a| a["ancestry"].as_array().unwrap().iter().any(|x| x == lead))
                    .collect();
                (200, json!({"agents": all}))
            }
            ("GET", ["agents", id]) => match self.agents.iter().find(|a| a["id"] == *id) {
                Some(a) => (200, a.clone()),
                None => (404, json!({"error": {"message": "no agent"}})),
            },
            ("POST", ["agents", id, "message"]) => {
                let text = body["message"].as_str().unwrap();
                self.say(id, &format!("RESULT\nAs you said: {text}"));
                self.set(id, json!({"activity": "completed", "message": ""}));
                (200, json!({"status": "delivered"}))
            }
            ("POST", ["agents", id, "stop"]) => {
                if self
                    .agents
                    .iter()
                    .any(|a| a["id"] == *id && a["name"] == "stubborn")
                {
                    return (403, json!({"error": {"message": "not yours"}}));
                }
                self.set(id, json!({"phase": "stopped"}));
                (200, json!({}))
            }
            ("POST", ["agents", id, "suspend"]) => {
                self.set(id, json!({"phase": "suspended"}));
                (200, json!({}))
            }
            ("POST", ["agents", _, _]) => (200, json!({})),
            ("GET", ["conversations"]) => {
                let all: Vec<Value> = self
                    .agents
                    .iter()
                    .map(|a| json!({"id": format!("c-{}", a["id"].as_str().unwrap()), "dmPeer": {"id": a["id"]}}))
                    .collect();
                (200, json!({"conversations": all}))
            }
            ("GET", ["conversations", c, "watch"]) => {
                let from = query
                    .split('&')
                    .find_map(|q| q.strip_prefix("cursor="))
                    .map_or(0, |n| n.parse::<usize>().unwrap());
                let id = c.trim_start_matches("c-");
                let events: Vec<Value> = self.said[from..]
                    .iter()
                    .filter(|m| m["senderId"] == id)
                    .map(|m| json!({"data": m}))
                    .collect();
                (
                    200,
                    json!({"events": events, "nextCursor": self.said.len().to_string(), "hasMore": false}),
                )
            }
            _ => (
                404,
                json!({"error": {"message": format!("no {method} {path}")}}),
            ),
        }
    }
}

fn start_hub() -> (String, Arc<Mutex<Hub>>) {
    let hub = Arc::new(Mutex::new(Hub::default()));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let h = hub.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, h) = (s.unwrap(), h.clone());
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut words = line.split(' ');
                let method = words.next().unwrap_or("").to_string();
                let target = words.next().unwrap_or("").to_string();
                let (mut len, mut signed) = (0, false);
                loop {
                    let mut head = String::new();
                    if r.read_line(&mut head).unwrap_or(0) <= 2 {
                        break;
                    }
                    let head = head.trim().to_ascii_lowercase();
                    if let Some(n) = head.strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                    signed |= head == "authorization: bearer scion_pat_test";
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let (code, v) = match signed {
                    true => h.lock().unwrap().answer(
                        &method,
                        &target,
                        serde_json::from_slice(&body).unwrap_or_default(),
                    ),
                    false => (401, json!({"error": {"message": "invalid access token"}})),
                };
                let v = v.to_string();
                let _ = write!(
                    s,
                    "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}",
                    v.len()
                );
            });
        }
    });
    (url, hub)
}

#[test]
fn a_scion_crew_is_one_apprentice() {
    // Read by this test's runs only.
    std::env::set_var("TEST_SCION_TOKEN", "scion_pat_test");
    let (hub_url, hub) = start_hub();
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    register(&aiko, &url, "aiko", false);
    let node = client(&dir, "builder");
    register(&node, &url, "builder", true);
    let space = ok(
        &aiko,
        json!({"action": "create_space", "name": "Crew", "kind": "closed"}),
    )["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "builder", "role": "agent"}),
    );
    let mut cfg = AcpConfig {
        agents: vec![AgentConfig {
            name: "crew".into(),
            scion: Some(ScionConfig {
                hub: hub_url,
                token_env: "TEST_SCION_TOKEN".into(),
                ..Default::default()
            }),
            handles: vec!["builder".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.resolve().unwrap();
    // Nothing of this node's goes with a crew.
    let mut wrong = cfg.clone();
    wrong.agents[0].command = Some("claude".into());
    assert!(wrong.resolve().is_err());
    ok(&node, json!({"action": "sync"}));
    ok(
        &node,
        json!({"action": "offer_node", "name": "Scion box", "runners": cfg.runners()}),
    );
    ok(&aiko, json!({"action": "sync"}));
    let spawn = |run: &str, token: &str| {
        let row = node_run(&node, run);
        let (mut agent, cfg) = (cfg.agents[0].clone(), cfg.clone());
        agent.scion.as_mut().unwrap().token_env = token.into();
        let dir = dir.path().join("builder");
        std::thread::spawn(move || {
            let node = Client::open(&dir, &[3u8; 32]).unwrap();
            work(&node, &row, &agent, &cfg).unwrap()
        })
    };
    let good = "TEST_SCION_TOKEN";

    // 0. Off until a server admin accepts Scion's word for its containers:
    // refused, and nothing starts there.
    let r0 = start(&aiko, &space, "SCENARIO:crew Not yet");
    assert_eq!(spawn(&r0, good).join().unwrap(), Outcome::Failed);
    assert!(hub.lock().unwrap().calls.is_empty());
    let why = floor_run(&aiko, &r0).to_string();
    assert!(why.contains("allow_scion"), "{why}");
    let st = ok(
        &aiko,
        json!({"action": "isolation_set", "allow_scion": true}),
    );
    assert_eq!(st["allow_scion"], true);
    assert!(st["warning"].as_str().unwrap().contains("Scion"), "{st}");

    // 1. A crew: each agent a step, the answer from RESULT on, and a hub
    // that is busy for a moment doesn't end the run.
    let r1 = start(&aiko, &space, "SCENARIO:crew Build it");
    assert_eq!(spawn(&r1, good).join().unwrap(), Outcome::Done);
    let run = floor_run(&aiko, &r1);
    assert_eq!(run["state"], "review", "{run}");
    let answer = result_body(&aiko, &run);
    assert!(
        answer.contains("The crew built it.\n\nSecond part."),
        "{answer}"
    );
    assert!(
        !answer.contains("RESULT") && !answer.contains("COMPLETED"),
        "{answer}"
    );
    let steps = run["steps"].to_string();
    assert!(
        steps.contains("builder · Built it") && steps.contains("Starting a builder."),
        "{steps}"
    );
    assert_eq!(run["enforced"]["isolation"]["backend"], "scion", "{run}");
    assert_eq!(run["enforced"]["network"], "open", "{run}");
    // Kept in Scion, not working.
    assert!(hub
        .lock()
        .unwrap()
        .agents
        .iter()
        .all(|a| a["phase"] == "suspended"));

    // 2. A question without a question mark waits for the answer.
    let r2 = start(&aiko, &space, "SCENARIO:ask Paint it");
    let worker = spawn(&r2, good);
    until("the question", || {
        floor_run(&aiko, &r2)["state"] == "waiting"
    });
    ok(
        &aiko,
        json!({"action": "run_say", "run": r2, "text": "Blue."}),
    );
    assert_eq!(worker.join().unwrap(), Outcome::Done);
    let answer = result_body(&aiko, &floor_run(&aiko, &r2));
    assert!(
        answer.contains("As you said:") && answer.contains("Blue."),
        "{answer}"
    );

    // 3. Stopping reaches everyone; who can't be stopped is named.
    let r3 = start(&aiko, &space, "SCENARIO:wait Take your time");
    let worker = spawn(&r3, good);
    until("the lead", || {
        floor_run(&aiko, &r3)["steps"]
            .to_string()
            .contains("working")
    });
    let lead = {
        let mut h = hub.lock().unwrap();
        let lead = h.agents.last().unwrap()["id"].clone();
        h.add("b2", "helper", json!(["u1", lead]));
        h.add("b3", "stubborn", json!(["u1", lead, "b2"]));
        lead
    };
    ok(
        &aiko,
        json!({"action": "run_control", "run": r3, "do": "stop"}),
    );
    worker.join().unwrap();
    {
        let h = hub.lock().unwrap();
        for a in &h.agents {
            if a["id"] == lead || a["id"] == "b2" {
                assert_eq!(a["phase"], "stopped", "{a}");
            }
        }
        // The lead first, so it starts nobody new.
        let stops: Vec<&String> = h.calls.iter().filter(|c| c.ends_with("/stop")).collect();
        assert_eq!(
            *stops[0],
            format!("agents/{}/stop", lead.as_str().unwrap()),
            "{stops:?}"
        );
    }
    let post = floor_run(&aiko, &r3)["post"].as_str().unwrap().to_string();
    assert!(
        comments(&aiko, &post).iter().any(|c| {
            let b = c["body"].as_str().unwrap_or("");
            b.contains("Couldn't stop") && b.contains("stubborn") && !b.contains("helper")
        }),
        "{:?}",
        comments(&aiko, &post)
    );

    // 4. A lead that breaks, and a missing token, say why.
    for (ask, token, why) in [
        ("SCENARIO:broken Go", good, "no such image"),
        (
            "SCENARIO:crew Go",
            "TEST_SCION_NO_TOKEN",
            "TEST_SCION_NO_TOKEN",
        ),
    ] {
        let r = start(&aiko, &space, ask);
        assert_eq!(spawn(&r, token).join().unwrap(), Outcome::Failed);
        let run = floor_run(&aiko, &r);
        assert_eq!(run["state"], "failed", "{run}");
        let post = run["post"].as_str().unwrap();
        assert!(
            comments(&aiko, post)
                .iter()
                .any(|c| c["body"].as_str().unwrap_or("").contains(why)),
            "{why}: {:?}",
            comments(&aiko, post)
        );
    }

    // 5. Scion's containers can't be held offline from here: refused, and
    // nothing starts there.
    let before = hub.lock().unwrap().calls.len();
    ok(
        &aiko,
        json!({"action": "agent_policy_set", "agent": "@builder", "space": space, "network": "none"}),
    );
    let r = start(&aiko, &space, "SCENARIO:crew Offline");
    assert_eq!(spawn(&r, good).join().unwrap(), Outcome::Failed);
    assert_eq!(hub.lock().unwrap().calls.len(), before);
}
