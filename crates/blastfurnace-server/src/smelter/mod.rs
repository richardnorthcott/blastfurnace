// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Smelter: importers that bring a team's history into Blastfurnace.
//!
//! Sources are a Slack workspace export (ZIP), and Jira, Asana, Trello,
//! monday.com, Linear, ClickUp, Kintone and Basecamp, through their API (with the
//! live connectors' clients, for the whole history) or an export file
//! (Trello's board JSON; Jira, Asana, Linear, ClickUp, monday.com and
//! Kintone CSV).
//!
//! `preview` reads the source and answers counts and the plan (which space
//! each channel, project or board goes to, which people match accounts,
//! how statuses map) without writing anything. `import` starts a job that
//! writes it: each message or item becomes a post signed by @furnace with
//! an `imported` card (Source, Original author, Original date, Link), thread
//! replies and comments become comments, issues get a task (status,
//! assignee when they match a member, due date, priority, labels). The
//! events carry the real time; the original time is in the card and body.
//!
//! Every old id is kept in `srv_smelter_map` with the post, comment and
//! task it became, so running an import again skips what's there, and a
//! live connector (tongs, Basecamp, the Slack bridge) connected later
//! carries on with the imported posts instead of posting them again.
//! Items a live connector already brought in are skipped and mapped.
//!
//! Files come in by upload (`/v1/smelter/uploads`, in pieces under the
//! server's upload limit) or, for server admins, as a path on the server.
//! Archives are read in memory with limits (see `zip`); text that becomes
//! posts goes through the secret firewall.

pub mod api;
pub mod csv;
pub mod discord;
mod kintone;
mod kintone_csv;
pub mod model;
pub mod sheets;
pub mod slack;
pub mod trello;
pub mod zip;

use crate::forge::clip;
use crate::{auth, blocking, db, ApiResult, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    new_id, now_ms, Card, CardField, CommentKind, Event, Op, PostState, PostType, Role, SpaceKind,
    TaskStatus,
};
use model::{Bundle, Item, Source};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_smelter_map(
    source TEXT NOT NULL,
    scope TEXT NOT NULL,
    kind TEXT NOT NULL,
    old_id TEXT NOT NULL,
    old_key TEXT,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    comment TEXT,
    task TEXT,
    job TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY(source, scope, kind, old_id)
);
CREATE INDEX IF NOT EXISTS srv_smelter_map_old ON srv_smelter_map(source, kind, old_id);
CREATE INDEX IF NOT EXISTS srv_smelter_map_key ON srv_smelter_map(source, kind, old_key);
CREATE TABLE IF NOT EXISTS srv_smelter_jobs(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    source TEXT NOT NULL,
    request TEXT NOT NULL DEFAULT '{}',
    state TEXT NOT NULL,
    counts TEXT NOT NULL DEFAULT '{}',
    errors TEXT NOT NULL DEFAULT '[]',
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
-- Roles a source had (Discord's), with who had them, kept so roles can be
-- made from them later; person is the source's id, account the match.
CREATE TABLE IF NOT EXISTS srv_smelter_roles(
    source TEXT NOT NULL,
    scope TEXT NOT NULL,
    role TEXT NOT NULL,
    name TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL DEFAULT 0,
    members TEXT NOT NULL DEFAULT '[]',
    job TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY(source, scope, role)
);
CREATE TABLE IF NOT EXISTS srv_smelter_uploads(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// The biggest file one import reads (an upload, or a file on the server).
pub const MAX_FILE: u64 = 2 << 30;
/// The biggest CSV or JSON read whole.
const MAX_TEXT: u64 = 256 << 20;
/// Items (posts) in one import, at most.
const MAX_ITEMS: usize = 200_000;
/// Uploads kept for a day, then deleted.
const UPLOAD_TTL: i64 = 24 * 3_600_000;
/// Uploads one account may have at once.
const MAX_UPLOADS: i64 = 5;
/// Items written per turn of the store.
const BATCH: usize = 25;
/// Errors kept per job.
const MAX_ERRORS: usize = 100;

// MARK: requests

/// Overrides for the plan the preview showed.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Mapping {
    /// Container id or name → a space id, `"new"` or `"skip"`.
    #[serde(default)]
    pub spaces: HashMap<String, String>,
    /// Person id, name or email → a handle or account id; `""` keeps them as text.
    #[serde(default)]
    pub people: HashMap<String, String>,
    /// Source status → `todo`, `doing`, `done` or `cancelled`.
    #[serde(default)]
    pub statuses: HashMap<String, String>,
    /// Kintone: which field is the title, body, assignee and due date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<crate::tongs::kintone::FieldMap>,
    /// Add matched people to spaces the import creates (default true).
    #[serde(default)]
    pub add_members: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Req {
    pub source: String,
    #[serde(default)]
    pub space: Option<String>,
    /// An upload id (`up_…`), or for server admins an absolute path on the server.
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    /// A tongs or Basecamp connection whose token to use.
    #[serde(default)]
    pub connection: Option<String>,
    /// Jira: the token's email and site. Kintone: the site.
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    /// Trello: the API key.
    #[serde(default)]
    pub key: Option<String>,
    /// Basecamp: the account number.
    #[serde(default)]
    pub account: Option<String>,
    /// For tests: another API address (http://127.0.0.1 in debug builds).
    #[serde(default)]
    pub base: Option<String>,
    /// Slack: the workspace's address (https://acme.slack.com), for links.
    #[serde(default)]
    pub team_url: Option<String>,
    #[serde(default)]
    pub mapping: Mapping,
}

impl Req {
    /// What a job keeps of its request: never the token.
    fn public(&self) -> Value {
        let mut v = json!({"source": self.source});
        for (k, x) in [
            ("space", &self.space),
            ("file", &self.file),
            ("project", &self.project),
            ("connection", &self.connection),
            ("site", &self.site),
            ("team_url", &self.team_url),
        ] {
            if let Some(x) = x {
                v[k] = json!(x);
            }
        }
        if let Ok(m) = serde_json::to_value(&self.mapping) {
            v["mapping"] = m;
        }
        v
    }
}

fn source_of(s: &str) -> Result<Source> {
    Source::parse(s).with_context(|| {
        format!(
            "invalid: source is one of {}",
            Source::ALL.map(|x| x.id()).join(", ")
        )
    })
}

// MARK: who may

fn can_manage(s: &Store, space: &str, account: &str) -> Result<bool> {
    Ok(
        matches!(s.role(space, account)?.as_deref(), Some("owner" | "admin"))
            || db::is_admin(s, account)?,
    )
}

/// Server admins, and admins of at least one space.
fn may_import(s: &Store, account: &str) -> Result<bool> {
    Ok(db::is_admin(s, account)?
        || s.conn()
            .prepare("SELECT 1 FROM members WHERE account = ?1 AND role IN ('owner', 'admin')")?
            .exists([account])?)
}

/// Anyone may bring in their own Discord direct messages (a data
/// package): people, not agents. Whether the file is such a package is
/// checked once it's read ([`plan`]).
fn may_import_own(s: &Store, account: &str, source: Option<&str>) -> Result<bool> {
    Ok(may_import(s, account)?
        || (source.is_none_or(|x| x.eq_ignore_ascii_case("discord"))
            && s.account(account)?.is_some_and(|a| !a.agent)))
}

// MARK: uploads

fn dir(srv: &crate::Server) -> PathBuf {
    match &srv.config.data_dir {
        Some(d) => d.join("smelter"),
        None => std::env::temp_dir().join(format!(
            "blastfurnace-smelter-{}",
            &srv.bot.key.public().id()[..12.min(srv.bot.key.public().id().len())]
        )),
    }
}

fn upload_path(srv: &crate::Server, id: &str) -> Result<PathBuf> {
    ensure!(
        id.starts_with("up_")
            && id.len() < 64
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid: no such upload"
    );
    Ok(dir(srv).join(id))
}

fn make_dir(srv: &crate::Server) -> Result<()> {
    let d = dir(srv);
    std::fs::create_dir_all(&d)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn upload_new(srv: &Shared, account: &str, bytes: &[u8]) -> Result<Value> {
    srv.with_store(|s| {
        ensure!(
            may_import_own(s, account, None)?,
            "forbidden: space admins and server admins import"
        );
        let n: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_smelter_uploads WHERE account = ?1",
            [account],
            |r| r.get(0),
        )?;
        ensure!(
            n < MAX_UPLOADS,
            "slow down: you have {n} uploads waiting; delete one or let an import finish"
        );
        Ok(())
    })?;
    make_dir(srv)?;
    let id = new_id("up");
    let path = upload_path(srv, &id)?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(&path)?.write_all(bytes)?;
    let size = bytes.len() as i64;
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_smelter_uploads(id, account, size, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, account, size, now_ms()],
        )?;
        Ok(())
    })?;
    Ok(json!({"upload": id, "size": size}))
}

