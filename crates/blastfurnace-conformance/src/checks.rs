// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The checks, in the order they run. Later checks use what earlier ones
//! made (accounts, spaces, posts); when a check they need didn't work, they
//! are skipped rather than failed.

use crate::{CheckResult, Options, Report, Status};
use anyhow::{anyhow, ensure, Context, Result};
use blastfurnace_proto::capabilities::{negotiate, Capabilities};
use blastfurnace_proto::dht::{self, CompanyRecord};
use blastfurnace_proto::{
    b64, new_id, now_ms, unb64, Card, CardAction, CardField, CommentKind, DeviceKey, Event, Op,
    PostType, Role, Signed, SpaceKind, TaskDep, TaskStatus,
};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[path = "chat_checks.rs"]
mod chat_checks;
#[path = "community_checks.rs"]
mod community_checks;
#[path = "feature_checks.rs"]
mod feature_checks;
#[path = "fed_checks.rs"]
mod fed_checks;

// ---- HTTP ----

#[derive(Clone)]
struct Http {
    base: String,
    client: reqwest::blocking::Client,
}

struct Resp {
    status: u16,
    body: Value,
    text: String,
    retry_after: Option<String>,
    headers: reqwest::header::HeaderMap,
}

impl Resp {
    /// A response header as text, or "" when it is missing.
    fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    }
}

impl Resp {
    /// A JSON object answer with status 200.
    fn ok(self) -> Result<Value> {
        ensure!(
            self.status == 200,
            "expected 200, got {}: {}",
            self.status,
            clip(&self.text)
        );
        ensure!(
            self.body.is_object() || self.body.is_array(),
            "expected a JSON answer, got {}",
            clip(&self.text)
        );
        Ok(self.body)
    }

    /// An error answer: one of `statuses`, with a JSON body `{"error": "…"}`.
    fn error(&self, statuses: &[u16]) -> Result<String> {
        ensure!(
            statuses.contains(&self.status),
            "expected status {statuses:?}, got {}: {}",
            self.status,
            clip(&self.text)
        );
        let msg = self.body["error"].as_str().unwrap_or_default();
        ensure!(
            !msg.is_empty(),
            "an error answer is a JSON object with a non-empty \"error\" string; got {}",
            clip(&self.text)
        );
        Ok(msg.to_string())
    }
}

fn clip(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() > 200 {
        format!("{}…", s.chars().take(200).collect::<String>())
    } else {
        s.to_string()
    }
}

impl Http {
    fn send(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Result<Resp> {
        let m = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut r = self.client.request(m, format!("{}{path}", self.base));
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        if let Some(b) = body {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                r = r.header("content-type", "application/json");
            }
            r = r.body(b);
        }
        let resp = r
            .send()
            .with_context(|| format!("{method} {path}: no answer"))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let headers = resp.headers().clone();
        let text = resp.text().unwrap_or_default();
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok(Resp {
            status,
            body,
            text,
            retry_after,
            headers,
        })
    }

    fn get(&self, path: &str, token: Option<&str>) -> Result<Resp> {
        self.send("GET", path, token, None, &[])
    }

    fn post(&self, path: &str, token: Option<&str>, body: &Value) -> Result<Resp> {
        self.send(
            "POST",
            path,
            token,
            Some(body.to_string().into_bytes()),
            &[],
        )
    }

    fn put(&self, path: &str, token: Option<&str>, body: &Value) -> Result<Resp> {
        self.send("PUT", path, token, Some(body.to_string().into_bytes()), &[])
    }
}

// ---- Accounts ----

#[derive(Clone)]
struct User {
    handle: String,
    password: String,
    account: String,
    token: String,
    key: DeviceKey,
    device: String,
}

impl User {
    fn ev(&self, space: &str, op: Op) -> Signed {
        Event::new(space, &self.account, &self.device, op).sign(&self.key)
    }
}

// ---- Running checks ----

/// A check that couldn't run, as opposed to one that failed.
#[derive(Debug)]
struct Skipped(String);

impl std::fmt::Display for Skipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Skipped {}

fn skip(why: &str) -> anyhow::Error {
    anyhow::Error::new(Skipped(why.to_string()))
}

enum Verdict {
    Pass(String),
    Warn(String),
}

fn pass() -> Result<Verdict> {
    Ok(Verdict::Pass(String::new()))
}

struct Ctx {
    http: Http,
    opts: Options,
    results: Vec<CheckResult>,
    wk: Value,
    caps: Option<Capabilities>,
    invites: Vec<String>,
    a: Option<User>,
    /// A second device of the first account, and its token.
    a2: Option<User>,
    b: Option<User>,
    a_admin: bool,
    /// A closed space of A's, with a post in it.
    closed: Option<String>,
    post: Option<String>,
    /// The highest seq A has seen.
    seq: i64,
    /// Ids of events the server should have refused.
    refused: Vec<String>,
}

impl Ctx {
    fn check(
        &mut self,
        id: &str,
        section: &str,
        title: &str,
        feature: Option<&str>,
        f: impl FnOnce(&mut Ctx) -> Result<Verdict>,
    ) {
        let advertised = match feature {
            None => true,
            Some(name) => self.caps.as_ref().is_some_and(|c| c.has(name, 1)),
        };
        let (status, detail) = if !advertised {
            (
                Status::Skip,
                format!("feature {} isn't advertised", feature.unwrap_or_default()),
            )
        } else {
            match f(self) {
                Ok(Verdict::Pass(d)) => (Status::Pass, d),
                Ok(Verdict::Warn(d)) => (Status::Warn, d),
                Err(e) => match e.downcast_ref::<Skipped>() {
                    Some(s) => (Status::Skip, s.0.clone()),
                    None => (Status::Fail, format!("{e:#}")),
                },
            }
        };
        self.results.push(CheckResult {
            id: id.into(),
            section: section.into(),
            title: title.into(),
            feature: feature.map(str::to_string),
            status,
            detail,
        });
    }

    fn a(&self) -> Result<User> {
        self.a
            .clone()
            .ok_or_else(|| skip("needs the first account"))
    }

    fn b(&self) -> Result<User> {
        self.b
            .clone()
            .ok_or_else(|| skip("needs a second account (open registration or two invites)"))
    }

    fn closed(&self) -> Result<(String, String)> {
        match (&self.closed, &self.post) {
            (Some(s), Some(p)) => Ok((s.clone(), p.clone())),
            _ => Err(skip("needs the space and post made by sync.submit")),
        }
    }

    /// POST /v1/events; one result per event, in order.
    fn submit(&self, u: &User, events: &[Value]) -> Result<Vec<Value>> {
        let r = self
            .http
            .post("/v1/events", Some(&u.token), &json!({ "events": events }))?
            .ok()?;
        let results = r["results"]
            .as_array()
            .context("the answer has a \"results\" array")?
            .clone();
        ensure!(
            results.len() == events.len(),
            "{} events sent, {} results",
            events.len(),
            results.len()
        );
        for (res, ev) in results.iter().zip(events) {
            ensure!(
                res["id"] == ev["id"],
                "results are in the order the events were sent, each with its id"
            );
        }
        Ok(results)
    }

    fn submit_signed(&self, u: &User, s: &Signed) -> Result<Value> {
        Ok(self.submit(u, &[serde_json::to_value(s)?])?.remove(0))
    }

    /// Submits and expects the host to accept: returns the seq.
    fn accept(&mut self, u: &User, s: &Signed, what: &str) -> Result<i64> {
        let r = self.submit_signed(u, s)?;
        let seq = accepted(&r).with_context(|| format!("{what} should be accepted"))?;
        self.seq = self.seq.max(seq);
        Ok(seq)
    }

