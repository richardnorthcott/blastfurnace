// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The remote MCP servers granted to a run's agent, for an agent that
//! speaks ACP.
//!
//! The agent is told of an address on this machine for each, and what it
//! sends there goes on through the server, as this node and for this run
//! only. The address has a secret of its own that is good while the run
//! lasts; the node's session and the MCP servers' tokens are never given
//! to the agent. What may be changed through a server is the server's to
//! say (feature `mcp.changes`).

use crate::isolation::proxy::{Asked, Relay, Told};
use crate::Client;
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The longest message an agent sends an MCP server.
pub(crate) const MAX_BODY: usize = 4 * 1024 * 1024;

/// Longer than the server waits for a person's answer or an MCP server.
const PATIENCE: Duration = Duration::from_secs(150);

/// What the node says to the server, kept up to date by the run.
#[derive(Clone)]
pub(crate) struct Session(Arc<Mutex<(String, String)>>);

impl Session {
    pub(crate) fn renew(&self, c: &Client) {
        if let Ok(s) = c.require_session() {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = (s.server, s.token);
        }
    }
}

/// `(id, name)` of the servers `agent` may use in `space`, each under a
/// name of its own.
fn granted(list: &Value, agent: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for m in list.as_array().into_iter().flatten() {
        let ours = m["granted_to"]
            .as_array()
            .is_some_and(|g| g.iter().any(|a| a == agent));
        let (Some(id), true) = (m["id"].as_str(), ours && m["status"] == "connected") else {
            continue;
        };
        // Agents make tool names of it.
        let base: String = m["name"]
            .as_str()
            .unwrap_or("mcp")
            .chars()
            .map(|c| match c.is_ascii_alphanumeric() {
                true => c.to_ascii_lowercase(),
                false => '-',
            })
            .take(40)
            .collect();
        let base = match base.trim_matches('-') {
            "" => "mcp".to_string(),
            b => b.to_string(),
        };
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|(_, x)| *x == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        out.push((id.to_string(), name));
    }
    out
}

/// What the server refused, as an answer an agent can read: MCP clients
/// show little of an HTTP error.
fn refusal(status: u16, asked: &[u8], body: &[u8]) -> Option<Value> {
    if status < 400 {
        return None;
    }
    let why = serde_json::from_slice::<Value>(body).ok()?["error"]
        .as_str()?
        .to_string();
    let id = serde_json::from_slice::<Value>(asked).ok()?["id"].clone();
    (!id.is_null())
        .then(|| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": why}}))
}

/// A run's way to its MCP servers.
pub(crate) struct Way {
    pub relay: Relay,
    /// Each server's name and its path on the relay's port.
    pub paths: Vec<(String, String)>,
    pub session: Session,
}

/// The way for a run, or `None` when nothing is granted to its agent.
pub(crate) fn relay(c: &Client, space: &str, agent: &str, run: &str) -> Result<Option<Way>> {
    let list = c.call(&json!({"action": "mcp_servers", "space": space}))?;
    let servers = granted(&list, agent);
    if servers.is_empty() {
        return Ok(None);
    }
    let session = Session(Arc::new(Mutex::new(Default::default())));
    session.renew(c);
    let secret = blastfurnace_proto::new_id("rl");
    let mut paths = vec![];
    let mut known = vec![];
    for (id, name) in servers {
        let path = format!("/mcp/{secret}/{id}");
        paths.push((name, path.clone()));
        known.push((path, id));
    }
    let (http, s2, run) = (c.http.clone(), session.clone(), run.to_string());
    let relay = Relay::new(MAX_BODY, move |a: &Asked| {
        let (_, id) = known.iter().find(|(p, _)| *p == a.path)?;
        if a.method != "POST" {
            // No stream of its own to listen to, and no session to end.
            return Some(Told::plain(405));
        }
        let (server, token) = s2.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut r = http
            .post(format!(
                "{}/v1/mcp/{id}/rpc?run={run}",
                server.trim_end_matches('/')
            ))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .timeout(PATIENCE);
        for k in [
            "accept",
            "mcp-session-id",
            "mcp-protocol-version",
            "mcp-method",
            "mcp-name",
        ] {
            if let Some(v) = a.header(k) {
                r = r.header(k, v);
            }
        }
        let Ok(resp) = r.body(a.body.clone()).send() else {
            return Some(Told::plain(502));
        };
        let head = |k: &str| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = ["content-type", "mcp-session-id"]
            .iter()
            .filter_map(|k| Some((k.to_string(), head(k)?)))
            .collect();
        let body = resp.bytes().map(|b| b.to_vec()).unwrap_or_default();
        if let Some(said) = refusal(status, &a.body, &body) {
            return Some(Told {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: said.to_string().into_bytes(),
            });
        }
        Some(Told {
            // 401 would send the agent looking for a sign-in of its own.
            status: if status == 401 { 502 } else { status },
            headers,
            body,
        })
    });
    Ok(Some(Way {
        relay,
        paths,
        session,
    }))
}

/// What `session/new` says of them.
pub(crate) fn servers(port: u16, paths: &[(String, String)]) -> Value {
    paths
        .iter()
        .map(|(name, path)| {
            json!({"type": "http", "name": name, "url": format!("http://127.0.0.1:{port}{path}"), "headers": []})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_granted_and_connected() {
        let m = |id: &str, name: &str, st: &str, to: &[&str]| json!({"id": id, "name": name, "status": st, "granted_to": to});
        let list = json!([
            m("1", "FrontierStack (Aiko)", "connected", &["a_net"]),
            m("2", "frontierstack aiko", "connected", &["a_net", "a_x"]),
            m("3", "Other", "connected", &["a_x"]),
            m("4", "Off", "needs sign-in", &["a_net"]),
            m("5", "語", "connected", &["a_net"]),
        ]);
        assert_eq!(
            granted(&list, "a_net"),
            [
                ("1".into(), "frontierstack--aiko".into()),
                ("2".into(), "frontierstack-aiko".into()),
                ("5".into(), "mcp".into())
            ]
        );
    }
}
