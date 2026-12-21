// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The worker's side of sandboxes: runs given to this node "in a sandbox"
//! work in a container of their own here ([`super::container`]).
//!
//! The server decides who may start one and what goes in; this node asks
//! it for the job (`/v1/sandboxes/claim`), does it, and signs how it goes
//! (`run_sandbox`). Agents use the AI this node is set up with: the
//! variables named in `env` are the only ones of this machine's that a
//! container sees.

use super::container::{Containers, Engine};
use super::job::{self, Job, Work};
use super::{CreateError, Deleted, Provider, Spec, Status};
use crate::{Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine as _;
use blastfurnace_proto::{now_ms, Op, RunLeft, RunState};
use serde_json::{json, Value};
use std::io::Read;
use std::time::{Duration, Instant};

/// The longest a container lives here, whatever happens to the worker.
const LONGEST_S: u64 = (240 + 15) * 60;
/// Work is taken out this long before the time is up.
const BEFORE_END_MS: i64 = 45_000;

const T: Duration = Duration::from_secs(30);

/// How this node makes sandboxes.
#[derive(Debug, Clone)]
pub struct Config {
    pub engine: Engine,
    /// The container tool: `docker` or `container`, unless a test says.
    pub bin: String,
    /// An image with `sh`, `git`, `tar`, `base64` and the agent.
    pub image: String,
    /// The agent: reads a prompt on stdin, prints its answer.
    pub command: String,
    /// Names of variables of this machine's that the agent gets (its AI's
    /// key).
    pub env: Vec<String>,
    /// The agent works with no network (its AI is in the image).
    pub works_offline: bool,
}

impl Config {
    /// From the worker's arguments; `None` when it doesn't offer sandboxes.
    pub fn from_args(get: &dyn Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let Some(which) = get("sandbox") else {
            return Ok(None);
        };
        let bin = get("sandbox_bin");
        ensure!(
            bin.is_none() || cfg!(debug_assertions),
            "invalid: sandbox_bin is for tests only"
        );
        let engine = match which.as_str() {
            "auto" => [Engine::Docker, Engine::Apple]
                .into_iter()
                .find(|e| {
                    std::process::Command::new(e.name())
                        .arg("--version")
                        .output()
                        .is_ok_and(|o| o.status.success())
                })
                .context("invalid: neither docker nor Apple's container tool is on this machine")?,
            w => Engine::parse(w)?,
        };
        let env: Vec<String> = get("sandbox_env")
            .unwrap_or_default()
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect();
        for e in &env {
            ensure!(
                e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid: sandbox_env is a list of names, not values"
            );
            ensure!(
                std::env::var(e).is_ok(),
                "invalid: {e} isn't set in this worker's environment"
            );
        }
        Ok(Some(Self {
            engine,
            bin: bin.unwrap_or_else(|| engine.name().into()),
            image: get("sandbox_image").context(
                "invalid: sandbox_image is the image to run agents in (with sh, git, tar, base64 and the agent)",
            )?,
            command: get("sandbox_command")
                .or_else(|| get("command"))
                .context("invalid: sandbox_command is what to run in the sandbox")?,
            env,
            works_offline: get("sandbox_offline").is_some_and(|v| v == "true" || v == "yes"),
        }))
    }

    /// What this node calls itself among its runners.
    pub fn runner(&self) -> String {
        format!("sandbox:{}", self.engine.name())
    }
}

/// This node's containers, ready to take runs.
pub struct Node {
    pub cfg: Config,
    containers: Containers,
}

impl Node {
    /// Checks the tool, ends what an earlier worker left, and tells the
    /// server what there is here. Call it after `offer_node`.
    pub fn offer(c: &Client, cfg: Config) -> Result<Self> {
        let sess = c.require_session()?;
        let containers = Containers::new(cfg.engine, &cfg.bin, &cfg.image, &sess.device);
        containers.check()?;
        let left = containers.clean()?;
        if left > 0 {
            eprintln!("blastfurnace worker: deleted {left} sandbox(es) an earlier worker left");
        }
        c.post(
            &sess,
            "/v1/sandboxes/node",
            &json!({
                "engine": cfg.engine.name(),
                "env": cfg.env,
                "offline": cfg.works_offline && cfg.engine.can_be_offline(),
            }),
        )?;
        Ok(Self { cfg, containers })
    }
}

/// Does run `r` in a sandbox when it was given one; `false` when it's an
/// ordinary run.
pub fn work(c: &Client, r: &Value, node: &Node) -> Result<bool> {
    let sess = c.require_session()?;
    let run = r["id"].as_str().context("a run without an id")?;
    let job = c.post(&sess, "/v1/sandboxes/claim", &json!({ "run": run }))?;
    if job["sandbox"].is_null() {
        return Ok(false);
    }
    let space = job["space"].as_str().context("no space")?.to_string();
    let mut at = At {
        c,
        sess: &sess,
        r,
        space,
        job: &job,
        ends_at: job["ends_at"].as_i64().unwrap_or_else(now_ms),
        skills: vec![],
        enforced: enforced(&job, &node.cfg),
    };
    if let Some(why) = job["refused"].as_str() {
        at.run(RunState::Failed, why, None)?;
        return Ok(true);
    }
    if let Err(e) = at.go(node) {
        let why = blastfurnace_proto::firewall::redact(&format!("{e:#}")).0;
        at.say("failed", None);
        at.run(RunState::Failed, &clip(&why, 500), None)?;
    }
    Ok(true)
}

fn clip(t: &str, n: usize) -> String {
    t.chars().take(n).collect()
}

struct At<'a> {
    c: &'a Client,
    sess: &'a Session,
    r: &'a Value,
    space: String,
    job: &'a Value,
    ends_at: i64,
    skills: Vec<String>,
    enforced: blastfurnace_proto::policy::Enforced,
}