    /// Submits and expects the host to refuse: returns the error.
    fn refuse(&mut self, u: &User, s: &Value, what: &str) -> Result<String> {
        let r = self.submit(u, std::slice::from_ref(s))?.remove(0);
        let e = refused(&r).with_context(|| format!("{what} should be refused"))?;
        if let Some(id) = s["id"].as_str() {
            self.refused.push(id.to_string());
        }
        Ok(e)
    }

    fn refuse_signed(&mut self, u: &User, s: &Signed, what: &str) -> Result<String> {
        self.refuse(u, &serde_json::to_value(s)?, what)
    }

    /// Every log entry the account may see after `since`.
    fn events_since(&self, u: &User, since: i64) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut since = since;
        for _ in 0..50 {
            let r = self
                .http
                .get(&format!("/v1/events?since={since}"), Some(&u.token))?
                .ok()?;
            let entries = r["entries"].as_array().context("entries")?.clone();
            let next = r["next"].as_i64().context("next")?;
            out.extend(entries);
            if r["more"] != true || next <= since {
                break;
            }
            since = next;
        }
        Ok(out)
    }

    fn register(&mut self, label: &str) -> Result<User> {
        self.register_as(label, false)
    }

    /// Registers a person, or with `agent` an agent account.
    fn register_as(&mut self, label: &str, agent: bool) -> Result<User> {
        let open = self.wk["registration"] == "open";
        let invite = if open {
            None
        } else {
            Some(if self.invites.is_empty() {
                return Err(skip(
                    "registration is by invite and no (more) --invite codes were given",
                ));
            } else {
                self.invites.remove(0)
            })
        };
        let key = DeviceKey::generate();
        let handle = format!(
            "cf-{}-{label}",
            &new_id("x")[2..14] // 12 hex digits
        );
        let password = format!("cf-{}", &new_id("x")[2..]);
        let mut body = json!({
            "handle": handle,
            "name": format!("Conformance {label}"),
            "password": password,
            "device": { "public": key.public().to_b64(), "name": "blastfurnace-conformance" },
        });
        if agent {
            body["agent"] = json!(true);
        }
        if let Some(i) = invite {
            body["invite"] = json!(i);
        }
        // A fresh server registers only with its setup token; once it has
        // an admin the token is ignored.
        if self.wk["setup"]["needed"] == true {
            match &self.opts.setup_token {
                Some(t) => body["setup_token"] = json!(t),
                None => {
                    return Err(skip(
                        "the server needs setup: give --setup-token (the file setup-token in its data folder)",
                    ))
                }
            }
        }
        let r = self.http.post("/v1/register", None, &body)?.ok()?;
        let token = r["token"].as_str().context("token")?.to_string();
        ensure!(!token.is_empty(), "the token is empty");
        let account = r["account"]["id"]
            .as_str()
            .context("account.id")?
            .to_string();
        ensure!(account.starts_with("a_"), "account ids start with a_");
        ensure!(r["account"]["handle"] == handle, "account.handle");
        ensure!(
            r["device"] == key.public().id(),
            "device is the id of the key sent ({}), got {}",
            key.public().id(),
            r["device"]
        );
        ensure!(r["admin"].is_boolean(), "admin is a boolean");
        if label == "a" {
            self.a_admin = r["admin"] == true;
        }
        Ok(User {
            handle,
            password,
            account,
            token,
            device: key.public().id(),
            key,
        })
    }
}

fn accepted(r: &Value) -> Result<i64> {
    ensure!(
        r.get("error").is_none_or(Value::is_null),
        "refused: {}",
        r["error"]
    );
    let seq = r["seq"].as_i64().context("an accepted event has a seq")?;
    ensure!(seq > 0, "seq is positive");
    Ok(seq)
}

fn refused(r: &Value) -> Result<String> {
    ensure!(
        r.get("seq").is_none_or(Value::is_null),
        "accepted at seq {}",
        r["seq"]
    );
    let e = r["error"].as_str().unwrap_or_default();
    ensure!(
        !e.is_empty(),
        "a refused event's result has an error string"
    );
    Ok(e.to_string())
}

// ---- Ops ----

fn space_op(kind: SpaceKind) -> Op {
    Op::SpaceCreate {
        name: "Conformance".into(),
        topic: "Made by blastfurnace-conformance".into(),
        space_kind: kind,
        project: false,
        e2ee: false,
    }
}

fn post_op(post: &str, title: &str, card: Option<Card>) -> Op {
    Op::PostCreate {
        post: post.into(),
        title: title.into(),
        body: "Checked by the conformance suite: 日本語 🔥".into(),
        post_type: PostType::Discussion,
        no_bump: false,
        card,
    }
}

fn comment_op(comment: &str, post: &str, parent: Option<&str>, body: &str) -> Op {
    Op::CommentCreate {
        comment: comment.into(),
        post: post.into(),
        parent: parent.map(str::to_string),
        body: body.into(),
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: None,
    }
}

fn member_op(account: &str, role: Role) -> Op {
    Op::MemberSet {
        account: account.into(),
        role,
    }
}

fn task_op(task: &str, post: &str, start: Option<i64>, due: Option<i64>, deps: &[&str]) -> Op {
    Op::TaskSet {
        task: task.into(),
        post: post.into(),
        comment: None,
        title: "Conformance task".into(),
        owner: None,
        due,
        status: TaskStatus::Todo,
        priority: 0,
        labels: vec![],
        start,
        milestone: None,
        depends_on: (!deps.is_empty()).then(|| {
            deps.iter()
                .map(|t| TaskDep {
                    task: t.to_string(),
                    lag_days: 0,
                })
                .collect()
        }),
        clear: vec![],
        work: Default::default(),
        estimate_minutes: None,
    }
}

fn card() -> Card {
    Card {
        kind: "conformance.check".into(),
        title: "Conformance".into(),
        fields: vec![
            CardField {
                label: "State".into(),
                value: "Open".into(),
            },
            CardField {
                label: "日本語".into(),
                value: "🔥".into(),
            },
        ],
        actions: vec![CardAction {
            id: "resolve".into(),
            label: "Resolve".into(),
            action: "resolve".into(),
            params: json!({ "post": "p_x", "n": 3, "nested": { "b": [1, 2], "a": null } }),
        }],
    }
}

/// The same event with one byte of its signature changed.
fn flip_sig(s: &Signed, at: usize) -> Result<Value> {
    let mut sig = unb64(&s.sig)?;
    sig[at] ^= 0x01;
    let mut v = serde_json::to_value(s)?;
    v["sig"] = json!(b64(&sig));
    Ok(v)
}

fn has_event(entries: &[Value], id: &str) -> bool {
    entries.iter().any(|e| e["event"]["id"] == id)
}

// ---- The suite ----

pub fn run(opts: &Options) -> Report {
    let client = reqwest::blocking::Client::builder()
        .timeout(opts.timeout.max(Duration::from_secs(30)))
        .build()
        .expect("HTTP client");
    let mut c = Ctx {
        http: Http {
            base: opts.server.clone(),
            client,
        },
        opts: opts.clone(),
        results: Vec::new(),
        wk: Value::Null,
        caps: None,
        invites: opts.invites.clone(),
        a: None,
        a2: None,
        b: None,
        a_admin: false,
        closed: None,
        post: None,
        seq: 0,
        refused: Vec::new(),
    };
    well_known(&mut c);
    accounts(&mut c);
    sync(&mut c);
    permissions(&mut c);
    features(&mut c);
    fed_checks::checks(&mut c);
    feature_checks::checks(&mut c);
    community_checks::checks(&mut c);
    chat_checks::checks(&mut c);
    sessions_end(&mut c);
    rate_limits(&mut c);
    Report {
        server: c.opts.server.clone(),
        software: c.wk["software"].as_str().map(str::to_string),
        checks: c.results,
    }
}

