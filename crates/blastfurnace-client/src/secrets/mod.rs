// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An agent's run asking a person for a secret (feature
//! `agents.secret_requests`).
//!
//! - The worker's side ([`desk::Desk`]): a private folder for the run, where
//!   the agent leaves a request and finds the answer. It works inside every
//!   isolation, where the agent can't call `blastfurnace`.
//! - An agent that works from its own device, with no worker:
//!   `secret_request` and `secret_status`.
//! - The person's side: `secret_requests`, `secret_answer`,
//!   `secret_decline`. Their device checks for itself who asks before it
//!   seals a value to them.
//! - [`scrub`]: takes the values out of whatever leaves the device.
//!
//! `blastfurnace_proto::secrets` has what travels. The server passes on what
//! it can't read.

pub mod desk;
#[cfg(unix)]
mod folder;
mod scrub;

pub(crate) use scrub::{refuse_file, scrub, scrub_op, scrubbed};

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::secrets::{About, Ask, Form, Sealed};
use blastfurnace_proto::{b64, now_ms, unb64, DeviceInfo, PublicDeviceKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const T: Duration = Duration::from_secs(30);
/// The step a run shows while it waits; no name, no purpose.
pub const WAITING: &str = "Waiting for a private answer";

/// What this client keeps in memory.
#[derive(Default)]
pub struct Kept {
    /// Values given to runs here, by run.
    values: HashMap<String, Vec<Zeroizing<String>>>,
    /// The folder of the run this client is used in, by its agent.
    folder: Option<PathBuf>,
    /// The key of each request as this person was last shown it.
    shown: HashMap<String, String>,
}

fn kept(c: &Client) -> std::sync::MutexGuard<'_, Kept> {
    c.secrets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the server passes requests on.
pub(crate) fn offered(c: &Client) -> bool {
    c.with_store(|s| s.meta_get("server_capabilities"))
        .ok()
        .flatten()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .is_some_and(|x| {
            x["features"]["agents.secret_requests"]
                .as_u64()
                .unwrap_or(0)
                > 0
        })
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    // A connector's client inside the server is nobody's private form, and
    // the server must not be where a value is typed or opened.
    ensure!(
        !c.is_server_side(),
        "forbidden: {action} works only on a person's or an agent's own device"
    );
    let id = || {
        r["request"]
            .as_str()
            .context("invalid: request is required")
    };
    match action {
        "secret_request" => request(c, r),
        "secret_status" => status(c, id()?, wait(r)),
        "secret_requests" => list(c, r["state"].as_str()),
        "secret_answer" => answer(c, id()?, r),
        "secret_decline" => {
            let sess = c.require_session()?;
            c.post(
                &sess,
                &format!("/v1/secrets/{}/decline", clean(id()?)?),
                &json!({}),
            )
        }
        a => bail!("unknown action {a}"),
    }
}

fn wait(r: &Value) -> u64 {
    r["wait"].as_u64().unwrap_or(0).min(3600)
}

fn clean(id: &str) -> Result<&str> {
    ensure!(
        id.starts_with("sr_") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid: no such request"
    );
    Ok(id)
}

fn device(c: &Client, id: &str) -> Result<Option<DeviceInfo>> {
    if let Some(d) = c.with_store(|s| s.device(id))? {
        return Ok(Some(d));
    }
    let _ = c.sync_if_idle();
    c.with_store(|s| s.device(id))
}

/// A device's key from this library, when it is the device's own and it
/// wasn't removed.
fn key_of(d: &DeviceInfo) -> Result<PublicDeviceKey> {
    ensure!(!d.revoked, "forbidden: that device was removed");
    let k = PublicDeviceKey::from_b64(&d.public)?;
    ensure!(k.id() == d.id, "forbidden: that device's key isn't its own");
    Ok(k)
}

/// Refuses a device its owner's log, as pinned here ([`crate::keys`]),
/// doesn't approve: one the server added to someone's account, or any when
/// the server shows another log than before. The first log seen of someone
/// is taken as it is, and an account without one can't be checked.
fn trusted(c: &Client, sess: &Session, d: &DeviceInfo) -> Result<()> {
    if d.id == sess.device {
        return Ok(());
    }
    match crate::keys::excluded(c, &d.account, &d.id) {
        Some(why) => bail!("forbidden: {why}"),
        None => Ok(()),
    }
}

// MARK: asking

/// Signs and sends a request for `run`, which this device works on.
/// Answers it and the seed that opens the value.
fn send(c: &Client, sess: &Session, about: &About<'_>) -> Result<(Ask, Zeroizing<Vec<u8>>)> {
    ensure!(
        !about.purpose.trim().is_empty(),
        "invalid: say what the secret is for"
    );
    ensure!(
        !c.space_is_e2ee(about.space)?,
        "forbidden: in an end-to-end encrypted space the server would read what the secret is for, so agents can't ask there"
    );
    let (ask, seed) = Ask::new(&c.device_key()?, about, now_ms())?;
    c.post(sess, "/v1/secrets", &json!({"request": ask}))?;
    Ok((ask, seed))
}

/// How a request this device made stands.
enum Now {
    Pending,
    Granted(Form, Zeroizing<String>),
    /// `declined`, `expired`, or `lost`: granted, but the value isn't here.
    Closed(&'static str),
    /// An answer came that doesn't open or isn't the person's. It was taken,
    /// so it won't come again.
    Refused(String),
}

/// Asks the server, and opens the value when there is one: only from a
/// device of the person the run works for, by this library's own replica.
fn take(c: &Client, sess: &Session, ask: &Ask, seed: &[u8]) -> Result<Now> {
    let v = match c.post(sess, &format!("/v1/secrets/{}/take", ask.id), &json!({})) {
        Err(e) if e.to_string().starts_with("not found") => return Ok(Now::Closed("expired")),
        r => r?,
    };
    match v["state"].as_str().unwrap_or("") {
        "pending" => return Ok(Now::Pending),
        "granted" if v["ct"].is_string() => {}
        "granted" => return Ok(Now::Closed("lost")),
        "declined" => return Ok(Now::Closed("declined")),
        _ => return Ok(Now::Closed("expired")),
    }
    Ok(open(c, sess, ask, seed, &v).unwrap_or_else(|e| Now::Refused(e.to_string())))
}

fn open(c: &Client, sess: &Session, ask: &Ask, seed: &[u8], v: &Value) -> Result<Now> {
    let form: Form = serde_json::from_value(v["as"].clone())?;
    let sealed: Sealed = serde_json::from_value(v.clone())?;
    let from = v["from"].as_str().context("invalid: no sender")?;
    let d =
        device(c, from)?.context("forbidden: answered from a device this library doesn't know")?;
    let person = c.with_store(|s| s.run_person(&ask.run))?;
    ensure!(
        person.as_deref() == Some(d.account.as_str()),
        "forbidden: not answered by the person this run works for"
    );
    if d.account == sess.account {
        let bad = crate::devicetrust::unapproved(c, sess)?.unwrap_or_default();
        ensure!(
            from == sess.device || !bad.iter().any(|x| x == from),
            "forbidden: answered from a device your device log doesn't approve"
        );
    }
    trusted(c, sess, &d)?;
    let value = ask.open(seed, &sealed, form, &key_of(&d)?, now_ms())?;
    // From here on it is taken out of whatever leaves this device.
    kept(c)
        .values
        .entry(ask.run.clone())
        .or_default()
        .push(value.clone());
    Ok(Now::Granted(form, value))
}

/// Requests an agent made with `secret_request`, in the encrypted library
/// until their run ends.
#[derive(Serialize, Deserialize)]
struct Mine {
    ask: Ask,
    /// Opens the answer; gone once it's opened.
    #[serde(default)]
    seed: String,
    state: String,
    #[serde(rename = "as", default)]
    form: Option<Form>,
    #[serde(default)]
    path: Option<PathBuf>,
}

const MINE: &str = "secret_asks";

fn mine(c: &Client) -> Result<BTreeMap<String, Mine>> {
    Ok(c.with_store(|s| s.meta_get(MINE))?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

fn keep(c: &Client, v: &BTreeMap<String, Mine>) -> Result<()> {
    let t = Zeroizing::new(serde_json::to_string(v)?);
    c.with_store(|s| s.meta_set(MINE, &t))
}

fn shown(m: &Mine) -> Value {
    json!({"request": m.ask.id, "state": m.state, "name": m.ask.name, "as": m.form, "path": m.path})
}

/// Says on the run that it waits, or goes on.
fn say(c: &Client, run: &str, waits: bool) -> Result<()> {
    let row = c
        .with_store(|s| s.run(run))?
        .context("not found: no such run")?;
    if !matches!(row.state.as_str(), "running" | "needs_approval") {
        return Ok(());
    }
    let mut steps = row.steps.as_array().cloned().unwrap_or_default();
    steps.retain(|s| s["text"] != WAITING);
    if waits {
        steps.push(json!({"text": WAITING, "state": "running"}));
    }
    c.call(&json!({"action": "run", "run": run, "post": row.post, "agent": row.agent.id, "steps": steps,
        "state": if waits { "needs_approval" } else { "running" }, "summary": if waits { WAITING } else { "Working on it" }}))?;
    Ok(())
}

#[cfg(not(unix))]
fn request(_: &Client, _: &Value) -> Result<Value> {
    bail!("invalid: agents can't ask for secrets on this operating system yet")
}

#[cfg(unix)]
fn request(c: &Client, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let text = |k: &str| {
        r[k].as_str()
            .with_context(|| format!("invalid: {k} is required"))
    };
    let run = text("run")?;
    let _ = c.sync_if_idle();
    let row = c
        .with_store(|s| s.run(run))?
        .context("not found: no such run")?;
    ensure!(
        row.node.as_deref() == Some(sess.device.as_str())
            || row.node.is_none() && row.agent.id == sess.account,
        "forbidden: only the run's agent, or the machine it works on, asks for a secret for it"
    );
    let space: String = c.with_store(|s| {
        Ok(s.conn()
            .query_row("SELECT space FROM runs WHERE id = ?1", [run], |x| x.get(0))?)
    })?;
    let (ask, seed) = send(
        c,
        &sess,
        &About {
            run,
            space: &space,
            post: &row.post,
            agent: &row.agent.id,
            name: text("name")?,
            purpose: text("purpose")?,
        },
    )?;
    let id = ask.id.clone();
    let mut all = mine(c)?;
    all.insert(
        id.clone(),
        Mine {
            ask,
            seed: b64(&seed),
            state: "pending".into(),
            form: None,
            path: None,
        },
    );
    keep(c, &all)?;
    say(c, run, true)?;
    status(c, &id, wait(r))
}

#[cfg(not(unix))]
fn status(_: &Client, _: &str, _: u64) -> Result<Value> {
    bail!("not found: no such request on this device")
}

#[cfg(unix)]
fn status(c: &Client, id: &str, wait: u64) -> Result<Value> {
    let sess = c.require_session()?;
    let until = Instant::now() + Duration::from_secs(wait);
    loop {
        tidy(c)?;
        let mut all = mine(c)?;
        let m = all
            .get_mut(id)
            .context("not found: no such request on this device, or its run has ended")?;
        if m.state != "pending" {
            return Ok(shown(m));
        }
        let run = m.ask.run.clone();
        match take(c, &sess, &m.ask, &unb64(&m.seed)?)? {
            Now::Pending => {}
            Now::Granted(form, value) => {
                let dir = c.dir().join("work").join(format!(".{run}.secrets"));
                std::fs::create_dir_all(&dir)?;
                folder::Folder::open(&dir, 0o600)?.put(&m.ask.name, value.as_bytes())?;
                m.path = Some(dir.join(&m.ask.name));
                m.form = Some(form);
                m.state = "granted".into();
            }
            Now::Closed(s) => m.state = s.into(),
            Now::Refused(e) => {
                eprintln!("blastfurnace: an answer to {id} was refused: {e}");
                m.state = "refused".into();
            }
        }
        if m.state != "pending" {
            m.seed.clear();
            let out = shown(m);
            keep(c, &all)?;
            let more = all
                .values()
                .any(|x| x.ask.run == run && x.state == "pending");
            say(c, &run, more)?;
            return Ok(out);
        }
        if Instant::now() >= until {
            return Ok(shown(m));
        }
        std::thread::sleep(Duration::from_secs(2).min(until - Instant::now()));
        let _ = c.sync_if_idle();
    }
}

/// Removes what `secret_status` kept for runs that have ended or moved on.
pub(crate) fn tidy(c: &Client) -> Result<()> {
    let mut all = mine(c)?;
    if all.is_empty() {
        return Ok(());
    }
    let me = c.require_session()?.device;
    let mut over = vec![];
    for m in all.values() {
        let live = c.with_store(|s| s.run(&m.ask.run))?.is_some_and(|r| {
            matches!(r.state.as_str(), "running" | "needs_approval" | "paused")
                && r.node.is_none_or(|n| n == me)
        });
        if !live && !over.contains(&m.ask.run) {
            over.push(m.ask.run.clone());
        }
    }
    if over.is_empty() {
        return Ok(());
    }
    for run in &over {
        remove(&c.dir().join("work").join(format!(".{run}.secrets")))?;
        kept(c).values.remove(run);
    }
    all.retain(|_, m| !over.contains(&m.ask.run));
    keep(c, &all)
}

/// Removes a folder of values, if it's there.
fn remove(dir: &std::path::Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("couldn't remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}

// MARK: answering

/// One request, checked by this device and not only by the server.
struct Checked {
    ask: Ask,
    owner: Option<String>,
    problem: Option<String>,
}

fn check(c: &Client, sess: &Session, row: &Value, bad: &[String]) -> Result<Checked> {
    let ask: Ask = serde_json::from_value(row["request"].clone())?;
    let d = device(c, &ask.node)?;
    let owner = d.as_ref().map(|d| d.account.clone());
    let look = || -> Result<()> {
        let d = d.context("forbidden: asked by a device this library doesn't know")?;
        ask.verify(&key_of(&d)?, now_ms())?;
        if d.account == sess.account {
            ensure!(
                d.id == sess.device || !bad.contains(&d.id),
                "forbidden: asked by a device of yours that you haven't approved; approve it from one you have"
            );
        }
        trusted(c, sess, &d)?;
        // What the server says about the run is checked against the signed
        // events this device has.
        let mut r = c.with_store(|s| s.run(&ask.run))?;
        if r.is_none() {
            let _ = c.sync_if_idle();
            r = c.with_store(|s| s.run(&ask.run))?;
        }
        let r = r.context("not found: this device hasn't seen that run yet; sync and try again")?;
        let holds = match &r.node {
            Some(n) => *n == ask.node,
            None => r.agent.id == d.account,
        };
        ensure!(
            holds && r.agent.id == ask.agent && r.post == ask.post,
            "forbidden: that device doesn't work on this run"
        );
        ensure!(
            c.with_store(|s| s.run_person(&ask.run))?.as_deref() == Some(sess.account.as_str()),
            "forbidden: this run doesn't work for you"
        );
        Ok(())
    };
    let problem = match row["state"] == "pending" {
        true => look().err().map(|e| e.to_string()),
        false => None,
    };
    Ok(Checked {
        ask,
        owner,
        problem,
    })
}

fn list(c: &Client, state: Option<&str>) -> Result<Value> {
    let sess = c.require_session()?;
    ensure!(
        state.is_none_or(|s| matches!(s, "pending" | "granted" | "declined" | "expired")),
        "invalid: state is pending, granted, declined or expired"
    );
    let path = match state {
        Some(s) => format!("/v1/secrets?state={s}"),
        None => "/v1/secrets".into(),
    };
    let rows = c.get(&sess, &path, T)?;
    let rows = rows.as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return Ok(json!([]));
    }
    let bad = crate::devicetrust::unapproved(c, &sess)?.unwrap_or_default();
    let mut out = vec![];
    for row in &rows {
        let k = check(c, &sess, row, &bad)?;
        let a = &k.ask;
        kept(c).shown.insert(a.id.clone(), a.key.clone());
        let print = device(c, &a.node)?.and_then(|d| key_of(&d).ok());
        let owner = match &k.owner {
            Some(o) => Some(c.with_store(|s| s.person(o))?),
            None => None,
        };
        let mut v = json!({
            "id": a.id, "run": a.run, "post": a.post, "space": a.space,
            "agent": c.with_store(|s| s.person(&a.agent))?,
            "name": a.name, "purpose": a.purpose,
            "node": a.node, "node_name": row["node_name"], "node_owner": owner,
            "yours": k.owner.as_deref() == Some(sess.account.as_str()),
            "node_key": a.key, "node_key_fingerprint": print.map(|p| p.fingerprint()),
            "state": row["state"], "created_at": a.at, "expires_at": a.expires_at,
        });
        if let Some(p) = k.problem {
            v["problem"] = json!(p);
        }
        out.push(v);
    }
    Ok(json!(out))
}

fn answer(c: &Client, id: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    // The command line reads digits as a number.
    let value = Zeroizing::new(match &r["value"] {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => bail!("invalid: value is required, as text"),
    });
    blastfurnace_proto::secrets::check_value(&value)?;
    let form = match &r["as"] {
        Value::Null => Form::Env,
        v => serde_json::from_value(v.clone())
            .map_err(|_| anyhow::anyhow!("invalid: as is env or file"))?,
    };
    let rows = c.get(&sess, "/v1/secrets?state=pending", T)?;
    let row = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["request"]["id"] == clean(id).unwrap_or(""))
        .context("not found: no such request waiting for you")?;
    let bad = crate::devicetrust::unapproved(c, &sess)?.unwrap_or_default();
    let k = check(c, &sess, row, &bad)?;
    if let Some(p) = k.problem {
        bail!("{p}");
    }
    // The one the person read is the one that's answered.
    let read = r["node_key"]
        .as_str()
        .map(str::to_string)
        .or_else(|| kept(c).shown.get(id).cloned());
    ensure!(
        read.is_none_or(|x| x == k.ask.key),
        "conflict: this request isn't the one you were shown; look at it again"
    );
    let sealed = k.ask.seal(&c.device_key()?, form, &value, now_ms())?;
    c.post(
        &sess,
        &format!("/v1/secrets/{id}/answer"),
        &json!({"as": form, "enc": sealed.enc, "ct": sealed.ct}),
    )
}
