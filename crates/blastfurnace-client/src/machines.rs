// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Searching your other machines (feature `machines.search`), for what the
//! server doesn't have: code in folders you share, and your conversations
//! with coding agents.
//!
//! Nothing is shared until a person turns it on at the machine itself
//! (`machine_search_set`), and each of their other devices must be allowed
//! there once, by a code both show. The machine then answers questions
//! ([`serve`], beside `blastfurnace worker`; or an app, with
//! `machine_search_next` and `machine_search_answer`). `machine_search` asks
//! the others and says, for each, what it answered or why it didn't.
//!
//! Questions and answers are sealed between the two machines
//! (`blastfurnace_proto::machines`): the server passes them on unread.

use crate::{Client, Session};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::machines::{
    for_prompt, open_answer, pair_code, Ask, Jobs, Offer, Question, Sealed,
};
use blastfurnace_proto::{b64, new_id, now_ms, unb64, PublicDeviceKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const T: Duration = Duration::from_secs(30);
const FILE: &str = "machine_search.json";
const DAY: i64 = 86_400_000;
/// How long a machine may look before it answers with what it has.
const BUDGET: Duration = Duration::from_secs(6);
/// How long a search waits for machines unless told otherwise.
const WAIT: u64 = 10;
const MAX_HITS: usize = 50;
const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_QUERY: usize = 4000;
const MAX_SNIPPET: usize = 600;
/// Questions kept to answer, and ids kept to refuse a repeat.
const MAX_HELD: usize = 1000;

/// What this machine shares, in its Blastfurnace folder. Only a person at
/// the machine changes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    on: bool,
    /// What its owner calls this machine; empty for the device's name.
    name: String,
    /// Folders whose files may be searched.
    folders: Vec<PathBuf>,
    /// Coding-agent conversations too: those held in `folders`, or all.
    conversations: bool,
    all_conversations: bool,
    /// Where conversations are kept, when not in the usual places.
    #[serde(skip_serializing_if = "Option::is_none")]
    conversation_folders: Option<Vec<PathBuf>>,
    jobs: Jobs,
    allowed: Vec<Allowed>,
    /// Devices that asked and aren't allowed yet.
    pending: Vec<Allowed>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Allowed {
    device: String,
    #[serde(default)]
    name: String,
    at: i64,
}

fn load(c: &Client) -> Result<Config> {
    let p = c.dir().join(FILE);
    match std::fs::read_to_string(&p) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("reading {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

fn save(c: &Client, v: &Config) -> Result<()> {
    let p = c.dir().join(FILE);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, p)?;
    Ok(())
}

/// Questions this machine took and hasn't answered, and the ids of those it
/// has seen.
#[derive(Default)]
pub(crate) struct Held {
    asks: HashMap<String, (Ask, Instant)>,
    seen: HashMap<String, Instant>,
}

fn held(c: &Client) -> std::sync::MutexGuard<'_, Held> {
    c.machine_asks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "machine_search_status" => status(c),
        "machine_search_set" => set(c, r),
        "machine_search_allow" => allow(c, r),
        "machine_search_revoke" => revoke(c, r),
        "machine_search_here" => {
            let q = question(r)?;
            let (hits, partial) = look(&load(c)?, &q);
            Ok(json!({"hits": hits, "partial": partial}))
        }
        "machine_search_next" => {
            let wait = r["wait"].as_u64().unwrap_or(20).min(20);
            let asks = take(c, &c.require_session()?, wait)?;
            Ok(json!({"searches": asks.iter().map(|a| {
                let mut v = json!(a.question);
                v["id"] = json!(a.id);
                v["from"] = json!(a.from);
                v
            }).collect::<Vec<_>>()}))
        }
        "machine_search_answer" => {
            let id = r["search"]
                .as_str()
                .context("invalid: search is required")?;
            let hits = r["hits"].as_array().context("invalid: hits is a list")?;
            reply(
                c,
                &c.require_session()?,
                id,
                hits.clone(),
                r["partial"] == true,
            )
        }
        "machines" => machines(c),
        "machine_search" => search(c, r),
        a => bail!("unknown action {a}"),
    }
}

// MARK: this machine's switch

fn status(c: &Client) -> Result<Value> {
    let cfg = load(c)?;
    let me = c.device_key()?.public().id();
    let mut v = json!(cfg);
    for a in v["pending"].as_array_mut().into_iter().flatten() {
        let code = pair_code(a["device"].as_str().unwrap_or(""), &me);
        a["code"] = json!(code);
    }
    Ok(v)
}

fn folders(v: &Value) -> Result<Vec<PathBuf>> {
    v.as_array()
        .context("invalid: folders is a list")?
        .iter()
        .map(|f| {
            let p = PathBuf::from(f.as_str().context("invalid: folders are paths")?);
            ensure!(p.is_absolute(), "invalid: folders are absolute paths");
            let real =
                std::fs::canonicalize(&p).with_context(|| format!("not_found: {}", p.display()))?;
            ensure!(
                real.is_dir() && real.parent().is_some(),
                "invalid: {} isn't a folder that can be shared",
                p.display()
            );
            Ok(real)
        })
        .collect()
}

