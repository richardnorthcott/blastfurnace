// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docs & Files (feature `docs`): a space's files, which keep their
//! earlier versions, and links to documents kept elsewhere.
//!
//! Whoever may attach files may add to the shelf, change what is on it and
//! give a file a new version; every change says who made it. Deleting is
//! for whoever added the thing, or an admin. Every version's file is held
//! until that version or the whole file is deleted, so an older one can be
//! opened, or brought back as a new version, at any time.

use crate::apply::REDACTED;
use crate::origin::{brought, origin_json, whose, Brought};
use crate::{Attached, Person, Store};
use anyhow::{anyhow, ensure, Result};
use blastfurnace_proto::docs::{service, DocKind, Service, MAX_VERSIONS};
use blastfurnace_proto::e2ee::{SEALED_URL, UNREADABLE};
use blastfurnace_proto::origin::Origin;
use blastfurnace_proto::FileRef;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

fn kind_name(k: DocKind) -> &'static str {
    match k {
        DocKind::File => "file",
        DocKind::Link => "link",
    }
}

/// A `doc_set`, as the engine applies it.
pub(crate) struct DocSet<'a> {
    pub doc: &'a str,
    pub kind: DocKind,
    pub name: &'a str,
    pub url: Option<&'a str>,
    pub note: &'a str,
    pub folder: &'a str,
    pub post: Option<&'a str>,
    pub from: Option<&'a Origin>,
}

/// Whether a doc may say it is talked about on `post`: one of its space, or
/// the one it named already, which may have been deleted since.
pub(crate) fn may_point_at(c: &Connection, space: &str, doc: &str, post: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM posts WHERE id = ?1 AND space = ?2 AND deleted = 0)
             OR EXISTS(SELECT 1 FROM docs WHERE id = ?3 AND post = ?1)",
        [post, space, doc],
        |r| r.get(0),
    )?)
}

pub(crate) fn apply_doc(
    c: &Connection,
    seq: i64,
    me: &str,
    space: &str,
    ts: i64,
    d: &DocSet,
) -> Result<()> {
    let old: Option<(String, String, bool)> = c
        .query_row(
            "SELECT space, kind, deleted FROM docs WHERE id = ?1",
            [d.doc],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((s, kind, deleted)) = &old {
        ensure!(s == space, "that is in another space");
        ensure!(!deleted, "that was deleted");
        ensure!(
            kind == kind_name(d.kind),
            "a file can't become a link, or a link a file"
        );
    }
    c.execute(
        "INSERT INTO docs(id, space, kind, name, url, note, folder, created_by, created_at,
                          updated_by, updated_at, first_seq, seq, post, brought)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8, ?9, ?10, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, url = excluded.url, note = excluded.note,
           folder = excluded.folder, post = excluded.post, updated_by = excluded.updated_by,
           updated_at = excluded.updated_at, seq = excluded.seq",
        params![
            d.doc,
            space,
            kind_name(d.kind),
            d.name,
            d.url,
            d.note,
            d.folder,
            whose(me, d.from),
            d.from.map_or(ts, |f| f.at),
            seq,
            d.post,
            origin_json(me, d.from)
        ],
    )?;
    Ok(())
}

/// A `doc_version`, as the engine applies it.
pub(crate) struct DocVersionSet<'a> {
    pub doc: &'a str,
    pub version: &'a str,
    pub file: &'a FileRef,
    pub note: &'a str,
    pub restores: Option<&'a str>,
    pub from: Option<&'a Origin>,
    /// This store is the host, which holds everything it checks against.
    pub host: bool,
}

