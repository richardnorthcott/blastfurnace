// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The life of each sandbox, kept in `srv_sandboxes` so a restart picks it
//! up where it was:
//!
//! `reserved` (waiting for its run) → `creating` (the attempt is saved
//! before the provider is asked; after an unclear answer the provider is
//! searched by label before asking again) → `booting` → `working` (the
//! agent runs) → `collecting` (its work is taken out and kept, before the
//! time is up) → `deleting` (until the provider confirms; failures are
//! retried with backoff and shown) → `charging` (the spend line gets the
//! provider's own figure) → `done`.
//!
//! Sandboxes on nodes (`local`) are run by the node (`client::sandbox::
//! local`); here they only get reserved, watched and written off when the
//! node goes quiet.
//!
//! Each step is short, apart from the provider's own calls; steps run on
//! threads of their own, one per sandbox at a time.

use super::{
    branch_for, commit_message, cost_of, harness, of_run, prov, provs, renew, sb, wanted_skills,
    Prov, Sb, LIVE, RESERVE_MS,
};
use crate::Shared;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_client::sandbox::job::{self, Job, Work};
use blastfurnace_client::sandbox::{CreateError, Deleted, Provider, Spec, Status};
use blastfurnace_engine::{Store, SANDBOX_RUNNER};
use blastfurnace_proto::{new_id, now_ms, Op, RunLeft, RunState};
use rusqlite::params;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

/// How long a sandbox may take to start.
const BOOT_MS: i64 = 10 * 60_000;
/// Work is taken out this long before the time is up.
const COLLECT_MS: i64 = 60_000;
/// Creates tried before giving up.
const CREATE_TRIES: i64 = 6;
/// A node's container counts as lost when the node is silent this long
/// past the end of its time.
const SILENT_MS: i64 = 10 * 60_000;
/// Longest wait between tries of a deletion.
const MAX_BACKOFF_MS: i64 = 10 * 60_000;

static BUSY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Servers whose sandboxes a test moves by hand ([`tick`] with `inline`).
static MANUAL: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Tests only: this server's sandboxes move only when the test calls
/// [`tick`].
pub fn manual(srv: &Shared) {
    MANUAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(std::sync::Arc::as_ptr(srv) as usize);
}

fn is_manual(srv: &Shared) -> bool {
    MANUAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&(std::sync::Arc::as_ptr(srv) as usize))
}

/// What to do next with a sandbox.
enum Next {
    /// Go on now.
    Now,
    /// Look again at this time.
    At(i64),
    /// Nothing more to do.
    Done,
}

/// Whether a cloud provider is connected: the server offers itself as a
/// node for sandbox runs.
pub fn cloud_ready(s: &Store) -> bool {
    provs(s, false).is_ok_and(|l| !l.is_empty())
}

/// Offers the server's node now (as `ai::spawn` does each round).
pub(crate) fn offer(srv: &Shared) -> Result<()> {
    let cfg = srv.with_store(|s| crate::ai::get(s)).unwrap_or_default();
    srv.offer(&cfg, &format!("{} (server)", srv.config.name))
}

/// A disconnected provider's key is forgotten once nothing of it is left
/// to delete or pay for.
pub(crate) fn forget_keys(s: &Store) -> Result<()> {
    s.conn().execute(
        &format!(
            "UPDATE srv_sandbox_providers SET key = '' WHERE removed = 1 AND key != ''
               AND NOT EXISTS (SELECT 1 FROM srv_sandboxes x WHERE x.provider = srv_sandbox_providers.id
                               AND (x.phase IN {LIVE} OR x.phase = 'charging' OR x.still = 1))"
        ),
        [],
    )?;
    Ok(())
}

/// The ordinary spend line of a cloud sandbox: estimated from its time
/// until the provider says what it cost, then that line is replaced.
pub(crate) fn spend_line(s: &Store, x: &Sb) -> Result<()> {
    let Some(rate) = x.rate.filter(|_| !x.local) else {
        return Ok(());
    };
    if x.phase == "reserved" {
        return Ok(());
    }
    let start = x.started_at.unwrap_or(x.created_at);
    let amount = match (x.cost, x.ended_at) {
        (Some(c), _) => c,
        (None, Some(e)) => cost_of(rate, start, e),
        (None, None) => cost_of(rate, start, x.ends_at),
    };
    let id = x.spend.clone().unwrap_or_else(|| new_id("sp"));
    let estimated = x.cost.is_none();
    let note = match (estimated, x.ended_at) {
        (true, None) => format!("Estimated to the end of its time ({} min)", x.minutes),
        (true, Some(_)) => "Estimated from its time; the provider's figure isn't in yet".into(),
        (false, _) => "As the provider charged it".into(),
    };
    s.conn().execute(
        "INSERT INTO srv_spend(id, at, account, space, vendor, item, kind, amount_micros, currency, tokens_in, tokens_out,
                               source, note, added_by, run, estimated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'sandbox', ?7, 'USD', 0, 0, 'sandbox', ?8, 'server', ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET amount_micros = excluded.amount_micros, note = excluded.note,
                                       estimated = excluded.estimated",
        params![
            id,
            start,
            x.asked_by.as_deref().unwrap_or(&x.started_by),
            x.space,
            x.kind,
            x.size,
            amount,
            note,
            x.run,
            estimated
        ],
    )?;
    if x.spend.is_none() {
        s.conn().execute(
            "UPDATE srv_sandboxes SET spend = ?2 WHERE id = ?1",
            params![x.id, id],
        )?;
    }
    Ok(())
}