fn set(c: &Client, r: &Value) -> Result<Value> {
    let mut cfg = load(c)?;
    let flag = |k: &str, to: &mut bool| -> Result<()> {
        match &r[k] {
            Value::Null => {}
            Value::Bool(b) => *to = *b,
            _ => bail!("invalid: {k} is true or false"),
        }
        Ok(())
    };
    flag("on", &mut cfg.on)?;
    flag("conversations", &mut cfg.conversations)?;
    flag("all_conversations", &mut cfg.all_conversations)?;
    if let Some(n) = r["name"].as_str() {
        cfg.name = n.trim().to_string();
        ensure!(
            cfg.name.chars().count() <= 80 && !cfg.name.contains(char::is_control),
            "invalid: name is one line of at most 80 characters"
        );
    }
    if !r["folders"].is_null() {
        cfg.folders = folders(&r["folders"])?;
    }
    if !r["conversation_folders"].is_null() {
        cfg.conversation_folders = Some(folders(&r["conversation_folders"])?);
    }
    if !r["jobs"].is_null() {
        cfg.jobs = serde_json::from_value(r["jobs"].clone())
            .map_err(|_| anyhow::anyhow!("invalid: jobs is none, own or server"))?;
    }
    save(c, &cfg)?;
    if !cfg.on {
        // The machine keeps its word whatever the server hears.
        if let Some(sess) = c.session()? {
            let _ = c.delete(&sess, "/v1/machines/node");
        }
    }
    status(c)
}

/// `machine_search_allow {code}`: the 16 digits the other device shows.
fn allow(c: &Client, r: &Value) -> Result<Value> {
    // The command line reads `code=123456` as a number.
    let code: String = match &r["code"] {
        Value::Number(n) => n.to_string(),
        v => v.as_str().unwrap_or("").to_string(),
    }
    .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let me = c.device_key()?.public().id();
    let mut cfg = load(c)?;
    let i = cfg
        .pending
        .iter()
        .position(|p| pair_code(&p.device, &me) == code)
        .context("not found: no device is waiting here with that code; search from it first")?;
    let mut a = cfg.pending.remove(i);
    a.at = now_ms();
    cfg.allowed.retain(|x| x.device != a.device);
    cfg.allowed.push(a.clone());
    save(c, &cfg)?;
    Ok(json!({"allowed": a.device, "name": a.name}))
}

fn revoke(c: &Client, r: &Value) -> Result<Value> {
    let d = r["device"]
        .as_str()
        .context("invalid: device is required")?;
    let mut cfg = load(c)?;
    let before = cfg.allowed.len() + cfg.pending.len();
    cfg.allowed.retain(|a| a.device != d);
    cfg.pending.retain(|a| a.device != d);
    ensure!(
        cfg.allowed.len() + cfg.pending.len() < before,
        "not found: that device isn't allowed here"
    );
    save(c, &cfg)?;
    Ok(json!({"revoked": d}))
}

// MARK: this machine answering

/// This machine's offer and the secrets that open questions sealed to it
/// (today's and the one before), kept in the encrypted library.
fn offer(c: &Client, cfg: &Config) -> Result<(Offer, Vec<Vec<u8>>)> {
    const KEY: &str = "machine_search_offer";
    let me = c.device_key()?;
    let kept: Option<(Offer, Vec<String>)> = c
        .with_store(|s| s.meta_get(KEY))?
        .and_then(|t| serde_json::from_str(&t).ok());
    let now = now_ms();
    let (o, seeds) = match kept {
        Some((o, seeds))
            if o.jobs == cfg.jobs
                && o.name == cfg.name
                && o.device == me.public().id()
                && (0..DAY).contains(&(now - o.at)) =>
        {
            (o, seeds)
        }
        old => {
            let (o, seed) = Offer::new(&me, &cfg.name, cfg.jobs, now);
            let mut seeds = vec![b64(&seed)];
            seeds.extend(old.and_then(|(_, s)| s.into_iter().next()));
            c.with_store(|s| s.meta_set(KEY, &serde_json::to_string(&(&o, &seeds))?))?;
            (o, seeds)
        }
    };
    let seeds = seeds.iter().map(|s| unb64(s)).collect::<Result<_>>()?;
    Ok((o, seeds))
}

