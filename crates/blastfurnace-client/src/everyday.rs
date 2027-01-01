// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! More everyday chat: mutes, folders, Reduce noise and your own settings (kept in step
//! on every device), server categories, read receipts, translation, space
//! exports, and scheduled messages in encrypted spaces (held on this
//! device). See docs/PARITY.md and `blastfurnace_server::everyday`.

use crate::Client;
use anyhow::{anyhow, bail, Context, Result};
use blastfurnace_proto::{now_ms, Op};
use serde_json::{json, Value};
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn st<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|x| !x.trim().is_empty())
        .ok_or_else(|| anyhow!("invalid: give {k}"))
}

fn enc(v: &str) -> String {
    crate::actions::pct_pub(v)
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "mute" | "unmute" => {
            let mut b = json!({"target": st(r, "target")?, "on": action == "mute"});
            if let Some(m) = r["in_minutes"].as_f64() {
                b["until"] = json!(now_ms() + (m * 60_000.0) as i64);
            } else if let Some(u) = r["until"].as_i64() {
                b["until"] = json!(u);
            }
            if let Some(m) = r["mentions"].as_bool() {
                b["mentions"] = json!(m);
            }
            let v = c.put(&sess, "/v1/mutes", &b)?;
            refresh_personal(c, true)?;
            Ok(v)
        }
        "mutes" => c.get(&sess, "/v1/mutes", T),
        "folders" => c.get(&sess, "/v1/folders", T),
        "folder" => {
            let mut b = json!({});
            for k in ["id", "name", "spaces", "position"] {
                if !r[k].is_null() {
                    b[k] = r[k].clone();
                }
            }
            let v = c.put(&sess, "/v1/folders", &b)?;
            refresh_personal(c, true)?;
            Ok(v)
        }
        "folder_delete" => {
            let v = c.delete(&sess, &format!("/v1/folders/{}", enc(st(r, "id")?)))?;
            refresh_personal(c, true)?;
            Ok(v)
        }
        "personal" => refresh_personal(c, true),
        "personal_prefs" => {
            let mut b = json!({});
            for k in ["read_receipts", "translate_to", "auto_translate"] {
                if let Some(v) = r.get(k) {
                    b[k] = v.clone();
                }
            }
            let v = c.put(&sess, "/v1/personal/prefs", &b)?;
            refresh_personal(c, true)?;
            Ok(v)
        }
        "noise_get" => {
            let v = c.get(&sess, "/v1/noise", T)?;
            keep_noise(c, &v)?;
            Ok(v)
        }
        "noise_set" => {
            let mut b = json!({});
            for k in [
                "level",
                "agents",
                "bots",
                "reactions",
                "threads_i_follow_only",
                "until",
            ] {
                if let Some(v) = r.get(k) {
                    b[k] = v.clone();
                }
            }
            if let Some(m) = r["in_minutes"].as_f64() {
                b["until"] = json!(now_ms() + (m * 60_000.0) as i64);
            }
            let v = c.put(&sess, "/v1/noise", &b)?;
            keep_noise(c, &v)?;
            refresh_personal(c, true)?;
            Ok(v)
        }
        "noise_suggestions" => {
            let days = r["days"].as_i64().unwrap_or(14);
            c.get(&sess, &format!("/v1/noise/suggestions?days={days}"), T)
        }
        "noise_apply" => {
            let items = r
                .get("items")
                .filter(|v| v.is_array())
                .ok_or_else(|| anyhow!("invalid: give items: [{{target, kind, action}}]"))?;
            let v = c.post(&sess, "/v1/noise/apply", &json!({"items": items}))?;
            refresh_personal(c, true)?;
            let _ = c.sync_readstate(&sess);
            Ok(v)
        }
        "noise_undo" => {
            let v = c.post(&sess, "/v1/noise/undo", &json!({"id": st(r, "id")?}))?;
            refresh_personal(c, true)?;
            let _ = c.sync_readstate(&sess);
            Ok(v)
        }
        "noise_digest" => match r["since"].as_i64() {
            Some(t) => c.get(&sess, &format!("/v1/noise/digest?since={t}"), T),
            None => c.get(&sess, "/v1/noise/digest", T),
        },
        "categories" => c.get(&sess, "/v1/categories", T),
        "category" => {
            let mut b = json!({});
            for k in ["id", "name", "position", "delete"] {
                if !r[k].is_null() {
                    b[k] = r[k].clone();
                }
            }
            c.post(&sess, "/v1/categories", &b)
        }
        "space_category" => {
            let space = st(r, "space")?;
            let mut b = json!({"category": r["category"].clone()});
            if let Some(p) = r["position"].as_i64() {
                b["position"] = json!(p);
            }
            c.put(&sess, &format!("/v1/spaces/{}/category", enc(space)), &b)
        }
        "receipts" => match (r["post"].as_str(), r["space"].as_str()) {
            (Some(p), _) => c.get(&sess, &format!("/v1/receipts?post={}", enc(p)), T),
            (None, Some(sp)) => c.get(&sess, &format!("/v1/spaces/{}/receipts", enc(sp)), T),
            _ => bail!("invalid: give post (who read it) or space (whether receipts show)"),
        },
        "receipts_set" => {
            let space = st(r, "space")?;
            let on = r["on"].as_bool().context("invalid: on is true or false")?;
            c.put(
                &sess,
                &format!("/v1/spaces/{}/receipts", enc(space)),
                &json!({"on": on}),
            )
        }
        "translate" => {
            let target = st(r, "target")?;
            let space = c.space_of_target(target)?;
            if c.seal_needed(&space)? {
                // The server can't read it; translating is the app's, on
                // the device, or not at all.
                return Ok(json!({"target": target, "skipped": "e2ee",
                    "note": "end-to-end encrypted: translate on this device; the server never sees the words"}));
            }
            let mut b = json!({"target": target});
            if let Some(to) = r["to"].as_str() {
                b["to"] = json!(to);
            }
            c.post_long(&sess, "/v1/translate", &b, Duration::from_secs(180))
        }
        "translate_text" => {
            let (space, text) = (st(r, "space")?, st(r, "text")?);
            if c.seal_needed(space)? {
                return Ok(json!({"space": space, "skipped": "e2ee",
                    "note": "end-to-end encrypted: translate on this device; the server never sees the words"}));
            }
            let mut b = json!({"space": space, "text": text});
            if let Some(to) = r["to"].as_str() {
                b["to"] = json!(to);
            }
            c.post_long(&sess, "/v1/translate/text", &b, Duration::from_secs(180))
        }
        "translate_status" => c.get(&sess, "/v1/translate/status", T),
        "translate_ai" => c.get(&sess, "/v1/admin/translate-ai", T),
        "set_translate_ai" => {
            let mut b = json!({});
            for k in ["provider", "model", "endpoint", "key"] {
                if let Some(v) = r[k].as_str() {
                    b[k] = json!(v);
                }
            }
            if let Some(p) = r["port"].as_u64() {
                b["port"] = json!(p);
            }
            if let Some(v) = r["relays"].as_bool() {
                b["relays"] = json!(v);
            }
            if b.get("port").is_some() || b.get("relays").is_some() {
                crate::needs::feature(c, "ai.providers", 2)?;
            }
            c.put(&sess, "/v1/admin/translate-ai", &b)
        }
        "translate_set" => {
            let space = st(r, "space")?;
            let on = r["on"].as_bool().context("invalid: on is true or false")?;
            c.put(
                &sess,
                &format!("/v1/spaces/{}/translate", enc(space)),
                &json!({"on": on}),
            )
        }
        "space_export" => {
            let space = st(r, "space")?;
            let scope = r["scope"].as_str().unwrap_or("space");
            c.post(
                &sess,
                "/v1/exports",
                &json!({"space": space, "scope": scope}),
            )
        }
        "space_exports" => match r["export"].as_str() {
            Some(id) => c.get(&sess, &format!("/v1/exports/{}", enc(id)), T),
            None => c.get(&sess, "/v1/exports", T),
        },
        "space_export_download" => {
            let id = st(r, "export")?;
            let to = st(r, "save_to")?;
            let resp = c
                .http
                .get(c.url(&sess.server, &format!("/v1/exports/{}/download", enc(id))))
                .bearer_auth(&sess.token)
                .timeout(Duration::from_secs(600))
                .send()
                .map_err(|e| anyhow!("offline: {e}"))?;
            let status = resp.status();
            let bytes = resp.bytes().map_err(|e| anyhow!("offline: {e}"))?;
            if !status.is_success() {
                let msg = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_string))
                    .unwrap_or_else(|| format!("the server answered {status}"));
                bail!("{msg}");
            }
            let mut path = std::path::PathBuf::from(to);
            if path.is_dir() {
                path = path.join(format!("{id}.zip"));
            }
            std::fs::write(&path, &bytes)?;
            use sha2::Digest;
            Ok(json!({"path": path.to_string_lossy(), "size": bytes.len(),
                      "sha256": hex::encode(sha2::Sha256::digest(&bytes))}))
        }
        other => bail!("unknown action {other:?}"),
    }
}

