// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Lending your AI to teammates, and borrowing theirs (feature `ai.lend`).
//!
//! The server keeps offers and requests and only routes; runs stay
//! ordinary signed Forge Floor runs. Where the server answers `sign` (the
//! ops a request, an answer or a withdrawal needs), these actions sign
//! them with this device and send them, like `agent_start`. The lender's
//! worker asks `ai_borrow_check` before it starts someone else's run and
//! reports with `ai_borrow_done` after. The actions are listed, with the
//! others, in `actions::ACTIONS`.

use crate::Client;
use anyhow::{anyhow, Result};
use blastfurnace_proto::Op;
use serde_json::{json, Value};
use std::time::Duration;

fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| anyhow!("{k} is required"))
}

fn q(v: &Value, k: &str) -> Option<String> {
    v[k].as_str()
        .filter(|x| !x.is_empty())
        .map(crate::actions::pct_pub)
}

/// The request's own members, without `action`.
fn body(r: &Value) -> Value {
    let mut b = r.clone();
    if let Some(o) = b.as_object_mut() {
        o.remove("action");
    }
    b
}

/// Signs and sends the ops the server handed back in `sign`, in order;
/// answers the server's answer with the events instead of the ops.
fn sign_all(c: &Client, mut out: Value) -> Result<Value> {
    let ops = out
        .as_object_mut()
        .and_then(|o| o.remove("sign"))
        .unwrap_or(json!([]));
    let ops = ops.as_array().cloned().unwrap_or_default();
    if !ops.is_empty() {
        // The ops may change runs others signed: see them first.
        let _ = c.sync_quiet(0);
    }
    let mut events = Vec::new();
    let mut pending = false;
    for x in ops {
        let space = s(&x, "space")?.to_string();
        let op: Op = serde_json::from_value(x["op"].clone())
            .map_err(|e| anyhow!("the server sent an op this client can't read: {e}"))?;
        let sent = c.submit_now(&space, op)?;
        pending |= sent["pending"].as_bool().unwrap_or(false);
        events.push(sent["event"].clone());
    }
    out["events"] = json!(events);
    out["pending"] = json!(pending);
    Ok(out)
}

/// Whether the server says it has no `ai.lend` (then every run on a node
/// is the node's to take, as before).
fn server_lacks(c: &Client) -> bool {
    c.with_store(|st| st.meta_get("server_capabilities"))
        .ok()
        .flatten()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .is_some_and(|caps| caps["features"]["ai.lend"].as_u64().unwrap_or(0) == 0)
}

pub(crate) fn run(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let t = Duration::from_secs(20);
    match action {
        "ai_offer_set" => c.post(&sess, "/v1/ai/offers", &body(r)),
        "ai_offers" => c.get(&sess, "/v1/ai/offers", t),
        "ai_offer_revoke" => {
            let out = c.post(
                &sess,
                &format!("/v1/ai/offers/{}/revoke", s(r, "offer")?),
                &json!({"pause": r["pause"].as_bool().unwrap_or(false), "running": r["running"].as_str()}),
            )?;
            sign_all(c, out)
        }
        "ai_borrow_request" => {
            let out = c.post(&sess, "/v1/ai/borrow", &body(r))?;
            sign_all(c, out)
        }
        "ai_borrow_requests" => {
            let mut path = "/v1/ai/borrow?".to_string();
            for k in ["dir", "status"] {
                if let Some(v) = q(r, k) {
                    path.push_str(&format!("{k}={v}&"));
                }
            }
            c.get(&sess, path.trim_end_matches(['?', '&']), t)
        }
        "ai_borrow_answer" => {
            let approve = r["approve"]
                .as_bool()
                .ok_or_else(|| anyhow!("approve (true or false) is required"))?;
            let mut b = json!({"approve": approve});
            if let Some(l) = r.get("limits").filter(|l| !l.is_null()) {
                b["limits"] = l.clone();
            }
            // Pressed on a card: the card's post goes along, and the server
            // checks it is the request's own card.
            if let Some(p) = r["post"].as_str() {
                b["post"] = json!(p);
            }
            let out = c.post(
                &sess,
                &format!("/v1/ai/borrow/{}/answer", s(r, "request")?),
                &b,
            )?;
            sign_all(c, out)
        }
        "ai_usage" => {
            let mut path = "/v1/ai/usage?".to_string();
            if let Some(v) = q(r, "as") {
                path.push_str(&format!("as={v}&"));
            }
            if let Some(v) = q(r, "with") {
                path.push_str(&format!("with={v}&"));
            }
            c.get(&sess, path.trim_end_matches(['?', '&']), t)
        }
        "ai_borrow_check" => {
            if server_lacks(c) {
                return Ok(json!({"allowed": true, "borrowed": false}));
            }
            c.post(
                &sess,
                "/v1/ai/check",
                &json!({"run": s(r, "run")?, "sandbox": r["sandbox"] == true}),
            )
        }
        "ai_borrow_tool_ask" => c.post(&sess, "/v1/ai/tool_ask", &body(r)),
        "ai_borrow_done" => {
            if server_lacks(c) {
                return Ok(json!({"borrowed": false}));
            }
            c.post(&sess, "/v1/ai/done", &body(r))
        }
        other => Err(anyhow!("unknown action {other}")),
    }
}
