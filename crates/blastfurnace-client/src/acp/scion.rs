// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Scion crews (<https://github.com/GoogleCloudPlatform/scion>): Google's
//! open-source platform runs coding agents in containers, and they start,
//! message and wait for each other. A Scion project is one Apprentice here:
//! a run starts one Scion agent, the lead, which may start more.
//!
//! Nothing of it runs on the node. [`serve`] stands where an ACP agent's
//! process would be: it takes the same messages (`session/prompt`,
//! `session/cancel`), calls Scion's HTTP API, and answers with the same
//! updates, so messages, questions, steps and stopping work as for any ACP
//! agent. Each Scion agent is a step. People see only what a Scion agent
//! sends with `scion message`, so the lead is told to send its answer.

use super::rpc::{Incoming, INTERNAL_ERROR, METHOD_NOT_FOUND};
use super::AgentConfig;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How often a crew is looked at.
const LOOK: Duration = Duration::from_secs(2);
/// How long Scion may be out of reach before the run fails.
const LOST: Duration = Duration::from_secs(300);
/// How long an error of a Scion agent's AI may last (Scion retries some).
const STUCK: Duration = Duration::from_secs(30);
/// How long a lead that says it is done may take to send its answer.
const LATE: Duration = Duration::from_secs(10);
/// How long a lead may sit idle before its first sign of work.
const WARM_UP: Duration = Duration::from_secs(90);
/// What an agent is told when a paused run carries on.
const GO_ON: &str = "The run was paused and now carries on. Go on where you stopped.";
/// What a lead is told when its turn ended and nobody heard its answer.
const NUDGE: &str = "Your turn ended, but people haven't seen an answer. If you are finished, send it with `scion message` as you were told, \
with RESULT as its first line, then report task_completed. If you aren't, go on.";
/// The first line of the lead's answer.
const RESULT: &str = "RESULT";

/// Which Scion an agent's runs go to.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScionConfig {
    /// The hub's address, as `scion hub status` shows it.
    pub hub: String,
    /// The project's id or slug; else the one project the token is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The Scion template the lead starts from; else the project's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The harness config the lead runs (`claude`, `codex`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The node's variable that holds the Scion access token.
    #[serde(default = "token_env")]
    pub token_env: String,
}

fn token_env() -> String {
    "SCION_HUB_TOKEN".into()
}

/// Checks a `scion` agent's config.
pub(super) fn check(a: &AgentConfig) -> Result<()> {
    let Some(s) = &a.scion else { return Ok(()) };
    ensure!(
        a.command.is_none()
            && a.args.is_empty()
            && a.registry.is_none()
            && a.docker_team.is_none()
            && a.cwd.is_none()
            && a.env.is_empty()
            && a.vars.is_empty()
            && a.options.is_empty()
            && !a.loopback
            && !a.spend,
        "agent {}: with scion, only name, title, handles and model go beside it: Scion's own templates set the rest",
        a.name
    );
    hub_url(&s.hub).with_context(|| format!("agent {}", a.name))?;
    ensure!(
        !s.token_env.is_empty() && !s.token_env.starts_with("BLASTFURNACE_"),
        "agent {}: bad token_env",
        a.name
    );
    Ok(())
}

fn local(host: &str) -> bool {
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Tailscale's own addresses, which it encrypts.
fn tailnet(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]),
        Ok(IpAddr::V6(ip)) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        Err(_) => host.ends_with(".ts.net"),
    }
}

/// The hub's address, checked: the token never goes over an open network.
fn hub_url(hub: &str) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(hub).context("scion.hub isn't an address")?;
    let host = u.host_str().unwrap_or("");
    let host = host.trim_start_matches('[').trim_end_matches(']');
    ensure!(
        u.scheme() == "https" || u.scheme() == "http" && (local(host) || tailnet(host)),
        "scion.hub must be https:// (http:// only on this machine or over Tailscale)"
    );
    ensure!(
        u.username().is_empty() && u.password().is_none() && u.query().is_none(),
        "scion.hub is only the hub's address, without a sign-in"
    );
    Ok(u)
}

