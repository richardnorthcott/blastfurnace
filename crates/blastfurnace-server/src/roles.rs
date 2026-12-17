// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Roles, permissions, moderation, custom emoji and polls on the server
//! (features `roles`, `moderation`, `emoji`, `polls`).
//!
//! [`can`] is the one place the server asks whether someone may do
//! something in a space: the engine's [`Store::can`] (built-in role,
//! overrides, custom roles, timeouts, all from the signed log, so every
//! replica agrees), plus what only this host decides (auto-mod timeouts).
//! Voice, apps and everything else on the server call it with the
//! permission names in [`blastfurnace_proto::perms::PERMS`].

use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::perms::{self, PollResults};
use blastfurnace_proto::{now_ms, FileRef, Op, Signed};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_emoji(
    name TEXT PRIMARY KEY,
    file TEXT NOT NULL,
    sticker INTEGER NOT NULL DEFAULT 0,
    by TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_poll_votes(
    poll TEXT NOT NULL,
    account TEXT NOT NULL,
    choices TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(poll, account)
);
"#;

/// May `account` do `perm` in `space` now? The single permission check on
/// the server; see the module comment.
pub fn can(s: &Store, account: &str, space: &str, perm: &str) -> Result<bool> {
    if !s.can(account, space, perm)? {
        return Ok(false);
    }
    if perms::TIMEOUT_BLOCKS.contains(&perm)
        && crate::automod::timed_out(s, space, account)?.is_some()
    {
        return Ok(false);
    }
    Ok(true)
}

/// The permission an op needs that a timeout takes away, if any.
fn timeout_perm(op: &Op) -> Option<&'static str> {
    Some(match op {
        Op::PostCreate { .. } | Op::Branch { .. } => "post.create",
        Op::CommentCreate { .. } => "comment.create",
        Op::React { on: true, .. } => "react",
        Op::Attach { on: true, .. } => "attach",
        Op::PollVote { .. } => "polls.vote",
        Op::PollSet { closed: false, .. } => "polls.create",
        _ => return None,
    })
}

/// Server-side checks of a member's event before the host orders it:
/// custom emoji in reactions exist here, and auto-mod timeouts hold.
pub fn check_event(s: &Store, ev: &Signed) -> Result<()> {
    let e = &ev.event;
    if let Some(perm) = timeout_perm(&e.op) {
        if perms::TIMEOUT_BLOCKS.contains(&perm) {
            if let Some(until) = crate::automod::timed_out(s, &e.space, &e.author)? {
                bail!("forbidden: auto-mod timed you out in this space until {until}");
            }
        }
    }
    if let Op::React {
        emoji, on: true, ..
    } = &e.op
    {
        if let Some(name) = perms::custom_emoji(emoji) {
            ensure!(
                emoji_exists(s, &e.space, name)?,
                "invalid: there is no custom emoji :{name}: here"
            );
        }
    }
    Ok(())
}

fn emoji_exists(s: &Store, space: &str, name: &str) -> Result<bool> {
    Ok(s.emoji(space)?.iter().any(|e| e.name == name)
        || s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM srv_emoji WHERE name = ?1)",
            [name],
            |r| r.get(0),
        )?)
}

/// Whether `account` may read a custom emoji's image: it is a server-wide
/// emoji (anyone signed in), or one of a space they're in.
pub fn emoji_file_readable(s: &Store, account: &str, file: &str) -> Result<bool> {
    Ok(server_emoji_holds(s, file)? || s.emoji_file_readable(account, file)?)
}

fn server_emoji_holds(s: &Store, file: &str) -> Result<bool> {
    Ok(s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_emoji WHERE json_extract(file, '$.id') = ?1)",
        [file],
        |r| r.get(0),
    )?)
}

/// Whether a custom emoji (a space's or the server's) keeps the file.
pub fn emoji_holds_file(s: &Store, file: &str) -> Result<bool> {
    Ok(server_emoji_holds(s, file)? || s.emoji_holds_file(file)?)
}

fn member_or_404(s: &Store, space: &str, account: &str) -> Result<()> {
    ensure!(s.role(space, account)?.is_some(), "not found");
    Ok(())
}

fn emoji_json(name: &str, file: &FileRef, sticker: bool, scope: &str) -> Value {
    json!({
        "name": name,
        "code": format!(":{name}:"),
        "sticker": sticker,
        "scope": scope,
        "file": file,
        "url": format!("/v1/files/{}", file.id),
    })
}

/// A space's custom emoji and stickers, then the server's, with where to
/// fetch each image.
pub fn emoji_list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    let mut out = vec![];
    if let Some(sp) = space {
        member_or_404(s, sp, account)?;
        for e in s.emoji(sp)? {
            out.push(emoji_json(&e.name, &e.file, e.sticker, "space"));
        }
    }
    let mut st = s
        .conn()
        .prepare("SELECT name, file, sticker FROM srv_emoji ORDER BY name")?;
    let rows: Vec<(String, String, bool)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (name, f, sticker) in rows {
        if let Ok(f) = serde_json::from_str::<FileRef>(&f) {
            out.push(emoji_json(&name, &f, sticker, "server"));
        }
    }
    Ok(json!(out))
}

