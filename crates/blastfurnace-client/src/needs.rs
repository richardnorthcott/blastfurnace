// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Which side is too old for a feature, and what is done about it (feature
//! `needs`; the table is `blastfurnace_proto::features`).
//!
//! - `capabilities` answers `updates`: what this app is too old for and what
//!   the server is too old for, with names and releases to show.
//! - An action of a feature the server lacks is refused here, before it is
//!   sent, with the code `server_too_old`.
//! - `sync` tells the server once what it is too old for, and the server
//!   tells its admins. A server from before `needs` can't: there the admin's
//!   own app says it, from `updates`.

use crate::{client_capabilities, Client, Session};
use anyhow::{bail, Result};
use blastfurnace_proto::capabilities::Capabilities;
use blastfurnace_proto::features::{self, Missing, Needs, MAX_NAMED};
use serde_json::{json, Value};

/// `meta`: the client and server the server was last told about.
const TOLD: &str = "needs_told";

/// Why an action wasn't sent. `error_json` gives `missing` to the app.
#[derive(Debug)]
pub struct ServerTooOld {
    pub missing: Missing,
    software: String,
}

impl std::fmt::Display for ServerTooOld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let m = &self.missing;
        write!(
            f,
            "server_too_old: {} needs {} on the server, which runs {}. Ask a server admin to update it",
            m.title.as_deref().unwrap_or(&m.feature),
            m.release.as_deref().map_or("a newer Blastfurnace".into(), |r| format!("Blastfurnace {r} or newer")),
            if self.software.is_empty() { "an older one" } else { &self.software },
        )
    }
}

impl std::error::Error for ServerTooOld {}

/// What each side is too old for, from the server's well-known document.
pub(crate) fn updates(document: &Value) -> Value {
    let me = client_capabilities();
    json!({
        "app": features::app_too_old_for(&me, document),
        "server": features::server_too_old_for(&me, document),
    })
}

/// Refuses an action whose feature the server lacks.
pub(crate) fn check_action(c: &Client, action: &str) -> Result<()> {
    match features::of_action(action) {
        Some(n) => check(c, n),
        None => Ok(()),
    }
}

/// [`check`] for an action that only sometimes needs a feature's newer
/// version.
pub(crate) fn feature(c: &Client, name: &str, version: u32) -> Result<()> {
    match features::NEEDS
        .iter()
        .find(|n| n.feature == name && n.version == version)
    {
        Some(n) => check(c, n),
        None => Ok(()),
    }
}

pub(crate) fn check(c: &Client, n: &Needs) -> Result<()> {
    let Some(sess) = c.session()? else {
        return Ok(());
    };
    let has = |d: &Value| Capabilities::from_json(d).is_ok_and(|s| s.has(n.feature, n.version));
    let kept = |c: &Client| -> Result<Option<Value>> {
        Ok(c.with_store(|s| s.meta_get("server_capabilities"))?
            .and_then(|v| serde_json::from_str(&v).ok()))
    };
    if kept(c)?.is_some_and(|d| has(&d)) {
        return Ok(());
    }
    // It may have been updated since. Out of reach, what it last said
    // stands; from a server never heard, nothing is known.
    let d = match c.refresh_capabilities(&sess.server) {
        Ok(d) => d,
        Err(e) if e.to_string().starts_with("offline") => match kept(c)? {
            Some(d) => d,
            None => return Err(e),
        },
        Err(e) => return Err(e),
    };
    if has(&d) {
        return Ok(());
    }
    if features::switched_off(n, &d) {
        bail!("forbidden: {} is switched off on this server", n.title);
    }
    Err(ServerTooOld {
        missing: Missing {
            feature: n.feature.into(),
            version: n.version,
            title: Some(n.title.into()),
            release: features::release(n.server).map(|_| n.server.into()),
        },
        software: d["software"].as_str().unwrap_or_default().into(),
    }
    .into())
}

/// Tells the server what it is too old for, once for each pair of versions.
pub(crate) fn tell(c: &Client, sess: &Session) -> Result<()> {
    if c.is_server_side() {
        return Ok(());
    }
    let (doc, digest, told) = c.with_store(|s| {
        Ok((
            s.meta_get("server_capabilities")?,
            s.meta_get("capabilities_digest")?.unwrap_or_default(),
            s.meta_get(TOLD)?,
        ))
    })?;
    let Some(doc) = doc.and_then(|d| serde_json::from_str::<Value>(&d).ok()) else {
        return Ok(());
    };
    let pair = format!("{} {digest}", client_capabilities().digest);
    if told.as_deref() == Some(pair.as_str()) {
        return Ok(());
    }
    let missing = features::server_too_old_for(&client_capabilities(), &doc);
    send(c, sess, &doc, &missing)?;
    c.with_store(|s| s.meta_set(TOLD, &pair))
}

/// Sends the list to a server that takes one. A refusal (an agent's
/// session, say) isn't tried again; a server out of reach is.
pub(crate) fn send(c: &Client, sess: &Session, doc: &Value, missing: &[Missing]) -> Result<bool> {
    if missing.is_empty() || !Capabilities::from_json(doc)?.has("needs", 1) {
        return Ok(false);
    }
    let list: Vec<Value> = missing
        .iter()
        .take(MAX_NAMED)
        .map(|m| json!({"feature": m.feature, "version": m.version, "release": m.release}))
        .collect();
    match c.post(sess, "/v1/needs", &json!({ "features": list })) {
        Ok(r) => Ok(r["new"] == true),
        Err(e) if e.to_string().starts_with("offline") => Err(e),
        Err(_) => Ok(false),
    }
}
