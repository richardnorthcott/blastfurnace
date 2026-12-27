// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! T3 Code's thread groups as commissions (feature `commissions`).
//!
//! T3 Code lists a thread's group (`group: {id, name}`) in
//! `t3_thread_list` while its user has "Thread groups" switched on, which
//! is experimental there. There is no list of groups: a group is the
//! threads that name it, across projects and machines. So each group becomes
//! one commission in the connected space, whichever of the space's
//! connections it comes from, and each thread in it gets a run that follows
//! the thread: @furnace signs both, as it does the thread's post. The owner
//! is the person who connected T3 Code. Nothing here starts or stops
//! anything in T3 Code, and @furnace never reviews.
//!
//! Read from T3 Code's public source on 2026-12-20
//! (`packages/contracts/src/orchestratorMcp.ts`, `orchestrationV2.ts`,
//! `apps/server/src/mcp/OrchestratorMcpService.ts`); no live T3 Code server
//! was used. A list without any group says nothing (the switch may be off),
//! so runs are only taken out of a commission when other threads in the
//! same list have a group.

use crate::db;
use crate::forge::{clip, Ctx};
use anyhow::Result;
use blastfurnace_engine::{Commission, Store};
use blastfurnace_proto::{derived_id, Op, RunState};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

/// A thread's group: its id and name, when it has one we can use.
pub(crate) fn group_of(thread: &Value) -> Option<(&str, &str)> {
    let g = &thread["group"];
    let id = g["id"].as_str()?;
    let name = g["name"].as_str()?.trim();
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    (ok && !name.is_empty()).then_some((id, name))
}

/// The state a thread's run shows.
fn state_of(t: &Value) -> RunState {
    if t["waitingForInput"] == true || t["pendingRequestCount"].as_i64().unwrap_or(0) > 0 {
        return RunState::NeedsApproval;
    }
    match t["status"].as_str().unwrap_or("idle") {
        "running" | "starting" | "preparing" | "queued" | "waiting" => RunState::Running,
        "failed" => RunState::Failed,
        "cancelled" | "interrupted" => RunState::Stopped,
        _ => RunState::Done,
    }
}

fn state_name(s: RunState) -> Value {
    serde_json::to_value(s).unwrap_or_default()
}

/// Whether a post was ever made for the thread, deleted since or not.
pub(crate) fn has_post(s: &Store, conn: &str, tid: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_forge_links WHERE hook = ?1 AND kind = 't3_thread' AND key = ?2)",
        params![conn, tid],
        |r| r.get(0),
    )?)
}

fn set_run(cx: &mut Ctx, run: &str, post: &str, state: RunState, summary: &str) -> Result<()> {
    let agent = cx.bot.account.clone();
    cx.apply(Op::RunSet {
        run: run.into(),
        post: post.into(),
        request_comment: None,
        agent,
        state,
        steps: vec![],
        summary: Some(summary.into()),
        result_comment: None,
        node: None,
    })
}

/// Brings a followed thread's run up to date with the thread, if it has one.
pub(crate) fn follow(cx: &mut Ctx, cur: &mut Value, thread: &Value) -> Result<()> {
    let Some(tid) = thread["threadId"].as_str() else {
        return Ok(());
    };
    let Some(run) = cur["grouped"][tid]["run"].as_str().map(str::to_string) else {
        return Ok(());
    };
    let state = state_of(thread);
    if cur["grouped"][tid]["state"] == state_name(state) {
        return Ok(());
    }
    // While tools are down a run can only stop; the next look after that
    // says how it really ended.
    if state != RunState::Stopped && cx.store.tools_down()?.on {
        return Ok(());
    }
    let Some(post) = cx.link("t3_thread", tid)? else {
        return Ok(());
    };
    set_run(cx, &run, &post, state, "A T3 Code thread")?;
    cur["grouped"][tid]["state"] = state_name(state);
    Ok(())
}

fn commission(cx: &Ctx, id: &str) -> Result<Option<Commission>> {
    Ok(cx
        .store
        .commissions(&cx.bot.account, Some(cx.space), Some(id), true, None)?
        .pop())
}

/// The connection's person, while they are a person in the space.
fn owner(cx: &Ctx) -> Result<Option<String>> {
    let by: Option<String> = cx
        .store
        .conn()
        .query_row(
            "SELECT created_by FROM srv_t3 WHERE id = ?1",
            [cx.hook],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match by {
        Some(b)
            if cx.store.role(cx.space, &b)?.is_some_and(|r| r != "agent")
                && cx.store.account(&b)?.is_some_and(|a| !a.agent) =>
        {
            Some(b)
        }
        _ => None,
    })
}

