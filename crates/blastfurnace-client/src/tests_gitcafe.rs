// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! GitCafe end to end, against a stand-in for its API and webhooks
//! ([`Cafe`]). The tokens and secrets here are made up.
//!
//! An app can be tried against the same stand-in: see [`stand_in`].

use super::local_paths_tests::connector_token;
use crate::tests::{client, comment_bodies, err, ok, start_server, tiny_server, Handler};
use crate::Client;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const PW: &str = "correct horse battery";
const SECRET: &str = "made-up-webhook-secret-for-tests-01";
const REPO: &str = "enfour/butter";

/// What the stand-in holds.
#[derive(Default)]
struct State {
    items: HashMap<(bool, i64), Value>,
    labels: HashMap<(bool, i64), Vec<String>>,
    /// Merges by request id: what was asked, and the operation.
    merges: HashMap<String, (Value, Value)>,
    /// now, later, lost (done, but the answer isn't), down, conflict or busy.
    mode: String,
    checks: Value,
    log: Vec<(String, String, Value)>,
    /// For `stand_in`: where to send events, and their secret.
    hook: (String, String),
}

#[derive(Clone)]
struct Cafe {
    url: String,
    st: Arc<Mutex<State>>,
}

fn sha(n: i64) -> String {
    format!("{n:040x}")
}

fn author(id: &str) -> Value {
    json!({"kind": "local", "actorId": format!("u-{id}"), "handle": id, "displayName": id, "avatarUrl": null})
}

fn hmac(secret: &str, text: &[u8]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(text);
    format!("sha256={}", hex::encode(m.finalize().into_bytes()))
}

fn now() -> i64 {
    blastfurnace_proto::now_ms() / 1000
}

/// Sends one signed delivery; answers the status and body.
fn send(
    url: &str,
    event: &str,
    ts: i64,
    signature: impl Fn(&str) -> String,
    body: &Value,
) -> (u16, Value) {
    let body = body.to_string();
    let r = reqwest::blocking::Client::new()
        .post(url)
        .header("x-gitcafe-event", event)
        .header("x-gitcafe-delivery", "d1")
        .header("x-gitcafe-key-version", "1")
        .header("x-gitcafe-timestamp", ts.to_string())
        .header("x-gitcafe-signature", signature(&format!("{ts}.{body}")))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .unwrap();
    (r.status().as_u16(), r.json().unwrap_or(Value::Null))
}

fn next_id() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    format!("evt-{}", N.fetch_add(1, Ordering::Relaxed))
}

impl Cafe {
    fn start() -> Cafe {
        let st: Arc<Mutex<State>> = Arc::default();
        {
            let mut s = st.lock().unwrap();
            s.mode = "now".into();
            s.checks = json!({"pending": 0, "failing": 0, "successful": 0, "skipped": 0, "total": 0, "contexts": []});
        }
        let s2 = st.clone();
        let handler: Arc<Handler> =
            Arc::new(move |method, path, h, body| answer(&s2, method, path, h, body));
        Cafe {
            url: tiny_server(handler),
            st,
        }
    }

    fn pull(&self, n: i64, title: &str, by: &str) {
        self.st.lock().unwrap().items.insert((true, n), json!({
            "id": format!("pr-{n}"), "number": n, "title": title, "state": "open", "draft": false,
            "author": author(by), "sourceBranch": format!("topic-{n}"), "targetBranch": "main",
            "headOid": sha(n * 100), "observedBaseOid": sha(1), "version": 1, "description": "Why it matters",
            "repoId": "repo-1", "isCrossFork": false, "mergeResultOid": null, "mergedByActorId": null, "closedByActorId": null,
        }));
    }

    fn issue(&self, n: i64, title: &str, by: &str) {
        self.st.lock().unwrap().items.insert(
            (false, n),
            json!({"id": format!("is-{n}"), "number": n, "title": title, "description": "It broke", "stateType": "triage",
                "version": 1, "repoId": "repo-1", "author": author(by)}),
        );
    }

    /// Changes an item and its version.
    fn change(&self, pr: bool, n: i64, f: impl FnOnce(&mut Value)) {
        let mut s = self.st.lock().unwrap();
        let v = s.items.get_mut(&(pr, n)).unwrap();
        bump(v);
        f(v);
    }

    fn mode(&self, m: &str) {
        self.st.lock().unwrap().mode = m.into();
    }

    /// The bodies of the calls made to a path ending so.
    fn calls(&self, method: &str, end: &str) -> Vec<Value> {
        let s = self.st.lock().unwrap();
        s.log
            .iter()
            .filter(|(m, p, _)| m == method && p.split('?').next().unwrap().ends_with(end))
            .map(|(_, _, b)| b.clone())
            .collect()
    }

    /// A delivery's body: the event and the item as it is now.
    fn event(&self, ty: &str, n: i64, by: &str, more: Value) -> Value {
        event_body(&self.st.lock().unwrap(), ty, n, by, more)
    }
}

fn bump(v: &mut Value) {
    v["version"] = json!(v["version"].as_i64().unwrap() + 1);
}

fn event_body(s: &State, ty: &str, n: i64, by: &str, more: Value) -> Value {
    let pr = ty.starts_with("pull.");
    let mut b = json!({
        "id": next_id(), "type": ty, "version": "1", "createdAt": "2026-12-21T01:00:00Z",
        "actor": {"id": format!("u-{by}")},
        "repository": {"id": "repo-1", "orgId": "org-1", "owner": "enfour", "name": "butter"},
    });
    if let Some(v) = s.items.get(&(pr, n)) {
        let mut v = v.clone();
        let o = v.as_object_mut().unwrap();
        let a = o.remove("author").unwrap_or_default();
        for k in [
            "repoId",
            "isCrossFork",
            "mergeResultOid",
            "mergedByActorId",
            "closedByActorId",
        ] {
            o.remove(k);
        }
        if pr {
            o.insert("authorActorId".into(), a["actorId"].clone());
        } else if let Some(st) = o.remove("stateType") {
            o.insert("state".into(), st);
        }
        b[if pr { "pull" } else { "issue" }] = v;
    }
    for (k, v) in more.as_object().into_iter().flatten() {
        b[k] = v.clone();
    }
    b
}

