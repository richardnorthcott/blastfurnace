// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The Model Context Protocol server: `blastfurnace mcp` over stdio, and the
//! server's `/mcp` for Claude and ChatGPT connectors. Any agent
//! (Claude Code, Codex, Cursor, a local model) can work in Blastfurnace as the
//! account this device is signed in as: read and post, search everything,
//! keep memory, use the Library and the calendar, and take runs.
//!
//! Every tool is a core action, so the same permissions, signatures and
//! prompt firewall apply as for a person. Actions that change the account
//! itself (signing in or out, passwords, devices) are never offered.

//!
//! Scoped to one space (`blastfurnace mcp space=…`, or a connector signed in
//! for one workspace), only tools that name a space, post, run or comment are
//! offered, the space is filled in, and anything in another space is refused.

use crate::{Client, ACTIONS};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Only a person, at the app, does these.
pub(crate) const PERSON_ONLY: &[&str] = &[
    "sign_in",
    "register",
    "sign_out",
    "change_password",
    // The password typed again: a person's own act, never an agent's.
    "reauthenticate",
    "revoke_device",
    "devices",
    "discard",
    "set_firewall",
    "set_maester",
    "memory_folder",
    "help",
    "invite",
    // Getting in, bringing people in and letting devices in: a person's own
    // acts (the server refuses agents and connectors too).
    "account_emails",
    "email_start",
    "email_verify",
    "forge_hook_secret",
    "git_people",
    "git_verify",
    "identity",
    "identity_link",
    "identity_unlink",
    "invite_accept",
    "invite_link",
    "invite_revoke",
    "invites",
    "invites_send",
    "pair_approve",
    "pair_claim",
    "pair_reject",
    "pair_start",
    "pair_status",
    "signup_settings",
    // They write into the folders of the machine the client runs on.
    "skills_sync",
    "skill_pull",
    // An agent never answers an ACP agent's permission request.
    "run_permission",
    // Lending a person's AI, and saying yes to a borrower, are theirs to do.
    "ai_offer_set",
    "ai_borrow_answer",
    // They hand out ways to write as the person that outlive the agent.
    "integration_token_create",
    "integration_token_rotate",
    "create_admin_key",
    "rotate_admin_key",
    "space_hook_create",
    "app_create",
    "app_rotate",
    // They read the person's private coding-agent conversations and
    // workspace files on this computer: for the person's own app only.
    "agent_transcript_read",
    "agent_transcripts",
    "code_workspace_read",
    // It can make an account.
    "community_join",
    // Quieting sources wholesale is the person's call, not an agent's.
    "noise_apply",
    "noise_undo",
    // What a commission is for, who stops it and whether it's accepted are
    // a person's to say; agents read them.
    "commission",
    "commission_control",
    "commission_review",
    "commission_run",
    // They look through a person's Microsoft files and open them to a space.
    "files_browse",
    "files_choose",
    // It opens the server's dashboard to whoever holds the link.
    "dashboard_link",
    // It carries an organisation's secret, and these two say who a person
    // in Teams is.
    "teams_connect",
    "teams_confirm",
    "teams_link_me",
    // Paid cloud machines and their keys and limits: server admins'.
    "sandbox_connect",
    "sandbox_disconnect",
    "sandbox_update",
    // Isolation: the server's setting and agents' policies; an agent never
    // sets a policy, its own least of all (the engine refuses it too).
    "isolation_set",
    "agent_policy_set",
    // It deletes files, and work with them, on the person's own machine.
    "worktree_remove",
];

/// Parameters only a person gives, on actions agents may call.
const PERSON_ONLY_PARAMS: &[(&str, &str)] = &[("agent_start", "commission")];

