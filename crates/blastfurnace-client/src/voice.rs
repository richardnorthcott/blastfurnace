// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Voice rooms, huddles and stages (features `voice`, `voice.sfu`,
//! `voice.stage`): the signalling session an app drives.
//!
//! An app joins a room (`voice_join`), then loops on `voice_poll`, which
//! waits up to 25 seconds for signalling messages and room changes and
//! remembers where it got to, and sends its own with `voice_signal` and
//! `voice_state`. The media itself (WebRTC, or the SFU's SDK with the
//! token `voice_join` returns) is the app's. This core keeps the room's
//! session id and poll position in the local library, so the actions need
//! only the room.

use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::{Op, Role};
use serde_json::{json, Value};
use std::time::Duration;

fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|x| !x.is_empty())
        .with_context(|| format!("{k} is required"))
}

fn enc(v: &str) -> String {
    crate::actions::pct_pub(v)
}

/// The members of `r` named in `keys`, as a body.
fn pick(r: &Value, keys: &[&str]) -> Value {
    let mut b = json!({});
    for k in keys {
        if let Some(v) = r.get(*k).filter(|v| !v.is_null()) {
            b[*k] = v.clone();
        }
    }
    b
}

fn key(room: &str) -> String {
    format!("voice_session:{room}")
}

/// The session this device holds in `room`: `(session, after)`.
fn session_of(c: &Client, room: &str) -> Result<(String, u64)> {
    let v: Option<String> = c.with_store(|st| st.meta_get(&key(room)))?;
    let v: Value = v
        .and_then(|v| serde_json::from_str(&v).ok())
        .context("gone: you aren't in this room; join it first")?;
    Ok((
        v["session"].as_str().unwrap_or("").to_string(),
        v["after"].as_u64().unwrap_or(0),
    ))
}

fn save(c: &Client, room: &str, session: &str, after: u64) -> Result<()> {
    c.with_store(|st| {
        st.meta_set(
            &key(room),
            &json!({"session": session, "after": after}).to_string(),
        )
    })
}

fn forget(c: &Client, room: &str) -> Result<()> {
    c.with_store(|st| st.meta_set(&key(room), ""))
}

