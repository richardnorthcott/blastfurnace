// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docs & Files (feature `docs`): a space's files with their earlier
//! versions, and links to documents kept in Google Docs, Dropbox and the
//! like. A link's address is all that is known of it: nothing here or on
//! the server opens it, so a private document's title never leaks.

use crate::actions::{os, s};
use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::{DocRow, DocVersionRow};
use blastfurnace_proto::docs::{link_name, service, DocKind};
use blastfurnace_proto::e2ee::UNREADABLE;
use blastfurnace_proto::{new_id, FileRef, Op};
use serde_json::{json, Value};

/// A doc and its versions, catching up with the server first if this
/// device hasn't seen it yet.
fn doc(c: &Client, id: &str) -> Result<(DocRow, Vec<DocVersionRow>)> {
    let me = c.require_session()?.account;
    match c.with_store(|st| st.doc(&me, id)) {
        Ok(d) => Ok(d),
        Err(_) => {
            let _ = c.sync_if_idle();
            c.with_store(|st| st.doc(&me, id))
        }
    }
}

fn kind_of(d: &DocRow) -> DocKind {
    match d.kind.as_str() {
        "link" => DocKind::Link,
        _ => DocKind::File,
    }
}

/// Text given, trimmed; an empty one clears.
fn text(r: &Value, k: &str) -> Option<String> {
    r[k].as_str().map(|v| v.trim().to_string())
}

