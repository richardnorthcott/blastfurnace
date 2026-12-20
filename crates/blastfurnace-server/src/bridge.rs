// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the chat bridges (Slack, Microsoft Teams) share: filing a message
//! from outside as a post or comment signed by @furnace, following its
//! edits, deletes and reactions, remembering which message is which, and
//! the one-time codes people link their identity with.
//!
//! A message's place is a row in `srv_forge_links`: `hook` is the
//! connection, `kind` one of `<prefix>_post`, `<prefix>_comment` (from
//! outside), `<prefix>_post_out`, `<prefix>_comment_out` (ours), `key` the
//! message as the bridge names it, `post` its post and `sha` its comment.

use crate::db;
use crate::forge::{clip, Ctx};
use crate::slack::text::title_of;
use anyhow::Result;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, Card, CardField, CommentKind, Op, PostType};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

/// A platform a bridge brings messages from.
pub(crate) struct Source {
    /// In kinds, card kinds and table names.
    pub prefix: &'static str,
    /// For people.
    pub name: &'static str,
}

impl Source {
    pub fn kind(&self, what: &str) -> String {
        format!("{}_{what}", self.prefix)
    }

    fn deleted(&self) -> String {
        format!("_Deleted in {}._", self.name)
    }
}

/// A message already filed: (what it is without the prefix, post, comment).
pub(crate) type Found = (String, String, Option<String>);

#[derive(Debug, PartialEq, Eq)]
pub enum Made {
    Nothing,
    Post,
    Comment,
}

pub(crate) fn ctx<'a>(
    s: &'a mut Store,
    bot: &'a db::Bot,
    conn: &'a str,
    space: &'a str,
) -> Ctx<'a> {
    Ctx {
        store: s,
        bot,
        hook: conn,
        space,
        applied: vec![],
        woke: 0,
    }
}

/// The source badge on a post or comment from outside.
pub(crate) fn card(
    src: &Source,
    from: &str,
    handle: Option<&str>,
    channel: &str,
    extra: &[(&str, &str)],
    link: &str,
) -> Card {
    let field = |label: &str, value: &str, max: usize| CardField {
        label: label.into(),
        value: clip(value, max),
    };
    let who = match handle {
        Some(h) => format!("{from} (@{h})"),
        None => from.to_string(),
    };
    let mut fields = vec![field("Source", src.name, 120)];
    for (l, v) in extra.iter().filter(|(_, v)| !v.is_empty()) {
        fields.push(field(l, v, 120));
    }
    fields.push(field("Channel", &format!("#{channel}"), 120));
    fields.push(field("From", &who, 200));
    if !link.is_empty() {
        fields.push(field("Link", link, 500));
    }
    Card {
        kind: src.kind("message"),
        title: clip(&format!("{from} in #{channel}"), 200),
        fields,
        actions: vec![],
    }
}

pub(crate) fn find(s: &Store, src: &Source, conn: &str, key: &str) -> Result<Option<Found>> {
    let row: Option<Found> = s
        .conn()
        .query_row(
            "SELECT l.kind, l.post, l.sha FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
             WHERE l.hook = ?1 AND l.key = ?2 AND l.kind IN (?3, ?4, ?5, ?6)",
            params![
                conn,
                key,
                src.kind("post"),
                src.kind("post_out"),
                src.kind("comment"),
                src.kind("comment_out")
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.map(|(k, p, c)| (k[src.prefix.len() + 1..].to_string(), p, c)))
}

fn body(text: &str) -> String {
    if text.trim().is_empty() {
        "(no text)".to_string()
    } else {
        clip(text, 60_000)
    }
}

/// Files a message: a post (titled `title`, else by its first line), or a
/// comment on `root`.
pub(crate) fn file(
    cx: &mut Ctx,
    src: &Source,
    key: &str,
    card: Card,
    title: &str,
    text: &str,
    root: Option<&str>,
) -> Result<Made> {
    let Some(post) = root else {
        let mut t = title_of(if title.trim().is_empty() { text } else { title });
        if t.is_empty() {
            t = card.title.clone();
        }
        cx.create(
            &src.kind("post"),
            key,
            PostType::Discussion,
            t,
            body(text),
            None,
            Some(card),
        )?;
        return Ok(Made::Post);
    };
    let cid = new_id("c");
    cx.apply(Op::CommentCreate {
        comment: cid.clone(),
        post: post.to_string(),
        parent: None,
        body: body(text),
        comment_kind: CommentKind::Comment,
        anchor: None,
        card: Some(card),
    })?;
    cx.set_link(&src.kind("comment"), key, post, Some(&cid))?;
    Ok(Made::Comment)
}

fn card_on(s: &Store, post: &str) -> Result<Option<Card>> {
    let raw: Option<String> = s
        .conn()
        .query_row("SELECT card FROM posts WHERE id = ?1", [post], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()))
}

