// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Profile pictures (feature `avatars`): `avatar`, `avatar_set`,
//! `avatar_clear` and `avatar_fetch`.
//!
//! A picture from this device is cleaned here first
//! ([`blastfurnace_proto::avatar::clean`]), so its EXIF and other
//! metadata never leave the machine; the server cleans it again. The
//! directory then tells every device the picture's name, and views carry
//! `avatar: {url, hash}` wherever they show a person.

use crate::Client;
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::avatar;
use blastfurnace_proto::{b64, unb64};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// `?account=` for someone else's picture, or nothing for your own.
fn account_q(c: &Client, r: &Value) -> Result<String> {
    Ok(
        match r["account"].as_str().filter(|a| !a.trim().is_empty()) {
            Some(a) => format!("?account={}", enc(&c.account_id(a)?)),
            None => String::new(),
        },
    )
}

/// What the device knows of someone's picture.
fn show(c: &Client, account: &str) -> Result<Value> {
    c.with_store(|s| {
        let p = s.person(account)?;
        Ok(json!({ "account": p.id, "handle": p.handle, "name": p.name, "avatar": p.avatar }))
    })
}

pub(crate) fn run(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "avatar" => {
            let _ = c.refresh_directory(&sess);
            let who = match r["account"].as_str() {
                Some(a) => c.account_id(a)?,
                None => sess.account.clone(),
            };
            show(c, &who)
        }
        "avatar_set" => {
            let q = account_q(c, r)?;
            let out = match (r.get("data").and_then(Value::as_str), r.get("file")) {
                (Some(d), _) => {
                    let raw = unb64(d).map_err(|_| anyhow!("invalid: data is base64"))?;
                    put(c, &sess, &q, &raw)?
                }
                (None, Some(Value::String(f))) if f.starts_with("f_") => {
                    let mut body = json!({ "file": f });
                    if let Some(a) = r["account"].as_str() {
                        body["account"] = json!(c.account_id(a)?);
                    }
                    c.post(&sess, "/v1/avatar", &body)?
                }
                (None, Some(Value::Object(o))) if o.contains_key("id") || o.contains_key("file") => {
                    let id = o
                        .get("file")
                        .and_then(|f| f.get("id"))
                        .or_else(|| o.get("id"))
                        .and_then(Value::as_str)
                        .context("invalid: a file object has an id")?;
                    let mut body = json!({ "file": id });
                    if let Some(a) = r["account"].as_str() {
                        body["account"] = json!(c.account_id(a)?);
                    }
                    c.post(&sess, "/v1/avatar", &body)?
                }
                (None, Some(Value::String(_))) if c.is_server_side() => bail!(
                    "forbidden: a picture here is data (base64) or an f_ id from an upload; a path would name a file on the server's machine"
                ),
                (None, Some(Value::String(local))) => {
                    let raw = std::fs::read(local).with_context(|| format!("not found: {local}"))?;
                    ensure!(
                        raw.len() <= avatar::MAX_BYTES * 4,
                        "too big: a picture is at most 2 MiB"
                    );
                    put(c, &sess, &q, &raw)?
                }
                _ => bail!("invalid: give file (a path on this device, an f_ id or a file object) or data (base64)"),
            };
            let _ = c.refresh_directory(&sess);
            Ok(out)
        }
        "avatar_clear" => {
            let out = c.delete(&sess, &format!("/v1/avatar{}", account_q(c, r)?))?;
            let _ = c.refresh_directory(&sess);
            Ok(out)
        }
        "avatar_fetch" => {
            let hash = match (r["hash"].as_str(), r["account"].as_str()) {
                (Some(h), _) => h.to_string(),
                (None, a) => {
                    let _ = c.refresh_directory(&sess);
                    let who = match a {
                        Some(a) => c.account_id(a)?,
                        None => sess.account.clone(),
                    };
                    c.with_store(|s| s.account(&who))?
                        .and_then(|x| x.avatar)
                        .context("not found: no picture")?
                }
            };
            ensure!(avatar::valid_hash(&hash), "invalid: hash is 64 hex digits");
            let size = r["size"].as_u64().unwrap_or(128).clamp(16, 1024);
            let resp = c
                .http
                .get(c.url(&sess.server, &format!("{}?s={size}", avatar::url(&hash))))
                .bearer_auth(&sess.token)
                .timeout(Duration::from_secs(30))
                .send()
                .map_err(|e| anyhow!("offline: {e}"))?;
            if resp.status().as_u16() == 404 {
                bail!("not found: no such picture");
            }
            ensure!(
                resp.status().is_success(),
                "the server answered {}",
                resp.status()
            );
            let mime = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let bytes = resp.bytes()?.to_vec();
            ensure!(
                hex::encode(Sha256::digest(&bytes)) == hash,
                "the picture the server sent isn't the one named {hash}"
            );
            let mut out =
                json!({ "hash": hash, "mime": mime, "size": bytes.len(), "verified": true });
            match r["save_to"].as_str() {
                // Fenced by LOCAL_KEYS: never inside a server.
                Some(p) => {
                    std::fs::write(p, &bytes).with_context(|| format!("couldn't write {p}"))?;
                    out["path"] = json!(p);
                }
                None => out["data"] = json!(b64(&bytes)),
            }
            Ok(out)
        }
        _ => bail!("unknown action {action}"),
    }
}

/// Cleans a picture on this device and sends it.
fn put(c: &Client, sess: &crate::Session, q: &str, raw: &[u8]) -> Result<Value> {
    let p = avatar::clean(raw)?;
    let r = c.send(
        c.http
            .put(c.url(&sess.server, &format!("/v1/avatar{q}")))
            .bearer_auth(&sess.token)
            .header("content-type", p.mime)
            .body(p.bytes)
            .timeout(Duration::from_secs(60)),
    );
    c.on_signed_out(&sess.token, r)
}
