// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The Model Context Protocol server: `blastfurnace mcp` over stdio, and the
//! server's `/mcp` for Claude and ChatGPT connectors. Any agent
//! (Claude Code, Codex, Cursor, a local model) can work in Blastfurnace as the
//! account this device is signed in as: read and post, search everything,
//! keep memory, use the Library and the calendar, and take runs.
//!
//! Every tool is a core action, so the same permissions, signatures and
//! prompt firewall apply as for a person. What a connection may do beyond
//! reading, posting and reporting its own work is what a person granted it
//! ([`Access`]); each action says what it can do ([`crate::capability`]),
//! and some things (credentials, administrators, the account, a person's own
//! decisions) are never offered.
//!
//! Scoped to one space (`blastfurnace mcp space=…`, or a connector signed in
//! for one workspace), only tools that name a space, post, run or comment are
//! offered, the space is filled in, and anything in another space is refused.

use crate::capability::{self, Cap, Grants, Permission};
use crate::{Client, ACTIONS};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// What one connection may reach.
#[derive(Debug, Clone, Default)]
pub struct Access {
    /// Only this space.
    pub space: Option<String>,
    /// What a person opened to it beyond the defaults.
    pub grants: Grants,
    /// Only these capabilities, even of the defaults (an outside agent's
    /// token reads and posts, no more).
    pub only: Option<Vec<Cap>>,
}

impl Access {
    fn allow(&self, c: Cap) -> bool {
        self.grants.allow(c) && self.only.as_ref().is_none_or(|o| o.contains(&c))
    }
}

/// Whether the action only reads, for the tool's hint.
fn only_reads(caps: &[Cap]) -> bool {
    caps.iter().all(|c| {
        matches!(
            c,
            Cap::ReadMessages | Cap::ReadSourceCode | Cap::ReadAppHelp
        )
    })
}

/// Why this connection may not send this request, if it may not.
fn refusal(c: &Client, access: &Access, action: &str, req: &Value) -> Option<String> {
    // Tools down: a connection only reads, whoever's account it uses.
    if !only_reads(capability::of(action)) && c.tools_are_down().unwrap_or(false) {
        return Some(blastfurnace_engine::TOOLS_DOWN_REFUSAL.to_string());
    }
    for (cap, param) in capability::of_request(action, req) {
        if access.allow(cap) && !(cap.local() && c.is_server_side()) {
            continue;
        }
        let what = match &param {
            Some(p) => format!("{action} with {p}"),
            None => action.to_string(),
        };
        let words = cap.words();
        if access.only.as_ref().is_some_and(|o| !o.contains(&cap)) {
            return Some(format!(
                "forbidden: {what} isn't open to this connection ({words})"
            ));
        }
        return Some(
            if c.is_server_side() && cap.permission() == Permission::Grant {
                format!(
                "forbidden: {what} needs a permission this connection wasn't given ({}: {words}). Ask the person to allow it for this connector in Blastfurnace",
                cap.name()
            )
            } else if !c.is_server_side()
                && (cap.permission() == Permission::Grant || cap.local_grant())
            {
                format!(
                "forbidden: {what} needs a permission this connection wasn't given ({}: {words}). A person allows it by starting it as: blastfurnace mcp grant={}",
                cap.name(),
                cap.name()
            )
            } else {
                format!("forbidden: {what} isn't open to agents ({words})")
            },
        );
    }
    None
}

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
                "limit" | "days" | "until" | "due" | "priority" | "wait" | "progress"
                | "lag_days" | "ttl" | "duration_ms" | "started_at" | "finished_at" | "t_ms" => {
                    "integer"
                }
                // Lists and objects (run checks' evidence, markers and
                // counts, a review's at; evidence is an index elsewhere).
                "evidence" | "markers" | "counts" | "at" => "",
                "on" | "all_day" | "no_bump" | "team" | "accepting" | "move" | "mine"
                | "include_closed" | "include_later" | "reopen" | "started" | "exempt_dms"
                | "milestone" | "shared" | "remove" => "boolean",
                _ => "string",
            };
            let mut p = if ty.is_empty() {
                json!({})
            } else {
                json!({"type": ty})
            };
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

/// Tools that take none of space, post, run or comment but are safe in one
/// space (their answers are filtered or about the caller).
const SCOPED_EXTRA: &[&str] = &["status", "spaces", "server_info", "sync", "app_help"];

/// Never offered in one space: they reach across spaces or change devices.
const SCOPED_NEVER: &[&str] = &[
    "lanes",
    "needs_you_count",
    "activity",
    "heat_map",
    "memory",
    "memory_read",
    "memory_write",
    "memory_delete",
    "memory_context",
    "library",
    "library_read",
    "people",
    "offer_node",
    "create_space",
    "join",
    "joinable",
    "outbox",
    "mcp_config",
    "ai_complete",
];

/// The parameters an action's description names.
#[cfg(test)]
pub(crate) fn param_names(about: &str) -> Vec<String> {
    keys(about)
}

