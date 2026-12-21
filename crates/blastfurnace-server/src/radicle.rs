// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Radicle: patches and issues of a Radicle repository as posts.
//!
//! Radicle has no webhooks. A space admin connects a repository by its RID
//! and the address of a seed node running radicle-httpd; every few minutes
//! (and on `forge_sync`) the server reads the repository's patches and
//! issues from radicle-httpd's JSON API (`/api/v1/repos/{rid}/…`):
//!
//! - each patch becomes a Change post with a `radicle_patch` card (State,
//!   Repository, Author, Revision, Base/Head, Labels, Link); a new revision
//!   adds a note and updates the card; merged and archived patches resolve
//!   the post, and it reopens when the patch does;
//! - each issue becomes a Request post with a `radicle_issue` card; closing
//!   and reopening it resolves and reopens the post;
//! - discussion comments on either arrive as comments on the post, once.
//!
//! The connection is a row in `srv_hooks` (forge `radicle`), so the forge
//! list and `disconnect_forge` work as for the other forges; its settings
//! are in `srv_radicle`. Links go in `srv_forge_links` (kinds `rad_patch`,
//! `rad_issue`, `rad_rev`, `rad_comment`), which is what keeps a re-sync
//! from repeating anything.
//!
//! Writing back needs a signature by a Radicle key, which the server
//! doesn't hold. If the host sets `BLASTFURNACE_RAD_CLI` to the path of
//! the `rad` command (with `BLASTFURNACE_RAD_HOME` for its profile when
//! that isn't `~/.radicle`), cards get Comment, Close and Reopen buttons
//! (`forge_action`), and the server runs `rad` (no shell, 30 s timeout) as
//! that profile's identity, saying in each comment who wrote it. Without
//! it, cards only have their Link. Off by default.
//!
//! API shapes were checked against a live radicle-httpd 0.28.0 (API
//! 6.2.0) on 2026-12-17; the `rad` arguments against the radicle-cli
//! manual pages and source, except `--repo`, which is inferred (see
//! docs/RUNNING.md).

use crate::forge::{clip, Ctx};
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{now_ms, Card, CardAction, CardField, Op, PostState, PostType};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_radicle(
    hook TEXT PRIMARY KEY,
    httpd TEXT NOT NULL,
    rid TEXT NOT NULL,
    web TEXT NOT NULL,
    name TEXT,
    rad_cli TEXT,
    since INTEGER NOT NULL,
    last_sync INTEGER,
    error TEXT
);
"#;

/// Items read per page, and pages read per kind on each sync: the most
/// recently active 200 patches and 200 issues are followed.
const PER_PAGE: usize = 50;
const PAGES: usize = 4;
const CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// For the seed at `httpd`, an address a space admin gave.
async fn http(srv: &Shared, httpd: &str) -> Result<reqwest::Client> {
    crate::outbound::client_to(srv, httpd, Duration::from_secs(30)).await
}

/// https, or a loopback stand-in in debug builds (tests).
fn safe_base(u: &str) -> bool {
    u.starts_with("https://") || (cfg!(debug_assertions) && u.starts_with("http://127.0.0.1:"))
}

/// `rad:z…` (base58), with or without the `rad:`.
pub fn parse_rid(rid: &str) -> Result<String> {
    let r = rid.trim();
    let r = r.strip_prefix("rad:").unwrap_or(r);
    ensure!(
        r.starts_with('z')
            && (20..=64).contains(&r.len())
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l')),
        "invalid: a Radicle repository id looks like rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5"
    );
    Ok(format!("rad:{r}"))
}

/// The radicle-httpd address without `/api/v1` or a trailing slash.
pub fn parse_httpd(u: &str) -> Result<String> {
    let u = u.trim().trim_end_matches('/');
    let u = u.strip_suffix("/api/v1").unwrap_or(u).trim_end_matches('/');
    ensure!(
        safe_base(u),
        "invalid: give the seed node's radicle-httpd address, starting with https://"
    );
    Ok(u.to_string())
}

fn host_of(u: &str) -> &str {
    u.split("://")
        .nth(1)
        .unwrap_or(u)
        .split('/')
        .next()
        .unwrap_or("")
}

/// Where people look at the repository: a Radicle explorer's page for it
/// on that seed, such as app.radicle.xyz/nodes/seed.radicle.xyz/rad:z….
pub fn default_web(httpd: &str) -> String {
    format!("https://app.radicle.xyz/nodes/{}", host_of(httpd))
}

fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

fn sha_hex(t: &str) -> String {
    hex::encode(Sha256::digest(t.trim().as_bytes()))
}