fn well_known(c: &mut Ctx) {
    c.check(
        "wellknown.document",
        "7.1",
        "GET /.well-known/blastfurnace is a valid capability document",
        None,
        |c| {
            let v = c.http.get("/.well-known/blastfurnace", None)?.ok()?;
            c.wk = v.clone();
            ensure!(
                v["protocol"] == "blastfurnace",
                "protocol is \"blastfurnace\""
            );
            let version = v["version"].as_u64().context("version is a whole number")?;
            let min = v["min_version"]
                .as_u64()
                .context("min_version is a whole number")?;
            ensure!(min >= 1 && min <= version, "1 <= min_version <= version");
            ensure!(
                v["software"].as_str().is_some_and(|s| !s.is_empty()),
                "software is a non-empty string"
            );
            let f = v["features"].as_object().context("features is an object")?;
            for (k, n) in f {
                ensure!(
                    n.as_u64().is_some_and(|n| n >= 1),
                    "feature {k} has a version number of 1 or more"
                );
            }
            ensure!(
                v["digest"].as_str().is_some_and(|s| !s.is_empty()),
                "digest is a non-empty string"
            );
            ensure!(
                matches!(v["registration"].as_str(), Some("open" | "invite")),
                "registration is \"open\" or \"invite\""
            );
            if let Some(s) = v.get("signatures").filter(|s| !s.is_null()) {
                ensure!(
                    s == "ed25519+ml-dsa-65",
                    "signatures, when present, is \"ed25519+ml-dsa-65\""
                );
            }
            c.caps = Some(Capabilities::from_json(&v)?);
            pass()
        },
    );
    c.check(
        "wellknown.negotiate",
        "7.2",
        "The server speaks protocol version 1",
        None,
        |c| {
            let there = c
                .caps
                .clone()
                .ok_or_else(|| skip("no capability document"))?;
            let here = Capabilities::new("blastfurnace-conformance", []);
            let g = negotiate(&here, &there)?;
            ensure!(g.version == 1, "agreed version {}", g.version);
            pass()
        },
    );
    c.check(
        "wellknown.digest",
        "7.3",
        "The digest is the hash of the document's fields",
        None,
        |c| {
            let there = c.caps.clone().ok_or_else(|| skip("no capability document"))?;
            let mut v = c.wk.clone();
            v["digest"] = json!("");
            let want = Capabilities::from_json(&v)?.digest;
            if want == there.digest {
                pass()
            } else {
                Ok(Verdict::Warn(format!(
                    "digest {} isn't the recommended {want}; clients still work, as they only compare digests",
                    there.digest
                )))
            }
        },
    );
    c.check(
        "wellknown.core-features",
        "7.4",
        "The core features are advertised",
        None,
        |c| {
            let there = c
                .caps
                .clone()
                .ok_or_else(|| skip("no capability document"))?;
            let missing: Vec<&str> = ["posts", "comments", "tasks"]
                .into_iter()
                .filter(|f| !there.has(f, 1))
                .collect();
            if missing.is_empty() {
                pass()
            } else {
                Ok(Verdict::Warn(format!(
                    "not advertised: {}",
                    missing.join(", ")
                )))
            }
        },
    );
    c.check(
        "errors.unauthenticated",
        "8.2",
        "A call without a token is refused with 401 and a JSON error",
        None,
        |c| {
            c.http.get("/v1/me", None)?.error(&[401])?;
            c.http
                .post("/v1/events", None, &json!({ "events": [] }))?
                .error(&[401])?;
            pass()
        },
    );
    c.check(
        "errors.json-body",
        "8.2",
        "Requests the server can't read get a JSON error too: a body that isn't JSON, a missing member, an unknown path",
        None,
        |c| {
            let r = c
                .http
                .send("POST", "/v1/login", None, Some(b"not json".to_vec()), &[])?;
            r.error(&[400, 415, 422])?;
            let r = c.http.post("/v1/login", None, &json!({"handle": "x"}))?;
            r.error(&[400, 422])?;
            let r = c.http.send(
                "POST",
                "/v1/login",
                None,
                None,
                &[("content-type", "text/plain")],
            )?;
            r.error(&[400, 415])?;
            c.http.get("/v1/no-such-endpoint", None)?.error(&[404])?;
            pass()
        },
    );
    c.check(
        "errors.bad-token",
        "8.4",
        "An unknown token is refused with 401",
        None,
        |c| {
            c.http
                .get("/v1/me", Some("not-a-real-token"))?
                .error(&[401])?;
            pass()
        },
    );
}

fn accounts(c: &mut Ctx) {
    c.check(
        "auth.setup-required",
        "8.4",
        "A server waiting for setup refuses registration without its setup token",
        None,
        |c| {
            if c.wk["setup"]["needed"] != true {
                return Err(skip("the server is set up"));
            }
            let k = DeviceKey::generate();
            let r = c.http.post(
                "/v1/register",
                None,
                &json!({"handle": format!("cf-{}", &new_id("x")[2..14]), "name": "Too soon",
                        "password": "a long enough passphrase", "setup_token": "bfsetup_not-the-token",
                        "device": {"public": k.public().to_b64(), "name": "x"}}),
            )?;
            r.error(&[403])?;
            ensure!(r.body.get("token").is_none(), "no token before setup");
            ensure!(r.body["code"] == "setup_required", "code setup_required, got {}", r.body["code"]);
            pass()
        },
    );
    c.check(
        "auth.register",
        "8.4",
        "Register an account with a device key",
        None,
        |c| {
            c.a = Some(c.register("a")?);
            pass()
        },
    );
    c.check(
        "auth.register-another",
        "8.4",
        "Register a second account",
        None,
        |c| {
            c.a()?;
            c.b = Some(c.register("b")?);
            pass()
        },
    );
    c.check(
        "auth.register-taken",
        "8.4",
        "A handle can't be registered twice",
        None,
        |c| {
            let a = c.a()?;
            let k = DeviceKey::generate();
            let r = c.http.post(
                "/v1/register",
                None,
                &json!({"handle": a.handle, "name": "Twice", "password": "another long passphrase",
                        "device": {"public": k.public().to_b64(), "name": "x"}}),
            )?;
            r.error(&[400, 403, 409])?;
            ensure!(
                r.body.get("token").is_none(),
                "no token for a refused registration"
            );
            pass()
        },
    );
    c.check(
        "auth.register-bad-key",
        "8.4",
        "A malformed device key is refused",
        None,
        |c| {
            c.a()?;
            let r = c.http.post(
                "/v1/register",
                None,
                &json!({"handle": format!("cf-{}", &new_id("x")[2..14]), "name": "Bad key",
                        "password": "a long enough passphrase", "device": {"public": "AAAA", "name": "x"}}),
            )?;
            r.error(&[400, 403])?;
            pass()
        },
    );
    c.check(
        "auth.me",
        "8.4",
        "GET /v1/me names the account and device",
        None,
        |c| {
            let a = c.a()?;
            let v = c.http.get("/v1/me", Some(&a.token))?.ok()?;
            ensure!(v["account"]["id"] == a.account, "account.id");
            ensure!(v["device"] == a.device, "device");
            let devices = v["devices"].as_array().context("devices")?;
            ensure!(
                devices
                    .iter()
                    .any(|d| d["id"] == a.device && d["public"] == a.key.public().to_b64()),
                "devices lists this device with its public key"
            );
            pass()
        },
    );
    c.check(
        "auth.login",
        "8.4",
        "Sign in with a new device key",
        None,
        |c| {
            let a = c.a()?;
            let k = DeviceKey::generate();
            let v = c
                .http
                .post(
                    "/v1/login",
                    None,
                    &json!({"handle": a.handle, "password": a.password,
                            "device": {"public": k.public().to_b64(), "name": "second"}}),
                )?
                .ok()?;
            ensure!(v["device"] == k.public().id(), "device is the new key's id");
            ensure!(v["account"]["id"] == a.account, "account.id");
            let token = v["token"].as_str().context("token")?.to_string();
            ensure!(token != a.token, "a new session has a new token");
            c.a2 = Some(User {
                token,
                device: k.public().id(),
                key: k,
                ..a
            });
            pass()
        },
    );
    c.check(
        "auth.login-wrong-password",
        "8.4",
        "A wrong password is refused with 401",
        None,
        |c| {
            let a = c.a()?;
            let k = DeviceKey::generate();
            c.http
                .post(
                    "/v1/login",
                    None,
                    &json!({"handle": a.handle, "password": "wrong wrong wrong",
                            "device": {"public": k.public().to_b64(), "name": "x"}}),
                )?
                .error(&[401])?;
            pass()
        },
    );
    c.check(
        "auth.directory",
        "8.4",
        "The directory lists accounts and device keys with a version",
        None,
        |c| {
            let a = c.a()?;
            let v = c.http.get("/v1/directory", Some(&a.token))?.ok()?;
            ensure!(v["version"].is_i64(), "version is a number");
            let accounts = v["accounts"].as_array().context("accounts")?;
            ensure!(
                accounts
                    .iter()
                    .any(|x| x["id"] == a.account && x["handle"] == a.handle),
                "accounts lists this account"
            );
            let devices = v["devices"].as_array().context("devices")?;
            let mine: Vec<&Value> = devices
                .iter()
                .filter(|d| d["account"] == a.account)
                .collect();
            ensure!(
                mine.iter()
                    .any(|d| d["id"] == a.device && d["public"] == a.key.public().to_b64()),
                "devices lists the first device with its public key"
            );
            if let Some(a2) = &c.a2 {
                ensure!(
                    mine.iter().any(|d| d["id"] == a2.device),
                    "devices lists the second device"
                );
            }
            pass()
        },
    );
}

