// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Pressing a card's button (`card_action`).
//!
//! Any writer can put a card on a post, so a card's buttons are not trusted:
//! a button may only run an action from [`CARD_ACTIONS`], always on the post
//! the card is on, and one that changes something outside Blastfurnace or
//! can't simply be undone needs `confirmed: true`, which an app sends only
//! after asking the person (spec §5.13, §12).

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_proto::{Card, CARD_ACTIONS};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

/// Members of the request that are about the press, not the action.
const OWN: &[&str] = &["action", "target", "id", "confirmed"];

/// The request a press of button `id` on `target`'s card runs. Input the
/// person gave (a comment's text, say) comes from the press request; the
/// card's params win over it, and the post is always the card's own.
pub(crate) fn press(c: &Client, r: &Value) -> Result<Value> {
    let target = r["target"].as_str().context("target is required")?;
    let id = r["id"]
        .as_str()
        .context("id (the button's id) is required")?;
    let (post, card): (String, Option<String>) = c.with_store(|s| {
        let p = s
            .conn()
            .query_row(
                "SELECT id, card FROM posts WHERE id = ?1 AND deleted = 0",
                [target],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )
            .optional()?;
        let found = match p {
            Some(p) => Some(p),
            None => s
                .conn()
                .query_row(
                    "SELECT post, card FROM comments WHERE id = ?1 AND deleted = 0",
                    [target],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .optional()?,
        };
        found.ok_or_else(|| anyhow!("not found: no post or comment {target}"))
    })?;
    let card: Card = card
        .and_then(|j| serde_json::from_str(&j).ok())
        .ok_or_else(|| anyhow!("not found: {target} has no card"))?;
    let button = card
        .actions
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| anyhow!("not found: the card has no button {id}"))?;
    if !CARD_ACTIONS.contains(&button.action.as_str()) {
        bail!(
            "forbidden: a card button can't run `{}`; card buttons may run {}",
            button.action,
            CARD_ACTIONS.join(", ")
        );
    }
    let mut req = json!({});
    if let Some(input) = r.as_object() {
        for (k, v) in input {
            if !OWN.contains(&k.as_str()) {
                req[k] = v.clone();
            }
        }
    }
    if let Some(params) = button.params.as_object() {
        for (k, v) in params {
            req[k] = v.clone();
        }
    }
    req["action"] = json!(button.action);
    match button.action.as_str() {
        "react" => {
            req["target"] = json!(target);
            if req["emoji"].as_str().is_none_or(str::is_empty) {
                req["emoji"] = json!("👍");
            }
        }
        "form_submissions" => {}
        // The server finds the app and the custom_id on the card itself.
        "app_action" => {
            req["target"] = json!(target);
            req["button"] = json!(id);
        }
        _ => req["post"] = json!(post),
    }
    if needs_confirming(&req) && r["confirmed"] != true {
        bail!(
            "confirm: “{}” changes something that can't simply be undone; ask, then press again with confirmed: true",
            button.label
        );
    }
    // The server asks again for some (merging a stack, a swarm's bulk
    // actions); the person's yes goes with the request.
    if r["confirmed"] == true {
        req["confirmed"] = json!(true);
    }
    Ok(req)
}

/// Whether a press changes something outside Blastfurnace (an issue's
/// state, labels, owner or dates, merging or reviewing a pull request, a
/// to-do's state, an agent's request in T3 Code, an ACP agent's tool) or
/// approves a skill.
/// Comments and replies, reactions, resolving, making to-dos, reading
/// responses and sending a skill back don't need asking.
pub(crate) fn needs_confirming(req: &Value) -> bool {
    // A button can ask for it itself (the server's Merge button does).
    if req["confirm"] == true {
        return true;
    }
    match req["action"].as_str().unwrap_or("") {
        "forge_action" | "basecamp_action" | "tool_action" => {
            req["do"].as_str().unwrap_or("") != "comment"
        }
        // Answering or denying an agent's request steers work outside.
        "t3_action" => req["do"].as_str().unwrap_or("") != "reply",
        // Approving a skill puts its text (and any scripts) in front of
        // every agent it's granted to, and is signed with the company key.
        "skill_review" => req["decision"].as_str().unwrap_or("") != "reject",
        // Allowing an ACP agent's tool lets it edit files or run commands
        // on someone's machine; denying needs no asking.
        "run_permission" => !req["kind"].as_str().unwrap_or("").starts_with("reject"),
        // Approving lets a teammate run an agent on your machine and your
        // AI plan or key; declining needs no asking.
        "ai_borrow_answer" => req["approve"] != false,
        // A yes lets an agent change something with your sign-in.
        "mcp_answer" => req["approve"] != false,
        // A yes lets a workflow reach outside the space, or merges.
        "workflow_answer" => req["approve"] != false,
        _ => false,
    }
}
