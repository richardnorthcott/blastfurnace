// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Space exports (feature `space_export`): a space as a ZIP anyone can
//! read and a machine can check.
//!
//! Two scopes. `space`, the whole space, for people who manage it
//! (`manage.space` or `community.manage`, `perms::can`). `mine`, what you
//! wrote there (your posts, your comments, your files), for any member: the
//! copy of your own words the GDPR (article 20) gives you.
//!
//! The ZIP holds:
//!
//! - `space.md` and `index.html`: the conversation, to read;
//! - `space.json`: the same as data (posts, comments, reactions, files,
//!   pins, members), format `blastfurnace.space-export` version 1;
//! - `files/`: the attached files themselves (up to [`MAX_FILES_BYTES`]
//!   in all; any left out are listed in `space.json` with `"left_out"`);
//! - `bundle.json`: the space's signed events (only yours for `mine`)
//!   with the device keys that signed them, signed by the server (context
//!   `blastfurnace-space-bundle-v1`), so a copy can be checked event by
//!   event like a community bundle;
//! - `manifest.json`: every other file's SHA-256, signed by the server
//!   (context `blastfurnace-space-export-v1`).
//!
//! An export is a job (`POST /v1/exports`); when it's done its download
//! link works for the person who asked, for [`KEEP_MS`], then the file is
//! deleted. End-to-end encrypted spaces aren't exported by the server,
//! which can't read them: apps export those from the device's replica.

use crate::{auth, blocking, db, ApiError, ApiResult, Shared};
use anyhow::{bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::{b64, canonical, new_id, now_ms};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_exports(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    space TEXT NOT NULL,
    scope TEXT NOT NULL,
    state TEXT NOT NULL,
    error TEXT,
    size INTEGER,
    digest TEXT,
    created_at INTEGER NOT NULL,
    finished_at INTEGER,
    expires_at INTEGER
);
CREATE INDEX IF NOT EXISTS srv_exports_account ON srv_exports(account, created_at);
"#;

pub const FORMAT: &str = "blastfurnace.space-export";
pub const BUNDLE_FORMAT: &str = "blastfurnace.space-bundle";
pub const BUNDLE_CTX: &[u8] = b"blastfurnace-space-bundle-v1";
pub const MANIFEST_CTX: &[u8] = b"blastfurnace-space-export-v1";
/// How long a finished export can be downloaded.
pub const KEEP_MS: i64 = 7 * 86_400_000;
/// Attached files in one export, at most (bytes).
pub const MAX_FILES_BYTES: u64 = 256 * 1024 * 1024;
const MAX_EVENTS: i64 = 200_000;

fn dir(srv: &crate::Server) -> PathBuf {
    match &srv.config.data_dir {
        Some(d) => d.join("exports"),
        None => std::env::temp_dir().join(format!(
            "blastfurnace-exports-{}",
            &srv.bot.key.public().id()[..12.min(srv.bot.key.public().id().len())]
        )),
    }
}

fn zip_path(srv: &crate::Server, id: &str) -> Result<PathBuf> {
    ensure!(
        id.starts_with("ex_")
            && id.len() < 80
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "not found: no such export"
    );
    Ok(dir(srv).join(format!("{id}.zip")))
}

/// Who may export what.
fn check(s: &Store, actor: &str, space: &str, scope: &str) -> Result<()> {
    ensure!(s.role(space, actor)?.is_some(), "not found: no such space");
    crate::e2ee::refuse(s, space, "a server export (apps export it from the device)")?;
    match scope {
        "space" => ensure!(
            crate::perms::can(s, actor, space, "manage.space")?
                || crate::perms::can(s, actor, space, "community.manage")?,
            "forbidden: exporting the whole space needs manage.space; export your own words with scope mine"
        ),
        "mine" => {}
        _ => bail!("invalid: scope is space or mine"),
    }
    Ok(())
}

/// Starts an export; answers the job.
pub fn start(srv: &Shared, actor: &str, space: &str, scope: &str) -> Result<Value> {
    let id = new_id("ex");
    srv.with_store(|s| {
        check(s, actor, space, scope)?;
        sweep(srv, s)?;
        let running: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_exports WHERE account = ?1 AND state IN ('queued', 'running')",
            [actor],
            |r| r.get(0),
        )?;
        ensure!(running < 2, "slow down: you have {running} exports being made");
        s.conn().execute(
            "INSERT INTO srv_exports(id, account, space, scope, state, created_at) VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
            params![id, actor, space, scope, now_ms()],
        )?;
        db::audit(s, actor, "space_export", &format!("{space} {scope} {id}"))?;
        Ok(())
    })?;
    let (srv2, id2) = (srv.clone(), id.clone());
    tokio::task::spawn_blocking(move || {
        let r = build(&srv2, &id2);
        let _ = srv2.with_store(|s| {
            match &r {
                Ok((size, digest)) => s.conn().execute(
                    "UPDATE srv_exports SET state = 'done', size = ?2, digest = ?3, finished_at = ?4, expires_at = ?5 WHERE id = ?1",
                    params![id2, *size as i64, digest, now_ms(), now_ms() + KEEP_MS],
                )?,
                Err(e) => s.conn().execute(
                    "UPDATE srv_exports SET state = 'failed', error = ?2, finished_at = ?3 WHERE id = ?1",
                    params![id2, crate::forge::clip(&format!("{e:#}"), 500), now_ms()],
                )?,
            };
            Ok(())
        });
    });
    Ok(json!({"export": id, "state": "queued"}))
}