fn sync(c: &mut Ctx) {
    c.check(
        "sync.submit",
        "8.5",
        "Signed events are accepted in order, each given a seq",
        None,
        |c| {
            let a = c.a()?;
            let space = new_id("s");
            let post = new_id("p");
            let s1 = a.ev(&space, space_op(SpaceKind::Closed));
            let s2 = a.ev(&space, post_op(&post, "First post", None));
            let r = c.submit(
                &a,
                &[serde_json::to_value(&s1)?, serde_json::to_value(&s2)?],
            )?;
            let q1 = accepted(&r[0]).context("space_create")?;
            let q2 = accepted(&r[1]).context("post_create")?;
            ensure!(q2 > q1, "later events get higher seqs ({q1}, {q2})");
            c.seq = c.seq.max(q2);
            c.closed = Some(space);
            c.post = Some(post);
            pass()
        },
    );
    c.check(
        "sync.round-trip",
        "8.5",
        "GET /v1/events gives back the signed events exactly",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let comment = new_id("c");
            let s = a.ev(&space, comment_op(&comment, &post, None, "A reply"));
            let sent = serde_json::to_value(&s)?;
            let seq = c.accept(&a, &s, "comment_create")?;
            let r = c
                .http
                .get(&format!("/v1/events?since={}", seq - 1), Some(&a.token))?
                .ok()?;
            let entries = r["entries"].as_array().context("entries")?;
            let e = entries
                .iter()
                .find(|e| e["event"]["id"] == s.id)
                .context("the event is in the log")?;
            ensure!(e["seq"] == seq, "the entry has the seq the submit gave");
            ensure!(
                e["event"] == sent,
                "the entry's event is the signed event as sent"
            );
            let back: Signed = serde_json::from_value(e["event"].clone())?;
            back.verify(&a.key.public())?;
            ensure!(r["next"].as_i64().is_some_and(|n| n >= seq), "next >= seq");
            ensure!(r["more"].is_boolean(), "more is a boolean");
            ensure!(
                r["directory_version"].is_i64(),
                "directory_version is a number"
            );
            ensure!(
                r["capabilities"] == c.wk["digest"],
                "capabilities is the digest of the well-known document"
            );
            let mut last = 0;
            for e in entries {
                let q = e["seq"].as_i64().context("seq")?;
                ensure!(q > last, "entries come in seq order");
                last = q;
            }
            pass()
        },
    );
    c.check(
        "sync.space-backfill",
        "8.5",
        "GET /v1/spaces/{id}/events gives a member the space's history",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let r = c
                .http
                .get(
                    &format!("/v1/spaces/{space}/events?since=0"),
                    Some(&a.token),
                )?
                .ok()?;
            let entries = r["entries"].as_array().context("entries")?;
            ensure!(entries.len() >= 3, "the space has at least 3 events");
            ensure!(
                entries[0]["event"]["event"]["op"]["kind"] == "space_create",
                "the first is space_create"
            );
            ensure!(
                entries
                    .iter()
                    .all(|e| e["event"]["event"]["space"] == space.as_str()),
                "every entry is of this space"
            );
            ensure!(r["more"].is_boolean(), "more is a boolean");
            pass()
        },
    );
    c.check(
        "sync.long-poll",
        "8.5",
        "A long poll with nothing new waits, then answers empty",
        None,
        |c| {
            let a = c.a()?;
            // Find the end of the log for this account.
            let all = c.events_since(&a, 0)?;
            let end = all
                .iter()
                .filter_map(|e| e["seq"].as_i64())
                .max()
                .unwrap_or(0);
            let t = Instant::now();
            let r = c
                .http
                .get(&format!("/v1/events?since={end}&wait=2"), Some(&a.token))?
                .ok()?;
            let took = t.elapsed();
            ensure!(r["entries"].as_array().is_some(), "entries");
            if r["entries"].as_array().is_some_and(|e| !e.is_empty()) {
                return Ok(Verdict::Warn(
                    "something else wrote to these spaces during the poll".into(),
                ));
            }
            ensure!(
                r["next"].as_i64().is_some_and(|n| n >= end),
                "next is at least since"
            );
            ensure!(took < Duration::from_secs(15), "answered within the wait");
            if took < Duration::from_millis(1500) {
                return Ok(Verdict::Warn(format!(
                    "answered after {} ms, before the 2 s wait",
                    took.as_millis()
                )));
            }
            pass()
        },
    );
    c.check(
        "sync.long-poll-wakes",
        "8.5",
        "A waiting long poll answers soon after a new event",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let all = c.events_since(&a, 0)?;
            let end = all
                .iter()
                .filter_map(|e| e["seq"].as_i64())
                .max()
                .unwrap_or(0);
            let http = c.http.clone();
            let token = a.token.clone();
            let waiter = std::thread::spawn(move || {
                let t = Instant::now();
                let r = http.get(&format!("/v1/events?since={end}&wait=20"), Some(&token));
                (t.elapsed(), r.and_then(Resp::ok))
            });
            std::thread::sleep(Duration::from_millis(500));
            let s = a.ev(&space, comment_op(&new_id("c"), &post, None, "Wake up"));
            c.accept(&a, &s, "comment_create")?;
            let (took, r) = waiter.join().map_err(|_| anyhow!("poll thread"))?;
            let r = r?;
            ensure!(
                has_event(r["entries"].as_array().context("entries")?, &s.id),
                "the poll answered with the new event"
            );
            ensure!(
                took < Duration::from_secs(10),
                "answered {} ms after it started",
                took.as_millis()
            );
            pass()
        },
    );
    c.check(
        "sync.duplicate",
        "6.5",
        "Resending an event is answered with its seq, not applied twice",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let s = a.ev(&space, comment_op(&new_id("c"), &post, None, "Once"));
            let seq = c.accept(&a, &s, "comment_create")?;
            let again = c.submit_signed(&a, &s)?;
            ensure!(
                again["seq"] == seq,
                "the resend is answered with the first seq {seq}: {again}"
            );
            ensure!(again["duplicate"] == true, "duplicate: true");
            let later = c.events_since(&a, seq)?;
            ensure!(!has_event(&later, &s.id), "it isn't logged again");
            pass()
        },
    );
    c.check(
        "sync.batch-size",
        "8.5",
        "A batch of 200 events is taken; a bigger one may be refused with 413",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let s = a.ev(&space, comment_op(&new_id("c"), &post, None, "Batch"));
            c.accept(&a, &s, "comment_create")?;
            let v = serde_json::to_value(&s)?;
            let r = c.submit(&a, &vec![v.clone(); 200])?;
            ensure!(
                r.iter().all(|x| x["duplicate"] == true),
                "200 resends are each answered as duplicates"
            );
            let big = c.http.post(
                "/v1/events",
                Some(&a.token),
                &json!({ "events": vec![v; 201] }),
            )?;
            if big.status != 200 {
                big.error(&[413])?;
            }
            pass()
        },
    );
    c.check(
        "sync.malformed-in-batch",
        "8.5",
        "A malformed event in a batch is refused as one result; the others are applied",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let good1 = a.ev(&space, comment_op(&new_id("c"), &post, None, "Before"));
            let good2 = a.ev(&space, comment_op(&new_id("c"), &post, None, "After"));
            let mut unknown =
                serde_json::to_value(a.ev(&space, comment_op(&new_id("c"), &post, None, "Odd")))?;
            unknown["event"]["op"]["kind"] = json!("no_such_op");
            let mut missing = serde_json::to_value(a.ev(&space, post_op(&new_id("p"), "x", None)))?;
            missing["event"]
                .as_object_mut()
                .context("event")?
                .remove("author");
            let r = c.submit(
                &a,
                &[
                    serde_json::to_value(&good1)?,
                    unknown.clone(),
                    missing.clone(),
                    serde_json::to_value(&good2)?,
                ],
            )?;
            accepted(&r[0]).context("the event before")?;
            refused(&r[1]).context("an unknown op kind")?;
            refused(&r[2]).context("a missing author")?;
            accepted(&r[3]).context("the event after")?;
            ensure!(
                r[1]["id"] == unknown["id"],
                "the refused result names the event's id"
            );
            for v in [&unknown, &missing] {
                if let Some(id) = v["id"].as_str() {
                    c.refused.push(id.to_string());
                }
            }
            pass()
        },
    );
    c.check(
        "sync.bad-signature",
        "4.5",
        "An event whose Ed25519 or ML-DSA-65 half doesn't verify is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let s = a.ev(&space, post_op(&new_id("p"), "Forged", None));
            c.refuse(&a, &flip_sig(&s, 5)?, "a changed Ed25519 signature")?;
            let s = a.ev(&space, post_op(&new_id("p"), "Forged", None));
            c.refuse(
                &a,
                &flip_sig(&s, 64 + 100)?,
                "a changed ML-DSA-65 signature",
            )?;
            let s = a.ev(&space, post_op(&new_id("p"), "Forged", None));
            let mut v = serde_json::to_value(&s)?;
            let sig = unb64(&s.sig)?;
            v["sig"] = json!(b64(&sig[..64]));
            c.refuse(&a, &v, "an Ed25519 signature alone")?;
            pass()
        },
    );
    c.check(
        "sync.tampered",
        "4.5",
        "An event changed after signing is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let s = a.ev(&space, post_op(&new_id("p"), "Original", None));
            let mut v = serde_json::to_value(&s)?;
            v["event"]["op"]["title"] = json!("Changed");
            c.refuse(&a, &v, "a changed title")?;
            pass()
        },
    );
    c.check(
        "sync.bad-id",
        "4.3",
        "An event whose id isn't the hash of its content is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let s = a.ev(&space, post_op(&new_id("p"), "Wrong id", None));
            let mut v = serde_json::to_value(&s)?;
            v["id"] = json!(format!("e_{}", b64(&[7u8; 32])));
            c.refuse(&a, &v, "a wrong id")?;
            pass()
        },
    );
    c.check(
        "sync.not-canonical-fields",
        "4.2",
        "Fields the sender leaves out or adds change the bytes, so the event is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            // Signed over an op without its always-present `body`.
            let post = new_id("p");
            let mut ev = serde_json::to_value(Event::new(
                &space,
                &a.account,
                &a.device,
                post_op(&post, "Missing body", None),
            ))?;
            ev["op"].as_object_mut().context("op")?.remove("body");
            let bytes = blastfurnace_proto::canonical::to_vec(&ev);
            let id = {
                use sha2::Digest;
                format!("e_{}", b64(&sha2::Sha256::digest(&bytes)))
            };
            let sig = a.key.sign(blastfurnace_proto::EVENT_CTX, &bytes);
            c.refuse(
                &a,
                &json!({"id": id, "event": ev, "sig": b64(&sig)}),
                "an event signed without a field that is always present",
            )?;
            pass()
        },
    );
    c.check(
        "sync.device-binding",
        "8.5",
        "A session may only send events of its own account and device",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let s = a.ev(&space, post_op(&new_id("p"), "Other device", None));
            let a2 = c.a2.clone().ok_or_else(|| skip("needs auth.login"))?;
            c.refuse_signed(&a2, &s, "another device's event")?;
            let b = c.b()?;
            let s = b.ev(&space, post_op(&new_id("p"), "Other account", None));
            c.refuse_signed(&a, &s, "another account's event")?;
            pass()
        },
    );
    c.check(
        "sync.unknown-device",
        "4.5",
        "An event from a key that isn't in the directory is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let stranger = DeviceKey::generate();
            let s = Event::new(
                &space,
                &a.account,
                &stranger.public().id(),
                post_op(&new_id("p"), "Stranger", None),
            )
            .sign(&stranger);
            c.refuse_signed(&a, &s, "an unknown device's event")?;
            pass()
        },
    );
    c.check(
        "sync.version",
        "4.5",
        "An event of an unsupported protocol version is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let mut ev = Event::new(
                &space,
                &a.account,
                &a.device,
                post_op(&new_id("p"), "From the future", None),
            );
            ev.v = 99;
            c.refuse_signed(&a, &ev.sign(&a.key), "v: 99")?;
            pass()
        },
    );
    c.check(
        "sync.future-timestamp",
        "6.5",
        "An event dated more than 5 minutes ahead is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let mut ev = Event::new(
                &space,
                &a.account,
                &a.device,
                post_op(&new_id("p"), "Tomorrow", None),
            );
            ev.ts = now_ms() + 3_600_000;
            c.refuse_signed(&a, &ev.sign(&a.key), "ts an hour ahead")?;
            pass()
        },
    );
    c.check(
        "sync.causal-order",
        "6.5",
        "An event that refers to something not yet in the log is refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let later_post = new_id("p");
            let s = a.ev(
                &space,
                comment_op(&new_id("c"), &later_post, None, "Too soon"),
            );
            c.refuse_signed(&a, &s, "a comment on a post that doesn't exist yet")?;
            let s = a.ev(
                &space,
                comment_op(&new_id("c"), &post, Some(&new_id("c")), "Orphan"),
            );
            c.refuse_signed(&a, &s, "a reply to a comment that doesn't exist")?;
            let s = a.ev(&new_id("s"), post_op(&new_id("p"), "Nowhere", None));
            c.refuse_signed(&a, &s, "a post in a space that doesn't exist")?;
            // Once the post exists, a comment on it is fine.
            let s = a.ev(&space, post_op(&later_post, "Now it exists", None));
            c.accept(&a, &s, "post_create")?;
            let s = a.ev(
                &space,
                comment_op(&new_id("c"), &later_post, None, "In time"),
            );
            c.accept(&a, &s, "the comment after its post")?;
            pass()
        },
    );
    c.check(
        "sync.validation",
        "5.1",
        "Ops that break the size and shape rules are refused",
        None,
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "  ", None)),
                "an empty title",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&new_id("p"), &"x".repeat(301), None)),
                "a 301-byte title",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, comment_op(&new_id("c"), &post, None, " \n ")),
                "an empty comment",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op("p_../../x", "Bad id", None)),
                "a post id with characters ids can't have",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&post, "Same id again", None)),
                "a post id that is already taken",
            )?;
            pass()
        },
    );
    c.check(
        "sync.refused-not-logged",
        "8.5",
        "No refused event appears in the log",
        None,
        |c| {
            let a = c.a()?;
            ensure!(!c.refused.is_empty(), "nothing was refused yet");
            let all = c.events_since(&a, 0)?;
            for id in &c.refused {
                ensure!(!has_event(&all, id), "refused event {id} is in the log");
            }
            pass()
        },
    );
}

