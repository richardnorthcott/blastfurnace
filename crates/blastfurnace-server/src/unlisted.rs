// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hidden servers (feature `server.hidden`): the admin setting `hidden`, or
//! `--hidden`, off unless asked for.
//!
//! A hidden server tells nobody where it is. Whoever has its address or an
//! invite reaches it as before; it just isn't announced or listed:
//!
//! - **Discovery table** (`dht`): it takes back its record, stops naming
//!   itself when it asks other nodes something, and doesn't answer them.
//! - **Signpost** (`signpost`): not published.
//! - **Local network** (`bonjour`): not announced.
//! - **Hub** (`hub`): its profile isn't listed, and its communities and
//!   apps are taken off.
//! - **Nostr relays** (`flux`): the announcement is deleted, and the
//!   profile says nothing about the address.
//! - **Its own public lists** (`/v1/public/communities`, `apps`,
//!   `directory`): empty for anyone who isn't signed in.
//! - **Teams on one server** (`hosting`): `/v1/public/teams` leaves it out.
//! - **Search engines**: every answer asks them not to index it.
//!
//! It applies at once, both ways. What it can't take back is in [`notes`].

use crate::{Server, Shared};
use anyhow::Result;
use axum::extract::{Request, State};
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use blastfurnace_engine::Store;
use serde_json::json;

pub const SETTING: &str = "hidden";

/// Whether an admin saved the setting.
pub(crate) fn saved(s: &Store) -> bool {
    crate::admin::saved(s)
        .get(SETTING)
        .and_then(|v| v.as_bool())
        == Some(true)
}

/// The public lists. A hidden server fills them only for its own people.
const LISTS: &[&str] = &[
    "/v1/public/communities",
    "/v1/public/apps",
    "/v1/public/directory",
];

/// Keeps a hidden server's public lists from anyone who isn't signed in,
/// and asks search engines to leave it out.
pub(crate) async fn guard(State(srv): State<Shared>, req: Request, next: Next) -> Response {
    if !srv.hidden() {
        return next.run(req).await;
    }
    let list = LISTS.contains(&req.uri().path());
    let mut r = if list && crate::auth(&srv, req.headers()).await.is_err() {
        Json(json!({
            "communities": [], "apps": [], "servers": [],
            "categories": crate::community::CATEGORIES, "hidden": true,
        }))
        .into_response()
    } else {
        next.run(req).await
    };
    r.headers_mut().insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow, noarchive"),
    );
    r
}

/// Where this server's address may still be known, for its admin.
pub fn notes(srv: &Server, s: &Store) -> Result<Vec<String>> {
    let mut out = vec![];
    let host = reqwest::Url::parse(&srv.config.public_url)
        .ok()
        .filter(|u| u.scheme() == "https")
        .and_then(|u| u.domain().map(str::to_string));
    if let Some(h) = host {
        out.push(format!("Certificates from public authorities, such as Let's Encrypt (Tailscale's too), are listed for good in public logs with their names. If this server uses one, anyone can read “{h}” there. A wildcard certificate, or one from your own authority, doesn't give the full name away."));
    }
    let peers: i64 = s
        .conn()
        .query_row("SELECT count(*) FROM fed_peers", [], |r| r.get(0))?;
    if peers > 0 {
        out.push(format!(
            "{} this one is linked with {} its address.",
            if peers == 1 {
                "One server".to_string()
            } else {
                format!("{peers} servers")
            },
            if peers == 1 { "knows" } else { "know" }
        ));
    }
    let hub = crate::hub::settings(s);
    if !hub.url.is_empty() && hub.services.need_registration() {
        out.push(format!("The hub at {} still has this server's address for the services you use there, but doesn't list it.", hub.url));
    }
    out.push("Anyone who has the address already, or tries the machine's IP address and port, still reaches the sign-in. Copies others made while the server was listed aren't in its hands.".into());
    Ok(out)
}

/// Carries a change to everywhere the server was announced, and once at
/// start when it is hidden (it may have been announced before).
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut rx = srv.watch_hidden();
        let mut hidden = *rx.borrow_and_update();
        if hidden {
            apply(&srv, true).await;
        }
        while rx.changed().await.is_ok() {
            let now = *rx.borrow_and_update();
            if now != hidden {
                hidden = now;
                apply(&srv, now).await;
            }
        }
    });
}

async fn apply(srv: &Shared, hidden: bool) {
    let s2 = srv.clone();
    let _ = tokio::task::spawn_blocking(move || crate::flux::publish_discovery(&s2)).await;
    let hub = srv
        .with_store(|s| {
            Ok(crate::hub::usable(s) && crate::hub::settings(s).services.need_registration())
        })
        .unwrap_or(false);
    if hub {
        if let Err(e) = crate::hub::publish(srv).await {
            crate::admin::log("warning", format!("hub: {e}"));
        }
        crate::hub::listings::forget_cache();
        if let Err(e) = crate::hub::listings::sync(srv).await {
            crate::admin::log("warning", format!("hub: listings: {e}"));
        }
    }
    if let Err(e) = crate::dht::refresh(srv).await {
        crate::admin::log("warning", format!("discovery table: {e}"));
    }
    crate::admin::log(
        "info",
        if hidden {
            "This server is hidden: it isn't announced or listed anywhere".to_string()
        } else {
            "This server is no longer hidden".to_string()
        },
    );
}