type Answer = (u16, Vec<(String, String)>, String);

fn problem(code: u16, name: &str, detail: &str) -> Answer {
    (
        code,
        vec![("content-type".into(), "application/problem+json".into())],
        json!({"type": "about:blank", "title": "Refused", "status": code, "code": name, "detail": detail}).to_string(),
    )
}

fn answer(
    st: &Mutex<State>,
    method: &str,
    path: &str,
    h: &HashMap<String, String>,
    body: &[u8],
) -> Answer {
    let j = |code: u16, v: Value| (code, vec![], v.to_string());
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let mut s = st.lock().unwrap();
    // For `stand_in`: say where the hook is, then play events.
    if path == "/_hook" {
        s.hook = (
            body["url"].as_str().unwrap_or("").into(),
            body["secret"].as_str().unwrap_or("").into(),
        );
        return j(200, json!({"ok": true}));
    }
    if path == "/_mode" {
        s.mode = body["mode"].as_str().unwrap_or("now").into();
        return j(200, json!({"ok": true}));
    }
    if path == "/_play" {
        let ty = body["type"].as_str().unwrap_or("").to_string();
        let n = body["number"].as_i64().unwrap_or(1);
        if let (Some(set), Some(v)) = (
            body["set"].as_object(),
            s.items.get_mut(&(ty.starts_with("pull."), n)),
        ) {
            bump(v);
            for (k, x) in set {
                v[k] = x.clone();
            }
        }
        let b = event_body(&s, &ty, n, "ken", body["more"].clone());
        let (url, secret) = s.hook.clone();
        drop(s);
        let (code, v) = send(&url, &ty, now(), |t| hmac(&secret, t.as_bytes()), &b);
        return j(200, json!({"status": code, "answer": v}));
    }
    s.log.push((method.into(), path.into(), body.clone()));
    let token = h
        .get("authorization")
        .and_then(|a| a.strip_prefix("Bearer cafe-token-"))
        .unwrap_or("")
        .to_string();
    if token.is_empty() {
        return problem(401, "UNAUTHENTICATED", "Sign in first");
    }
    let path = path.split('?').next().unwrap();
    let parts: Vec<&str> = path
        .trim_start_matches("/api/")
        .trim_end_matches('/')
        .split('/')
        .collect();
    match (method, &parts[..]) {
        ("GET", ["auth", "principal"]) => {
            return j(
                200,
                json!({"actorId": format!("u-{token}"), "handle": token, "displayName": token, "avatarUrl": null}),
            )
        }
        ("GET", ["orgs", "kiln", "members"]) => {
            let role =
                |h: &str, r: &str| json!({"actorId": format!("u-{h}"), "handle": h, "role": r});
            return j(
                200,
                json!({"items": [role("ken", "org-member-read"), role("mal", "org-outside-collaborator")], "next": null}),
            );
        }
        ("GET", ["repos", "kiln", "oven", "collaborators"]) => {
            let role = |h: &str, r: &str| json!({"actorId": format!("u-{h}"), "handle": h, "displayName": h.to_uppercase(), "role": r});
            return j(
                200,
                json!({"items": [role("cy", "repo-writer"), role("rita", "repo-reader")], "next": null}),
            );
        }
        _ => {}
    }
    if s.mode == "busy" {
        return (
            429,
            vec![("retry-after".into(), "30".into())],
            json!({"title": "Too many requests", "retry_after_seconds": 30}).to_string(),
        );
    }
    if s.mode == "away" {
        return (
            302,
            vec![("location".into(), "http://127.0.0.1:9/elsewhere".into())],
            String::new(),
        );
    }
    let ["repos", "enfour", "butter", rest @ ..] = &parts[..] else {
        return problem(404, "NOT_FOUND", "No such repository");
    };
    if let ("GET", ["labels"]) = (method, rest) {
        return j(
            200,
            json!({"items": [{"id": "lb-bug", "name": "bug"}, {"id": "lb-ui", "name": "UI"}], "next": null}),
        );
    }
    if let ("POST", ["releases"]) = (method, rest) {
        return j(
            201,
            json!({"id": "rel-1", "tagName": body["tagName"], "draft": false}),
        );
    }
    let [kind, n, rest @ ..] = rest else {
        return problem(404, "NOT_FOUND", "Nothing there");
    };
    let key = (*kind == "pulls", n.parse::<i64>().unwrap_or(0));
    if !s.items.contains_key(&key) {
        return problem(404, "NOT_FOUND", "Nothing there");
    }
    let version = s.items[&key]["version"].clone();
    let stale = !body["expectedVersion"].is_null() && body["expectedVersion"] != version;
    match (method, rest) {
        ("GET", []) => j(200, s.items[&key].clone()),
        ("PATCH", []) => {
            if stale {
                return problem(409, "VERSION_MISMATCH", "It changed");
            }
            let v = s.items.get_mut(&key).unwrap();
            bump(v);
            v["targetBranch"] = body["targetBranch"].clone();
            j(200, v.clone())
        }
        ("GET", ["status"]) => {
            let v = s.items[&key].clone();
            j(
                200,
                json!({"version": v["version"], "headOid": v["headOid"], "baseOid": v["observedBaseOid"],
                    "merge": {"verdict": {"kind": "mergeable"}}, "checks": s.checks}),
            )
        }
        ("POST", ["close" | "reopen"]) => {
            if !body["expectedVersion"].is_number() {
                return problem(400, "INVALID_INPUT", "expectedVersion is missing");
            }
            if stale {
                return problem(409, "VERSION_MISMATCH", "It changed");
            }
            let v = s.items.get_mut(&key).unwrap();
            bump(v);
            let open = rest[0] == "reopen";
            if key.0 {
                v["state"] = json!(if open { "open" } else { "closed" });
            } else {
                v["stateType"] = json!(if open { "triage" } else { "completed" });
            }
            j(200, v.clone())
        }
        ("POST", ["comments"]) => {
            let id = next_id();
            j(
                201,
                json!({"id": id, "body": body["body"], "author": author(&token), "version": 1}),
            )
        }
        ("GET", ["labels"]) => {
            let l = s.labels.get(&key).cloned().unwrap_or_default();
            j(
                200,
                json!({"items": l.iter().map(|i| json!({"id": i})).collect::<Vec<_>>(), "next": null}),
            )
        }
        ("PUT", ["labels"]) => {
            if stale {
                return problem(409, "VERSION_MISMATCH", "It changed");
            }
            let l = body["labelIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            s.labels.insert(key, l);
            bump(s.items.get_mut(&key).unwrap());
            j(200, json!({"version": 9, "items": []}))
        }
        ("POST", ["reviews"]) => {
            if stale || body["commitOid"] != s.items[&key]["headOid"] {
                return problem(409, "WRITE_REJECTED", "It changed");
            }
            j(
                201,
                json!({"id": next_id(), "verdict": body["verdict"], "commitOid": body["commitOid"], "author": author(&token)}),
            )
        }
        ("POST", ["merge"]) => merge(&mut s, key, &body, &token),
        ("GET", ["merge", op]) => {
            let found = s
                .merges
                .iter()
                .find(|(_, (_, o))| o["id"] == *op)
                .map(|(r, _)| r.clone());
            let Some(r) = found else {
                return problem(404, "NOT_FOUND", "No such merge");
            };
            if s.mode == "now" && s.merges[&r].1["state"] == "accepted" {
                finish(&mut s, key, &r, "later");
            }
            j(200, s.merges[&r].1.clone())
        }
        _ => problem(404, "NOT_FOUND", "Nothing there"),
    }
}

/// Marks a merge done.
fn finish(s: &mut State, key: (bool, i64), request: &str, by: &str) {
    let result = sha(key.1 * 100 + 99);
    let v = s.items.get_mut(&key).unwrap();
    bump(v);
    v["state"] = json!("merged");
    v["mergeResultOid"] = json!(result);
    v["mergedByActorId"] = json!(format!("u-{by}"));
    let op = &mut s.merges.get_mut(request).unwrap().1;
    op["state"] = json!("completed");
    op["resultOid"] = json!(result);
}

fn merge(s: &mut State, key: (bool, i64), body: &Value, by: &str) -> Answer {
    let j = |code: u16, v: &Value| (code, vec![], v.to_string());
    let id = body["requestId"].as_str().unwrap_or("").to_string();
    if s.mode == "down" {
        return problem(503, "UNAVAILABLE", "Try again");
    }
    // The same request again answers what it did.
    if let Some((asked, op)) = s.merges.get(&id) {
        assert_eq!(asked, body, "a request id must come with the same request");
        return j(200, op);
    }
    let v = &s.items[&key];
    if v["state"] != "open"
        || body["expectedVersion"] != v["version"]
        || body["headOid"] != v["headOid"]
        || body["baseOid"] != v["observedBaseOid"]
    {
        return problem(409, "WRITE_REJECTED", "The pull request changed");
    }
    let op = json!({"id": format!("op-{id}"), "state": "accepted"});
    s.merges.insert(id.clone(), (body.clone(), op.clone()));
    match s.mode.as_str() {
        "later" => j(202, &op),
        "conflict" => {
            let op = &mut s.merges.get_mut(&id).unwrap().1;
            op["state"] = json!("failed");
            op["reason"] = json!("native-conflict");
            op["failure"] = json!("conflict");
            j(200, op)
        }
        "lost" => {
            finish(s, key, &id, by);
            problem(502, "", "The answer was lost")
        }
        _ => {
            finish(s, key, &id, by);
            j(200, &s.merges[&id].1)
        }
    }
}

/// A Blastfurnace server, a space connected to the stand-in, and people.
struct World {
    url: String,
    _sd: tempfile::TempDir,
    dir: tempfile::TempDir,
    cafe: Cafe,
    aiko: Client,
    space: String,
    hook: String,
    hook_url: String,
}

impl World {
    /// Connected, with no secret and no token yet.
    fn bare() -> World {
        let (url, sd) = start_server();
        let dir = tempfile::tempdir().unwrap();
        let cafe = Cafe::start();
        let aiko = client(&dir, "aiko");
        ok(
            &aiko,
            json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
        );
        let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
            .as_str()
            .unwrap()
            .to_string();
        let h = ok(
            &aiko,
            json!({"action": "connect_forge", "space": space, "forge": "gitcafe", "repo_url": format!("{}/{REPO}", cafe.url)}),
        );
        assert_eq!(h["secret"], Value::Null);
        assert_eq!(h["needs_secret"], true);
        assert_eq!(h["new_hook_page"], format!("{}/{REPO}/settings", cafe.url));
        assert!(h["events"]
            .as_array()
            .unwrap()
            .contains(&json!("pull.merged")));
        let hook = h["id"].as_str().unwrap().to_string();
        World {
            hook_url: format!("{url}/hooks/{hook}"),
            url,
            _sd: sd,
            dir,
            cafe,
            aiko,
            space,
            hook,
        }
    }

    /// With the secret, and a token on the connection if asked.
    fn ready(token: bool) -> World {
        let w = World::bare();
        ok(
            &w.aiko,
            json!({"action": "forge_hook_secret", "hook": w.hook, "secret": SECRET}),
        );
        if token {
            ok(
                &w.aiko,
                json!({"action": "forge_connection_token", "hook": w.hook, "token": "cafe-token-furnace"}),
            );
        }
        w
    }

    fn send(&self, body: &Value) -> (u16, Value) {
        send(
            &self.hook_url,
            body["type"].as_str().unwrap(),
            now(),
            |t| hmac(SECRET, t.as_bytes()),
            body,
        )
    }

    /// Delivers one event about the item as it is now.
    fn tell(&self, ty: &str, n: i64, by: &str, more: Value) -> Value {
        let b = self.cafe.event(ty, n, by, more);
        let (st, v) = self.send(&b);
        assert_eq!(st, 200, "{ty}: {v}");
        b
    }

    fn post(&self, start: &str) -> Value {
        ok(&self.aiko, json!({"action": "sync"}));
        ok(&self.aiko, json!({"action": "feed", "space": self.space}))
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"].as_str().unwrap().starts_with(start))
            .unwrap_or_else(|| panic!("no post {start}"))
            .clone()
    }

    fn id(&self, start: &str) -> String {
        self.post(start)["id"].as_str().unwrap().to_string()
    }

    fn notes(&self, post: &str) -> Vec<String> {
        ok(&self.aiko, json!({"action": "sync"}));
        comment_bodies(&self.aiko, post)
    }

    fn state(&self, post: &str) -> String {
        self.field(post, "State")
    }

    fn field(&self, post: &str, label: &str) -> String {
        ok(&self.aiko, json!({"action": "sync"}));
        let t = ok(&self.aiko, json!({"action": "tree", "post": post}));
        t["card"]["card"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == label)
            .map(|f| f["value"].as_str().unwrap().to_string())
            .unwrap_or_default()
    }

    fn pulls(&self) -> Vec<Value> {
        ok(&self.aiko, json!({"action": "pull_requests"}))
            .as_array()
            .unwrap()
            .clone()
    }

    fn act(&self, post: &str, what: &str, more: Value) -> Value {
        let mut r = json!({"action": "forge_action", "post": post, "do": what});
        for (k, v) in more.as_object().into_iter().flatten() {
            r[k] = v.clone();
        }
        serde_json::from_str(&self.aiko.call_json(&r.to_string())).unwrap()
    }

    fn member(&self, handle: &str, agent: bool) -> Client {
        let c = client(&self.dir, handle);
        ok(
            &c,
            json!({"action": "register", "server": self.url, "handle": handle, "name": handle, "password": PW, "agent": agent}),
        );
        ok(&self.aiko, json!({"action": "sync"}));
        ok(
            &self.aiko,
            json!({"action": "add_member", "space": self.space, "handle": handle, "role": if agent { "agent" } else { "member" }}),
        );
        ok(&c, json!({"action": "sync"}));
        c
    }
}

fn said(v: &Value) -> String {
    assert_eq!(v["ok"], false, "{v}");
    v["error"].to_string()
}

fn has(list: &[String], what: &str) -> bool {
    list.iter().any(|n| n.contains(what))
}

fn count(list: &[String], what: &str) -> usize {
    list.iter().filter(|n| n.contains(what)).count()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..300 {
        if f() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn gitcafe_takes_nothing_before_its_secret() {
    let w = World::bare();
    // Only a GitCafe repository's own address will do.
    for bad in [
        json!(null),
        json!("https://github.com/enfour/butter"),
        json!("https://git.cafe"),
    ] {
        let v = err(
            &w.aiko,
            json!({"action": "connect_forge", "space": w.space, "forge": "gitcafe", "repo_url": bad}),
        );
        assert!(said(&v).contains("git.cafe/owner/repo"), "{v}");
    }
    w.cafe.pull(7, "Churn faster", "ken");
    let ev = w.cafe.event("pull.created", 7, "ken", json!({}));
    let needs =
        |c: &Client| ok(c, json!({"action": "forges"}))["other_repos"][0]["needs_secret"].clone();
    assert_eq!(needs(&w.aiko), true);
    // Signed with nothing, or with anything: refused, to be sent again later.
    for s in ["", SECRET] {
        let (st, v) = send(
            &w.hook_url,
            "pull.created",
            now(),
            |t| hmac(s, t.as_bytes()),
            &ev,
        );
        assert_eq!(st, 425, "{v}");
    }
    // Another forge's header doesn't get round it.
    let body = ev.to_string();
    let r = reqwest::blocking::Client::new()
        .post(&w.hook_url)
        .header("x-gitea-event", "ping")
        .header(
            "x-gitea-signature",
            hmac("", body.as_bytes()).trim_start_matches("sha256="),
        )
        .body(body.clone())
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);

    // Space admins only, in person.
    let set = |c: &Client, s: &str| {
        let r = json!({"action": "forge_hook_secret", "hook": w.hook, "secret": s});
        serde_json::from_str::<Value>(&c.call_json(&r.to_string())).unwrap()
    };
    let (ken, bot) = (w.member("ken", false), w.member("bot", true));
    assert!(said(&set(&ken, SECRET)).contains("space admins"));
    assert!(said(&set(&bot, SECRET)).contains("only a person"));
    assert!(crate::mcp::PERSON_ONLY.contains(&"forge_hook_secret"));
    let st = reqwest::blocking::Client::new()
        .put(format!("{}/v1/hooks/{}/secret", w.url, w.hook))
        .bearer_auth(connector_token(&w.url, "aiko", PW))
        .json(&json!({"secret": SECRET}))
        .send()
        .unwrap()
        .status()
        .as_u16();
    assert!(st == 401 || st == 403, "{st}");
    for bad in ["short", "has a space in it but is long enough"] {
        assert!(said(&set(&w.aiko, bad)).contains("signing secret"));
    }
    assert_eq!(needs(&w.aiko), true);
    let v = set(&w.aiko, SECRET);
    assert_eq!(v["result"]["secret_set"], true);
    assert!(!v.to_string().contains(SECRET));
    let shown = ok(&w.aiko, json!({"action": "forges"}));
    assert_eq!(shown["other_repos"][0]["needs_secret"], false);
    assert!(!shown.to_string().contains(SECRET));

    let ping = json!({"id": next_id(), "type": "webhook.ping", "version": "1", "createdAt": "2026-12-21T01:00:00Z",
        "endpoint": {"id": "wh-1"}, "owner": {"kind": "repo", "repoId": "repo-1", "orgId": "org-1"}});
    assert_eq!(w.send(&ping).0, 200);
    // Signed with another secret, over the body alone, too long ago, or for
    // another event than its header says.
    let bad = |event: &str, ts: i64, sig: &dyn Fn(&str) -> String| {
        send(&w.hook_url, event, ts, sig, &ev).0
    };
    let good = |t: &str| hmac(SECRET, t.as_bytes());
    assert_eq!(
        bad("pull.created", now(), &|t| hmac(
            "made-up-but-another-secret",
            t.as_bytes()
        )),
        403
    );
    assert_eq!(
        bad("pull.created", now(), &|_| hmac(SECRET, body.as_bytes())),
        403
    );
    assert_eq!(bad("pull.created", now() - 900, &good), 403);
    assert_eq!(bad("pull.merged", now(), &good), 400);
    // Another repository, by name; then, once its id is known, by id.
    let mut other = ev.clone();
    other["repository"]["name"] = json!("margarine");
    assert_eq!(w.send(&other).0, 403);
    assert_eq!(w.send(&ev).0, 200);
    let mut other = w.cafe.event("pull.created", 7, "ken", json!({}));
    other["repository"]["id"] = json!("repo-2");
    assert_eq!(w.send(&other).0, 403);
    // Too big.
    let big = w.cafe.event(
        "pull.created",
        7,
        "ken",
        json!({"pad": "x".repeat(2_200_000)}),
    );
    assert_eq!(w.send(&big).0, 413);
    // A new secret replaces the old one at once.
    let v = set(&w.aiko, "made-up-webhook-secret-for-tests-02");
    assert_eq!(v["result"]["replaced"], true);
    assert_eq!(bad("pull.created", now(), &good), 403);
}

#[test]
fn gitcafe_events_without_a_token() {
    let w = World::ready(false);
    w.cafe.pull(7, "Churn faster", "ken");
    w.cafe.issue(3, "It splashes", "rita");
    let first = w.tell("pull.created", 7, "ken", json!({}));
    let post = w.id("enfour/butter#7: Churn faster");
    // Nobody has a name yet, and it says so.
    assert!(w.field(&post, "Author").starts_with("someone on GitCafe"));
    assert_eq!(
        w.field(&post, "Link"),
        format!("{}/{REPO}/pull/7", w.cafe.url)
    );
    assert_eq!(w.state(&post), "Open");
    // Delivered again: nothing more.
    let (st, v) = w.send(&first);
    assert_eq!((st, &v["duplicate"]), (200, &json!(true)));

    // An edit, new commits and a close, delivered in the wrong order.
    w.cafe
        .change(true, 7, |v| v["title"] = json!("Churn much faster"));
    let edited = w
        .cafe
        .event("pull.updated", 7, "ken", json!({"changes": {"title": "x"}}));
    w.cafe.change(true, 7, |v| v["headOid"] = json!(sha(701)));
    let pushed = w.cafe.event("pull.synchronized", 7, "ken", json!({}));
    w.cafe.change(true, 7, |v| v["state"] = json!("closed"));
    let closed = w.cafe.event("pull.closed", 7, "ken", json!({}));
    w.cafe.change(true, 7, |v| v["state"] = json!("open"));
    let reopened = w.cafe.event("pull.reopened", 7, "ken", json!({}));
    for e in [&reopened, &closed, &pushed, &edited] {
        assert_eq!(w.send(e).0, 200);
    }
    assert_eq!(w.state(&post), "Open");
    assert_eq!(w.id("enfour/butter#7: Churn much faster"), post);
    let n = w.notes(&post);
    assert_eq!(count(&n, "head is now"), 1, "{n:?}");
    assert!(!has(&n, "Closed"), "{n:?}");

    // Draft and ready.
    w.cafe.change(true, 7, |v| v["draft"] = json!(true));
    w.tell("pull.drafted", 7, "ken", json!({}));
    w.cafe.change(true, 7, |v| v["draft"] = json!(false));
    w.tell("pull.ready", 7, "ken", json!({}));
    // Comments, plain and on a line; the same comment only once.
    let c = |id: &str, body: &str, path: Value| {
        json!({"commentId": id, "comment": {"id": id, "threadId": "t", "body": body,
        "version": 1, "authorActorId": "u-rita", "reviewId": null, "path": path, "line": 12, "hidden": false, "deleted": false}})
    };
    w.tell(
        "pull.comment_created",
        7,
        "rita",
        c("c1", "Looks smooth", Value::Null),
    );
    w.tell(
        "pull.comment_created",
        7,
        "rita",
        c("c2", "Why this?", json!("src/churn.rs")),
    );
    // Reviews: an older verdict that comes late doesn't replace a newer one.
    let r = |id: &str, verdict: &str, at: &str| {
        json!({"createdAt": at, "review": {"id": id, "verdict": verdict, "body": "See below",
        "authorActorId": "u-rita", "commitOid": sha(701)}, "inlineCommentCount": 2,
        "inlineComments": [{"id": "c2", "body": "Why this?", "path": "src/churn.rs", "line": 12},
            {"id": "c3", "body": "And this?", "path": "src/lid.rs", "line": 3}]})
    };
    w.tell(
        "pull.review_submitted",
        7,
        "rita",
        r("r2", "approve", "2026-12-21T03:00:00Z"),
    );
    w.tell(
        "pull.review_submitted",
        7,
        "rita",
        r("r1", "request_changes", "2026-12-21T02:00:00Z"),
    );
    let n = w.notes(&post);
    assert!(has(&n, "a draft") && has(&n, "ready for review"), "{n:?}");
    assert!(has(&n, "Looks smooth"), "{n:?}");
    assert_eq!(count(&n, "Why this?"), 1, "{n:?}");
    assert_eq!(count(&n, "And this?"), 1, "{n:?}");
    assert!(has(&n, "`src/lid.rs:3`"), "{n:?}");
    assert!(has(&n, "approved") && has(&n, "requested changes"), "{n:?}");
    let row = w.pulls()[0].clone();
    assert_eq!(row["review"], "approved");
    assert_eq!(row["head"], sha(701));
    assert_eq!(row["merging"], false);

    // Buildkite runs: for this head, newest version of each run.
    let run = |id: &str, state: &str, version: i64, commit: String| {
        json!({"run": {"id": id, "provider": "buildkite", "context": format!("ci/{id}"),
        "commitOid": commit, "state": state, "version": version, "externalUrl": "https://ci.example/1"}})
    };
    w.tell("ci.run_updated", 0, "ci", run("a", "passed", 3, sha(701)));
    w.tell("ci.run_updated", 0, "ci", run("a", "running", 2, sha(701)));
    assert_eq!(w.pulls()[0]["checks"], "passed");
    w.tell("ci.run_updated", 0, "ci", run("b", "failed", 1, sha(700)));
    assert_eq!(w.pulls()[0]["checks"], "passed");
    w.tell("ci.run_updated", 0, "ci", run("c", "failed", 1, sha(701)));
    assert_eq!(w.pulls()[0]["checks"], "failed");
    assert!(has(
        &w.notes(&post),
        "Check [ci/a](https://ci.example/1): passed"
    ));

    // Merged is the end: a late event can't open it again.
    w.cafe.change(true, 7, |v| v["state"] = json!("merged"));
    let merged = w.cafe.event(
        "pull.merged",
        7,
        "ken",
        json!({"merge": {"strategy": "squash", "resultOid": sha(9)}}),
    );
    assert_eq!(w.send(&merged).0, 200);
    assert_eq!(w.state(&post), "Merged");
    let mut late = reopened.clone();
    late["id"] = json!(next_id());
    assert_eq!(w.send(&late).0, 200);
    assert_eq!(w.state(&post), "Merged");

    // Issues.
    w.tell("issue.created", 3, "rita", json!({}));
    let is = w.id("enfour/butter#3: It splashes");
    w.cafe
        .change(false, 3, |v| v["title"] = json!("It splashes a lot"));
    w.tell("issue.updated", 3, "rita", json!({}));
    w.tell("issue.comment_created", 3, "ken", json!({"commentId": "c9", "comment": {"id": "c9", "body": "On it", "authorActorId": "u-ken", "version": 1}}));
    w.cafe
        .change(false, 3, |v| v["stateType"] = json!("completed"));
    w.tell("issue.closed", 3, "ken", json!({}));
    assert_eq!(w.state(&is), "Closed");
    w.cafe
        .change(false, 3, |v| v["stateType"] = json!("started"));
    w.tell("issue.reopened", 3, "ken", json!({}));
    assert_eq!(w.state(&is), "Open");
    assert_eq!(w.id("enfour/butter#3: It splashes a lot"), is);
    assert!(has(&w.notes(&is), "On it"));
    // Events that say nothing here, or that are new, are taken quietly.
    w.tell("git.push", 0, "ken", json!({"git": {"refUpdates": []}}));
    w.tell("issue.something_new", 3, "ken", json!({}));
    // And without a token nothing was asked of GitCafe, or can be done.
    assert!(w.cafe.st.lock().unwrap().log.is_empty());
    assert!(said(&w.act(&is, "comment", json!({"body": "hi"}))).contains("forge_token"));
}

#[test]
fn gitcafe_write_back() {
    let w = World::ready(true);
    w.cafe.pull(7, "Churn faster", "ken");
    w.cafe.issue(3, "It splashes", "rita");
    w.cafe.st.lock().unwrap().checks =
        json!({"pending": 1, "failing": 0, "successful": 1, "skipped": 0, "total": 2});
    w.tell("pull.created", 7, "ken", json!({}));
    w.tell("issue.created", 3, "rita", json!({}));
    let (pr, is) = (w.id("enfour/butter#7"), w.id("enfour/butter#3"));
    // With a token the author has a name, and checks are read.
    assert_eq!(w.field(&pr, "Author"), "ken");
    assert_eq!(w.field(&is, "Author"), "rita");
    wait_for("pending checks", || w.pulls()[0]["checks"] == "pending");
    w.cafe.st.lock().unwrap().checks =
        json!({"pending": 0, "failing": 0, "successful": 2, "skipped": 0, "total": 2});
    wait_for("passed checks", || w.pulls()[0]["checks"] == "passed");
    assert_eq!(w.pulls()[0]["mergeable"], true);
    assert!(has(&w.notes(&pr), "Checks passed"));

    // A comment goes out signed, and its delivery isn't echoed.
    let v = w.act(&pr, "comment", json!({"body": "Nice churn"}));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["result"]["url"], format!("{}/{REPO}/pull/7", w.cafe.url));
    let sent = w.cafe.calls("POST", "/pulls/7/comments/");
    assert!(sent[0]["body"].as_str().unwrap().contains("**Aiko**"));
    w.act(&is, "comment", json!({"body": "Wear an apron"}));
    assert_eq!(w.cafe.calls("POST", "/issues/3/comments/").len(), 1);

    // Labels: by name here, the full set of ids there.
    w.cafe
        .st
        .lock()
        .unwrap()
        .labels
        .insert((true, 7), vec!["lb-bug".into()]);
    let v = w.act(&pr, "label", json!({"labels": ["ui"]}));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        w.cafe.calls("PUT", "/pulls/7/labels")[0]["labelIds"],
        json!(["lb-bug", "lb-ui"])
    );
    let v = w.act(&is, "label", json!({"labels": ["nope"]}));
    assert!(said(&v).contains("no label"), "{v}");
    assert!(w.cafe.calls("PUT", "/issues/3/labels").is_empty());

    // Close and reopen send the version they read.
    assert_eq!(w.act(&is, "close", json!({}))["ok"], true);
    w.tell("issue.closed", 3, "furnace", json!({}));
    assert_eq!(w.state(&is), "Closed");
    assert_eq!(w.act(&is, "reopen", json!({}))["ok"], true);
    assert_eq!(w.act(&pr, "close", json!({}))["ok"], true);
    assert_eq!(w.act(&pr, "reopen", json!({}))["ok"], true);

    // A review names the commit that was shown.
    let v = w.act(&pr, "review", json!({"event": "approve"}));
    assert_eq!(v["ok"], true, "{v}");
    let r = &w.cafe.calls("POST", "/pulls/7/reviews")[0];
    assert_eq!(
        (&r["verdict"], &r["commitOid"]),
        (&json!("approve"), &json!(sha(700)))
    );
    assert!(r["requestId"].is_string() && r["expectedVersion"].is_number());
    assert_eq!(w.pulls()[0]["review"], "approved");
    // New commits nobody here has seen: not approved, and the thread says so.
    w.cafe.change(true, 7, |v| v["headOid"] = json!(sha(701)));
    let v = w.act(&pr, "review", json!({"event": "approve"}));
    assert!(said(&v).contains("moved"), "{v}");
    assert!(has(&w.notes(&pr), "head is now"));
    let v = w.act(&pr, "review", json!({"event": "request_changes"}));
    assert!(said(&v).contains("what to change"), "{v}");

    // A person's own token signs as them.
    let host = w.cafe.url.trim_start_matches("http://").to_string();
    ok(
        &w.aiko,
        json!({"action": "forge_token", "host": host, "token": "cafe-token-aiko"}),
    );
    assert_eq!(
        ok(&w.aiko, json!({"action": "forge_tokens"}))[0]["host"],
        host
    );
    let v = w.act(&pr, "comment", json!({"body": "Mine"}));
    assert_eq!(v["result"]["as"], "you");
    assert_eq!(
        w.cafe.calls("POST", "/pulls/7/comments/").last().unwrap()["body"],
        "Mine"
    );

    // Told to wait, or sent elsewhere: says so, without the token.
    w.cafe.mode("busy");
    let v = w.act(&pr, "comment", json!({"body": "x"}));
    assert!(said(&v).contains("30 seconds"), "{v}");
    w.cafe.mode("away");
    let v = w.act(&pr, "comment", json!({"body": "x"}));
    assert!(said(&v).contains("another address"), "{v}");
    assert!(!v.to_string().contains("cafe-token"), "{v}");
    w.cafe.mode("now");

    // Releases are made on GitCafe too; drafts are refused.
    let rel = |draft: bool| json!({"action": "release_create", "space": w.space, "repo": REPO, "tag": "v1.0", "draft": draft, "confirmed": true});
    assert!(said(&err(&w.aiko, rel(true))).contains("draft"));
    assert_eq!(ok(&w.aiko, rel(false))["tag"], "v1.0");
    assert_eq!(w.cafe.calls("POST", "/releases")[0]["tagName"], "v1.0");
}