/// What the lead is told besides the ask.
fn instructions(me: &str) -> String {
    format!(
        "# How to report\nYou are the lead of this work, as a Scion agent. When it splits well, start other agents of this project \
with `scion start`; people see each of them on the run. Leave agents alone that you didn't start.\n\
Nobody sees what you write here. People see only what you send with `scion message '{me}'`:\n\
- When everything is finished, send your answer with it. Its first line is only the word {RESULT}. A message holds at most \
2,000 characters: send a longer answer as several messages, in order. Then run `sciontool status task_completed \"<title>\"`.\n\
- If you can't go on without an answer from a person, send the question (without {RESULT}), then run \
`sciontool status ask_user \"<question>\"` and end your turn. The answer comes as a message.\n\
- While you wait for your agents, run `sciontool status blocked \"<what for>\"`.\n\n"
    )
}

/// A call to Scion that failed.
#[derive(Debug)]
enum Fail {
    /// Scion said no; the same call won't work later.
    No(u16, String),
    /// Out of reach or busy: worth trying again.
    Later(String),
}

impl Fail {
    fn text(&self) -> &str {
        match self {
            Fail::No(_, t) | Fail::Later(t) => t,
        }
    }
}

type Answer<T> = std::result::Result<T, Fail>;

/// How a turn ended.
enum Turn {
    Done,
    /// The lead waits for an answer.
    Asks,
    Cancelled,
    /// The run is over: nobody waits for an answer.
    Closed,
}

/// What a crew needs to start.
pub(crate) struct Job {
    pub scion: ScionConfig,
    pub model: Option<String>,
    pub run: String,
    /// The token, from the node's environment.
    pub token: Option<String>,
}

struct Crew {
    job: Job,
    http: reqwest::blocking::Client,
    api: String,
    tx: Sender<Incoming>,
    /// The token's user, as `scion message` addresses it.
    me: String,
    project: String,
    lead: Option<(String, String)>,
    chat: Option<String>,
    cursor: Option<String>,
    read: HashSet<String>,
    /// What the lead sent this turn.
    said: Vec<String>,
    /// Steps as last shown: agent id to (title, status).
    shown: HashMap<String, (String, &'static str)>,
    /// Agents suspended because the run was paused: id, name, and whether
    /// that cut their turn short.
    held: Option<Vec<(String, String, bool)>>,
    /// The lead's last activity before a new message, until it moves on.
    before: Option<String>,
}

/// Runs a crew for one run until `rx` closes, then stops it. Answers the
/// agents it couldn't stop, with why.
pub(crate) fn serve(job: Job, rx: Receiver<Value>, tx: Sender<Incoming>) -> Vec<String> {
    let answer = |tx: &Sender<Incoming>, m: &Value, r: std::result::Result<Value, String>| {
        if let Some(id) = m["id"].as_u64() {
            let _ = tx.send(Incoming::Response {
                id,
                result: r.map_err(
                    |e| json!({"code": INTERNAL_ERROR, "message": e, "data": {"error": e}}),
                ),
            });
        }
    };
    let mut crew = match Crew::new(job, tx.clone()) {
        Ok(c) => c,
        Err(e) => {
            // The first request gets the reason.
            if let Ok(m) = rx.recv() {
                answer(&tx, &m, Err(format!("{e:#}")));
            }
            return vec![];
        }
    };
    let mut finished = false;
    while let Ok(m) = rx.recv() {
        match m["method"].as_str().unwrap_or("") {
            "initialize" => {
                let r = crew.sign_in().map(|()| {
                    json!({"protocolVersion": super::PROTOCOL_VERSION, "agentCapabilities": {},
                           "agentInfo": {"name": "scion", "title": "Scion"}})
                });
                answer(&tx, &m, r);
            }
            "session/new" => answer(&tx, &m, Ok(json!({"sessionId": crew.job.run}))),
            "session/prompt" => {
                let text = m["params"]["prompt"][0]["text"].as_str().unwrap_or("");
                finished = false;
                let r = match crew.turn(text, &rx) {
                    Ok(Turn::Closed) => break,
                    Ok(Turn::Cancelled) => Ok(json!({"stopReason": "cancelled"})),
                    Ok(Turn::Asks) => {
                        Ok(json!({"stopReason": "end_turn", "_meta": {"asks": true}}))
                    }
                    Ok(Turn::Done) => {
                        finished = true;
                        Ok(json!({"stopReason": "end_turn"}))
                    }
                    Err(e) => Err(e),
                };
                answer(&tx, &m, r);
            }
            PAUSE => crew.hold(m["params"]["on"] == true),
            "session/cancel" => {}
            other => {
                if let Some(id) = m["id"].as_u64() {
                    let _ = tx.send(Incoming::Response {
                        id,
                        result: Err(json!({"code": METHOD_NOT_FOUND, "message": other})),
                    });
                }
            }
        }
    }
    crew.wind_up(finished)
}

/// The node's own notification for a paused run: `{on}`.
pub(crate) const PAUSE: &str = "_blastfurnace/pause";

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn cut(t: &str, max: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    match t.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t,
    }
}

