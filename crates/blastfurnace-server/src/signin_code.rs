// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ties a sign-in at another service (an MCP server, Basecamp, T3 Code) to
//! the person here who started it (`signin.code`).
//!
//! A sign-in link works in any browser, so someone could start one, send
//! the link to a colleague, and have the colleague's access land in their
//! own connection. So what the provider gives isn't used yet when the
//! browser comes back: it waits, and the browser shows a short code. Only
//! the person who started the sign-in can type it, in Blastfurnace, and
//! whoever is at the browser is told who that is.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rand::Rng;
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// How long a code can be typed.
const FOR_MS: i64 = 10 * 60_000;
/// Wrong codes before the sign-in has to start again.
const TRIES: i64 = 5;

fn digest(id: &str, code: &str) -> String {
    hex::encode(Sha256::digest(format!("{id}.{code}").as_bytes()))
}

/// Remembers who started a sign-in, in the connection's secrets.
pub(crate) fn started(sec: &mut Value, by: &str) {
    sec["by"] = json!(by);
    if let Some(m) = sec.as_object_mut() {
        m.remove("waiting");
    }
}

/// The provider answered: `new` (the secrets to use from now on) and `more`
/// wait for the code. What the connection had goes on working until then.
/// Answers the page to show in the browser. `table` is ours, never input.
pub(crate) fn wait(
    s: &Store,
    table: &str,
    id: &str,
    mut new: Value,
    more: Value,
    what: &str,
) -> Result<String> {
    let by = new["by"]
        .as_str()
        .context("start the sign-in again")?
        .to_string();
    if let Some(m) = new.as_object_mut() {
        for k in ["verifier", "state", "state_until", "waiting", "by"] {
            m.remove(k);
        }
    }
    let secret: String = s.conn().query_row(
        &format!("SELECT secret FROM {table} WHERE id = ?1"),
        [id],
        |r| r.get(0),
    )?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    if let Some(m) = sec.as_object_mut() {
        // The link has been used.
        for k in ["verifier", "state", "state_until"] {
            m.remove(k);
        }
    }
    let code = format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000u32));
    sec["waiting"] = json!({"code": digest(id, &code), "until": now_ms() + FOR_MS, "tries": 0, "new": new, "more": more});
    s.conn().execute(
        &format!("UPDATE {table} SET secret = ?2 WHERE id = ?1"),
        params![id, sec.to_string()],
    )?;
    let who = s.person(&by)?;
    Ok(format!(
        "Almost done. Type this code in Blastfurnace: {} {}\n\n{} (@{}) started this, and what you just allowed at {what} will be used by the agents and people of their space. If that isn't you, or someone you mean to help, close this window: without the code nothing is connected.",
        &code[..3], &code[3..], who.name, who.handle
    ))
}

/// `actor` types the code: the secrets and extras that waited. The caller
/// stores them.
pub(crate) fn take(
    s: &Store,
    table: &str,
    id: &str,
    actor: &str,
    code: &str,
) -> Result<(Value, Value)> {
    let secret: String = s.conn().query_row(
        &format!("SELECT secret FROM {table} WHERE id = ?1"),
        [id],
        |r| r.get(0),
    )?;
    let mut sec: Value = serde_json::from_str(&secret)?;
    ensure!(
        sec["by"].as_str() == Some(actor),
        "forbidden: only the person who started this sign-in can finish it"
    );
    let w = sec["waiting"].clone();
    ensure!(
        w["until"].as_i64().unwrap_or(0) > now_ms(),
        "invalid: no sign-in is waiting for a code; start again"
    );
    let typed: String = code.chars().filter(char::is_ascii_digit).collect();
    if digest(id, &typed) == w["code"].as_str().unwrap_or("") {
        return Ok((w["new"].clone(), w["more"].clone()));
    }
    let tries = w["tries"].as_i64().unwrap_or(0) + 1;
    if tries >= TRIES {
        if let Some(m) = sec.as_object_mut() {
            m.remove("waiting");
        }
    } else {
        sec["waiting"]["tries"] = json!(tries);
    }
    s.conn().execute(
        &format!("UPDATE {table} SET secret = ?2 WHERE id = ?1"),
        params![id, sec.to_string()],
    )?;
    if tries >= TRIES {
        bail!("invalid: that code is wrong too many times; start the sign-in again");
    }
    bail!("invalid: that isn't the code the browser shows")
}

/// What a `sign_in` call may carry: the code, to finish one.
#[derive(serde::Deserialize, Default)]
pub(crate) struct Code {
    #[serde(default)]
    pub code: Option<String>,
}
