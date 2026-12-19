// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Connections to Nostr relays: one task per relay, holding a WebSocket.
//!
//! On connecting it answers any NIP-42 challenge, subscribes to the
//! linked groups and to events naming the furnace, and sends what waits
//! in the outbox. Outgoing events go through the outbox (in the database)
//! so nothing is lost while a relay is offline: an event leaves the
//! outbox when the relay answers `OK true` (or `duplicate`), stays for
//! another try on `auth-required`, `restricted`, `rate-limited` or no
//! answer, and is marked failed on any other refusal. A relay that drops
//! is retried with backoff (1 s, doubling, at most a minute).

use super::{links_on, map, my_pubkeys, wanted_relays};
use crate::forge::clip;
use crate::slack::ws;
use crate::Shared;
use anyhow::{Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_flux::msg::{self, RelayMsg};
use blastfurnace_flux::{kind, now_secs, Event};
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

pub(crate) enum Cmd {
    /// Something changed: resubscribe and send what's queued.
    Poke,
    /// Reconnect (the key changed).
    Restart,
}

/// What inbound handling asks the connection to do next.
pub(crate) enum Want {
    /// Fetch an event we need (a reply's parent).
    Fetch(String),
    /// Fetch a person's profile.
    Profile(String),
    /// Subscriptions changed (a link was made or came alive).
    Resubscribe,
    /// New events wait in the outbox, possibly for other relays.
    Send,
}

type Pool = HashMap<String, mpsc::UnboundedSender<Cmd>>;

fn pool() -> &'static Mutex<Pool> {
    static P: LazyLock<Mutex<Pool>> = LazyLock::new(Default::default);
    &P
}

fn company(srv: &Shared) -> String {
    srv.with_store(|s| crate::dht::company_id(s))
        .unwrap_or_default()
}

/// Makes sure a task runs for every relay in use, and pokes each one so it
/// resubscribes and sends its queue. Tasks for relays no longer in use
/// notice and stop.
pub(crate) fn sync(srv: &Shared) {
    let Ok(wanted) = srv.with_store(|s| wanted_relays(s)) else {
        return;
    };
    let co = company(srv);
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut p = pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for url in &wanted {
        let key = format!("{co}|{url}");
        if p.get(&key).is_some_and(|tx| tx.send(Cmd::Poke).is_ok()) {
            continue;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        p.insert(key.clone(), tx);
        handle.spawn(run(srv.clone(), key, url.clone(), rx));
    }
    let prefix = format!("{co}|");
    for (k, tx) in p.iter() {
        if k.starts_with(&prefix) && !wanted.iter().any(|u| k[prefix.len()..] == **u) {
            let _ = tx.send(Cmd::Poke);
        }
    }
}

pub(crate) fn restart_all(srv: &Shared) {
    let prefix = format!("{}|", company(srv));
    for (k, tx) in pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        if k.starts_with(&prefix) {
            let _ = tx.send(Cmd::Restart);
        }
    }
}

/// Puts an event in a relay's outbox (once per relay and event).
pub(crate) fn enqueue(s: &Store, relay: &str, ev: &Event, link: Option<&str>) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_flux_outbox(relay, event, raw, link, state, created_at)
         VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
        params![relay, ev.id, ev.to_json(), link, now_ms()],
    )?;
    Ok(())
}

fn set_relay(srv: &Shared, url: &str, state: &str, error: Option<String>) {
    let (u, st) = (url.to_string(), state.to_string());
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_flux_relays(url, state, error) VALUES (?1, ?2, ?3)
             ON CONFLICT(url) DO UPDATE SET state = excluded.state,
               error = coalesce(excluded.error, srv_flux_relays.error),
               authed = CASE WHEN excluded.state = 'connected' THEN srv_flux_relays.authed ELSE 0 END",
            params![u, st, error],
        )?;
        Ok(())
    });
}

fn wanted(srv: &Shared, url: &str) -> bool {
    srv.with_store(|s| Ok(wanted_relays(s)?.iter().any(|u| u == url)))
        .unwrap_or(false)
}

async fn run(srv: Shared, key: String, url: String, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let mut wait = 1;
    loop {
        if !wanted(&srv, &url) {
            break;
        }
        self_pubkey(&srv, &url).await;
        match session(&srv, &url, &mut rx).await {
            Ok(true) => break,
            Ok(false) => wait = 1,
            Err(e) => {
                set_relay(&srv, &url, "offline", Some(clip(&format!("{e:#}"), 300)));
                wait = (wait * 2).min(60);
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
            c = rx.recv() => if c.is_none() { break },
        }
    }
    set_relay(&srv, &url, "closed", None);
    pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key);
}

