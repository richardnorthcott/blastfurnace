// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mapping between Buzz (Nostr) and spaces, both ways.
//!
//! In: a forum root (kind 45001, or NIP-7D's 11) becomes a post, a reply
//! (45003, 1111, or a kind 9 with thread tags) a comment under its parent,
//! keeping the nesting. In a stream link a top-level chat message (kind 9)
//! becomes a comment on that day's post, so the space reads as a stream
//! and any message can be branched into a post of its own. Edits (40003)
//! by the author edit, deletions (kind 5 by the author, or 9005 by a
//! channel admin or the relay) delete, reactions (7) are mirrored by
//! @furnace, `nostr:npub…` mentions become @handles for linked people, and
//! `imeta` files become links. Every bridged item keeps its source event
//! id and Schnorr signature, on its `flux_message` card and in
//! `srv_flux_items` with the whole event.
//!
//! Out: what people write in a linked space is signed by the furnace's key
//! and sent to the space's first linked channel (posts) or to the thread
//! it answers (comments), with the writer's name in the text; edits,
//! deletes and reactions follow. @furnace's own events are not sent.

use super::relay::{self, Want};
use super::{account_of, keys, link_by_id, link_for, my_pubkeys, node, pubkey_of, signer, Link};
use crate::db::Bot;
use crate::forge::{clip, Ctx};
use crate::Shared;
use anyhow::{Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_flux::thread::{reply_tags, thread_of};
use blastfurnace_flux::{bech32, flux, kind, Event, Unsigned};
use blastfurnace_proto::firewall::{self, Mode};
use blastfurnace_proto::{
    new_id, now_ms, Card, CardField, CommentKind, Op, PostType, Role, SpaceKind,
};
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::Duration;

/// A bridged event.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub event: String,
    pub link: String,
    pub dir: String,
    pub kind: u32,
    pub pubkey: String,
    pub post: Option<String>,
    pub comment: Option<String>,
    pub target: Option<String>,
    pub emoji: Option<String>,
    pub deleted: bool,
}

const ITEM_COLS: &str = "event, link, dir, kind, pubkey, post, comment, target, emoji, deleted";

fn item_of_row(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        event: r.get(0)?,
        link: r.get(1)?,
        dir: r.get(2)?,
        kind: r.get(3)?,
        pubkey: r.get(4)?,
        post: r.get(5)?,
        comment: r.get(6)?,
        target: r.get(7)?,
        emoji: r.get(8)?,
        deleted: r.get(9)?,
    })
}

pub(crate) fn item(s: &Store, event: &str) -> Result<Option<Item>> {
    Ok(s.conn()
        .query_row(
            &format!("SELECT {ITEM_COLS} FROM srv_flux_items WHERE event = ?1"),
            [event],
            item_of_row,
        )
        .optional()?)
}