/// An edit outside: the post or comment it became follows. One that was
/// marked deleted loses the mark.
pub(crate) fn edit(
    cx: &mut Ctx,
    src: &Source,
    found: Found,
    title: &str,
    text: &str,
) -> Result<bool> {
    match found {
        (kind, post, _) if kind == "post" => {
            let t = title_of(if title.trim().is_empty() { text } else { title });
            let mark = format!("Deleted in {}", src.name);
            let card = card_on(cx.store, &post)?
                .filter(|c| {
                    c.fields
                        .iter()
                        .any(|f| f.label == "State" && f.value == mark)
                })
                .map(|mut c| {
                    c.fields.retain(|f| f.label != "State");
                    c
                });
            cx.apply(Op::PostEdit {
                post,
                title: (!t.is_empty()).then(|| clip(&t, 290)),
                body: Some(body(text)),
                card,
            })?;
        }
        (kind, _, Some(comment)) if kind == "comment" => cx.apply(Op::CommentEdit {
            comment,
            body: body(text),
        })?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// A delete outside: the post or comment is marked deleted there.
pub(crate) fn delete(cx: &mut Ctx, src: &Source, found: Found) -> Result<bool> {
    match found {
        (kind, post, _) if kind == "post" => {
            let card = card_on(cx.store, &post)?.map(|mut c| {
                c.fields.retain(|f| f.label != "State");
                c.fields.insert(
                    0,
                    CardField {
                        label: "State".into(),
                        value: format!("Deleted in {}", src.name),
                    },
                );
                c
            });
            cx.apply(Op::PostEdit {
                post,
                title: None,
                body: Some(src.deleted()),
                card,
            })?;
        }
        (kind, _, Some(comment)) if kind == "comment" => cx.apply(Op::CommentEdit {
            comment,
            body: src.deleted(),
        })?,
        (kind, post, _) if kind == "post_out" => {
            cx.note(&post, format!("Its copy in {} was deleted.", src.name))?
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// A reaction outside, mirrored by @furnace while anyone there has it.
pub(crate) fn react(
    cx: &mut Ctx,
    src: &Source,
    found: Found,
    user: &str,
    emoji: &str,
    on: bool,
) -> Result<bool> {
    let target = found.2.unwrap_or(found.1);
    let table = format!("srv_{}_reactions", src.prefix);
    let c = cx.store.conn();
    let changed = if on {
        c.execute(
            &format!("INSERT OR IGNORE INTO {table}(target, emoji, user) VALUES (?1, ?2, ?3)"),
            params![target, emoji, user],
        )?
    } else {
        c.execute(
            &format!("DELETE FROM {table} WHERE target = ?1 AND emoji = ?2 AND user = ?3"),
            params![target, emoji, user],
        )?
    };
    let left: i64 = c.query_row(
        &format!("SELECT count(*) FROM {table} WHERE target = ?1 AND emoji = ?2"),
        params![target, emoji],
        |r| r.get(0),
    )?;
    if changed == 1 && ((on && left == 1) || (!on && left == 0)) {
        cx.apply(Op::React {
            target,
            emoji: emoji.to_string(),
            on,
        })?;
        return Ok(true);
    }
    Ok(false)
}

/// Remembers one of our own messages outside.
pub(crate) fn record(
    s: &Store,
    conn: &str,
    kind: &str,
    key: &str,
    post: &str,
    comment: Option<&str>,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_forge_links(hook, kind, key, post, sha) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(hook, kind, key) DO UPDATE SET post = excluded.post, sha = excluded.sha",
        params![conn, kind, key, post, comment],
    )?;
    Ok(())
}

/// The writer's name, as shown outside.
pub(crate) fn name_of(s: &Store, account: &str) -> Result<String> {
    Ok(s.account(account)?
        .map(|a| a.name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Blastfurnace".into()))
}

/// Who manages a space's bridges: its owners and admins, and server admins.
pub(crate) fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

/// A one-time code, `BF-XXXX-XXXX` (40 random bits).
pub(crate) fn new_code() -> String {
    use rand::RngCore;
    const ALPHA: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let raw: String = b
        .iter()
        .map(|x| ALPHA[*x as usize % ALPHA.len()] as char)
        .collect();
    format!("BF-{}-{}", &raw[..4], &raw[4..])
}

/// How a code is kept: its hash, however it was typed.
pub(crate) fn code_hash(code: &str) -> String {
    let norm: String = code
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    digest(&norm)
}

pub(crate) fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}
