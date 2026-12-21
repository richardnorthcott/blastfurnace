// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The sandbox actions (feature `sandboxes`): the server decides and keeps
//! the money; these ask it.

use crate::actions::pct_pub as pct;
use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

impl Client {
    pub(crate) fn needs_sandboxes(&self) -> Result<()> {
        let caps = self
            .with_store(|st| st.meta_get("server_capabilities"))?
            .and_then(|x| serde_json::from_str::<Value>(&x).ok());
        ensure!(
            caps.is_none_or(|c| c["features"]["sandboxes"].as_u64().unwrap_or(0) > 0),
            "unsupported: this server has no sandboxes yet; it needs a newer Blastfurnace"
        );
        Ok(())
    }
}

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| anyhow!("invalid: {k} is required"))
}

/// Only the fields the server reads: the ask stays here.
fn start_body(r: &Value) -> Value {
    json!({
        "space": r["space"], "agents": agents(r), "sandbox": r["sandbox"],
        "repo": r["repo"], "branch": r["branch"], "commission": r["commission"],
    })
}

/// `sandbox_check` for any start: with or without a sandbox.
fn check_body(c: &Client, r: &Value) -> Result<Value> {
    let mut b = start_body(r);
    if r["sandbox"].is_null() {
        b.as_object_mut().map(|o| o.remove("sandbox"));
        let node = match r["node"].as_str() {
            Some("here") => Some(c.require_session()?.device),
            Some("any") | None => None,
            Some(d) => Some(d.to_string()),
        };
        b["node"] = json!(node);
    }
    Ok(b)
}

fn agents(r: &Value) -> Vec<String> {
    match &r["agents"] {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        Value::String(t) => t
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => vec![],
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    c.needs_sandboxes()?;
    let sess = c.require_session()?;
    let t = Duration::from_secs(30);
    match action {
        "sandbox_providers" => {
            let q = match r["space"].as_str() {
                Some(sp) => format!("?space={}", pct(sp)),
                None => String::new(),
            };
            c.get(&sess, &format!("/v1/sandboxes/providers{q}"), t)
        }
        "sandbox_connect" => {
            let mut b = r.clone();
            b.as_object_mut().map(|o| o.remove("action"));
            // A key test takes a while.
            c.post_long(
                &sess,
                "/v1/sandboxes/providers",
                &b,
                Duration::from_secs(60),
            )
        }
        "sandbox_update" => {
            let id = s(r, "id")?.to_string();
            let mut b = r.clone();
            b.as_object_mut().map(|o| o.remove("action"));
            c.post_long(
                &sess,
                &format!("/v1/sandboxes/providers/{}", pct(&id)),
                &b,
                Duration::from_secs(60),
            )
        }
        "sandbox_disconnect" => c.delete(
            &sess,
            &format!("/v1/sandboxes/providers/{}", pct(s(r, "id")?)),
        ),
        "sandbox_check" => {
            ensure!(
                r["sandbox"].is_null() || r["sandbox"].is_object(),
                "invalid: sandbox is {{provider, size?, minutes?, skills?, network?}}"
            );
            c.post(&sess, "/v1/sandboxes/check", &check_body(c, r)?)
        }
        "sandboxes" => {
            let mut q = vec![];
            for k in ["space", "run"] {
                if let Some(v) = r[k].as_str() {
                    q.push(format!("{k}={}", pct(v)));
                }
            }
            let q = if q.is_empty() {
                String::new()
            } else {
                format!("?{}", q.join("&"))
            };
            c.get(&sess, &format!("/v1/sandboxes{q}"), t)
        }
        "sandbox_stop" => c.post(
            &sess,
            &format!("/v1/sandboxes/{}/stop", pct(s(r, "id")?)),
            &json!({}),
        ),
        "sandbox_extend" => {
            let m = r["minutes"]
                .as_i64()
                .context("invalid: minutes is a number")?;
            c.post_long(
                &sess,
                &format!("/v1/sandboxes/{}/extend", pct(s(r, "id")?)),
                &json!({"minutes": m}),
                Duration::from_secs(60),
            )
        }
        other => bail!("unknown action {other}"),
    }
}

/// `agent_start` with `sandbox`: planned here first, so a start that can't
/// happen reserves nothing; then the server reserves the money and names
/// the node and the run ids, and the same plan is made with them.
pub(crate) fn agent_start(c: &Client, r: &Value) -> Result<Value> {
    c.needs_sandboxes()?;
    ensure!(
        r["node"].is_null(),
        "invalid: give node or sandbox, not both: a sandbox picks its own machine"
    );
    ensure!(
        r["sandbox"]["provider"]
            .as_str()
            .is_some_and(|p| !p.is_empty()),
        "invalid: sandbox is {{provider, size?, minutes?, skills?, network?}}"
    );
    let sess = c.require_session()?;
    let agents = agents(r);
    let commission = r["commission"].as_str().map(str::to_string);
    if commission.is_some() {
        c.needs_commissions()?;
    }
    let plan = |node: &str| {
        c.with_store(|st| {
            st.plan_agent_start(
                &sess.account,
                s(r, "space")?,
                s(r, "ask")?,
                &agents,
                Some(node),
                r["title"].as_str(),
                r["post"].as_str(),
                commission.as_deref(),
            )
        })
    };
    let res = c.post(&sess, "/v1/sandboxes/reserve", &start_body(r))?;
    let node = res["node"].as_str().context("the server named no node")?;
    let runs: Vec<String> = serde_json::from_value(res["runs"].clone())?;
    let p = plan(node)?.with_runs(&runs)?;
    c.submit_plan(p)
}

/// `commissions` rows gain `usd_estimate` when one of their runs had a
/// cloud sandbox.
pub(crate) fn add_estimates(c: &Client, rows: &mut Value) -> Result<()> {
    let Some(list) = rows.as_array_mut() else {
        return Ok(());
    };
    let ids: Vec<String> = list
        .iter()
        .filter(|x| {
            x["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|r| r["sandbox"].is_object() && r["sandbox"]["local"] != true)
        })
        .filter_map(|x| x["id"].as_str().map(str::to_string))
        .collect();
    if ids.is_empty() || c.needs_sandboxes().is_err() {
        return Ok(());
    }
    let sess = c.require_session()?;
    let est = c.get(
        &sess,
        &format!("/v1/sandboxes?commissions={}", pct(&ids.join(","))),
        Duration::from_secs(20),
    )?;
    for x in list.iter_mut() {
        if let Some(v) = x["id"].as_str().and_then(|id| est.get(id)).cloned() {
            x["usd_estimate"] = v;
        }
    }
    Ok(())
}