/// Gives the provider's own stop the new end (our limit plus ten minutes).
pub(crate) fn extend_remote(srv: &Shared, x: &Sb, p: &Prov) -> Result<()> {
    let Some(remote) = &x.remote else {
        return Ok(());
    };
    let prov = srv.with_store(|s| p.open(s))?;
    prov.extend(remote, lifetime(x.ends_at))
}

fn lifetime(ends_at: i64) -> u64 {
    ((ends_at - now_ms()).max(0) / 1000 + 600) as u64
}

/// Runs async work from a step's thread.
fn block_on<F: std::future::Future>(f: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => h.block_on(f),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(f),
    }
}

// MARK: The loop

/// Keeps every sandbox moving.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.seq.subscribe();
        let mut last_reconcile: Option<std::time::Instant> = None;
        loop {
            if is_manual(&srv) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let s2 = srv.clone();
            let reconcile_now =
                last_reconcile.is_none_or(|t| t.elapsed() >= Duration::from_secs(600));
            if reconcile_now {
                last_reconcile = Some(std::time::Instant::now());
            }
            let _ = tokio::task::spawn_blocking(move || {
                if reconcile_now {
                    if let Err(e) = reconcile(&s2) {
                        crate::report!("sandboxes: {e:#}");
                    }
                }
                if let Err(e) = tick(&s2, false) {
                    crate::report!("sandboxes: {e:#}");
                }
            })
            .await;
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
        }
    });
}

/// One round: runs that came back want a new sandbox, and every sandbox
/// whose time has come takes a step. `inline` does the steps here, one
/// after another, whatever their time (tests).
pub fn tick(srv: &Shared, inline: bool) -> Result<()> {
    let now = now_ms();
    resume(srv, now)?;
    srv.with_store(|s| forget_keys(s))?;
    let due: Vec<String> = srv.with_store(|s| {
        Ok(s.conn()
            .prepare(
                "SELECT id FROM srv_sandboxes WHERE phase != 'done' AND (next_at <= ?1 OR ?2) ORDER BY created_at",
            )?
            .query_map(params![now, inline], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    })?;
    for id in due {
        if inline {
            step(srv, &id)?;
            continue;
        }
        if !BUSY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone())
        {
            continue;
        }
        let s2 = srv.clone();
        std::thread::spawn(move || {
            if let Err(e) = step(&s2, &id) {
                crate::report!("sandboxes: {id}: {e:#}");
            }
            BUSY.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        });
    }
    Ok(())
}

/// Runs placed on the server that were tried again, sent back or resumed
/// after their sandbox ended: they get a new one, if the same start is
/// still allowed.
fn resume(srv: &Shared, now: i64) -> Result<()> {
    let device = srv.bot.key.public().id();
    let runs: Vec<(String, String)> = srv.with_store(|s| {
        Ok(s.conn()
            .prepare(&format!(
                "SELECT r.id, r.space FROM runs r WHERE r.node = ?1 AND r.state = 'queued'
                   AND EXISTS (SELECT 1 FROM srv_sandboxes x WHERE x.run = r.id)
                   AND NOT EXISTS (SELECT 1 FROM srv_sandboxes x WHERE x.run = r.id AND x.phase IN {LIVE})"
            ))?
            .query_map([&device], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?)
    })?;
    for (run, space) in runs {
        if srv.with_store(|s| s.run_held(&run))? {
            continue;
        }
        let out = srv.with_store(|s| {
            let old = of_run(s, &run)?.context("no sandbox")?;
            renew(s, &old, now)
        })?;
        if let Err(why) = out {
            let r = srv.with_store(|s| s.run(&run))?.context("no run")?;
            let _ = srv.apply_as_bot(
                &space,
                Op::RunSet {
                    run: run.clone(),
                    post: r.post,
                    request_comment: None,
                    agent: r.agent.id,
                    state: RunState::Failed,
                    steps: vec![],
                    summary: Some(format!("No new sandbox: {why}")),
                    result_comment: None,
                    node: None,
                },
            );
        }
    }
    Ok(())
}

/// Finds this server's sandboxes on each provider: one we were making
/// when we stopped is adopted; one we don't know of is deleted.
pub fn reconcile(srv: &Shared) -> Result<()> {
    let list = srv.with_store(|s| provs(s, true))?;
    for p in list.into_iter().filter(|p| !p.key.is_empty()) {
        let prov = match srv.with_store(|s| p.open(s)) {
            Ok(x) => x,
            Err(_) => continue,
        };
        let found = match prov.list() {
            Ok(l) => l,
            Err(e) => {
                crate::report!("sandboxes: couldn't list {}'s sandboxes: {e:#}", p.name);
                continue;
            }
        };
        for (remote, tag) in found {
            let row = srv.with_store(|s| sb(s, &tag))?;
            match row {
                Some(x) if x.remote.as_deref() == Some(remote.as_str()) && x.phase != "done" => {}
                Some(x) if x.remote.is_none() && x.phase == "creating" => {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET remote = ?2, phase = 'booting', tries = 0, next_at = 0 WHERE id = ?1",
                            params![x.id, remote],
                        )?;
                        Ok(())
                    })?;
                }
                _ => {
                    crate::report!(
                        "sandboxes: deleting {remote} on {}, which nothing here is using",
                        p.name
                    );
                    if let Err(e) = prov.delete(&remote, None) {
                        crate::report!("sandboxes: couldn't delete {remote}: {e:#}");
                    }
                }
            }
        }
    }
    Ok(())
}

