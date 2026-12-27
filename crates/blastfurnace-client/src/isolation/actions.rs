// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The isolation actions: `isolation_settings`, `isolation_set`,
//! `agent_policy`, `agent_policy_set`.

use crate::actions::pct_pub as pct;
use crate::Client;
use anyhow::{anyhow, ensure, Context, Result};
use blastfurnace_proto::policy::Policy;
use blastfurnace_proto::Op;
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(30);

/// The fields of a policy in a request.
const POLICY_KEYS: &[&str] = &[
    "isolation_min",
    "files",
    "network",
    "credentials",
    "max_minutes",
    "cpus",
    "memory_gb",
    "disk_gb",
    "processes",
];

fn policy_of(r: &Value) -> Result<Policy> {
    let src = r.get("policy").filter(|p| p.is_object()).unwrap_or(r);
    let mut m = serde_json::Map::new();
    for k in POLICY_KEYS {
        if let Some(v) = src.get(*k).filter(|v| !v.is_null()) {
            m.insert(k.to_string(), v.clone());
        }
    }
    let p: Policy =
        serde_json::from_value(Value::Object(m)).map_err(|e| anyhow!("invalid: {e}"))?;
    p.validate()?;
    Ok(p)
}

/// An agent's account id from an id, `@handle` or handle.
fn agent_id(c: &Client, a: &str) -> Result<String> {
    if a == "*" {
        return Ok(a.into());
    }
    c.with_store(|st| {
        if st.account(a)?.is_some() {
            return Ok(a.to_string());
        }
        let h = a.strip_prefix('@').unwrap_or(a);
        Ok(st
            .account_by_handle(h)?
            .context("not found: no such agent")?
            .id)
    })
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "isolation_settings" => c.get(&sess, "/v1/isolation", T),
        "isolation_set" => {
            let mut b = serde_json::Map::new();
            for k in ["default", "minimum", "allow_none", "allow_scion"] {
                if let Some(v) = r.get(k) {
                    b.insert(k.into(), v.clone());
                }
            }
            c.post(&sess, "/v1/isolation", &Value::Object(b))
        }
        "agent_policy" => {
            let agent = r["agent"].as_str().context("invalid: agent")?;
            let mut q = format!("?agent={}", pct(agent));
            if let Some(sp) = r["space"].as_str() {
                q.push_str(&format!("&space={}", pct(sp)));
            }
            c.get(&sess, &format!("/v1/isolation/policy{q}"), T)
        }
        "agent_policy_set" => {
            let agent = agent_id(c, r["agent"].as_str().context("invalid: agent")?)?;
            let policy = policy_of(r)?;
            match r["space"].as_str() {
                // A space's own: an event, so every replica sees it; the
                // engine decides who may (space admins, never an agent,
                // never for themselves).
                Some(space) => {
                    ensure!(agent != "*", "invalid: name one agent for a space's policy");
                    ensure!(
                        agent != sess.account,
                        "forbidden: no one sets their own policy"
                    );
                    c.submit_now(
                        space,
                        Op::AgentPolicySet {
                            agent: agent.clone(),
                            policy,
                        },
                    )?;
                    Ok(json!({"agent": agent, "space": space, "ok": true}))
                }
                // Server-wide: the floor, kept by the server.
                None => c.post(
                    &sess,
                    "/v1/isolation/policy",
                    &json!({"agent": agent, "policy": policy}),
                ),
            }
        }
        _ => Err(anyhow!("unknown action {action}")),
    }
}
