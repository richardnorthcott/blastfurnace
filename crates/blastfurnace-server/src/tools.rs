// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! "Make me a tool": someone asks for a CLI, a skill, an MCP server or a
//! memory note; an Apprentice (agent) builds it on a node; an Artisan
//! (reviewer) checks it; a Master Smith (server admin) puts it on the
//! server's shelf (Tools/ in the Library) for everyone. Nothing is installed anywhere until a
//! person has read it, and the one who built it can't approve it.
//!
//! The thread is an ordinary Request post, so the asking, the build, the
//! review and any back-and-forth are all in one place.

use crate::{db, library, Server, Shared};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms, CommentKind, Op, PostType, RunState};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_tools(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    post TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL,
    files TEXT NOT NULL DEFAULT '{}',
    requested_by TEXT NOT NULL,
    built_by TEXT,
    reviewed_by TEXT,
    installed_by TEXT,
    note TEXT,
    updated_at INTEGER NOT NULL
);
"#;

pub const KINDS: &[&str] = &["cli", "skill", "mcp", "memory"];
const MAX_FILES: usize = 40;
const MAX_BYTES: usize = 512 * 1024;

fn brief(kind: &str, name: &str, description: &str) -> String {
    let shape = match kind {
        "cli" => "a command-line tool: a single script or small program with --help, safe defaults, no network unless asked, and a README.md",
        "skill" => "an agent skill: SKILL.md with name and description front matter and clear steps, plus any scripts it needs",
        "mcp" => "an MCP server (stdio) with a README.md saying how to add it to a client, read-only unless asked",
        _ => "a memory note: one Markdown file of facts and how-tos the team's agents should know",
    };
    format!(
        "**Make me a tool: {name}**\n\n{description}\n\nBuild {shape}. Put the files in your working folder and send them back with `blastfurnace tool_submit id=… files=…` \
         (or the tool_submit action). No keys, tokens or passwords in the files: they're checked. An Artisan reviews it before anyone can install it, and a \
         Master Smith puts it on the server's shelf."
    )
}