/// Takes a sandbox as far as it can go now.
pub fn step(srv: &Shared, id: &str) -> Result<()> {
    for _ in 0..12 {
        let Some(x) = srv.with_store(|s| sb(s, id))? else {
            return Ok(());
        };
        let next = if x.local {
            step_local(srv, &x)
        } else {
            step_cloud(srv, &x)
        };
        match next {
            Ok(Next::Now) => continue,
            Ok(Next::At(t)) => {
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_sandboxes SET next_at = ?2 WHERE id = ?1",
                        params![id, t],
                    )?;
                    Ok(())
                })?;
                return Ok(());
            }
            Ok(Next::Done) => return Ok(()),
            Err(e) => {
                // Not expected: look again in a while, and say why.
                let why = format!("{e:#}");
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_sandboxes SET error = ?2, next_at = ?3 WHERE id = ?1",
                        params![id, clip(&why), now_ms() + 30_000],
                    )?;
                    Ok(())
                })?;
                return Err(e);
            }
        }
    }
    Ok(())
}

fn clip(t: &str) -> String {
    t.chars().take(500).collect()
}

fn set_phase(srv: &Shared, id: &str, phase: &str, state: Option<&str>) -> Result<()> {
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET phase = ?2, state = COALESCE(?3, state), tries = 0, next_at = 0 WHERE id = ?1",
            params![id, phase, state],
        )?;
        Ok(())
    })
}

// MARK: Events

fn run_set(
    srv: &Shared,
    x: &Sb,
    state: RunState,
    summary: &str,
    result: Option<String>,
) -> Result<()> {
    let r = srv.with_store(|s| s.run(&x.run))?.context("no run")?;
    srv.apply_as_bot(
        &x.space,
        Op::RunSet {
            run: x.run.clone(),
            post: r.post,
            request_comment: None,
            agent: r.agent.id,
            state,
            steps: vec![],
            summary: Some(summary.into()),
            result_comment: result,
            node: None,
        },
    )
}

fn say(srv: &Shared, x: &Sb, state: &str) {
    let x = srv
        .with_store(|s| sb(s, &x.id))
        .ok()
        .flatten()
        .unwrap_or_else(|| x.clone());
    let inbound_closed = srv
        .with_store(|s| super::prov(s, &x.provider))
        .ok()
        .flatten()
        .is_some_and(|p| p.caps["inbound"] == true);
    let mut enforced = cloud_enforced(&x, inbound_closed);
    if let Ok(p) = srv.with_store(|s| crate::isolation::effective(s, &x.agent, Some(&x.space))) {
        enforced.note_unenforced(&p);
    }
    let op = Op::RunSandbox {
        run: x.run.clone(),
        sandbox: x.id.clone(),
        name: x.name.clone(),
        local: false,
        state: state.into(),
        ends_at: Some(x.ends_at),
        skills: x.skills.clone(),
        left: x.left.clone(),
        enforced: Some(enforced),
    };
    if let Err(e) = srv.apply_as_bot(&x.space, op) {
        crate::report!("sandboxes: {}: couldn't say it's {state}: {e:#}", x.id);
    }
}

/// What a cloud sandbox enforces (feature `isolation`): a machine of its
/// own, the checkout copied in, and plainly what isn't restricted.
pub(crate) fn cloud_enforced(x: &Sb, inbound_closed: bool) -> blastfurnace_proto::policy::Enforced {
    let mut gaps = vec![format!(
        "outbound network is open: {} doesn't restrict where a sandbox connects, so the agent can reach any host",
        x.name
    )];
    if !inbound_closed {
        gaps.push("inbound: the plan or key can't close the sandbox to the internet; a program in it could open a port".into());
    }
    gaps.push(format!(
        "the code and the ask leave this server for {}'s machines; its staff and systems could see them",
        x.name
    ));
    gaps.push(
        "credentials: the server's AI key is in the sandbox while it runs; no git credential is (the server pushes)".into(),
    );
    use blastfurnace_proto::policy::{Enforced, Files, Gap, Level, Limits};
    let mut e = Enforced::new(Level::Cloud, &x.kind, "open");
    e.files = Files {
        read: Some(vec![".".into()]),
        write: Some(vec![".".into()]),
    };
    e.limits = Limits {
        max_minutes: Some(x.minutes),
        cpus: Some(x.cpus.ceil() as i64),
        memory_gb: Some(x.memory_gb.ceil() as i64),
        disk_gb: None,
        processes: None,
    };
    e.gaps = gaps.into_iter().map(Gap::new).collect();
    e.gaps.push(Gap::because(
        "processes and disk aren't capped",
        "the machine is the sandbox; it has a fixed size",
    ));
    e
}