fn permissions(c: &mut Ctx) {
    c.check(
        "perm.closed-hidden",
        "6.3",
        "A non-member can't read, list or sync a closed space",
        None,
        |c| {
            let b = c.b()?;
            let (space, _) = c.closed()?;
            c.http
                .get(
                    &format!("/v1/spaces/{space}/events?since=0"),
                    Some(&b.token),
                )?
                .error(&[403, 404])?;
            let mine = c.events_since(&b, 0)?;
            ensure!(
                !mine
                    .iter()
                    .any(|e| e["event"]["event"]["space"] == space.as_str()),
                "GET /v1/events gives a non-member none of the space's events"
            );
            let j = c.http.get("/v1/spaces/joinable", Some(&b.token))?.ok()?;
            ensure!(
                !j.to_string().contains(&space),
                "the closed space isn't joinable"
            );
            pass()
        },
    );
    c.check(
        "perm.closed-no-join",
        "6.3",
        "A non-member can't join a closed space or post in it",
        None,
        |c| {
            let b = c.b()?;
            let (space, post) = c.closed()?;
            c.refuse_signed(
                &b,
                &b.ev(&space, member_op(&b.account, Role::Member)),
                "joining a closed space",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, post_op(&new_id("p"), "Intruder", None)),
                "a non-member's post",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, comment_op(&new_id("c"), &post, None, "Intruder")),
                "a non-member's comment",
            )?;
            pass()
        },
    );
    c.check(
        "perm.open-join",
        "6.3",
        "Anyone may join an open space as a member, and no higher",
        None,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let open = new_id("s");
            c.accept(&a, &a.ev(&open, space_op(SpaceKind::Open)), "an open space")?;
            let j = c.http.get("/v1/spaces/joinable", Some(&b.token))?.ok()?;
            ensure!(j.to_string().contains(&open), "the open space is joinable");
            c.refuse_signed(
                &b,
                &b.ev(&open, member_op(&b.account, Role::Admin)),
                "joining as admin",
            )?;
            let seq = c.accept(
                &b,
                &b.ev(&open, member_op(&b.account, Role::Member)),
                "joining",
            )?;
            let r = c
                .http
                .get(&format!("/v1/spaces/{open}/events?since=0"), Some(&b.token))?
                .ok()?;
            ensure!(
                r["entries"].as_array().is_some_and(|e| e.len() >= 2),
                "a new member can backfill the space"
            );
            let mine = c.events_since(&b, seq - 1)?;
            ensure!(
                mine.iter().any(|e| e["seq"] == seq),
                "the member's own join is in its event stream"
            );
            pass()
        },
    );
    c.check(
        "perm.guest",
        "6.4",
        "A guest may comment but not post",
        None,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let (space, post) = c.closed()?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Guest)),
                "adding a guest",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, post_op(&new_id("p"), "Guest post", None)),
                "a guest's post",
            )?;
            c.accept(
                &b,
                &b.ev(
                    &space,
                    comment_op(&new_id("c"), &post, None, "Guest comment"),
                ),
                "a guest's comment",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, member_op(&b.account, Role::Admin)),
                "a guest making itself admin",
            )?;
            pass()
        },
    );
    c.check(
        "perm.authors-edit",
        "6.4",
        "Only a post's author or a space admin edits it",
        None,
        |c| {
            let b = c.b()?;
            let (space, post) = c.closed()?;
            c.refuse_signed(
                &b,
                &b.ev(
                    &space,
                    Op::PostEdit {
                        post: post.clone(),
                        title: Some("Taken over".into()),
                        body: None,
                        card: None,
                    },
                ),
                "editing someone else's post",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, Op::Delete { target: post }),
                "deleting someone else's post",
            )?;
            pass()
        },
    );
    c.check(
        "perm.owner",
        "6.4",
        "Only an owner makes an owner; the last owner can't be removed",
        None,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let (space, _) = c.closed()?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Admin)),
                "making an admin",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(&space, member_op(&b.account, Role::Owner)),
                "an admin making itself owner",
            )?;
            c.refuse_signed(
                &b,
                &b.ev(
                    &space,
                    Op::MemberRemove {
                        account: a.account.clone(),
                    },
                ),
                "an admin removing the owner",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    Op::MemberRemove {
                        account: a.account.clone(),
                    },
                ),
                "the last owner leaving",
            )?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&b.account, Role::Guest)),
                "back to guest",
            )?;
            pass()
        },
    );
    c.check(
        "perm.removal",
        "6.4",
        "A removed member hears of it, then can't write or read the space",
        None,
        |c| {
            let a = c.a()?;
            let b = c.b()?;
            let (space, post) = c.closed()?;
            let s = a.ev(
                &space,
                Op::MemberRemove {
                    account: b.account.clone(),
                },
            );
            let seq = c.accept(&a, &s, "removing a member")?;
            let mine = c.events_since(&b, seq - 1)?;
            ensure!(
                has_event(&mine, &s.id),
                "the removed member's stream has the member_remove that names it"
            );
            c.refuse_signed(
                &b,
                &b.ev(&space, comment_op(&new_id("c"), &post, None, "Still here?")),
                "a removed member's comment",
            )?;
            c.http
                .get(
                    &format!("/v1/spaces/{space}/events?since=0"),
                    Some(&b.token),
                )?
                .error(&[403, 404])?;
            let later = c.accept(
                &a,
                &a.ev(&space, comment_op(&new_id("c"), &post, None, "After")),
                "a comment after the removal",
            )?;
            ensure!(
                !c.events_since(&b, later - 1)?
                    .iter()
                    .any(|e| e["seq"] == later),
                "the removed member doesn't get later events"
            );
            pass()
        },
    );
}