fn upload_owner(s: &Store, id: &str) -> Result<(String, i64)> {
    s.conn()
        .query_row(
            "SELECT account, size FROM srv_smelter_uploads WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("not found: no such upload")
}

fn upload_more(srv: &Shared, account: &str, id: &str, offset: u64, bytes: &[u8]) -> Result<Value> {
    let path = upload_path(srv, id)?;
    let (owner, size) = srv.with_store(|s| upload_owner(s, id))?;
    ensure!(owner == account, "not found: no such upload");
    if offset + (bytes.len() as u64) == size as u64 {
        // A piece sent again after its answer was lost.
        return Ok(json!({"upload": id, "size": size}));
    }
    ensure!(
        offset == size as u64,
        "invalid: offset is {size}, the bytes received so far"
    );
    let total = size as u64 + bytes.len() as u64;
    ensure!(
        total <= MAX_FILE,
        "too big: an import file is at most {} bytes",
        MAX_FILE
    );
    let mut f = std::fs::OpenOptions::new().append(true).open(&path)?;
    f.write_all(bytes)?;
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_smelter_uploads SET size = ?2 WHERE id = ?1",
            params![id, total as i64],
        )?;
        Ok(())
    })?;
    Ok(json!({"upload": id, "size": total}))
}

fn upload_delete(srv: &Shared, account: &str, id: &str) -> Result<()> {
    let path = upload_path(srv, id)?;
    srv.with_store(|s| {
        let (owner, _) = upload_owner(s, id)?;
        ensure!(
            owner == account || db::is_admin(s, account)?,
            "not found: no such upload"
        );
        s.conn()
            .execute("DELETE FROM srv_smelter_uploads WHERE id = ?1", [id])?;
        Ok(())
    })?;
    let _ = std::fs::remove_file(path);
    Ok(())
}

/// The file a request names: an upload of the account's own, or (server
/// admins) a regular file on the server, not a link.
fn file_path(srv: &Shared, account: &str, f: &str) -> Result<PathBuf> {
    let f = f.trim();
    if f.starts_with("up_") {
        let path = upload_path(srv, f)?;
        let (owner, _) = srv.with_store(|s| upload_owner(s, f))?;
        ensure!(owner == account, "not found: no such upload");
        return Ok(path);
    }
    ensure!(
        srv.with_store(|s| db::is_admin(s, account))?,
        "forbidden: only server admins import from a path on the server; upload the file instead"
    );
    let p = PathBuf::from(f);
    ensure!(p.is_absolute(), "invalid: a server path is absolute");
    let m = std::fs::symlink_metadata(&p).with_context(|| format!("not found: {f}"))?;
    ensure!(m.is_file(), "invalid: {f} isn't a regular file");
    ensure!(
        m.len() <= MAX_FILE,
        "too big: an import file is at most {MAX_FILE} bytes"
    );
    Ok(p)
}

// MARK: reading sources

fn read_file(src: Source, path: &std::path::Path, team: Option<&str>) -> Result<Bundle> {
    let mut f = std::fs::File::open(path).context("not found: the import file")?;
    let len = f.metadata()?.len();
    ensure!(
        len <= MAX_FILE,
        "too big: an import file is at most {MAX_FILE} bytes"
    );
    let mut head = [0u8; 4];
    let n = f.read(&mut head)?;
    f.seek(SeekFrom::Start(0))?;
    let is_zip = n == 4 && head[..2] == *b"PK";
    let r = std::io::BufReader::new(f);
    let b = match src {
        Source::Slack => {
            ensure!(is_zip, "invalid: a Slack export is a ZIP file");
            slack::read(zip::Archive::open(r, zip::Limits::default())?, team)?
        }
        Source::Discord => {
            if is_zip {
                discord::read(zip::Archive::open(r, zip::Limits::default())?)?
            } else {
                ensure!(len <= MAX_TEXT, "too big: the file is over {MAX_TEXT} bytes");
                let mut v = Vec::with_capacity(len as usize);
                r.take(MAX_TEXT).read_to_end(&mut v)?;
                discord::read_files(vec![("export.json".into(), v)], &HashSet::new())?
            }
        }
        Source::Basecamp => bail!(
            "invalid: Basecamp's export is web pages; import through the API (connection, or token and account)"
        ),
        _ => {
            let want = if src == Source::Trello { ".json" } else { ".csv" };
            let bytes = sheets_in(path, want, 1)?.swap_remove(0);
            let text = String::from_utf8_lossy(&bytes);
            match src {
                Source::Trello => trello::read(
                    &serde_json::from_str(&text)
                        .context("invalid: a Trello export is the board's JSON")?,
                )?,
                Source::Jira => sheets::jira(&text)?,
                Source::Asana => sheets::asana(&text)?,
                Source::Linear => sheets::linear(&text)?,
                Source::ClickUp => sheets::clickup(&text)?,
                Source::Monday => sheets::monday(&text)?,
                Source::Slack | Source::Discord | Source::Basecamp | Source::Kintone => {
                    unreachable!()
                }
            }
        }
    };
    Ok(b)
}

/// The `.csv` or `.json` files (`want`) at a path: the file itself, or those
/// of a ZIP, at least one and `most` of them.
fn sheets_in(path: &std::path::Path, want: &str, most: usize) -> Result<Vec<Vec<u8>>> {
    let mut f = std::fs::File::open(path).context("not found: the import file")?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 2];
    let is_zip = f.read(&mut head)? == 2 && head == *b"PK";
    f.seek(SeekFrom::Start(0))?;
    let r = std::io::BufReader::new(f);
    if is_zip {
        let mut a = zip::Archive::open(r, zip::Limits::default())?;
        let list: Vec<_> = a
            .entries
            .iter()
            .filter(|e| e.name.to_ascii_lowercase().ends_with(want))
            .take(most)
            .cloned()
            .collect();
        ensure!(!list.is_empty(), "invalid: the ZIP has no {want} file");
        return list.iter().map(|e| a.read(e)).collect();
    }
    ensure!(
        len <= MAX_TEXT,
        "too big: the file is over {MAX_TEXT} bytes"
    );
    let mut v = Vec::with_capacity(len as usize);
    r.take(MAX_TEXT).read_to_end(&mut v)?;
    Ok(vec![v])
}

/// Reads the source a request names: the file, or the tool's API. Answers
/// the bundle, for a connection its space, and for Kintone's API what to
/// fetch attachments with. `all` is off for a preview.
async fn read(
    srv: &Shared,
    actor: &str,
    req: &Req,
    all: bool,
) -> Result<(Bundle, Option<String>, Option<crate::tongs::Api>)> {
    let src = source_of(&req.source)?;
    let mut api = None;
    let (b, space) = if let Some(f) = req.file.as_deref().filter(|f| !f.trim().is_empty()) {
        let path = file_path(srv, actor, f)?;
        let team = req.team_url.clone().filter(|t| t.starts_with("https://"));
        let (srv2, req2) = (srv.clone(), req.clone());
        let b = blocking(move || {
            if src == Source::Kintone {
                return kintone::read_csv(&srv2, &req2, sheets_in(&path, ".csv", 3)?);
            }
            read_file(src, &path, team.as_deref())
        })
        .await
        .map_err(|e| anyhow!(e.1))?;
        (b, None)
    } else {
        match src {
            Source::Discord => bail!(
                "invalid: a Discord import needs an export (file): DiscordChatExporter's JSON, one file or a ZIP of them"
            ),
            Source::Slack => bail!(
                "invalid: a Slack import needs the workspace export (file); the Slack bridge's backfill reads recent history"
            ),
            Source::Basecamp => {
                if let Some(c) = &req.connection {
                    check_connection(srv, actor, "srv_basecamp", c)?;
                }
                let (space, recs) = crate::basecamp::history(
                    srv,
                    req.connection.as_deref(),
                    req.token.as_deref(),
                    req.account.as_deref(),
                    req.base.as_deref(),
                )
                .await?;
                (api::from_basecamp(recs), space)
            }
            Source::Kintone => {
                if let Some(c) = &req.connection {
                    check_connection(srv, actor, "srv_tongs", c)?;
                }
                let (b, space, a) = kintone::read(srv, req, all).await?;
                api = Some(a);
                (b, space)
            }
            _ => {
                let tool = src.tool().context("unknown tool")?;
                let (space, h) = match &req.connection {
                    Some(c) => {
                        check_connection(srv, actor, "srv_tongs", c)?;
                        let (space, h) = crate::tongs::history_of_connection(srv, c).await?;
                        ensure!(
                            h.tool == tool,
                            "invalid: that connection is to {}, not {}",
                            h.tool.name(),
                            src.name()
                        );
                        (Some(space), h)
                    }
                    None => {
                        let add = crate::tongs::AddReq {
                            space: req.space.clone().unwrap_or_default(),
                            tool: src.id().into(),
                            name: None,
                            project: req.project.clone(),
                            token: req
                                .token
                                .clone()
                                .context("invalid: an API import needs token (or connection), or an export file")?,
                            email: req.email.clone(),
                            site: req.site.clone(),
                            key: req.key.clone(),
                            base: req.base.clone(),
                            ..Default::default()
                        };
                        (None, crate::tongs::history_with_token(&add).await?)
                    }
                };
                (api::from_history(h), space)
            }
        }
    };
    ensure!(
        b.items.len() <= MAX_ITEMS,
        "too big: {} items; one import takes at most {MAX_ITEMS}",
        b.items.len()
    );
    Ok((b, space, api))
}