fn react(srv: &Shared, x: &Sb, emoji: &str, on: bool) {
    let target: Option<String> = srv
        .with_store(|s| s.run(&x.run))
        .ok()
        .flatten()
        .map(|r| r.request_comment.unwrap_or(r.post));
    if let Some(target) = target {
        let _ = srv.apply_as_bot(
            &x.space,
            Op::React {
                target,
                emoji: emoji.into(),
                on,
            },
        );
    }
}

/// Ends a sandbox that never had a machine: nothing to delete or pay.
fn release(srv: &Shared, x: &Sb, why: &str, fail_run: bool) -> Result<Next> {
    let now = now_ms();
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET phase = 'done', state = ?2, ended_at = ?3, cost = 0, estimated = 0, error = ?4
             WHERE id = ?1",
            params![x.id, if fail_run { "failed" } else { "gone" }, now, why],
        )?;
        if let Some(sp) = &x.spend {
            s.conn().execute("DELETE FROM srv_spend WHERE id = ?1", [sp])?;
        }
        Ok(())
    })?;
    if fail_run && !x.post.is_empty() {
        let _ = run_set(srv, x, RunState::Failed, why, None);
        say(srv, x, "failed");
        react(srv, x, "👀", false);
        react(srv, x, "❌", true);
    }
    Ok(Next::Done)
}

// MARK: Cloud

