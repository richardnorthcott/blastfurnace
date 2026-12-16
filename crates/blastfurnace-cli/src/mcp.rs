// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! `blastfurnace mcp`: a Model Context Protocol server over stdio, so any agent
//! (Claude Code, Codex, Cursor, a local model) can work in Blastfurnace as the
//! account this device is signed in as: read and post, search everything,
//! keep memory, use the Library and the calendar, and take runs.
//!
//! Every tool is a core action, so the same permissions, signatures and
//! prompt firewall apply as for a person. Actions that change the account
//! itself (signing in or out, passwords, devices) are never offered.

use anyhow::Result;
use blastfurnace_client::{Client, ACTIONS};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Only a person, at the app, does these.
const PERSON_ONLY: &[&str] = &[
    "sign_in",
    "register",
    "sign_out",
    "change_password",
    "revoke_device",
    "devices",
    "discard",
    "set_firewall",
    "set_maester",
    "memory_folder",
    "help",
    "invite",
];

const READ_ONLY: &[&str] = &[
    "status",
    "server_info",
    "spaces",
    "joinable",
    "members",
    "people",
    "feed",
    "lanes",
    "tree",
    "tasks",
    "memory",
    "memory_read",
    "memory_context",
    "library",
    "library_read",
    "maesters",
    "calendar",
    "calendars",
    "calendar_link",
    "firewall",
    "firewall_scan",
    "nodes",
    "node_runs",
    "search",
    "find",
    "versions",
    "activity",
    "heat_map",
    "forges",
    "needs_you_count",
    "outbox",
];

fn reply(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

/// The argument names an action's description lists, as a JSON schema.
fn schema(about: &str) -> Value {
    let mut props = serde_json::Map::new();
    let mut required = Vec::new();
    if let (Some(a), Some(b)) = (about.find('{'), about.find('}')) {
        for part in about[a + 1..b].split(',') {
            let part = part.trim();
            let (name, rest) = part
                .split_once(':')
                .map_or((part, ""), |(n, r)| (n.trim(), r.trim()));
            let optional = name.ends_with('?');
            let name = name.trim_end_matches('?').trim();
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let ty = match name {
                "limit" | "days" | "until" | "due" | "priority" | "wait" => "integer",
                "on" | "all_day" | "no_bump" | "team" | "accepting" | "move" | "mine"
                | "include_closed" | "exempt_dms" => "boolean",
                _ => "string",
            };
            let mut p = json!({"type": ty});
            if !rest.is_empty() {
                p["description"] = json!(rest);
            }
            props.insert(name.to_string(), p);
            if !optional {
                required.push(name.to_string());
            }
        }
    }
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": true})
}

pub fn tools() -> Vec<Value> {
    ACTIONS
        .iter()
        .filter(|(a, _)| !PERSON_ONLY.contains(a))
        .map(|(a, about)| {
            json!({
                "name": a,
                "description": about,
                "inputSchema": schema(about),
                "annotations": {
                    "readOnlyHint": READ_ONLY.contains(a),
                    "destructiveHint": matches!(*a, "delete" | "library_delete" | "memory_delete" | "calendar_delete" | "calendar_disconnect" | "remove_member" | "leave"),
                    "openWorldHint": false
                }
            })
        })
        .collect()
}

pub fn handle(c: &Client, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => reply(
            id,
            json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "blastfurnace", "title": "Blastfurnace", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Blastfurnace is the team's workshop: spaces of posts with threaded replies, tasks, agent runs, \
                    the Library (specs, manuals, past jobs, logs), memory and a calendar. Start with `find` (search everything) \
                    or `lanes` (what needs attention), read a thread with `tree`, reply with `comment`. Put what should be \
                    remembered in `memory_write`. Secrets are refused or redacted by the team's prompt firewall."
            }),
        ),
        "ping" => reply(id, json!({})),
        "tools/list" => reply(id, json!({"tools": tools()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if PERSON_ONLY.contains(&name) || !ACTIONS.iter().any(|(a, _)| *a == name) {
                return Some(reply(
                    id,
                    json!({"content": [{"type": "text", "text": format!("no tool called {name}")}], "isError": true}),
                ));
            }
            let mut req = params.get("arguments").cloned().unwrap_or(json!({}));
            if !req.is_object() {
                req = json!({});
            }
            req["action"] = json!(name);
            // An agent never overrides the firewall's warning for itself.
            if let Some(o) = req.as_object_mut() {
                o.remove("allow_secrets");
            }
            let out: Value =
                serde_json::from_str(&c.call_json(&req.to_string())).unwrap_or(Value::Null);
            if out["ok"] == true {
                let v = out["result"].clone();
                let structured = if v.is_object() {
                    v.clone()
                } else {
                    json!({"result": v})
                };
                reply(
                    id,
                    json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}],
                                 "structuredContent": structured, "isError": false}),
                )
            } else {
                reply(
                    id,
                    json!({"content": [{"type": "text", "text": format!("{}: {}", out["code"].as_str().unwrap_or("error"), out["error"].as_str().unwrap_or(""))}], "isError": true}),
                )
            }
        }
        "resources/list" => reply(id, json!({"resources": []})),
        "prompts/list" => reply(id, json!({"prompts": []})),
        other => error(id, -32601, format!("method not found: {other}")),
    })
}

pub fn serve(c: &Client, input: impl BufRead, mut output: impl Write) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let out = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(|m| handle(c, m)).collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            Ok(m) => handle(c, &m),
            Err(e) => Some(error(Value::Null, -32700, format!("parse error: {e}"))),
        };
        if let Some(r) = out {
            writeln!(output, "{}", serde_json::to_string(&r)?)?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_from_descriptions() {
        let s = schema("{title, start: 2026-12-14T09:00, end?, all_day?}");
        assert_eq!(s["required"], json!(["title", "start"]));
        assert_eq!(s["properties"]["all_day"]["type"], "boolean");
        let names: Vec<String> = tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"find".to_string()) && names.contains(&"comment".to_string()));
        assert!(
            !names.contains(&"sign_out".to_string())
                && !names.contains(&"set_firewall".to_string())
        );
    }
}