/// Waits for questions, answers the ones this machine refuses, and returns
/// the rest.
fn take(c: &Client, sess: &Session, wait: u64) -> Result<Vec<Ask>> {
    let cfg = load(c)?;
    ensure!(
        cfg.on,
        "invalid: this machine doesn't share its search; turn it on with machine_search_set"
    );
    let (o, seeds) = offer(c, &cfg)?;
    let work = c.post(
        sess,
        "/v1/machines/node",
        &json!({"offer": o, "wait": wait}),
    )?;
    let mut out = vec![];
    for a in work["asks"].as_array().into_iter().flatten() {
        let ask = match check(c, a, &seeds, &o.device) {
            Ok(x) => x,
            Err(e) => {
                // Nothing to answer with: it can't be opened or trusted.
                eprintln!("blastfurnace: a search from another machine was refused: {e:#}");
                continue;
            }
        };
        // Read again: the switch may have changed while this waited.
        match may(c, &ask) {
            Ok(()) => {
                let mut h = held(c);
                h.asks
                    .retain(|_, (_, t)| t.elapsed() < Duration::from_secs(120));
                if h.asks.len() < MAX_HELD {
                    h.asks.insert(ask.id.clone(), (ask.clone(), Instant::now()));
                    out.push(ask);
                }
            }
            Err(body) => {
                let sealed = ask.answer(&c.device_key()?, body)?;
                let _ = c.post(
                    sess,
                    &format!("/v1/machines/search/{}/answer", ask.id),
                    &json!(sealed),
                );
            }
        }
    }
    Ok(out)
}

fn device(c: &Client, id: &str) -> Result<Option<blastfurnace_proto::DeviceInfo>> {
    if let Some(d) = c.with_store(|s| s.device(id))? {
        return Ok(Some(d));
    }
    // A device this library hasn't heard of yet.
    let _ = c.sync_if_idle();
    c.with_store(|s| s.device(id))
}