/// The event a post (comment `None`) or comment became, or came from.
fn item_for(s: &Store, post: &str, comment: Option<&str>) -> Result<Option<Item>> {
    Ok(match comment {
        Some(c) => s.conn().query_row(
            &format!("SELECT {ITEM_COLS} FROM srv_flux_items WHERE comment = ?1 AND kind NOT IN (5, 7, 40003) ORDER BY created_at LIMIT 1"),
            [c],
            item_of_row,
        ),
        None => s.conn().query_row(
            &format!("SELECT {ITEM_COLS} FROM srv_flux_items WHERE post = ?1 AND comment IS NULL AND kind NOT IN (5, 7, 40003) ORDER BY created_at LIMIT 1"),
            [post],
            item_of_row,
        ),
    }
    .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn record(
    s: &Store,
    ev: &Event,
    link: &str,
    dir: &str,
    post: Option<&str>,
    comment: Option<&str>,
    target: Option<&str>,
    emoji: Option<&str>,
) -> Result<()> {
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_flux_items(event, link, dir, kind, pubkey, post, comment, target, emoji, sig, raw, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![ev.id, link, dir, ev.kind, ev.pubkey, post, comment, target, emoji, ev.sig, ev.to_json(), now_ms()],
    )?;
    Ok(())
}

/// A pending link comes alive; true if it changed.
pub(crate) fn activate(s: &Store, link: &str) -> Result<bool> {
    let changed = s.conn().execute(
        "UPDATE srv_flux_links SET state = 'active', error = NULL WHERE id = ?1 AND state = 'pending'",
        [link],
    )? == 1;
    if changed {
        retry_now(s, link)?;
    }
    Ok(changed)
}

/// What a link's relays refused while it was pending goes again now.
fn retry_now(s: &Store, link: &str) -> Result<()> {
    s.conn().execute(
        "UPDATE srv_flux_outbox SET sent_at = NULL WHERE link = ?1 AND state = 'queued'",
        [link],
    )?;
    Ok(())
}

/// The space's link that posts go to: its first outbound one.
fn home_link(s: &Store, space: &str) -> Result<Option<Link>> {
    let id: Option<String> = s
        .conn()
        .query_row(
            "SELECT id FROM srv_flux_links WHERE space = ?1 AND state != 'removed' AND outbound = 1 ORDER BY created_at LIMIT 1",
            [space],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|i| link_by_id(s, &i)).transpose()
}

/// The link a post lives on: where it came from or went, else its space's.
pub(crate) fn link_of_post(s: &Store, post: &str) -> Result<Option<Link>> {
    if let Some(it) = item_for(s, post, None)? {
        if let Ok(l) = link_by_id(s, &it.link) {
            if l.state != "removed" {
                return Ok(Some(l));
            }
        }
    }
    let day: Option<String> = s
        .conn()
        .query_row(
            "SELECT link FROM srv_flux_days WHERE post = ?1",
            [post],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(d) = day {
        return Ok(link_by_id(s, &d).ok());
    }
    let space: Option<String> = s
        .conn()
        .query_row("SELECT space FROM posts WHERE id = ?1", [post], |r| {
            r.get(0)
        })
        .optional()?;
    match space {
        Some(sp) => home_link(s, &sp),
        None => Ok(None),
    }
}

fn ctx<'a>(s: &'a mut Store, bot: &'a Bot, link: &'a str, space: &'a str) -> Ctx<'a> {
    Ctx {
        store: s,
        bot,
        hook: link,
        space,
        applied: vec![],
        woke: 0,
    }
}

// MARK: inbound

/// Handles one verified event from a relay. Returns what the connection
/// should do next (fetch a parent, a profile, resubscribe, send).
pub(crate) fn inbound(srv: &Shared, url: &str, ev: &Event) -> Result<Vec<Want>> {
    let mut wants = vec![];
    let mut applied = false;
    let bot = &srv.bot;
    srv.with_store(|s| {
        let mut queue = VecDeque::from([ev.clone()]);
        while let Some(ev) = queue.pop_front() {
            let seen = s
                .conn()
                .query_row(
                    "SELECT 1 FROM srv_flux_seen WHERE event = ?1",
                    [&ev.id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if seen {
                continue;
            }
            let filed = handle(s, bot, url, &ev, &mut wants, &mut applied)?;
            if filed != Filed::Parked {
                s.conn().execute(
                    "INSERT OR IGNORE INTO srv_flux_seen(event, at) VALUES (?1, ?2)",
                    params![ev.id, now_ms()],
                )?;
            }
            if filed == Filed::Item {
                // Replies that waited for this one.
                let mut q = s
                    .conn()
                    .prepare("SELECT raw FROM srv_flux_parked WHERE waits_for = ?1")?;
                let raws: Vec<String> = q
                    .query_map([&ev.id], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                drop(q);
                s.conn()
                    .execute("DELETE FROM srv_flux_parked WHERE waits_for = ?1", [&ev.id])?;
                for r in raws {
                    if let Ok(p) = serde_json::from_str::<Event>(&r) {
                        if p.verify().is_ok() {
                            queue.push_back(p);
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    if applied {
        srv.notify();
    }
    Ok(wants)
}

#[derive(Debug, PartialEq, Eq)]
enum Filed {
    Nothing,
    Item,
    Parked,
}

fn handle(
    s: &mut Store,
    bot: &Bot,
    url: &str,
    ev: &Event,
    wants: &mut Vec<Want>,
    applied: &mut bool,
) -> Result<Filed> {
    let me = my_pubkeys(s)?;
    if me.contains(&ev.pubkey) {
        // Our own event, served back: the relay took it, so its link is alive.
        if let Some(l) = ev.tag("h").and_then(|g| link_for(s, url, g).ok().flatten()) {
            if activate(s, &l.id)? {
                wants.push(Want::Resubscribe);
                wants.push(Want::Send);
            }
        }
        return Ok(Filed::Nothing);
    }
    match ev.kind {
        kind::PROFILE => {
            let v: Value = serde_json::from_str(&ev.content).unwrap_or_default();
            let name = v["display_name"]
                .as_str()
                .filter(|n| !n.trim().is_empty())
                .or(v["name"].as_str())
                .unwrap_or("");
            s.conn().execute(
                "INSERT INTO srv_flux_people(pubkey, name, picture, fetched_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(pubkey) DO UPDATE SET name = excluded.name, picture = excluded.picture, fetched_at = excluded.fetched_at",
                params![ev.pubkey, clip(name.trim(), 80), v["picture"].as_str().map(|p| clip(p, 500)), now_ms()],
            )?;
            Ok(Filed::Nothing)
        }
        kind::FLUX_IDENTITY_CLAIM => {
            let Some(ch) = ev.tag("challenge") else {
                return Ok(Filed::Nothing);
            };
            let acct: Option<String> = s
                .conn()
                .query_row(
                    "SELECT account FROM srv_flux_challenges WHERE challenge = ?1",
                    [ch],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(a) = acct {
                match super::finish_claim(s, &a, ev) {
                    Ok(_) => wants.push(Want::Send),
                    Err(e) => crate::report!("flux: identity claim for {a} refused: {e:#}"),
                }
            }
            Ok(Filed::Nothing)
        }
        kind::FLUX_APPROVAL => {
            approval(s, bot, url, ev, applied)?;
            Ok(Filed::Nothing)
        }
        kind::GROUP_PUT_USER
        | kind::BUZZ_MEMBER_ADDED
        | kind::GROUP_REMOVE_USER
        | kind::BUZZ_MEMBER_REMOVED => {
            let k = keys(s)?.public_hex();
            if !ev.values("p").any(|p| p == k) {
                return Ok(Filed::Nothing);
            }
            let Some(g) = ev.tag("h") else {
                return Ok(Filed::Nothing);
            };
            let added = matches!(ev.kind, kind::GROUP_PUT_USER | kind::BUZZ_MEMBER_ADDED);
            membership(s, bot, url, g, added, wants, applied)?;
            Ok(Filed::Nothing)
        }
        kind::GROUP_METADATA | kind::GROUP_ADMINS | kind::GROUP_MEMBERS => {
            let relay_key: Option<String> = s
                .conn()
                .query_row(
                    "SELECT self_pubkey FROM srv_flux_relays WHERE url = ?1",
                    [url],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            // NIP-29: these are signed by the relay's own key.
            if relay_key.is_some_and(|k| k != ev.pubkey) {
                return Ok(Filed::Nothing);
            }
            let Some(g) = ev.tag("d") else {
                return Ok(Filed::Nothing);
            };
            s.conn().execute(
                "INSERT OR IGNORE INTO srv_flux_groups(relay, grp) VALUES (?1, ?2)",
                params![url, g],
            )?;
            match ev.kind {
                kind::GROUP_METADATA => {
                    let mode = ev
                        .values("t")
                        .find(|t| matches!(*t, "forum" | "stream"))
                        .map(str::to_string);
                    let name = ev.tag("name").map(|n| clip(n, 80));
                    s.conn().execute(
                        "UPDATE srv_flux_groups SET name = coalesce(?3, name), mode = coalesce(?4, mode) WHERE relay = ?1 AND grp = ?2",
                        params![url, g, name, mode],
                    )?;
                    if let (Some(n), Some(l)) = (&name, link_for(s, url, g)?) {
                        let named = s.conn().execute(
                            "UPDATE srv_flux_links SET grp_name = ?2 WHERE id = ?1 AND grp_name = ''",
                            params![l.id, n],
                        )? == 1;
                        if named && l.node {
                            // A node's space was named before the channel's
                            // name was known; its mode too, if nothing came yet.
                            ctx(s, bot, &l.id, &l.space).apply(Op::SpaceUpdate {
                                name: Some(n.clone()),
                                topic: None,
                                archived: None,
                                task_prefix: None,
                            })?;
                            if let Some(m) = &mode {
                                s.conn().execute(
                                    "UPDATE srv_flux_links SET mode = ?2 WHERE id = ?1
                                     AND NOT EXISTS (SELECT 1 FROM srv_flux_items WHERE link = ?1)",
                                    params![l.id, m],
                                )?;
                            }
                            *applied = true;
                        }
                    }
                }
                kind::GROUP_ADMINS => {
                    let admins: Vec<&str> = ev.values("p").collect();
                    s.conn().execute(
                        "UPDATE srv_flux_groups SET admins = ?3 WHERE relay = ?1 AND grp = ?2",
                        params![url, g, serde_json::to_string(&admins)?],
                    )?;
                }
                _ => {
                    let k = keys(s)?.public_hex();
                    if ev.values("p").any(|p| p == k) {
                        membership(s, bot, url, g, true, wants, applied)?;
                    }
                }
            }
            Ok(Filed::Nothing)
        }
        kind::DELETION => {
            deletion(s, bot, url, ev, applied)?;
            record_evidence(s, ev)?;
            Ok(Filed::Nothing)
        }
        kind::REACTION => reaction(s, bot, ev, applied),
        _ => {
            let Some(l) = ev.tag("h").and_then(|g| link_for(s, url, g).ok().flatten()) else {
                return Ok(Filed::Nothing);
            };
            if l.state == "removed" {
                return Ok(Filed::Nothing);
            }
            s.conn().execute(
                "UPDATE srv_flux_links SET last_event = max(coalesce(last_event, 0), ?2) WHERE id = ?1",
                params![l.id, ev.created_at as i64],
            )?;
            s.conn().execute(
                "UPDATE srv_flux_relays SET last_event = ?2 WHERE url = ?1",
                params![url, now_ms()],
            )?;
            match ev.kind {
                kind::BUZZ_EDIT => {
                    edit(s, bot, &l, ev, applied)?;
                    Ok(Filed::Nothing)
                }
                kind::GROUP_DELETE_EVENT => {
                    deletion(s, bot, url, ev, applied)?;
                    record_evidence(s, ev)?;
                    Ok(Filed::Nothing)
                }
                kind::CHAT
                | kind::BUZZ_STREAM_V2
                | kind::THREAD
                | kind::COMMENT
                | kind::BUZZ_FORUM_POST
                | kind::BUZZ_FORUM_COMMENT => message(s, bot, url, &l, ev, wants, applied),
                _ => Ok(Filed::Nothing),
            }
        }
    }
}

/// Keeps an edit or deletion as evidence, aimed at what it changed.
fn record_evidence(s: &Store, ev: &Event) -> Result<()> {
    let Some(t) = ev.values("e").next() else {
        return Ok(());
    };
    if let Some(it) = item(s, t)? {
        record(
            s,
            ev,
            &it.link,
            "in",
            it.post.as_deref(),
            it.comment.as_deref(),
            Some(t),
            None,
        )?;
    }
    Ok(())
}

/// The furnace was added to (or removed from) a group on a relay.
fn membership(
    s: &mut Store,
    bot: &Bot,
    url: &str,
    grp: &str,
    added: bool,
    wants: &mut Vec<Want>,
    applied: &mut bool,
) -> Result<()> {
    match link_for(s, url, grp)? {
        Some(l) if added => {
            let changed = s.conn().execute(
                "UPDATE srv_flux_links SET state = 'active', error = NULL WHERE id = ?1 AND state != 'active'",
                [&l.id],
            )?;
            if changed == 1 {
                retry_now(s, &l.id)?;
                wants.push(Want::Resubscribe);
                wants.push(Want::Send);
            }
        }
        Some(l) => {
            // The channel's admins took the furnace out: a node stops
            // sharing it; a Master Smith's link waits to be added again.
            let to = if l.node { "removed" } else { "pending" };
            s.conn().execute(
                "UPDATE srv_flux_links SET state = ?2, error = 'removed from the channel in Buzz' WHERE id = ?1",
                params![l.id, to],
            )?;
            wants.push(Want::Resubscribe);
        }
        None if added && node(s).as_deref() == Some(url) => {
            node_link(s, bot, url, grp, applied)?;
            wants.push(Want::Resubscribe);
        }
        None => {}
    }
    Ok(())
}

/// A Flux node was added to a channel: it gets a space of its own (owned
/// by @furnace, with the server's admins as owners) and an active link.
fn node_link(s: &mut Store, bot: &Bot, url: &str, grp: &str, applied: &mut bool) -> Result<()> {
    let (name, mode): (Option<String>, Option<String>) = s
        .conn()
        .query_row(
            "SELECT name, mode FROM srv_flux_groups WHERE relay = ?1 AND grp = ?2",
            params![url, grp],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((None, None));
    // Named from the channel's 39000; until that arrives, from its id (the
    // space is renamed when it does).
    let known = name.filter(|n| !n.trim().is_empty()).map(|n| clip(&n, 80));
    let name = known
        .clone()
        .unwrap_or_else(|| format!("Buzz {}", grp.chars().take(8).collect::<String>()));
    let mode = mode.unwrap_or_else(|| "stream".into());
    let space = new_id("s");
    let sign = |op: Op| {
        blastfurnace_proto::Event::new(&space, &bot.account, &bot.key.public().id(), op)
            .sign(&bot.key)
    };
    s.host_apply(&sign(Op::SpaceCreate {
        name: clip(&name, 80),
        topic: "Shared from Buzz by this Flux node.".into(),
        space_kind: SpaceKind::Closed,
        project: false,
        e2ee: false,
    }))?;
    let admins: Vec<String> = {
        let mut q = s
            .conn()
            .prepare("SELECT id FROM srv_accounts WHERE admin = 1 AND disabled = 0 AND id != ?1")?;
        let v = q
            .query_map([&bot.account], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        v
    };
    for a in admins {
        s.host_apply(&sign(Op::MemberSet {
            account: a,
            role: Role::Owner,
        }))?;
    }
    let id = new_id("fl");
    s.conn().execute(
        "INSERT INTO srv_flux_links(id, space, relays, grp, grp_name, mode, state, outbound, since, node, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', 1, ?7, 1, ?8, ?9)",
        params![id, space, serde_json::to_string(&[url])?, grp, known.unwrap_or_default(), mode,
                blastfurnace_flux::now_secs() as i64 - 3600, bot.account, now_ms()],
    )?;
    crate::db::audit(
        s,
        &bot.account,
        "flux_node_linked",
        &format!("{id} {space} {grp}"),
    )?;
    *applied = true;
    Ok(())
}

static NPUB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"nostr:(npub1[02-9ac-hj-np-z]{58})").expect("regex"));
static HANDLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[^\w@/]|[\p{Han}\p{Hiragana}\p{Katakana}ー\p{Hangul}\p{Thai}])@([A-Za-z0-9_][A-Za-z0-9_.-]{0,39})").expect("regex")
});

fn short(pk: &str) -> String {
    let n = bech32::npub(pk);
    if n.len() > 16 {
        format!("{}…{}", &n[..10], &n[n.len() - 4..])
    } else {
        n
    }
}

/// A Nostr person as shown here: (name, @handle if linked).
fn who(s: &Store, pubkey: &str) -> Result<(String, Option<String>)> {
    if let Some(a) = account_of(s, pubkey)? {
        if let Some(acc) = s.account(&a)? {
            return Ok((acc.name, Some(acc.handle)));
        }
    }
    let name: Option<String> = s
        .conn()
        .query_row(
            "SELECT name FROM srv_flux_people WHERE pubkey = ?1",
            [pubkey],
            |r| r.get(0),
        )
        .optional()?
        .filter(|n: &String| !n.is_empty());
    Ok((name.unwrap_or_else(|| short(pubkey)), None))
}

/// Text from Buzz: mentions as @handles (or names), files as links, then
/// through the secret firewall.
fn inbound_text(s: &Store, ev: &Event) -> Result<String> {
    let mut t = ev.content.clone();
    let mut out = String::new();
    let mut last = 0;
    for c in NPUB.captures_iter(&ev.content) {
        let m = c.get(0).expect("whole match");
        out.push_str(&ev.content[last..m.start()]);
        let pk = bech32::decode_hex("npub", &c[1]).unwrap_or_default();
        let (name, handle) = who(s, &pk)?;
        match handle {
            Some(h) => out.push_str(&format!("@{h}")),
            None => out.push_str(&format!("**@{name}**")),
        }
        last = m.end();
    }
    if last > 0 {
        out.push_str(&ev.content[last..]);
        t = out;
    }
    for tag in ev.tags_named("imeta") {
        let mut url = None;
        let mut name = None;
        for part in tag.iter().skip(1) {
            if let Some(u) = part.strip_prefix("url ") {
                url = Some(u.trim().to_string());
            } else if let Some(n) = part.strip_prefix("name ").or(part.strip_prefix("alt ")) {
                name = Some(n.trim().to_string());
            }
        }
        if let Some(u) = url.filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
            if !t.contains(&u) {
                let n = name.unwrap_or_else(|| u.rsplit('/').next().unwrap_or("file").to_string());
                t.push_str(&format!("\n\n📎 [{}]({u})", n.replace(['[', ']'], "")));
            }
        }
    }
    let t = if t.trim().is_empty() {
        "(no text)".to_string()
    } else {
        t
    };
    Ok(match crate::guard::policy(s).mode {
        Mode::Redact | Mode::Block => firewall::redact(&t).0,
        Mode::Off | Mode::Warn => t,
    })
}

/// The source card on everything that came from Buzz.
fn card_of(s: &Store, l: &Link, url: &str, ev: &Event) -> Result<Card> {
    let (name, handle) = who(s, &ev.pubkey)?;
    let from = match &handle {
        Some(h) => format!("{name} (@{h})"),
        None => format!("{name} ({})", short(&ev.pubkey)),
    };
    let f = |l: &str, v: String| CardField {
        label: l.into(),
        value: clip(&v, 500),
    };
    Ok(Card {
        kind: "flux_message".into(),
        title: clip(&format!("{name} in {}", l.channel()), 200),
        fields: vec![
            f("Source", "Buzz".into()),
            f("Channel", l.channel()),
            f("From", from),
            f("Event", ev.id.clone()),
            f("Signature", ev.sig.clone()),
            f("Relay", url.into()),
        ],
        actions: vec![],
    })
}

/// The day's post of a stream link, made when first needed.
fn day_post(s: &mut Store, bot: &Bot, l: &Link, at: u64, applied: &mut bool) -> Result<String> {
    let day = (at as i64)
        .checked_mul(1000)
        .and_then(blastfurnace_proto::time::day)
        .unwrap_or_else(|| "1970-01-01".into());
    if let Some(p) = s
        .conn()
        .query_row(
            "SELECT d.post FROM srv_flux_days d JOIN posts p ON p.id = d.post AND p.deleted = 0
             WHERE d.link = ?1 AND d.day = ?2",
            params![l.id, day],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(p);
    }
    let post = new_id("p");
    let card = Card {
        kind: "flux_stream".into(),
        title: clip(&format!("{} · {day}", l.channel()), 200),
        fields: vec![
            CardField {
                label: "Source".into(),
                value: "Buzz".into(),
            },
            CardField {
                label: "Channel".into(),
                value: clip(&l.channel(), 200),
            },
            CardField {
                label: "Day".into(),
                value: day.clone(),
            },
        ],
        actions: vec![],
    };
    ctx(s, bot, &l.id, &l.space).apply(Op::PostCreate {
        post: post.clone(),
        title: clip(&format!("{} · {day}", l.channel()), 290),
        body: format!(
            "Messages in {} on Buzz, {day} (UTC). Branch any of them into a post of its own.",
            l.channel()
        ),
        post_type: PostType::Discussion,
        no_bump: false,
        card: Some(card),
    })?;
    s.conn().execute(
        "INSERT OR REPLACE INTO srv_flux_days(link, day, post) VALUES (?1, ?2, ?3)",
        params![l.id, day, post],
    )?;
    *applied = true;
    Ok(post)
}

/// A message: a post, or a comment in its thread. A reply whose parent
/// hasn't been seen waits (parked) while the parent is fetched.
fn message(
    s: &mut Store,
    bot: &Bot,
    url: &str,
    l: &Link,
    ev: &Event,
    wants: &mut Vec<Want>,
    applied: &mut bool,
) -> Result<Filed> {
    if item(s, &ev.id)?.is_some() {
        return Ok(Filed::Nothing);
    }
    let known: bool = s
        .conn()
        .query_row(
            "SELECT 1 FROM srv_flux_people WHERE pubkey = ?1",
            [&ev.pubkey],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !known && account_of(s, &ev.pubkey)?.is_none() {
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_flux_people(pubkey, fetched_at) VALUES (?1, ?2)",
            params![ev.pubkey, now_ms()],
        )?;
        wants.push(Want::Profile(ev.pubkey.clone()));
    }
    let th = thread_of(ev);
    let root_kind = matches!(ev.kind, kind::BUZZ_FORUM_POST | kind::THREAD);
    let text = inbound_text(s, ev)?;
    let card = card_of(s, l, url, ev)?;
    if root_kind || !th.is_reply() {
        if l.mode == "stream" && !root_kind {
            let post = day_post(s, bot, l, ev.created_at, applied)?;
            let cid = new_id("c");
            ctx(s, bot, &l.id, &l.space).apply(Op::CommentCreate {
                comment: cid.clone(),
                post: post.clone(),
                parent: None,
                body: clip(&text, 60_000),
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: Some(card),
            })?;
            record(s, ev, &l.id, "in", Some(&post), Some(&cid), None, None)?;
        } else {
            let mut title = ev
                .tag("title")
                .or(ev.tag("subject"))
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| crate::slack::text::title_of(&text));
            if title.is_empty() {
                title = card.title.clone();
            }
            let post = new_id("p");
            ctx(s, bot, &l.id, &l.space).apply(Op::PostCreate {
                post: post.clone(),
                title: clip(&title, 290),
                body: clip(&text, 60_000),
                post_type: PostType::Discussion,
                no_bump: false,
                card: Some(card),
            })?;
            record(s, ev, &l.id, "in", Some(&post), None, None, None)?;
        }
        *applied = true;
        return Ok(Filed::Item);
    }
    let target = th
        .parent
        .clone()
        .or(th.root.clone())
        .context("a reply to nothing")?;
    let Some(it) = item(s, &target)?.filter(|i| !i.deleted && i.post.is_some()) else {
        s.conn().execute(
            "INSERT OR REPLACE INTO srv_flux_parked(event, relay, waits_for, raw, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ev.id, url, target, ev.to_json(), now_ms()],
        )?;
        wants.push(Want::Fetch(target));
        return Ok(Filed::Parked);
    };
    let post = it.post.clone().expect("checked");
    let cid = new_id("c");
    ctx(s, bot, &l.id, &l.space).apply(Op::CommentCreate {
        comment: cid.clone(),
        post: post.clone(),
        parent: it.comment.clone(),
        body: clip(&text, 60_000),
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: Some(card),
    })?;
    record(s, ev, &l.id, "in", Some(&post), Some(&cid), None, None)?;
    *applied = true;
    Ok(Filed::Item)
}

/// An edit by the author (Buzz kind 40003).
fn edit(s: &mut Store, bot: &Bot, l: &Link, ev: &Event, applied: &mut bool) -> Result<()> {
    let Some(t) = ev.values("e").next() else {
        return Ok(());
    };
    let Some(it) = item(s, t)?.filter(|i| i.dir == "in" && !i.deleted && i.pubkey == ev.pubkey)
    else {
        return Ok(());
    };
    let text = clip(&inbound_text(s, ev)?, 60_000);
    let had_title = it.kind == kind::BUZZ_FORUM_POST || it.kind == kind::THREAD;
    let mut cx = ctx(s, bot, &l.id, &l.space);
    match (&it.post, &it.comment) {
        (Some(p), None) => {
            let title = (!had_title)
                .then(|| crate::slack::text::title_of(&text))
                .or_else(|| ev.tag("title").map(str::to_string))
                .filter(|t| !t.is_empty())
                .map(|t| clip(&t, 290));
            cx.apply(Op::PostEdit {
                post: p.clone(),
                title,
                body: Some(text),
                card: None,
            })?;
        }
        (_, Some(c)) => cx.apply(Op::CommentEdit {
            comment: c.clone(),
            body: text,
        })?,
        _ => return Ok(()),
    }
    record(
        s,
        ev,
        &it.link,
        "in",
        it.post.as_deref(),
        it.comment.as_deref(),
        Some(t),
        None,
    )?;
    *applied = true;
    Ok(())
}

/// May this key delete others' events in the group? The relay's own key
/// and the group's admins (NIP-29 kind 39001) may.
fn group_admin(s: &Store, url: &str, grp: &str, pubkey: &str) -> Result<bool> {
    let row: Option<(Option<String>, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT r.self_pubkey, g.admins FROM srv_flux_relays r LEFT JOIN srv_flux_groups g ON g.relay = r.url AND g.grp = ?2 WHERE r.url = ?1",
            params![url, grp],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((me, admins)) = row else {
        return Ok(false);
    };
    let admins: Vec<String> = admins
        .and_then(|a| serde_json::from_str(&a).ok())
        .unwrap_or_default();
    Ok(me.as_deref() == Some(pubkey) || admins.iter().any(|a| a == pubkey))
}

/// A deletion: kind 5 by the author (NIP-09), or 9005 by a channel admin
/// or the relay (NIP-29). A bridged post or comment is deleted (its words
/// are redacted); a mirrored reaction is taken back; our own message
/// deleted by an admin gets a note.
fn deletion(s: &mut Store, bot: &Bot, url: &str, ev: &Event, applied: &mut bool) -> Result<()> {
    let targets: Vec<String> = ev.values("e").map(str::to_ascii_lowercase).collect();
    for t in targets {
        let Some(it) = item(s, &t)?.filter(|i| !i.deleted) else {
            continue;
        };
        let Ok(l) = link_by_id(s, &it.link) else {
            continue;
        };
        let ok = it.pubkey == ev.pubkey
            || (ev.kind == kind::GROUP_DELETE_EVENT
                && ev.tag("h") == Some(l.grp.as_str())
                && group_admin(s, url, &l.grp, &ev.pubkey)?);
        if !ok {
            continue;
        }
        s.conn().execute(
            "UPDATE srv_flux_items SET deleted = 1 WHERE event = ?1",
            [&t],
        )?;
        if it.kind == kind::REACTION {
            if let (Some(target), Some(emoji)) = (&it.target, &it.emoji) {
                mirror_reaction(s, bot, &l, target, emoji, false, applied)?;
            }
            continue;
        }
        if matches!(
            it.kind,
            kind::BUZZ_EDIT | kind::DELETION | kind::GROUP_DELETE_EVENT
        ) {
            continue;
        }
        let mut cx = ctx(s, bot, &l.id, &l.space);
        match (it.dir.as_str(), &it.post, &it.comment) {
            ("in", _, Some(c)) => cx.apply(Op::Delete { target: c.clone() })?,
            ("in", Some(p), None) => cx.apply(Op::Delete { target: p.clone() })?,
            ("out", Some(p), _) => {
                cx.note(p, "Its copy in Buzz was deleted by a channel admin.".into())?
            }
            _ => continue,
        }
        *applied = true;
    }
    Ok(())
}

/// @furnace reacts while anyone in Buzz has that reaction.
fn mirror_reaction(
    s: &mut Store,
    bot: &Bot,
    l: &Link,
    target_event: &str,
    emoji: &str,
    on: bool,
    applied: &mut bool,
) -> Result<()> {
    let Some(it) = item(s, target_event)? else {
        return Ok(());
    };
    let Some(target) = it.comment.clone().or(it.post.clone()) else {
        return Ok(());
    };
    let left: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_flux_items WHERE kind = 7 AND dir = 'in' AND deleted = 0 AND target = ?1 AND emoji = ?2",
        params![target_event, emoji],
        |r| r.get(0),
    )?;
    if (on && left == 1) || (!on && left == 0) {
        ctx(s, bot, &l.id, &l.space).apply(Op::React {
            target,
            emoji: emoji.to_string(),
            on,
        })?;
        *applied = true;
    }
    Ok(())
}

/// NIP-25: `+` (or empty) is a like, `-` a dislike, anything else the emoji.
fn emoji_in(content: &str) -> String {
    match content.trim() {
        "" | "+" => "👍".into(),
        "-" => "👎".into(),
        c => clip(c, 32),
    }
}

fn emoji_out(e: &str) -> String {
    match e {
        "👍" => "+".into(),
        "👎" => "-".into(),
        e => e.into(),
    }
}

fn reaction(s: &mut Store, bot: &Bot, ev: &Event, applied: &mut bool) -> Result<Filed> {
    // NIP-25: the target is the last e tag.
    let Some(t) = ev.values("e").last().map(str::to_ascii_lowercase) else {
        return Ok(Filed::Nothing);
    };
    let Some(it) = item(s, &t)?.filter(|i| !i.deleted && i.kind != kind::REACTION) else {
        return Ok(Filed::Nothing);
    };
    let Ok(l) = link_by_id(s, &it.link) else {
        return Ok(Filed::Nothing);
    };
    let emoji = emoji_in(&ev.content);
    record(
        s,
        ev,
        &l.id,
        "in",
        it.post.as_deref(),
        it.comment.as_deref(),
        Some(&t),
        Some(&emoji),
    )?;
    mirror_reaction(s, bot, &l, &t, &emoji, true, applied)?;
    Ok(Filed::Nothing)
}

/// An answer to an approval request. It is recorded as classical-signed;
/// it counts only from a linked member, and never for an action the
/// space keeps for native (ML-DSA) approvals.
fn approval(s: &mut Store, bot: &Bot, url: &str, ev: &Event, applied: &mut bool) -> Result<()> {
    let Some((req_ev, approve)) = flux::read_approval(ev) else {
        return Ok(());
    };
    let row: Option<(String, String, String, String, String, bool)> = s
        .conn()
        .query_row(
            "SELECT id, space, post, link, action, native FROM srv_flux_requests WHERE event = ?1",
            [&req_ev],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((req, space, post, link, action, _asked_native)) = row else {
        return Ok(());
    };
    let account = account_of(s, &ev.pubkey)?;
    // The policy now, not when asked: tightening it takes effect at once.
    let native = super::policy(s, &space)?.needs_native(&action);
    let (counts, reason) = match &account {
        None => (
            false,
            "not a linked identity (link with flux_identity_start)".to_string(),
        ),
        Some(a) if s.role(&space, a)?.is_none() => (false, "not a member of the space".into()),
        Some(_) if native => (
            false,
            format!(
                "{action} needs an approval in Blastfurnace (ML-DSA); Buzz approvals are {}",
                super::CLASSICAL
            ),
        ),
        Some(_) => (true, String::new()),
    };
    s.conn().execute(
        "INSERT OR IGNORE INTO srv_flux_approvals(event, request, pubkey, account, approve, assurance, counts, reason, sig, raw, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![ev.id, req, ev.pubkey, account, approve, super::CLASSICAL, counts, reason, ev.sig, ev.to_json(), now_ms()],
    )?;
    let Ok(l) = link_by_id(s, &link) else {
        return Ok(());
    };
    let (name, handle) = who(s, &ev.pubkey)?;
    let from = match handle {
        Some(h) => format!("{name} (@{h})"),
        None => format!("{name} ({})", short(&ev.pubkey)),
    };
    let decision = if approve { "Approve" } else { "Reject" };
    let f = |l: &str, v: String| CardField {
        label: l.into(),
        value: clip(&v, 500),
    };
    let card = Card {
        kind: "flux_approval".into(),
        title: clip(&format!("{name}: {decision} {action} (from Buzz)"), 200),
        fields: vec![
            f("Source", "Buzz".into()),
            f("From", from),
            f("Decision", decision.into()),
            f("Action", action.clone()),
            f(
                "Assurance",
                format!("{} (BIP-340 Schnorr)", super::CLASSICAL),
            ),
            f(
                "Counts",
                if counts {
                    "Yes".into()
                } else {
                    format!("No: {reason}")
                },
            ),
            f("Event", ev.id.clone()),
            f("Signature", ev.sig.clone()),
            f("Relay", url.into()),
        ],
        actions: vec![],
    };
    ctx(s, bot, &l.id, &space).apply(Op::CommentCreate {
        comment: new_id("c"),
        post,
        parent: None,
        body: format!(
            "{name} answered **{}** to the {action} approval from Buzz ({}){}.",
            decision.to_lowercase(),
            super::CLASSICAL,
            if counts { "" } else { "; it doesn't count" }
        ),
        comment_kind: CommentKind::System,
        anchor: None,
        card: Some(card),
    })?;
    *applied = true;
    Ok(())
}

// MARK: outbound

fn name_of(s: &Store, account: &str) -> Result<String> {
    Ok(s.account(account)?
        .map(|a| a.name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Blastfurnace".into()))
}

/// Markdown going to Buzz: through the outbound firewall, @handles of
/// linked people as `nostr:npub…` (and `p` tags).
fn out_text(s: &Store, md: &str) -> Result<(String, Vec<String>)> {
    let md = crate::guard::outbound(s, md);
    let mut ps = vec![];
    let mut out = String::new();
    let mut last = 0;
    for c in HANDLE.captures_iter(&md) {
        let h = c.get(2).expect("handle");
        let acct: Option<String> = s
            .conn()
            .query_row(
                "SELECT id FROM accounts WHERE handle = ?1",
                [h.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(pk) = acct.map(|a| pubkey_of(s, &a)).transpose()?.flatten() {
            out.push_str(&md[last..h.start() - 1]);
            out.push_str(&format!("nostr:{}", bech32::npub(&pk)));
            last = h.end();
            if !ps.contains(&pk) {
                ps.push(pk);
            }
        }
    }
    out.push_str(&md[last..]);
    Ok((clip(&out, 60_000), ps))
}

fn base(l: &Link, kind: u32, content: String, ps: &[String]) -> Unsigned {
    let mut u = Unsigned::new(kind, content, blastfurnace_flux::now_secs()).tag(&["h", &l.grp]);
    for p in ps {
        u = u.tag(&["p", p]);
    }
    u
}

fn queue(s: &Store, l: &Link, ev: &Event) -> Result<()> {
    for r in &l.relays {
        relay::enqueue(s, r, ev, Some(&l.id))?;
    }
    Ok(())
}

/// The text of a post as sent: title, body, and who wrote it.
fn post_text(title: &str, body: &str, name: &str) -> String {
    if body.trim().is_empty() {
        format!("**{title}**\n\n— {name}")
    } else {
        format!("**{title}**\n\n{body}\n\n— {name}")
    }
}

fn send_post(s: &Store, space: &str, post: &str) -> Result<Option<Item>> {
    if let Some(it) = item_for(s, post, None)? {
        return Ok(Some(it));
    }
    let is_day: bool = s
        .conn()
        .query_row(
            "SELECT 1 FROM srv_flux_days WHERE post = ?1",
            [post],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if is_day {
        return Ok(None);
    }
    let Some(l) = home_link(s, space)? else {
        return Ok(None);
    };
    let row: Option<(String, String, String, bool)> = s
        .conn()
        .query_row(
            "SELECT title, body, author, deleted FROM posts WHERE id = ?1",
            [post],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((title, body, author, false)) = row else {
        return Ok(None);
    };
    let (text, ps) = out_text(s, &post_text(&title, &body, &name_of(s, &author)?))?;
    let k = if l.mode == "forum" {
        kind::BUZZ_FORUM_POST
    } else {
        kind::CHAT
    };
    let company = crate::dht::company_id(s)?;
    let ev = base(&l, k, text, &ps)
        .tag(&["title", &clip(&title, 290)])
        .tag(&["blastfurnace", &company, post, &author])
        .sign(&keys(s)?);
    queue(s, &l, &ev)?;
    record(s, &ev, &l.id, "out", Some(post), None, None, None)?;
    item(s, &ev.id)
}

fn send_comment(
    s: &Store,
    space: &str,
    post: &str,
    comment: &str,
    parent: Option<&str>,
) -> Result<()> {
    if item_for(s, post, Some(comment))?.is_some() {
        return Ok(());
    }
    let Some(l) = link_of_post(s, post)? else {
        return Ok(());
    };
    let root = send_post(s, space, post)?;
    let par = match parent {
        Some(p) => item_for(s, post, Some(p))?,
        None => None,
    };
    let row: Option<(String, String, bool)> = s
        .conn()
        .query_row(
            "SELECT body, author, deleted FROM comments WHERE id = ?1",
            [comment],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((body, author, false)) = row else {
        return Ok(());
    };
    let (text, mut ps) = out_text(s, &format!("**{}:** {body}", name_of(s, &author)?))?;
    let me = my_pubkeys(s)?;
    for it in [&par, &root].into_iter().flatten() {
        if !me.contains(&it.pubkey) && !ps.contains(&it.pubkey) {
            ps.push(it.pubkey.clone());
        }
    }
    let k = match (&root, l.mode.as_str()) {
        (Some(_), "forum") => kind::BUZZ_FORUM_COMMENT,
        _ => kind::CHAT,
    };
    let mut u = base(&l, k, text, &ps);
    let thread = match (&root, &par) {
        (Some(r), Some(p)) => Some((r.event.clone(), p.event.clone())),
        (Some(r), None) => Some((r.event.clone(), r.event.clone())),
        (None, Some(p)) => Some((p.event.clone(), p.event.clone())),
        (None, None) => None,
    };
    if let Some((r, p)) = thread {
        u.tags.splice(1..1, reply_tags(&r, &p));
    }
    let company = crate::dht::company_id(s)?;
    let ev = u
        .tag(&["blastfurnace", &company, comment, &author])
        .sign(&keys(s)?);
    queue(s, &l, &ev)?;
    record(s, &ev, &l.id, "out", Some(post), Some(comment), None, None)?;
    Ok(())
}

/// Our own event for a post or comment.
fn ours(s: &Store, target: &str) -> Result<Option<Item>> {
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT {ITEM_COLS} FROM srv_flux_items WHERE dir = 'out' AND deleted = 0 AND kind NOT IN (5, 7, 40003)
                 AND (comment = ?1 OR (post = ?1 AND comment IS NULL)) LIMIT 1"
            ),
            [target],
            item_of_row,
        )
        .optional()?)
}

fn send_edit(s: &Store, target: &str, is_post: bool) -> Result<()> {
    let Some(it) = ours(s, target)? else {
        return Ok(());
    };
    let Ok(l) = link_by_id(s, &it.link) else {
        return Ok(());
    };
    let Some(k) = signer(s, &it.pubkey)? else {
        return Ok(());
    };
    let md = if is_post {
        let (title, body, author): (String, String, String) = s.conn().query_row(
            "SELECT title, body, author FROM posts WHERE id = ?1 AND deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        post_text(&title, &body, &name_of(s, &author)?)
    } else {
        let (body, author): (String, String) = s.conn().query_row(
            "SELECT body, author FROM comments WHERE id = ?1 AND deleted = 0",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        format!("**{}:** {body}", name_of(s, &author)?)
    };
    let (text, ps) = out_text(s, &md)?;
    let ev = base(&l, kind::BUZZ_EDIT, text, &ps)
        .tag(&["e", &it.event])
        .sign(&k);
    queue(s, &l, &ev)
}

fn send_delete(s: &Store, target: &str) -> Result<()> {
    let Some(it) = ours(s, target)? else {
        return Ok(());
    };
    let Ok(l) = link_by_id(s, &it.link) else {
        return Ok(());
    };
    let Some(k) = signer(s, &it.pubkey)? else {
        return Ok(());
    };
    s.conn().execute(
        "UPDATE srv_flux_items SET deleted = 1 WHERE event = ?1",
        [&it.event],
    )?;
    let ev = Unsigned::new(kind::DELETION, "", blastfurnace_flux::now_secs())
        .tag(&["e", &it.event])
        .tag(&["k", &it.kind.to_string()])
        .tag(&["h", &l.grp])
        .sign(&k);
    queue(s, &l, &ev)
}

/// A reaction in Blastfurnace: the furnace reacts while anyone here has
/// that reaction, and takes it back (kind 5) when nobody does.
fn send_react(s: &Store, bot: &str, target: &str, emoji: &str, on: bool) -> Result<()> {
    let it: Option<Item> = s
        .conn()
        .query_row(
            &format!(
                "SELECT {ITEM_COLS} FROM srv_flux_items WHERE deleted = 0 AND kind NOT IN (5, 7, 40003)
                 AND (comment = ?1 OR (post = ?1 AND comment IS NULL)) LIMIT 1"
            ),
            [target],
            item_of_row,
        )
        .optional()?;
    let Some(it) = it else {
        return Ok(());
    };
    let Ok(l) = link_by_id(s, &it.link) else {
        return Ok(());
    };
    let people: i64 = s.conn().query_row(
        "SELECT count(*) FROM reactions WHERE target = ?1 AND emoji = ?2 AND account != ?3",
        params![target, emoji, bot],
        |r| r.get(0),
    )?;
    let mine: Option<String> = s
        .conn()
        .query_row(
            "SELECT event FROM srv_flux_items WHERE dir = 'out' AND kind = 7 AND deleted = 0 AND target = ?1 AND emoji = ?2",
            params![it.event, emoji],
            |r| r.get(0),
        )
        .optional()?;
    let k = keys(s)?;
    if on && people >= 1 && mine.is_none() {
        let ev = Unsigned::new(
            kind::REACTION,
            emoji_out(emoji),
            blastfurnace_flux::now_secs(),
        )
        .tag(&["e", &it.event])
        .tag(&["p", &it.pubkey])
        .tag(&["k", &it.kind.to_string()])
        .tag(&["h", &l.grp])
        .sign(&k);
        queue(s, &l, &ev)?;
        record(
            s,
            &ev,
            &l.id,
            "out",
            it.post.as_deref(),
            it.comment.as_deref(),
            Some(&it.event),
            Some(emoji),
        )?;
    } else if !on && people == 0 {
        if let Some(m) = mine {
            s.conn().execute(
                "UPDATE srv_flux_items SET deleted = 1 WHERE event = ?1",
                [&m],
            )?;
            let ev = Unsigned::new(kind::DELETION, "", blastfurnace_flux::now_secs())
                .tag(&["e", &m])
                .tag(&["k", "7"])
                .tag(&["h", &l.grp])
                .sign(&k);
            queue(s, &l, &ev)?;
        }
    }
    Ok(())
}

fn send_op(s: &Store, bot: &str, space: &str, op: &Op) -> Result<()> {
    match op {
        Op::PostCreate { post, .. } => send_post(s, space, post).map(|_| ()),
        Op::CommentCreate {
            comment,
            post,
            parent,
            comment_kind,
            ..
        } if !matches!(comment_kind, CommentKind::System | CommentKind::Moved) => {
            send_comment(s, space, post, comment, parent.as_deref())
        }
        Op::PostEdit {
            post, title, body, ..
        } if title.is_some() || body.is_some() => send_edit(s, post, true),
        Op::CommentEdit { comment, .. } => send_edit(s, comment, false),
        Op::Delete { target } => send_delete(s, target),
        Op::React { target, emoji, on } => send_react(s, bot, target, emoji, *on),
        _ => Ok(()),
    }
}

/// Sends what people wrote in linked spaces since `from`; answers how far
/// it got.
fn outbound(srv: &Shared, from: i64) -> Result<(i64, bool)> {
    let bot = srv.bot.account.clone();
    srv.with_store(|s| {
        let last = s.last_seq()?;
        let mut q = s.conn().prepare(
            "SELECT seq, space, author, json FROM events
             WHERE seq > ?1 AND seq <= ?2 AND space IN (SELECT space FROM srv_flux_links WHERE state != 'removed')
             ORDER BY seq LIMIT 200",
        )?;
        let rows: Vec<(i64, String, String, String)> = q
            .query_map(params![from, last], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        drop(q);
        let upto = if rows.len() == 200 {
            rows.last().map(|r| r.0).unwrap_or(last)
        } else {
            last
        };
        let mut sent = false;
        for (seq, space, author, j) in rows {
            if author == bot {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&j) else {
                continue;
            };
            let Ok(op) = serde_json::from_value::<Op>(v["event"]["op"].clone()) else {
                continue;
            };
            match send_op(s, &bot, &space, &op) {
                Ok(()) => sent = true,
                Err(e) => crate::report!("flux: event {seq} didn't reach Buzz: {e:#}"),
            }
        }
        Ok((upto, sent))
    })
}

pub(crate) fn spawn_outbound(srv: Shared) {
    tokio::spawn(async move {
        let mut seq = srv.stir.subscribe();
        let start = srv.with_store(|s| s.last_seq()).unwrap_or(0);
        let mut from = srv
            .with_store(|s| {
                Ok(s.meta_get("flux_seq")?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(start))
            })
            .unwrap_or(start);
        loop {
            match outbound(&srv, from) {
                Ok((upto, sent)) => {
                    if sent {
                        relay::sync(&srv);
                    }
                    if upto != from {
                        from = upto;
                        let _ = srv.with_store(|s| s.meta_set("flux_seq", &from.to_string()));
                        continue;
                    }
                }
                Err(e) => crate::report!("flux: {e:#}"),
            }
            tokio::select! {
                _ = seq.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}