fn row(s: &Store, id: &str) -> Result<(String, String, String, String, String)> {
    s.conn()
        .query_row(
            "SELECT space, post, name, kind, status FROM srv_tools WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .context("not found")
}

impl Server {
    fn tool_comment(&self, s: &mut Store, space: &str, post: &str, body: String) -> Result<()> {
        self.wf_apply(
            s,
            space,
            Op::CommentCreate {
                comment: new_id("c"),
                post: post.into(),
                parent: None,
                body,
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn request(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    space: &str,
    name: &str,
    kind: &str,
    description: &str,
    agent: Option<&str>,
) -> Result<Value> {
    ensure!(s.role(space, actor)?.is_some(), "not found");
    ensure!(
        KINDS.contains(&kind),
        "a tool is one of {}",
        KINDS.join(", ")
    );
    let name: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    ensure!(!name.is_empty() && name.len() <= 40, "give it a short name");
    ensure!(!description.trim().is_empty(), "say what it should do");
    ensure!(
        s.role(space, &srv.bot.account)?.is_some(),
        "add @furnace to the space as an agent first"
    );
    let description = crate::guard::clean(s, description)?;
    let id = new_id("tl");
    let post = new_id("p");
    srv.wf_apply(
        s,
        space,
        Op::PostCreate {
            post: post.clone(),
            title: format!("Make me a tool: {name}"),
            body: brief(kind, &name, &description),
            post_type: PostType::Request,
            no_bump: false,
            card: None,
        },
    )?;
    s.conn().execute(
        "INSERT INTO srv_tools(id, space, post, name, kind, description, status, requested_by, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'requested', ?7, ?8)",
        params![id, space, post, name, kind, description, actor, now_ms()],
    )?;
    let who = s.person(actor).map(|p| p.handle).unwrap_or_default();
    srv.tool_comment(
        s,
        space,
        &post,
        format!("Asked for by @{who}. Tool id `{id}`."),
    )?;
    let mut asked = None;
    if let Some(h) = agent
        .map(|a| a.trim_start_matches('@'))
        .filter(|h| !h.is_empty())
    {
        let a = s.account_by_handle(h)?.context("no such agent")?;
        ensure!(a.agent, "@{h} isn't an agent");
        let node: Option<String> = s
            .conn()
            .query_row("SELECT device FROM nodes WHERE space = ?1 AND accepting = 1 ORDER BY updated_at DESC LIMIT 1", [space], |r| r.get(0))
            .optional()?;
        let node =
            node.context("no node is taking work in this space, so nobody can build it yet")?;
        let comment = new_id("c");
        srv.wf_apply(
            s,
            space,
            Op::CommentCreate {
                comment: comment.clone(),
                post: post.clone(),
                parent: None,
                body: format!(
                    "@{h} please build this tool (id `{id}`) and submit it with tool_submit."
                ),
                comment_kind: CommentKind::Comment,
                anchor: None,
                card: None,
            },
        )?;
        srv.wf_apply(
            s,
            space,
            Op::RunSet {
                run: new_id("r"),
                post: post.clone(),
                request_comment: Some(comment),
                agent: a.id,
                state: RunState::Queued,
                steps: vec![],
                summary: Some(format!("Build the tool {name}")),
                result_comment: None,
                node: Some(node),
            },
        )?;
        asked = Some(h.to_string());
    }
    db::audit(s, actor, "tool_requested", &format!("{id} {kind} {name}"))?;
    Ok(json!({ "id": id, "post": post, "asked": asked }))
}

pub fn submit(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    id: &str,
    files: &BTreeMap<String, String>,
) -> Result<Value> {
    let (space, post, name, _, status) = row(s, id)?;
    ensure!(s.role(&space, actor)?.is_some(), "not found");
    ensure!(
        matches!(status.as_str(), "requested" | "built" | "rejected"),
        "it's {status}; ask for a new version with a new request"
    );
    ensure!(
        !files.is_empty() && files.len() <= MAX_FILES,
        "1 to {MAX_FILES} files"
    );
    let total: usize = files.values().map(String::len).sum();
    ensure!(total <= MAX_BYTES, "that's more than 512 KB of files");
    let mut clean = BTreeMap::new();
    for (p, body) in files {
        ensure!(
            !p.is_empty()
                && !p.starts_with('/')
                && !p.split('/').any(|x| x == ".." || x.is_empty())
                && p.len() <= 120,
            "bad file path {p}"
        );
        // A secret in a tool is refused outright, whatever the firewall setting.
        let found: Vec<&str> = blastfurnace_proto::firewall::scan(body)
            .iter()
            .map(|f| f.kind)
            .collect();
        if !found.is_empty() {
            bail!("forbidden: {p} has what looks like a secret ({}); take it out and use an environment variable", found.join(", "));
        }
        clean.insert(p.clone(), body.clone());
    }
    s.conn().execute(
        "UPDATE srv_tools SET files = ?2, status = 'built', built_by = ?3, reviewed_by = NULL, note = NULL, updated_at = ?4 WHERE id = ?1",
        params![id, serde_json::to_string(&clean)?, actor, now_ms()],
    )?;
    let who = s.person(actor).map(|p| p.handle).unwrap_or_default();
    let mut body = format!("@{who} built **{name}**: {} file(s). An Artisan can approve it with tool_review, or in the app.\n", clean.len());
    for (p, c) in clean.iter().take(6) {
        let lang = p.rsplit('.').next().unwrap_or("");
        let fence = if c.contains("```") { "````" } else { "```" };
        let shown: String = c.lines().take(80).collect::<Vec<_>>().join("\n");
        body.push_str(&format!("\n`{p}`\n\n{fence}{lang}\n{shown}\n{fence}\n"));
    }
    srv.tool_comment(s, &space, &post, body)?;
    db::audit(s, actor, "tool_built", id)?;
    Ok(json!({ "id": id, "status": "built" }))
}

pub fn review(
    srv: &Server,
    s: &mut Store,
    actor: &str,
    id: &str,
    approve: bool,
    note: Option<&str>,
) -> Result<Value> {
    let (space, post, name, _, status) = row(s, id)?;
    let role = s.role(&space, actor)?;
    ensure!(
        matches!(role.as_deref(), Some("owner" | "admin" | "reviewer")),
        "forbidden: an Artisan (reviewer) or space admin reviews tools"
    );
    ensure!(
        status == "built",
        "there's nothing built to review ({status})"
    );
    let built_by: Option<String> =
        s.conn()
            .query_row("SELECT built_by FROM srv_tools WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
    ensure!(
        built_by.as_deref() != Some(actor),
        "forbidden: someone other than its builder reviews it"
    );
    let st = if approve { "approved" } else { "rejected" };
    s.conn().execute("UPDATE srv_tools SET status = ?2, reviewed_by = ?3, note = ?4, updated_at = ?5 WHERE id = ?1", params![id, st, actor, note, now_ms()])?;
    let who = s.person(actor).map(|p| p.handle).unwrap_or_default();
    let msg = if approve {
        format!("@{who} approved **{name}**. Members can install it on their own devices now; a Master Smith can put it on the server's shelf.")
    } else {
        format!(
            "@{who} sent **{name}** back: {}",
            note.unwrap_or("see the thread")
        )
    };
    srv.tool_comment(s, &space, &post, msg)?;
    db::audit(
        s,
        actor,
        if approve {
            "tool_approved"
        } else {
            "tool_rejected"
        },
        id,
    )?;
    Ok(json!({ "id": id, "status": st }))
}

/// Puts an approved tool on the server's shelf: Tools/<name>/ in the
/// Library, readable by everyone on the server.
pub fn publish(srv: &Server, s: &mut Store, actor: &str, id: &str) -> Result<Value> {
    ensure!(
        db::is_admin(s, actor)?,
        "forbidden: a Master Smith (server admin) puts tools on the server"
    );
    let (space, post, name, kind, status) = row(s, id)?;
    ensure!(
        matches!(status.as_str(), "approved" | "installed"),
        "it needs an Artisan's approval first ({status})"
    );
    let files: BTreeMap<String, String> = serde_json::from_str(&s.conn().query_row(
        "SELECT files FROM srv_tools WHERE id = ?1",
        [id],
        |r| r.get::<_, String>(0),
    )?)?;
    // One Library note per tool (notes are Markdown): its README first, then every file.
    let description: String = s.conn().query_row(
        "SELECT description FROM srv_tools WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    let mut doc = format!("# {name}\n\nA {kind} tool. {description}\n\nInstall it on your device with `blastfurnace tool_install id={id}`.\n");
    if let Some(readme) = files.get("README.md") {
        doc.push_str(&format!("\n{readme}\n"));
    }
    for (p, c) in files.iter().filter(|(p, _)| p.as_str() != "README.md") {
        let lang = p
            .rsplit('.')
            .next()
            .filter(|e| *e != p.as_str())
            .unwrap_or("");
        let fence = if c.contains("```") { "````" } else { "```" };
        doc.push_str(&format!("\n## {p}\n\n{fence}{lang}\n{c}\n{fence}\n"));
    }
    library::book(srv, s).write(&format!("Tools/{name}.md"), &doc, &srv.bot.account)?;
    s.conn().execute("UPDATE srv_tools SET status = 'installed', installed_by = ?2, updated_at = ?3 WHERE id = ?1", params![id, actor, now_ms()])?;
    let who = s.person(actor).map(|p| p.handle).unwrap_or_default();
    srv.tool_comment(
        s,
        &space,
        &post,
        format!(
            "@{who} put **{name}** ({kind}) on the server's shelf: Tools/{name}.md in the Library."
        ),
    )?;
    db::audit(s, actor, "tool_installed", id)?;
    Ok(json!({ "id": id, "status": "installed", "shelf": format!("Tools/{name}.md") }))
}

pub fn list(s: &Store, viewer: &str, id: Option<&str>) -> Result<Value> {
    let admin = db::is_admin(s, viewer)?;
    let mut q = s.conn().prepare(
        "SELECT t.id, t.space, sp.name, t.post, t.name, t.kind, t.description, t.status, t.files, t.updated_at, t.note,
                (SELECT handle FROM accounts WHERE id = t.requested_by), (SELECT handle FROM accounts WHERE id = t.built_by),
                (SELECT handle FROM accounts WHERE id = t.reviewed_by), EXISTS(SELECT 1 FROM members m WHERE m.space = t.space AND m.account = ?1)
         FROM srv_tools t JOIN spaces sp ON sp.id = t.space WHERE (?2 IS NULL OR t.id = ?2) ORDER BY t.updated_at DESC LIMIT 200",
    )?;
    let v: Vec<Value> = q
        .query_map(params![viewer, id], |r| {
            let status: String = r.get(7)?;
            let member: bool = r.get(14)?;
            let files: BTreeMap<String, String> = serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default();
            Ok((member || admin || status == "installed").then(|| {
                json!({
                    "id": r.get::<_, String>(0).unwrap_or_default(), "space": r.get::<_, String>(1).unwrap_or_default(), "space_name": r.get::<_, String>(2).unwrap_or_default(),
                    "post": r.get::<_, String>(3).unwrap_or_default(), "name": r.get::<_, String>(4).unwrap_or_default(), "kind": r.get::<_, String>(5).unwrap_or_default(),
                    "description": r.get::<_, String>(6).unwrap_or_default(), "status": status, "updated_at": r.get::<_, i64>(9).unwrap_or_default(),
                    "note": r.get::<_, Option<String>>(10).unwrap_or_default(), "requested_by": r.get::<_, Option<String>>(11).unwrap_or_default(),
                    "built_by": r.get::<_, Option<String>>(12).unwrap_or_default(), "reviewed_by": r.get::<_, Option<String>>(13).unwrap_or_default(),
                    "files": if id.is_some() { json!(files) } else { json!(files.keys().collect::<Vec<_>>()) },
                })
            }))
        })?
        .filter_map(|x| x.transpose())
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

// MARK: HTTP

use crate::{auth, blocking, ApiResult};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/tools", get(get_list).post(post_request))
        .route("/v1/tools/{id}/files", put(put_files))
        .route("/v1/tools/{id}/review", post(post_review))
        .route("/v1/tools/{id}/install", post(post_install))
}

#[derive(Deserialize)]
struct IdQ {
    id: Option<String>,
}

async fn get_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<IdQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, q.id.as_deref()))).await?,
    ))
}

#[derive(Deserialize)]
struct NewTool {
    space: String,
    name: String,
    kind: String,
    description: String,
    agent: Option<String>,
}

async fn post_request(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<NewTool>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| {
            request(
                &s2,
                s,
                &a.account,
                &b.space,
                &b.name,
                &b.kind,
                &b.description,
                b.agent.as_deref(),
            )
        })
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Files {
    files: BTreeMap<String, String>,
}

async fn put_files(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Files>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out =
        blocking(move || s2.with_store(|s| submit(&s2, s, &a.account, &id, &b.files))).await?;
    srv.notify_pub();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct Review {
    approve: bool,
    note: Option<String>,
}

async fn post_review(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Review>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || {
        s2.with_store(|s| review(&s2, s, &a.account, &id, b.approve, b.note.as_deref()))
    })
    .await?;
    srv.notify_pub();
    Ok(Json(out))
}

async fn post_install(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let out = blocking(move || s2.with_store(|s| publish(&s2, s, &a.account, &id))).await?;
    srv.notify_pub();
    Ok(Json(out))
}