/// An author as people know them: the alias, else a shortened DID.
pub fn who(a: &Value) -> String {
    if let Some(alias) = a["alias"].as_str().filter(|s| !s.is_empty()) {
        return alias.to_string();
    }
    let did = a["id"].as_str().unwrap_or("someone");
    if did.len() > 24 {
        format!("{}…{}", &did[..16], &did[did.len() - 4..])
    } else {
        did.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Patch,
    Issue,
}

impl Kind {
    fn link(self) -> &'static str {
        match self {
            Kind::Patch => "rad_patch",
            Kind::Issue => "rad_issue",
        }
    }
    fn word(self) -> &'static str {
        match self {
            Kind::Patch => "patch",
            Kind::Issue => "issue",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Kind::Patch => "patches",
            Kind::Issue => "issues",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rev {
    pub id: String,
    pub author: String,
    pub base: String,
    pub oid: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub at: i64,
}

/// A patch or issue, as read from radicle-httpd.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    pub author: String,
    pub body: String,
    /// open, draft, archived, merged; open, closed.
    pub status: String,
    /// Why an issue closed (solved, other).
    pub reason: String,
    pub labels: Vec<String>,
    pub revisions: Vec<Rev>,
    pub comments: Vec<Comment>,
    /// Who merged it, when merged.
    pub merged_by: String,
    /// Seconds since 1970 of the latest thing that happened to it.
    pub last_activity: i64,
}

impl Item {
    /// Open counts drafts: they're work in progress.
    pub fn open(&self) -> bool {
        matches!(self.status.as_str(), "open" | "draft")
    }

    /// The State field on the card.
    pub fn state_label(&self) -> String {
        match (self.status.as_str(), self.reason.as_str()) {
            ("closed", "solved") => "Solved".into(),
            ("", _) => "Open".into(),
            (s, _) => {
                let mut c = s.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        }
    }
}

fn comment_of(c: &Value) -> Option<Comment> {
    Some(Comment {
        id: c["id"].as_str()?.to_string(),
        author: who(&c["author"]),
        body: c["body"].as_str().unwrap_or("").to_string(),
        at: c["timestamp"].as_i64().unwrap_or(0),
    })
}

fn labels(v: &Value) -> Vec<String> {
    v["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_string))
        .collect()
}

/// A patch from `GET /api/v1/repos/{rid}/patches`: its revisions in order
/// (the first one's id is the patch's), and the comments on all of them.
pub fn patch_item(p: &Value) -> Option<Item> {
    let id = p["id"].as_str()?.to_string();
    let mut revisions = vec![];
    let mut comments = vec![];
    let mut body = String::new();
    for (i, r) in p["revisions"].as_array().into_iter().flatten().enumerate() {
        if i == 0 {
            body = r["description"].as_str().unwrap_or("").to_string();
        }
        revisions.push(Rev {
            id: r["id"].as_str().unwrap_or("").to_string(),
            author: who(&r["author"]),
            base: r["base"].as_str().unwrap_or("").to_string(),
            oid: r["oid"].as_str().unwrap_or("").to_string(),
            at: r["timestamp"].as_i64().unwrap_or(0),
        });
        comments.extend(
            r["discussions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(comment_of),
        );
    }
    comments.sort_by_key(|c| c.at);
    let merges = p["merges"].as_array().cloned().unwrap_or_default();
    let merged_by = merges.last().map(|m| who(&m["author"])).unwrap_or_default();
    let last_activity = revisions
        .iter()
        .map(|r| r.at)
        .chain(comments.iter().map(|c| c.at))
        .chain(merges.iter().filter_map(|m| m["timestamp"].as_i64()))
        .max()
        .unwrap_or(0);
    Some(Item {
        kind: Kind::Patch,
        id,
        title: p["title"].as_str().unwrap_or("").to_string(),
        author: who(&p["author"]),
        body,
        status: p["state"]["status"].as_str().unwrap_or("open").to_string(),
        reason: String::new(),
        labels: labels(p),
        revisions,
        comments,
        merged_by,
        last_activity,
    })
}

/// An issue from `GET /api/v1/repos/{rid}/issues`: its first discussion
/// entry (same id as the issue) is the description, the rest comments.
pub fn issue_item(i: &Value) -> Option<Item> {
    let id = i["id"].as_str()?.to_string();
    let mut body = String::new();
    let mut comments = vec![];
    for c in i["discussion"].as_array().into_iter().flatten() {
        let Some(c) = comment_of(c) else { continue };
        if c.id == id {
            body = c.body;
        } else {
            comments.push(c);
        }
    }
    comments.sort_by_key(|c| c.at);
    let first = i["discussion"][0]["timestamp"].as_i64().unwrap_or(0);
    let last_activity = comments.iter().map(|c| c.at).max().unwrap_or(0).max(first);
    Some(Item {
        kind: Kind::Issue,
        id,
        title: i["title"].as_str().unwrap_or("").to_string(),
        author: who(&i["author"]),
        body,
        status: i["state"]["status"].as_str().unwrap_or("open").to_string(),
        reason: i["state"]["reason"].as_str().unwrap_or("").to_string(),
        labels: labels(i),
        revisions: vec![],
        comments,
        merged_by: String::new(),
        last_activity,
    })
}

/// What a connection is, for building cards and links.
#[derive(Debug, Clone)]
pub struct Repo {
    pub rid: String,
    pub name: String,
    pub web: String,
    /// Whether the server can write back (a `rad` command is set).
    pub write: bool,
}

impl Repo {
    pub fn link(&self, kind: Kind, id: &str) -> String {
        format!("{}/{}/{}/{id}", self.web, self.rid, kind.path())
    }
    fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.rid
        } else {
            &self.name
        }
    }
}

/// The card on a patch's or issue's post.
pub fn card_for(repo: &Repo, it: &Item) -> Card {
    let mut fields = vec![];
    let mut add = |l: &str, v: String| {
        if !v.is_empty() {
            fields.push(CardField {
                label: l.into(),
                value: clip(&v, 500),
            });
        }
    };
    add("State", it.state_label());
    add("Repository", repo.label().to_string());
    add("Author", it.author.clone());
    if let Some(r) = it.revisions.last() {
        add(
            "Revision",
            format!("{} ({})", it.revisions.len(), short(&r.id)),
        );
        add(
            "Base/Head",
            format!(
                "{} → {}",
                &r.base[..r.base.len().min(8)],
                &r.oid[..r.oid.len().min(8)]
            ),
        );
    }
    add("Labels", it.labels.join(", "));
    add("Link", repo.link(it.kind, &it.id));
    let act = |id: &str, label: &str| CardAction {
        id: id.into(),
        label: label.into(),
        action: "forge_action".into(),
        params: json!({ "do": id }),
    };
    let mut actions = vec![];
    if repo.write {
        actions.push(act("comment", "Comment"));
        match (it.kind, it.status.as_str()) {
            (Kind::Patch, "merged") => {}
            (Kind::Patch, "archived") => actions.push(act("reopen", "Unarchive")),
            (Kind::Patch, _) => {
                // Reviews (`rad patch review`); Radicle has no merge
                // command, so there's no Merge button.
                for (id, label, event) in [
                    ("approve", "Approve", "approve"),
                    ("request_changes", "Request changes", "request_changes"),
                ] {
                    actions.push(CardAction {
                        id: id.into(),
                        label: label.into(),
                        action: "forge_action".into(),
                        params: json!({ "do": "review", "event": event, "confirm": true }),
                    });
                }
                actions.push(act("close", "Archive"))
            }
            (Kind::Issue, "closed") => actions.push(act("reopen", "Reopen")),
            (Kind::Issue, _) => actions.push(act("close", "Close")),
        }
    }
    Card {
        kind: format!("radicle_{}", it.kind.word()),
        title: clip(
            &format!("{} {} {}", repo.label(), it.kind.word(), short(&it.id)),
            200,
        ),
        fields,
        actions,
    }
}

fn post_title(repo: &Repo, it: &Item) -> String {
    format!("{} {}: {}", repo.label(), short(&it.id), it.title)
}

fn stamped(mut c: Card, post: &str) -> Card {
    for a in &mut c.actions {
        a.params["post"] = json!(post);
    }
    c
}

/// The note when an item's state changes, by status.
fn state_note(it: &Item) -> String {
    match (it.kind, it.status.as_str()) {
        (Kind::Patch, "merged") if !it.merged_by.is_empty() => {
            format!("Merged on Radicle by {}", it.merged_by)
        }
        (Kind::Patch, "merged") => "Merged on Radicle".into(),
        (Kind::Patch, "archived") => "Archived on Radicle".into(),
        (Kind::Patch, "draft") => "Turned back into a draft on Radicle".into(),
        (Kind::Issue, "closed") if it.reason == "solved" => "Solved on Radicle".into(),
        (Kind::Issue, "closed") => "Closed on Radicle".into(),
        _ => "Reopened on Radicle".into(),
    }
}

fn stored_card(s: &Store, post: &str) -> Result<Option<Card>> {
    let raw: Option<String> = s
        .conn()
        .query_row("SELECT card FROM posts WHERE id = ?1", [post], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()))
}

/// Takes a comment we sent ourselves off the list, if this is it.
fn ours(s: &Store, hook: &str, body: &str) -> Result<bool> {
    let n = s.conn().execute(
        "DELETE FROM srv_forge_sent WHERE hook = ?1 AND remote_id = ?2",
        params![hook, format!("rad-body:{}", sha_hex(body))],
    )?;
    Ok(n > 0)
}

/// Turns patches and issues into posts, notes and card changes. Only what
/// isn't linked yet is posted, so it can run on the same items again.
/// Closed items last active before `since` (seconds) are left out, so
/// connecting an old repository doesn't post its whole history.
pub(crate) fn apply(cx: &mut Ctx, repo: &Repo, items: &[Item], since: i64) -> Result<()> {
    for it in items {
        let kind = it.kind.link();
        let card = card_for(repo, it);
        let title = clip(&post_title(repo, it), 290);
        let existing = cx.link(kind, &it.id)?;
        let fresh = existing.is_none();
        let post = match existing {
            Some(p) => p,
            None => {
                if !it.open() && it.last_activity < since {
                    continue;
                }
                let link = repo.link(it.kind, &it.id);
                let head = match it.revisions.last() {
                    Some(r) => format!(
                        " · `{}` → `{}`",
                        &r.base[..r.base.len().min(8)],
                        &r.oid[..r.oid.len().min(8)]
                    ),
                    None => String::new(),
                };
                let body = format!(
                    "**{}** opened [{} {}]({link}) on Radicle{head}\n\n{}",
                    it.author,
                    it.kind.word(),
                    short(&it.id),
                    it.body
                );
                let post = cx.create(
                    kind,
                    &it.id,
                    if it.kind == Kind::Patch {
                        PostType::Change
                    } else {
                        PostType::Request
                    },
                    title.clone(),
                    body,
                    it.revisions.last().map(|r| r.oid.as_str()),
                    Some(card.clone()),
                )?;
                for r in &it.revisions {
                    cx.set_link("rad_rev", &r.id, &post, Some(&r.oid))?;
                }
                if !it.open() {
                    cx.state(&post, PostState::Resolved)?;
                }
                post
            }
        };
        // New revisions: a note each.
        if !fresh {
            for (i, r) in it.revisions.iter().enumerate() {
                if cx.link("rad_rev", &r.id)?.is_some() {
                    continue;
                }
                cx.note(
                    &post,
                    format!(
                        "{} pushed revision {} (`{}`); head is now `{}` on `{}`",
                        r.author,
                        i + 1,
                        short(&r.id),
                        &r.oid[..r.oid.len().min(10)],
                        &r.base[..r.base.len().min(10)]
                    ),
                )?;
                cx.set_link("rad_rev", &r.id, &post, Some(&r.oid))?;
                cx.set_link(kind, &it.id, &post, Some(&r.oid))?;
            }
        }
        // Comments, once each; ours come back without a second copy.
        for c in &it.comments {
            if cx.link("rad_comment", &c.id)?.is_some() {
                continue;
            }
            if !ours(cx.store, cx.hook, &c.body)? {
                cx.note(
                    &post,
                    clip(
                        &format!("**{}** on Radicle:\n\n{}", c.author, c.body),
                        60_000,
                    ),
                )?;
            }
            cx.set_link("rad_comment", &c.id, &post, None)?;
        }
        if fresh {
            continue;
        }
        // State, title and card.
        let old = stored_card(cx.store, &post)?;
        let old_state = old
            .as_ref()
            .and_then(|c| c.fields.iter().find(|f| f.label == "State"))
            .map(|f| f.value.clone());
        let new_card = stamped(card, &post);
        if old_state.as_deref() != Some(new_card.fields[0].value.as_str()) && old_state.is_some() {
            cx.note(&post, state_note(it))?;
            let was_open = !matches!(
                old_state.as_deref(),
                Some("Merged" | "Archived" | "Closed" | "Solved")
            );
            if was_open && !it.open() {
                cx.state(&post, PostState::Resolved)?;
            } else if !was_open && it.open() {
                cx.state(&post, PostState::Open)?;
            }
        }
        let old_title: Option<String> = cx
            .store
            .conn()
            .query_row("SELECT title FROM posts WHERE id = ?1", [&post], |r| {
                r.get(0)
            })
            .optional()?;
        let title_changed = old_title.as_deref() != Some(title.as_str());
        if old.as_ref() != Some(&new_card) || title_changed {
            cx.apply(Op::PostEdit {
                post: post.clone(),
                title: title_changed.then_some(title),
                body: None,
                card: Some(new_card),
            })?;
        }
    }
    Ok(())
}

// MARK: Connections

/// The `rad` command the server may run, if the host set one (or, in
/// debug builds, a test set one on the connection).
fn rad_cli(conn_cli: Option<&str>) -> Option<String> {
    conn_cli
        .filter(|_| cfg!(debug_assertions))
        .map(str::to_string)
        .or_else(|| std::env::var("BLASTFURNACE_RAD_CLI").ok())
        .filter(|p| !p.trim().is_empty())
}

struct Conn {
    space: String,
    httpd: String,
    rid: String,
    web: String,
    name: String,
    rad_cli: Option<String>,
    since: i64,
}

impl Conn {
    fn repo(&self) -> Repo {
        Repo {
            rid: self.rid.clone(),
            name: self.name.clone(),
            web: self.web.clone(),
            write: rad_cli(self.rad_cli.as_deref()).is_some(),
        }
    }
}

fn load(s: &Store, hook: &str) -> Result<Conn> {
    s.conn()
        .query_row(
            "SELECT h.space, r.httpd, r.rid, r.web, coalesce(r.name, ''), r.rad_cli, r.since
             FROM srv_radicle r JOIN srv_hooks h ON h.id = r.hook WHERE r.hook = ?1",
            [hook],
            |r| {
                Ok(Conn {
                    space: r.get(0)?,
                    httpd: r.get(1)?,
                    rid: r.get(2)?,
                    web: r.get(3)?,
                    name: r.get(4)?,
                    rad_cli: r.get(5)?,
                    since: r.get(6)?,
                })
            },
        )
        .optional()?
        .context("no such Radicle connection")
}

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(matches!(
        s.role(space, account)?.as_deref(),
        Some("owner" | "admin")
    ))
}