const READ_ONLY: &[&str] = &[
    "acp_agents",
    "ai_borrow_requests",
    "ai_offers",
    "ai_usage",
    "app",
    "app_directory",
    "app_manifest_check",
    "apps",
    "command_invocations",
    "commands",
    "commissions",
    "communities",
    "community",
    "community_directory",
    "community_links",
    "community_moderation",
    "community_reports",
    "community_template",
    "community_templates",
    "community_waiting",
    "credits",
    "space_apps",
    "status",
    "server_info",
    "spaces",
    "joinable",
    "members",
    "people",
    "feed",
    "noise_get",
    "noise_suggestions",
    "noise_digest",
    "lanes",
    "tree",
    "tasks",
    "memory",
    "memory_read",
    "memory_context",
    "library",
    "library_read",
    "files_search",
    "maesters",
    "calendar",
    "calendars",
    "calendar_link",
    "firewall",
    "firewall_scan",
    "nodes",
    "node_runs",
    "sandbox_check",
    "sandbox_providers",
    "sandboxes",
    "isolation_settings",
    "agent_policy",
    "search",
    "find",
    "versions",
    "activity",
    "heat_map",
    "forges",
    "needs_you_count",
    "outbox",
    "skills",
    "skills_list",
    "skill",
    "skill_versions",
    "skill_usage",
    "ui_map",
    "ui_state",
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
                "limit" | "days" | "until" | "due" | "priority" | "wait" | "progress"
                | "lag_days" | "ttl" | "duration_ms" | "started_at" | "finished_at" | "t_ms" => {
                    "integer"
                }
                // Lists and objects (run checks' evidence, markers and
                // counts, a review's at; evidence is an index elsewhere).
                "evidence" | "markers" | "counts" | "at" => "",
                "on" | "all_day" | "no_bump" | "team" | "accepting" | "move" | "mine"
                | "include_closed" | "exempt_dms" | "milestone" | "shared" | "remove" => "boolean",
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
const SCOPED_EXTRA: &[&str] = &["status", "spaces", "server_info", "sync"];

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

pub fn tools() -> Vec<Value> {
    tools_for(None)
}

pub fn tools_for(scope: Option<&str>) -> Vec<Value> {
    ACTIONS
        .iter()
        .filter(|(a, _)| !PERSON_ONLY.contains(a))
        .filter(|(a, about)| scope.is_none() || in_scope(a, about))
        .map(|(a, about)| {
            let mut input = schema(about);
            for (_, p) in PERSON_ONLY_PARAMS.iter().filter(|(n, _)| n == a) {
                if let Some(o) = input["properties"].as_object_mut() {
                    o.remove(*p);
                }
            }
            json!({
                "name": a,
                "description": about,
                "inputSchema": input,
                "annotations": {
                    "readOnlyHint": READ_ONLY.contains(a),
                    "destructiveHint": matches!(*a, "delete" | "library_delete" | "memory_delete" | "calendar_delete" | "calendar_disconnect" | "remove_member" | "leave" | "ban" | "kick"),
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
        .find(|(a, _)| *a == name)
        .map(|(_, d)| *d)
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

pub fn handle(c: &Client, msg: &Value) -> Option<Value> {
    handle_in(c, msg, None)
}

/// Answers one JSON-RPC message, in one space when `scope` is given.
pub fn handle_in(c: &Client, msg: &Value, scope: Option<&str>) -> Option<Value> {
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
            let mut tools = tools_for(scope);
            if c.is_server_side() {
                // Whole actions that need this machine's files aren't offered.
                tools.retain(|t| {
                    !crate::actions::LOCAL_ONLY
                        .iter()
                        .any(|(a, p)| p.is_none() && t["name"] == *a)
                });
            }
            reply(id, json!({"tools": tools}))
        }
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
            for (_, p) in PERSON_ONLY_PARAMS.iter().filter(|(n, _)| *n == name) {
                if req.get(*p).is_some_and(|v| !v.is_null()) {
                    return Some(reply(
                        id,
                        json!({"content": [{"type": "text", "text": format!("forbidden: only a person, in the app, gives {name} a {p}")}], "isError": true}),
                    ));
                }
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

pub fn serve(c: &Client, input: impl BufRead, output: impl Write) -> Result<()> {
    serve_in(c, input, output, None)
}

pub fn serve_in(
    c: &Client,
    input: impl BufRead,
    mut output: impl Write,
    scope: Option<&str>,
) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let out = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch
                    .iter()
                    .filter_map(|m| handle_in(c, m, scope))
                    .collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            Ok(m) => handle_in(c, &m, scope),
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