/// The relay's own key, from its NIP-11 document (`self`), once: NIP-29
/// group metadata and moderation signed by it are trusted.
async fn self_pubkey(srv: &Shared, url: &str) {
    let u = url.to_string();
    let known = srv
        .with_store(|s| {
            Ok(s.conn()
                .query_row(
                    "SELECT self_pubkey FROM srv_flux_relays WHERE url = ?1",
                    [&u],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
        .unwrap_or(None);
    if known.is_some() {
        return;
    }
    let http = url
        .replacen("wss://", "https://", 1)
        .replacen("ws://", "http://", 1);
    let Ok(c) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("Blastfurnace Flux")
        .build()
    else {
        return;
    };
    let Ok(r) = c
        .get(&http)
        .header("accept", "application/nostr+json")
        .send()
        .await
    else {
        return;
    };
    let Ok(v) = r.json::<Value>().await else {
        return;
    };
    if let Some(pk) = v["self"]
        .as_str()
        .or(v["pubkey"].as_str())
        .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        let (u, pk) = (url.to_string(), pk.to_ascii_lowercase());
        let _ = srv.with_store(|s| {
            s.conn().execute(
                "INSERT INTO srv_flux_relays(url, state, self_pubkey) VALUES (?1, 'connecting', ?2)
                 ON CONFLICT(url) DO UPDATE SET self_pubkey = excluded.self_pubkey",
                params![u, pk],
            )?;
            Ok(())
        });
    }
}

struct Sess {
    url: String,
    auth_event: Option<String>,
    n: u64,
}

/// One connection; `Ok(true)` when the relay is no longer wanted.
async fn session(srv: &Shared, url: &str, rx: &mut mpsc::UnboundedReceiver<Cmd>) -> Result<bool> {
    let mut sock = ws::open(url, true).await?;
    set_relay(srv, url, "connected", None);
    let mut st = Sess {
        url: url.to_string(),
        auth_event: None,
        n: 0,
    };
    subscribe(srv, &mut sock, &st).await?;
    flush(srv, &mut sock, url).await?;
    loop {
        tokio::select! {
            m = sock.recv() => {
                let Some(text) = m? else { return Ok(false) };
                on_message(srv, &mut sock, &mut st, &text).await?;
            }
            c = rx.recv() => match c {
                Some(Cmd::Poke) => {
                    if !wanted(srv, url) {
                        sock.close().await;
                        return Ok(true);
                    }
                    subscribe(srv, &mut sock, &st).await?;
                    flush(srv, &mut sock, url).await?;
                }
                Some(Cmd::Restart) | None => {
                    sock.close().await;
                    return Ok(false);
                }
            },
            _ = tokio::time::sleep(Duration::from_secs(30)) => {
                flush(srv, &mut sock, url).await?;
            }
        }
    }
}

/// The kinds read from a linked group.
pub(crate) const GROUP_KINDS: &[u32] = &[
    kind::DELETION,
    kind::REACTION,
    kind::CHAT,
    kind::THREAD,
    kind::COMMENT,
    kind::GROUP_DELETE_EVENT,
    kind::FLUX_APPROVAL,
    kind::BUZZ_STREAM_V2,
    kind::BUZZ_EDIT,
    kind::BUZZ_FORUM_POST,
    kind::BUZZ_FORUM_COMMENT,
];

/// The subscriptions for this relay: each linked group, the group's
/// NIP-29 metadata, events naming the furnace, and edits, deletes and
/// reactions aimed at what was bridged.
pub(crate) fn filters(s: &Store, url: &str) -> Result<Vec<(String, Vec<Value>)>> {
    let me = my_pubkeys(s)?;
    let mut subs = vec![];
    let links = links_on(s, url)?;
    let mut groups = vec![];
    for l in &links {
        let last: Option<i64> = s.conn().query_row(
            "SELECT last_event FROM srv_flux_links WHERE id = ?1",
            [&l.id],
            |r| r.get(0),
        )?;
        let since = last.map_or(l.since, |t| t.max(l.since) - 600).max(0);
        subs.push((
            format!("g-{}", &l.id[l.id.len().saturating_sub(12)..]),
            vec![json!({"kinds": GROUP_KINDS, "#h": [l.grp], "since": since})],
        ));
        groups.push(l.grp.clone());
    }
    if !groups.is_empty() {
        subs.push((
            "meta".into(),
            vec![json!({"kinds": [kind::GROUP_METADATA, kind::GROUP_ADMINS, kind::GROUP_MEMBERS], "#d": groups})],
        ));
    }
    subs.push((
        "me".into(),
        vec![json!({"kinds": [
            kind::FLUX_IDENTITY_CLAIM, kind::FLUX_APPROVAL, kind::GROUP_PUT_USER, kind::GROUP_REMOVE_USER,
            kind::GROUP_MEMBERS, kind::BUZZ_MEMBER_ADDED, kind::BUZZ_MEMBER_REMOVED,
        ], "#p": me})],
    ));
    let mut q = s.conn().prepare(
        "SELECT i.event FROM srv_flux_items i JOIN srv_flux_links l ON l.id = i.link
         WHERE i.deleted = 0 AND i.kind != 7 AND EXISTS (SELECT 1 FROM json_each(l.relays) WHERE value = ?1)
         ORDER BY i.created_at DESC LIMIT 200",
    )?;
    let ids: Vec<String> = q
        .query_map([url], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if !ids.is_empty() {
        subs.push((
            "e".into(),
            vec![json!({"kinds": [kind::DELETION, kind::REACTION, kind::BUZZ_EDIT, kind::GROUP_DELETE_EVENT], "#e": ids})],
        ));
    }
    Ok(subs)
}

async fn subscribe(srv: &Shared, sock: &mut ws::Ws, st: &Sess) -> Result<()> {
    let u = st.url.clone();
    let subs = srv.with_store(|s| filters(s, &u))?;
    for (id, f) in subs {
        sock.send_text(&msg::req(&id, &f)).await?;
    }
    Ok(())
}

/// Sends what waits in the outbox for this relay. A row sent but not yet
/// answered is sent again after a backoff (30 s doubling to an hour).
async fn flush(srv: &Shared, sock: &mut ws::Ws, url: &str) -> Result<()> {
    let u = url.to_string();
    let now = now_ms();
    let rows: Vec<(i64, String)> = srv.with_store(|s| {
        let mut q = s.conn().prepare(
            "SELECT id, raw, tries, sent_at FROM srv_flux_outbox WHERE relay = ?1 AND state = 'queued' ORDER BY id LIMIT 200",
        )?;
        let v: Vec<(i64, String, i64, Option<i64>)> = q
            .query_map([&u], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let due: Vec<(i64, String)> = v
            .into_iter()
            .filter(|(_, _, tries, sent)| {
                sent.is_none_or(|t| now - t >= (30_000i64 << (*tries).clamp(0, 7)).min(3_600_000))
            })
            .map(|(id, raw, ..)| (id, raw))
            .collect();
        for (id, _) in &due {
            s.conn().execute(
                "UPDATE srv_flux_outbox SET sent_at = ?2, tries = tries + 1 WHERE id = ?1",
                params![id, now],
            )?;
        }
        Ok(due)
    })?;
    for (_, raw) in rows {
        let ev: Event = serde_json::from_str(&raw).context("bad outbox row")?;
        sock.send_text(&msg::event(&ev)).await?;
    }
    Ok(())
}

async fn on_message(srv: &Shared, sock: &mut ws::Ws, st: &mut Sess, text: &str) -> Result<()> {
    let m = match msg::parse_relay(text) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    match m {
        RelayMsg::Auth(challenge) => {
            let k = srv.with_store(|s| super::keys(s))?;
            let ev = msg::auth_event(&k, &st.url, &challenge, now_secs());
            st.auth_event = Some(ev.id.clone());
            sock.send_text(&msg::auth(&ev)).await?;
        }
        RelayMsg::Ok {
            id,
            accepted,
            message,
        } => {
            if st.auth_event.as_deref() == Some(id.as_str()) {
                let u = st.url.clone();
                if accepted {
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_flux_relays SET authed = 1, error = NULL WHERE url = ?1",
                            [&u],
                        )?;
                        Ok(())
                    })?;
                    // What the relay refused before we signed in goes again.
                    srv.with_store(|s| {
                        s.conn().execute(
                            "UPDATE srv_flux_outbox SET sent_at = NULL WHERE relay = ?1 AND state = 'queued'",
                            [&u],
                        )?;
                        Ok(())
                    })?;
                    subscribe(srv, sock, st).await?;
                    flush(srv, sock, &st.url).await?;
                } else {
                    set_relay(
                        srv,
                        &st.url,
                        "connected",
                        Some(format!("sign-in refused: {}", clip(&message, 200))),
                    );
                }
                return Ok(());
            }
            let activate = on_ok(srv, &st.url, &id, accepted, &message)?;
            if activate {
                subscribe(srv, sock, st).await?;
                flush(srv, sock, &st.url).await?;
            }
        }
        RelayMsg::Closed { sub, message } => {
            if msg::prefix(&message) != "auth-required" {
                set_relay(
                    srv,
                    &st.url,
                    "connected",
                    Some(clip(&format!("subscription {sub} closed: {message}"), 300)),
                );
            }
        }
        RelayMsg::Eose(sub) => {
            if sub.starts_with("f-") || sub.starts_with("p-") {
                sock.send_text(&msg::close(&sub)).await?;
            }
        }
        RelayMsg::Notice(n) => {
            crate::report!("flux: {} says: {}", st.url, clip(&n, 200));
        }
        RelayMsg::Event { event, .. } => {
            let ev: Event = match serde_json::from_value(event) {
                Ok(e) => e,
                Err(e) => {
                    refused(srv, &st.url, None, &format!("unreadable event: {e}"));
                    return Ok(());
                }
            };
            if let Err(e) = ev.verify() {
                refused(srv, &st.url, Some(&ev), &format!("{e:#}"));
                return Ok(());
            }
            let wants = match map::inbound(srv, &st.url, &ev) {
                Ok(w) => w,
                Err(e) => {
                    crate::report!("flux: event {} from {}: {e:#}", &ev.id[..12], st.url);
                    vec![]
                }
            };
            for w in wants {
                match w {
                    Want::Fetch(id) => {
                        st.n += 1;
                        sock.send_text(&msg::req(&format!("f-{}", st.n), &[json!({"ids": [id]})]))
                            .await?;
                    }
                    Want::Profile(pk) => {
                        st.n += 1;
                        sock.send_text(&msg::req(
                            &format!("p-{}", st.n),
                            &[json!({"kinds": [kind::PROFILE], "authors": [pk], "limit": 1})],
                        ))
                        .await?;
                    }
                    Want::Resubscribe => subscribe(srv, sock, st).await?,
                    Want::Send => {
                        flush(srv, sock, &st.url).await?;
                        sync(srv);
                    }
                }
            }
        }
        RelayMsg::Other => {}
    }
    Ok(())
}

/// A forged or unreadable event: refused, and counted on the relay (and
/// on its link, when it names one).
fn refused(srv: &Shared, url: &str, ev: Option<&Event>, why: &str) {
    crate::report!("flux: refused an event from {url}: {why}");
    let (u, w) = (
        url.to_string(),
        clip(&format!("refused an event: {why}"), 300),
    );
    let grp = ev.and_then(|e| e.tag("h")).map(str::to_string);
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_flux_relays SET refused = refused + 1, error = ?2 WHERE url = ?1",
            params![u, w],
        )?;
        if let Some(g) = grp {
            if let Some(l) = super::link_for(s, &u, &g)? {
                s.conn().execute(
                    "UPDATE srv_flux_links SET refused = refused + 1, error = ?2 WHERE id = ?1",
                    params![l.id, w],
                )?;
            }
        }
        Ok(())
    });
}