fn features(c: &mut Ctx) {
    c.check(
        "cards.round-trip",
        "5.13",
        "A card is kept exactly as signed",
        Some("cards"),
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let s = a.ev(&space, post_op(&new_id("p"), "With a card", Some(card())));
            let seq = c.accept(&a, &s, "a post with a card")?;
            let back = c.events_since(&a, seq - 1)?;
            let e = back
                .iter()
                .find(|e| e["event"]["id"] == s.id)
                .context("the event is in the log")?;
            ensure!(
                e["event"]["event"]["op"]["card"] == serde_json::to_value(card())?,
                "the card comes back as sent"
            );
            serde_json::from_value::<Signed>(e["event"].clone())?.verify(&a.key.public())?;
            let edit = a.ev(
                &space,
                Op::PostEdit {
                    post: match &s.event.op {
                        Op::PostCreate { post, .. } => post.clone(),
                        _ => unreachable!(),
                    },
                    title: None,
                    body: None,
                    card: Some(Card {
                        title: "Changed".into(),
                        ..card()
                    }),
                },
            );
            c.accept(&a, &edit, "a card-only edit")?;
            pass()
        },
    );
    c.check(
        "cards.invalid",
        "5.13",
        "A card that breaks the rules is refused",
        Some("cards"),
        |c| {
            let a = c.a()?;
            let (space, _) = c.closed()?;
            let bad_kind = Card {
                kind: "has spaces".into(),
                ..card()
            };
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "Bad card", Some(bad_kind))),
                "a card kind with a space",
            )?;
            let many = Card {
                actions: (0..9)
                    .map(|i| CardAction {
                        id: format!("a{i}"),
                        label: "Go".into(),
                        action: "resolve".into(),
                        params: Value::Null,
                    })
                    .collect(),
                ..card()
            };
            c.refuse_signed(
                &a,
                &a.ev(&space, post_op(&new_id("p"), "Bad card", Some(many))),
                "a card with 9 actions",
            )?;
            pass()
        },
    );
    c.check(
        "branching.copy",
        "6.8",
        "A comment can be branched into a new post",
        Some("branching"),
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let cm = new_id("c");
            c.accept(
                &a,
                &a.ev(&space, comment_op(&cm, &post, None, "Branch me")),
                "a comment",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::Branch {
                        new_post: new_id("p"),
                        from_post: post,
                        from_comment: cm,
                        title: "A branch".into(),
                        mode: blastfurnace_proto::BranchMode::Copy,
                    },
                ),
                "branch",
            )?;
            pass()
        },
    );
    c.check(
        "tasks.dependencies",
        "6.11",
        "Task dependencies are kept; loops and starts after the due date are refused",
        Some("tasks.dependencies"),
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let (t1, t2) = (new_id("t"), new_id("t"));
            let now = now_ms();
            c.accept(
                &a,
                &a.ev(&space, task_op(&t1, &post, None, None, &[])),
                "a task",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    task_op(&t2, &post, Some(now), Some(now + 86_400_000), &[&t1]),
                ),
                "a task that waits for another",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(&space, task_op(&t1, &post, None, None, &[&t2])),
                "a dependency loop",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    task_op(&t2, &post, Some(now + 2 * 86_400_000), Some(now), &[]),
                ),
                "a start after the due date",
            )?;
            pass()
        },
    );
    c.check(
        "goals.set-and-link",
        "5.8",
        "Goals can be set and linked to work in the same space",
        Some("goals"),
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let g = new_id("g");
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::GoalSet {
                        goal: g.clone(),
                        title: "Ship 1.0".into(),
                        description: String::new(),
                        target: None,
                        owner: Some(a.account.clone()),
                        status: blastfurnace_proto::GoalStatus::OnTrack,
                        progress: None,
                        archived: false,
                    },
                ),
                "goal_set",
            )?;
            c.accept(
                &a,
                &a.ev(
                    &space,
                    Op::GoalLink {
                        goal: g.clone(),
                        target: post,
                        on: true,
                    },
                ),
                "linking a post",
            )?;
            c.refuse_signed(
                &a,
                &a.ev(
                    &space,
                    Op::GoalLink {
                        goal: g,
                        target: new_id("p"),
                        on: true,
                    },
                ),
                "linking something that doesn't exist",
            )?;
            pass()
        },
    );
    c.check(
        "view.access",
        "8.7",
        "Views follow the same access rules as the log",
        Some("view"),
        |c| {
            let a = c.a()?;
            let (space, post) = c.closed()?;
            let v = c.http.get("/v1/view/spaces", Some(&a.token))?.ok()?;
            ensure!(
                v.to_string().contains(&space),
                "the member's spaces list it"
            );
            c.http
                .get(&format!("/v1/view/post/{post}"), Some(&a.token))?
                .ok()?;
            let b = c.b()?;
            c.http
                .get(&format!("/v1/view/post/{post}"), Some(&b.token))?
                .error(&[403, 404])?;
            pass()
        },
    );
    c.check(
        "readstate.round-trip",
        "8.8",
        "Read marks are kept per account, latest change wins",
        Some("readstate"),
        |c| {
            let a = c.a()?;
            let (_, post) = c.closed()?;
            let at = now_ms();
            c.http
                .put(
                    "/v1/readstate",
                    Some(&a.token),
                    &json!({"marks": [{"post": post, "seen": {"value": 5, "at": at}}]}),
                )?
                .ok()?;
            c.http
                .put(
                    "/v1/readstate",
                    Some(&a.token),
                    &json!({"marks": [{"post": post, "seen": {"value": 3, "at": at - 1000}}]}),
                )?
                .ok()?;
            let v = c.http.get("/v1/readstate?since=0", Some(&a.token))?.ok()?;
            let m = v["marks"]
                .as_array()
                .context("marks")?
                .iter()
                .find(|m| m["post"] == post.as_str())
                .context("the mark is listed")?
                .clone();
            ensure!(m["seen_seq"] == 5, "the later change wins: {m}");
            ensure!(v["rev"].is_i64(), "rev is a number");
            pass()
        },
    );
    c.check(
        "admin.invites",
        "8.6",
        "Only server admins make invites",
        Some("invites"),
        |c| {
            let b = c.b()?;
            c.http
                .post("/v1/admin/invites", Some(&b.token), &json!({}))?
                .error(&[403])?;
            if c.a_admin {
                let a = c.a()?;
                let v = c
                    .http
                    .post("/v1/admin/invites", Some(&a.token), &json!({}))?
                    .ok()?;
                ensure!(
                    v["code"].as_str().is_some_and(|s| !s.is_empty()),
                    "an admin gets a code"
                );
            }
            pass()
        },
    );
    c.check(
        "admin.audit",
        "8.6",
        "Only server admins read the audit log",
        Some("audit"),
        |c| {
            let b = c.b()?;
            c.http
                .get("/v1/admin/audit", Some(&b.token))?
                .error(&[403])?;
            pass()
        },
    );
    c.check(
        "webhooks.forge-signature",
        "9.1",
        "Forge deliveries are checked against the hook's secret",
        Some("forge_webhooks"),
        |c| {
            let a = c.a()?;
            let bot = c.wk["bot"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| skip("the well-known document names no bot account"))?;
            let space = new_id("s");
            c.accept(&a, &a.ev(&space, space_op(SpaceKind::Closed)), "a space")?;
            c.accept(
                &a,
                &a.ev(&space, member_op(&bot, Role::Agent)),
                "adding the bot",
            )?;
            let h = c
                .http
                .post(
                    &format!("/v1/spaces/{space}/hooks"),
                    Some(&a.token),
                    &json!({"forge": "github"}),
                )?
                .ok()?;
            let id = h["id"].as_str().context("id")?.to_string();
            let secret = h["secret"].as_str().context("secret")?.to_string();
            ensure!(
                h["url"]
                    .as_str()
                    .is_some_and(|u| u.ends_with(&format!("/hooks/{id}"))),
                "url ends with /hooks/{{id}}"
            );
            let body = br#"{"zen":"Keep it logically awesome.","hook_id":1}"#.to_vec();
            let sign = |key: &str| -> String {
                let mut m = Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes()).expect("key");
                m.update(&body);
                format!("sha256={}", hex::encode(m.finalize().into_bytes()))
            };
            let path = format!("/hooks/{id}");
            c.http
                .send(
                    "POST",
                    &path,
                    None,
                    Some(body.clone()),
                    &[("x-github-event", "ping")],
                )?
                .error(&[401, 403])?;
            let wrong = sign("not the secret");
            c.http
                .send(
                    "POST",
                    &path,
                    None,
                    Some(body.clone()),
                    &[("x-github-event", "ping"), ("x-hub-signature-256", &wrong)],
                )?
                .error(&[401, 403])?;
            let right = sign(&secret);
            c.http
                .send(
                    "POST",
                    &path,
                    None,
                    Some(body.clone()),
                    &[("x-github-event", "ping"), ("x-hub-signature-256", &right)],
                )?
                .ok()?;
            c.http
                .send(
                    "POST",
                    &format!("/hooks/{}", new_id("h")),
                    None,
                    Some(body.clone()),
                    &[("x-github-event", "ping"), ("x-hub-signature-256", &right)],
                )?
                .error(&[404])?;
            pass()
        },
    );
    c.check(
        "discovery.company",
        "10.1",
        "GET /v1/company gives the company id and a record that verifies",
        Some("dht"),
        |c| {
            let v = c.http.get("/v1/company", None)?.ok()?;
            let id = v["id"].as_str().context("id")?;
            ensure!(
                id.len() == 66
                    && id.starts_with("c_")
                    && id[2..].bytes().all(|b| b.is_ascii_hexdigit()),
                "id is c_ and 64 hex digits"
            );
            if v["record"].is_null() {
                return Ok(Verdict::Pass(
                    "no record (the server has no public URL)".into(),
                ));
            }
            let r: CompanyRecord = serde_json::from_value(v["record"].clone())?;
            r.verify(now_ms())?;
            ensure!(r.id == id, "the record is the company's");
            let again = c.http.get("/v1/company", None)?.ok()?;
            if again["record"] != v["record"] {
                return Ok(Verdict::Warn(
                    "a second read gave a newly signed record; reading it SHOULD NOT change it"
                        .into(),
                ));
            }
            pass()
        },
    );
    c.check(
        "discovery.dht",
        "10.2",
        "POST /v1/dht answers ping and find_node",
        Some("dht"),
        |c| {
            let v = c.http.post("/v1/dht", None, &json!({"op": "ping"}))?.ok()?;
            ensure!(
                v.get("node").is_some(),
                "a reply has node (a contact or null)"
            );
            let target = format!("n_{}", "0".repeat(64));
            let v = c
                .http
                .post(
                    "/v1/dht",
                    None,
                    &json!({"op": "find_node", "target": target}),
                )?
                .ok()?;
            ensure!(v["closer"].is_array(), "find_node answers closer: []");
            c.http
                .post(
                    "/v1/dht",
                    None,
                    &json!({"op": "find_node", "target": "n_nothex"}),
                )?
                .error(&[400])?;
            pass()
        },
    );
    c.check(
        "discovery.names",
        "10.3",
        "find_name answers records that verify",
        Some("discovery.names"),
        |c| {
            let name = c.wk["server"].as_str().unwrap_or("example").to_string();
            let v = c
                .http
                .post(
                    "/v1/dht",
                    None,
                    &json!({"op": "find_name", "target": dht::name_key(&name)}),
                )?
                .ok()?;
            for r in v["records"].as_array().cloned().unwrap_or_default() {
                let r: CompanyRecord = serde_json::from_value(r)?;
                r.verify(now_ms())?;
                ensure!(
                    dht::name_key(&r.name) == dht::name_key(&name),
                    "a record found under a name has that name"
                );
            }
            pass()
        },
    );
    c.check(
        "anchoring.mark",
        "11.4",
        "A space owner marks a thread; members read its proofs, others can't",
        Some("anchoring"),
        |c| {
            let a = c.a()?;
            let (_, post) = c.closed()?;
            let m = c
                .http
                .post("/v1/anchor", Some(&a.token), &json!({"post": post}))?
                .ok()?;
            let thread = m["thread"].as_str().context("thread")?.to_string();
            ensure!(
                thread.len() == 64 && hex::decode(&thread).is_ok(),
                "thread is 32 bytes in hex"
            );
            ensure!(m["upto_seq"].is_i64(), "upto_seq");
            let v = c
                .http
                .get(&format!("/v1/anchor?post={post}"), Some(&a.token))?
                .ok()?;
            ensure!(v["chain"].is_string(), "chain");
            let anchors = v["anchors"].as_array().context("anchors")?;
            ensure!(
                anchors.iter().any(|x| x["thread"] == thread.as_str()),
                "the snapshot is listed"
            );
            let b = c.b()?;
            c.http
                .get(&format!("/v1/anchor?post={post}"), Some(&b.token))?
                .error(&[403, 404])?;
            pass()
        },
    );
}