#[test]
fn gitcafe_merges_what_was_seen_and_once() {
    let w = World::ready(true);
    for n in 1..=8 {
        w.cafe.pull(n, &format!("Change {n}"), "ken");
        w.tell("pull.created", n, "ken", json!({}));
    }
    let p = |n: i64| w.id(&format!("enfour/butter#{n}:"));
    let asked = |n: i64| w.cafe.calls("POST", &format!("/pulls/{n}/merge"));

    // At once.
    let one = p(1);
    let v = w.act(&one, "merge", json!({"method": "squash"}));
    assert_eq!(v["result"]["merged"], true, "{v}");
    assert_eq!(v["result"]["sha"], sha(199));
    let b = &asked(1)[0];
    assert_eq!(
        (&b["headOid"], &b["baseOid"], &b["strategy"]),
        (&json!(sha(100)), &json!(sha(1)), &json!("squash"))
    );
    assert_eq!(w.state(&one), "Merged");
    w.tell("pull.merged", 1, "furnace", json!({}));
    assert_eq!(count(&w.notes(&one), "erged"), 1);
    assert!(said(&w.act(&one, "merge", json!({}))).contains("already merged"));

    // It moved: refused, and nothing is sent. Looking again is enough.
    let two = p(2);
    w.cafe.change(true, 2, |v| v["headOid"] = json!(sha(201)));
    let v = w.act(&two, "merge", json!({}));
    assert!(said(&v).contains("moved"), "{v}");
    assert!(asked(2).is_empty());
    assert!(has(&w.notes(&two), "head is now"));
    // An app that says what it showed is held to that.
    let v = w.act(&two, "merge", json!({"head": sha(200)}));
    assert!(said(&v).contains("moved"), "{v}");
    let v = w.act(&two, "merge", json!({"head": sha(201), "base": sha(5)}));
    assert!(said(&v).contains("base"), "{v}");
    let v = w.act(&two, "merge", json!({"delete_branch": true}));
    assert!(said(&v).contains("repository's own setting"), "{v}");
    let v = w.act(&two, "merge", json!({"method": "octopus"}));
    assert!(said(&v).contains("fast_forward"), "{v}");
    assert!(asked(2).is_empty());
    // Agents may not, whatever the connection's token may do.
    let bot = w.member("bot", true);
    let v = err(
        &bot,
        json!({"action": "forge_action", "post": two, "do": "merge"}),
    );
    assert_eq!(v["code"], "forbidden", "{v}");
    let v = w.act(
        &two,
        "merge",
        json!({"head": sha(201), "base": sha(1), "method": "fast_forward"}),
    );
    assert_eq!(v["result"]["merged"], true, "{v}");
    assert_eq!(asked(2)[0]["strategy"], "fast-forward");

    // Never answered: not called merged, and asked again the same way.
    let three = p(3);
    w.cafe.mode("down");
    let v = w.act(&three, "merge", json!({}));
    assert!(said(&v).contains("isn't known"), "{v}");
    assert_eq!(w.state(&three), "Open");
    w.cafe.mode("now");
    let v = w.act(&three, "merge", json!({}));
    assert_eq!(v["result"]["merged"], true, "{v}");
    let a = asked(3);
    assert_eq!(a.len(), 2);
    assert_eq!(a[0], a[1]);
    // Done, but the answer was lost: the pull request says so by itself.
    let four = p(4);
    w.cafe.mode("lost");
    assert!(said(&w.act(&four, "merge", json!({}))).contains("isn't known"));
    wait_for("the lost merge", || w.state(&four) == "Merged");
    assert_eq!(asked(4).len(), 1);

    // Refused there.
    let five = p(5);
    w.cafe.mode("conflict");
    assert!(said(&w.act(&five, "merge", json!({}))).contains("conflicts"));
    assert_eq!(w.state(&five), "Open");

    // Accepted: merging, until it isn't.
    let six = p(6);
    w.cafe.mode("later");
    let v = w.act(&six, "merge", json!({}));
    assert_eq!(
        (&v["result"]["merged"], &v["result"]["merging"]),
        (&json!(false), &json!(true)),
        "{v}"
    );
    assert!(v["result"]["operation"].is_string());
    assert_eq!(w.state(&six), "Merging");
    let row = w.pulls().into_iter().find(|r| r["number"] == 6).unwrap();
    assert_eq!(
        (&row["state"], &row["merging"]),
        (&json!("open"), &json!(true))
    );
    // Asked again: the same operation, not a second merge.
    let again = w.act(&six, "merge", json!({}));
    assert_eq!(again["result"]["operation"], v["result"]["operation"]);
    assert_eq!(asked(6).len(), 1);
    w.cafe.mode("now");
    wait_for("the accepted merge", || w.state(&six) == "Merged");
    assert_eq!(count(&w.notes(&six), "merged it into"), 1);

    // The merge queue waits for it too, and then goes on.
    let (seven, eight) = (p(7), p(8));
    w.cafe.mode("later");
    ok(&w.aiko, json!({"action": "queue_add", "post": seven}));
    ok(&w.aiko, json!({"action": "queue_add", "post": eight}));
    wait_for("the queue to start", || w.state(&seven) == "Merging");
    assert!(asked(8).is_empty());
    w.cafe.mode("now");
    wait_for("the queue", || w.state(&eight) == "Merged");
    assert_eq!(w.state(&seven), "Merged");
    assert_eq!(count(&w.notes(&seven), "Merged by the merge queue"), 1);
}

