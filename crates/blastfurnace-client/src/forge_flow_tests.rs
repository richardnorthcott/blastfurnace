// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end, against stand-in forge APIs: stacked changes and merging
//! a stack, the merge queue, agent change swarms, and releases.

use crate::tests::{client, comment_bodies, err, ok, start_server, tiny_server, Handler};
use crate::Client;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Shared<T> = Arc<Mutex<T>>;

/// A stand-in forge: Gitea under /api/v1, GitHub under /api/v3 (and
/// GraphQL at /api/graphql). Pull requests live in `prs` by number; a
/// merge of an open, mergeable one without `fail_merge` marks it merged.
/// Commit statuses are `success` unless `statuses` says otherwise. Every
/// request is logged.
struct Forge {
    url: String,
    prs: Shared<Value>,
    queue_rule: Shared<bool>,
    seen: Shared<Vec<Value>>,
}

fn mock_forge() -> Forge {
    let prs: Shared<Value> = Arc::new(Mutex::new(json!({})));
    let statuses: Shared<Value> = Arc::new(Mutex::new(
        json!({"stand-in": "statuses default to success"}),
    ));
    let queue_rule = Arc::new(Mutex::new(false));
    let seen: Shared<Vec<Value>> = Arc::new(Mutex::new(vec![]));
    let (p2, st2, q2, s2) = (
        prs.clone(),
        statuses.clone(),
        queue_rule.clone(),
        seen.clone(),
    );
    let handler: Arc<Handler> = Arc::new(move |method, path, headers, body| {
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        s2.lock()
            .unwrap()
            .push(json!({"method": method, "path": path,
            "auth": headers.get("authorization").cloned().unwrap_or_default(), "body": body}));
        let j = |code: u16, v: Value| (code, vec![], v.to_string());
        if path == "/api/graphql" {
            let q = body["query"].as_str().unwrap_or("");
            return if q.contains("enqueuePullRequest") {
                j(
                    200,
                    json!({"data": {"enqueuePullRequest": {"mergeQueueEntry": {"position": 1}}}}),
                )
            } else {
                j(
                    200,
                    json!({"data": {"dequeuePullRequest": {"mergeQueueEntry": {"id": "MQE_1"}}}}),
                )
            };
        }
        let github = path.starts_with("/api/v3/");
        let rest = path[7..].split('?').next().unwrap_or("").to_string();
        let parts: Vec<&str> = rest.split('/').collect();
        // /repos/{o}/{r}/…
        if parts.len() < 5 || parts[1] != "repos" {
            return j(404, json!({"message": "no such route"}));
        }
        let repo = format!("{}/{}", parts[2], parts[3]);
        match (
            method,
            parts[4],
            parts.get(5).copied(),
            parts.get(6).copied(),
        ) {
            ("GET", "rules", Some("branches"), _) => {
                return if *q2.lock().unwrap() {
                    j(200, json!([{"type": "merge_queue", "parameters": {}}]))
                } else {
                    j(200, json!([]))
                };
            }
            ("POST", "releases", None, _) => {
                let tag = body["tag_name"].as_str().unwrap_or("");
                return j(
                    201,
                    json!({"id": 5, "tag_name": tag,
                    "html_url": format!("https://git.example/{repo}/releases/tag/{tag}")}),
                );
            }
            ("GET", "commits", Some(sha), Some("status")) => {
                let st = st2.lock().unwrap()[sha]
                    .as_str()
                    .unwrap_or("success")
                    .to_string();
                return j(200, json!({"state": st, "total_count": 1}));
            }
            ("GET", "commits", Some(_), Some("check-runs")) => {
                return j(200, json!({"total_count": 0, "check_runs": []}));
            }
            ("PATCH", "issues", Some(n), None) => {
                if let Some(pr) = p2.lock().unwrap().get_mut(n) {
                    pr["state"] = body["state"].clone();
                }
                return j(200, json!({"number": n}));
            }
            _ => {}
        }
        if parts[4] != "pulls" || parts.len() < 6 {
            return j(404, json!({"message": "no such route"}));
        }
        let n = parts[5];
        let mut prs = p2.lock().unwrap();
        let Some(pr) = prs.get_mut(n) else {
            return j(404, json!({"message": "not found"}));
        };
        match (method, parts.get(6).copied()) {
            ("GET", None) => j(200, pr.clone()),
            ("PATCH", None) => {
                pr["base"]["ref"] = body["base"].clone();
                j(200, pr.clone())
            }
            ("PUT" | "POST", Some("merge")) => {
                if pr["state"] != "open" || pr["merged"] == true || pr["mergeable"] == false {
                    return j(405, json!({"message": "Pull Request is not mergeable"}));
                }
                if pr["fail_merge"] == true {
                    return j(
                        409,
                        json!({"message": "Required status check \"ci\" is expected"}),
                    );
                }
                pr["state"] = json!("closed");
                pr["merged"] = json!(true);
                if github {
                    j(200, json!({"sha": format!("m3rg3d{n}"), "merged": true}))
                } else {
                    (200, vec![], String::new())
                }
            }
            ("POST", Some("reviews")) => j(200, json!({"id": 77})),
            _ => j(404, json!({"message": "no such route"})),
        }
    });
    Forge {
        url: tiny_server(handler),
        prs,
        queue_rule,
        seen,
    }
}

/// A 40-character commit id for pull request `n`.
fn sha(n: i64) -> String {
    format!("{n:0>40}")
}