/// Makes the commissions and runs match the groups in a thread list. `cur`
/// is the connection's cursors: `groups` (each group's commission and the
/// name we gave it) and `grouped` (each thread's group, run and state).
/// Returns events applied.
pub(crate) fn sync(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    threads: &[Value],
    cur: &mut Value,
) -> Result<usize> {
    let seen = threads.iter().any(|t| group_of(t).is_some());
    let mut cx = Ctx {
        store: s,
        bot,
        hook: conn,
        space,
        applied: vec![],
        woke: 0,
    };
    for t in threads {
        let Some(tid) = t["threadId"].as_str() else {
            continue;
        };
        let was = cur["grouped"][tid].clone();
        let old = was["group"].as_str().unwrap_or("").to_string();
        let Some((gid, name)) = group_of(t) else {
            if seen && !old.is_empty() {
                if let (Some(cm), Some(run)) = (
                    cur["groups"][&old]["commission"].as_str(),
                    was["run"].as_str(),
                ) {
                    cx.apply(Op::CommissionRun {
                        commission: cm.into(),
                        run: run.into(),
                        on: false,
                    })?;
                }
                cur["grouped"][tid]["group"] = Value::Null;
            }
            follow(&mut cx, cur, t)?;
            continue;
        };
        let Some(post) = cx.link("t3_thread", tid)? else {
            continue;
        };
        // Agent output, like everything from T3 Code.
        let name = clip(&crate::guard::outbound(cx.store, name), 80);
        let cm = derived_id("cm", &[space, "t3", gid]);
        let have = commission(&cx, &cm)?;
        let named = cur["groups"][gid]["name"].as_str().map(str::to_string);
        // Renamed there, and nobody gave it their own title here.
        let rename = have
            .as_ref()
            .zip(named.as_ref())
            .is_some_and(|(c, n)| *n != name && c.title == *n && c.created_by.id == bot.account);
        if have.is_none() || rename {
            let owner = match &have {
                Some(c) => c.owner.as_ref().map(|p| p.id.clone()),
                None => owner(&cx)?,
            };
            cx.apply(Op::CommissionSet {
                commission: cm.clone(),
                title: name.clone(),
                brief: match &have {
                    Some(c) => c.brief.clone(),
                    None => {
                        "A thread group in T3 Code. Its threads' runs follow the threads.".into()
                    }
                },
                owner,
                post: have.as_ref().and_then(|c| c.post.clone()),
                archived: have.as_ref().is_some_and(|c| c.archived),
                stopped: None,
            })?;
        }
        cur["groups"][gid] = json!({"commission": cm, "name": name});
        if old == gid || have.is_some_and(|c| c.archived || c.created_by.id != bot.account) {
            // Already in it, or someone here has put the commission away.
            follow(&mut cx, cur, t)?;
            continue;
        }
        let run = derived_id("r", &[conn, "t3", tid]);
        // In its commission before it's there at all.
        cx.apply(Op::CommissionRun {
            commission: cm,
            run: run.clone(),
            on: true,
        })?;
        let state = state_of(t);
        if was["run"].is_null() {
            set_run(&mut cx, &run, &post, state, "A T3 Code thread")?;
            cur["grouped"][tid] = json!({"run": run, "state": state_name(state)});
        }
        cur["grouped"][tid]["group"] = json!(gid);
        follow(&mut cx, cur, t)?;
    }
    Ok(cx.applied.len())
}

/// The connection was removed: runs still following a thread end, so they
/// don't keep their commission from being finished.
pub(crate) fn release(
    s: &mut Store,
    bot: &db::Bot,
    conn: &str,
    space: &str,
    cur: &Value,
) -> Result<()> {
    let mut cx = Ctx {
        store: s,
        bot,
        hook: conn,
        space,
        applied: vec![],
        woke: 0,
    };
    for (tid, g) in cur["grouped"].as_object().into_iter().flatten() {
        if !matches!(g["state"].as_str(), Some("running" | "needs_approval")) {
            continue;
        }
        if let (Some(run), Some(post)) = (g["run"].as_str(), cx.link("t3_thread", tid)?) {
            set_run(
                &mut cx,
                run,
                &post,
                RunState::Stopped,
                "T3 Code was disconnected, so this run no longer follows its thread",
            )?;
        }
    }
    Ok(())
}

/// `t3_connections`' `groups`: each group with its commission and how many
/// of this connection's runs are in it.
pub(crate) fn listed(cur: &Value) -> Value {
    let runs = |gid: &str| {
        cur["grouped"]
            .as_object()
            .map(|m| m.values().filter(|g| g["group"] == gid).count())
            .unwrap_or(0)
    };
    json!(cur["groups"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(gid, g)| json!({"id": gid, "name": g["name"], "commission": g["commission"], "runs": runs(gid)}))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_states() {
        let t = json!({"threadId": "a", "group": {"id": "g-1", "name": " Release "}});
        assert_eq!(group_of(&t), Some(("g-1", "Release")));
        for g in [
            json!(null),
            json!({"id": "", "name": "x"}),
            json!({"id": "a/b", "name": "x"}),
            json!({"id": "ok", "name": " "}),
            json!({"id": "x".repeat(65), "name": "x"}),
        ] {
            assert_eq!(group_of(&json!({ "group": g })), None);
        }
        assert_eq!(
            state_of(&json!({"status": "running", "waitingForInput": true})),
            RunState::NeedsApproval
        );
        assert_eq!(state_of(&json!({"status": "waiting"})), RunState::Running);
        assert_eq!(state_of(&json!({"status": "idle"})), RunState::Done);
        assert_eq!(
            state_of(&json!({"status": "interrupted"})),
            RunState::Stopped
        );
    }
}