/// Opens a question and checks who signed it, and that it's new.
fn check(c: &Client, a: &Value, seeds: &[Vec<u8>], me: &str) -> Result<Ask> {
    let id = a["id"].as_str().context("invalid: no id")?;
    let from = a["from"].as_str().context("invalid: no sender")?;
    let sealed: Sealed = serde_json::from_value(a.clone())?;
    let d = device(c, from)?.context("not found: from a device this library doesn't know")?;
    ensure!(!d.revoked, "forbidden: from a device that was removed");
    let key = PublicDeviceKey::from_b64(&d.public)?;
    ensure!(
        key.id() == from,
        "forbidden: that device's key isn't its own"
    );
    let mut last = anyhow::anyhow!("invalid: no key");
    for seed in seeds {
        match Ask::open(&sealed, seed, id, &key, me, now_ms()) {
            Ok(ask) => {
                let mut h = held(c);
                h.seen
                    .retain(|_, t| t.elapsed() < Duration::from_secs(15 * 60));
                ensure!(h.seen.len() < 10 * MAX_HELD, "busy: too many searches");
                ensure!(
                    h.seen.insert(id.into(), Instant::now()).is_none(),
                    "forbidden: this question was already answered"
                );
                return Ok(ask);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Whether the run is one this person asked for and still under way, on
/// `node` when given.
fn my_run(c: &Client, me: &str, run: &str, node: Option<&str>) -> Result<bool> {
    for attempt in 0..10 {
        if let Some(r) = c.with_store(|s| s.run(run))? {
            return Ok(r.requested_by.id == me
                && matches!(r.state.as_str(), "queued" | "running")
                && node.is_none_or(|n| r.node.as_deref() == Some(n)));
        }
        // It may have been asked for a moment ago. Another thread's sync
        // may be the one that brings it.
        if attempt == 0 {
            let _ = c.sync_if_idle();
        } else {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    Ok(false)
}

/// A device's name as one short line, or nothing.
fn label(name: &str) -> Option<String> {
    let n: String = name
        .chars()
        .filter(|c| {
            // Nor marks that turn or hide the text around them.
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .take(80)
        .collect();
    let n = n.trim();
    (!n.is_empty()).then(|| n.to_string())
}

/// Whether this machine answers the question; if not, the answer that says
/// why.
fn may(c: &Client, ask: &Ask) -> std::result::Result<(), Value> {
    let no = |why: &str| Err(json!({"state": "refused", "reason": why}));
    let inner = || -> Result<std::result::Result<(), Value>> {
        let mut cfg = load(c)?;
        if !cfg.on {
            return Ok(no("This machine stopped sharing its search."));
        }
        let me = c.require_session()?.account;
        let d = c
            .with_store(|s| s.device(&ask.from))?
            .context("no such device")?;
        let q = &ask.question;
        if d.account != me {
            // Only the server itself, for a run this person asked for.
            let bot = c.with_store(|s| s.account_by_handle("furnace"))?;
            if bot.is_none_or(|b| b.id != d.account) {
                return Ok(no("Only its owner can search this machine."));
            }
            if cfg.jobs != Jobs::Server || !q.agent {
                return Ok(no(
                    "This machine doesn't answer jobs that run on the server.",
                ));
            }
            let ok = match &q.run {
                Some(run) => my_run(c, &me, run, Some(&ask.from))?,
                None => false,
            };
            return Ok(if ok {
                Ok(())
            } else {
                no("That job isn't one its owner asked for.")
            });
        }
        if !cfg.allowed.iter().any(|a| a.device == ask.from) {
            // What the other device calls itself: a label, never proof.
            let name = label(q.name.as_deref().unwrap_or(""))
                .or_else(|| label(&d.name))
                .unwrap_or_default();
            if !cfg.pending.iter().any(|a| a.device == ask.from) {
                cfg.pending.push(Allowed {
                    device: ask.from.clone(),
                    name: name.clone(),
                    at: now_ms(),
                });
                let extra = cfg.pending.len().saturating_sub(20);
                cfg.pending.drain(..extra);
                save(c, &cfg)?;
            }
            let code = pair_code(&ask.from, &ask.to);
            eprintln!(
                "blastfurnace: {} asks to search this machine. If it shows the code {code}, allow it here with:\n    blastfurnace machine_search_allow code={code}",
                name
            );
            return Ok(Err(json!({"state": "needs_approval"})));
        }
        if q.agent && cfg.jobs == Jobs::None {
            return Ok(no("This machine doesn't answer agents' jobs."));
        }
        if let Some(run) = &q.run {
            if !my_run(c, &me, run, None)? {
                return Ok(no("That job isn't one its owner asked for."));
            }
        }
        Ok(Ok(()))
    };
    inner().unwrap_or_else(|e| {
        eprintln!("blastfurnace: machine search: {e:#}");
        no("This machine couldn't check the search.")
    })
}

/// What a hit may carry, cut to size and with secrets taken out.
fn clean(h: &Value) -> Value {
    let text = |k: &str, max: usize| {
        h[k].as_str().map(|t| {
            blastfurnace_proto::firewall::redact(t)
                .0
                .chars()
                .take(max)
                .collect::<String>()
        })
    };
    let mut out = json!({
        "kind": if h["kind"] == "conversation" { "conversation" } else { "code" },
        "title": text("title", 200).unwrap_or_default(),
        "path": text("path", 1000).unwrap_or_default(),
        "snippet": text("snippet", 2 * MAX_SNIPPET).unwrap_or_default(),
        "score": h["score"].as_f64().unwrap_or(0.0),
    });
    for k in ["source", "session", "branch"] {
        if let Some(t) = text(k, 200) {
            out[k] = json!(t);
        }
    }
    for k in ["line", "at"] {
        if h[k].is_i64() || h[k].is_u64() {
            out[k] = h[k].clone();
        }
    }
    out
}

/// Whether this machine shares a hit, whoever found it: an app's own index
/// may hold conversations the person didn't choose to share.
fn shares(cfg: &Config, h: &Value) -> bool {
    cfg.on
        && (h["kind"] != "conversation"
            || cfg.conversations
                && (cfg.all_conversations
                    || inside(h["path"].as_str().unwrap_or(""), &cfg.folders)))
}

fn reply(c: &Client, sess: &Session, id: &str, hits: Vec<Value>, partial: bool) -> Result<Value> {
    let (ask, _) = held(c)
        .asks
        .remove(id)
        .context("not found: no such search is waiting here")?;
    // Read again: the switches may have changed while it looked.
    let cfg = load(c)?;
    let limit = (ask.question.limit as usize).clamp(1, MAX_HITS);
    let given = hits.len();
    let hits: Vec<&Value> = hits.iter().filter(|h| shares(&cfg, h)).collect();
    let dropped = given - hits.len();
    let hits: Vec<Value> = hits.into_iter().take(limit).map(clean).collect();
    let sealed = ask.answer(
        &c.device_key()?,
        json!({"state": "answered", "hits": hits, "partial": partial}),
    )?;
    c.post(
        sess,
        &format!("/v1/machines/search/{id}/answer"),
        &json!(sealed),
    )?;
    Ok(json!({"answered": id, "dropped": dropped}))
}

/// Whether this machine is set to share its search.
pub fn is_on(c: &Client) -> bool {
    load(c).is_ok_and(|x| x.on)
}

/// Answers searches of this machine until sharing is turned off. Runs in
/// its own thread beside a worker's loop.
pub fn serve(c: &Client) -> Result<()> {
    while is_on(c) {
        let sess = c.require_session()?;
        match take(c, &sess, 20) {
            Ok(asks) => {
                for a in asks {
                    let (hits, partial) = look(&load(c)?, &a.question);
                    if let Err(e) = reply(c, &sess, &a.id, hits, partial) {
                        eprintln!("blastfurnace: machine search: {e:#}");
                    }
                }
            }
            Err(e) => {
                let m = format!("{e:#}");
                if m.contains("not found") || m.contains("404") {
                    bail!("this server can't pass searches between machines (feature machines.search)");
                }
                if m.starts_with("signed_out") {
                    return Err(e);
                }
                eprintln!("blastfurnace: machine search: {m}");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
    Ok(())
}

// MARK: looking on this machine

/// The words to find. For a sentence, the ones that carry meaning: no short
/// or common ones, and runs of kanji or katakana from text without spaces.
fn terms(q: &Question) -> Vec<String> {
    const COMMON: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "have", "has", "was", "were", "are",
        "not", "but", "you", "your", "can", "could", "would", "should", "will", "what", "when",
        "where", "which", "why", "how", "who", "did", "does", "into", "about", "there", "their",
        "them", "then", "than", "some", "any", "all", "our", "out", "use", "please", "find",
        "look", "make", "need", "want", "like", "just", "also", "been", "its",
    ];
    let lower = q.query.to_lowercase();
    let mut out: Vec<String> = vec![];
    let mut add = |w: &str| {
        if !w.is_empty() && !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    };
    if !q.any {
        lower.split_whitespace().for_each(&mut add);
        out.truncate(12);
        return out;
    }
    #[derive(PartialEq, Clone, Copy)]
    enum Script {
        Word,
        Kanji,
        Katakana,
        Hangul,
        Other,
    }
    let script = |ch: char| match ch {
        '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '々' => Script::Kanji,
        '\u{30a1}'..='\u{30ff}' => Script::Katakana,
        '\u{ac00}'..='\u{d7a3}' => Script::Hangul,
        '\u{3040}'..='\u{309f}' => Script::Other,
        c if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/') => Script::Word,
        _ => Script::Other,
    };
    let (mut run, mut kind) = (String::new(), Script::Other);
    for ch in lower.chars().chain([' ']) {
        let k = script(ch);
        if k != kind {
            let w = run.trim_matches(|c: char| matches!(c, '-' | '.' | '/'));
            let long = match kind {
                Script::Word => w.chars().count() >= 3 && !COMMON.contains(&w),
                Script::Kanji | Script::Katakana | Script::Hangul => w.chars().count() >= 2,
                Script::Other => false,
            };
            if long {
                add(w);
            }
            run.clear();
            kind = k;
        }
        run.push(ch);
    }
    out.truncate(24);
    out
}

/// How many words must be there: all of them, or two of a sentence's.
fn needed(q: &Question, n: usize) -> usize {
    if q.any {
        n.min(2)
    } else {
        n
    }
}

/// The piece of `text` around the line with most of the words: (line from
/// 1, snippet).
fn snippet(text: &str, words: &[String]) -> (usize, String) {
    let lines: Vec<&str> = text.lines().collect();
    let best = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let l = l.to_lowercase();
            (words.iter().filter(|w| l.contains(*w)).count(), i)
        })
        .max_by_key(|(n, i)| (*n, std::cmp::Reverse(*i)))
        .map_or(0, |(_, i)| i);
    let from = best.saturating_sub(2);
    let piece: Vec<String> = lines[from.min(lines.len())..(best + 3).min(lines.len())]
        .iter()
        .map(|l| l.chars().take(240).collect())
        .collect();
    let out: String = piece.join("\n").chars().take(MAX_SNIPPET).collect();
    (best + 1, out)
}

/// Files that hold keys or passwords by their name are never searched.
fn secret_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with(".env")
        || n.starts_with("id_")
        || n.contains("credential")
        || n.contains("secret")
        || [
            ".pem",
            ".key",
            ".p8",
            ".p12",
            ".pfx",
            ".jks",
            ".kdbx",
            ".ppk",
            ".keychain-db",
            ".mobileprovision",
            ".tfstate",
            ".tfvars",
        ]
        .iter()
        .any(|x| n.ends_with(x))
}

/// Searches this machine within what `cfg` shares: (hits, best first;
/// whether time ran out first).
fn look(cfg: &Config, q: &Question) -> (Vec<Value>, bool) {
    let words = terms(q);
    if words.is_empty() {
        return (vec![], false);
    }
    let wants = |k: &str| q.kinds.is_empty() || q.kinds.iter().any(|x| x == k);
    let limit = (q.limit as usize).clamp(1, MAX_HITS);
    let mut hits: Vec<Value> = vec![];
    let mut partial = false;
    let both = wants("code") && cfg.conversations && wants("conversation");
    let budget = if both { BUDGET / 2 } else { BUDGET };
    if wants("code") {
        partial |= code(cfg, q, &words, Instant::now() + budget, &mut hits);
    }
    if cfg.conversations && wants("conversation") {
        partial |= conversations(cfg, q, &words, Instant::now() + budget, &mut hits);
    }
    hits.sort_by(|a, b| {
        let key = |h: &Value| (h["score"].as_f64().unwrap_or(0.0), h["at"].as_i64());
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(limit);
    (hits, partial)
}

fn modified(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

/// Files in the shared folders, without hidden ones, what Git ignores, what
/// links point to, and big or binary ones.
fn code(
    cfg: &Config,
    q: &Question,
    words: &[String],
    until: Instant,
    hits: &mut Vec<Value>,
) -> bool {
    let mut partial = false;
    for root in &cfg.folders {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A folder that can't be read (gone, or a sandboxed app that doesn't
        // hold it open) is said, not passed over; nor is a link that took
        // its place followed.
        if std::fs::canonicalize(root).ok().as_ref() != Some(root)
            || std::fs::read_dir(root).is_err()
        {
            partial = true;
            continue;
        }
        let walk = ignore::WalkBuilder::new(root)
            .follow_links(false)
            .require_git(false)
            .max_filesize(Some(MAX_FILE))
            .build();
        for e in walk.flatten() {
            if Instant::now() > until {
                return true;
            }
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let file = e.file_name().to_string_lossy().into_owned();
            if secret_name(&file) {
                continue;
            }
            let Ok(bytes) = std::fs::read(e.path()) else {
                continue;
            };
            if bytes[..bytes.len().min(8000)].contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            let shown = Path::new(&name).join(rel).display().to_string();
            let (low, low_path) = (text.to_lowercase(), shown.to_lowercase());
            let inside = words.iter().filter(|w| low.contains(*w)).count();
            let in_path = words.iter().filter(|w| low_path.contains(*w)).count();
            let any = words
                .iter()
                .filter(|w| low.contains(*w) || low_path.contains(*w))
                .count();
            if any < needed(q, words.len()) {
                continue;
            }
            let (line, piece) = if inside > 0 {
                snippet(&text, words)
            } else {
                (1, text.lines().take(3).collect::<Vec<_>>().join("\n"))
            };
            hits.push(json!({
                "kind": "code", "title": file, "path": shown, "line": line, "snippet": piece,
                "at": e.metadata().ok().map(|m| modified(&m)),
                "score": (any as f64 + 0.5 * in_path as f64) / words.len() as f64,
            }));
            // Keep the best few hundred, not everything in a big tree.
            if hits.len() > 2000 {
                hits.sort_by(|a, b| {
                    b["score"]
                        .as_f64()
                        .partial_cmp(&a["score"].as_f64())
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                hits.truncate(500);
            }
        }
    }
    partial
}

/// Conversations with coding agents, newest first: those held in a shared
/// folder, or all of them when the machine says so.
fn conversations(
    cfg: &Config,
    q: &Question,
    words: &[String],
    until: Instant,
    hits: &mut Vec<Value>,
) -> bool {
    let mut ask = json!({});
    if let Some(f) = &cfg.conversation_folders {
        ask["roots"] = json!(f);
    }
    let Ok(list) = crate::transcripts::list_action(&ask) else {
        return false;
    };
    for t in list["transcripts"].as_array().into_iter().flatten() {
        if Instant::now() > until {
            return true;
        }
        let Some(path) = t["path"].as_str() else {
            continue;
        };
        // Where it was held, from its first lines, before reading it all.
        let head = crate::transcripts::read_action(&json!({"path": path, "max_messages": 1}));
        let Ok(head) = head else { continue };
        let cwd = head["cwd"].as_str().unwrap_or("");
        if !cfg.all_conversations && !inside(cwd, &cfg.folders) {
            continue;
        }
        let Ok(v) =
            crate::transcripts::read_action(&json!({"path": path, "max_messages": 100_000}))
        else {
            continue;
        };
        let title = v["title"].as_str().unwrap_or("").to_string();
        let mut found = vec![false; words.len()];
        let low = title.to_lowercase();
        for (i, w) in words.iter().enumerate() {
            found[i] |= low.contains(w);
        }
        let mut best: (usize, Option<&Value>) = (0, None);
        for m in v["messages"].as_array().into_iter().flatten() {
            let low = m["text"].as_str().unwrap_or("").to_lowercase();
            let mut n = 0;
            for (i, w) in words.iter().enumerate() {
                if low.contains(w) {
                    found[i] = true;
                    n += 1;
                }
            }
            if n > best.0 {
                best = (n, Some(m));
            }
        }
        let n = found.iter().filter(|f| **f).count();
        if n < needed(q, words.len()) {
            continue;
        }
        let first = v["messages"].as_array().into_iter().flatten().next();
        let text = best
            .1
            .or(first)
            .map_or("", |m| m["text"].as_str().unwrap_or(""));
        let title = if title.is_empty() {
            first
                .and_then(|m| m["text"].as_str())
                .unwrap_or("Conversation")
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect()
        } else {
            title
        };
        let mut h = json!({
            "kind": "conversation", "title": title, "path": cwd, "snippet": snippet(text, words).1,
            "source": v["source"], "session": v["session"],
            "at": best.1.and_then(|m| m["at"].as_i64()).or(t["modified"].as_i64()),
            "score": n as f64 / words.len() as f64,
        });
        if v["branch"].is_string() {
            h["branch"] = v["branch"].clone();
        }
        hits.push(h);
    }
    list["truncated"] == true
}

/// Whether a conversation held in `cwd` was in a shared folder. The folder
/// may be gone, so links are resolved only when it's still there.
fn inside(cwd: &str, folders: &[PathBuf]) -> bool {
    let p = Path::new(cwd);
    if !p.is_absolute() || p.components().any(|c| c.as_os_str() == "..") {
        return false;
    }
    let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    folders.iter().any(|f| real.starts_with(f))
}

// MARK: asking the others

fn question(r: &Value) -> Result<Question> {
    let query = r["query"]
        .as_str()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .context("invalid: query is required")?;
    let kinds: Vec<String> = match &r["kinds"] {
        Value::Null => vec![],
        Value::String(s) => s
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        v => serde_json::from_value(v.clone())
            .map_err(|_| anyhow::anyhow!("invalid: kinds is a list"))?,
    };
    ensure!(
        kinds.iter().all(|k| k == "code" || k == "conversation"),
        "invalid: kinds are code and conversation"
    );
    Ok(Question {
        query: query.chars().take(MAX_QUERY).collect(),
        any: r["any"] == true,
        kinds,
        limit: r["limit"].as_u64().unwrap_or(20).clamp(1, MAX_HITS as u64) as u32,
        name: r["device_name"].as_str().and_then(label),
        agent: r["agent"] == true,
        run: r["run"].as_str().map(str::to_string),
    })
}

fn machines(c: &Client) -> Result<Value> {
    let sess = c.require_session()?;
    let list = c.get(&sess, "/v1/machines", T)?;
    Ok(json!(list
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| json!({
            "machine": m["device"], "name": m["name"], "online": m["online"],
            "seen_at": m["seen_at"], "jobs": m["offer"]["jobs"],
            "this": m["device"] == sess.device.as_str(),
        }))
        .collect::<Vec<_>>()))
}

/// Phones and tablets only search when the person does: no agent works
/// there, so one that asks isn't what it says.
fn person_only(q: &Question, phone: bool) -> Result<()> {
    ensure!(
        !(phone && q.agent),
        "forbidden: on a phone or tablet only a person can search other machines"
    );
    Ok(())
}

fn search(c: &Client, r: &Value) -> Result<Value> {
    let mut q = question(r)?;
    // Inside an agent's run on this machine (`blastfurnace` called by the
    // agent), it is that run's question, whatever it says.
    if let Some(run) = std::env::var("BLASTFURNACE_RUN")
        .ok()
        .filter(|x| !x.is_empty())
    {
        q.agent = true;
        q.run = Some(run);
    }
    person_only(&q, cfg!(any(target_os = "ios", target_os = "android")))?;
    let only: Option<Vec<String>> = match &r["machines"] {
        Value::Null => None,
        Value::String(s) => Some(s.split(',').map(|x| x.trim().to_string()).collect()),
        v => Some(
            serde_json::from_value(v.clone())
                .map_err(|_| anyhow::anyhow!("invalid: machines is a list"))?,
        ),
    };
    let wait = r["wait"].as_u64().unwrap_or(WAIT).clamp(1, 30);
    ask_all(c, q, only.as_deref(), Duration::from_secs(wait))
}

fn ask_all(c: &Client, q: Question, only: Option<&[String]>, wait: Duration) -> Result<Value> {
    let sess = c.require_session()?;
    if let Some(run) = &q.run {
        ensure!(
            my_run(c, &sess.account, run, None)?,
            "forbidden: an agent may search your other machines only in a run you asked for"
        );
    }
    let key = c.device_key()?;
    let me = key.public().id();
    let id = new_id("ms");
    let now = now_ms();
    let list = c.get(&sess, "/v1/machines", T)?;
    // Where you keep a device log, only machines it approves are asked: a
    // device the server added to your account on its own isn't one of them.
    let unapproved = crate::devicetrust::unapproved(c, &sess).unwrap_or(None);
    let mut rows: Vec<Value> = vec![];
    // By machine: its row, its key and the seed that opens its answer.
    let mut open: HashMap<String, (usize, PublicDeviceKey, Vec<u8>)> = HashMap::new();
    let mut to: Vec<Value> = vec![];
    for m in list.as_array().into_iter().flatten() {
        let (d, name) = (
            m["device"].as_str().unwrap_or(""),
            m["name"].as_str().unwrap_or(""),
        );
        if d == me || only.is_some_and(|o| !o.iter().any(|x| x == d || x == name)) {
            continue;
        }
        let mut row = json!({"machine": d, "name": name, "state": "asleep", "hits": 0, "seen_at": m["seen_at"]});
        if m["online"] == true {
            // Its own key, from this library's directory, must have signed
            // the offer.
            let sealed = (|| -> Result<_> {
                let dev =
                    device(c, d)?.context("not found: a machine this library doesn't know")?;
                ensure!(
                    dev.account == sess.account && !dev.revoked,
                    "forbidden: not one of your machines"
                );
                ensure!(
                    unapproved.as_ref().is_none_or(|u| !u.iter().any(|x| x == d)),
                    "forbidden: your device log doesn't approve this machine; approve it by pairing from a device you trust"
                );
                let public = PublicDeviceKey::from_b64(&dev.public)?;
                let offer: Offer = serde_json::from_value(m["offer"].clone())?;
                ensure!(offer.device == d, "forbidden: another machine's offer");
                offer.verify(&public, now)?;
                let (s, seed) = Ask::seal(&key, &offer, &id, q.clone(), now)?;
                Ok((public, s, seed))
            })();
            match sealed {
                Ok((public, s, seed)) => {
                    row["state"] = json!("no_answer");
                    open.insert(d.to_string(), (rows.len(), public, seed));
                    to.push(json!({"device": d, "enc": s.enc, "ct": s.ct}));
                }
                Err(e) => {
                    row["state"] = json!("refused");
                    row["reason"] = json!(format!("{e:#}"));
                }
            }
        }
        rows.push(row);
    }
    let mut hits: Vec<Value> = vec![];
    if !to.is_empty() {
        c.post(&sess, "/v1/machines/search", &json!({"id": id, "to": to}))?;
        let until = Instant::now() + wait;
        while Instant::now() < until {
            let left = until
                .saturating_duration_since(Instant::now())
                .as_secs()
                .clamp(1, 20);
            let got = c.get(
                &sess,
                &format!("/v1/machines/search/{id}?wait={left}"),
                Duration::from_secs(left + 15),
            )?;
            for a in got["answers"].as_array().into_iter().flatten() {
                let d = a["device"].as_str().unwrap_or("");
                let Some((i, public, seed)) = open.remove(d) else {
                    continue;
                };
                let row = &mut rows[i];
                let body = serde_json::from_value::<Sealed>(a.clone())
                    .map_err(anyhow::Error::from)
                    .and_then(|s| open_answer(&s, &seed, &id, &public, &me));
                let body = match body {
                    Ok(b) => b,
                    Err(e) => {
                        row["state"] = json!("refused");
                        row["reason"] = json!(format!("{e:#}"));
                        continue;
                    }
                };
                let state = body["state"]
                    .as_str()
                    .filter(|s| matches!(*s, "answered" | "needs_approval"))
                    .unwrap_or("refused");
                row["state"] = json!(state);
                if state == "needs_approval" {
                    // Worked out here, never taken from the answer.
                    row["code"] = json!(pair_code(&me, d));
                }
                if let Some(why) = body["reason"].as_str() {
                    row["reason"] = json!(why);
                }
                if state == "answered" {
                    let found = body["hits"].as_array().cloned().unwrap_or_default();
                    row["hits"] = json!(found.len());
                    row["partial"] = json!(body["partial"] == true);
                    for h in found.iter().take(MAX_HITS) {
                        let mut h = clean(h);
                        h["machine"] = json!(d);
                        h["machine_name"] = row["name"].clone();
                        hits.push(h);
                    }
                }
            }
            if got["waiting"].as_array().is_none_or(|w| w.is_empty()) {
                break;
            }
        }
    }
    hits.sort_by(|a, b| {
        let k = |h: &Value| (h["score"].as_f64().unwrap_or(0.0), h["at"].as_i64());
        k(b).partial_cmp(&k(a)).unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(q.limit as usize);
    Ok(json!({"hits": hits, "machines": rows}))
}

/// For a run about to start on this machine: what its asker's other
/// machines know about the ask, as text for the agent's prompt. Only for a
/// run this machine's owner asked for; empty otherwise, or when nothing was
/// found or no machine answers jobs.
pub fn for_run(c: &Client, run: &Value, detail: &Value) -> String {
    let inner = || -> Result<String> {
        let sess = c.require_session()?;
        if run["requested_by"]["id"] != sess.account.as_str() {
            return Ok(String::new());
        }
        let others = c.get(&sess, "/v1/machines", T)?;
        let any = others.as_array().into_iter().flatten().any(|m| {
            m["online"] == true
                && m["device"] != sess.device.as_str()
                && matches!(m["offer"]["jobs"].as_str(), Some("own" | "server"))
        });
        if !any {
            return Ok(String::new());
        }
        let ask = detail["comments"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|cm| cm["id"].is_string() && cm["id"] == run["request_comment"])
            .and_then(|cm| cm["body"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                format!(
                    "{}\n{}",
                    detail["card"]["title"].as_str().unwrap_or(""),
                    detail["body"].as_str().unwrap_or("")
                )
            });
        let q = Question {
            query: ask.chars().take(MAX_QUERY).collect(),
            any: true,
            kinds: vec![],
            limit: 5,
            name: None,
            agent: true,
            run: run["id"].as_str().map(str::to_string),
        };
        let r = ask_all(c, q, None, Duration::from_secs(12))?;
        let mut by: Vec<(String, Value)> = vec![];
        for h in r["hits"].as_array().into_iter().flatten() {
            let name = h["machine_name"].as_str().unwrap_or("").to_string();
            by.push((name, json!({"hits": [h]})));
        }
        Ok(for_prompt(&by))
    };
    inner().unwrap_or_else(|e| {
        eprintln!("blastfurnace: couldn't search the other machines for this run: {e:#}");
        String::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_gives_its_telling_words() {
        let q = |s: &str| Question {
            query: s.into(),
            any: true,
            ..Default::default()
        };
        assert_eq!(
            terms(&q(
                "@builder How did we fix the flaky login test in auth.rs?"
            )),
            ["builder", "fix", "flaky", "login", "test", "auth.rs"]
        );
        assert_eq!(
            terms(&q("前回のログイン問題を直した方法は？")),
            ["前回", "ログイン", "問題", "方法"]
        );
    }

    #[test]
    fn no_agent_searches_from_a_phone() {
        let mut q = question(&json!({"query": "glaze", "agent": true})).unwrap();
        assert!(person_only(&q, true).is_err());
        assert!(person_only(&q, false).is_ok());
        q.agent = false;
        assert!(person_only(&q, true).is_ok());
    }

    #[test]
    fn files_that_hold_secrets_are_known_by_name() {
        for n in [
            ".env",
            ".env.local",
            "server.pem",
            "id_ed25519",
            "AuthKey.p8",
        ] {
            assert!(secret_name(n), "{n}");
        }
        assert!(!secret_name("keys.rs") && !secret_name("environment.md"));
    }
}