pub(crate) fn apply_doc_version(
    c: &Connection,
    seq: i64,
    me: &str,
    space: &str,
    ts: i64,
    v: &DocVersionSet,
) -> Result<()> {
    let (s, kind, deleted): (String, String, bool) = c
        .query_row(
            "SELECT space, kind, deleted FROM docs WHERE id = ?1",
            [v.doc],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("no such file"))?;
    ensure!(s == space, "that file is in another space");
    ensure!(!deleted, "that file was deleted");
    ensure!(
        kind == "file",
        "a link has no versions here; the service it opens keeps them"
    );
    let taken: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM doc_versions WHERE id = ?1)",
        [v.version],
        |r| r.get(0),
    )?;
    ensure!(!taken, "there is already a version with that id");
    let last: i64 = c.query_row(
        "SELECT coalesce(max(n), 0) FROM doc_versions WHERE doc = ?1",
        [v.doc],
        |r| r.get(0),
    )?;
    if v.host {
        ensure!(
            last < MAX_VERSIONS,
            "invalid: a file keeps at most {MAX_VERSIONS} versions; add it as a new file"
        );
        if let Some(r) = v.restores {
            let old: Option<(String, String, bool)> = c
                .query_row(
                    "SELECT doc, file, deleted FROM doc_versions WHERE id = ?1",
                    [r],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (doc, file, gone) = old.ok_or_else(|| anyhow!("no such version to restore"))?;
            ensure!(
                doc == v.doc && !gone,
                "invalid: that version isn't one of this file's any more"
            );
            ensure!(
                file == v.file.id,
                "invalid: restoring a version keeps its file"
            );
        }
    }
    c.execute(
        "INSERT INTO doc_versions(id, doc, space, n, file, record, note, restores, by, at, seq, brought)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            v.version,
            v.doc,
            space,
            last + 1,
            v.file.id,
            serde_json::to_string(v.file)?,
            v.note,
            v.restores,
            whose(me, v.from),
            v.from.map_or(ts, |f| f.at),
            seq,
            origin_json(me, v.from)
        ],
    )?;
    Ok(())
}

/// What a `delete` may name here: a doc, or one version of a file.
pub(crate) struct Deletable {
    pub space: String,
    /// Who signed it: for something brought here, the integration.
    pub author: String,
    /// A file's only version left.
    pub only_one: bool,
}

pub(crate) fn deletable(c: &Connection, id: &str) -> Result<Option<Deletable>> {
    Ok(c.query_row(
        "SELECT space, coalesce(json_extract(brought, '$.by'), created_by), 0 FROM docs WHERE id = ?1
         UNION ALL
         SELECT v.space, coalesce(json_extract(v.brought, '$.by'), v.by), v.deleted = 0 AND d.deleted = 0 AND NOT EXISTS (
                    SELECT 1 FROM doc_versions o WHERE o.doc = v.doc AND o.id != v.id AND o.deleted = 0)
           FROM doc_versions v JOIN docs d ON d.id = v.doc WHERE v.id = ?1",
        [id],
        |r| {
            Ok(Deletable {
                space: r.get(0)?,
                author: r.get(1)?,
                only_one: r.get(2)?,
            })
        },
    )
    .optional()?)
}

/// Takes a doc, or one version of a file, off the shelf, and its words out
/// of the log. The file itself goes from the host when nothing holds it.
pub(crate) fn erase(c: &Connection, space: &str, id: &str, by: &str) -> Result<()> {
    c.execute(
        "UPDATE events SET redacted = 1, redacted_by = coalesce(redacted_by, ?2),
             json = json_remove(json_replace(json, '$.event.op.name', ?3, '$.event.op.url', ?5),
                                '$.event.op.note', '$.event.op.folder', '$.event.op.from', '$.event.e2ee')
         WHERE kind = 'doc_set' AND json_extract(json, '$.event.op.doc') = ?1 AND space = ?4",
        params![id, by, REDACTED, space, SEALED_URL],
    )?;
    c.execute(
        "UPDATE events SET redacted = 1, redacted_by = coalesce(redacted_by, ?2),
             json = json_remove(json_replace(json, '$.event.op.file.name', ?3), '$.event.op.note', '$.event.op.from')
         WHERE kind = 'doc_version' AND space = ?4
           AND ?1 IN (json_extract(json, '$.event.op.doc'), json_extract(json, '$.event.op.version'))",
        params![id, by, REDACTED, space],
    )?;
    c.execute(
        "UPDATE docs SET deleted = 1, name = '', note = '', folder = '', url = NULL,
             brought = json_remove(brought, '$.url') WHERE id = ?1",
        [id],
    )?;
    c.execute(
        "UPDATE doc_versions SET deleted = 1, note = '', record = json_replace(record, '$.name', ?2),
             brought = json_remove(brought, '$.url')
         WHERE ?1 IN (id, doc)",
        [id, REDACTED],
    )?;
    Ok(())
}