fn keys(about: &str) -> Vec<String> {
    schema(about)["properties"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn in_scope(action: &str, about: &str) -> bool {
    if SCOPED_NEVER.contains(&action) {
        return false;
    }
    SCOPED_EXTRA.contains(&action)
        || keys(about)
            .iter()
            .any(|k| matches!(k.as_str(), "space" | "post" | "run" | "comment"))
}

/// Every tool any connection could be given.
pub fn tools() -> Vec<Value> {
    tools_for(None)
}

/// The same, for a connection kept to one space.
pub fn tools_for(scope: Option<&str>) -> Vec<Value> {
    tools_of(&Access {
        space: scope.map(str::to_string),
        grants: Grants::all(true),
        only: None,
    })
}

/// The tools this connection has.
pub fn tools_of(access: &Access) -> Vec<Value> {
    ACTIONS
        .iter()
        .filter(|(_, _, caps)| caps.iter().all(|c| access.allow(*c)))
        .filter(|(a, about, _)| access.space.is_none() || in_scope(a, about))
        .map(|(a, about, caps)| {
            let mut input = schema(about);
            for (_, p, cap) in capability::PARAMS.iter().filter(|(n, _, _)| n == a) {
                if !access.allow(*cap) {
                    if let Some(o) = input["properties"].as_object_mut() {
                        o.remove(*p);
                    }
                }
            }
            json!({
                "name": a,
                "description": about,
                "inputSchema": input,
                "annotations": {
                    "readOnlyHint": only_reads(caps),
                    "destructiveHint": matches!(*a, "delete" | "library_delete" | "memory_delete" | "calendar_delete" | "calendar_disconnect" | "resource_remove" | "booking_cancel" | "remove_member" | "leave" | "ban" | "kick"),
                    "openWorldHint": false
                }
            })
        })
        .collect()
}

/// The space a post, run or comment is in, from this device's library.
fn space_of(c: &Client, table: &str, id: &str) -> Result<String> {
    let q = match table {
        "post" => "SELECT space FROM posts WHERE id = ?1",
        "comment" => "SELECT p.space FROM comments c JOIN posts p ON p.id = c.post WHERE c.id = ?1",
        _ => "SELECT p.space FROM runs r JOIN posts p ON p.id = r.post WHERE r.id = ?1",
    };
    c.with_store(|s| {
        s.conn()
            .query_row(q, [id], |r| r.get(0))
            .map_err(|_| anyhow!("not found: no such {table} here"))
    })
}

/// Fills in and checks the space of a call made in one space.
fn confine(c: &Client, scope: &str, name: &str, req: &mut Value) -> Result<()> {
    let about = ACTIONS
        .iter()
        .find(|(a, _, _)| *a == name)
        .map(|(_, d, _)| *d)
        .unwrap_or("");
    if !in_scope(name, about) {
        return Err(anyhow!(
            "forbidden: {name} isn't offered in a single workspace"
        ));
    }
    let names = keys(about);
    match req.get("space").and_then(Value::as_str) {
        Some(sp) if sp != scope => {
            return Err(anyhow!(
                "forbidden: this connection is for one workspace only"
            ))
        }
        Some(_) => {}
        None if names.iter().any(|k| k == "space") => req["space"] = json!(scope),
        None => {}
    }
    for k in ["post", "run", "comment"] {
        if let Some(id) = req.get(k).and_then(Value::as_str) {
            if space_of(c, k, id)? != scope {
                return Err(anyhow!("forbidden: that {k} is in another workspace"));
            }
        }
    }
    Ok(())
}

/// Answers one JSON-RPC message for a connection with this access.
pub fn handle(c: &Client, msg: &Value, access: &Access) -> Option<Value> {
    let scope = access.space.as_deref();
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
        "tools/list" => {
            let mut tools = tools_of(access);
            if c.is_server_side() {
                // What only a person's own computer has isn't offered from a server.
                tools.retain(|t| {
                    !capability::local_only(t["name"].as_str().unwrap_or("")).contains(&None)
                });
            }
            reply(id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if capability::of(name).is_empty() || capability::never(name) {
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
            if name == "machine_search" {
                // The other machines decide what an agent may search.
                req["agent"] = json!(true);
            }
            if name == "mail_ask" {
                // The person sees that an AI wrote it before it goes out.
                req["agent"] = json!(true);
            }
            let no = refusal(c, access, name, &req).or_else(|| {
                // A card's button runs another action: that one is judged
                // too, with what the card and the press give it.
                if name != "card_action" {
                    return None;
                }
                let inner = crate::cards::press(c, &req).ok()?;
                refusal(c, access, inner["action"].as_str().unwrap_or(""), &inner)
            });
            if let Some(text) = no {
                return Some(reply(
                    id,
                    json!({"content": [{"type": "text", "text": text}], "isError": true}),
                ));
            }
            // An agent never overrides the firewall's warning for itself.
            if let Some(o) = req.as_object_mut() {
                o.remove("allow_secrets");
            }
            // An agent asking for a sandbox is one, whoever's account it
            // uses: limits and agents_may_start apply (feature `sandboxes`).
            if let Some(sb) = req.get_mut("sandbox").filter(|v| v.is_object()) {
                sb["agent"] = json!(true);
            }
            if let Some(sp) = scope {
                if let Err(e) = confine(c, sp, name, &mut req) {
                    return Some(reply(
                        id,
                        json!({"content": [{"type": "text", "text": format!("{e}")}], "isError": true}),
                    ));
                }
            }
            let out: Value =
                serde_json::from_str(&c.call_json(&req.to_string())).unwrap_or(Value::Null);
            if out["ok"] == true {
                let mut v = out["result"].clone();
                // Where runs' copies are on this machine is its owner's.
                crate::worktree::hide_paths(&mut v);
                if let (Some(sp), "spaces") = (scope, name) {
                    if let Some(a) = v.as_array_mut() {
                        a.retain(|x| x["id"] == sp || x["space"] == sp);
                    }
                }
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

pub fn serve(
    c: &Client,
    input: impl BufRead,
    mut output: impl Write,
    access: &Access,
) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let out = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(|m| handle(c, m, access)).collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            Ok(m) => handle(c, &m, access),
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