/// Adds or replaces a server-wide emoji (server admins).
pub fn server_emoji_set(
    s: &Store,
    account: &str,
    name: &str,
    file: &FileRef,
    sticker: bool,
) -> Result<()> {
    ensure!(db::is_admin(s, account)?, "forbidden: server admins only");
    ensure!(
        perms::emoji_name_ok(name),
        "invalid: an emoji name is 2 to 32 of a-z, 0-9 and _"
    );
    perms::check_emoji_file(file, sticker).map_err(|e| anyhow!("invalid: {e}"))?;
    crate::attachments::check_uploaded(s, account, file)?;
    s.conn().execute(
        "INSERT INTO srv_emoji(name, file, sticker, by, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(name) DO UPDATE SET file = excluded.file, sticker = excluded.sticker, by = excluded.by, at = excluded.at",
        params![name, serde_json::to_string(file)?, sticker, account, now_ms()],
    )?;
    db::audit(s, account, "emoji_set", name)?;
    Ok(())
}

pub fn server_emoji_remove(s: &Store, account: &str, name: &str) -> Result<()> {
    ensure!(db::is_admin(s, account)?, "forbidden: server admins only");
    s.conn()
        .execute("DELETE FROM srv_emoji WHERE name = ?1", [name])?;
    db::audit(s, account, "emoji_removed", name)?;
    Ok(())
}

/// Whether `viewer` may see a poll's results now.
fn results_visible(
    s: &Store,
    viewer: &str,
    p: &blastfurnace_engine::PollInfo,
    voted: bool,
) -> Result<bool> {
    let over = p.closed || p.closes_at.is_some_and(|t| now_ms() >= t);
    Ok(p.author == viewer
        || can(s, viewer, &p.space, "manage.posts")?
        || match p.results {
            PollResults::Always => true,
            PollResults::AfterVote => voted || over,
            PollResults::AfterClose => over,
        })
}

/// A poll and, when the viewer may see them, its results. An anonymous
/// poll's tally is the host's; no answer ever says who voted for what.
pub fn poll_results(s: &Store, viewer: &str, poll: &str) -> Result<Value> {
    let mut p = s.poll(viewer, poll)?.context("not found")?;
    if p.anonymous {
        let mut tally = vec![0i64; p.options.len()];
        let mut voters = 0;
        let mut mine = vec![];
        let mut st = s
            .conn()
            .prepare("SELECT account, choices FROM srv_poll_votes WHERE poll = ?1")?;
        let rows: Vec<(String, String)> = st
            .query_map([poll], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (who, ch) in rows {
            let ch: Vec<u8> = serde_json::from_str(&ch).unwrap_or_default();
            voters += 1;
            for c in &ch {
                if let Some(t) = tally.get_mut(*c as usize) {
                    *t += 1;
                }
            }
            if who == viewer {
                mine = ch;
            }
        }
        p.tally = tally;
        p.voters = voters;
        p.mine = mine;
    }
    let show = results_visible(s, viewer, &p, !p.mine.is_empty())?;
    let mut v = serde_json::to_value(&p)?;
    v["open"] = json!(!p.closed && p.closes_at.is_none_or(|t| now_ms() < t));
    if !show {
        v["tally"] = Value::Null;
        v["voters"] = Value::Null;
        v["hidden"] = json!(true);
    }
    Ok(v)
}

/// A vote in an anonymous poll: kept by the host, never in the log.
pub fn anonymous_vote(s: &Store, account: &str, poll: &str, choices: &[u8]) -> Result<Value> {
    let p = s.poll(account, poll)?.context("not found")?;
    ensure!(
        p.anonymous,
        "invalid: this poll isn't anonymous; sign a poll_vote"
    );
    ensure!(
        can(s, account, &p.space, "polls.vote")?,
        "forbidden: you can't vote in this space"
    );
    ensure!(
        !p.closed && p.closes_at.is_none_or(|t| now_ms() < t),
        "closed: that poll has closed"
    );
    let mut seen = std::collections::HashSet::new();
    ensure!(
        choices
            .iter()
            .all(|c| (*c as usize) < p.options.len() && seen.insert(*c)),
        "invalid: that poll has no such option"
    );
    ensure!(
        p.multi || choices.len() <= 1,
        "invalid: that poll takes one choice"
    );
    if choices.is_empty() {
        s.conn().execute(
            "DELETE FROM srv_poll_votes WHERE poll = ?1 AND account = ?2",
            params![poll, account],
        )?;
    } else {
        s.conn().execute(
            "INSERT INTO srv_poll_votes(poll, account, choices, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(poll, account) DO UPDATE SET choices = excluded.choices, at = excluded.at",
            params![poll, account, serde_json::to_string(choices)?, now_ms()],
        )?;
    }
    poll_results(s, account, poll)
}

/// The space's roles and what the viewer may do there.
pub fn roles_json(s: &Store, account: &str, space: &str) -> Result<Value> {
    member_or_404(s, space, account)?;
    let names = ["guest", "agent", "member", "reviewer", "admin", "owner"];
    let builtin: Vec<Value> = names
        .iter()
        .map(|r| {
            let role = perms::builtin(r).unwrap_or(blastfurnace_proto::Role::Guest);
            json!({"id": r, "position": perms::builtin_position(role), "defaults": perms::defaults(role)})
        })
        .collect();
    let catalogue: Vec<Value> = perms::PERMS
        .iter()
        .map(|(n, d)| json!({"name": n, "about": d}))
        .collect();
    Ok(json!({
        "roles": s.roles(space)?,
        "me": s.permissions(account, space)?,
        "permissions": catalogue,
        "builtin": builtin,
    }))
}

/// The space's moderation log: the signed moderators' acts and auto-mod's,
/// newest first. For people who moderate or manage the space.
pub fn mod_log(s: &Store, account: &str, space: &str, limit: i64) -> Result<Value> {
    member_or_404(s, space, account)?;
    ensure!(
        [
            "moderate.timeout",
            "moderate.kick",
            "moderate.ban",
            "moderate.automod",
            "manage.space"
        ]
        .iter()
        .any(|p| s.can(account, space, p).unwrap_or(false)),
        "forbidden: moderators only"
    );
    let limit = limit.clamp(1, 500);
    let mut all: Vec<Value> = s
        .mod_log(space, limit)?
        .into_iter()
        .map(|e| {
            let mut v = serde_json::to_value(e).unwrap_or_default();
            v["by"] = json!("moderator");
            v
        })
        .collect();
    all.extend(crate::automod::log(s, space, limit)?);
    all.sort_by_key(|v| std::cmp::Reverse(v["at"].as_i64().unwrap_or(0)));
    all.truncate(limit as usize);
    Ok(json!({ "entries": all, "state": s.mod_state(space)? }))
}

// MARK: routes

#[derive(Deserialize)]
struct LimitQ {
    limit: Option<i64>,
}

#[derive(Deserialize)]
struct AccountQ {
    account: Option<String>,
}

async fn get_roles(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| roles_json(s, &a.account, &space))).await?,
    ))
}