/// Whether an agent holds a container, or is about to.
fn live(a: &Value) -> bool {
    !matches!(
        s(a, "phase"),
        "stopped" | "suspended" | "error" | "halted" | ""
    )
}

/// A Scion agent as a step: its text and an ACP status.
fn step(a: &Value) -> (String, &'static str) {
    let (phase, act) = (s(a, "phase"), s(a, "activity"));
    let note = cut(s(a, "message"), 160);
    let with = |what: &str| match note.is_empty() {
        true => what.to_string(),
        false => format!("{what}: {note}"),
    };
    let (what, status) = match (phase, act) {
        (_, "completed") => {
            let done = cut(s(a, "taskSummary"), 160);
            (
                if done.is_empty() { "done".into() } else { done },
                "completed",
            )
        }
        ("error" | "halted", _) => (with("failed"), "failed"),
        ("stopped", "limits_exceeded") => ("stopped at its limit".into(), "failed"),
        ("stopped", _) => ("stopped".into(), "completed"),
        ("suspended", _) => ("suspended".into(), "pending"),
        ("running", "blocked") => (with("waiting"), "in_progress"),
        ("running", "waiting_for_input") => (with("asks"), "in_progress"),
        ("running", _) if resting(a) => ("idle".into(), "completed"),
        ("running", "stalled") => ("quiet for a while".into(), "in_progress"),
        ("running", "offline") => ("out of Scion's reach".into(), "in_progress"),
        ("running", x) if bad(x) => (with(&x.replace('_', " ")), "failed"),
        ("running", "initializing" | "") => ("starting".into(), "in_progress"),
        ("running", _) => ("working".into(), "in_progress"),
        _ => ("starting".into(), "in_progress"),
    };
    (format!("{} · {what}", s(a, "name")), status)
}

/// Whether an agent's turn ended without it saying how things stand: Scion
/// then calls it idle, or working with the message Ready.
fn resting(a: &Value) -> bool {
    match s(a, "activity") {
        "idle" => true,
        "working" => s(a, "message") == "Ready",
        _ => false,
    }
}

fn bad(activity: &str) -> bool {
    matches!(
        activity,
        "harness_error" | "quota_exhausted" | "limits_exceeded" | "degenerate_output" | "crashed"
    )
}

/// Whether a message starts the lead's answer.
fn is_result(t: &str) -> bool {
    let first = t.trim_start().lines().next().unwrap_or("");
    first.trim_matches(|c: char| !c.is_alphanumeric()) == RESULT
}