fn step_cloud(srv: &Shared, x: &Sb) -> Result<Next> {
    let now = now_ms();
    let device = srv.bot.key.public().id();
    let p = srv
        .with_store(|s| prov(s, &x.provider))?
        .context("no provider")?;
    match x.phase.as_str() {
        "reserved" => {
            let r = srv.with_store(|s| s.run(&x.run))?;
            let Some(r) = r else {
                if now > x.created_at + RESERVE_MS {
                    return release(srv, x, "Its run never arrived", false);
                }
                return Ok(Next::At(x.created_at + RESERVE_MS + 1));
            };
            if r.node.as_deref() != Some(device.as_str()) || r.state != "queued" {
                return release(srv, x, "Its run went elsewhere", false);
            }
            if x.stop.is_some() || p.removed {
                return release(srv, x, x.stop.as_deref().unwrap_or("Stopped"), false);
            }
            if srv.with_store(|s| s.run_held(&x.run))? {
                // Its commission is stopped: wait.
                return Ok(Next::At(now + 10_000));
            }
            let space: String = srv.with_store(|s| {
                Ok(s.conn()
                    .query_row("SELECT space FROM runs WHERE id = ?1", [&x.run], |q| {
                        q.get(0)
                    })?)
            })?;
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET post = ?2, space = ?3 WHERE id = ?1",
                    params![x.id, r.post, space],
                )?;
                Ok(())
            })?;
            let x = srv.with_store(|s| sb(s, &x.id))?.context("gone")?;
            if run_set(srv, &x, RunState::Running, "Starting a sandbox", None).is_err() {
                // Paused or stopped just now.
                return release(srv, &x, "Its run was paused or stopped", false);
            }
            react(srv, &x, "👀", true);
            // Its time runs from now; the money too.
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET phase = 'creating', started_at = ?2, ends_at = ?2 + minutes * 60000,
                                              tries = 0, next_at = 0 WHERE id = ?1",
                    params![x.id, now],
                )?;
                let x = sb(s, &x.id)?.context("gone")?;
                spend_line(s, &x)
            })?;
            say(srv, &x, "starting");
            Ok(Next::Now)
        }
        "creating" => {
            let prov = srv.with_store(|s| p.open(s))?;
            if x.tries > 0 {
                // An earlier try may have made it: look before asking again.
                match prov.find(&x.id) {
                    Ok(Some(remote)) => {
                        save_remote(srv, x, &remote)?;
                        return Ok(Next::Now);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return backoff(srv, x, &format!("couldn't look for it: {e:#}"), false)
                    }
                }
            }
            if x.stop.is_some() {
                return release(srv, x, x.stop.as_deref().unwrap_or("Stopped"), true);
            }
            if x.tries >= CREATE_TRIES {
                return release(
                    srv,
                    x,
                    &format!(
                        "{} didn't make the sandbox: {}",
                        x.name,
                        x.error.as_deref().unwrap_or("no answer")
                    ),
                    true,
                );
            }
            // Saved before the call, so a crash in it means "look first".
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET tries = tries + 1 WHERE id = ?1",
                    [&x.id],
                )?;
                Ok(())
            })?;
            let spec = Spec {
                tag: x.id.clone(),
                size: x.size.clone(),
                cpus: x.cpus,
                memory_gb: x.memory_gb,
                offline: x.offline,
                lifetime_s: lifetime(x.ends_at),
            };
            match prov.create(&spec) {
                Ok(remote) => {
                    save_remote(srv, x, &remote)?;
                    Ok(Next::Now)
                }
                Err(CreateError::Refused(e)) => {
                    release(srv, x, &format!("{} refused: {e:#}", x.name), true)
                }
                Err(CreateError::Unsure(e)) => {
                    let x = srv.with_store(|s| sb(s, &x.id))?.context("gone")?;
                    backoff(srv, &x, &format!("{e:#}"), false)
                }
            }
        }
        "booting" => {
            let prov = srv.with_store(|s| p.open(s))?;
            let remote = x.remote.as_deref().context("no machine")?;
            if x.stop.is_some() {
                let why = format!("stop:{}", x.stop.as_deref().unwrap_or("Stopped"));
                return ending(srv, x, &why);
            }
            match prov.status(remote)? {
                Status::Ready => {}
                Status::Starting if now - x.started_at.unwrap_or(now) < BOOT_MS => {
                    return Ok(Next::At(now + 2_000))
                }
                Status::Starting => {
                    return fail_to_delete(srv, x, "The sandbox didn't start in time")
                }
                Status::Stopped(st) => {
                    return fail_to_delete(srv, x, &format!("The sandbox stopped ({st})"))
                }
                Status::Missing => return fail_to_delete(srv, x, "The sandbox disappeared"),
            }
            let job = match build_job(srv, x) {
                Ok(j) => j,
                Err(e) => return fail_to_delete(srv, x, &format!("{e:#}")),
            };
            let skills: Vec<String> = job.skills.iter().map(|(st, _)| st.name.clone()).collect();
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET skills = ?2, state = 'preparing' WHERE id = ?1",
                    params![x.id, json!(skills).to_string()],
                )?;
                Ok(())
            })?;
            say(srv, x, "preparing");
            let handle = match job::prepare(prov.as_ref(), remote, &job) {
                Ok(h) => h,
                Err(e) => {
                    return fail_to_delete(srv, x, &format!("Preparing the sandbox failed: {e:#}"))
                }
            };
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET handle = ?2, phase = 'working', state = 'running', next_at = 0 WHERE id = ?1",
                    params![x.id, handle],
                )?;
                Ok(())
            })?;
            say(srv, x, "running");
            let _ = run_set(
                srv,
                x,
                RunState::Running,
                "Working on it in a sandbox",
                None,
            );
            Ok(Next::At(now + 3_000))
        }
        "working" => {
            let why = end_reason(srv, x, now)?;
            let prov = srv.with_store(|s| p.open(s))?;
            let remote = x.remote.as_deref().context("no machine")?;
            let handle = x.handle.as_deref().context("no agent")?;
            let why = match why {
                Some(w) => {
                    let _ = job::end(prov.as_ref(), remote, handle);
                    w
                }
                None => match prov.poll(remote, handle) {
                    Ok(Some(code)) => format!("exit:{code}"),
                    Ok(None) => return Ok(Next::At((now + 3_000).min(x.ends_at - COLLECT_MS))),
                    Err(e) => return Err(e),
                },
            };
            ending(srv, x, &why)
        }
        "collecting" => {
            let prov = srv.with_store(|s| p.open(s))?;
            collect(srv, x, prov.as_ref())?;
            set_phase(srv, &x.id, "deleting", Some("stopping"))?;
            say(srv, x, "stopping");
            Ok(Next::Now)
        }
        "deleting" => {
            let Some(remote) = x.remote.as_deref() else {
                return gone(srv, x);
            };
            let prov = srv.with_store(|s| p.open(s))?;
            match prov.delete(remote, x.delete_op.as_deref()) {
                Ok(Deleted::Confirmed) => gone(srv, x),
                Ok(Deleted::Pending(op)) => {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET delete_op = ?2 WHERE id = ?1",
                            params![x.id, op],
                        )?;
                        Ok(())
                    })?;
                    Ok(Next::At(now + 3_000))
                }
                Err(e) => backoff(srv, x, &format!("Deleting it failed: {e:#}"), true),
            }
        }
        "charging" => {
            let prov = srv.with_store(|s| p.open(s));
            let charge = prov.and_then(|p| p.charge(x.remote.as_deref().unwrap_or("")));
            match charge {
                Ok(Some(c)) => {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET cost = ?2, estimated = 0, phase = 'done' WHERE id = ?1",
                            params![x.id, c],
                        )?;
                        spend_line(s, &sb(s, &x.id)?.context("gone")?)
                    })?;
                    Ok(Next::Done)
                }
                _ if x.tries >= 10 => {
                    // The estimate stays, and says so.
                    set_phase(srv, &x.id, "done", None)?;
                    Ok(Next::Done)
                }
                _ => {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET tries = tries + 1 WHERE id = ?1",
                            [&x.id],
                        )?;
                        Ok(())
                    })?;
                    Ok(Next::At(now + 30_000 * (x.tries + 1)))
                }
            }
        }
        _ => Ok(Next::Done),
    }
}

fn save_remote(srv: &Shared, x: &Sb, remote: &str) -> Result<()> {
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET remote = ?2, phase = 'booting', state = 'starting', tries = 0, error = NULL,
                                      next_at = 0 WHERE id = ?1",
            params![x.id, remote],
        )?;
        Ok(())
    })
}

/// Waits longer each time; a deletion that keeps failing shows as
/// `failed, still_running`.
fn backoff(srv: &Shared, x: &Sb, why: &str, deleting: bool) -> Result<Next> {
    let n = x.tries + 1;
    let wait = (5_000i64 << n.min(20)).min(MAX_BACKOFF_MS);
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET tries = ?2, error = ?3, still = ?4 OR still,
                                      state = CASE WHEN ?4 THEN 'failed' ELSE state END WHERE id = ?1",
            params![x.id, if deleting { n } else { x.tries }, clip(why), deleting],
        )?;
        Ok(())
    })?;
    if deleting && n == 1 {
        crate::report!("sandboxes: {}: {why}; trying again", x.id);
        say(srv, x, "failed");
    }
    Ok(Next::At(now_ms() + wait))
}