#[derive(Debug, Deserialize)]
pub struct AddReq {
    pub space: String,
    pub rid: String,
    /// The seed node's radicle-httpd, such as https://seed.radicle.xyz.
    pub httpd: String,
    /// Where links point; default app.radicle.xyz for that seed.
    #[serde(default)]
    pub web: Option<String>,
    /// For tests (debug builds, a file in the temporary directory): the
    /// `rad` command to write back with.
    #[serde(default)]
    pub rad_cli: Option<String>,
}

pub fn add(srv: &crate::Server, s: &Store, actor: &str, req: &AddReq) -> Result<String> {
    ensure!(
        can_manage(s, &req.space, actor)?,
        "forbidden: only space admins can connect a forge"
    );
    ensure!(
        s.role(&req.space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first; it signs the forge's posts"
    );
    let rid = parse_rid(&req.rid)?;
    let httpd = parse_httpd(&req.httpd)?;
    let web = match req.web.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            ensure!(
                safe_base(w),
                "invalid: the web address must start with https://"
            );
            w.trim_end_matches('/').to_string()
        }
        None => default_web(&httpd),
    };
    if let Some(cli) = &req.rad_cli {
        ensure!(
            cfg!(debug_assertions) && std::path::Path::new(cli).starts_with(std::env::temp_dir()),
            "invalid: rad_cli is only for tests; the host sets BLASTFURNACE_RAD_CLI"
        );
    }
    let taken: Option<String> = s
        .conn()
        .query_row(
            "SELECT h.id FROM srv_radicle r JOIN srv_hooks h ON h.id = r.hook WHERE h.space = ?1 AND r.rid = ?2",
            params![req.space, rid],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        taken.is_none(),
        "invalid: that repository is already connected to this space"
    );
    let id = blastfurnace_proto::new_id("h");
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_hooks(id, space, forge, secret, created_by, created_at, repo, repo_url)
         VALUES (?1, ?2, 'radicle', ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            req.space,
            db::random_token(),
            actor,
            now,
            rid,
            format!("{web}/{rid}")
        ],
    )?;
    s.conn().execute(
        "INSERT INTO srv_radicle(hook, httpd, rid, web, rad_cli, since) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, httpd, rid, web, req.rad_cli, now / 1000],
    )?;
    db::audit(
        s,
        actor,
        "hook_created",
        &format!("{id} radicle {rid} via {httpd} for {}", req.space),
    )?;
    Ok(id)
}

