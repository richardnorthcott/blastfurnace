// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Sign-offs (feature `signoffs`): the engine works out who may answer and
//! which event to sign; this signs and sends it.

use crate::Client;
use anyhow::{anyhow, ensure, Result};
use blastfurnace_engine::SignoffQuery;
use blastfurnace_proto::now_ms;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

impl Client {
    /// See [`Client::needs_commissions`].
    fn needs_signoffs(&self) -> Result<()> {
        let caps = self
            .with_store(|st| st.meta_get("server_capabilities"))?
            .and_then(|x| serde_json::from_str::<Value>(&x).ok());
        ensure!(
            caps.is_none_or(|c| c["features"]["signoffs"].as_u64().unwrap_or(0) > 0),
            "unsupported: this server has no sign-offs yet; it needs a newer Blastfurnace"
        );
        Ok(())
    }

    /// Who is in the user groups the request names: only the server knows.
    fn signoff_group_members(&self, r: &Value) -> Result<BTreeMap<String, Vec<String>>> {
        let names = self.with_store(|st| st.signoff_groups(r))?;
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let sess = self.require_session()?;
        let all = self.get(&sess, "/v1/usergroups", Duration::from_secs(30))?;
        Ok(all
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| {
                let handle = g["handle"].as_str()?.to_string();
                let members = g["members"]
                    .as_array()?
                    .iter()
                    .filter_map(|m| m.as_str().map(str::to_string))
                    .collect();
                names.contains(&handle).then_some((handle, members))
            })
            .collect())
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let me = c.require_session()?.account;
    let text = |k: &str| r[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
    match action {
        "signoffs" => {
            let q = SignoffQuery {
                space: text("space"),
                post: text("post"),
                signoff: text("signoff"),
                state: text("state"),
                waiting: r["waiting"] == true,
            };
            c.with_store(|st| Ok(json!(st.signoffs(&me, &q, now_ms())?)))
        }
        "signoff_request" | "signoff_change" => {
            c.needs_signoffs()?;
            let mut r = r.clone();
            if action == "signoff_request" {
                ensure!(r["post"].is_string(), "invalid: post is required");
                for k in ["signoff", "cancel", "again"] {
                    r[k] = Value::Null;
                }
            } else {
                ensure!(r["signoff"].is_string(), "invalid: signoff is required");
            }
            // Who holds a role, and what the post says, as the host has it.
            let _ = c.sync_if_idle();
            let groups = c.signoff_group_members(&r)?;
            let plan = c.with_store(|st| st.plan_signoff(&me, &r, &groups, now_ms()))?;
            c.submit_plan(plan)
        }
        "signoff_answer" => {
            c.needs_signoffs()?;
            let _ = c.sync_if_idle();
            let plan = c.with_store(|st| st.plan_signoff_answer(&me, r, now_ms()))?;
            let mut out = c.submit_plan(plan)?;
            let id = text("signoff");
            let now = c.with_store(|st| {
                st.signoffs(
                    &me,
                    &SignoffQuery {
                        signoff: id,
                        ..Default::default()
                    },
                    now_ms(),
                )
            })?;
            out["state"] = json!(now.first().map(|i| &i.state));
            Ok(out)
        }
        "signoff_policies" => {
            let space = text("space").ok_or_else(|| anyhow!("invalid: space is required"))?;
            c.with_store(|st| st.signoff_policies(&me, &space))
        }
        "signoff_policy" => {
            c.needs_signoffs()?;
            let plan = c.with_store(|st| st.plan_signoff_policy(&me, r))?;
            c.submit_plan(plan)
        }
        _ => Err(anyhow!("unknown action {action}")),
    }
}