fn sessions_end(c: &mut Ctx) {
    c.check(
        "auth.logout",
        "8.4",
        "After logout the token is refused",
        None,
        |c| {
            let a = c.a()?;
            let k = DeviceKey::generate();
            let v = c
                .http
                .post(
                    "/v1/login",
                    None,
                    &json!({"handle": a.handle, "password": a.password,
                            "device": {"public": k.public().to_b64(), "name": "brief"}}),
                )?
                .ok()?;
            let t = v["token"].as_str().context("token")?.to_string();
            c.http.get("/v1/me", Some(&t))?.ok()?;
            c.http.post("/v1/logout", Some(&t), &json!({}))?.ok()?;
            c.http.get("/v1/me", Some(&t))?.error(&[401])?;
            c.http.get("/v1/me", Some(&a.token))?.ok()?;
            pass()
        },
    );
    c.check(
        "auth.revoke",
        "8.4",
        "A revoked device's sessions end, it is marked revoked, and it can't sign in again",
        None,
        |c| {
            let a = c.a()?;
            let a2 = c.a2.clone().ok_or_else(|| skip("needs auth.login"))?;
            c.http
                .post(
                    &format!("/v1/devices/{}/revoke", a2.device),
                    Some(&a.token),
                    &json!({}),
                )?
                .ok()?;
            c.http.get("/v1/me", Some(&a2.token))?.error(&[401])?;
            let d = c.http.get("/v1/directory", Some(&a.token))?.ok()?;
            ensure!(
                d["devices"]
                    .as_array()
                    .context("devices")?
                    .iter()
                    .any(|x| x["id"] == a2.device && x["revoked"] == true),
                "the directory marks the device revoked"
            );
            let r = c.http.post(
                "/v1/login",
                None,
                &json!({"handle": a.handle, "password": a.password,
                        "device": {"public": a2.key.public().to_b64(), "name": "again"}}),
            )?;
            r.error(&[400, 401, 403])?;
            pass()
        },
    );
    c.check(
        "auth.password",
        "8.4",
        "Changing the password ends every session",
        None,
        |c| {
            let b = c.b()?;
            let new = format!("{}-new", b.password);
            c.http
                .post(
                    "/v1/password",
                    Some(&b.token),
                    &json!({"old": "not the password", "new": new}),
                )?
                .error(&[401, 403])?;
            c.http
                .post(
                    "/v1/password",
                    Some(&b.token),
                    &json!({"old": b.password, "new": new}),
                )?
                .ok()?;
            c.http.get("/v1/me", Some(&b.token))?.error(&[401])?;
            c.http
                .post(
                    "/v1/login",
                    None,
                    &json!({"handle": b.handle, "password": new,
                            "device": {"public": b.key.public().to_b64(), "name": "again"}}),
                )?
                .ok()?;
            pass()
        },
    );
}

/// Uses up the sign-in limit of this address, so it runs last and only
/// when asked (`--rate-limits`).
fn rate_limits(c: &mut Ctx) {
    if !c.opts.rate_limits {
        return;
    }
    c.check(
        "limits.sign-in",
        "8.3",
        "Password checks are rate-limited: past the limit, 429 with a JSON error",
        None,
        |c| {
            let a = c.a()?;
            for n in 1..=200 {
                let r = c.http.post(
                    "/v1/password",
                    Some(&a.token),
                    &json!({"old": "not the password", "new": "whatever whatever"}),
                )?;
                if r.status == 429 {
                    r.error(&[429])?;
                    if r.retry_after.is_none() {
                        return Ok(Verdict::Warn(format!(
                            "429 after {n} tries, without Retry-After"
                        )));
                    }
                    return Ok(Verdict::Pass(format!("429 after {n} tries")));
                }
                r.error(&[401, 403])?;
            }
            Ok(Verdict::Warn(
                "200 wrong passwords in a row weren't limited".into(),
            ))
        },
    );
}