/// Fetches your mutes, folders and settings into the library when they
/// changed (or always, with `force`): meta `mutes` (read by the lanes),
/// `folders` and `personal_prefs`. Servers without `mute` are skipped.
pub(crate) fn refresh_personal(c: &Client, force: bool) -> Result<Value> {
    let sess = c.require_session()?;
    let has = c
        .with_store(|s| s.meta_get("server_capabilities"))?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .is_some_and(|v| v["features"]["mute"].as_u64().unwrap_or(0) >= 1);
    if !has && !force {
        return Ok(json!({"changed": false}));
    }
    let rev: i64 = if force {
        0
    } else {
        c.with_store(|s| s.meta_get("personal_rev"))?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let v = c.get(&sess, &format!("/v1/personal?since={rev}"), T)?;
    if v["changed"] == true {
        c.with_store(|s| {
            s.meta_set("mutes", &v["mutes"].to_string())?;
            s.meta_set("folders", &v["folders"].to_string())?;
            s.meta_set("personal_prefs", &v["prefs"].to_string())?;
            s.meta_set("personal_rev", &v["rev"].as_i64().unwrap_or(0).to_string())
        })?;
        if v["noise"].is_object() {
            keep_noise(c, &v["noise"])?;
        }
    }
    Ok(v)
}

/// Keeps the noise settings (feature `noise`) in the library, where Needs
/// you and the feed read them, offline too: meta `noise` and `noise_bots`.
fn keep_noise(c: &Client, v: &Value) -> Result<()> {
    c.with_store(|s| {
        s.meta_set(blastfurnace_engine::NOISE_KEY, &v.to_string())?;
        s.meta_set(
            blastfurnace_engine::NOISE_BOTS_KEY,
            &v["bot_accounts"].to_string(),
        )
    })
}

/// Marks each space with the folder of yours it's in (`folder`), from the
/// library.
pub(crate) fn with_folders(c: &Client, mut spaces: Value) -> Result<Value> {
    let folders: Vec<Value> = c
        .with_store(|s| s.meta_get("folders"))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    if folders.is_empty() {
        return Ok(spaces);
    }
    for sp in spaces.as_array_mut().into_iter().flatten() {
        let id = sp["id"].as_str().unwrap_or("").to_string();
        if let Some(f) = folders.iter().find(|f| {
            f["spaces"]
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x == id.as_str()))
        }) {
            sp["folder"] = f["id"].clone();
            sp["folder_name"] = f["name"].clone();
        }
    }
    Ok(spaces)
}