/// The Radicle connections in spaces you belong to.
pub fn list(s: &Store, account: &str, space: Option<&str>) -> Result<Value> {
    // Connections whose hook was removed (disconnect_forge) go too.
    s.conn().execute(
        "DELETE FROM srv_radicle WHERE hook NOT IN (SELECT id FROM srv_hooks)",
        [],
    )?;
    let mut q = s.conn().prepare(
        "SELECT h.id, h.space, r.rid, coalesce(r.name, ''), r.httpd, r.web, r.rad_cli, r.last_sync, r.error, m.role
         FROM srv_radicle r JOIN srv_hooks h ON h.id = r.hook
         JOIN members m ON m.space = h.space AND m.account = ?1
         WHERE (?2 IS NULL OR h.space = ?2) ORDER BY h.created_at",
    )?;
    let rows = q
        .query_map(params![account, space], |r| {
            let rid: String = r.get(2)?;
            let web: String = r.get(5)?;
            let cli: Option<String> = r.get(6)?;
            let role: String = r.get(9)?;
            Ok(json!({
                "hook": r.get::<_, String>(0)?,
                "space": r.get::<_, String>(1)?,
                "rid": rid,
                "name": r.get::<_, String>(3)?,
                "httpd": r.get::<_, String>(4)?,
                "url": format!("{web}/{rid}"),
                "write": rad_cli(cli.as_deref()).is_some(),
                "last_sync": r.get::<_, Option<i64>>(7)?,
                "error": r.get::<_, Option<String>>(8)?,
                "can_manage": role == "owner" || role == "admin",
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

async fn get_json(h: &reqwest::Client, url: &str) -> Result<Value> {
    let r = h
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| anyhow!("radicle-httpd didn't answer: {e}"))?;
    let status = r.status();
    let v: Value = crate::outbound::json_capped(r, 16 << 20).await;
    ensure!(
        status.is_success(),
        "radicle-httpd answered {status}: {}",
        v["error"].as_str().unwrap_or("")
    );
    Ok(v)
}

/// Every page of a list, up to PAGES.
async fn read_all(h: &reqwest::Client, base: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for page in 0..PAGES {
        let v = get_json(
            h,
            &format!("{base}?status=all&perPage={PER_PAGE}&page={page}"),
        )
        .await?;
        let items = v.as_array().cloned().unwrap_or_default();
        let n = items.len();
        out.extend(items);
        if n < PER_PAGE {
            break;
        }
    }
    Ok(out)
}

/// Reads the repository's patches and issues and posts what's new.
pub async fn sync(srv: &Shared, hook: &str) -> Result<usize> {
    let c = srv.with_store(|s| load(s, hook))?;
    let h = http(srv, &c.httpd).await?;
    let api = format!("{}/api/v1/repos/{}", c.httpd, c.rid);
    let result = async {
        let info = get_json(&h, &api).await?;
        let name = info["payloads"]["xyz.radicle.project"]["data"]["name"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let patches = read_all(&h, &format!("{api}/patches")).await?;
        let issues = read_all(&h, &format!("{api}/issues")).await?;
        let mut items: Vec<Item> = patches.iter().filter_map(patch_item).collect();
        items.extend(issues.iter().filter_map(issue_item));
        // Oldest first, so posts appear in the order things happened.
        items.sort_by_key(|i| i.last_activity);
        Ok::<_, anyhow::Error>((name, items))
    }
    .await;
    let (name, items) = match result {
        Ok(v) => v,
        Err(e) => {
            let msg = clip(&format!("{e:#}"), 300);
            srv.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_radicle SET error = ?2 WHERE hook = ?1",
                    params![hook, msg],
                )?;
                Ok(())
            })?;
            return Err(e);
        }
    };
    let (srv2, hook2) = (srv.clone(), hook.to_string());
    let n = blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            if !name.is_empty() {
                s.conn().execute(
                    "UPDATE srv_radicle SET name = ?2 WHERE hook = ?1",
                    params![hook2, name],
                )?;
                s.conn().execute(
                    "UPDATE srv_hooks SET repo = ?2 WHERE id = ?1",
                    params![hook2, name],
                )?;
            }
            let c = load(s, &hook2)?;
            let repo = c.repo();
            let mut cx = Ctx {
                store: s,
                bot,
                hook: &hook2,
                space: &c.space,
                applied: vec![],
                woke: 0,
            };
            apply(&mut cx, &repo, &items, c.since)?;
            crate::forge_flow::refresh(&mut cx)?;
            let n = cx.applied.len();
            s.conn().execute(
                "UPDATE srv_radicle SET last_sync = ?2, error = NULL WHERE hook = ?1",
                params![hook2, now_ms()],
            )?;
            s.conn().execute(
                "UPDATE srv_hooks SET last_delivery_at = ?2 WHERE id = ?1",
                params![hook2, now_ms()],
            )?;
            Ok(n)
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    if n > 0 {
        srv.notify();
    }
    Ok(n)
}

pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            let hooks: Vec<String> = srv
                .with_store(|s| {
                    let mut q = s.conn().prepare(
                        "SELECT r.hook FROM srv_radicle r JOIN srv_hooks h ON h.id = r.hook",
                    )?;
                    let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for hook in hooks {
                // Errors are kept on the connection (radicle_connections).
                let _ = sync(&srv, &hook).await;
            }
            tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        }
    });
}

// MARK: Write-back through `rad`

/// The `rad` arguments for an action. `rev` is the patch's latest
/// revision, which comments go on. Comment text goes in `--message=` so
/// that text starting with `-` can't be read as an option.
pub fn rad_args(
    kind: Kind,
    id: &str,
    rev: &str,
    rid: &str,
    action: &str,
    body: &str,
) -> Result<Vec<String>> {
    let hex = |x: &str| x.len() == 40 && x.bytes().all(|b| b.is_ascii_hexdigit());
    ensure!(hex(id), "invalid: not a Radicle object id");
    parse_rid(rid)?;
    let mut a: Vec<String> = match (kind, action) {
        (Kind::Patch, "comment") => {
            ensure!(hex(rev), "invalid: not a Radicle revision id");
            vec![
                "patch".into(),
                "comment".into(),
                rev.into(),
                format!("--message={body}"),
            ]
        }
        (Kind::Patch, "accept" | "reject") => {
            ensure!(hex(rev), "invalid: not a Radicle revision id");
            vec![
                "patch".into(),
                "review".into(),
                id.into(),
                format!("--revision={rev}"),
                format!("--{action}"),
                format!("--message={body}"),
            ]
        }
        (Kind::Patch, "close") => vec!["patch".into(), "archive".into(), id.into()],
        (Kind::Patch, "reopen") => {
            vec!["patch".into(), "archive".into(), id.into(), "--undo".into()]
        }
        (Kind::Issue, "comment") => {
            vec![
                "issue".into(),
                "comment".into(),
                id.into(),
                format!("--message={body}"),
            ]
        }
        (Kind::Issue, "close") => {
            vec!["issue".into(), "state".into(), id.into(), "--closed".into()]
        }
        (Kind::Issue, "reopen") => {
            vec!["issue".into(), "state".into(), id.into(), "--open".into()]
        }
        (_, other) => bail!(
            "invalid: on Radicle, do is comment, close, reopen or (on a patch) review, not {other}"
        ),
    };
    a.push("--repo".into());
    a.push(rid.into());
    Ok(a)
}

async fn run_rad(cli: &str, args: &[String]) -> Result<()> {
    let mut cmd = tokio::process::Command::new(cli);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("NO_COLOR", "1")
        .env("RAD_TERM", "dumb")
        .kill_on_drop(true);
    if let Ok(home) = std::env::var("BLASTFURNACE_RAD_HOME") {
        cmd.env("RAD_HOME", home);
    }
    let out = tokio::time::timeout(CLI_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow!("rad took longer than {} s", CLI_TIMEOUT.as_secs()))?
        .map_err(|e| anyhow!("couldn't run rad: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("rad refused that: {}", clip(err.trim(), 300));
    }
    Ok(())
}

/// Whether `post` came from Radicle (so forge_action goes here).
pub fn is_radicle_post(s: &Store, post: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT 1 FROM srv_forge_links WHERE post = ?1 AND kind IN ('rad_patch', 'rad_issue')",
            [post],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Comments on, closes or reopens the patch or issue behind a post.
pub async fn act(
    srv: &Shared,
    account: &str,
    post: &str,
    action: &str,
    body: Option<&str>,
) -> Result<Value> {
    let (p, a) = (post.to_string(), account.to_string());
    let (hook, kind, id, c, name) = srv.with_store(|s| {
        let (hook, kind, id): (String, String, String) = s
            .conn()
            .query_row(
                "SELECT l.hook, l.kind, l.key FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
                 WHERE l.post = ?1 AND l.kind IN ('rad_patch', 'rad_issue')",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("invalid: that post didn't come from Radicle")?;
        let c = load(s, &hook)?;
        let role = s.role(&c.space, &a)?.context("not found")?;
        ensure!(
            matches!(role.as_str(), "member" | "reviewer" | "admin" | "owner"),
            "forbidden: guests and agents can't act on the forge"
        );
        let name = s.person(&a).map(|p| p.name).unwrap_or_default();
        Ok((hook, kind, id, c, name))
    })?;
    let cli = rad_cli(c.rad_cli.as_deref()).context(
        "invalid: this server can't write to Radicle (its host hasn't set BLASTFURNACE_RAD_CLI); open the link instead",
    )?;
    let kind = if kind == "rad_patch" {
        Kind::Patch
    } else {
        Kind::Issue
    };
    let review = matches!(action, "accept" | "reject");
    ensure!(
        !review || kind == Kind::Patch,
        "invalid: only patches can be reviewed"
    );
    let mut text = String::new();
    if review {
        let b = body.map(str::trim).unwrap_or("");
        ensure!(b.len() <= 60_000, "invalid: that review is too long");
        let b = srv.with_store(|s| Ok(crate::guard::outbound(s, b)))?;
        text = if b.is_empty() {
            format!("**{name}** (from Blastfurnace)")
        } else {
            format!("**{name}** (from Blastfurnace):\n\n{b}")
        };
    }
    if action == "comment" {
        let b = body.map(str::trim).unwrap_or("");
        ensure!(!b.is_empty(), "invalid: a comment needs a body");
        ensure!(b.len() <= 60_000, "invalid: that comment is too long");
        let b = srv.with_store(|s| Ok(crate::guard::outbound(s, b)))?;
        text = format!("**{name}** (from Blastfurnace):\n\n{b}");
    }
    // Comments go on the latest revision, as read from the seed now.
    let mut rev = String::new();
    if kind == Kind::Patch && (action == "comment" || review) {
        let v = get_json(
            &http(srv, &c.httpd).await?,
            &format!("{}/api/v1/repos/{}/patches/{id}", c.httpd, c.rid),
        )
        .await?;
        rev = patch_item(&v)
            .and_then(|i| i.revisions.last().map(|r| r.id.clone()))
            .unwrap_or_else(|| id.clone());
    }
    let args = rad_args(kind, &id, &rev, &c.rid, action, &text)?;
    if action == "comment" {
        // So the comment isn't posted again when the next sync reads it.
        srv.with_store(|s| {
            s.conn().execute(
                "INSERT OR IGNORE INTO srv_forge_sent(hook, remote_id) VALUES (?1, ?2)",
                params![hook, format!("rad-body:{}", sha_hex(&text))],
            )?;
            Ok(())
        })?;
    }
    if let Err(e) = run_rad(&cli, &args).await {
        let h2 = hook.clone();
        let _ = srv.with_store(|s| {
            s.conn().execute(
                "DELETE FROM srv_forge_sent WHERE hook = ?1 AND remote_id = ?2",
                params![h2, format!("rad-body:{}", sha_hex(&text))],
            )?;
            Ok(())
        });
        return Err(e);
    }
    let (srv2, hook2, p2, a2, act2, id2) = (
        srv.clone(),
        hook.clone(),
        post.to_string(),
        account.to_string(),
        action.to_string(),
        id.clone(),
    );
    blocking(move || {
        let bot = &srv2.bot;
        srv2.with_store(|s| {
            let c = load(s, &hook2)?;
            if act2 == "accept" || act2 == "reject" {
                let mut cx = Ctx {
                    store: s,
                    bot,
                    hook: &hook2,
                    space: &c.space,
                    applied: vec![],
                    woke: 0,
                };
                let verb = if act2 == "accept" {
                    "accepted"
                } else {
                    "rejected"
                };
                cx.note(&p2, format!("{name} {verb} the latest revision on Radicle"))?;
                crate::forge_prs::set_review(
                    s,
                    &p2,
                    Some(if act2 == "accept" {
                        "approved"
                    } else {
                        "changes_requested"
                    }),
                )?;
            } else if act2 != "comment" {
                // Show the new state now; the next sync then finds nothing to add.
                let label = match (kind, act2.as_str()) {
                    (Kind::Patch, "close") => "Archived",
                    (Kind::Issue, "close") => "Closed",
                    _ => "Open",
                };
                let mut card = stored_card(s, &p2)?;
                let mut cx = Ctx {
                    store: s,
                    bot,
                    hook: &hook2,
                    space: &c.space,
                    applied: vec![],
                    woke: 0,
                };
                let verb = match (kind, act2.as_str()) {
                    (Kind::Patch, "close") => "archived",
                    (Kind::Patch, _) => "unarchived",
                    (_, "close") => "closed",
                    _ => "reopened",
                };
                cx.note(&p2, format!("{name} {verb} it on Radicle"))?;
                cx.state(
                    &p2,
                    if act2 == "close" {
                        PostState::Resolved
                    } else {
                        PostState::Open
                    },
                )?;
                if let Some(card) = card.as_mut() {
                    let status = match (kind, act2.as_str()) {
                        (Kind::Patch, "close") => "archived",
                        (Kind::Issue, "close") => "closed",
                        _ => "open",
                    };
                    // Rebuild the buttons for the new state.
                    let stub = Item {
                        kind,
                        id: id2.clone(),
                        title: String::new(),
                        author: String::new(),
                        body: String::new(),
                        status: status.into(),
                        reason: String::new(),
                        labels: vec![],
                        revisions: vec![],
                        comments: vec![],
                        merged_by: String::new(),
                        last_activity: 0,
                    };
                    card.actions = stamped(card_for(&c.repo(), &stub), &p2).actions;
                    if let Some(f) = card.fields.iter_mut().find(|f| f.label == "State") {
                        f.value = label.into();
                    }
                    cx.apply(Op::PostEdit {
                        post: p2.clone(),
                        title: None,
                        body: None,
                        card: Some(card.clone()),
                    })?;
                }
            }
            db::audit(
                s,
                &a2,
                "forge_write",
                &format!("{act2} on radicle {} {id2} from {p2} (rad)", c.rid),
            )
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))?;
    srv.notify();
    Ok(json!({
        "ok": true,
        "target": format!("{} {}", c.rid, short(&id)),
        "action": action,
        "as": "the server's Radicle identity",
        "url": c.repo().link(kind, &id),
    }))
}

// MARK: HTTP

async fn add_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<AddReq>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let id = blocking(move || s2.with_store(|s| add(&s2, s, &a.account, &b))).await?;
    // The first sync, now, so mistakes show at once; the connection stays.
    let (events, error) = match sync(&srv, &id).await {
        Ok(n) => (n, None),
        Err(e) => (0, Some(format!("{e:#}"))),
    };
    Ok(Json(
        json!({ "hook": id, "events": events, "error": error }),
    ))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.space.as_deref()))).await?,
    ))
}