#[test]
fn gitcafe_stacks_merge_bottom_up() {
    let w = World::ready(true);
    for n in 1..=2 {
        w.cafe.pull(n, &format!("Layer {n}"), "ken");
    }
    w.cafe.st.lock().unwrap().items.get_mut(&(true, 2)).unwrap()["targetBranch"] = json!("topic-1");
    for n in 1..=2 {
        w.tell("pull.created", n, "ken", json!({}));
    }
    let (one, two) = (w.id("enfour/butter#1:"), w.id("enfour/butter#2:"));
    let v = w.act(
        &one,
        "merge_stack",
        json!({"confirmed": true, "delete_branch": true}),
    );
    assert!(said(&v).contains("repository's own setting"), "{v}");
    let v = w.act(&one, "merge_stack", json!({"confirmed": true}));
    assert_eq!(
        v["result"]["merged"].as_array().map(Vec::len),
        Some(2),
        "{v}"
    );
    // The second was pointed at main first, with the version it had.
    let moved = &w.cafe.calls("PATCH", "/pulls/2")[0];
    assert_eq!(moved["targetBranch"], "main");
    assert!(moved["expectedVersion"].is_number());
    assert_eq!(
        (w.state(&one), w.state(&two)),
        ("Merged".into(), "Merged".into())
    );
}