/// Puts @furnace in the space as an agent when the person may, so huddle
/// cards can be posted; quietly does nothing otherwise.
fn furnace_in(c: &Client, me: &str, space: &str) {
    let bot = c
        .with_store(|st| Ok(st.account_by_handle("furnace")?.map(|a| a.id)))
        .ok()
        .flatten()
        .unwrap_or_else(|| "a_furnace".into());
    let present = c
        .with_store(|st| Ok(st.role(space, &bot)?.is_some()))
        .unwrap_or(true);
    let manager = c
        .with_store(|st| {
            Ok(matches!(
                st.role(space, me)?.as_deref(),
                Some("owner" | "admin")
            ))
        })
        .unwrap_or(false);
    if !present && manager {
        let _ = c.submit_now(
            space,
            Op::MemberSet {
                account: bot,
                role: Role::Agent,
            },
        );
    }
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    let t = Duration::from_secs(30);
    let room_path =
        |r: &Value| -> Result<String> { Ok(format!("/v1/voice/rooms/{}", enc(s(r, "room")?))) };
    match action {
        "voice_rooms" => {
            let q = r["space"]
                .as_str()
                .map(|sp| format!("?space={}", enc(sp)))
                .unwrap_or_default();
            c.get(&sess, &format!("/v1/voice/rooms{q}"), t)
        }
        "voice_room" => c.get(&sess, &room_path(r)?, t),
        "voice_room_create" => {
            let b = pick(
                r,
                &[
                    "space",
                    "name",
                    "kind",
                    "max",
                    "locked",
                    "allow_agents",
                    "allow_guests",
                    "recording_consent",
                ],
            );
            c.post(&sess, "/v1/voice/rooms", &b)
        }
        "voice_room_update" => {
            let b = pick(
                r,
                &[
                    "name",
                    "max",
                    "locked",
                    "allow_agents",
                    "allow_guests",
                    "recording_consent",
                ],
            );
            c.post(&sess, &room_path(r)?, &b)
        }
        "voice_room_delete" => c.delete(&sess, &room_path(r)?),
        "huddle_start" => {
            let space = match (r["post"].as_str(), r["space"].as_str()) {
                (Some(p), _) => c.space_of_post(p).ok(),
                (None, Some(sp)) => Some(sp.to_string()),
                _ => bail!("invalid: give space or post"),
            };
            if let Some(sp) = &space {
                furnace_in(c, &sess.account, sp);
            }
            let out = c.post(
                &sess,
                "/v1/voice/huddles",
                &pick(r, &["space", "post", "name"]),
            )?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "huddle_end" => {
            let out = c.post(&sess, &format!("{}/end", room_path(r)?), &json!({}))?;
            let _ = forget(c, s(r, "room")?);
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "voice_join" => {
            let room = s(r, "room")?;
            // From a card's Join button: only the huddle that card is for.
            if let Some(post) = r["post"].as_str() {
                let d = c.get(&sess, &room_path(r)?, t)?;
                ensure!(
                    d["card_post"].as_str() == Some(post) || d["post"].as_str() == Some(post),
                    "forbidden: that card's button names another room"
                );
            }
            let mut b = pick(r, &["consent", "muted"]);
            if let Some(a) = r.get("as") {
                b["as"] = a.clone();
            }
            let out = c.post(&sess, &format!("{}/join", room_path(r)?), &b)?;
            save(
                c,
                room,
                out["session"].as_str().unwrap_or(""),
                out["after"].as_u64().unwrap_or(0),
            )?;
            Ok(out)
        }
        "voice_leave" => {
            let room = s(r, "room")?;
            let (session, _) = session_of(c, room)?;
            let out = c.post(
                &sess,
                &format!("{}/leave", room_path(r)?),
                &json!({"session": session}),
            );
            forget(c, room)?;
            let _ = c.sync_quiet(0);
            out
        }
        "voice_state" => {
            let (session, _) = session_of(c, s(r, "room")?)?;
            let mut b = pick(
                r,
                &["muted", "deafened", "video", "screen", "speaking", "hand"],
            );
            b["session"] = json!(session);
            c.post(&sess, &format!("{}/state", room_path(r)?), &b)
        }
        "voice_signal" => {
            let (session, _) = session_of(c, s(r, "room")?)?;
            let mut b = pick(r, &["to", "type", "data"]);
            b["session"] = json!(session);
            c.post(&sess, &format!("{}/signal", room_path(r)?), &b)
        }
        "voice_poll" => {
            let room = s(r, "room")?;
            let (session, saved) = session_of(c, room)?;
            let after = r["after"].as_u64().unwrap_or(saved);
            let wait = r["wait"].as_u64().unwrap_or(25).min(25);
            let out = c.get(
                &sess,
                &format!(
                    "{}/signal?session={}&after={after}&wait={wait}",
                    room_path(r)?,
                    enc(&session)
                ),
                Duration::from_secs(wait + 15),
            );
            match out {
                Ok(v) => {
                    if let Some(n) = v["next"].as_u64() {
                        save(c, room, &session, n)?;
                    }
                    Ok(v)
                }
                Err(e) => {
                    if e.to_string().starts_with("gone") {
                        let _ = forget(c, room);
                    }
                    Err(e)
                }
            }
        }
        "voice_token" => {
            let (session, _) = session_of(c, s(r, "room")?)?;
            c.post(
                &sess,
                &format!("{}/token", room_path(r)?),
                &json!({"session": session}),
            )
        }
        "voice_ice" => c.get(&sess, "/v1/voice/ice", t),
        "voice_moderate" => {
            let b = pick(r, &["do", "account"]);
            let out = c.post(&sess, &format!("{}/moderate", room_path(r)?), &b)?;
            let _ = c.sync_quiet(0);
            Ok(out)
        }
        "voice_stage" => {
            let (session, _) = session_of(c, s(r, "room")?)?;
            let mut b = pick(r, &["do"]);
            b["session"] = json!(session);
            c.post(&sess, &format!("{}/stage", room_path(r)?), &b)
        }
        "voice_settings" => {
            let b = pick(
                r,
                &[
                    "mesh_max",
                    "signal_rate",
                    "sfu_kind",
                    "sfu_url",
                    "sfu_api_key",
                    "sfu_api_secret",
                    "stun",
                    "turn",
                    "turn_secret",
                    "turn_ttl",
                    "token_ttl",
                ],
            );
            if b.as_object().is_some_and(|o| o.is_empty()) {
                c.get(&sess, "/v1/admin/voice", t)
            } else {
                c.put(&sess, "/v1/admin/voice", &b)
            }
        }
        other => bail!("unknown action {other:?}"),
    }
}