fn check_connection(srv: &Shared, actor: &str, table: &str, id: &str) -> Result<()> {
    srv.with_store(|s| {
        let space: String = s
            .conn()
            .query_row(
                &format!("SELECT space FROM {table} WHERE id = ?1"),
                [id],
                |r| r.get(0),
            )
            .optional()?
            .context("not found: no such connection")?;
        ensure!(
            can_manage(s, &space, actor)?,
            "forbidden: space admins import through their connections"
        );
        Ok(())
    })
}

// MARK: the import map

fn map_get(
    s: &Store,
    src: &str,
    scope: &str,
    kind: &str,
    id: &str,
) -> Result<Option<(String, String, Option<String>)>> {
    Ok(s.conn()
        .query_row(
            "SELECT m.space, m.post, m.comment FROM srv_smelter_map m
             LEFT JOIN posts p ON p.id = m.post
             WHERE m.source = ?1 AND m.scope = ?2 AND m.kind = ?3 AND m.old_id = ?4
               AND (m.kind = 'container' OR (p.id IS NOT NULL AND p.deleted = 0))",
            params![src, scope, kind, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn map_set(
    s: &Store,
    src: &str,
    scope: &str,
    kind: &str,
    id: &str,
    key: Option<&str>,
    space: &str,
    post: &str,
    comment: Option<&str>,
    task: Option<&str>,
    job: &str,
) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_smelter_map(source, scope, kind, old_id, old_key, space, post, comment, task, job, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(source, scope, kind, old_id) DO UPDATE SET old_key = excluded.old_key, space = excluded.space,
           post = excluded.post, comment = excluded.comment, task = excluded.task, job = excluded.job, at = excluded.at",
        params![src, scope, kind, id, key, space, post, comment, task, job, now_ms()],
    )?;
    Ok(())
}

/// A comment's text as a key, so a connector that reads the same comment
/// under another id (a CSV has none) knows it.
pub fn text_key(body: &str) -> String {
    use sha2::Digest;
    let norm = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    format!(
        "text:{}",
        hex::encode(&sha2::Sha256::digest(norm.as_bytes())[..12])
    )
}

/// The post (and comment) an import made in `space` for a source's item or
/// comment, by its id or key: so a live connector connected afterwards
/// carries on with it. Answers (post, comment).
pub(crate) fn adopt(
    s: &Store,
    source: &str,
    kind: &str,
    id: &str,
    key: Option<&str>,
    space: &str,
) -> Result<Option<(String, Option<String>)>> {
    let tk = if kind == "comment" {
        None
    } else {
        key.map(str::to_string)
    };
    let found: Option<(String, Option<String>)> = s
        .conn()
        .query_row(
            "SELECT m.post, m.comment FROM srv_smelter_map m JOIN posts p ON p.id = m.post AND p.deleted = 0
             WHERE m.source = ?1 AND m.kind = ?2 AND m.space = ?5
               AND (m.old_id = ?3 OR (?4 IS NOT NULL AND m.old_key = ?4)) LIMIT 1",
            params![source, kind, id, tk, space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if found.is_some() || kind != "comment" {
        return Ok(found);
    }
    // A comment imported without the tool's id: known by its text.
    let Some(text) = key else { return Ok(None) };
    Ok(s.conn()
        .query_row(
            "SELECT m.post, m.comment FROM srv_smelter_map m JOIN posts p ON p.id = m.post AND p.deleted = 0
             WHERE m.source = ?1 AND m.kind = 'comment' AND m.space = ?3 AND m.old_key = ?2 LIMIT 1",
            params![source, text_key(text), space],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// A Slack message (`channel:ts`) imported from an export: (post, comment).
pub(crate) fn imported_slack(s: &Store, key: &str) -> Result<Option<(String, Option<String>)>> {
    Ok(s.conn()
        .query_row(
            "SELECT m.post, m.comment FROM srv_smelter_map m JOIN posts p ON p.id = m.post AND p.deleted = 0
             WHERE m.source = 'slack' AND m.kind IN ('item', 'comment') AND m.old_id = ?1 LIMIT 1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// An item a live connector already made a post of, in any space.
fn live_post(s: &Store, src: Source, id: &str) -> Result<Option<String>> {
    if let Some(tool) = src.tool() {
        return crate::tongs::linked_post(s, tool, id);
    }
    let kinds = match src {
        Source::Slack => "'slack_post', 'slack_post_out'",
        Source::Basecamp => "'bc_todo', 'bc_message'",
        _ => return Ok(None),
    };
    Ok(s.conn()
        .query_row(
            &format!(
                "SELECT l.post FROM srv_forge_links l JOIN posts p ON p.id = l.post AND p.deleted = 0
                 WHERE l.kind IN ({kinds}) AND l.key = ?1 LIMIT 1"
            ),
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// A comment a live connector already brought in, on `post`.
fn live_comment(s: &Store, src: Source, id: &str, post: &str) -> Result<bool> {
    let kinds = match src {
        Source::Slack => "'slack_comment', 'slack_comment_out'",
        Source::Basecamp => "'bc_comment'",
        _ => "'tg_comment'",
    };
    Ok(s.conn()
        .prepare(&format!(
            "SELECT 1 FROM srv_forge_links WHERE kind IN ({kinds}) AND key = ?1 AND post = ?2"
        ))?
        .exists(params![id, post])?)
}

// MARK: planning

#[derive(Debug, Clone, PartialEq)]
enum Target {
    /// An existing space; `label` puts the container's name on tasks.
    Space {
        id: String,
        name: String,
        label: bool,
        furnace: bool,
    },
    New {
        name: String,
    },
    /// A direct message with these accounts (the importer among them):
    /// the one there is with exactly them and @furnace, or a new one.
    Dm {
        name: String,
        members: Vec<String>,
        existing: Option<String>,
    },
    Skip,
    Missing,
}

#[derive(Debug, Clone)]
struct Matched {
    account: String,
    handle: String,
    by: &'static str,
}

struct Plan {
    spaces: BTreeMap<String, Target>,
    /// Person id → account.
    people: HashMap<String, Matched>,
    statuses: HashMap<String, TaskStatus>,
    add_members: bool,
    problems: Vec<String>,
}

impl Plan {
    fn account(&self, who: &str) -> Option<&Matched> {
        self.people.get(who)
    }

    fn status(&self, it: &Item, t: &model::Task) -> TaskStatus {
        if t.cancelled {
            return TaskStatus::Cancelled;
        }
        match self.statuses.get(&t.status.to_lowercase()) {
            Some(s) => *s,
            None => {
                let named = model::status_of(&t.status, t.done, false);
                // The tool's own category, where it has one; Jira's has no
                // place for "Won't do" but done.
                match it
                    .pm
                    .as_ref()
                    .and_then(|p| model::parse_status(&p.category))
                {
                    Some(TaskStatus::Done) if named == TaskStatus::Cancelled => named,
                    Some(c) => c,
                    None => named,
                }
            }
        }
    }
}

fn space_name(s: &Store, id: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row("SELECT name FROM spaces WHERE id = ?1", [id], |r| r.get(0))
        .optional()?)
}

fn account_of(s: &Store, v: &str) -> Result<Option<(String, String)>> {
    let v = v.trim().trim_start_matches('@');
    let a = match s.account(v)? {
        Some(a) => Some(a),
        None => s.account_by_handle(v)?,
    };
    Ok(a.map(|a| (a.id, a.handle)))
}

fn plan(s: &Store, bot: &str, actor: &str, req: &Req, b: &Bundle) -> Result<Plan> {
    let admin = db::is_admin(s, actor)?;
    ensure!(
        b.owner.is_some() || may_import(s, actor)?,
        "forbidden: space admins and server admins import; anyone may import their own Discord data package"
    );
    if let Some(sp) = &req.space {
        ensure!(space_name(s, sp)?.is_some(), "not found: no such space");
        ensure!(
            can_manage(s, sp, actor)?,
            "forbidden: space admins import into their spaces"
        );
    }
    let mut problems = vec![];
    let mut spaces = BTreeMap::new();
    let existing = |id: &str, label: bool| -> Result<Target> {
        Ok(Target::Space {
            id: id.to_string(),
            name: space_name(s, id)?.unwrap_or_default(),
            label,
            furnace: s.role(id, bot)?.is_some(),
        })
    };
    for c in &b.containers {
        let over = req
            .mapping
            .spaces
            .get(&c.id)
            .or_else(|| req.mapping.spaces.get(&c.name));
        let made = map_get(s, b.source.id(), &b.scope, "container", &c.id)?
            .map(|m| m.0)
            .filter(|sp| space_name(s, sp).ok().flatten().is_some());
        let t = match over.map(|o| o.trim()) {
            None if made.is_none() && b.dms.contains_key(&c.id) => Target::Dm {
                name: c.name.clone(),
                members: vec![],
                existing: None,
            },
            Some("skip") => Target::Skip,
            Some("new") => match made {
                Some(sp) => existing(&sp, false)?,
                None => {
                    ensure!(
                        admin,
                        "forbidden: only server admins make spaces in an import"
                    );
                    Target::New {
                        name: c.name.clone(),
                    }
                }
            },
            Some(sp) => {
                ensure!(
                    space_name(s, sp)?.is_some(),
                    "not found: no space {sp} (for {})",
                    c.name
                );
                ensure!(
                    can_manage(s, sp, actor)?,
                    "forbidden: space admins import into their spaces"
                );
                existing(sp, false)?
            }
            None => {
                if let Some(sp) = made {
                    existing(&sp, false)?
                } else if let Some(sp) = &req.space {
                    existing(sp, b.containers.len() > 1 && !b.source.is_chat())?
                } else {
                    let same: Vec<String> = s
                        .conn()
                        .prepare(
                            "SELECT id FROM spaces WHERE lower(name) = lower(?1) AND archived = 0",
                        )?
                        .query_map([c.name.trim()], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    match same
                        .into_iter()
                        .find(|sp| can_manage(s, sp, actor).unwrap_or(false))
                    {
                        Some(sp) => existing(&sp, false)?,
                        None if admin => Target::New {
                            name: c.name.clone(),
                        },
                        None => Target::Missing,
                    }
                }
            }
        };
        match &t {
            Target::Missing => problems.push(format!(
                "pick a space for {} (space, or mapping.spaces)",
                c.name
            )),
            Target::Space {
                furnace: false,
                name,
                ..
            } => problems.push(format!(
                "add @furnace to {name} as an agent first; it signs the imported posts"
            )),
            _ => {}
        }
        spaces.insert(c.id.clone(), t);
    }
    let mut people = HashMap::new();
    for p in &b.people {
        // A data package's owner is the person importing it.
        if b.owner.as_deref() == Some(p.id.as_str()) {
            let handle = s.account(actor)?.map(|a| a.handle).unwrap_or_default();
            people.insert(
                p.id.clone(),
                Matched {
                    account: actor.to_string(),
                    handle,
                    by: "owner",
                },
            );
            continue;
        }
        let over = [Some(&p.id), Some(&p.name), p.email.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|k| req.mapping.people.get(k));
        let m = match over {
            Some(v) if v.trim().is_empty() => None,
            Some(v) => {
                let (account, handle) = account_of(s, v)?
                    .with_context(|| format!("invalid: no account {v} (for {})", p.name))?;
                Some(Matched {
                    account,
                    handle,
                    by: "mapping",
                })
            }
            None => auto_match(s, p)?,
        };
        if let Some(m) = m {
            people.insert(p.id.clone(), m);
        }
    }
    // Direct messages: with the people matched to accounts; the one
    // there is already (with @furnace, which signs) or a new one.
    for (cid, t) in spaces.iter_mut() {
        let Target::Dm {
            members, existing, ..
        } = t
        else {
            continue;
        };
        let mut m: Vec<String> = vec![actor.to_string()];
        for o in b.dms.get(cid).into_iter().flatten() {
            if let Some(x) = people.get(o) {
                if !m.contains(&x.account) {
                    m.push(x.account.clone());
                }
            }
        }
        m.sort();
        let mut want = m.clone();
        want.push(bot.to_string());
        want.sort();
        let dms: Vec<String> = s
            .conn()
            .prepare(
                "SELECT s.id FROM spaces s JOIN members me ON me.space = s.id AND me.account = ?1
                 WHERE s.kind = 'dm' AND s.archived = 0",
            )?
            .query_map([actor], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for d in dms {
            let mut have: Vec<String> = s
                .conn()
                .prepare("SELECT account FROM members WHERE space = ?1")?
                .query_map([&d], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            have.sort();
            if have == want {
                *existing = Some(d);
                break;
            }
        }
        *members = m;
    }
    if b.owner.is_some() && !admin {
        // Someone's own package makes only direct messages, or goes into
        // spaces they manage (checked above).
        for (cid, t) in &spaces {
            ensure!(
                !matches!(t, Target::New { .. }),
                "forbidden: only server admins make spaces in an import ({cid})"
            );
        }
    }
    let mut statuses = HashMap::new();
    for (k, v) in &req.mapping.statuses {
        let st = model::parse_status(v).with_context(|| {
            format!("invalid: status {k} maps to todo, doing, done or cancelled")
        })?;
        statuses.insert(k.to_lowercase(), st);
    }
    Ok(Plan {
        spaces,
        people,
        statuses,
        add_members: req.mapping.add_members.unwrap_or(true),
        problems,
    })
}

/// A person matched to an account: by email (people who linked Slack), by
/// their exact name, or by their username as a handle; only when it's one
/// person, never an agent.
fn auto_match(s: &Store, p: &model::Person) -> Result<Option<Matched>> {
    let person = |id: String, by| -> Result<Option<Matched>> {
        Ok(s.account(&id)?.filter(|a| !a.agent).map(|a| Matched {
            account: a.id,
            handle: a.handle,
            by,
        }))
    };
    if let Some(e) = p.email.as_deref().filter(|e| e.contains('@')) {
        let by_mail: Option<String> = s
            .conn()
            .query_row(
                "SELECT account FROM srv_slack_users WHERE lower(email) = lower(?1) AND account IS NOT NULL LIMIT 1",
                [e.trim()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(a) = by_mail {
            return person(a, "email");
        }
    }
    if !p.name.trim().is_empty() {
        let same: Vec<String> = s
            .conn()
            .prepare("SELECT id FROM accounts WHERE lower(name) = lower(?1) AND agent = 0 LIMIT 2")?
            .query_map([p.name.trim()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if same.len() == 1 {
            return person(same[0].clone(), "name");
        }
    }
    if let Some(h) = p.handle.as_deref().filter(|h| !h.is_empty()) {
        if let Some(a) = s.account_by_handle(h)? {
            return person(a.id, "handle");
        }
    }
    Ok(None)
}

/// The source's roles, with members as people (and their accounts when
/// matched), for mapping to roles later.
fn roles_json(b: &Bundle, p: &Plan) -> Value {
    json!(b
        .roles
        .iter()
        .map(|r| {
            let members: Vec<Value> = r
                .members
                .iter()
                .map(|m| {
                    let a = p.people.get(m);
                    json!({"id": m, "name": b.name_of(m), "account": a.map(|a| a.account.clone()),
                           "handle": a.map(|a| a.handle.clone())})
                })
                .collect();
            json!({"id": r.id, "name": r.name, "color": r.color, "position": r.position, "members": members})
        })
        .collect::<Vec<_>>())
}

fn preview_json(s: &Store, b: &Bundle, p: &Plan) -> Result<Value> {
    let mut per: HashMap<&str, usize> = HashMap::new();
    for it in &b.items {
        *per.entry(&it.container).or_default() += 1;
    }
    let spaces: Vec<Value> = b
        .containers
        .iter()
        .map(|c| {
            let t = match p.spaces.get(&c.id) {
                Some(Target::Space {
                    id,
                    name,
                    label,
                    furnace,
                }) => json!({"space": id, "name": name, "as_label": label, "furnace": furnace}),
                Some(Target::New { name }) => json!({"new": true, "name": name}),
                Some(Target::Dm { name, members, existing }) => json!({"dm": true, "name": name,
                    "members": members, "space": existing, "new": existing.is_none()}),
                Some(Target::Skip) => json!({"skip": true}),
                _ => json!({"missing": true}),
            };
            json!({"container": model::container_json(c, per.get(c.id.as_str()).copied().unwrap_or(0)), "target": t})
        })
        .collect();
    let people: Vec<Value> = b
        .people
        .iter()
        .map(|x| {
            let m = p.people.get(&x.id);
            json!({"id": x.id, "name": x.name, "email": x.email,
                   "account": m.map(|m| m.account.clone()), "handle": m.map(|m| m.handle.clone()),
                   "matched_by": m.map(|m| m.by)})
        })
        .collect();
    let mut st: BTreeMap<(String, &'static str), usize> = BTreeMap::new();
    let mut tasks = 0;
    for it in &b.items {
        if let Some(t) = &it.task {
            tasks += 1;
            *st.entry((t.status.clone(), model::status_str(p.status(it, t))))
                .or_default() += 1;
        }
    }
    let statuses: Vec<Value> = st
        .into_iter()
        .map(|((s, t), n)| json!({"status": s, "task": t, "items": n}))
        .collect();
    let mut done = 0;
    for it in &b.items {
        if map_get(s, b.source.id(), &b.scope, "item", &it.id)?.is_some()
            || live_post(s, b.source, &it.id)?.is_some()
        {
            done += 1;
        }
    }
    let mut v = json!({
        "source": b.source.id(),
        "counts": {
            "containers": b.containers.len(),
            "items": b.items.len(),
            "tasks": tasks,
            "comments": b.comments(),
            "people": b.people.len(),
            "people_matched": p.people.len(),
            "reactions": b.items.iter().map(|i| i.reactions.len() + i.comments.iter().map(|c| c.reactions.len()).sum::<usize>()).sum::<usize>(),
            "files": b.items.iter().map(|i| i.files.len() + i.comments.iter().map(|c| c.files.len()).sum::<usize>()).sum::<usize>(),
            "already_imported": done,
            "roles": b.roles.len(),
            "pinned": b.items.iter().filter(|i| i.pinned).count(),
        },
        "spaces": spaces,
        "people": people,
        "statuses": statuses,
        "roles": roles_json(b, p),
        "warnings": b.warnings,
        "problems": p.problems,
        "ready": p.problems.is_empty(),
    });
    for (k, x) in b.more.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    if b.source == Source::Kintone {
        kintone::say_readers(s, &mut v)?;
    }
    Ok(v)
}

pub async fn preview(srv: &Shared, actor: &str, req: &Req) -> Result<Value> {
    source_of(&req.source)?;
    ensure!(
        srv.with_store(|s| may_import_own(s, actor, Some(&req.source)))?,
        "forbidden: space admins and server admins import"
    );
    let (b, conn_space, _) = read(srv, actor, req, false).await?;
    let mut req = req.clone();
    if req.space.is_none() {
        req.space = conn_space;
    }
    let (srv2, actor) = (srv.clone(), actor.to_string());
    blocking(move || {
        srv2.with_store(|s| {
            let p = plan(s, &srv2.bot.account, &actor, &req, &b)?;
            preview_json(s, &b, &p)
        })
    })
    .await
    .map_err(|e| anyhow!(e.1))
}

// MARK: writing

#[derive(Debug, Default, Clone, Serialize)]
struct Counts {
    items_total: usize,
    items_done: usize,
    posts: usize,
    comments: usize,
    tasks: usize,
    reactions: usize,
    skipped: usize,
    comments_skipped: usize,
    spaces_created: usize,
    members_added: usize,
    /// Files from the export attached.
    files: usize,
    /// Files that stayed in the source (too big, or not given).
    #[serde(skip_serializing_if = "is_zero")]
    files_skipped: usize,
    errors: usize,
    /// What was left out and why; a job answers them beside its counts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

struct W<'a> {
    srv: &'a crate::Server,
    s: &'a mut Store,
    bot: &'a db::Bot,
    b: &'a Bundle,
    p: &'a Plan,
    job: &'a str,
    n: &'a mut Counts,
}

fn apply(s: &mut Store, bot: &db::Bot, space: &str, op: Op) -> Result<()> {
    let ev = Event::new(space, &bot.account, &bot.key.public().id(), op).sign(&bot.key);
    s.host_apply(&ev)?;
    Ok(())
}

fn title_ok(t: &str, or: &str) -> String {
    let t = t.trim();
    let t = if t.is_empty() { or.trim() } else { t };
    let t = if t.is_empty() { "(untitled)" } else { t };
    clip(t, 290)
}

impl W<'_> {
    fn src(&self) -> &'static str {
        self.b.source.id()
    }

    /// A person for text: their name, and handle when they match an account.
    fn who(&self, who: &str) -> String {
        if who.is_empty() {
            return String::new();
        }
        let name = self.b.name_of(who);
        match self.p.account(who) {
            Some(m) => format!("{name} (@{})", m.handle),
            None => name,
        }
    }

    fn container_name(&self, it: &Item) -> String {
        self.b
            .containers
            .iter()
            .find(|c| c.id == it.container)
            .map(|c| {
                if self.b.source.is_chat() {
                    format!("#{}", c.name)
                } else {
                    c.name.clone()
                }
            })
            .unwrap_or_default()
    }

    fn clean(&self, t: &str) -> String {
        crate::guard::inbound(self.s, t)
    }

    #[allow(clippy::too_many_arguments)]
    fn card(
        &self,
        title: String,
        within: &str,
        author: &str,
        created: i64,
        link: &str,
        key: Option<&str>,
        extra: &[(&str, String)],
    ) -> Card {
        let mut fields = vec![];
        let mut add = |l: &str, v: String| {
            if !v.trim().is_empty() {
                fields.push(CardField {
                    label: l.into(),
                    value: clip(v.trim(), 300),
                })
            }
        };
        let src = if within.is_empty() {
            self.b.source.name().to_string()
        } else {
            format!("{} {within}", self.b.source.name())
        };
        add("Source", src);
        add("Original author", self.who(author));
        add("Original date", model::when(created));
        add("Link", link.to_string());
        add("Key", key.unwrap_or("").to_string());
        for (l, v) in extra {
            add(l, v.clone());
        }
        for f in &mut fields {
            f.value = self.clean(&f.value);
        }
        Card {
            kind: "imported".into(),
            title: clip(&self.clean(&title), 200),
            fields,
            actions: vec![],
        }
    }

    fn files_text(files: &[(String, String)]) -> String {
        if files.is_empty() {
            return String::new();
        }
        let mut t = String::from("\n\n**Files:**");
        for (n, u) in files {
            t.push_str(&format!("\n- [{}]({u})", n.replace(['[', ']'], "")));
        }
        t
    }

    /// Attaches the files that came in the export for a message, signed
    /// by @furnace, which stores them. A file the server refuses (too big,
    /// a type it won't keep) stays listed in the text.
    fn attach_media(&mut self, space: &str, source_id: &str, target: &str) -> Result<()> {
        for (id, name, bytes) in &self.b.media {
            if id != source_id {
                continue;
            }
            let f = match crate::attachments::keep_bytes(
                self.srv,
                self.s,
                &self.bot.account,
                name,
                None,
                bytes,
            ) {
                Ok(f) => f,
                Err(_) => continue,
            };
            apply(
                self.s,
                self.bot,
                space,
                Op::Attach {
                    target: target.to_string(),
                    file: f,
                    on: true,
                },
            )?;
            self.n.files += 1;
        }
        Ok(())
    }

    fn react(&mut self, space: &str, target: &str, names: &[String]) -> Result<()> {
        let mut seen = HashSet::new();
        for n in names {
            // Slack's names, or an emoji itself (Discord's).
            let e: String = match crate::slack::text::emoji(n) {
                Some(e) => e.to_string(),
                None if !n.is_empty() && n.chars().count() <= 8 && !n.is_ascii() => n.clone(),
                None => continue,
            };
            if seen.insert(e.clone()) {
                apply(
                    self.s,
                    self.bot,
                    space,
                    Op::React {
                        target: target.to_string(),
                        emoji: e,
                        on: true,
                    },
                )?;
                self.n.reactions += 1;
            }
        }
        Ok(())
    }

    fn item(&mut self, space: &str, label: Option<&str>, it: &Item) -> Result<()> {
        let (src, scope) = (self.src(), self.b.scope.clone());
        let mut post = map_get(self.s, src, &scope, "item", &it.id)?.map(|m| m.1);
        if post.is_none() {
            if let Some(p) = live_post(self.s, self.b.source, &it.id)? {
                map_set(
                    self.s,
                    src,
                    &scope,
                    "item",
                    &it.id,
                    it.key.as_deref(),
                    space,
                    &p,
                    None,
                    None,
                    self.job,
                )?;
                post = Some(p);
            }
        }
        let post = match post {
            Some(p) => {
                self.n.skipped += 1;
                p
            }
            None => self.new_post(space, label, it)?,
        };
        for c in &it.comments {
            if map_get(self.s, src, &scope, "comment", &c.id)?.is_some()
                || live_comment(self.s, self.b.source, &c.id, &post)?
            {
                self.n.comments_skipped += 1;
                continue;
            }
            let author = self.who(&c.author);
            let mut body = self.clean(&c.body);
            if body.trim().is_empty() {
                body = "(no text)".into();
            }
            body.push_str(&Self::files_text(&c.files));
            body.push_str(&format!(
                "\n\n*— {} on {}, {}*",
                if author.is_empty() {
                    "Someone".into()
                } else {
                    author.clone()
                },
                self.b.source.name(),
                model::when(c.created)
            ));
            let link = if self.b.source == Source::Slack && !it.url.is_empty() {
                // A reply's own link, in its thread.
                crate::slack::text::permalink(
                    it.url.split("/archives/").next().unwrap_or(""),
                    &it.container,
                    c.id.rsplit(':').next().unwrap_or(""),
                    it.id.rsplit(':').next(),
                )
            } else {
                it.url.clone()
            };
            let card = self.card(
                format!("Comment from {}", self.b.source.name()),
                &self.container_name(it),
                &c.author,
                c.created,
                &link,
                None,
                &[],
            );
            let cid = new_id("c");
            apply(
                self.s,
                self.bot,
                space,
                Op::CommentCreate {
                    comment: cid.clone(),
                    post: post.clone(),
                    parent: None,
                    body: clip(&body, 60_000),
                    comment_kind: CommentKind::Comment,
                    anchor: None,
                    card: Some(card),
                },
            )?;
            map_set(
                self.s,
                src,
                &scope,
                "comment",
                &c.id,
                Some(&text_key(&c.body)),
                space,
                &post,
                Some(&cid),
                None,
                self.job,
            )?;
            self.n.comments += 1;
            let r = c.reactions.clone();
            self.react(space, &cid, &r)?;
            self.attach_media(space, &c.id, &cid)?;
        }
        if it.comments_read {
            let job = self.job;
            map_set(
                self.s, src, &scope, "read", &it.id, None, space, &post, None, None, job,
            )?;
        }
        Ok(())
    }

    fn new_post(&mut self, space: &str, label: Option<&str>, it: &Item) -> Result<String> {
        let src = self.src();
        let within = self.container_name(it);
        let author = self.who(&it.author);
        let title = title_ok(
            &self.clean(&it.title),
            &format!("From {}", self.b.source.name()),
        );
        let mut body = self.clean(&it.body);
        body.push_str(&Self::files_text(&it.files));
        let mut extra: Vec<(&str, String)> = it
            .extra
            .iter()
            .map(|(l, v)| (l.as_str(), v.clone()))
            .collect();
        let mut owner = None;
        if let Some(t) = &it.task {
            extra.push(("Status", t.status.clone()));
            let names: Vec<String> = t.assignees.iter().map(|a| self.b.name_of(a)).collect();
            extra.push(("Assignee", names.join(", ")));
            owner = t
                .assignees
                .iter()
                .filter_map(|a| self.p.account(a))
                .map(|m| m.account.clone())
                .find(|a| self.s.role(space, a).ok().flatten().is_some());
            if owner.is_none() && !names.is_empty() {
                body.push_str(&format!(
                    "\n\nAssigned in {} to {}.",
                    self.b.source.name(),
                    names.join(", ")
                ));
            }
        }
        let what = if it.task.is_some() {
            "created"
        } else {
            "posted"
        };
        let mut foot = format!("Imported from {}", self.b.source.name());
        if let Some(k) = &it.key {
            foot.push_str(&format!(" {k}"));
        }
        foot.push_str(&format!(":* *{what}"));
        if !author.is_empty() {
            foot.push_str(&format!(" by {author}"));
        }
        if !within.is_empty() {
            foot.push_str(&format!(" in {within}"));
        }
        foot.push_str(&format!(" on {}.", model::when(it.created)));
        body.push_str(&format!("\n\n---\n*{}*", self.clean(&foot)));
        let card = self.card(
            match &it.key {
                Some(k) => format!("Imported from {}: {k}", self.b.source.name()),
                None => format!("Imported from {}", self.b.source.name()),
            },
            &within,
            &it.author,
            it.created,
            &it.url,
            it.key.as_deref(),
            &extra,
        );
        let post = new_id("p");
        apply(
            self.s,
            self.bot,
            space,
            Op::PostCreate {
                post: post.clone(),
                title: title.clone(),
                body: clip(body.trim_start(), 60_000),
                post_type: if it.task.is_some() {
                    PostType::Request
                } else {
                    PostType::Discussion
                },
                no_bump: false,
                card: Some(card),
            },
        )?;
        self.n.posts += 1;
        self.attach_media(space, &it.id, &post)?;
        let mut task_id = None;
        let mut placing = None;
        if let Some(t) = &it.task {
            let status = self.p.status(it, t);
            let mut labels: Vec<String> = vec![];
            for l in label
                .into_iter()
                .map(str::to_string)
                .chain(it.labels.iter().cloned())
            {
                if let Some(l) = model::label(&self.clean(&l)) {
                    if !labels.contains(&l) && labels.len() < 20 {
                        labels.push(l);
                    }
                }
            }
            let tid = new_id("t");
            let given = labels.clone();
            apply(
                self.s,
                self.bot,
                space,
                Op::TaskSet {
                    task: tid.clone(),
                    post: post.clone(),
                    comment: None,
                    title: title.clone(),
                    owner,
                    due: t.due.as_deref().and_then(|d| crate::tongs::noon_ms(d).ok()),
                    status,
                    priority: model::priority_of(t.priority.as_deref()),
                    labels,
                    start: None,
                    milestone: None,
                    depends_on: None,
                    clear: vec![],
                    work: Default::default(),
                    estimate_minutes: None,
                },
            )?;
            self.n.tasks += 1;
            placing = it.pm.as_ref().map(|pm| (pm, status, given));
            if matches!(status, TaskStatus::Done | TaskStatus::Cancelled) {
                apply(
                    self.s,
                    self.bot,
                    space,
                    Op::PostSetState {
                        post: post.clone(),
                        state: PostState::Resolved,
                        answer: None,
                    },
                )?;
            }
            task_id = Some(tid);
        }
        map_set(
            self.s,
            src,
            &self.b.scope.clone(),
            "item",
            &it.id,
            it.key.as_deref(),
            space,
            &post,
            None,
            task_id.as_deref(),
            self.job,
        )?;
        let r = it.reactions.clone();
        self.react(space, &post, &r)?;
        if it.pinned {
            crate::chat::pin_as(self.s, space, &post, &self.bot.account)?;
        }
        // Last, so the item is known as imported whatever comes of it.
        if let Some((pm, status, labels)) = placing {
            self.place(space, &post, it, pm, status, &labels)?;
        }
        Ok(post)
    }
}

impl W<'_> {
    /// Puts an imported task in its sprint, under its epic or parent, with
    /// its fields and status, the way the live connection does
    /// (`tongs/pm.rs`), so a connection made later goes on with the same.
    fn place(
        &mut self,
        space: &str,
        post: &str,
        it: &Item,
        pm: &crate::tongs::Pm,
        status: TaskStatus,
        labels: &[String],
    ) -> Result<()> {
        let Some(tool) = self.b.source.tool() else {
            return Ok(());
        };
        let mut pm = pm.clone();
        pm.category = model::status_str(status).into();
        if let Some(sp) = &mut pm.sprint {
            sp.name = self.clean(&sp.name);
            sp.goal = self.clean(&sp.goal);
        }
        let named = pm.parents.iter_mut().filter_map(|p| p.field.as_mut());
        for f in named.chain(pm.fields.iter_mut()) {
            if let serde_json::Value::String(v) = &mut f.value {
                *v = self.clean(v);
            }
        }
        let title = title_ok(
            &self.clean(&it.title),
            &format!("From {}", self.b.source.name()),
        );
        let hook = crate::tongs::pm::import_hook(tool, &self.b.base, space);
        let mut cx = crate::forge::Ctx {
            store: &mut *self.s,
            bot: self.bot,
            hook: &hook,
            space,
            applied: vec![],
            woke: 0,
        };
        let scope = crate::tongs::pm::Scope::of(&cx, tool, &self.b.base)?;
        let placed = crate::tongs::pm::Placed {
            tool,
            id: &it.id,
            key: it.key.as_deref(),
            title: &title,
            due: it.task.as_ref().and_then(|t| t.due.as_deref()),
            labels,
        };
        crate::tongs::pm::apply(&mut cx, &scope, post, &placed, &pm)
    }
}

/// Makes the spaces the plan wants made (recording them, so a second run
/// uses them), and adds matched people to them. Answers container → (space,
/// label).
fn make_spaces(
    s: &mut Store,
    bot: &db::Bot,
    actor: &str,
    b: &Bundle,
    p: &Plan,
    job: &str,
    n: &mut Counts,
) -> Result<HashMap<String, (String, Option<String>)>> {
    let mut out = HashMap::new();
    for c in &b.containers {
        match p.spaces.get(&c.id) {
            Some(Target::Space { id, label, .. }) => {
                out.insert(c.id.clone(), (id.clone(), label.then(|| c.name.clone())));
            }
            Some(Target::Dm {
                existing: Some(id), ..
            }) => {
                out.insert(c.id.clone(), (id.clone(), None));
            }
            Some(Target::Dm { name, members, .. }) => {
                let id = new_id("s");
                apply(
                    s,
                    bot,
                    &id,
                    Op::SpaceCreate {
                        name: title_ok(name, "Direct message"),
                        topic: format!("Imported from {}", b.source.name()),
                        space_kind: SpaceKind::Dm,
                        project: false,
                        e2ee: false,
                    },
                )?;
                for m in members {
                    apply(
                        s,
                        bot,
                        &id,
                        Op::MemberSet {
                            account: m.clone(),
                            role: Role::Member,
                        },
                    )?;
                }
                map_set(
                    s,
                    b.source.id(),
                    &b.scope,
                    "container",
                    &c.id,
                    None,
                    &id,
                    "",
                    None,
                    None,
                    job,
                )?;
                db::audit(s, actor, "smelter_dm_created", &id)?;
                n.spaces_created += 1;
                out.insert(c.id.clone(), (id, None));
            }
            Some(Target::New { name }) => {
                let id = new_id("s");
                apply(
                    s,
                    bot,
                    &id,
                    Op::SpaceCreate {
                        name: title_ok(name, b.source.name()),
                        topic: clip(&crate::guard::inbound(s, &c.topic), 4_000),
                        space_kind: SpaceKind::Closed,
                        project: !b.source.is_chat(),
                        e2ee: false,
                    },
                )?;
                apply(
                    s,
                    bot,
                    &id,
                    Op::MemberSet {
                        account: actor.to_string(),
                        role: Role::Owner,
                    },
                )?;
                map_set(
                    s,
                    b.source.id(),
                    &b.scope,
                    "container",
                    &c.id,
                    None,
                    &id,
                    "",
                    None,
                    None,
                    job,
                )?;
                db::audit(s, actor, "smelter_space_created", &id)?;
                n.spaces_created += 1;
                if p.add_members {
                    let mut seen = HashSet::new();
                    for m in p.people.values() {
                        if m.account != actor && seen.insert(m.account.clone()) {
                            apply(
                                s,
                                bot,
                                &id,
                                Op::MemberSet {
                                    account: m.account.clone(),
                                    role: Role::Member,
                                },
                            )?;
                            n.members_added += 1;
                        }
                    }
                }
                out.insert(c.id.clone(), (id, None));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The source's roles (Discord's) as custom roles (feature `roles`) in
/// each space the import writes to where @furnace manages roles (the
/// spaces it made): same name and colour, ranked in the same order, held by
/// the people matched to accounts who are members. Discord's permission
/// bits aren't in an export, so the roles start with no permissions; a
/// space admin grants them. Doing it again updates them.
fn make_roles(s: &mut Store, bot: &db::Bot, b: &Bundle, p: &Plan, spaces: &[String]) -> Result<()> {
    use blastfurnace_proto::perms;
    let mut ranked: Vec<&model::SourceRole> = b
        .roles
        .iter()
        .filter(|r| r.name != "@everyone" && r.id != b.scope)
        .collect();
    ranked.sort_by_key(|r| (r.position, r.id.clone()));
    if ranked.is_empty() {
        return Ok(());
    }
    // A readable id from the name, with the source id's end to keep it unique.
    let role_id = |r: &model::SourceRole| {
        let slug: String = r
            .name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let tail: String =
            r.id.chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
        let slug: String = slug.chars().take(24).collect();
        let id = format!(
            "{}-{tail}",
            if slug.is_empty() {
                "role"
            } else {
                slug.trim_end_matches('-')
            }
        );
        id.to_lowercase()
    };
    for space in spaces {
        if !crate::perms::can(s, &bot.account, space, "manage.roles")? {
            continue;
        }
        for (i, r) in ranked.iter().enumerate() {
            let id = role_id(r);
            if !perms::role_id_ok(&id) {
                continue;
            }
            let color = r.color.to_lowercase();
            apply(
                s,
                bot,
                space,
                Op::RoleSet {
                    role: id.clone(),
                    name: title_ok(&r.name, "Role").chars().take(100).collect(),
                    color: perms::color_ok(&color).then_some(color),
                    position: Some((i as u32 + 1).min(999)),
                    mentionable: false,
                    allow: vec![],
                    deny: vec![],
                    removed: false,
                },
            )?;
            for m in &r.members {
                let Some(a) = p.account(m) else { continue };
                if s.role(space, &a.account)?.is_some() {
                    apply(
                        s,
                        bot,
                        space,
                        Op::RoleAssign {
                            account: a.account.clone(),
                            role: id.clone(),
                            on: true,
                        },
                    )?;
                }
            }
        }
    }
    Ok(())
}

// MARK: jobs

fn cancels() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static C: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = LazyLock::new(Default::default);
    &C
}

/// One import writes at a time; others wait their turn.
static TURN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn save(srv: &Shared, job: &str, state: &str, n: &Counts, errors: &[String], error: Option<&str>) {
    let fin = matches!(state, "done" | "failed" | "cancelled").then(now_ms);
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_smelter_jobs SET state = ?2, counts = ?3, errors = ?4, error = coalesce(?5, error),
               updated_at = ?6, finished_at = coalesce(?7, finished_at) WHERE id = ?1",
            params![
                job,
                state,
                serde_json::to_string(n).unwrap_or_default(),
                serde_json::to_string(errors).unwrap_or_default(),
                error,
                now_ms(),
                fin
            ],
        )?;
        Ok(())
    });
}

pub async fn import(srv: &Shared, actor: &str, req: Req) -> Result<Value> {
    let src = source_of(&req.source)?;
    srv.with_store(|s| {
        ensure!(
            may_import_own(s, actor, Some(&req.source))?,
            "forbidden: space admins and server admins import"
        );
        if let Some(sp) = &req.space {
            ensure!(
                can_manage(s, sp, actor)?,
                "forbidden: space admins import into their spaces"
            );
        }
        let running: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_smelter_jobs WHERE account = ?1 AND state IN ('queued', 'running')",
            [actor],
            |r| r.get(0),
        )?;
        ensure!(running < 3, "slow down: you have {running} imports waiting or running");
        Ok(())
    })?;
    if let Some(f) = req.file.as_deref().filter(|f| !f.trim().is_empty()) {
        file_path(srv, actor, f)?;
    }
    let job = new_id("sj");
    let (j2, a2, pubreq) = (job.clone(), actor.to_string(), req.public().to_string());
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_smelter_jobs(id, account, source, request, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?5)",
            params![j2, a2, src.id(), pubreq, now_ms()],
        )?;
        db::audit(s, &a2, "smelter_import", &j2)?;
        Ok(())
    })?;
    let cancel = Arc::new(AtomicBool::new(false));
    cancels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(job.clone(), cancel.clone());
    let (srv2, j2, a2) = (srv.clone(), job.clone(), actor.to_string());
    tokio::spawn(async move {
        let _turn = TURN.acquire().await;
        let r = run(&srv2, &j2, &a2, &req, &cancel).await;
        if let Err(e) = r {
            let msg = format!("{e:#}");
            let state = if cancel.load(Ordering::SeqCst) {
                "cancelled"
            } else {
                "failed"
            };
            let _ = srv2.with_store(|s| {
                s.conn().execute(
                    "UPDATE srv_smelter_jobs SET state = ?2, error = ?3, updated_at = ?4, finished_at = ?4 WHERE id = ?1",
                    params![j2, state, clip(&msg, 500), now_ms()],
                )?;
                Ok(())
            });
        }
        cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&j2);
        srv2.notify();
    });
    Ok(json!({"job": job, "state": "queued"}))
}

async fn run(
    srv: &Shared,
    job: &str,
    actor: &str,
    req: &Req,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    ensure!(!cancel.load(Ordering::SeqCst), "cancelled");
    save(srv, job, "running", &Counts::default(), &[], None);
    let (b, conn_space, api) = read(srv, actor, req, true).await?;
    let mut req = req.clone();
    if req.space.is_none() {
        req.space = conn_space;
    }
    let (srv2, job, actor, cancel) = (
        srv.clone(),
        job.to_string(),
        actor.to_string(),
        cancel.clone(),
    );
    blocking(move || write_all(&srv2, &job, &actor, &req, &b, api.as_ref(), &cancel))
        .await
        .map_err(|e| anyhow!(e.1))
}

fn write_all(
    srv: &Shared,
    job: &str,
    actor: &str,
    req: &Req,
    b: &Bundle,
    api: Option<&crate::tongs::Api>,
    cancel: &AtomicBool,
) -> Result<()> {
    let bot = &srv.bot;
    let p = srv.with_store(|s| plan(s, &bot.account, actor, req, b))?;
    ensure!(p.problems.is_empty(), "invalid: {}", p.problems.join("; "));
    let mut n = Counts::default();
    if b.source == Source::Kintone {
        n.notes = b.warnings.clone();
    }
    let mut errors: Vec<String> = vec![];
    let spaces = srv.with_store(|s| make_spaces(s, bot, actor, b, &p, job, &mut n))?;
    if !b.roles.is_empty() {
        let roles = roles_json(b, &p);
        srv.with_store(|s| {
            for r in roles.as_array().into_iter().flatten() {
                s.conn().execute(
                    "INSERT INTO srv_smelter_roles(source, scope, role, name, color, position, members, job, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(source, scope, role) DO UPDATE SET name = excluded.name, color = excluded.color,
                       position = excluded.position, members = excluded.members, job = excluded.job, at = excluded.at",
                    params![b.source.id(), b.scope, r["id"].as_str().unwrap_or(""), r["name"].as_str().unwrap_or(""),
                            r["color"].as_str().unwrap_or(""), r["position"].as_i64().unwrap_or(0),
                            r["members"].to_string(), job, now_ms()],
                )?;
            }
            Ok(())
        })?;
    }
    if !b.roles.is_empty() {
        let targets: Vec<String> = spaces.values().map(|(id, _)| id.clone()).collect();
        srv.with_store(|s| make_roles(s, bot, b, &p, &targets))?;
    }
    srv.notify();
    let mut items: Vec<&Item> = b
        .items
        .iter()
        .filter(|i| spaces.contains_key(&i.container))
        .collect();
    if items.iter().any(|i| i.pm.is_some()) {
        crate::tongs::pm::parents_first(&mut items, |i| {
            (i.id.clone(), i.key.clone(), i.pm.as_deref().cloned())
        });
    }
    n.items_total = items.len();
    save(srv, job, "running", &n, &errors, None);
    for chunk in items.chunks(BATCH) {
        if cancel.load(Ordering::SeqCst) {
            save(srv, job, "cancelled", &n, &errors, Some("cancelled"));
            return Ok(());
        }
        srv.with_store(|s| {
            for it in chunk {
                let (space, label) = &spaces[&it.container];
                let r = W {
                    srv,
                    s: &mut *s,
                    bot,
                    b,
                    p: &p,
                    job,
                    n: &mut n,
                }
                .item(space, label.as_deref(), it);
                if let Err(e) = r {
                    n.errors += 1;
                    if errors.len() < MAX_ERRORS {
                        let key = it.key.as_deref().unwrap_or(&it.id);
                        errors.push(if b.source == Source::Kintone {
                            // The reason can quote what the record holds.
                            format!("{key}: the record couldn't be written here")
                        } else {
                            format!("{key}: {e:#}")
                        });
                    }
                }
                n.items_done += 1;
            }
            Ok(())
        })?;
        if let Some(api) = api {
            for it in chunk {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                kintone::attach(srv, api, it, job, &mut n, &mut errors)?;
            }
        }
        srv.notify();
        save(srv, job, "running", &n, &errors, None);
    }
    save(srv, job, "done", &n, &errors, None);
    Ok(())
}

fn job_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let parse = |t: String| serde_json::from_str::<Value>(&t).unwrap_or(Value::Null);
    let mut counts = parse(r.get(5)?);
    let notes = counts
        .as_object_mut()
        .and_then(|c| c.remove("notes"))
        .unwrap_or_else(|| json!([]));
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "account": r.get::<_, String>(1)?,
        "source": r.get::<_, String>(2)?,
        "request": parse(r.get(3)?),
        "state": r.get::<_, String>(4)?,
        "counts": counts,
        "notes": notes,
        "errors": parse(r.get(6)?),
        "error": r.get::<_, Option<String>>(7)?,
        "created_at": r.get::<_, i64>(8)?,
        "updated_at": r.get::<_, i64>(9)?,
        "finished_at": r.get::<_, Option<i64>>(10)?,
    }))
}

const JOB_COLS: &str = "id, account, source, request, state, counts, errors, error, created_at, updated_at, finished_at";

pub fn jobs(s: &Store, account: &str) -> Result<Value> {
    let admin = db::is_admin(s, account)?;
    let rows: Vec<Value> = s
        .conn()
        .prepare(&format!(
            "SELECT {JOB_COLS} FROM srv_smelter_jobs WHERE ?2 OR account = ?1 ORDER BY created_at DESC LIMIT 100"
        ))?
        .query_map(params![account, admin], job_json)?
        .collect::<Result<_, _>>()?;
    Ok(json!(rows))
}

pub fn job(s: &Store, account: &str, id: &str) -> Result<Value> {
    let v = s
        .conn()
        .query_row(
            &format!("SELECT {JOB_COLS} FROM srv_smelter_jobs WHERE id = ?1"),
            [id],
            job_json,
        )
        .optional()?
        .context("not found: no such import")?;
    ensure!(
        v["account"] == account || db::is_admin(s, account)?,
        "not found: no such import"
    );
    Ok(v)
}

pub fn cancel(srv: &Shared, account: &str, id: &str) -> Result<Value> {
    let v = srv.with_store(|s| job(s, account, id))?;
    let state = v["state"].as_str().unwrap_or("");
    ensure!(
        matches!(state, "queued" | "running"),
        "invalid: that import is {state}"
    );
    if let Some(c) = cancels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(id)
    {
        c.store(true, Ordering::SeqCst);
    }
    if state == "queued" {
        let id = id.to_string();
        srv.with_store(|s| {
            s.conn().execute(
                "UPDATE srv_smelter_jobs SET state = 'cancelled', error = 'cancelled', finished_at = ?2 WHERE id = ?1 AND state = 'queued'",
                params![id, now_ms()],
            )?;
            Ok(())
        })?;
    }
    Ok(json!({"job": id, "cancelling": true}))
}

/// After a restart: jobs that were running stopped; old uploads go.
pub fn spawn(srv: Shared) {
    let _ = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_smelter_jobs SET state = 'failed', error = 'the server restarted; import again (what was imported is skipped)', finished_at = ?1
             WHERE state IN ('queued', 'running')",
            [now_ms()],
        )?;
        Ok(())
    });
    tokio::spawn(async move {
        loop {
            let old: Vec<String> = srv
                .with_store(|s| {
                    let v = s
                        .conn()
                        .prepare("SELECT id FROM srv_smelter_uploads WHERE created_at < ?1")?
                        .query_map([now_ms() - UPLOAD_TTL], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    Ok(v)
                })
                .unwrap_or_default();
            for id in old {
                if let Ok(p) = upload_path(&srv, &id) {
                    let _ = std::fs::remove_file(p);
                }
                let _ = srv.with_store(|s| {
                    s.conn()
                        .execute("DELETE FROM srv_smelter_uploads WHERE id = ?1", [&id])?;
                    Ok(())
                });
            }
            tokio::time::sleep(std::time::Duration::from_secs(3_600)).await;
        }
    });
}

// MARK: routes

async fn upload_route(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || upload_new(&s2, &a.account, &body)).await?,
    ))
}

#[derive(Deserialize)]
struct OffsetQ {
    #[serde(default)]
    offset: u64,
}

async fn upload_more_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<OffsetQ>,
    body: Bytes,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || upload_more(&s2, &a.account, &id, q.offset, &body)).await?,
    ))
}

async fn upload_delete_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || upload_delete(&s2, &a.account, &id)).await?;
    Ok(Json(json!({"ok": true})))
}

async fn preview_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Req>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(preview(&srv, &a.account, &b).await?))
}

async fn import_route(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Req>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(import(&srv, &a.account, b).await?))
}

async fn jobs_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| jobs(s, &a.account))).await?,
    ))
}

async fn job_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| job(s, &a.account, &id))).await?,
    ))
}

async fn cancel_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(blocking(move || cancel(&s2, &a.account, &id)).await?))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/smelter/uploads", post(upload_route))
        .route(
            "/v1/smelter/uploads/{id}",
            post(upload_more_route).delete(upload_delete_route),
        )
        .route("/v1/smelter/preview", post(preview_route))
        .route("/v1/smelter/import", post(import_route))
        .route("/v1/smelter/jobs", get(jobs_route))
        .route("/v1/smelter/jobs/{id}", get(job_route))
        .route("/v1/smelter/jobs/{id}/cancel", post(cancel_route))
}