/// One version of a file, as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct DocVersionRow {
    pub id: String,
    /// 1 for the first. A deleted version leaves its number unused.
    pub n: i64,
    pub file: FileRef,
    pub note: String,
    pub by: Person,
    pub at: i64,
    /// The file as it is now.
    pub current: bool,
    /// The number of the version this one brought back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restores: Option<i64>,
    /// Brought from another tool: `by` and `at` are what that tool said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<Brought>,
}

/// A file or a link on Docs & Files, as apps show it.
#[derive(Debug, Clone, Serialize)]
pub struct DocRow {
    pub id: String,
    pub space: String,
    /// `file` or `link`.
    pub kind: String,
    pub name: String,
    pub note: String,
    pub folder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Where a link's document is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
    pub created_by: Person,
    pub created_at: i64,
    /// The last change to it: a new version counts.
    pub updated_by: Person,
    pub updated_at: i64,
    /// A file's current version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<DocVersionRow>,
    /// How many versions are kept, and the bytes they take together. The
    /// same file under two versions counts once.
    pub versions: i64,
    pub bytes: i64,
    /// The post it is talked about on, while that is there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// Brought from another tool: `created_by` and `created_at` are what
    /// that tool said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brought: Option<Brought>,
    /// Whether whoever asks may delete it.
    pub can_delete: bool,
}