/// Deleted, as the provider confirmed.
fn gone(srv: &Shared, x: &Sb) -> Result<Next> {
    let now = now_ms();
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET state = 'gone', still = 0, ended_at = COALESCE(ended_at, ?2),
                                      phase = CASE WHEN remote IS NULL THEN 'done' ELSE 'charging' END,
                                      tries = 0, next_at = ?2 + 5000 WHERE id = ?1",
            params![x.id, now],
        )?;
        spend_line(s, &sb(s, &x.id)?.context("gone")?)
    })?;
    say(srv, x, "gone");
    Ok(Next::At(now + 5_000))
}

/// Something went wrong before the agent worked: the run fails, the
/// machine goes.
fn fail_to_delete(srv: &Shared, x: &Sb, why: &str) -> Result<Next> {
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET error = ?2, phase = 'deleting', state = 'stopping', tries = 0, next_at = 0,
                                      work_left = NULL WHERE id = ?1",
            params![x.id, clip(why)],
        )?;
        Ok(())
    })?;
    let why = srv.with_store(|s| Ok(crate::guard::outbound(s, why)))?;
    let _ = run_set(srv, x, RunState::Failed, &clip(&why), None);
    react(srv, x, "👀", false);
    react(srv, x, "❌", true);
    say(srv, x, "stopping");
    Ok(Next::Now)
}

/// Why the agent's time ends now, if it does.
fn end_reason(srv: &Shared, x: &Sb, now: i64) -> Result<Option<String>> {
    if let Some(s) = &x.stop {
        return Ok(Some(format!("stop:{s}")));
    }
    if srv.with_store(|s| s.run_held(&x.run))? {
        return Ok(Some("stop:The commission was stopped".into()));
    }
    let device = srv.bot.key.public().id();
    match srv.with_store(|s| s.run(&x.run))? {
        Some(r) if r.state == "paused" => return Ok(Some("paused".into())),
        Some(r)
            if matches!(r.state.as_str(), "running" | "needs_approval")
                && r.node.as_deref() == Some(device.as_str()) => {}
        _ => return Ok(Some("gone".into())),
    }
    if now >= x.ends_at - COLLECT_MS {
        return Ok(Some("time".into()));
    }
    Ok(None)
}

fn ending(srv: &Shared, x: &Sb, why: &str) -> Result<Next> {
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET phase = 'collecting', state = 'stopping', stop = ?2, tries = 0,
                                      next_at = 0 WHERE id = ?1",
            params![x.id, why],
        )?;
        Ok(())
    })?;
    Ok(Next::Now)
}

/// The prompt, skills, code and AI key that go in.
fn build_job(srv: &Shared, x: &Sb) -> Result<Job> {
    let (command, env, _) = srv
        .with_store(|s| Ok(harness(s)))
        .and_then(|r| r.map_err(|e| anyhow!(e)))?;
    let (skills, prompt, target, repo) = srv.with_store(|s| {
        // Approved and granted now: checked again, signatures too.
        let company = crate::dht::company_id(s)?;
        let mut skills = vec![];
        for k in crate::skills::list(s, &x.agent, None, Some(&x.space), true)?
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = k["id"].as_str().unwrap_or("");
            let v = crate::skills::fetch(s, &x.agent, id, None, None, Some(&x.space), None)?;
            let one = blastfurnace_client::skills::verified(&v, &company)
                .map_err(|e| anyhow!("forbidden: the skill {} isn't right: {e:#}", k["name"]))?;
            skills.push(one);
        }
        for need in wanted_skills(s, x) {
            if !skills.iter().any(|(st, _)| st.name == need) {
                bail!(
                    "forbidden: the skill {need} isn't approved and granted to this agent any more"
                );
            }
        }
        let prompt = prompt_for(srv, s, x)?;
        let (target, repo) = match &x.repo {
            Some(r) => {
                let who = x.asked_by.clone().unwrap_or_else(|| x.started_by.clone());
                (Some(super::code::target(s, &who, r)?), Some(r.clone()))
            }
            None => (None, None),
        };
        Ok((skills, prompt, target, repo))
    })?;
    let code = match (target, repo) {
        (Some(t), Some(mut r)) => {
            let bytes = block_on(super::code::fetch(&t, &mut r))?;
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_sandboxes SET repo = ?2 WHERE id = ?1",
                    params![x.id, json!(r).to_string()],
                )?;
                Ok(())
            })?;
            Some(bytes)
        }
        _ => None,
    };
    Ok(Job {
        skills,
        code,
        prompt,
        command,
        env,
    })
}