/// The relay's answer to an event we sent. Returns whether a link came
/// alive (the relay took a message for its group).
fn on_ok(srv: &Shared, url: &str, id: &str, accepted: bool, message: &str) -> Result<bool> {
    let (u, i, m) = (url.to_string(), id.to_string(), message.to_string());
    srv.with_store(|s| {
        let link: Option<Option<String>> = s
            .conn()
            .query_row(
                "SELECT link FROM srv_flux_outbox WHERE relay = ?1 AND event = ?2",
                params![u, i],
                |r| r.get(0),
            )
            .optional()?;
        let Some(link) = link else {
            return Ok(false);
        };
        let p = msg::prefix(&m);
        if accepted || p == "duplicate" {
            s.conn().execute(
                "DELETE FROM srv_flux_outbox WHERE relay = ?1 AND event = ?2",
                params![u, i],
            )?;
            if let Some(l) = link {
                return super::map::activate(s, &l);
            }
            return Ok(false);
        }
        let (state, error) = match p {
            "auth-required" | "restricted" | "rate-limited" | "" => ("queued", m.clone()),
            _ => ("failed", m.clone()),
        };
        s.conn().execute(
            "UPDATE srv_flux_outbox SET state = ?3, error = ?4 WHERE relay = ?1 AND event = ?2",
            params![u, i, state, clip(&error, 300)],
        )?;
        if let Some(l) = link {
            s.conn().execute(
                "UPDATE srv_flux_links SET error = ?2 WHERE id = ?1",
                params![l, clip(&format!("{url}: {error}"), 300)],
            )?;
        }
        Ok(false)
    })
}