/// What a container on this node enforces (feature `isolation`), as the
/// run shows it.
fn enforced(job: &Value, cfg: &Config) -> blastfurnace_proto::policy::Enforced {
    use super::container::Engine;
    use blastfurnace_proto::policy::{Enforced, Gap, Level};
    let engine = cfg.engine;
    let offline = job["offline"] == true;
    let mut gaps: Vec<String> = vec![];
    if !offline {
        gaps.push(
            "network: open; the container can reach anything this node can, its local network included"
                .to_string(),
        );
    }
    if engine == Engine::Docker {
        gaps.push(
            "a container shares this node's kernel: a kernel flaw could reach the node".into(),
        );
    }
    let mut e = Enforced::new(
        if engine == Engine::Apple {
            Level::Vm
        } else {
            Level::Container
        },
        engine.name(),
        if offline { "none" } else { "open" },
    );
    e.files = blastfurnace_proto::policy::Files {
        read: Some(vec![".".into()]),
        write: Some(vec![".".into()]),
    };
    e.limits = blastfurnace_proto::policy::Limits {
        max_minutes: job["minutes"].as_i64(),
        cpus: job["cpus"].as_f64().map(|x| x.ceil() as i64),
        memory_gb: job["memory_gb"].as_f64().map(|x| x.ceil() as i64),
        disk_gb: None,
        processes: (engine == Engine::Docker).then_some(super::container::PIDS),
    };
    e.credentials = given(job, cfg);
    e.gaps = gaps.into_iter().map(Gap::new).collect();
    if engine == Engine::Apple {
        e.gaps.push(Gap::because(
            "processes aren't capped",
            "Apple's container tool has no process limit",
        ));
    }
    e.gaps.push(Gap::because(
        "disk isn't capped",
        "containers here have no disk quota",
    ));
    if let Ok(p) = serde_json::from_value(job["policy"].clone()) {
        e.note_unenforced(&p);
    }
    e
}

