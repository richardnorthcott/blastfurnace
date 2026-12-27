// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Isolation (feature `isolation`): the server's setting (which level runs
//! get, the minimum, whether `none` is allowed at all) and server-wide
//! agent policies, the floor every space's policy is combined with.
//!
//! A space's own policy for an agent is an `agent_policy_set` event, so
//! every replica holds it and the engine decides who may set it. What this
//! server adds is for its own nodes: a floor that a space can tighten but
//! never loosen (the stricter of the two wins, limit by limit). Nodes ask
//! for a run's effective policy before starting it, enforce it, and sign
//! what they enforced on the run.

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    routing::get,
    Json, Router,
};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use blastfurnace_proto::policy::{choose_offer, Level, Policy, Settings};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS srv_isolation(k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS srv_agent_policies(
    agent TEXT PRIMARY KEY,
    policy TEXT NOT NULL,
    set_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// The server-wide policy for every agent.
pub const ALL: &str = "*";

pub fn settings(s: &Store) -> Result<Settings> {
    let v: Option<String> = s
        .conn()
        .query_row(
            "SELECT v FROM srv_isolation WHERE k = 'settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn is_agent(s: &Store, account: &str) -> Result<bool> {
    Ok(s.account(account)?.is_some_and(|a| a.agent))
}

fn may_change(s: &Store, who: &str, device: &str) -> Result<bool> {
    Ok(db::is_admin(s, who)? && !is_agent(s, who)? && device != "admin-key")
}

/// Server admins in person: not an agent, not an admin key.
fn admin_in_person(s: &Store, who: &str, device: &str, what: &str) -> Result<()> {
    ensure!(
        db::is_admin(s, who)? && !is_agent(s, who)?,
        "forbidden: only a server admin {what}"
    );
    ensure!(
        device != "admin-key",
        "forbidden: that's done in the app, not with an admin key"
    );
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct SetB {
    #[serde(default, deserialize_with = "crate::sandboxes::present")]
    pub default: Option<Option<Level>>,
    #[serde(default)]
    pub minimum: Option<Level>,
    #[serde(default)]
    pub allow_none: Option<bool>,
    #[serde(default)]
    pub allow_scion: Option<bool>,
}

/// `isolation_set`.
pub fn set(s: &Store, who: &str, device: &str, b: SetB) -> Result<Value> {
    admin_in_person(s, who, device, "changes isolation")?;
    let mut st = settings(s)?;
    if let Some(d) = b.default {
        st.default = d;
    }
    if let Some(m) = b.minimum {
        st.minimum = m;
    }
    if let Some(a) = b.allow_none {
        st.allow_none = a;
        if !a {
            if st.minimum == Level::None {
                st.minimum = Level::Account;
            }
            if st.default == Some(Level::None) {
                st.default = None;
            }
        }
    }
    if let Some(a) = b.allow_scion {
        st.allow_scion = a;
    }
    st.validate()?;
    s.conn().execute(
        "INSERT INTO srv_isolation(k, v) VALUES ('settings', ?1) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        [serde_json::to_string(&st)?],
    )?;
    db::audit(s, who, "isolation_set", &serde_json::to_string(&st)?)?;
    settings_json(s, &st, who, device)
}

/// `isolation_settings`.
pub fn settings_json(s: &Store, st: &Settings, who: &str, device: &str) -> Result<Value> {
    let mut v = json!({
        "default": st.default,
        "minimum": st.minimum,
        "allow_none": st.allow_none,
        "allow_scion": st.allow_scion,
        "can_change": may_change(s, who, device)?,
    });
    let mut warn = vec![];
    if st.allow_none {
        warn.push("Runs may go without isolation: an agent on such a run can do anything its node's account can");
    }
    if st.allow_scion {
        warn.push("Scion crews may run: Blastfurnace takes Scion's word for how their containers are kept apart, and their agents don't ask before they use a tool");
    }
    if !warn.is_empty() {
        v["warning"] = json!(warn.join(". "));
    }
    Ok(v)
}

fn server_policy(s: &Store, agent: &str) -> Result<Option<Policy>> {
    let v: Option<String> = s
        .conn()
        .query_row(
            "SELECT policy FROM srv_agent_policies WHERE agent = ?1",
            [agent],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.and_then(|v| serde_json::from_str(&v).ok()))
}

/// The server's floor for `agent`: the policy for all agents and its own,
/// the stricter of each limit.
pub fn floor(s: &Store, agent: &str) -> Result<Policy> {
    let all = server_policy(s, ALL)?.unwrap_or_default();
    Ok(match agent {
        ALL => all,
        a => Policy::stricter(&all, &server_policy(s, a)?.unwrap_or_default()),
    })
}

/// The policy a run of `agent` in `space` gets: the server's floor, then
/// the space's own, each limit the stricter; the level at least the
/// server's minimum.
pub fn effective(s: &Store, agent: &str, space: Option<&str>) -> Result<Policy> {
    let st = settings(s)?;
    let mut p = floor(s, agent)?;
    if let Some(sp) = space {
        if let Some(own) = s.agent_policies(sp, Some(agent))?.into_iter().next() {
            p = Policy::stricter(&p, &own.policy);
        }
    }
    p.isolation_min = Some(blastfurnace_proto::policy::minimum(&st, &p));
    Ok(p)
}

/// An account id, `@handle` or handle; `*` for every agent.
pub(crate) fn resolve(s: &Store, agent: &str) -> Result<String> {
    if agent == ALL {
        return Ok(ALL.into());
    }
    if s.account(agent)?.is_some() {
        return Ok(agent.to_string());
    }
    let h = agent.strip_prefix('@').unwrap_or(agent);
    Ok(s.account_by_handle(h)?
        .context("not found: no such agent")?
        .id)
}

/// `agent_policy`: the policy set at this level (the space's, or the
/// server-wide one), the floor's level, the credentials a run may be given
/// and what a run gets. Members of the space, server admins and the agent
/// itself may look.
pub fn show(s: &Store, who: &str, agent: &str, space: Option<&str>) -> Result<Value> {
    let agent = resolve(s, agent)?;
    match space {
        Some(sp) => ensure!(
            s.role(sp, who)?.is_some() || db::is_admin(s, who)?,
            "forbidden: you're not in that space"
        ),
        None => ensure!(
            db::is_admin(s, who)? || who == agent,
            "forbidden: a server admin sees server-wide policies"
        ),
    }
    let st = settings(s)?;
    let fl = floor(s, &agent)?;
    let row = match space {
        Some(sp) => s.agent_policies(sp, Some(&agent))?.into_iter().next(),
        None => None,
    };
    let policy = match (space, &row) {
        (Some(_), Some(r)) => r.policy.clone(),
        (Some(_), None) => Policy::default(),
        (None, _) => server_policy(s, &agent)?.unwrap_or_default(),
    };
    let eff = effective(s, &agent, space)?;
    Ok(json!({
        "agent": agent,
        "space": space,
        "policy": policy,
        "floor": blastfurnace_proto::policy::minimum(&st, &fl),
        "floor_policy": fl,
        // The server's floor names them; none named means none are given.
        "credentials_available": fl.credentials.clone().unwrap_or_default(),
        "effective": eff,
        "set_by": row.as_ref().map(|r| &r.set_by),
        "updated_at": row.as_ref().map(|r| r.updated_at),
    }))
}

/// `agent_policy_set` without a space: the server-wide floor, for one
/// agent or all (`*`). A space's own is an event the client signs.
pub fn set_server(
    s: &Store,
    who: &str,
    device: &str,
    agent: &str,
    policy: Policy,
) -> Result<Value> {
    admin_in_person(s, who, device, "sets server-wide agent policies")?;
    let agent = resolve(s, agent)?;
    ensure!(agent != who, "forbidden: no one sets their own policy");
    if agent != ALL {
        ensure!(is_agent(s, &agent)?, "invalid: that account isn't an agent");
    }
    policy.validate()?;
    s.conn().execute(
        "INSERT INTO srv_agent_policies(agent, policy, set_by, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(agent) DO UPDATE SET policy = excluded.policy, set_by = excluded.set_by,
           updated_at = excluded.updated_at",
        params![agent, serde_json::to_string(&policy)?, who, now_ms()],
    )?;
    db::audit(
        s,
        who,
        "agent_policy_set",
        &format!("{agent}: {}", serde_json::to_string(&policy)?),
    )?;
    show(s, who, &agent, None)
}

/// What a run of `agent` in `space` would get on the space's nodes, for
/// `sandbox_check`: `{isolation, enforced_preview, gaps, can_start,
/// reason?}`.
pub fn preview(
    s: &Store,
    viewer: &str,
    agent: &str,
    space: &str,
    node: Option<&str>,
) -> Result<Value> {
    let st = settings(s)?;
    let p = effective(s, agent, Some(space))?;
    let nodes = s.nodes(viewer, Some(space))?;
    let mut best: Option<blastfurnace_proto::policy::Offer> = None;
    let mut why = String::new();
    for n in nodes
        .iter()
        // Nodes that only run sandboxes don't take ordinary runs.
        .filter(|n| {
            n.accepting
                && node.is_none_or(|d| d == n.device)
                && (n.runners.is_empty()
                    || !n
                        .runners
                        .iter()
                        .all(|r| r.starts_with(blastfurnace_engine::SANDBOX_RUNNER)))
        })
    {
        match choose_offer(&n.isolation, &st, &p) {
            Ok(o) if best.as_ref().is_none_or(|b| o.level > b.level) => best = Some(o),
            Ok(_) => {}
            Err(e) => why = e,
        }
    }
    let min = p.isolation_min.unwrap_or(Level::Account);
    Ok(match best {
        Some(o) => {
            use blastfurnace_proto::policy::Enforced;
            // As the node will work it out, and what the node itself says.
            let mut e = Enforced::expected(o.level, &o.backend, &p);
            e.note_unenforced(&p);
            let mut gaps = o.gaps;
            for g in e.gaps {
                if !gaps.contains(&g) {
                    gaps.push(g);
                }
            }
            json!({
                "isolation": o.level,
                "enforced_preview": {
                    "isolation": e.isolation, "network": e.network, "files": e.files,
                    "limits": e.limits, "credentials": p.credentials.unwrap_or_default(),
                },
                "gaps": gaps,
                "can_start": true,
            })
        }
        None => json!({
            "isolation": null,
            "enforced_preview": null,
            "gaps": [],
            "can_start": false,
            "reason": if why.is_empty() {
                format!("no node here offers isolation at level {} or stronger", min.name())
            } else {
                why
            },
        }),
    })
}

// MARK: Routes

async fn get_settings(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| settings_json(s, &settings(s)?, &a.account, &a.device))
        })
        .await?,
    ))
}

async fn post_settings(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<SetB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| set(s, &a.account, &a.device, b))).await?,
    ))
}

#[derive(Deserialize)]
struct PolicyQ {
    agent: String,
    #[serde(default)]
    space: Option<String>,
}

async fn get_policy(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<PolicyQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| show(s, &a.account, &q.agent, q.space.as_deref())))
            .await?,
    ))
}

#[derive(Deserialize)]
struct PolicyB {
    agent: String,
    policy: Policy,
}

async fn post_policy(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<PolicyB>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| set_server(s, &a.account, &a.device, &b.agent, b.policy))
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/isolation", get(get_settings).post(post_settings))
        .route("/v1/isolation/policy", get(get_policy).post(post_policy))
}
