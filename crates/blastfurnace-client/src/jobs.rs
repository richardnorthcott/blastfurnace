// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Jobs you write to yourself (feature `machines.jobs`): an ask for an
//! agent, written on a phone say, that one of your machines starts when it
//! wakes, when you've looked at it again, or at once.
//!
//! The writing device signs the job for one machine
//! (`blastfurnace_proto::jobs`). That machine, once a person turned jobs on
//! there (`jobs_here`), takes it from the server, checks who signed it and
//! that it may start, and starts the agent with `agent_start` on itself: from
//! there on it's an ordinary run. [`serve`] does this beside
//! `blastfurnace worker`; an app calls `jobs_take`.

use crate::{Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::jobs::{Job, When};
use blastfurnace_proto::{b64, new_id, now_ms, PublicDeviceKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(30);
const FEATURE: &str = "machines.jobs";
const FILE: &str = "jobs.json";
/// Jobs this machine started or began to (meta), so none starts twice.
const STARTED: &str = "jobs_started";
/// Jobs written offline (meta).
const HELD: &str = "jobs_held";
/// What the server last said, for when it can't be reached.
const SEEN: &str = "jobs_seen";
const SEEN_MACHINES: &str = "job_machines_seen";

/// Asks the server for a list, or gives the one it last gave this account.
/// The second value is false for the latter.
fn fresh_or_seen(c: &Client, sess: &Session, path: &str, key: &str) -> Result<(Vec<Value>, bool)> {
    match c.get(sess, path, T) {
        Ok(v) => {
            let rows = v.as_array().cloned().unwrap_or_default();
            c.with_store(|s| {
                s.meta_set(
                    key,
                    &json!({"account": sess.account, "rows": rows}).to_string(),
                )
            })?;
            Ok((rows, true))
        }
        Err(e) if e.to_string().starts_with("offline:") => {
            let old = c
                .with_store(|s| s.meta_get(key))?
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .filter(|v| v["account"] == sess.account.as_str());
            Ok((
                old.and_then(|v| v["rows"].as_array().cloned())
                    .unwrap_or_default(),
                false,
            ))
        }
        Err(e) => Err(e),
    }
}

/// Whether your machines will start what this device writes: not when you
/// keep a device log and it doesn't approve this device. `None`: not known.
fn approved(c: &Client, sess: &Session) -> Option<bool> {
    let u = crate::devicetrust::unapproved(c, sess).ok()?;
    Some(u.is_none_or(|u| !u.contains(&sess.device)))
}

/// This machine's switch, in its Blastfurnace folder. Only a person at the
/// machine changes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    on: bool,
    /// Empty for the device's name.
    name: String,
}

fn load(c: &Client) -> Result<Config> {
    let p = c.dir().join(FILE);
    match std::fs::read_to_string(&p) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("reading {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// Deletes the jobs this device kept, written here or seen: an account
/// limited to areas has none.
pub(crate) fn forget(c: &Client) -> Result<()> {
    c.with_store(|s| {
        for k in [HELD, SEEN, SEEN_MACHINES] {
            s.meta_delete(k)?;
        }
        Ok(())
    })
}

/// Whether this machine starts its owner's jobs.
pub fn is_on(c: &Client) -> bool {
    load(c).is_ok_and(|x| x.on)
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "jobs" => list(c, r["state"].as_str()),
        "job_add" => add(c, r),
        "job_answer" => answer(c, r),
        "job_machines" => machines(c),
        "jobs_here" => here(c, r),
        "jobs_take" => take(c, r["wait"].as_u64().unwrap_or(20).min(20)),
        a => bail!("unknown action {a}"),
    }
}

/// An older server would answer only "not found"; say what is missing. One
/// not asked yet isn't blamed.
fn needs_jobs(c: &Client) -> Result<()> {
    let caps = c
        .with_store(|st| st.meta_get("server_capabilities"))?
        .and_then(|x| serde_json::from_str::<Value>(&x).ok());
    ensure!(
        caps.is_none_or(|c| c["features"][FEATURE].as_u64().unwrap_or(0) > 0),
        "unsupported: this server can't keep jobs for your machines yet; it needs a newer Blastfurnace"
    );
    Ok(())
}

// MARK: writing and answering

fn held(c: &Client) -> Result<Vec<Job>> {
    Ok(c.with_store(|s| s.meta_get(HELD))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn set_held(c: &Client, v: &[Job]) -> Result<()> {
    c.with_store(|s| s.meta_set(HELD, &serde_json::to_string(v)?))
}

fn shown(j: &Job, state: &str) -> Value {
    json!({"id": j.id, "state": state, "why": null, "error": null, "run": null, "post": null, "started_in": null,
           "created_at": j.at, "updated_at": j.at, "text": j.text, "title": j.title, "agent": j.agent,
           "space": j.space, "when": j.when, "machine": j.machine, "written_on": j.device, "on_device": true})
}

fn list(c: &Client, state: Option<&str>) -> Result<Value> {
    needs_jobs(c)?;
    let sess = c.require_session()?;
    let mut kept = held(c)?;
    kept.retain(|j| j.account == sess.account);
    let mut out: Vec<Value> = kept
        .iter()
        .filter(|_| state.is_none_or(|s| s == "held"))
        .map(|j| shown(j, "held"))
        .collect();
    if state != Some("held") {
        let (got, _) = fresh_or_seen(c, &sess, "/v1/jobs", SEEN)?;
        // One changed here offline shows as it is here.
        out.extend(
            got.into_iter()
                .filter(|j| state.is_none_or(|s| j["state"] == s))
                .filter(|j| !kept.iter().any(|h| j["id"] == h.id.as_str())),
        );
    }
    Ok(json!(out))
}

fn text(r: &Value, k: &str) -> Option<String> {
    r[k].as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn agent(c: &Client, who: &str) -> Result<String> {
    let who = who.trim_start_matches('@');
    let a = c
        .with_store(|s| match who.starts_with("a_") {
            true => s.account(who),
            false => s.account_by_handle(who),
        })?
        .ok_or_else(|| anyhow!("not found: no one called @{who}"))?;
    ensure!(a.agent, "invalid: @{} isn't an agent", a.handle);
    Ok(a.id)
}

/// Signs `job` as it is now and gives it to the server, or keeps it here
/// until there is one to give it to.
fn send(c: &Client, sess: &Session, mut job: Job) -> Result<Value> {
    // Said now, not by the machine once its person is far from it. A job to
    // look at first is fine: the device that answers it signs it again.
    ensure!(
        !matches!(job.when, When::Wake | When::Now) || approved(c, sess) != Some(false),
        "forbidden: your machines won't start jobs from this device until you approve it: pair it from a device you trust. You can still write one to look at first, or a note"
    );
    // Later than the version it replaces, whatever this clock says.
    job.at = now_ms().max(job.at + 1);
    let job = job.sign(&c.device_key()?);
    job.check()?;
    match c.put(sess, "/v1/jobs", &json!({"job": job})) {
        Ok(v) => {
            drop_held(c, &job.id)?;
            Ok(v)
        }
        // Not "now": by the time there's a connection it isn't.
        Err(e) if e.to_string().starts_with("offline:") && job.when != When::Now => {
            let mut h = held(c)?;
            h.retain(|x| x.id != job.id);
            h.push(job.clone());
            set_held(c, &h)?;
            Ok(shown(&job, "held"))
        }
        Err(e) => Err(e),
    }
}

fn drop_held(c: &Client, id: &str) -> Result<bool> {
    let mut h = held(c)?;
    let n = h.len();
    h.retain(|x| x.id != id);
    if h.len() < n {
        set_held(c, &h)?;
        return Ok(true);
    }
    Ok(false)
}

/// Gives the server the jobs written offline; called by each sync. They are
/// signed again, since the server takes only fresh ones.
pub(crate) fn send_held(c: &Client, sess: &Session) -> Result<()> {
    for job in held(c)?.into_iter().filter(|j| j.account == sess.account) {
        match send(c, sess, job.clone()) {
            Ok(v) if v["on_device"] == true => break,
            Ok(_) => {}
            // It would be refused each time: its owner looks at it again.
            Err(e) if job.when == When::Wake && !e.to_string().starts_with("conflict:") => {
                eprintln!("job {}: {e:#}", job.id);
                let _ = send(
                    c,
                    sess,
                    Job {
                        when: When::Review,
                        ..job
                    },
                )?;
            }
            Err(e) => {
                eprintln!("job {}: {e:#}", job.id);
                drop_held(c, &job.id)?;
            }
        }
    }
    Ok(())
}

/// The job `id` as it stands, to change and sign again.
fn standing(c: &Client, sess: &Session, id: &str) -> Result<Job> {
    if let Some(j) = held(c)?.into_iter().find(|j| j.id == id) {
        return Ok(j);
    }
    let rows = c.get(sess, "/v1/jobs", T)?;
    let j = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|j| j["id"] == id)
        .context("not found: no such job")?;
    let s = |k: &str| j[k].as_str().map(str::to_string);
    Ok(Job {
        v: 1,
        id: id.into(),
        account: sess.account.clone(),
        device: String::new(),
        text: s("text").unwrap_or_default(),
        title: s("title"),
        agent: s("agent"),
        space: s("space"),
        when: serde_json::from_value(j["when"].clone())?,
        machine: s("machine"),
        at: j["at"].as_i64().unwrap_or(0),
        sig: String::new(),
    })
}

/// What `r` says, put over what the job already has.
fn change(c: &Client, job: &mut Job, r: &Value) -> Result<()> {
    if let Some(t) = r["text"].as_str() {
        job.text = t.trim().to_string();
    }
    for (k, to) in [
        ("title", &mut job.title),
        ("space", &mut job.space),
        ("machine", &mut job.machine),
    ] {
        if r.get(k).is_some() {
            *to = text(r, k);
        }
    }
    if let Some(a) = text(r, "agent") {
        job.agent = Some(agent(c, &a)?);
    }
    if job.machine.as_deref() == Some("here") {
        job.machine = Some(c.require_session()?.device);
    }
    Ok(())
}

fn add(c: &Client, r: &Value) -> Result<Value> {
    needs_jobs(c)?;
    let sess = c.require_session()?;
    let when: When = serde_json::from_value(r["when"].clone())
        .map_err(|_| anyhow!("invalid: when is wake, review, now or note"))?;
    let mut job = match r["job"].as_str() {
        Some(id) => standing(c, &sess, id)?,
        None => Job {
            v: 1,
            id: new_id("j"),
            account: sess.account.clone(),
            device: String::new(),
            text: String::new(),
            title: None,
            agent: None,
            space: None,
            when,
            machine: None,
            at: 0,
            sig: String::new(),
        },
    };
    job.when = when;
    change(c, &mut job, r)?;
    send(c, &sess, job)
}

fn answer(c: &Client, r: &Value) -> Result<Value> {
    needs_jobs(c)?;
    let sess = c.require_session()?;
    let id = r["job"].as_str().context("invalid: job is required")?;
    let when = match r["do"].as_str() {
        Some("run") => When::Wake,
        Some("now") => When::Now,
        Some("note") => When::Note,
        Some("drop") => {
            let here = drop_held(c, id)?;
            match c.delete(&sess, &format!("/v1/jobs/{}", crate::actions::pct_pub(id))) {
                // It never left this device.
                Err(_) if here => {}
                r => {
                    r?;
                }
            }
            return Ok(json!({"id": id, "state": "dropped"}));
        }
        _ => bail!("invalid: do is run, now, note or drop"),
    };
    let mut job = standing(c, &sess, id)?;
    job.when = when;
    change(c, &mut job, r)?;
    if when == When::Wake && job.machine.is_none() && is_on(c) {
        job.machine = Some(sess.device.clone());
    }
    send(c, &sess, job)
}

/// Your machines that take jobs, and which are signed in to the same Claude
/// account, as far as they can tell.
fn machines(c: &Client) -> Result<Value> {
    needs_jobs(c)?;
    let sess = c.require_session()?;
    let (rows, fresh) = fresh_or_seen(c, &sess, "/v1/jobs/machines", SEEN_MACHINES)?;
    let tag = |m: &Value| -> Option<String> {
        m["ai"].as_array()?.iter().find(|a| a["ai"] == "claude")?["tag"]
            .as_str()
            .map(str::to_string)
    };
    Ok(json!(rows
        .iter()
        .map(|m| {
            let mine = tag(m);
            let same: Vec<&Value> = rows
                .iter()
                .filter(|o| o["device"] != m["device"] && mine.is_some() && tag(o) == mine)
                .map(|o| &o["device"])
                .collect();
            json!({
                "machine": m["device"], "name": m["name"], "online": fresh && m["online"] == true, "seen_at": m["seen_at"],
                "runners": m["runners"], "this": m["device"] == sess.device.as_str(),
                "claude": {"signed_in": mine.is_some(), "same_as": same},
            })
        })
        .collect::<Vec<_>>()))
}

// MARK: this machine

fn here(c: &Client, r: &Value) -> Result<Value> {
    let mut cfg = load(c)?;
    let was = cfg.on;
    match &r["on"] {
        Value::Null => {}
        Value::Bool(b) => cfg.on = *b,
        _ => bail!("invalid: on is true or false"),
    }
    if cfg.on && !was {
        needs_jobs(c)?;
    }
    if let Some(n) = r["name"].as_str() {
        cfg.name = n.trim().to_string();
        ensure!(
            cfg.name.chars().count() <= 80 && !cfg.name.contains(char::is_control),
            "invalid: name is one line of at most 80 characters"
        );
    }
    let p = c.dir().join(FILE);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&cfg)?)?;
    std::fs::rename(tmp, p)?;
    if was && !cfg.on {
        // The machine keeps its word whatever the server hears.
        if let Some(sess) = c.session()? {
            let _ = c.delete(&sess, "/v1/jobs/machine");
        }
    }
    let ok = c.session()?.and_then(|s| approved(c, &s));
    Ok(json!({"on": cfg.on, "name": name(c, &cfg), "approved": ok}))
}

fn name(c: &Client, cfg: &Config) -> String {
    if !cfg.name.is_empty() {
        return cfg.name.clone();
    }
    c.session()
        .ok()
        .flatten()
        .and_then(|s| c.with_store(|st| st.device(&s.device)).ok().flatten())
        .map(|d| {
            d.name
                .chars()
                .filter(|x| !x.is_control())
                .take(80)
                .collect()
        })
        .filter(|n: &String| !n.trim().is_empty())
        .unwrap_or_else(|| "Machine".into())
}

/// Which Claude account Claude Code is signed in to here, as a tag that is
/// the same on your machines that share it and tells nobody else anything:
/// a hash with the account's own organisation id, which isn't public, and
/// your Blastfurnace account. None when Claude Code isn't here, isn't
/// signed in to an account (an API key, a cloud provider), or can't be asked
/// (a sandboxed app).
fn claude_tag(account: &str) -> Option<String> {
    // An app doesn't have the shell's PATH: look where it is installed too.
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut places = vec!["claude".into()];
    places.extend(home.map(|h| h.join(".local/bin/claude")));
    places.extend(["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].map(Into::into));
    let mut child = places.into_iter().find_map(|p| {
        Command::new(p)
            .args(["auth", "status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    })?;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    tag_from(&serde_json::from_slice(&out.stdout).ok()?, account)
}

fn tag_from(v: &Value, account: &str) -> Option<String> {
    let s = |k: &str| v[k].as_str().filter(|x| !x.is_empty());
    if v["loggedIn"] != true || s("apiProvider").is_some_and(|p| p != "firstParty") {
        return None;
    }
    let (email, org) = (s("email")?, s("orgId")?);
    let h = Sha256::digest(blastfurnace_proto::canonical::to_vec(&json!({
        "ctx": "blastfurnace-claude-account-v1", "account": account, "email": email.to_lowercase(), "org": org})));
    Some(b64(&h[..16]))
}

/// The tag, asked again every ten minutes.
fn ai(c: &Client, account: &str) -> Value {
    let mut kept = c
        .claude_tag
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if kept
        .as_ref()
        .is_none_or(|(t, _): &(Instant, Option<String>)| t.elapsed() > Duration::from_secs(600))
    {
        *kept = Some((Instant::now(), claude_tag(account)));
    }
    match kept.as_ref().and_then(|(_, t)| t.clone()) {
        Some(t) => json!([{"ai": "claude", "tag": t}]),
        None => json!([]),
    }
}

fn started(c: &Client) -> Result<BTreeMap<String, Value>> {
    Ok(c.with_store(|s| s.meta_get(STARTED))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn mark(c: &Client, id: &str, v: Option<Value>) -> Result<()> {
    let mut all = started(c)?;
    match v {
        Some(v) => all.insert(id.into(), v),
        None => all.remove(id),
    };
    // Older than any job that may still start.
    let old = now_ms() - 2 * blastfurnace_proto::jobs::WAKE_TTL;
    all.retain(|_, v| v["at"].as_i64().unwrap_or(0) > old);
    c.with_store(|s| s.meta_set(STARTED, &serde_json::to_string(&all)?))
}

/// Checks that a device of this person signed the job for this machine.
fn check(c: &Client, sess: &Session, v: &Value) -> Result<Job> {
    let job: Job = serde_json::from_value(v.clone()).context("invalid: malformed job")?;
    ensure!(job.account == sess.account, "forbidden: someone else's job");
    let find = || c.with_store(|s| s.device(&job.device));
    let d = match find()? {
        Some(d) => d,
        None => {
            // A device this library hasn't heard of yet.
            let _ = c.sync_if_idle();
            find()?.context("not found: from a device this library doesn't know")?
        }
    };
    ensure!(
        d.account == sess.account && !d.revoked,
        "forbidden: from a device that isn't one of yours any more"
    );
    let key = PublicDeviceKey::from_b64(&d.public)?;
    ensure!(
        key.id() == job.device,
        "forbidden: that device's key isn't its own"
    );
    job.verify(&key)?;
    // Where you keep a device log, a device the server added to your account
    // on its own isn't in it, and starts nothing here.
    ensure!(
        crate::devicetrust::unapproved(c, sess)?.is_none_or(|u| !u.contains(&job.device)),
        "forbidden: your device log doesn't approve the device that wrote this; pair it from one you trust"
    );
    job.may_start(&sess.device, now_ms())?;
    Ok(job)
}

const NOT_OFFERED: &str = "invalid: this machine isn't running agents now";

/// The direct message with the agent, or the space the job names, with this
/// machine offering work there.
fn place(c: &Client, sess: &Session, job: &Job, agent: &str) -> Result<String> {
    let space = match &job.space {
        Some(s) => s.clone(),
        None => {
            let handle = c
                .with_store(|s| s.account(agent))?
                .context("not found: no such agent")?
                .handle;
            c.call(&json!({"action": "dm", "handles": [handle]}))?["space"]
                .as_str()
                .context("no space")?
                .to_string()
        }
    };
    if job.space.is_none() {
        arrived(c, sess, &space, agent)?;
    }
    let mine: Vec<_> = c
        .with_store(|s| s.nodes(&sess.account, None))?
        .into_iter()
        .filter(|n| n.device == sess.device && n.accepting)
        .collect();
    if !mine.iter().any(|n| n.space == space) {
        // A space made since this machine offered its work.
        let n = mine.first().context(NOT_OFFERED)?;
        c.call(
            &json!({"action": "offer_node", "space": space, "name": n.name, "runners": n.runners,
                       "accepting": true, "isolation": n.isolation, "terminals": n.terminals}),
        )?;
    }
    Ok(space)
}

/// Waits until this machine knows that both are in a direct message it may
/// just have made: while another thread's sync runs, that comes a moment
/// later, and the job would be refused for good.
fn arrived(c: &Client, sess: &Session, space: &str, agent: &str) -> Result<()> {
    for _ in 0..100 {
        if c.with_store(|s| {
            Ok(s.role(space, &sess.account)?.is_some() && s.role(space, agent)?.is_some())
        })? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
        let _ = c.sync_if_idle();
    }
    // Offered again, as nothing has started.
    bail!("offline: the direct message with the agent hasn't reached this machine yet")
}

fn start(c: &Client, sess: &Session, job: &Job) -> Result<Value> {
    let agent = job.agent.clone().context("invalid: it names no agent")?;
    // Whether this machine still runs agents, as the server knows it.
    let _ = c.sync_if_idle();
    let space = place(c, sess, job, &agent)?;
    // From here on a second try could start it twice.
    mark(c, &job.id, Some(json!({"at": now_ms(), "job_at": job.at})))?;
    // As `agent_start`, but its post doesn't stay behind when the server
    // refuses the run: the next try writes it again.
    let plan = c.with_store(|s| {
        s.plan_agent_start(
            &sess.account,
            &space,
            &job.text,
            &[agent],
            Some(&sess.device),
            job.title.as_deref(),
            None,
            None,
        )
    });
    let r = plan.and_then(|plan| {
        let post = plan.out["post"].as_str().map(str::to_string);
        c.submit_plan(plan).inspect_err(|_| {
            if let Some(post) = post {
                let _ = c.call(&json!({"action": "delete", "target": post}));
            }
        })
    });
    match r {
        Ok(v) => {
            let done = json!({"at": now_ms(), "job_at": job.at, "run": v["runs"][0], "post": v["post"], "space": space});
            mark(c, &job.id, Some(done.clone()))?;
            Ok(done)
        }
        Err(e) => {
            mark(c, &job.id, None)?;
            Err(e)
        }
    }
}

fn report(c: &Client, sess: &Session, id: &str, body: Value) {
    let path = format!("/v1/jobs/{}/report", crate::actions::pct_pub(id));
    if let Err(e) = c.post(sess, &path, &body) {
        // It is offered again, and answered from what this machine keeps.
        eprintln!("blastfurnace: job {id}: couldn't report it: {e:#}");
    }
}

/// Waits for jobs written for this machine and starts them.
fn take(c: &Client, wait: u64) -> Result<Value> {
    let sess = c.require_session()?;
    let cfg = load(c)?;
    ensure!(
        cfg.on,
        "invalid: this machine doesn't take jobs; turn it on with jobs_here"
    );
    let runners: Vec<String> = c
        .with_store(|s| s.nodes(&sess.account, None))?
        .into_iter()
        .find(|n| n.device == sess.device && n.accepting)
        .map(|n| n.runners)
        .unwrap_or_default();
    let got = c.post(
        &sess,
        "/v1/jobs/machine",
        &json!({"name": name(c, &cfg), "runners": runners, "ai": ai(c, &sess.account), "wait": wait}),
    )?;
    let (mut ok, mut failed) = (vec![], vec![]);
    for v in got["jobs"].as_array().into_iter().flatten() {
        let id = v["id"].as_str().unwrap_or("").to_string();
        // The switch may have been turned off while this waited.
        if !is_on(c) {
            report(
                c,
                &sess,
                &id,
                json!({"state": "review", "why": "machine_off"}),
            );
            continue;
        }
        if let Some(x) = started(c)?.get(&id) {
            if x["run"].is_string() {
                // Its report was lost.
                report(
                    c,
                    &sess,
                    &id,
                    json!({"state": "sent", "run": x["run"], "post": x["post"], "space": x["space"]}),
                );
                continue;
            }
            if x["job_at"] == v["at"] {
                // This machine stopped in the middle of starting it.
                report(c, &sess, &id, json!({"state": "review", "why": "unsure"}));
                failed.push(json!({"job": id, "why": "unsure"}));
                continue;
            }
        }
        match check(c, &sess, v).and_then(|job| {
            ensure!(
                started(c)?
                    .get(&job.id)
                    .is_none_or(|x| !x["run"].is_string()),
                "conflict: already started"
            );
            start(c, &sess, &job)
        }) {
            Ok(x) => {
                report(
                    c,
                    &sess,
                    &id,
                    json!({"state": "sent", "run": x["run"], "post": x["post"], "space": x["space"]}),
                );
                ok.push(
                    json!({"job": id, "run": x["run"], "post": x["post"], "space": x["space"]}),
                );
            }
            Err(e) => {
                let why = format!("{e:#}");
                let body = if why.starts_with("too old:") {
                    json!({"state": "review", "why": "too_old"})
                } else if why.contains("tools down")
                    || why.starts_with("offline:")
                    || why == NOT_OFFERED
                    || why.contains("that node isn't taking work in this space")
                {
                    // It is offered again once tools are up, the server answers,
                    // or this machine runs agents again (an app that opened
                    // another team while it waited for a job, say).
                    failed.push(json!({"job": id, "why": why}));
                    continue;
                } else {
                    json!({"state": "failed", "why": "refused", "error": why})
                };
                report(c, &sess, &id, body);
                failed.push(json!({"job": id, "why": why}));
            }
        }
    }
    Ok(json!({"started": ok, "failed": failed, "review": got["review"]}))
}

/// Takes and starts jobs until they are turned off here. Runs in its own
/// thread beside a worker's loop.
pub fn serve(c: &Client) -> Result<()> {
    while is_on(c) {
        match take(c, 20) {
            Ok(v) => {
                for j in v["started"].as_array().into_iter().flatten() {
                    eprintln!(
                        "blastfurnace: started your job {} as run {}",
                        j["job"], j["run"]
                    );
                }
                for j in v["failed"].as_array().into_iter().flatten() {
                    eprintln!(
                        "blastfurnace: your job {} didn't start: {}",
                        j["job"], j["why"]
                    );
                }
            }
            Err(e) => {
                let m = format!("{e:#}");
                if m.starts_with("signed_out") || m.starts_with("not found") {
                    return Err(e);
                }
                eprintln!("blastfurnace: jobs: {m}");
                // An account limited to areas may get everything back.
                let limited = m.contains("outside_areas");
                std::thread::sleep(Duration::from_secs(if limited { 60 } else { 5 }));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_account_is_told_apart_without_being_named() {
        let v = |email: &str| json!({"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": email, "orgId": "o-1"});
        let a = tag_from(&v("aiko@example.com"), "a_1").unwrap();
        assert_eq!(tag_from(&v("Aiko@example.com"), "a_1").unwrap(), a);
        assert_ne!(tag_from(&v("ken@example.com"), "a_1").unwrap(), a);
        assert_ne!(tag_from(&v("aiko@example.com"), "a_2").unwrap(), a);
        assert!(!a.contains("aiko"));
        for no in [
            json!({"loggedIn": false}),
            json!({"loggedIn": true, "authMethod": "api_key", "apiProvider": "firstParty"}),
            json!({"loggedIn": true, "apiProvider": "bedrock", "email": "a@example.com", "orgId": "o"}),
        ] {
            assert!(tag_from(&no, "a_1").is_none());
        }
    }
}