/// The answer in what the lead sent: from its last RESULT line on, else all.
fn result_of(said: &[String]) -> Option<String> {
    let parts: Vec<String> = match said.iter().rposition(|t| is_result(t)) {
        Some(i) => {
            let t = said[i].trim_start();
            let first = t.split_once('\n').map_or("", |(_, rest)| rest);
            std::iter::once(first.to_string())
                .chain(said[i + 1..].iter().cloned())
                .collect()
        }
        None => said.to_vec(),
    };
    let text = parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

impl Crew {
    fn new(job: Job, tx: Sender<Incoming>) -> Result<Crew> {
        let url = hub_url(&job.scion.hub)?;
        ensure!(
            job.token.as_deref().is_some_and(|t| !t.trim().is_empty()),
            "no Scion access token: set {} where the worker runs",
            job.scion.token_env
        );
        let mut http = reqwest::blocking::Client::builder()
            // The token goes to the hub named in acp.json and nowhere else.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("blastfurnace/", env!("CARGO_PKG_VERSION")));
        if url.scheme() == "http" {
            http = http.no_proxy();
        }
        Ok(Crew {
            http: http.build()?,
            api: format!("{}/api/v1", url.as_str().trim_end_matches('/')),
            job,
            tx,
            me: String::new(),
            project: String::new(),
            lead: None,
            chat: None,
            cursor: None,
            read: HashSet::new(),
            said: vec![],
            shown: HashMap::new(),
            held: None,
            before: None,
        })
    }

    fn call(&self, post: Option<Value>, path: &str) -> Answer<Value> {
        let url = format!("{}{path}", self.api);
        let r = match &post {
            Some(b) => self.http.post(url).json(b),
            None => self.http.get(url),
        }
        .bearer_auth(self.job.token.as_deref().unwrap_or("").trim())
        .send()
        .map_err(|e| Fail::Later(format!("Scion's hub didn't answer: {}", e.without_url())))?;
        let code = r.status().as_u16();
        let text = r
            .text()
            .map_err(|e| Fail::Later(format!("Scion's hub broke off: {}", e.without_url())))?;
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        if (200..300).contains(&code) && v.is_object() {
            return Ok(v);
        }
        let why = v["error"]["message"]
            .as_str()
            .map(|m| cut(m, 400))
            .unwrap_or_else(|| "no reason given".into());
        Err(match code {
            408 | 425 | 429 | 500.. => Fail::Later(format!("Scion's hub answered {code}: {why}")),
            401 => Fail::No(code, format!("Scion refused the access token: {why}")),
            _ => Fail::No(code, format!("Scion answered {code}: {why}")),
        })
    }

    fn sign_in(&mut self) -> std::result::Result<(), String> {
        let me = self
            .call(None, "/auth/me")
            .map_err(|e| e.text().to_string())?;
        // It goes into a quoted shell argument in the lead's instructions.
        let email = s(&me, "email");
        if email.is_empty()
            || email
                .chars()
                .any(|c| c.is_whitespace() || "'\"`\\$".contains(c))
        {
            return Err(
                "the Scion access token isn't a person's (scion hub token create makes one)".into(),
            );
        }
        self.me = format!("user:{email}");
        let own = s(&me, "credentialScope").strip_prefix("project:");
        let Some(name) = self.job.scion.project.as_deref().or(own) else {
            return Err(
                "say which Scion project: \"project\" in acp.json, or a token for one project"
                    .into(),
            );
        };
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err("scion.project is a project's id or slug".into());
        }
        let p = self
            .call(None, &format!("/projects/{name}"))
            .map_err(|e| e.text().to_string())?;
        self.project = s(&p, "id").to_string();
        Ok(())
    }

    fn update(&self, u: Value) {
        let _ = self.tx.send(Incoming::Notification {
            method: "session/update".into(),
            params: json!({"sessionId": self.job.run, "update": u}),
        });
    }

    fn show(&mut self, id: &str, title: String, status: &'static str) {
        let now = (title, status);
        if self.shown.get(id) != Some(&now) {
            self.update(
                json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": now.0,
                               "kind": "other", "status": status}),
            );
            self.shown.insert(id.into(), now);
        }
    }

    /// Starts the lead.
    fn start(&mut self, prompt: &str) -> std::result::Result<(), String> {
        let id: String = self
            .job
            .run
            .trim_start_matches("r_")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(12)
            .collect::<String>()
            .to_ascii_lowercase();
        let mut req = json!({
            "task": format!("{}{prompt}", instructions(&self.me)),
            "acceptAsyncLaunch": true,
            "notify": false,
            "labels": {"blastfurnace.run": self.job.run},
        });
        for (k, v) in [
            ("template", &self.job.scion.template),
            ("harnessConfig", &self.job.scion.harness),
        ] {
            if let Some(v) = v {
                req[k] = json!(v);
            }
        }
        if let Some(m) = &self.job.model {
            req["config"] = json!({"model": m});
        }
        let path = format!("/projects/{}/agents", self.project);
        // A run handed on and back finds its earlier lead's name taken.
        for n in 1..=5 {
            let name = match n {
                1 => format!("smithy-{id}"),
                n => format!("smithy-{id}-{n}"),
            };
            req["name"] = json!(name);
            match self.call(Some(req.clone()), &path) {
                Ok(v) if v["agent"]["id"].is_string() => {
                    self.lead = Some((s(&v["agent"], "id").into(), name));
                    return Ok(());
                }
                Ok(_) => return Err("Scion started an agent without saying which".into()),
                Err(Fail::No(409, _)) => continue,
                Err(Fail::No(_, why)) => return Err(why),
                Err(Fail::Later(why)) => {
                    // It may have started all the same.
                    let there = self.call(None, &path).ok().and_then(|v| {
                        let all = v["agents"].as_array()?;
                        let a = all.iter().find(|a| s(a, "name") == name)?;
                        Some(s(a, "id").to_string())
                    });
                    let Some(there) = there else { return Err(why) };
                    self.lead = Some((there, name));
                    return Ok(());
                }
            }
        }
        Err(
            "Scion already has agents for this run; delete them there (scion delete) and ask again"
                .into(),
        )
    }

    /// The agents the lead started, and theirs.
    fn members(&self) -> Answer<Vec<Value>> {
        let Some((lead, _)) = &self.lead else {
            return Ok(vec![]);
        };
        let v = self.call(
            None,
            &format!(
                "/projects/{}/agents?ancestorId={lead}&limit=200",
                self.project
            ),
        )?;
        let mut all = v["agents"].as_array().cloned().unwrap_or_default();
        all.retain(|a| s(a, "id") != lead);
        all.reverse();
        Ok(all)
    }

    /// What the lead sent since last time.
    fn listen(&mut self) -> Answer<()> {
        let Some((lead, name)) = self.lead.clone() else {
            return Ok(());
        };
        if self.chat.is_none() {
            let v = self.call(None, "/conversations?kind=direct")?;
            self.chat = v["conversations"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| s(&c["dmPeer"], "id") == lead)
                .map(|c| s(c, "id").to_string());
        }
        let Some(chat) = self.chat.clone() else {
            return Ok(());
        };
        loop {
            let from = match &self.cursor {
                Some(c) => format!("cursor={c}"),
                None => "start=beginning".into(),
            };
            let v = match self.call(
                None,
                &format!("/conversations/{chat}/watch?wait=0&limit=100&{from}"),
            ) {
                Err(Fail::No(410, _)) if self.cursor.is_some() => {
                    // Too old a place: from the start, past what was read.
                    self.cursor = None;
                    continue;
                }
                Err(Fail::No(404, _)) => {
                    return Err(Fail::No(404, "this Scion hub can't pass on what its agents say: turn on hub.conversation_watch there".into()))
                }
                r => r?,
            };
            for e in v["events"].as_array().into_iter().flatten() {
                let m = &e["data"];
                // Only the lead's own words: not the hub's notices, which
                // come without a channel.
                if s(m, "senderId") != lead
                    || s(m, "channel").is_empty()
                    || !self.read.insert(s(m, "id").into())
                {
                    continue;
                }
                let text = s(m, "msg").to_string();
                self.said.push(text.clone());
                let in_result = self.said.iter().any(|t| is_result(t));
                if !in_result && !text.trim().is_empty() {
                    let title = format!("{name}: {}", cut(&text, 200));
                    self.show(s(m, "id"), title, "completed");
                }
            }
            if let Some(c) = v["nextCursor"].as_str().filter(|c| !c.is_empty()) {
                self.cursor = Some(c.into());
            }
            if v["hasMore"] != true {
                return Ok(());
            }
        }
    }

    /// Looks at everyone, shows them, and answers the lead's record.
    /// And whether anyone the lead started is still at work.
    fn look(&mut self) -> Answer<(Value, bool)> {
        let lead = self.lead.clone().map(|l| l.0).unwrap_or_default();
        let a = self.call(None, &format!("/agents/{lead}"))?;
        let crew = self.members()?;
        self.listen()?;
        for x in std::iter::once(&a).chain(&crew) {
            let (title, status) = step(x);
            self.show(s(x, "id"), title, status);
        }
        let busy = crew.iter().any(|x| step(x).1 == "in_progress");
        Ok((a, busy))
    }

    fn turn(&mut self, prompt: &str, rx: &Receiver<Value>) -> std::result::Result<Turn, String> {
        self.said.clear();
        match self.lead.clone() {
            None => self.start(prompt)?,
            Some(_) => self.tell(prompt)?,
        }
        let (mut heard, mut stuck, mut done) = (Instant::now(), None, None);
        let (mut worked, mut nudged, mut poked) = (false, false, false);
        loop {
            match rx.recv_timeout(LOOK) {
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(Turn::Closed),
                Ok(m) => match m["method"].as_str() {
                    Some("session/cancel") => {
                        if let Some((id, _)) = &self.lead {
                            let _ = self.call(Some(json!({})), &format!("/agents/{id}/interrupt"));
                        }
                        return Ok(Turn::Cancelled);
                    }
                    Some(PAUSE) => {
                        self.hold(m["params"]["on"] == true);
                        heard = Instant::now();
                        (worked, done) = (false, None);
                    }
                    _ => {}
                },
            }
            if self.held.is_some() {
                continue;
            }
            let (a, busy) = match self.look() {
                Ok(a) => a,
                Err(Fail::Later(_)) if heard.elapsed() < LOST => continue,
                Err(e) => return Err(e.text().into()),
            };
            heard = Instant::now();
            let (phase, act) = (s(&a, "phase"), s(&a, "activity"));
            let why = || cut(s(&a, "message"), 400);
            match phase {
                "error" | "halted" => {
                    return Err(format!("its lead ended in Scion ({phase}): {}", why()))
                }
                "stopped" if act == "limits_exceeded" => {
                    return Err("its lead reached its limit in Scion".into())
                }
                "stopped" | "stopping" => return Err("its lead was stopped in Scion".into()),
                _ => {}
            }
            // Still as it was before our message: it hasn't read it yet.
            if self.before.as_deref() == Some(s(&a, "lastActivityEvent")) {
                continue;
            }
            self.before = None;
            if bad(act) {
                if stuck.get_or_insert_with(Instant::now).elapsed() >= STUCK {
                    return Err(format!(
                        "its lead can't go on in Scion ({}): {}",
                        act.replace('_', " "),
                        why()
                    ));
                }
                continue;
            }
            stuck = None;
            worked |= matches!(act, "thinking" | "executing" | "blocked" | "completed");
            match act {
                "waiting_for_input" => {
                    let q = result_of(&self.said).unwrap_or_else(why);
                    self.say(&q);
                    return Ok(Turn::Asks);
                }
                // Nothing heard for minutes: a long command, or a turn whose
                // end Scion missed. Asking hurts neither.
                "stalled" if !poked && !busy => {
                    poked = true;
                    self.tell(NUDGE)?;
                }
                // Its turn ended while its agents still work: Scion wakes it.
                _ if resting(&a) && busy => done = None,
                _ if act == "completed" || resting(&a) => {
                    let since = done.get_or_insert_with(Instant::now).elapsed();
                    let said = result_of(&self.said);
                    let sure = self.said.iter().any(|t| is_result(t)) || act == "completed";
                    if let (Some(t), true) = (&said, sure) {
                        self.say(t);
                        return Ok(Turn::Done);
                    }
                    if since < if worked { LATE } else { WARM_UP } {
                        continue;
                    }
                    if !nudged {
                        nudged = true;
                        done = None;
                        self.tell(NUDGE)?;
                        continue;
                    }
                    let t = said.unwrap_or_else(|| {
                        let t = cut(s(&a, "taskSummary"), 400);
                        let t = if t.is_empty() { "Finished.".into() } else { t };
                        format!("{t}\n\n_Its lead in Scion finished without sending an answer._")
                    });
                    self.say(&t);
                    return Ok(Turn::Done);
                }
                _ => done = None,
            }
        }
    }

    /// Sends the lead a message that starts its next turn.
    fn tell(&mut self, text: &str) -> std::result::Result<(), String> {
        let (id, _) = self.lead.clone().unwrap_or_default();
        let a = self
            .call(None, &format!("/agents/{id}"))
            .map_err(|e| e.text().to_string())?;
        self.before = Some(s(&a, "lastActivityEvent").into());
        self.call(
            Some(json!({"message": text, "wake": true})),
            &format!("/agents/{id}/message"),
        )
        .map_err(|e| e.text().to_string())?;
        Ok(())
    }

    fn say(&self, text: &str) {
        self.update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}));
    }

    fn everyone(&self) -> Answer<Vec<Value>> {
        let Some((lead, _)) = &self.lead else {
            return Ok(vec![]);
        };
        // The lead first, so it starts nobody new meanwhile.
        let mut all = vec![self.call(None, &format!("/agents/{lead}"))?];
        all.extend(self.members()?);
        Ok(all)
    }

    /// The run was paused (suspends the crew) or carries on.
    fn hold(&mut self, on: bool) {
        if on && self.held.is_none() {
            let mut held = vec![];
            for a in self.everyone().unwrap_or_default() {
                let (id, name) = (s(&a, "id").to_string(), s(&a, "name").to_string());
                if !live(&a) {
                    continue;
                }
                match self.call(Some(json!({})), &format!("/agents/{id}/suspend")) {
                    Ok(_) => {
                        self.show(&id, format!("{name} · paused"), "pending");
                        let cut_short = !resting(&a)
                            && !matches!(
                                s(&a, "activity"),
                                "completed" | "blocked" | "waiting_for_input"
                            );
                        held.push((id, name, cut_short));
                    }
                    Err(e) => {
                        let t =
                            format!("Couldn't pause {name}, it goes on: {}", cut(e.text(), 200));
                        self.show(&format!("pause-{id}"), t, "failed");
                    }
                }
            }
            self.held = Some(held);
        } else if !on {
            for (id, name, cut_short) in self.held.take().unwrap_or_default() {
                // Scion starts a suspended agent without a turn: one that was
                // in the middle of its own is told to go on.
                let on = match cut_short {
                    true => self.call(
                        Some(json!({"message": GO_ON, "wake": true})),
                        &format!("/agents/{id}/message"),
                    ),
                    false => self.call(Some(json!({})), &format!("/agents/{id}/start")),
                };
                if let Err(e) = on {
                    let t = format!("Couldn't carry on with {name}: {}", cut(e.text(), 200));
                    self.show(&format!("pause-{id}"), t, "failed");
                }
            }
        }
    }

    /// The run is over: nobody of the crew goes on working. After an answer
    /// they are suspended, so someone can carry on with them in Scion.
    fn wind_up(&mut self, finished: bool) -> Vec<String> {
        let Some((_, lead)) = self.lead.clone() else {
            return vec![];
        };
        let mut left = vec![];
        // Again, for any that were being started meanwhile.
        for _ in 0..3 {
            let all = match self.everyone().or_else(|_| {
                std::thread::sleep(LOOK);
                self.everyone()
            }) {
                Ok(all) => all,
                Err(e) => return vec![format!("{lead} and its agents ({})", e.text())],
            };
            left.clear();
            let working: Vec<&Value> = all.iter().filter(|a| live(a)).collect();
            if working.is_empty() {
                break;
            }
            let end = |a: &Value| -> Option<String> {
                let id = s(a, "id");
                if finished
                    && self
                        .call(Some(json!({})), &format!("/agents/{id}/suspend"))
                        .is_ok()
                {
                    return None;
                }
                self.call(Some(json!({})), &format!("/agents/{id}/stop"))
                    .err()
                    .map(|e| format!("{} ({})", s(a, "name"), e.text()))
            };
            left.extend(end(working[0]));
            std::thread::scope(|t| {
                let rest: Vec<_> = working[1..].iter().map(|a| t.spawn(|| end(a))).collect();
                left.extend(rest.into_iter().filter_map(|h| h.join().ok().flatten()));
            });
        }
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_only_goes_to_a_safe_address() {
        for ok in [
            "https://hub.example.com",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080/",
            "http://100.110.3.37:8080",
            "http://mini.tail1234.ts.net:8080",
        ] {
            assert!(hub_url(ok).is_ok(), "{ok}");
        }
        for no in [
            "http://hub.example.com",
            "http://192.168.1.5:8080",
            "http://100.10.1.1",
            "http://localhost.example.com",
            "https://me:pw@hub.example.com",
            "file:///etc/passwd",
            "hub",
        ] {
            assert!(hub_url(no).is_err(), "{no}");
        }
    }

    #[test]
    fn the_answer_starts_at_the_last_result_line() {
        let v = |t: &[&str]| t.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(result_of(&[]), None);
        assert_eq!(result_of(&v(&["RESULT"])), None);
        assert_eq!(
            result_of(&v(&["Halfway.", "RESULT\nAll done.", "More."])).unwrap(),
            "All done.\n\nMore."
        );
        assert_eq!(result_of(&v(&["**RESULT:**\nYes."])).unwrap(), "Yes.");
        assert_eq!(result_of(&v(&["a", "b"])).unwrap(), "a\n\nb");
        assert_eq!(
            result_of(&v(&["RESULTS are in"])).unwrap(),
            "RESULTS are in"
        );
    }
}