impl Store {
    /// A file's versions, newest first.
    pub fn doc_versions(&self, doc: &str) -> Result<Vec<DocVersionRow>> {
        type R = (
            String,
            i64,
            String,
            String,
            Option<String>,
            String,
            i64,
            Option<String>,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(
                "SELECT id, n, record, note, restores, by, at, brought FROM doc_versions
                 WHERE doc = ?1 AND deleted = 0 ORDER BY n DESC",
            )?
            .query_map([doc], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = vec![];
        for (i, (id, n, record, note, restores, by, at, from_there)) in rows.into_iter().enumerate()
        {
            let from = match restores {
                Some(r) => self
                    .conn()
                    .query_row("SELECT n FROM doc_versions WHERE id = ?1", [r], |x| {
                        x.get(0)
                    })
                    .optional()?,
                None => None,
            };
            out.push(DocVersionRow {
                id,
                n,
                file: serde_json::from_str(&record)?,
                note,
                by: self.person(&by)?,
                at,
                current: i == 0,
                restores: from,
                brought: brought(from_there),
            });
        }
        Ok(out)
    }

    /// Without asking whether `viewer` belongs to the space.
    pub fn doc_rows(&self, viewer: &str, space: &str, only: Option<&str>) -> Result<Vec<DocRow>> {
        type R = (
            String,
            String,
            String,
            Option<String>,
            String,
            String,
            String,
            i64,
            String,
            i64,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<R> = self
            .conn()
            .prepare_cached(
                "SELECT id, kind, name, url, note, folder, created_by, created_at, updated_by, updated_at,
                        (SELECT p.id FROM posts p WHERE p.id = docs.post AND p.deleted = 0), brought
                 FROM docs WHERE space = ?1 AND deleted = 0 AND (?2 IS NULL OR id = ?2)",
            )?
            .query_map(params![space, only], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let admin = self.can(viewer, space, "manage.posts")?;
        let mut out = vec![];
        for (id, kind, name, url, note, folder, by, at, up_by, up_at, post, from_there) in rows {
            let from_there = brought(from_there);
            let versions = if kind == "file" {
                self.doc_versions(&id)?
            } else {
                vec![]
            };
            // A file whose first version hasn't come has nothing to open.
            if kind == "file" && versions.is_empty() {
                continue;
            }
            let mut seen = std::collections::HashSet::new();
            let bytes = versions
                .iter()
                .filter(|v| seen.insert(v.file.id.clone()))
                .map(|v| v.file.size as i64)
                .sum();
            let count = versions.len() as i64;
            let current = versions.into_iter().next();
            let (up_by, up_at) = match &current {
                Some(v) if v.at >= up_at => (v.by.clone(), v.at),
                _ => (self.person(&up_by)?, up_at),
            };
            // Sealed words this device has no key for: there is nowhere to go.
            let url = url.filter(|u| u != SEALED_URL);
            out.push(DocRow {
                space: space.to_string(),
                service: url.as_deref().map(service),
                can_delete: admin || from_there.as_ref().map_or(&by, |b| &b.by) == viewer,
                post,
                brought: from_there,
                created_by: self.person(&by)?,
                created_at: at,
                updated_by: up_by,
                updated_at: up_at,
                folder: if folder == UNREADABLE {
                    String::new()
                } else {
                    folder
                },
                note: if note == UNREADABLE {
                    String::new()
                } else {
                    note
                },
                id,
                kind,
                name,
                url,
                current,
                versions: count,
                bytes,
            });
        }
        out.sort_by_cached_key(|d| (d.folder.to_lowercase(), d.name.to_lowercase(), d.id.clone()));
        Ok(out)
    }

    /// A space's Docs & Files, by folder and name.
    pub fn docs(&self, viewer: &str, space: &str) -> Result<Vec<DocRow>> {
        ensure!(
            self.role(space, viewer)?.is_some(),
            "not found: no such space"
        );
        self.doc_rows(viewer, space, None)
    }

    /// One file or link, with every version kept, newest first.
    pub fn doc(&self, viewer: &str, id: &str) -> Result<(DocRow, Vec<DocVersionRow>)> {
        let gone = || anyhow!("not found: no such file or link");
        let space: String = self
            .conn()
            .query_row("SELECT space FROM docs WHERE id = ?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(gone)?;
        ensure!(self.role(&space, viewer)?.is_some(), gone());
        let d = self
            .doc_rows(viewer, &space, Some(id))?
            .pop()
            .ok_or_else(gone)?;
        let v = self.doc_versions(id)?;
        Ok((d, v))
    }

    /// Where Docs & Files holds a file: every version not deleted.
    pub(crate) fn docs_holding(&self, space: Option<&str>, file: &str) -> Result<Vec<Attached>> {
        let rows: Vec<(String, String, String, String, i64, i64)> = self
            .conn()
            .prepare_cached(
                "SELECT v.space, v.doc, v.record, coalesce(json_extract(v.brought, '$.by'), v.by), v.at, v.seq
                 FROM doc_versions v JOIN docs d ON d.id = v.doc AND d.deleted = 0
                 WHERE v.file = ?1 AND v.deleted = 0 AND (?2 IS NULL OR v.space = ?2) ORDER BY v.seq",
            )?
            .query_map(params![file, space], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(space, doc, record, by, at, seq)| {
                Ok(Attached {
                    space,
                    target: doc.clone(),
                    post: doc,
                    file: serde_json::from_str(&record)?,
                    by,
                    at,
                    seq,
                })
            })
            .collect()
    }

    /// Whether a version of a file here ever was this file.
    pub(crate) fn doc_ever_held(&self, file: &str) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM doc_versions WHERE file = ?1)",
            [file],
            |r| r.get(0),
        )?)
    }

    /// The first log entry of a doc, or of the doc a version is of.
    pub fn doc_first_seq(&self, id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT first_seq FROM docs WHERE id = ?1
                    OR id = (SELECT doc FROM doc_versions WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Who added a doc, or a version of one.
    pub fn doc_author(&self, id: &str) -> Result<Option<String>> {
        Ok(deletable(self.conn(), id)?.map(|d| d.author))
    }
}