async fn get_permissions(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<AccountQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let out = blocking(move || {
        srv.with_store(|s| {
            member_or_404(s, &space, &a.account)?;
            let who = q.account.unwrap_or(a.account);
            let mut v = s
                .permissions(&who, &space)?
                .context("not found: not a member")?;
            if let Some(until) = crate::automod::timed_out(s, &space, &who)? {
                v["automod_timed_out_until"] = json!(until);
                if let Some(list) = v["permissions"].as_array_mut() {
                    list.retain(|p| !perms::TIMEOUT_BLOCKS.contains(&p.as_str().unwrap_or("")));
                }
            }
            Ok(v)
        })
    })
    .await?;
    Ok(Json(out))
}

async fn get_modlog(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
    Query(q): Query<LimitQ>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || {
            srv.with_store(|s| mod_log(s, &a.account, &space, q.limit.unwrap_or(100)))
        })
        .await?,
    ))
}

async fn get_space_emoji(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(space): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| emoji_list(s, &a.account, Some(&space)))).await?,
    ))
}

async fn get_emoji(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| emoji_list(s, &a.account, None))).await?,
    ))
}

#[derive(Deserialize)]
struct EmojiReq {
    name: String,
    file: Option<FileRef>,
    #[serde(default)]
    sticker: bool,
    #[serde(default)]
    removed: bool,
}

async fn post_emoji(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<EmojiReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    blocking(move || {
        srv.with_store(|s| {
            if b.removed {
                server_emoji_remove(s, &a.account, &b.name)
            } else {
                let f = b.file.as_ref().context("invalid: file is required")?;
                server_emoji_set(s, &a.account, &b.name, f, b.sticker)
            }
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_poll(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| poll_results(s, &a.account, &id))).await?,
    ))
}

#[derive(Deserialize)]
struct VoteReq {
    #[serde(default)]
    choices: Vec<u8>,
}

async fn post_vote(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<VoteReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| anonymous_vote(s, &a.account, &id, &b.choices)))
            .await?,
    ))
}

async fn get_catalogue() -> Json<Value> {
    Json(json!({
        "permissions": perms::PERMS.iter().map(|(n, d)| json!({"name": n, "about": d})).collect::<Vec<_>>(),
        "timeout_blocks": perms::TIMEOUT_BLOCKS,
    }))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/permissions", get(get_catalogue))
        .route("/v1/spaces/{id}/roles", get(get_roles))
        .route("/v1/spaces/{id}/permissions", get(get_permissions))
        .route("/v1/spaces/{id}/modlog", get(get_modlog))
        .route("/v1/spaces/{id}/emoji", get(get_space_emoji))
        .route("/v1/emoji", get(get_emoji).post(post_emoji))
        .route("/v1/polls/{id}", get(get_poll))
        .route("/v1/polls/{id}/vote", post(post_vote))
}