impl Forge {
    /// A pull request as the forge answers it.
    fn add(&self, n: i64, head: &str, base: &str) {
        self.prs.lock().unwrap()[n.to_string()] = json!({
            "number": n, "state": "open", "merged": false, "mergeable": true, "node_id": format!("PR_{n}"),
            "head": {"ref": head, "sha": sha(n), "repo": {"full_name": "enfour/butter"}},
            "base": {"ref": base, "repo": {"full_name": "enfour/butter"}}});
    }

    fn set(&self, n: i64, k: &str, v: Value) {
        self.prs.lock().unwrap()[n.to_string()][k] = v;
    }

    fn calls(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }

    /// The writes (not reads) since `from`, as "METHOD path".
    fn writes(&self, from: usize) -> Vec<String> {
        self.calls()[from..]
            .iter()
            .filter(|c| c["method"] != "GET")
            .map(|c| {
                format!(
                    "{} {}",
                    c["method"].as_str().unwrap(),
                    c["path"].as_str().unwrap()
                )
            })
            .collect()
    }
}

fn sign(secret: &str, raw: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(raw.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// A connected forge: where to deliver, and how.
struct Hook {
    base: String,
    path: String,
    secret: String,
    github: bool,
}

impl Hook {
    fn deliver(&self, event: &str, body: &Value) {
        let raw = body.to_string();
        let sig = sign(&self.secret, &raw);
        let mut req = crate::tests::http()
            .post(format!("{}{}", self.base, self.path))
            .header("content-type", "application/json")
            .body(raw);
        req = if self.github {
            req.header("x-github-event", event)
                .header("x-hub-signature-256", format!("sha256={sig}"))
        } else {
            req.header("x-gitea-event", event)
                .header("x-gitea-signature", sig)
        };
        let st = req.send().unwrap().status();
        assert_eq!(st, 200, "{event} {body}");
    }

    fn pr(&self, action: &str, n: i64, head: &str, base: &str, body: &str, extra: Value) {
        let mut pr = json!({"number": n, "title": format!("Change {n}"), "html_url": format!("https://git.example/pulls/{n}"),
            "user": {"login": "ken"}, "head": {"ref": head, "sha": sha(n)}, "base": {"ref": base}, "merged": false, "body": body});
        for (k, v) in extra.as_object().unwrap() {
            pr[k] = v.clone();
        }
        self.deliver(
            "pull_request",
            &json!({"action": action, "number": n, "repository": {"full_name": "enfour/butter"},
                "sender": {"login": "ken"}, "pull_request": pr}),
        );
    }

    fn status(&self, n: i64, state: &str) {
        self.deliver(
            "status",
            &json!({"sha": sha(n), "state": state, "context": "ci", "target_url": "",
                "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ci"}}),
        );
    }
}

/// Aiko, a space "Butter" with the forge connected (Gitea or GitHub)
/// through a connection token.
fn setup(url: &str, dir: &tempfile::TempDir, forge: &Forge, kind: &str) -> (Client, String, Hook) {
    let aiko = client(dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = connect(&aiko, url, &space, forge, kind, "enfour/butter");
    (aiko, space, hook)
}

fn connect(c: &Client, url: &str, space: &str, forge: &Forge, kind: &str, repo: &str) -> Hook {
    let h = ok(
        c,
        json!({"action": "connect_forge", "space": space, "forge": kind, "repo_url": format!("{}/{repo}", forge.url)}),
    );
    ok(
        c,
        json!({"action": "forge_connection_token", "hook": h["id"], "token": "connection-token-1"}),
    );
    let hook_url = h["url"].as_str().unwrap();
    Hook {
        base: url.to_string(),
        path: hook_url[hook_url.find("/hooks/").unwrap()..].to_string(),
        secret: h["secret"].as_str().unwrap().to_string(),
        github: kind == "github",
    }
}

fn post_titled(c: &Client, space: &str, title: &str) -> String {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "feed", "space": space}))
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == title)
        .unwrap_or_else(|| panic!("no post {title}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn card(c: &Client, post: &str) -> Value {
    ok(c, json!({"action": "sync"}));
    ok(c, json!({"action": "tree", "post": post}))["card"]["card"].clone()
}

fn field(card: &Value, label: &str) -> String {
    card["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .map(|f| f["value"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

fn action_ids(card: &Value) -> Vec<String> {
    card["actions"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| x["id"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Waits (up to 20 s) for `f` to hold.
fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn agent(dir: &tempfile::TempDir, url: &str, aiko: &Client, space: &str, handle: &str) -> Client {
    let a = client(dir, handle);
    ok(
        &a,
        json!({"action": "register", "server": url, "handle": handle, "name": handle, "password": "correct horse battery", "agent": true}),
    );
    ok(aiko, json!({"action": "sync"}));
    ok(
        aiko,
        json!({"action": "add_member", "space": space, "handle": handle, "role": "agent"}),
    );
    a
}

#[test]
fn stacks_show_in_one_post_and_merge_bottom_up() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "gitea");
    // #1 on main, #2 on #1, #3 on #2; #4 on its own.
    for (n, head, base) in [
        (1, "stack/a", "main"),
        (2, "stack/b", "stack/a"),
        (3, "stack/c", "stack/b"),
        (4, "solo", "main"),
    ] {
        forge.add(n, head, base);
        hook.pr("opened", n, head, base, "", json!({}));
    }
    forge.set(3, "fail_merge", json!(true));
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));

    let stacks = ok(&aiko, json!({"action": "stacks", "space": space}));
    assert_eq!(stacks.as_array().unwrap().len(), 1, "{stacks}");
    let st = &stacks[0];
    assert_eq!(st["post"], post(1).as_str());
    assert_eq!(st["via"], "branch");
    assert_eq!(st["repo"], "enfour/butter");
    assert_eq!(st["space_name"], "Butter");
    let nums: Vec<i64> = st["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["number"].as_i64().unwrap())
        .collect();
    assert_eq!(nums, [1, 2, 3]);
    assert_eq!(st["changes"][1]["on"], post(1).as_str());
    assert_eq!(st["changes"][2]["base"], "stack/b");

    // The bottom change's post is the stack's post.
    let c1 = card(&aiko, &post(1));
    assert_eq!(c1["kind"], "stack", "{c1}");
    assert_eq!(field(&c1, "State"), "Open");
    assert_eq!(field(&c1, "Stack"), "3 changes, bottom first");
    assert_eq!(field(&c1, "1. #1"), "Change 1 · open");
    assert_eq!(field(&c1, "3. #3"), "Change 3 · open");
    assert_eq!(
        action_ids(&c1),
        [
            "comment",
            "approve",
            "request_changes",
            "merge",
            "merge_stack",
            "label",
            "close"
        ]
    );
    let ms = c1["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "merge_stack")
        .unwrap();
    assert_eq!(
        ms["params"],
        json!({"do": "merge_stack", "confirm": true, "post": post(1)})
    );
    // The others keep their own cards, saying where they sit.
    let c2 = card(&aiko, &post(2));
    assert_eq!(c2["kind"], "pull_request");
    assert_eq!(
        field(&c2, "Stack"),
        format!("2 of 3 in the stack on #1 ({})", post(1))
    );
    assert!(action_ids(&c2).contains(&"approve".to_string()));
    let c4 = card(&aiko, &post(4));
    assert_eq!(c4["kind"], "pull_request");
    assert_eq!(field(&c4, "Stack"), "");

    // Reviewed piece by piece; checks and reviews show on the stack.
    ok(
        &aiko,
        json!({"action": "card_action", "target": post(2), "id": "approve", "confirmed": true}),
    );
    hook.status(1, "success");
    let c1 = card(&aiko, &post(1));
    assert_eq!(field(&c1, "1. #1"), "Change 1 · open · checks passed");
    assert_eq!(field(&c1, "2. #2"), "Change 2 · open · approved");

    // Merging the stack needs a yes, from the card or as an action.
    let before = forge.calls().len();
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": post(1), "id": "merge_stack"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(2), "do": "merge_stack"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("3 pull requests in order (#1, #2, #3)"),
        "{e}"
    );
    assert_eq!(forge.calls().len(), before, "nothing reached the forge");

    // Bottom up; each next one moved onto main first; #3's merge fails.
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": post(1), "id": "merge_stack", "confirmed": true, "method": "squash"}),
    );
    assert_eq!(r["ok"], false, "{r}");
    let merged: Vec<i64> = r["merged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["number"].as_i64().unwrap())
        .collect();
    assert_eq!(merged, [1, 2], "{r}");
    assert_eq!(r["failed"]["number"], 3);
    assert!(
        r["failed"]["error"]
            .as_str()
            .unwrap()
            .contains("Required status check"),
        "{r}"
    );
    assert_eq!(r["skipped"], json!([]));
    assert_eq!(
        forge.writes(before),
        [
            "POST /api/v1/repos/enfour/butter/pulls/1/merge",
            "PATCH /api/v1/repos/enfour/butter/pulls/2",
            "POST /api/v1/repos/enfour/butter/pulls/2/merge",
            "PATCH /api/v1/repos/enfour/butter/pulls/3",
            "POST /api/v1/repos/enfour/butter/pulls/3/merge",
        ]
    );
    let calls = forge.calls();
    let patch = calls[before..]
        .iter()
        .find(|c| c["method"] == "PATCH")
        .unwrap();
    assert_eq!(patch["body"], json!({"base": "main"}));
    let merge1 = calls[before..]
        .iter()
        .find(|c| c["path"] == "/api/v1/repos/enfour/butter/pulls/1/merge")
        .unwrap();
    assert_eq!(merge1["body"]["Do"], "squash");

    // The stack is gone: #1 and #2 merged, #3 stands alone.
    let c1 = card(&aiko, &post(1));
    assert_eq!(c1["kind"], "pull_request", "{c1}");
    assert_eq!(field(&c1, "State"), "Merged");
    assert_eq!(field(&c1, "Stack"), "");
    assert!(comment_bodies(&aiko, &post(1)).iter().any(|b| b.contains(
        "Aiko merged the stack from Blastfurnace (squash); merged #1, #2; stopped at #3"
    )));
    assert_eq!(field(&card(&aiko, &post(2)), "State"), "Merged");
    assert_eq!(field(&card(&aiko, &post(3)), "Stack"), "");
    assert_eq!(ok(&aiko, json!({"action": "stacks"})), json!([]));
    let e = err(
        &aiko,
        json!({"action": "forge_action", "post": post(3), "do": "merge_stack", "confirmed": true}),
    );
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("isn't part of a stack"),
        "{e}"
    );

    // jj stacks: two pull requests on main whose jj changes sit one on
    // the other.
    forge.add(5, "jj/p", "main");
    forge.add(6, "jj/q", "main");
    hook.pr("opened", 5, "jj/p", "main", "", json!({}));
    hook.pr("opened", 6, "jj/q", "main", "", json!({}));
    let sess = aiko.session().unwrap().unwrap();
    let (lower, upper) = (
        "kkkkllllmmmmnnnnooooppppqqqqrrrr",
        "sssstttuuuuvvvvwwwwxxxxyyyyzzzzk",
    );
    let r: Value = crate::tests::http()
        .put(format!("{url}/v1/changes"))
        .bearer_auth(&sess.token)
        .json(&json!({"repo": "enfour/butter", "changes": [
            {"change": lower, "commit": sha(5), "title": "Lower", "parent": ""},
            {"change": upper, "commit": sha(6), "title": "Upper", "parent": lower}]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(r["linked"], 2, "{r}");
    let stacks = ok(&aiko, json!({"action": "stacks", "repo": "enfour/butter"}));
    assert_eq!(stacks[0]["via"], "change", "{stacks}");
    assert_eq!(stacks[0]["changes"][0]["number"], 5);
    assert_eq!(stacks[0]["changes"][1]["number"], 6);
    // The cards follow at the next word from the forge.
    hook.status(6, "pending");
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(card(&aiko, &post(5))["kind"], "stack");
}

#[test]
fn the_merge_queue_waits_for_checks_and_drops_conflicts() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "gitea");
    for n in 1..=5 {
        forge.add(n, &format!("feature/{n}"), "main");
        hook.pr("opened", n, &format!("feature/{n}"), "main", "", json!({}));
    }
    // #2 will conflict once #1 is in.
    forge.set(2, "mergeable", json!(false));
    hook.status(1, "pending");
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));

    let r = ok(
        &aiko,
        json!({"action": "queue_add", "post": post(1), "method": "squash"}),
    );
    assert_eq!(r["mode"], "server", "{r}");
    assert_eq!(r["position"], 1);
    ok(&aiko, json!({"action": "queue_add", "post": post(2)}));
    let r = ok(
        &aiko,
        json!({"action": "forge_action", "post": post(3), "do": "queue_add"}),
    );
    assert_eq!(r["position"], 3);
    let e = err(&aiko, json!({"action": "queue_add", "post": post(3)}));
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("already in the merge queue"),
        "{e}"
    );
    let e = err(
        &aiko,
        json!({"action": "queue_add", "post": post(4), "method": "octopus"}),
    );
    assert!(e["error"].as_str().unwrap().contains("method is"), "{e}");

    let q = ok(&aiko, json!({"action": "merge_queue", "space": space}));
    assert_eq!(q.as_array().unwrap().len(), 1, "{q}");
    let items = q[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["number"], 1);
    assert_eq!(items[0]["state"], "queued");
    assert_eq!(items[0]["checks"], "pending");
    assert_eq!(items[0]["method"], "squash");
    assert_eq!(items[0]["added_by"], "aiko");
    assert_eq!(q[0]["repo"], "enfour/butter");
    ok(&aiko, json!({"action": "sync"}));
    assert!(comment_bodies(&aiko, &post(1))
        .iter()
        .any(|b| b == "Aiko added this to the merge queue (squash); 1 of 1"));

    // Checks pending: nothing is merged.
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert!(forge.writes(0).is_empty(), "{:?}", forge.writes(0));

    // Taken out while waiting.
    ok(&aiko, json!({"action": "queue_add", "post": post(4)}));
    let r = ok(&aiko, json!({"action": "queue_remove", "post": post(4)}));
    assert_eq!(r["queue"]["items"].as_array().unwrap().len(), 3, "{r}");
    err(&aiko, json!({"action": "queue_remove", "post": post(4)}));

    // Checks pass: #1 merges, #2 conflicts and is dropped, #3 merges.
    hook.status(1, "success");
    wait_for("the queue to empty", || {
        ok(&aiko, json!({"action": "merge_queue", "space": space}))[0]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    });
    assert_eq!(
        forge.writes(0),
        [
            "POST /api/v1/repos/enfour/butter/pulls/1/merge",
            "POST /api/v1/repos/enfour/butter/pulls/3/merge",
        ]
    );
    let merge1 = forge
        .calls()
        .into_iter()
        .find(|c| c["path"] == "/api/v1/repos/enfour/butter/pulls/1/merge")
        .unwrap();
    assert_eq!(merge1["body"]["Do"], "squash");
    // #2 and #3 had no checks recorded: the forge was asked.
    assert!(forge
        .calls()
        .iter()
        .any(|c| c["path"] == format!("/api/v1/repos/enfour/butter/commits/{}/status", sha(3))));
    let q = ok(
        &aiko,
        json!({"action": "merge_queue", "repo": "enfour/butter"}),
    );
    let recent = q[0]["recent"].as_array().unwrap();
    let state_of = |n: i64| {
        recent
            .iter()
            .find(|i| i["number"] == n)
            .map(|i| {
                (
                    i["state"].as_str().unwrap().to_string(),
                    i["reason"].clone(),
                )
            })
            .unwrap()
    };
    assert_eq!(state_of(1).0, "merged");
    assert_eq!(state_of(3).0, "merged");
    assert_eq!(state_of(4).0, "removed");
    let (st, why) = state_of(2);
    assert_eq!(st, "dropped");
    assert!(why.as_str().unwrap().contains("conflicts"), "{why}");
    ok(&aiko, json!({"action": "sync"}));
    let notes = comment_bodies(&aiko, &post(2));
    assert!(
        notes.iter().any(
            |b| b.starts_with("Dropped from the merge queue: it conflicts")
                && b.contains("No fixer agent is set")
        ),
        "{notes:?}"
    );
    assert!(comment_bodies(&aiko, &post(1))
        .iter()
        .any(|b| b == "Merged by the merge queue"));
    assert_eq!(card(&aiko, &post(3))["fields"][0]["value"], "Merged");

    // With a fixer agent, a failing check asks it for a run.
    let _fixer = agent(&dir, &url, &aiko, &space, "fixbot");
    let e = err(
        &aiko,
        json!({"action": "forge_settings", "space": space, "fixer": "aiko"}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("isn't an agent"),
        "{e}"
    );
    let st = ok(
        &aiko,
        json!({"action": "forge_settings", "space": space, "fixer": "fixbot"}),
    );
    assert_eq!(st["fixer"], "fixbot", "{st}");
    assert_eq!(st["anchors"], false);
    hook.status(5, "failure");
    ok(&aiko, json!({"action": "queue_add", "post": post(5)}));
    wait_for("#5 to be dropped", || {
        ok(&aiko, json!({"action": "merge_queue", "space": space}))[0]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    });
    ok(&aiko, json!({"action": "sync"}));
    let notes = comment_bodies(&aiko, &post(5));
    assert!(
        notes.iter().any(|b| b
            == &format!(
                "Dropped from the merge queue: checks failed on `{}`.",
                &sha(5)[..10]
            )),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|b| b.starts_with("@fixbot the merge queue dropped this")),
        "{notes:?}"
    );
    let tree = ok(&aiko, json!({"action": "tree", "post": post(5)}));
    let runs = tree["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{tree}");
    assert_eq!(runs[0]["state"], "queued");
    assert_eq!(runs[0]["agent"]["handle"], "fixbot");
}

#[test]
fn github_merge_queue_is_used_when_the_branch_has_one() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "github");
    *forge.queue_rule.lock().unwrap() = true;
    forge.add(8, "feature/8", "main");
    hook.pr("opened", 8, "feature/8", "main", "", json!({}));
    forge.add(9, "feature/9", "main");
    hook.pr("opened", 9, "feature/9", "main", "", json!({}));
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));
    let r = ok(&aiko, json!({"action": "queue_add", "post": post(8)}));
    assert_eq!(r["mode"], "github", "{r}");
    let calls = forge.calls();
    let gql = calls.iter().find(|c| c["path"] == "/api/graphql").unwrap();
    assert!(gql["body"]["query"]
        .as_str()
        .unwrap()
        .contains("enqueuePullRequest"));
    assert_eq!(gql["body"]["variables"]["id"], "PR_8");
    assert!(calls
        .iter()
        .any(|c| c["path"] == "/api/v3/repos/enfour/butter/rules/branches/main"));
    assert!(!calls
        .iter()
        .any(|c| c["path"].as_str().unwrap().ends_with("/merge")));
    // GitHub merges it; the queue follows.
    hook.pr(
        "closed",
        8,
        "feature/8",
        "main",
        "",
        json!({"merged": true}),
    );
    let q = ok(&aiko, json!({"action": "merge_queue", "space": space}));
    assert_eq!(q[0]["recent"][0]["state"], "merged", "{q}");
    // One GitHub lets go is dropped with its reason.
    ok(&aiko, json!({"action": "queue_add", "post": post(9)}));
    hook.deliver(
        "pull_request",
        &json!({"action": "dequeued", "number": 9, "reason": "MERGE_CONFLICT", "repository": {"full_name": "enfour/butter"},
            "sender": {"login": "github"}, "pull_request": {"number": 9}}),
    );
    ok(&aiko, json!({"action": "sync"}));
    assert!(comment_bodies(&aiko, &post(9))
        .iter()
        .any(|b| b.starts_with(
            "Dropped from the merge queue: GitHub's merge queue let it go (merge conflict)"
        )));
}