// MARK: scheduled messages in encrypted spaces, held on this device

/// Scheduled messages for encrypted spaces wait here, in the encrypted
/// library (meta `held_scheduled`), and are sealed and sent by the first
/// sync after their time. The server can't hold them: an MLS message is
/// sealed for the group's epoch and its sender's ratchet position when it
/// is made, so one made hours ahead may be unreadable by the time it went
/// out (a member joined or left, or later messages moved the ratchet on).
fn held(c: &Client) -> Result<Vec<Value>> {
    Ok(c.with_store(|s| s.meta_get("held_scheduled"))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn set_held(c: &Client, v: &[Value]) -> Result<()> {
    c.with_store(|s| s.meta_set("held_scheduled", &serde_json::to_string(v)?))
}

pub(crate) fn hold(c: &Client, space: &str, op: Op, at: i64) -> Result<Value> {
    let max_ahead = blastfurnace_proto::series::MAX_RUN;
    let now = now_ms();
    anyhow::ensure!(
        at > now + 10_000,
        "invalid: a scheduled message is dated at least a few seconds ahead"
    );
    anyhow::ensure!(
        at <= now + max_ahead,
        "invalid: schedule at most ten years ahead"
    );
    op.validate()?;
    let mut list = held(c)?;
    anyhow::ensure!(
        list.iter().filter(|h| h["state"] == "held").count() < 200,
        "invalid: you have 200 scheduled messages waiting on this device"
    );
    let id = blastfurnace_proto::new_id("hs");
    let mut v = summary(&op);
    v["id"] = json!(id);
    v["space"] = json!(space);
    v["at"] = json!(at);
    v["state"] = json!("held");
    v["on_device"] = json!(true);
    v["op"] = serde_json::to_value(&op)?;
    list.push(v.clone());
    set_held(c, &list)?;
    v.as_object_mut().map(|o| o.remove("op"));
    Ok(v)
}

fn summary(op: &Op) -> Value {
    match op {
        Op::PostCreate {
            post, title, body, ..
        } => json!({"kind": "post", "post": post, "title": title, "body": body}),
        Op::CommentCreate {
            comment,
            post,
            parent,
            body,
            ..
        } => {
            json!({"kind": "comment", "comment": comment, "post": post, "parent": parent, "body": body})
        }
        _ => json!({"kind": "other"}),
    }
}

/// Held messages for the `scheduled` list (without their ops).
pub(crate) fn held_list(c: &Client) -> Result<Vec<Value>> {
    let week = now_ms() - 7 * 24 * 3_600_000;
    Ok(held(c)?
        .into_iter()
        .filter(|h| h["state"] == "held" || h["at"].as_i64().unwrap_or(0) > week)
        .map(|mut h| {
            h.as_object_mut().map(|o| o.remove("op"));
            h
        })
        .collect())
}

/// Cancels a held message; false when the id isn't one.
pub(crate) fn cancel_held(c: &Client, id: &str) -> Result<bool> {
    let mut list = held(c)?;
    let before = list.len();
    list.retain(|h| !(h["id"] == id && h["state"] == "held"));
    if list.len() == before {
        return Ok(false);
    }
    set_held(c, &list)?;
    Ok(true)
}

/// Changes a held message; `None` when the id isn't one. One that failed
/// waits again.
pub(crate) fn change_held(
    c: &Client,
    id: &str,
    at: Option<i64>,
    words: impl FnOnce(blastfurnace_proto::series::Message) -> blastfurnace_proto::series::Message,
) -> Result<Option<Value>> {
    let Some(old) = held(c)?
        .into_iter()
        .find(|h| h["id"] == id && h["state"] != "sent")
    else {
        return Ok(None);
    };
    let op: Op = serde_json::from_value(old["op"].clone())?;
    let mid = match &op {
        Op::PostCreate { post, .. } => post.clone(),
        Op::CommentCreate { comment, .. } => comment.clone(),
        _ => anyhow::bail!("invalid: that message can't be changed"),
    };
    let op = words(crate::scheduled::message_in(op)?).op(mid);
    let at = at
        .or(old["at"].as_i64())
        .ok_or_else(|| anyhow::anyhow!("invalid: give at (a time) or in_minutes"))?;
    let v = hold(c, old["space"].as_str().unwrap_or(""), op, at)?;
    let mut list = held(c)?;
    list.retain(|h| h["id"] != id);
    set_held(c, &list)?;
    Ok(Some(v))
}

/// Queues held messages whose time has come; a sync sends them, sealed.
pub(crate) fn release_held(c: &Client) -> Result<usize> {
    let mut list = held(c)?;
    let now = now_ms();
    let mut n = 0;
    let mut changed = false;
    for h in list.iter_mut() {
        if h["state"] != "held" || h["at"].as_i64().unwrap_or(i64::MAX) > now {
            continue;
        }
        changed = true;
        let space = h["space"].as_str().unwrap_or("").to_string();
        let r = serde_json::from_value::<Op>(h["op"].clone())
            .map_err(anyhow::Error::from)
            .and_then(|op| c.submit(&space, op));
        match r {
            Ok(_) => {
                h["state"] = json!("sent");
                n += 1;
            }
            Err(e) => {
                // Its words stay, to change it and try again.
                h["state"] = json!("failed");
                h["error"] = json!(e.to_string());
                continue;
            }
        }
        h.as_object_mut().map(|o| o.remove("op"));
    }
    if changed {
        set_held(c, &list)?;
    }
    Ok(n)
}