#[test]
fn gitcafe_accounts_sign_up() {
    let cafe = Cafe::start();
    // People join this server by invite.
    let sv = crate::tests_onboarding::server();
    let url = sv.url.clone();
    let aiko = sv.admin();
    let v = err(
        &aiko,
        json!({"action": "signup_settings", "git": [{"host": "git.example.com", "kind": "gitcafe", "orgs": ["kiln"]}]}),
    );
    assert!(said(&v).contains("https://git.cafe"), "{v}");
    ok(
        &aiko,
        json!({"action": "signup_settings", "git": [{"url": cafe.url, "kind": "gitcafe", "orgs": ["kiln"], "repos": ["kiln/oven"]}]}),
    );
    let ken = sv.client("ken");
    let host = cafe.url.trim_start_matches("http://").to_string();
    let verify = |who: &str| {
        ok(
            &ken,
            json!({"action": "git_verify", "server": url, "host": host, "token": format!("cafe-token-{who}")}),
        )
    };
    // A member, and someone who may write to the repository.
    let v = verify("ken");
    assert_eq!(
        (&v["may_register"], &v["git"]["login"]),
        (&json!(true), &json!("ken"))
    );
    assert_eq!(verify("cy")["may_register"], true);
    // An outside collaborator, a reader, a stranger.
    for who in ["mal", "rita", "zoe"] {
        assert_eq!(verify(who)["may_register"], false, "{who}");
    }
    let v = ok(
        &aiko,
        json!({"action": "git_people", "repo": format!("{}/kiln/oven", cafe.url), "token": "cafe-token-aiko"}),
    );
    assert_eq!(
        v["people"][0],
        json!({"login": "cy", "name": "CY", "email": null})
    );
}

/// Not a test: the stand-in on its own, to try an app against.
///
/// `cargo test -p blastfurnace-client --lib tests_gitcafe::stand_in -- --ignored --nocapture`
///
/// It prints its address and runs until stopped. Connect
/// `ADDRESS/enfour/butter` to a debug build of the server on this Mac (a
/// release build only takes git.cafe), with a token that starts
/// `cafe-token-`. Then:
///
/// - `POST /_hook {"url": "http://…/hooks/h_…", "secret": "…"}`: where its
///   events go and the secret that signs them;
/// - `POST /_play {"type": "pull.created", "number": 7}`: sends an event
///   (pull requests 7 to 9 and issue 3 exist); `"set": {"state": "closed"}`
///   changes the item first;
/// - `POST /_mode {"mode": "later"}`: merges answer 202 until it is `now`;
///   also `down`, `lost`, `conflict`, `busy` (429).
#[test]
#[ignore]
fn stand_in() {
    let cafe = Cafe::start();
    for n in 7..=9 {
        cafe.pull(n, &format!("Change {n}"), "ken");
    }
    cafe.issue(3, "It splashes", "rita");
    println!("GitCafe stand-in: {}/{REPO}", cafe.url);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