#[test]
fn swarms_group_agent_changes_and_act_on_them_all() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "gitea");
    let task = ok(
        &aiko,
        json!({"action": "post", "space": space, "title": "Retry failed sends", "body": "Agents, go."}),
    )["post"]
        .as_str()
        .unwrap()
        .to_string();
    for n in 10..=13 {
        forge.add(n, &format!("agent/{n}"), "main");
    }
    hook.pr(
        "opened",
        10,
        "agent/10",
        "main",
        &format!("Part of {task}."),
        json!({}),
    );
    hook.pr(
        "opened",
        11,
        "agent/11",
        "main",
        &format!("For {task}: the retry loop."),
        json!({}),
    );
    // Named in the branch, then merged.
    hook.pr(
        "opened",
        12,
        &format!("agent/{task}-docs"),
        "main",
        "Docs.",
        json!({}),
    );
    hook.pr(
        "closed",
        12,
        &format!("agent/{task}-docs"),
        "main",
        "Docs.",
        json!({"merged": true}),
    );
    // Unrelated.
    hook.pr(
        "opened",
        13,
        "agent/13",
        "main",
        "Something else.",
        json!({}),
    );
    hook.status(10, "failure");
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));

    let sw = ok(&aiko, json!({"action": "swarms", "space": space}));
    assert_eq!(sw.as_array().unwrap().len(), 1, "{sw}");
    let w = &sw[0];
    assert_eq!(w["task_post"], task.as_str());
    assert_eq!(w["task_title"], "Retry failed sends");
    assert_eq!(w["counts"]["total"], 3);
    assert_eq!(w["counts"]["open"], 2);
    assert_eq!(w["counts"]["merged"], 1);
    assert_eq!(w["counts"]["checks"]["failed"], 1);
    assert_eq!(
        w["summary"],
        "3 agent changes for “Retry failed sends”: 1 merged, 2 open (1 failing checks), 0 closed"
    );
    let swarm_post = w["swarm_post"].as_str().unwrap().to_string();
    assert_eq!(
        swarm_post,
        post_titled(&aiko, &space, "Swarm: Retry failed sends")
    );
    let c = card(&aiko, &swarm_post);
    assert_eq!(c["kind"], "swarm", "{c}");
    assert_eq!(field(&c, "Changes"), "3: 2 open, 1 merged, 0 closed");
    assert_eq!(field(&c, "Summary"), w["summary"].as_str().unwrap());
    assert_eq!(
        field(&c, "enfour/butter#10"),
        "Change 10 · open · checks failed"
    );
    assert_eq!(action_ids(&c), ["approve_all", "queue_all", "close_all"]);
    assert!(comment_bodies(&aiko, &task)
        .iter()
        .any(|b| b.contains("are grouped in the swarm “Swarm: Retry failed sends”")));

    // Bulk approve: asked first, then every open change.
    let before = forge.calls().len();
    let e = err(
        &aiko,
        json!({"action": "swarm_action", "post": task, "do": "approve"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    let e = err(
        &aiko,
        json!({"action": "card_action", "target": swarm_post, "id": "approve_all"}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    assert_eq!(forge.calls().len(), before);
    let r = ok(
        &aiko,
        json!({"action": "card_action", "target": swarm_post, "id": "approve_all", "confirmed": true}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["done"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(
        forge.writes(before),
        [
            "POST /api/v1/repos/enfour/butter/pulls/10/reviews",
            "POST /api/v1/repos/enfour/butter/pulls/11/reviews",
        ]
    );
    let w = &ok(&aiko, json!({"action": "swarms"}))[0];
    assert_eq!(w["counts"]["approved"], 2, "{w}");
    // Approving again skips them.
    let r = ok(
        &aiko,
        json!({"action": "swarm_action", "post": swarm_post, "do": "approve", "confirmed": true}),
    );
    assert_eq!(r["skipped"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(r["skipped"][0]["why"], "already approved");

    // Close them all.
    let r = ok(
        &aiko,
        json!({"action": "swarm_action", "post": task, "do": "close", "confirmed": true}),
    );
    assert_eq!(r["done"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(field(&card(&aiko, &post(11)), "State"), "Closed");
    let c = card(&aiko, &swarm_post);
    assert_eq!(field(&c, "Changes"), "3: 0 open, 1 merged, 2 closed");
    assert!(action_ids(&c).is_empty());
    assert!(comment_bodies(&aiko, &swarm_post)
        .iter()
        .any(|b| b == "Aiko closed 2 changes from the swarm (0 skipped, 0 failed)"));
    let e = err(
        &aiko,
        json!({"action": "swarm_action", "post": post(13), "do": "close", "confirmed": true}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("isn't a swarm"),
        "{e}"
    );
}

#[test]
fn releases_become_posts_with_their_changes() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "gitea");
    for n in 1..=3 {
        hook.pr("opened", n, &format!("f/{n}"), "main", "", json!({}));
    }
    hook.pr("closed", 1, "f/1", "main", "", json!({"merged": true}));
    hook.pr("closed", 2, "f/2", "main", "", json!({"merged": true}));
    let release = |tag: &str, body: &str| {
        json!({"action": "published", "repository": {"full_name": "enfour/butter"}, "sender": {"login": "ken"},
            "release": {"tag_name": tag, "name": "", "body": body, "html_url": format!("https://git.example/enfour/butter/releases/tag/{tag}"),
                "assets": [{"name": "Butter.dmg", "browser_download_url": format!("https://git.example/attachments/{tag}/Butter.dmg")}]}})
    };
    hook.deliver("release", &release("v1.0", "## Faster search\n\nAnd more."));
    ok(&aiko, json!({"action": "sync"}));
    let post = |n: i64| post_titled(&aiko, &space, &format!("enfour/butter#{n}: Change {n}"));
    let v10 = post_titled(&aiko, &space, "enfour/butter v1.0");
    let c = card(&aiko, &v10);
    assert_eq!(c["kind"], "release", "{c}");
    assert_eq!(c["title"], "enfour/butter v1.0");
    assert_eq!(field(&c, "State"), "Published");
    assert_eq!(field(&c, "Version"), "v1.0");
    assert_eq!(field(&c, "Notes"), "Faster search");
    assert_eq!(field(&c, "Changes"), "2 (first release here)");
    assert_eq!(field(&c, "Change #1"), format!("Change 1 ({})", post(1)));
    assert_eq!(field(&c, "Change #2"), format!("Change 2 ({})", post(2)));
    assert_eq!(
        field(&c, "Asset: Butter.dmg"),
        "https://git.example/attachments/v1.0/Butter.dmg"
    );
    assert_eq!(
        field(&c, "Link"),
        "https://git.example/enfour/butter/releases/tag/v1.0"
    );
    // Not anchored (nothing in the space is), no Scribe: no retrospective.
    let tree = ok(&aiko, json!({"action": "tree", "post": v10}));
    assert!(tree["runs"].as_array().unwrap().is_empty());

    // The next release lists only what merged since, is anchored, and
    // asks the Scribe for a retrospective.
    let _scribe = agent(&dir, &url, &aiko, &space, "scribe");
    ok(
        &aiko,
        json!({"action": "forge_settings", "space": space, "scribe": "scribe", "anchor_releases": true}),
    );
    hook.pr("closed", 3, "f/3", "main", "", json!({"merged": true}));
    hook.deliver("release", &release("v1.1", "Fixes."));
    ok(&aiko, json!({"action": "sync"}));
    let v11 = post_titled(&aiko, &space, "enfour/butter v1.1");
    let c = card(&aiko, &v11);
    assert_eq!(field(&c, "Changes"), "1 since v1.0");
    assert_eq!(field(&c, "Change #3"), format!("Change 3 ({})", post(3)));
    assert_eq!(field(&c, "Change #1"), "");
    let tree = ok(&aiko, json!({"action": "tree", "post": v11}));
    assert!(
        tree["body"]
            .as_str()
            .unwrap()
            .contains("**Changes since v1.0**"),
        "{tree}"
    );
    assert_eq!(tree["runs"][0]["agent"]["handle"], "scribe", "{tree}");
    assert_eq!(tree["runs"][0]["state"], "queued");
    let notes = comment_bodies(&aiko, &v11);
    assert!(notes
        .iter()
        .any(|b| b == "This release record goes into the next anchoring batch"));
    assert!(
        notes
            .iter()
            .any(|b| b
                .starts_with("@scribe please write a short retrospective of enfour/butter v1.1"))
    );
    let anchors = ok(&aiko, json!({"action": "anchors", "post": v11}));
    assert_eq!(anchors["anchors"].as_array().unwrap().len(), 1, "{anchors}");
    // A redelivery adds nothing.
    hook.deliver("release", &release("v1.1", "Fixes."));
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(comment_bodies(&aiko, &v11).len(), notes.len());

    // Making one here: asked first, then on the forge and as a post.
    ok(
        &aiko,
        json!({"action": "forge_settings", "space": space, "scribe": null, "anchor_releases": false}),
    );
    let before = forge.calls().len();
    let e = err(
        &aiko,
        json!({"action": "release_create", "space": space, "repo": "enfour/butter", "tag": "v1.2", "notes": "Small fixes."}),
    );
    assert_eq!(e["code"], "confirm", "{e}");
    assert_eq!(forge.calls().len(), before);
    let r = ok(
        &aiko,
        json!({"action": "release_create", "space": space, "repo": "enfour/butter", "tag": "v1.2", "name": "Spring", "notes": "Small fixes.", "confirmed": true}),
    );
    assert_eq!(
        r["url"], "https://git.example/enfour/butter/releases/tag/v1.2",
        "{r}"
    );
    assert_eq!(r["anchored"], false);
    assert_eq!(r["retrospective"], Value::Null);
    assert_eq!(r["as"], "the connection");
    let call = forge.calls().last().unwrap().clone();
    assert_eq!(call["method"], "POST");
    assert_eq!(call["path"], "/api/v1/repos/enfour/butter/releases");
    assert_eq!(call["auth"], "token connection-token-1");
    assert_eq!(
        call["body"],
        json!({"tag_name": "v1.2", "name": "Spring", "body": "Small fixes.\n\n*Published by Aiko from Blastfurnace*",
            "draft": false, "prerelease": false})
    );
    let v12 = r["post"].as_str().unwrap().to_string();
    assert_eq!(
        v12,
        post_titled(&aiko, &space, "enfour/butter v1.2: Spring")
    );
    assert_eq!(field(&card(&aiko, &v12), "Changes"), "0 since v1.1");
    // Its webhook adds nothing; making it again is refused.
    let mut wh = release("v1.2", "Small fixes.");
    wh["release"]["name"] = json!("Spring");
    hook.deliver("release", &wh);
    ok(&aiko, json!({"action": "sync"}));
    assert_eq!(
        ok(&aiko, json!({"action": "feed", "space": space}))
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["title"].as_str().unwrap().contains("v1.2"))
            .count(),
        1
    );
    let e = err(
        &aiko,
        json!({"action": "release_create", "space": space, "repo": "enfour/butter", "tag": "v1.2", "confirmed": true}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("already released"),
        "{e}"
    );
    let e = err(
        &aiko,
        json!({"action": "release_create", "space": space, "repo": "enfour/nope", "tag": "v1", "confirmed": true}),
    );
    assert!(
        e["error"].as_str().unwrap().contains("no forge connection"),
        "{e}"
    );
    let rels = ok(&aiko, json!({"action": "releases", "space": space}));
    let tags: Vec<&str> = rels
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["v1.2", "v1.1", "v1.0"]);

    // GitHub: a draft, published later on GitHub.
    let gh = connect(&aiko, &url, &space, &forge, "github", "enfour/apps");
    let r = ok(
        &aiko,
        json!({"action": "release_create", "space": space, "repo": "enfour/apps", "tag": "v2.0", "notes": "Draft notes", "draft": true, "target": "main", "confirmed": true}),
    );
    let call = forge.calls().last().unwrap().clone();
    assert_eq!(call["path"], "/api/v3/repos/enfour/apps/releases");
    assert_eq!(call["auth"], "Bearer connection-token-1");
    assert_eq!(call["body"]["draft"], true);
    assert_eq!(call["body"]["target_commitish"], "main");
    let draft = r["post"].as_str().unwrap().to_string();
    assert_eq!(field(&card(&aiko, &draft), "State"), "Draft");
    gh.deliver(
        "release",
        &json!({"action": "published", "repository": {"full_name": "enfour/apps"}, "sender": {"login": "aiko-gh"},
            "release": {"tag_name": "v2.0", "name": "", "body": "Draft notes", "html_url": "https://git.example/enfour/apps/releases/tag/v2.0", "assets": []}}),
    );
    assert_eq!(field(&card(&aiko, &draft), "State"), "Published");
    assert!(comment_bodies(&aiko, &draft)
        .iter()
        .any(|b| b == "Published by aiko-gh"));
}

/// The pull request track (feature `workflows.standing`): the agent is
/// asked when a pull request needs work, twice at most, and a ready one is
/// merged only on a person's yes, at the commit they were shown.
#[test]
fn the_pull_request_track_fixes_twice_and_asks_before_merging() {
    let (url, _sd) = start_server();
    let forge = mock_forge();
    let dir = tempfile::tempdir().unwrap();
    let (aiko, space, hook) = setup(&url, &dir, &forge, "gitea");
    let smith = agent(&dir, &url, &aiko, &space, "smith");
    ok(
        &aiko,
        json!({"action": "add_member", "space": space, "handle": "furnace", "role": "agent"}),
    );
    ok(&aiko, json!({"action": "sync"}));
    ok(
        &aiko,
        json!({"action": "offer_node", "name": "Aiko's Mac", "runners": []}),
    );
    let v = ok(
        &aiko,
        json!({"action": "standing_track", "space": space, "track": "pull_requests", "on": true, "agent": "smith"}),
    );
    let flows = v["tracks"][2]["workflows"].as_array().unwrap().clone();
    assert_eq!(flows.len(), 2, "{v}");
    let runs = || {
        ok(&aiko, json!({"action": "sync"}));
        ok(&aiko, json!({"action": "runs", "space": space}))
            .as_array()
            .unwrap()
            .clone()
    };
    let asked = |p: &str| {
        ok(&aiko, json!({"action": "sync"}));
        comment_bodies(&aiko, p)
            .iter()
            .filter(|b| b.starts_with("@smith This pull request needs work: checks_failed"))
            .count()
    };

    forge.add(1, "fix/a", "main");
    hook.pr("opened", 1, "fix/a", "main", "", json!({}));
    let p1 = post_titled(&aiko, &space, "enfour/butter#1: Change 1");
    for n in 1..=2 {
        hook.status(1, "failure");
        wait_for("the agent to be asked", || asked(&p1) == n);
        // Said again while it's at work: nothing more.
        hook.status(1, "failure");
        for r in runs().iter().filter(|r| r["state"] == "queued") {
            ok(
                &aiko,
                json!({"action": "run_control", "run": r["id"], "do": "stop"}),
            );
        }
        ok(&aiko, json!({"action": "sync"}));
        hook.status(1, "pending");
    }
    // A third time it is left to people, and says so.
    hook.status(1, "failure");
    let left = |p: &str| {
        ok(&aiko, json!({"action": "sync"}));
        comment_bodies(&aiko, p)
            .iter()
            .filter(|b| b.contains("leaves this pull request to people now"))
            .count()
    };
    wait_for("it to give up", || left(&p1) == 1);
    assert_eq!(asked(&p1), 2);

    // A ready one: nothing is merged until a person says yes.
    forge.add(2, "fix/b", "main");
    hook.pr("opened", 2, "fix/b", "main", "", json!({}));
    let p2 = post_titled(&aiko, &space, "enfour/butter#2: Change 2");
    hook.status(2, "success");
    let question = || {
        ok(
            &aiko,
            json!({"action": "workflow_approvals", "space": space}),
        )
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["post"] == p2.as_str())
        .cloned()
    };
    wait_for("the question", || question().is_some());
    let q = question().unwrap();
    assert_eq!(q["head"], sha(2), "{q}");
    let merges = || {
        forge
            .writes(0)
            .iter()
            .filter(|w| w.ends_with("/merge"))
            .count()
    };
    assert_eq!(merges(), 0);
    let yes =
        |a: &Value| json!({"action": "workflow_answer", "approval": a["id"], "approve": true});
    err(&smith, yes(&q));

    // Its checks fail after all: the yes doesn't merge it.
    hook.status(2, "failure");
    let r = ok(&aiko, yes(&q));
    assert_eq!(r["result"]["ok"], false, "{r}");
    assert_eq!(merges(), 0);

    // Ready again, but a commit came in that nobody was shown.
    hook.status(2, "success");
    wait_for("another question", || question().is_some());
    let q = question().unwrap();
    forge.set(
        2,
        "head",
        json!({"ref": "fix/b", "sha": sha(99), "repo": {"full_name": "enfour/butter"}}),
    );
    let r = ok(&aiko, yes(&q));
    assert_eq!(r["result"]["ok"], false, "{r}");
    assert!(r.to_string().contains("new commits"), "{r}");
    assert_eq!(merges(), 0);
    forge.set(
        2,
        "head",
        json!({"ref": "fix/b", "sha": sha(2), "repo": {"full_name": "enfour/butter"}}),
    );

    hook.status(2, "pending");
    hook.status(2, "success");
    wait_for("the last question", || question().is_some());
    let r = ok(&aiko, yes(&question().unwrap()));
    assert_eq!(r["result"]["ok"], true, "{r}");
    assert_eq!(merges(), 1);
}