/// Read a forge connection now. Only Radicle connections are read; the
/// other forges send their events as they happen.
async fn sync_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let (s2, id2) = (srv.clone(), id.clone());
    blocking(move || {
        s2.with_store(|s| {
            let (space, forge): (String, String) = s
                .conn()
                .query_row(
                    "SELECT space, forge FROM srv_hooks WHERE id = ?1",
                    [&id2],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .context("not found")?;
            ensure!(s.role(&space, &a.account)?.is_some(), "not found");
            ensure!(
                forge == "radicle",
                "invalid: {forge} sends its events by webhook; there is nothing to read"
            );
            Ok(())
        })
    })
    .await?;
    let n = sync(&srv, &id).await?;
    Ok(Json(json!({ "ok": true, "events": n })))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/radicle", get(list_route).post(add_route))
        .route("/v1/hooks/{id}/sync", post(sync_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn did(alias: Option<&str>) -> Value {
        match alias {
            Some(a) => {
                json!({"id": "did:key:z6MkLorenz000000000000000000000000000000000000", "alias": a})
            }
            None => json!({"id": "did:key:z6MkLorenz000000000000000000000000000000000000"}),
        }
    }

    fn repo(write: bool) -> Repo {
        Repo {
            rid: "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5".into(),
            name: "heartwood".into(),
            web: "https://app.radicle.xyz/nodes/seed.radicle.xyz".into(),
            write,
        }
    }

    #[test]
    fn addresses_and_ids() {
        assert_eq!(
            parse_rid("z3gqcJUoA1n9HaHKufZs5FCSGazv5").unwrap(),
            "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5"
        );
        assert!(parse_rid("rad:z3gq/../x").is_err());
        assert!(parse_rid("rad:x3gqcJUoA1n9HaHKufZs5FCSGazv5").is_err());
        assert_eq!(
            parse_httpd("https://seed.radicle.xyz/api/v1/").unwrap(),
            "https://seed.radicle.xyz"
        );
        assert!(parse_httpd("http://seed.radicle.xyz").is_err());
        assert!(parse_httpd("file:///etc").is_err());
        assert_eq!(
            default_web("https://seed.radicle.xyz"),
            "https://app.radicle.xyz/nodes/seed.radicle.xyz"
        );
        assert_eq!(who(&did(Some("lorenz"))), "lorenz");
        assert_eq!(who(&did(None)), "did:key:z6MkLore…0000");
    }

    /// The shape radicle-httpd 0.28.0 answered with (trimmed).
    fn patch(status: Value, revisions: usize) -> Value {
        let revs: Vec<Value> = (0..revisions)
            .map(|i| {
                json!({"id": format!("{:040x}", 0xc7be + i), "author": did(Some("levitte")),
                "description": if i == 0 { "Support relative worktrees" } else { "" },
                "edits": [], "reactions": [], "base": "7b36bd5426690d814614921a08870d5f56a4fadc",
                "oid": format!("{:040x}", 0x2236 + i), "refs": [], "timestamp": 1797323248 + i as i64 * 100,
                "reviews": [],
                "discussions": if i == 0 { json!([{"id": "7ab927dc1f38894e29b20ea0f6337efa441a1ff6",
                    "author": did(Some("defelo")), "body": "Looks good", "edits": [], "embeds": [],
                    "reactions": [], "timestamp": 1797323300, "replyTo": null, "location": null, "resolved": false}]) } else { json!([]) }})
            })
            .collect();
        json!({"id": format!("{:040x}", 0xc7be), "author": did(Some("levitte")),
            "title": "cli/inspect: Support relative worktrees", "state": status, "target": "delegates",
            "labels": ["cli"], "merges": [{"author": did(Some("lorenz")), "commit": "404453db", "timestamp": 1797400000,
            "revision": format!("{:040x}", 0xc7be)}], "assignees": [], "revisions": revs})
    }

    #[test]
    fn patches_map_to_items_and_cards() {
        let it = patch_item(&patch(json!({"status": "open"}), 2)).unwrap();
        assert_eq!(it.kind, Kind::Patch);
        assert_eq!(it.body, "Support relative worktrees");
        assert_eq!(it.revisions.len(), 2);
        assert_eq!(it.comments[0].author, "defelo");
        assert!(it.open());
        let card = card_for(&repo(false), &it);
        assert_eq!(card.kind, "radicle_patch");
        assert_eq!(card.title, "heartwood patch 0000000");
        let f = |l: &str| {
            card.fields
                .iter()
                .find(|f| f.label == l)
                .map(|f| f.value.clone())
        };
        assert_eq!(f("State").as_deref(), Some("Open"));
        assert_eq!(f("Author").as_deref(), Some("levitte"));
        assert_eq!(f("Revision").as_deref(), Some("2 (0000000)"));
        assert_eq!(f("Base/Head").as_deref(), Some("7b36bd54 → 00000000"));
        assert_eq!(f("Labels").as_deref(), Some("cli"));
        assert_eq!(
            f("Link").unwrap(),
            format!(
                "https://app.radicle.xyz/nodes/seed.radicle.xyz/rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5/patches/{:040x}",
                0xc7be
            )
        );
        // No rad command: an Open link only.
        assert!(card.actions.is_empty());
        let ids = |s: Value| -> Vec<String> {
            card_for(&repo(true), &patch_item(&patch(s, 1)).unwrap())
                .actions
                .into_iter()
                .map(|a| a.id)
                .collect()
        };
        assert_eq!(
            ids(json!({"status": "open"})),
            ["comment", "approve", "request_changes", "close"]
        );
        assert_eq!(ids(json!({"status": "archived"})), ["comment", "reopen"]);
        assert_eq!(ids(json!({"status": "merged"})), ["comment"]);
        let m = patch_item(&patch(
            json!({"status": "merged", "revision": "x", "commit": "y"}),
            1,
        ))
        .unwrap();
        assert!(!m.open());
        assert_eq!(m.state_label(), "Merged");
        assert_eq!(state_note(&m), "Merged on Radicle by lorenz");
        assert_eq!(m.last_activity, 1797400000);
        let d = patch_item(&patch(json!({"status": "draft"}), 1)).unwrap();
        assert!(d.open());
        assert_eq!(d.state_label(), "Draft");
    }

    #[test]
    fn issues_map_to_items_and_cards() {
        let v = json!({"id": "fc087e00df8abcce89e0a26f62e2580ffdd4352e", "author": did(None),
            "title": "A blocked key is both a node and an author", "state": {"status": "closed", "reason": "solved"},
            "assignees": [], "labels": [], "discussion": [
            {"id": "fc087e00df8abcce89e0a26f62e2580ffdd4352e", "author": did(None), "body": "The description",
             "edits": [], "embeds": [], "reactions": [], "timestamp": 1792055846, "replyTo": null, "resolved": false},
            {"id": "00c68c84aa43211738c1b415cdbac12d0e22f637", "author": did(Some("lorenz")), "body": "Agreed",
             "edits": [], "embeds": [], "reactions": [], "timestamp": 1792055900,
             "replyTo": "fc087e00df8abcce89e0a26f62e2580ffdd4352e", "resolved": false}]});
        let it = issue_item(&v).unwrap();
        assert_eq!(it.body, "The description");
        assert_eq!(it.comments.len(), 1);
        assert!(!it.open());
        assert_eq!(it.state_label(), "Solved");
        assert_eq!(state_note(&it), "Solved on Radicle");
        let card = card_for(&repo(true), &it);
        assert_eq!(card.kind, "radicle_issue");
        assert_eq!(card.title, "heartwood issue fc087e0");
        assert!(card.fields.iter().all(|f| f.label != "Revision"));
        assert_eq!(card.actions[1].id, "reopen");
        assert!(card.validate().is_ok());
        assert_eq!(
            post_title(&repo(false), &it),
            "heartwood fc087e0: A blocked key is both a node and an author"
        );
    }

    #[test]
    fn rad_commands() {
        let id = "fc087e00df8abcce89e0a26f62e2580ffdd4352e";
        let rid = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        assert_eq!(
            rad_args(Kind::Issue, id, "", rid, "comment", "-rf hi").unwrap(),
            ["issue", "comment", id, "--message=-rf hi", "--repo", rid]
        );
        assert_eq!(
            rad_args(Kind::Issue, id, "", rid, "close", "").unwrap(),
            ["issue", "state", id, "--closed", "--repo", rid]
        );
        assert_eq!(
            rad_args(Kind::Patch, id, id, rid, "reopen", "").unwrap(),
            ["patch", "archive", id, "--undo", "--repo", rid]
        );
        assert_eq!(
            rad_args(Kind::Patch, id, id, rid, "comment", "x").unwrap()[..3],
            ["patch", "comment", id]
        );
        assert_eq!(
            rad_args(Kind::Patch, id, id, rid, "accept", "ok").unwrap(),
            [
                "patch".to_string(),
                "review".into(),
                id.into(),
                format!("--revision={id}"),
                "--accept".into(),
                "--message=ok".into(),
                "--repo".into(),
                rid.into()
            ]
        );
        assert_eq!(
            rad_args(Kind::Patch, id, id, rid, "reject", "no").unwrap()[4],
            "--reject"
        );
        assert!(rad_args(Kind::Issue, id, id, rid, "accept", "").is_err());
        assert!(rad_args(Kind::Patch, id, id, rid, "label", "").is_err());
        assert!(rad_args(Kind::Patch, "--help", id, rid, "close", "").is_err());
        assert!(rad_args(Kind::Patch, id, id, "--exec", "close", "").is_err());
    }
}