/// The node's variables this run gets: those its policy names, when it
/// names any. One a newer server's policy can't be read from gets none.
fn given(job: &Value, cfg: &Config) -> Vec<String> {
    let names = &job["policy"]["credentials"];
    if names.is_null() {
        return cfg.env.clone();
    }
    cfg.env
        .iter()
        .filter(|k| names.as_array().is_some_and(|n| n.iter().any(|x| x == *k)))
        .cloned()
        .collect()
}

/// Why the agent's time in the sandbox ended.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Exit(i32),
    Time,
    Paused,
    Stopped,
    /// `sandbox_stop`: the run ends with it.
    StoppedHere,
}

impl At<'_> {
    fn s(&self, k: &str) -> &str {
        self.r[k].as_str().unwrap_or("")
    }

    /// Signs how the run stands.
    fn run(&self, state: RunState, summary: &str, result: Option<String>) -> Result<()> {
        self.c
            .submit_now(
                &self.space,
                Op::RunSet {
                    run: self.s("id").into(),
                    post: self.s("post").into(),
                    request_comment: None,
                    agent: self.r["agent"]["id"].as_str().unwrap_or("").into(),
                    state,
                    steps: vec![],
                    summary: Some(summary.into()),
                    result_comment: result,
                    node: None,
                },
            )
            .map(|_| ())
    }

    /// Signs how the sandbox stands.
    fn say(&self, state: &str, left: Option<RunLeft>) {
        let op = Op::RunSandbox {
            run: self.s("id").into(),
            sandbox: self.job["sandbox"].as_str().unwrap_or("").into(),
            name: self.job["name"].as_str().unwrap_or("This node").into(),
            local: true,
            state: state.into(),
            ends_at: Some(self.ends_at),
            skills: self.skills.clone(),
            left,
            enforced: Some(self.enforced.clone()),
        };
        if let Err(e) = self.c.submit_now(&self.space, op) {
            eprintln!("blastfurnace worker: couldn't say how the sandbox stands: {e:#}");
        }
    }

    /// What the run's owner wants now.
    fn wanted(&self) -> Option<End> {
        let _ = self.c.call(&json!({"action": "sync", "wait": 0}));
        let runs = self
            .c
            .with_store(|st| st.runs_on_node(&self.sess.device))
            .ok()?;
        match runs.iter().find(|x| x.id == self.s("id")) {
            None => Some(End::Stopped),
            Some(x) if x.state == "paused" => Some(End::Paused),
            Some(_) => None,
        }
    }

    fn go(&mut self, node: &Node) -> Result<()> {
        let p = &node.containers;
        self.run(RunState::Running, "Working on it in a sandbox", None)?;
        react(self.c, self.r, "👀", true);
        self.say("starting", None);
        let tag = self.job["sandbox"].as_str().context("no sandbox")?;
        let spec = Spec {
            tag: tag.into(),
            size: self.job["size"].as_str().unwrap_or("default").into(),
            cpus: self.job["cpus"].as_f64().unwrap_or(2.0),
            memory_gb: self.job["memory_gb"].as_f64().unwrap_or(4.0),
            offline: self.job["offline"] == true,
            lifetime_s: LONGEST_S,
        };
        let id = match p.create(&spec) {
            Ok(id) => id,
            Err(CreateError::Refused(e)) => return Err(e),
            // It may be there: end it, so nothing is left running.
            Err(CreateError::Unsure(e)) => {
                if let Ok(Some(id)) = p.find(tag) {
                    let _ = p.delete(&id, None);
                }
                return Err(e);
            }
        };
        let done = self.inside(node, &id);
        let gone = matches!(p.delete(&id, None), Ok(Deleted::Confirmed));
        if !gone {
            eprintln!("blastfurnace worker: couldn't delete the container {id}");
        }
        let (end, left) = match done {
            Ok(x) => x,
            Err(e) => {
                if gone {
                    self.say("gone", None);
                }
                let why = blastfurnace_proto::firewall::redact(&format!("{e:#}")).0;
                self.run(RunState::Failed, &clip(&why, 500), None)?;
                react(self.c, self.r, "👀", false);
                react(self.c, self.r, "❌", true);
                return Ok(());
            }
        };
        self.say(if gone { "gone" } else { "failed" }, left);
        react(self.c, self.r, "👀", false);
        match end {
            End::Exit(0) => react(self.c, self.r, "✅", true),
            End::Exit(_) | End::Time => react(self.c, self.r, "❌", true),
            _ => {}
        }
        Ok(())
    }

    fn inside(&mut self, node: &Node, id: &str) -> Result<(End, Option<RunLeft>)> {
        let p = &node.containers;
        let began = Instant::now();
        while p.status(id)? != Status::Ready {
            ensure!(
                began.elapsed() < Duration::from_secs(120),
                "the container didn't start"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        let job = self.job(node)?;
        self.say("preparing", None);
        let handle = job::prepare(p, id, &job)?;
        self.say("running", None);
        let end = self.watch(p, id, &handle)?;
        if !matches!(end, End::Exit(_)) {
            job::end(p, id, &handle)?;
        }
        self.say("stopping", None);
        let work = job::collect(p, id)?;
        let left = self.keep(&work, end)?;
        Ok((end, left))
    }

    /// Everything that goes in.
    fn job(&mut self, node: &Node) -> Result<Job> {
        let c = self.c;
        let run = self.s("id").to_string();
        let company = c.get(self.sess, "/v1/company", T)?["id"]
            .as_str()
            .context("the server has no company id")?
            .to_string();
        let list = c.get(
            self.sess,
            &format!(
                "/v1/skills?served=true&run={}",
                crate::actions::pct_pub(&run)
            ),
            T,
        )?;
        let mut skills = vec![];
        for x in list.as_array().into_iter().flatten() {
            let v = c.get(
                self.sess,
                &format!(
                    "/v1/skills/{}?run={}",
                    crate::actions::pct_pub(x["id"].as_str().unwrap_or("")),
                    crate::actions::pct_pub(&run)
                ),
                T,
            )?;
            let s = crate::skills::verified(&v, &company)
                .map_err(|e| anyhow!("forbidden: the skill {} isn't right: {e:#}", x["name"]))?;
            self.skills.push(s.0.name.clone());
            skills.push(s);
        }
        for need in self.job["skills"].as_array().into_iter().flatten() {
            ensure!(
                self.skills.iter().any(|s| need == s.as_str()),
                "forbidden: the skill {need} isn't approved and granted to this agent any more"
            );
        }
        let code = match self.job["code"] == true {
            false => None,
            true => Some(self.code()?),
        };
        let detail = c.call(&json!({"action": "tree", "post": self.r["post"], "max_depth": 64}))?;
        let mut prompt = String::new();
        // What the team remembers is on the server, and not for encrypted
        // spaces; `memory_context` keeps to what this account may read.
        if let Ok(m) = c.call(&json!({"action": "memory_context"})) {
            if let Some(ctx) = m["context"].as_str().filter(|x| !x.trim().is_empty()) {
                prompt.push_str(&format!("# Memory\n{ctx}\n\n"));
            }
        }
        prompt.push_str(&thread(&detail, self.r["request_comment"].as_str()));
        Ok(Job {
            skills,
            code,
            prompt: blastfurnace_proto::firewall::redact(&prompt).0,
            command: node.cfg.command.clone(),
            env: given(self.job, &node.cfg)
                .iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| (k.clone(), v)))
                .collect(),
        })
    }

    /// The run's code, from the server (which holds the forge's token).
    fn code(&self) -> Result<Vec<u8>> {
        let path = format!(
            "/v1/sandboxes/{}/code",
            self.job["sandbox"].as_str().unwrap_or("")
        );
        let resp = self
            .c
            .http
            .get(self.c.url(&self.sess.server, &path))
            .bearer_auth(&self.sess.token)
            .timeout(Duration::from_secs(300))
            .send()
            .map_err(|_| anyhow!("offline: can't reach the server"))?;
        if !resp.status().is_success() {
            let body: Value = resp.json().unwrap_or_default();
            bail!(
                "{}",
                body["error"].as_str().unwrap_or("couldn't get the code")
            );
        }
        let mut out = vec![];
        resp.take(job::MAX_CODE as u64 + 1).read_to_end(&mut out)?;
        ensure!(out.len() <= job::MAX_CODE, "invalid: the code is too large");
        Ok(out)
    }

    fn watch(&mut self, p: &Containers, id: &str, handle: &str) -> Result<End> {
        let path = format!(
            "/v1/sandboxes/{}/alive",
            self.job["sandbox"].as_str().unwrap_or("")
        );
        let mut asked: Option<Instant> = None;
        loop {
            if let Some(code) = p.poll(id, handle)? {
                return Ok(End::Exit(code));
            }
            if asked.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                asked = Some(Instant::now());
                if let Some(end) = self.wanted() {
                    return Ok(end);
                }
                // Time may have been added, or someone stopped it. While the
                // server is away the last word stands.
                if let Ok(v) = self.c.post(self.sess, &path, &json!({})) {
                    if v["stop"] == true {
                        return Ok(End::StoppedHere);
                    }
                    if let Some(t) = v["ends_at"].as_i64().filter(|t| *t != self.ends_at) {
                        self.ends_at = t;
                        self.say("running", None);
                    }
                }
            }
            if now_ms() >= self.ends_at - BEFORE_END_MS {
                return Ok(End::Time);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Keeps the work (a branch, else a patch), posts what the agent said
    /// and says how the run ended.
    fn keep(&self, w: &Work, end: End) -> Result<Option<RunLeft>> {
        let c = self.c;
        let post = self.s("post").to_string();
        let sealed = c
            .with_store(|st| st.space_e2ee(&self.space))?
            .unwrap_or(false);
        let mut left = RunLeft::default();
        let mut notes = vec![];
        if w.changed {
            left.uncommitted = true;
            let mut why = w.unpushable.clone();
            if why.is_none() && self.job["code"] == true {
                let files: Vec<Value> = w
                    .changes
                    .iter()
                    .map(|x| {
                        json!({"path": x.path, "old": x.old, "executable": x.executable,
                               "was_executable": x.was_executable,
                               "content": x.content.as_ref().map(|b| base64::engine::general_purpose::STANDARD.encode(b))})
                    })
                    .collect();
                match c.post_long(
                    self.sess,
                    &format!(
                        "/v1/sandboxes/{}/push",
                        self.job["sandbox"].as_str().unwrap_or("")
                    ),
                    &json!({ "changes": files }),
                    Duration::from_secs(180),
                ) {
                    Ok(v) => {
                        left.branch = v["branch"].as_str().map(str::to_string);
                        left.pushed = left.branch.is_some();
                        left.uncommitted = !left.pushed;
                    }
                    Err(e) => why = Some(format!("{e:#}")),
                }
            }
            if let Some(w) = why {
                notes.push(format!("The work isn't on a branch: {w}."));
            }
        }
        if let Some(b) = &left.branch {
            notes.push(format!("The work is on the branch `{b}`."));
        }
        let word = match end {
            End::Time => Some("Its time in the sandbox was up."),
            End::Paused => Some("Paused: the sandbox was closed. Resuming starts a new one."),
            End::Stopped | End::StoppedHere => Some("Stopped."),
            End::Exit(0) => None,
            End::Exit(_) => Some("The agent ended with an error."),
        };
        let mut body = w.output.clone();
        if matches!(end, End::Exit(x) if x != 0) && !w.errors.is_empty() {
            body.push_str(&format!("\n\n```\n{}\n```", w.errors.replace("```", "'''")));
        }
        if let Some(word) = word {
            body.push_str(&format!("\n\n_{word}_"));
        }
        // A file can't be attached in an encrypted space: the patch goes in
        // the reply, sealed like the rest, when it fits.
        let mut patch = w.patch.as_ref().filter(|_| left.uncommitted);
        if let Some(b) = patch.filter(|_| sealed) {
            let t = String::from_utf8_lossy(b);
            if t.len() <= 60_000 && !t.contains("````") {
                body.push_str(&format!("\n\n````diff\n{t}\n````"));
                notes.push("The work is in the patch above.".into());
            } else {
                notes.push("The work was too large to keep here.".into());
            }
            patch = None;
        } else if left.uncommitted && patch.is_none() {
            notes.push("The work couldn't be kept.".into());
        }
        if !notes.is_empty() {
            body.push_str(&format!("\n\n{}", notes.join(" ")));
        }
        let mut body = body.trim().to_string();
        if body.is_empty() {
            body = "(no output)".into();
        }
        let body = blastfurnace_proto::firewall::redact(&body).0;
        let said = c.call(&json!({"action": "comment", "post": post, "body": body,
                                  "parent": self.r["request_comment"]}))?;
        let comment = said["comment"].as_str().map(str::to_string);
        if let (Some(b), Some(cm)) = (patch, &comment) {
            match self.attach(cm, b) {
                Ok(f) => left.patch = Some(f),
                Err(e) => eprintln!("blastfurnace worker: couldn't keep the patch: {e:#}"),
            }
        }
        // Paused or stopped just now: the run stays so.
        match end {
            End::Exit(0) => self.run(RunState::Done, "Done", comment)?,
            End::Exit(_) => self.run(RunState::Failed, "The agent ended with an error", comment)?,
            End::Time => self.run(RunState::Failed, "Its time in the sandbox was up", comment)?,
            End::StoppedHere => self.run(RunState::Stopped, "The sandbox was stopped", comment)?,
            End::Paused | End::Stopped => {}
        }
        Ok(Some(left))
    }

    fn attach(&self, comment: &str, patch: &[u8]) -> Result<String> {
        let dir = self.c.dir().join("work");
        std::fs::create_dir_all(&dir)?;
        let f = dir.join(format!("{}.patch", self.s("id")));
        std::fs::write(&f, patch)?;
        let up = self.c.file_upload(
            self.sess,
            &f.to_string_lossy(),
            Some("work.patch"),
            Some("text/plain"),
        );
        let _ = std::fs::remove_file(&f);
        let file = up?["file"].clone();
        let id = file["id"].as_str().context("no file")?.to_string();
        self.c.attach_files(&self.space, comment, &[file], true)?;
        Ok(id)
    }
}

/// The post and its thread, as the agent reads them.
fn thread(detail: &Value, request: Option<&str>) -> String {
    let mut p = format!(
        "Your code is in this folder. Answer in Markdown when you're done; what you changed is kept.\n\n# {}\n\n{}\n",
        detail["card"]["title"].as_str().unwrap_or(""),
        detail["body"].as_str().unwrap_or("")
    );
    for cm in detail["comments"].as_array().into_iter().flatten() {
        let mark = if request.is_some() && cm["id"].as_str() == request {
            " (asking you)"
        } else {
            ""
        };
        p.push_str(&format!(
            "\n---\n{}{mark}:\n{}\n",
            cm["author"]["name"].as_str().unwrap_or("someone"),
            cm["body"].as_str().unwrap_or("")
        ));
    }
    p
}

fn react(c: &Client, r: &Value, emoji: &str, on: bool) {
    let target = r["request_comment"].as_str().or(r["post"].as_str());
    let _ = c.call(&json!({"action": "react", "target": target, "emoji": emoji, "on": on}));
}