fn person(s: &Store, id: &str) -> Value {
    s.account(id)
        .ok()
        .flatten()
        .map(|a| json!({"account": a.id, "handle": a.handle, "name": a.name}))
        .unwrap_or_else(|| json!({"account": id, "handle": "", "name": "Someone"}))
}

fn reactions(s: &Store, target: &str) -> Result<Vec<Value>> {
    Ok(s.conn()
        .prepare(
            "SELECT emoji, count(*) FROM reactions WHERE target = ?1 GROUP BY emoji ORDER BY emoji",
        )?
        .query_map([target], |r| {
            Ok(json!({"emoji": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
        })?
        .collect::<Result<_, _>>()?)
}

fn when(ms: i64) -> String {
    blastfurnace_proto::time::minute_utc(ms).unwrap_or_default()
}

fn esc(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A file's path in the ZIP: under `files/`, its id first so names can't clash.
fn file_path(id: &str, name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || ".-_ ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    format!("files/{id}-{}", clean.trim_start_matches('.'))
}

/// Makes the ZIP; answers its size and the manifest's digest.
fn build(srv: &Shared, id: &str) -> Result<(u64, String)> {
    let (account, space, scope): (String, String, String) = srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_exports SET state = 'running' WHERE id = ?1",
            [id],
        )?;
        Ok(s.conn().query_row(
            "SELECT account, space, scope FROM srv_exports WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })?;
    let mine = scope == "mine";
    let mut zip: Vec<(String, Vec<u8>)> = vec![];
    let (data, md, html, bundle) = srv.with_store(|s| {
        check(s, &account, &space, &scope)?;
        let (name, topic, kind): (String, String, String) = s.conn().query_row(
            "SELECT name, topic, kind FROM spaces WHERE id = ?1",
            [&space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut atts = s.attachments(Some(&space), None, None)?;
        // Docs & Files: every version kept, found by the version's id.
        let mut shelf = vec![];
        for d in s.doc_rows(&account, &space, None)? {
            let versions: Vec<_> = s
                .doc_versions(&d.id)?
                .into_iter()
                .filter(|v| !mine || v.by.id == account)
                .collect();
            if mine && d.created_by.id != account && versions.is_empty() {
                continue;
            }
            atts.extend(versions.iter().map(|v| blastfurnace_engine::Attached {
                space: space.clone(),
                target: v.id.clone(),
                post: d.id.clone(),
                file: v.file.clone(),
                by: v.by.id.clone(),
                at: v.at,
                seq: 0,
            }));
            shelf.push((d, versions));
        }
        let mut files_bytes = 0u64;
        let mut files_of = |target: &str, zip: &mut Vec<(String, Vec<u8>)>| -> Result<Vec<Value>> {
            let mut out = vec![];
            for a in atts.iter().filter(|a| a.target == target) {
                if mine && a.by != account {
                    continue;
                }
                let path = file_path(&a.file.id, &a.file.name);
                let mut v = json!({"id": a.file.id, "name": a.file.name, "mime": a.file.mime,
                                   "size": a.file.size, "sha256": a.file.sha256});
                let bytes = if files_bytes + a.file.size <= MAX_FILES_BYTES {
                    crate::attachments::read_bytes(srv, s, &a.file.id, MAX_FILES_BYTES)?
                } else {
                    None
                };
                match bytes {
                    Some(b) => {
                        files_bytes += b.len() as u64;
                        if !zip.iter().any(|(p, _)| *p == path) {
                            zip.push((path.clone(), b));
                        }
                        v["path"] = json!(path);
                    }
                    None => v["left_out"] = json!(true),
                }
                out.push(v);
            }
            Ok(out)
        };
        #[allow(clippy::type_complexity)]
        let posts: Vec<(String, String, String, String, String, String, i64, Option<i64>, Option<String>)> = s
            .conn()
            .prepare(
                "SELECT id, title, body, author, post_type, state, created_at, edited_at, card FROM posts
                 WHERE space = ?1 AND deleted = 0 ORDER BY created_at, seq",
            )?
            .query_map([&space], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut md = format!("# {name}\n\n");
        if !topic.trim().is_empty() {
            md.push_str(&format!("{}\n\n", topic.trim()));
        }
        md.push_str(&format!(
            "*Exported {} ({}).*\n\n",
            when(now_ms()),
            if mine { "your own words" } else { "the whole space" }
        ));
        let mut html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{0}</title>\
             <style>body{{font:15px/1.5 system-ui,sans-serif;max-width:46em;margin:2em auto;padding:0 1em}}\
             .b{{white-space:pre-wrap}}.c{{margin-left:1.5em;border-left:3px solid #ddd;padding-left:.8em}}\
             .m{{color:#666;font-size:13px}}</style></head><body><h1>{0}</h1><p>{1}</p>",
            esc(&name),
            esc(&topic)
        );
        let mut out_posts = vec![];
        for (pid, title, body, author, ty, state, at, edited, card) in posts {
            #[allow(clippy::type_complexity)]
            let comments: Vec<(String, Option<String>, String, String, i64, Option<i64>)> = s
                .conn()
                .prepare(
                    "SELECT id, parent, body, author, created_at, edited_at FROM comments
                     WHERE post = ?1 AND deleted = 0 ORDER BY path",
                )?
                .query_map([&pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
                .collect::<Result<_, _>>()?;
            let own_post = author == account;
            let own_comments: Vec<_> = comments.iter().filter(|c| !mine || c.3 == account).collect();
            if mine && !own_post && own_comments.is_empty() {
                continue;
            }
            let who = person(s, &author);
            let mut cs = vec![];
            for (cid, parent, cbody, cauthor, cat, cedited) in &own_comments {
                let cw = person(s, cauthor);
                cs.push(json!({"id": cid, "parent": parent, "body": cbody, "author": cw, "created_at": cat,
                               "edited_at": cedited, "reactions": reactions(s, cid)?, "files": files_of(cid, &mut zip)?}));
            }
            let show_post = !mine || own_post;
            let pv = json!({
                "id": pid, "title": title, "type": ty, "state": state, "author": who,
                "created_at": at, "edited_at": edited,
                "body": if show_post { json!(body) } else { Value::Null },
                "card": card.and_then(|c| serde_json::from_str::<Value>(&c).ok()).filter(|_| show_post),
                "reactions": if show_post { json!(reactions(s, &pid)?) } else { json!([]) },
                "files": if show_post { json!(files_of(&pid, &mut zip)?) } else { json!([]) },
                "comments": cs,
            });
            // Markdown and HTML, from the data.
            md.push_str(&format!("## {title}\n\n*{} (@{}), {}*\n\n", who["name"].as_str().unwrap_or(""), who["handle"].as_str().unwrap_or(""), when(at)));
            html.push_str(&format!("<h2>{}</h2><p class=\"m\">{} (@{}), {}</p>", esc(&title), esc(who["name"].as_str().unwrap_or("")), esc(who["handle"].as_str().unwrap_or("")), when(at)));
            if show_post {
                md.push_str(&format!("{}\n\n", body.trim()));
                html.push_str(&format!("<div class=\"b\">{}</div>", esc(body.trim())));
                for f in pv["files"].as_array().into_iter().flatten() {
                    if let Some(p) = f["path"].as_str() {
                        md.push_str(&format!("- File: [{}]({p})\n", f["name"].as_str().unwrap_or("")));
                        html.push_str(&format!("<p>File: <a href=\"{}\">{}</a></p>", esc(p), esc(f["name"].as_str().unwrap_or(""))));
                    }
                }
            } else {
                md.push_str("*(someone else's post; only your comments are in this export)*\n\n");
            }
            for c in pv["comments"].as_array().into_iter().flatten() {
                let n = c["author"]["name"].as_str().unwrap_or("");
                let t = when(c["created_at"].as_i64().unwrap_or(0));
                let b = c["body"].as_str().unwrap_or("").trim().to_string();
                md.push_str(&format!("> **{n}**, {t}:\n"));
                for line in b.lines() {
                    md.push_str(&format!("> {line}\n"));
                }
                md.push('\n');
                html.push_str(&format!("<div class=\"c\"><p class=\"m\">{}, {t}</p><div class=\"b\">{}</div></div>", esc(n), esc(&b)));
            }
            out_posts.push(pv);
        }
        let mut out_docs = vec![];
        if !shelf.is_empty() {
            md.push_str("## Docs & Files\n\n");
            html.push_str("<h2>Docs &amp; Files</h2>");
        }
        for (d, versions) in &shelf {
            let mut vs = vec![];
            for v in versions {
                let file = files_of(&v.id, &mut zip)?.pop();
                vs.push(json!({"id": v.id, "n": v.n, "note": v.note, "by": v.by, "brought": v.brought,
                               "at": v.at, "restores": v.restores, "file": file}));
            }
            let title = match d.folder.as_str() {
                "" => d.name.clone(),
                f => format!("{f}/{}", d.name),
            };
            let to = d
                .url
                .clone()
                .or_else(|| vs.first().and_then(|v| v["file"]["path"].as_str().map(str::to_string)));
            match to {
                Some(p) => {
                    md.push_str(&format!("- [{title}](<{p}>)\n"));
                    html.push_str(&format!("<p><a href=\"{}\">{}</a></p>", esc(&p), esc(&title)));
                }
                None => {
                    md.push_str(&format!("- {title}\n"));
                    html.push_str(&format!("<p>{}</p>", esc(&title)));
                }
            }
            out_docs.push(json!({
                "id": d.id, "kind": d.kind, "name": d.name, "note": d.note, "folder": d.folder,
                "url": d.url, "post": d.post, "brought": d.brought, "created_by": d.created_by, "created_at": d.created_at,
                "versions": vs,
            }));
        }
        html.push_str("</body></html>\n");
        let pins: Vec<String> = s
            .conn()
            .prepare("SELECT target FROM srv_pins WHERE space = ?1 ORDER BY at")?
            .query_map([&space], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let members: Vec<Value> = if mine {
            vec![]
        } else {
            let ids: Vec<(String, String)> = s
                .conn()
                .prepare("SELECT account, role FROM members WHERE space = ?1 ORDER BY account")?
                .query_map([&space], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            ids.into_iter()
                .map(|(a, r)| {
                    let mut p = person(s, &a);
                    p["role"] = json!(r);
                    p
                })
                .collect()
        };
        let data = json!({
            "format": FORMAT, "version": 1, "scope": scope, "exported_at": now_ms(),
            "exported_by": person(s, &account),
            "server": {"name": srv.config.name, "url": srv.config.public_url},
            "space": {"id": space, "name": name, "topic": topic, "kind": kind},
            "members": members, "pins": pins, "posts": out_posts, "docs": out_docs,
        });
        // The signed events, with the keys that signed them.
        let entries: Vec<_> = s
            .space_events(&space, 0, MAX_EVENTS)?
            .into_iter()
            .filter(|e| !mine || e.event.event.author == account)
            .collect();
        let mut devs: Vec<String> = entries
            .iter()
            .flat_map(|e| {
                let mut v = vec![e.event.event.device.clone()];
                if let Some(r) = &e.redaction {
                    v.push(r.event.device.clone());
                }
                v
            })
            .collect();
        devs.sort();
        devs.dedup();
        let mut devices = vec![];
        for d in devs {
            if let Some(dv) = s.device(&d)? {
                devices.push(json!({"id": dv.id, "account": dv.account, "public": dv.public}));
            }
        }
        let body = json!({
            "format": BUNDLE_FORMAT, "version": 1, "scope": scope, "exported_at": now_ms(),
            "server": {"name": srv.config.name, "url": srv.config.public_url, "bot": srv.bot.account},
            "key": srv.bot.key.public().to_b64(),
            "space": {"id": space, "name": name},
            "entries": entries, "devices": devices,
        });
        let bytes = canonical::to_vec(&body);
        let digest = hex::encode(Sha256::digest(&bytes));
        let sig = b64(&srv.bot.key.sign(BUNDLE_CTX, &bytes));
        let bundle = json!({"bundle": body, "digest": digest, "sig": sig});
        Ok((data, md, html, bundle))
    })?;
    zip.push(("space.json".into(), serde_json::to_vec_pretty(&data)?));
    zip.push(("space.md".into(), md.into_bytes()));
    zip.push(("index.html".into(), html.into_bytes()));
    zip.push(("bundle.json".into(), serde_json::to_vec(&bundle)?));
    let mut files = serde_json::Map::new();
    for (p, b) in &zip {
        files.insert(p.clone(), json!(hex::encode(Sha256::digest(b))));
    }
    let manifest = json!({"format": FORMAT, "version": 1, "export": id, "files": files,
                          "key": srv.bot.key.public().to_b64()});
    let mbytes = canonical::to_vec(&manifest);
    let digest = hex::encode(Sha256::digest(&mbytes));
    let sig = b64(&srv.bot.key.sign(MANIFEST_CTX, &mbytes));
    zip.push((
        "manifest.json".into(),
        serde_json::to_vec_pretty(&json!({"manifest": manifest, "digest": digest, "sig": sig}))?,
    ));
    let refs: Vec<(&str, &[u8])> = zip
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let out = crate::smelter::zip::write(&refs);
    let d = dir(srv);
    std::fs::create_dir_all(&d)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = zip_path(srv, id)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &out)?;
    std::fs::rename(&tmp, &path)?;
    Ok((out.len() as u64, digest))
}

/// Deletes exports past their time.
fn sweep(srv: &crate::Server, s: &Store) -> Result<()> {
    let old: Vec<String> = s
        .conn()
        .prepare("SELECT id FROM srv_exports WHERE expires_at IS NOT NULL AND expires_at < ?1")?
        .query_map([now_ms()], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in old {
        if let Ok(p) = zip_path(srv, &id) {
            let _ = std::fs::remove_file(p);
        }
        s.conn().execute(
            "UPDATE srv_exports SET state = 'expired', expires_at = NULL WHERE id = ?1",
            [&id],
        )?;
    }
    Ok(())
}

fn job_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let id: String = r.get(0)?;
    let state: String = r.get(4)?;
    Ok(json!({
        "export": id, "space": r.get::<_, String>(1)?, "scope": r.get::<_, String>(2)?,
        "state": state, "error": r.get::<_, Option<String>>(3)?, "size": r.get::<_, Option<i64>>(5)?,
        "digest": r.get::<_, Option<String>>(6)?, "created_at": r.get::<_, i64>(7)?,
        "expires_at": r.get::<_, Option<i64>>(8)?,
        "download": if state == "done" { json!(format!("/v1/exports/{id}/download")) } else { Value::Null },
    }))
}

const COLS: &str = "id, space, scope, error, state, size, digest, created_at, expires_at";

pub fn jobs(srv: &crate::Server, s: &Store, account: &str) -> Result<Value> {
    sweep(srv, s)?;
    let v: Vec<Value> = s
        .conn()
        .prepare(&format!(
            "SELECT {COLS} FROM srv_exports WHERE account = ?1 ORDER BY created_at DESC LIMIT 50"
        ))?
        .query_map([account], job_json)?
        .collect::<Result<_, _>>()?;
    Ok(json!(v))
}

pub fn job(srv: &crate::Server, s: &Store, account: &str, id: &str) -> Result<Value> {
    sweep(srv, s)?;
    s.conn()
        .query_row(
            &format!("SELECT {COLS} FROM srv_exports WHERE id = ?1 AND account = ?2"),
            params![id, account],
            job_json,
        )
        .optional()?
        .context("not found: no such export")
}

#[derive(Deserialize)]
struct StartReq {
    space: String,
    #[serde(default = "whole")]
    scope: String,
}

fn whole() -> String {
    "space".into()
}

async fn start_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<StartReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    // A whole space holds what others wrote: the password, freshly.
    if b.scope != "mine" {
        crate::sessions::require_fresh(&srv, &h).await?;
    }
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || start(&s2, &a.account, &b.space, &b.scope)).await?,
    ))
}

async fn list_route(State(srv): State<Shared>, h: HeaderMap) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| jobs(&s2, s, &a.account))).await?,
    ))
}

async fn job_route(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| job(&s2, s, &a.account, &id))).await?,
    ))
}

async fn download_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    let (bytes, name) = blocking(move || {
        let j = s2.with_store(|s| job(&s2, s, &a.account, &id))?;
        ensure!(
            j["state"] == "done",
            "not found: that export isn't ready, or it expired"
        );
        let bytes = std::fs::read(zip_path(&s2, &id)?).context("not found: that export expired")?;
        Ok((bytes, format!("{id}.zip")))
    })
    .await?;
    let mut r = bytes.into_response();
    let hs = r.headers_mut();
    hs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        hs.insert(header::CONTENT_DISPOSITION, v);
    }
    hs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(r)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/exports", get(list_route).post(start_route))
        .route("/v1/exports/{id}", get(job_route))
        .route("/v1/exports/{id}/download", get(download_route))
}