fn prompt_for(srv: &Shared, s: &Store, x: &Sb) -> Result<String> {
    let r = s.run(&x.run)?.context("no run")?;
    let detail = s.tree(&srv.bot.account, &x.post, None, Some(64))?;
    let fence =
        |card: Option<&serde_json::Value>, text: &str| match crate::guard::untrusted_card(card) {
            Some(src) => crate::guard::untrusted(&src, text),
            None => text.to_string(),
        };
    let mut p = format!(
        "You are {}, an apprentice on a team using Blastfurnace, working in a sandbox made for this one job. \
         The code, if there is any, is in the folder you start in. Change what the thread asks for; what you change \
         is taken out at the end and put on a new branch for people to review, so don't push, open pull requests or \
         try to reach other machines. End with a short answer in Markdown for the thread. {}\n\n",
        r.agent.name,
        crate::guard::UNTRUSTED_NOTE
    );
    let memory = crate::notebook(srv, s).digest(8000);
    if !memory.trim().is_empty() {
        p.push_str(&format!("# Team memory\n{memory}\n\n"));
    }
    p.push_str(&format!(
        "# {}\n{}:\n{}\n",
        detail.card.title,
        detail.card.author.name,
        fence(detail.card.card.as_ref(), &detail.body)
    ));
    for c in &detail.comments {
        let mark = if Some(&c.id) == r.request_comment.as_ref() {
            " (asking you)"
        } else {
            ""
        };
        p.push_str(&format!(
            "\n---\n{}{mark}:\n{}\n",
            c.author.name,
            fence(c.card.as_ref(), &c.body)
        ));
    }
    Ok(crate::guard::outbound(s, &p))
}

/// Takes the work out, keeps it (a branch, else a patch) and says how the
/// run ended. What comes out is untrusted: paths and sizes are checked
/// (`job::collect`), nothing of it runs here.
fn collect(srv: &Shared, x: &Sb, prov: &dyn Provider) -> Result<()> {
    let why = x.stop.clone().unwrap_or_default();
    let remote = x.remote.as_deref().context("no machine")?;
    let key = srv
        .with_store(|s| s.meta_get("ai_key"))?
        .unwrap_or_default();
    let clean = |t: &str| -> String {
        let t = if key.len() >= 8 {
            t.replace(&key, "[redacted]")
        } else {
            t.to_string()
        };
        srv.with_store(|s| Ok(crate::guard::outbound(s, &t)))
            .unwrap_or_default()
    };
    let mut left = RunLeft::default();
    let mut notes: Vec<String> = vec![];
    let mut patch: Option<Vec<u8>> = None;
    let work: Option<Work> = match job::collect(prov, remote) {
        Ok(w) => Some(w),
        Err(e) => {
            left.uncommitted = true;
            notes.push(format!(
                "Its work couldn't be taken out of the sandbox: {}.",
                clean(&format!("{e:#}"))
            ));
            None
        }
    };
    if let Some(w) = &work {
        if w.changed {
            left.uncommitted = true;
            let mut no_branch = w.unpushable.clone();
            if no_branch.is_none() {
                match push(srv, x, &w.changes) {
                    Ok(b) => {
                        left.branch = Some(b);
                        left.pushed = true;
                        left.uncommitted = false;
                    }
                    Err(e) => no_branch = Some(clean(&format!("{e:#}"))),
                }
            }
            if let Some(why) = no_branch {
                notes.push(format!("The work isn't on a branch: {why}."));
                patch = w.patch.clone();
                if patch.is_none() {
                    notes.push("It was too large to keep as a patch.".into());
                }
            }
        }
    }
    if let Some(b) = &left.branch {
        notes.push(format!(
            "The work is on the branch `{b}`, waiting for review."
        ));
    }
    let exit: Option<i32> = why.strip_prefix("exit:").and_then(|c| c.parse().ok());
    let mut body = work.as_ref().map(|w| clean(&w.output)).unwrap_or_default();
    if exit.is_some_and(|c| c != 0) {
        if let Some(w) = &work {
            if !w.errors.trim().is_empty() {
                body.push_str(&format!(
                    "\n\n```\n{}\n```",
                    clean(&w.errors).replace("```", "'''")
                ));
            }
        }
    }
    let word = match why.as_str() {
        "time" => Some("Its time in the sandbox was up.".to_string()),
        "paused" => Some("Paused: the sandbox was closed. Resuming starts a new one.".into()),
        "gone" => Some("Stopped.".into()),
        w if w.starts_with("stop:") => Some(format!(
            "{}.",
            w.trim_start_matches("stop:").trim_end_matches('.')
        )),
        _ if exit.is_some_and(|c| c != 0) => Some("The agent ended with an error.".into()),
        _ => None,
    };
    if let Some(w) = word {
        body.push_str(&format!("\n\n_{w}_"));
    }
    if !notes.is_empty() {
        body.push_str(&format!("\n\n{}", notes.join(" ")));
    }
    let body = body.trim().to_string();
    let body = if body.is_empty() {
        "(no output)".to_string()
    } else {
        body
    };
    let r = srv.with_store(|s| s.run(&x.run))?.context("no run")?;
    let comment = new_id("c");
    let said = srv
        .apply_as_bot(
            &x.space,
            Op::CommentCreate {
                comment: comment.clone(),
                post: x.post.clone(),
                parent: r.request_comment.clone(),
                body,
                anchor: None,
                comment_kind: Default::default(),
                card: None,
            },
        )
        .is_ok();
    if let (Some(bytes), true) = (patch, said) {
        let kept = srv.with_store(|s| {
            crate::attachments::keep_bytes(
                srv,
                s,
                &srv.bot.account,
                "work.patch",
                Some("text/plain"),
                &bytes,
            )
        });
        match kept {
            Ok(file) => {
                left.patch = Some(file.id.clone());
                let _ = srv.apply_as_bot(
                    &x.space,
                    Op::Attach {
                        target: comment.clone(),
                        file,
                        on: true,
                    },
                );
            }
            Err(e) => crate::report!("sandboxes: {}: couldn't keep the patch: {e:#}", x.id),
        }
    }
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_sandboxes SET work_left = ?2, comment = ?3 WHERE id = ?1",
            params![x.id, json!(left).to_string(), said.then_some(&comment)],
        )?;
        Ok(())
    })?;
    let result = said.then_some(comment);
    react(srv, x, "👀", false);
    match (why.as_str(), exit) {
        (_, Some(0)) => {
            let _ = run_set(srv, x, RunState::Done, "Done", result);
            react(srv, x, "✅", true);
        }
        (_, Some(_)) => {
            let _ = run_set(
                srv,
                x,
                RunState::Failed,
                "The agent ended with an error",
                result,
            );
            react(srv, x, "❌", true);
        }
        ("time", _) => {
            let _ = run_set(
                srv,
                x,
                RunState::Failed,
                "Its time in the sandbox was up",
                result,
            );
            react(srv, x, "❌", true);
        }
        (w, _) if w.starts_with("stop:") => {
            let _ = run_set(
                srv,
                x,
                RunState::Stopped,
                w.trim_start_matches("stop:"),
                result,
            );
        }
        // Paused, or stopped by its owner: the run stays as they left it.
        _ => {}
    }
    Ok(())
}

