// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Commissions (feature `commissions`): agent runs in one space working
//! toward one outcome. The engine decides who may do what and which events
//! to sign; this signs and sends them.

use crate::Client;
use anyhow::{anyhow, bail, ensure, Result};
use blastfurnace_engine::FloorPlan;
use serde_json::{json, Value};

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("invalid: {k} is required"))
}

/// A list of run ids: an array, or text with commas or spaces between.
fn ids(v: &Value) -> Result<Option<Vec<String>>> {
    Ok(match v {
        Value::Null => None,
        Value::String(t) => Some(
            t.split([',', ' '])
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect(),
        ),
        Value::Array(a) => Some(
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| anyhow!("invalid: runs is a list of run ids"))
                })
                .collect::<Result<_>>()?,
        ),
        _ => bail!("invalid: runs is a list of run ids"),
    })
}

impl Client {
    /// A server that doesn't know the events would refuse them one by one;
    /// say so before signing anything. One not asked yet isn't blamed.
    pub(crate) fn needs_commissions(&self) -> Result<()> {
        let caps = self
            .with_store(|st| st.meta_get("server_capabilities"))?
            .and_then(|x| serde_json::from_str::<Value>(&x).ok());
        ensure!(
            caps.is_none_or(|c| c["features"]["commissions"].as_u64().unwrap_or(0) > 0),
            "unsupported: this server has no commissions yet; it needs a newer Blastfurnace"
        );
        Ok(())
    }

    /// Sends a plan's ops; one refused by the host is dropped from what the
    /// plan says was done and put in `refused`, and the rest still go.
    /// `key` is the list in the answer (`changed`, `reviewed`).
    fn submit_each(&self, plan: FloorPlan, key: &str) -> Result<Value> {
        use blastfurnace_proto::Op;
        let mut out = plan.out;
        let mut events = Vec::new();
        let mut pending = false;
        let mut failed: Vec<(String, String)> = Vec::new();
        for op in plan.ops {
            let run = match &op {
                Op::RunSet { run, .. } | Op::RunReview { run, .. } => Some(run.clone()),
                _ => None,
            };
            match self.submit_now(&plan.space, op) {
                Ok(sent) => {
                    pending |= sent["pending"].as_bool().unwrap_or(false);
                    events.push(sent["event"].clone());
                }
                Err(e) => match run {
                    Some(r) => failed.push((r, e.to_string())),
                    None => return Err(e),
                },
            }
        }
        for (run, why) in failed {
            if let Some(a) = out[key].as_array_mut() {
                a.retain(|x| x != run.as_str());
            }
            let why = why.trim_start_matches("forbidden: ").to_string();
            if let Some(a) = out["refused"].as_array_mut() {
                a.push(json!({"run": run, "reason": why}));
            }
        }
        out["events"] = json!(events);
        out["pending"] = json!(pending);
        Ok(out)
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let me = c.require_session()?.account;
    match action {
        "commissions" => {
            let mut rows = c.with_store(|st| {
                Ok(serde_json::to_value(st.commissions(
                    &me,
                    r["space"].as_str(),
                    r["commission"].as_str(),
                    r["archived"].as_bool().unwrap_or(false),
                    r["status"].as_str().filter(|x| !x.is_empty()),
                )?)?)
            })?;
            // What their cloud sandboxes cost (feature `sandboxes`).
            let _ = crate::sandbox::actions::add_estimates(c, &mut rows);
            Ok(rows)
        }
        "commission" => {
            c.needs_commissions()?;
            let plan = c.with_store(|st| st.plan_commission(&me, r))?;
            c.submit_plan(plan)
        }
        "commission_run" => {
            c.needs_commissions()?;
            let mut runs = ids(&r["runs"])?.unwrap_or_default();
            if let Some(one) = r["run"].as_str() {
                runs.push(one.to_string());
            }
            let on = r["on"].as_bool().unwrap_or(true);
            let plan =
                c.with_store(|st| st.plan_commission_run(&me, s(r, "commission")?, &runs, on))?;
            c.submit_plan(plan)
        }
        "commission_control" => {
            c.needs_commissions()?;
            let (id, what) = (s(r, "commission")?, s(r, "do")?);
            // See runs others started since.
            let _ = c.sync_if_idle();
            // The commission first: from then on nothing queued in it
            // starts. Only then which runs to stop, from what the host has,
            // so one that was being placed meanwhile is among them.
            let flag = c.with_store(|st| st.plan_commission_flag(&me, id, what))?;
            let flagged = !flag.ops.is_empty();
            let first = c.submit_plan(flag)?;
            if flagged {
                let _ = c.sync_quiet(0);
            }
            let plan = c.with_store(|st| st.plan_commission_control(&me, id, what))?;
            let mut out = c.submit_each(plan, "changed")?;
            let mut events = first["events"].as_array().cloned().unwrap_or_default();
            events.extend(out["events"].as_array().cloned().unwrap_or_default());
            out["events"] = json!(events);
            out["pending"] = json!(first["pending"] == true || out["pending"] == true);
            Ok(out)
        }
        "commission_review" => {
            c.needs_commissions()?;
            let runs = ids(&r["runs"])?;
            // Judge what the host has now: a run may have finished, or
            // started, since.
            let _ = c.sync_if_idle();
            let plan = c.with_store(|st| {
                st.plan_commission_review(
                    &me,
                    s(r, "commission")?,
                    s(r, "verdict")?,
                    r["note"].as_str(),
                    runs.as_deref(),
                )
            })?;
            c.submit_each(plan, "reviewed")
        }
        other => bail!("unknown action {other}"),
    }
}