/// `a / b/` as people type it, as the record has it: `a/b`.
fn folder(r: &Value) -> Option<String> {
    let v = r["folder"].as_str()?;
    Some(
        v.split('/')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// The op is checked here first, so nothing is uploaded for one that the
/// server would refuse.
fn checked(op: Op) -> Result<Op> {
    op.validate().map_err(|e| {
        let m = e.to_string();
        match m.starts_with("invalid: ") {
            true => e,
            false => anyhow::anyhow!("invalid: {m}"),
        }
    })?;
    Ok(op)
}

fn good_url(url: &str) -> Result<()> {
    blastfurnace_proto::docs::check_url(url).map_err(|e| anyhow::anyhow!("invalid: {e}"))
}

fn answer(c: &Client, id: &str, sent: &Value) -> Result<Value> {
    let mut out = json!({"doc": id, "event": sent["event"], "pending": sent["pending"]});
    if let Ok((d, _)) = doc(c, id) {
        out["item"] = json!(d);
    }
    Ok(out)
}

fn new_version(
    c: &Client,
    space: &str,
    id: &str,
    file: FileRef,
    note: String,
    restores: Option<String>,
) -> Result<(String, Value)> {
    let version = new_id("dv");
    let sent = c.submit_now(
        space,
        checked(Op::DocVersion {
            doc: id.to_string(),
            version: version.clone(),
            file,
            note,
            restores,
            from: None,
        })?,
    )?;
    Ok((version, sent))
}

pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    match action {
        "doc_link" => {
            let url = s(r, "url")?.trim();
            good_url(url)?;
            Ok(json!({"url": url, "service": service(url), "name": link_name(url)}))
        }
        "docs" => {
            let me = c.require_session()?.account;
            let mut all = c.with_store(|st| st.docs(&me, s(r, "space")?))?;
            if let Some(q) = os(r, "query") {
                let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
                all.retain(|d| {
                    let hay = format!(
                        "{}\n{}\n{}\n{}\n{}",
                        d.name,
                        d.note,
                        d.folder,
                        d.service.as_ref().map(|s| s.name.as_str()).unwrap_or(""),
                        d.current
                            .as_ref()
                            .map(|v| v.file.name.as_str())
                            .unwrap_or("")
                    )
                    .to_lowercase();
                    words.iter().all(|w| hay.contains(w))
                });
            }
            Ok(json!(all))
        }
        "doc" => {
            let (d, versions) = doc(c, s(r, "doc")?)?;
            let mut out = json!(d);
            out["history"] = json!(versions);
            Ok(out)
        }
        "doc_add" => {
            let space = s(r, "space")?;
            let id = new_id("dc");
            let url = os(r, "url").map(|u| u.trim().to_string());
            let given = r.get("file").filter(|f| !f.is_null());
            let op = |kind, name: String, url| {
                checked(Op::DocSet {
                    doc: id.clone(),
                    doc_kind: kind,
                    name,
                    url,
                    note: text(r, "note").unwrap_or_default(),
                    folder: folder(r).unwrap_or_default(),
                    post: os(r, "post"),
                    from: None,
                })
            };
            let name = text(r, "name").filter(|n| !n.is_empty());
            match (url, given) {
                (Some(u), None) => {
                    good_url(&u)?;
                    let name = name.unwrap_or_else(|| link_name(&u));
                    let sent = c.submit_now(space, op(DocKind::Link, name, Some(u))?)?;
                    answer(c, &id, &sent)
                }
                (None, Some(v)) => {
                    c.may_hold_files(space)?;
                    // The words are checked before the file goes up.
                    op(
                        DocKind::File,
                        name.clone().unwrap_or_else(|| "file".into()),
                        None,
                    )?;
                    let sess = c.require_session()?;
                    let file = c.file_ref(&sess, v)?;
                    let name = name.unwrap_or_else(|| file.name.clone());
                    c.submit_now(space, op(DocKind::File, name, None)?)?;
                    match new_version(c, space, &id, file, String::new(), None) {
                        Ok((_, sent)) => answer(c, &id, &sent),
                        Err(e) => {
                            // Nothing to open: don't leave its name behind.
                            let _ = c.submit_now(space, Op::Delete { target: id.clone() });
                            Err(e)
                        }
                    }
                }
                _ => bail!("invalid: give either url (a link) or file"),
            }
        }
        "doc_edit" => {
            let id = s(r, "doc")?;
            let (d, _) = doc(c, id)?;
            ensure!(
                d.name != UNREADABLE,
                "e2ee: this device can't read that, so it can't change it"
            );
            let kind = kind_of(&d);
            let url = match (kind, os(r, "url")) {
                (DocKind::File, Some(_)) => bail!("invalid: a file has no address"),
                (DocKind::File, None) => None,
                (DocKind::Link, Some(u)) => Some(u.trim().to_string()),
                (DocKind::Link, None) => d.url,
            };
            let sent = c.submit_now(
                &d.space,
                checked(Op::DocSet {
                    doc: id.to_string(),
                    doc_kind: kind,
                    name: text(r, "name").unwrap_or(d.name),
                    url,
                    note: text(r, "note").unwrap_or(d.note),
                    folder: folder(r).unwrap_or(d.folder),
                    post: match r.get("post") {
                        Some(_) => os(r, "post"),
                        None => d.post,
                    },
                    from: None,
                })?,
            )?;
            answer(c, id, &sent)
        }
        "doc_version_add" => {
            let id = s(r, "doc")?;
            let (d, _) = doc(c, id)?;
            ensure!(
                kind_of(&d) == DocKind::File,
                "invalid: a link has no versions here; the service it opens keeps them"
            );
            let note = text(r, "note").unwrap_or_default();
            ensure!(
                note.len() <= blastfurnace_proto::docs::MAX_NOTE,
                "invalid: a note is at most {} bytes",
                blastfurnace_proto::docs::MAX_NOTE
            );
            c.may_hold_files(&d.space)?;
            let sess = c.require_session()?;
            let file = c.file_ref(
                &sess,
                r.get("file")
                    .filter(|f| !f.is_null())
                    .context("invalid: file is required")?,
            )?;
            // The same bytes again would only fill the list.
            if let Some(v) = &d.current {
                ensure!(
                    v.file.sha256 != file.sha256,
                    "invalid: that is the same as version {}, the current one",
                    v.n
                );
            }
            let (version, sent) = new_version(c, &d.space, id, file, note, None)?;
            let mut out = answer(c, id, &sent)?;
            out["version"] = json!(version);
            Ok(out)
        }
        "doc_restore" => {
            let id = s(r, "doc")?;
            let want = s(r, "version")?;
            let (d, versions) = doc(c, id)?;
            let v = versions
                .into_iter()
                .find(|v| v.id == want)
                .context("not found: no such version")?;
            ensure!(!v.current, "invalid: that is the current version already");
            let (version, sent) = new_version(c, &d.space, id, v.file, String::new(), Some(v.id))?;
            let mut out = answer(c, id, &sent)?;
            out["version"] = json!(version);
            Ok(out)
        }
        "doc_delete" => {
            let id = s(r, "doc")?;
            let (d, versions) = doc(c, id)?;
            let target = match os(r, "version") {
                Some(v) => {
                    ensure!(
                        versions.iter().any(|x| x.id == v),
                        "not found: no such version"
                    );
                    v
                }
                None => id.to_string(),
            };
            let sent = c.submit_now(
                &d.space,
                Op::Delete {
                    target: target.clone(),
                },
            )?;
            Ok(json!({"deleted": target, "event": sent["event"], "pending": sent["pending"]}))
        }
        _ => bail!("unknown action {action}"),
    }
}