/// The work, on a new branch, through the forge's API.
fn push(srv: &Shared, x: &Sb, changes: &[job::Change]) -> Result<String> {
    let r = x.repo.clone().context("there's no repository for it")?;
    // The row's repo got its base commit when the code was fetched.
    let r = srv
        .with_store(|s| sb(s, &x.id))?
        .and_then(|y| y.repo)
        .unwrap_or(r);
    let (t, msg) = srv.with_store(|s| {
        let who = x.asked_by.clone().unwrap_or_else(|| x.started_by.clone());
        Ok((super::code::target(s, &who, &r)?, commit_message(s, x)))
    })?;
    let branch = branch_for(x);
    block_on(super::code::push(&t, &r, &branch, &msg, changes))?;
    Ok(branch)
}

// MARK: Nodes

/// A node's sandbox: its own events say how it goes; here it's only
/// written off when the node goes quiet, or its run never comes.
fn step_local(srv: &Shared, x: &Sb) -> Result<Next> {
    let now = now_ms();
    match x.phase.as_str() {
        "reserved" => {
            let r = srv.with_store(|s| s.run(&x.run))?;
            match r {
                None if now > x.created_at + RESERVE_MS => {
                    release(srv, x, "Its run never arrived", false)
                }
                None => Ok(Next::At(x.created_at + RESERVE_MS + 1)),
                Some(r) if !matches!(r.state.as_str(), "queued" | "running") => {
                    release(srv, x, "Its run ended", false)
                }
                // Waits for its node to claim it.
                Some(_) => Ok(Next::At(now + 60_000)),
            }
        }
        "claimed" => {
            let said: Option<(String, Option<String>, String)> = srv.with_store(|s| {
                use rusqlite::OptionalExtension;
                Ok(s.conn()
                    .query_row(
                        "SELECT state, work_left, skills FROM run_sandboxes WHERE run = ?1 AND sandbox = ?2",
                        params![x.run, x.id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?)
            })?;
            let seen: i64 = srv.with_store(|s| {
                Ok(s.conn().query_row(
                    "SELECT COALESCE(seen_at, created_at) FROM srv_sandboxes WHERE id = ?1",
                    [&x.id],
                    |r| r.get(0),
                )?)
            })?;
            if let Some((state, left, skills)) = &said {
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_sandboxes SET state = ?2, work_left = ?3, skills = ?4 WHERE id = ?1",
                        params![x.id, state, left, skills],
                    )?;
                    Ok(())
                })?;
                if matches!(state.as_str(), "gone" | "failed") {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_sandboxes SET phase = 'done', ended_at = ?2, cost = 0, estimated = 0 WHERE id = ?1",
                            params![x.id, now],
                        )?;
                        Ok(())
                    })?;
                    return Ok(Next::Done);
                }
            }
            if now > x.ends_at.max(seen) + SILENT_MS {
                srv.with_store(|s| {
                    s.conn().execute(
                        "UPDATE srv_sandboxes SET phase = 'done', state = 'failed', ended_at = ?2, cost = 0, estimated = 0,
                                                  error = 'Its node went quiet; the container may still be there until the worker starts again'
                         WHERE id = ?1",
                        params![x.id, now],
                    )?;
                    Ok(())
                })?;
                return Ok(Next::Done);
            }
            Ok(Next::At(now + 15_000))
        }
        _ => Ok(Next::Done),
    }
}

/// The runners the server's node offers: the server's own AI, and sandbox
/// runs while a cloud provider is connected.
pub(crate) fn runners(ai: Option<&str>, sandbox: bool) -> Vec<String> {
    let mut v: Vec<String> = ai.map(str::to_string).into_iter().collect();
    if sandbox {
        v.push(SANDBOX_RUNNER.into());
    }
    v
}
