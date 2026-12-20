// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SharePoint and OneDrive: choosing what a connection follows by name,
//! following a whole library with its subfolders, and attaching its files.
//!
//! **Choosing.** After sign-in a connection follows nothing until a space
//! admin chooses a library or folder ([`choose`]). Asked without `confirm`
//! it only answers how many files there are, whose sign-in reads them and
//! how many people could then read them; nothing is followed. The
//! connection reads as the one person who signed in, so a space's members
//! may come to see files they can't open in SharePoint: that is the
//! admin's choice to make, and it is put to them. Someone's own OneDrive is
//! shown to, and chosen by, only the person who signed in with it.
//!
//! **Following.** [`sync`] reads the library with Graph's delta query. The
//! first round lists everything, page by page; the delta link it ends with
//! brings only changes the next time. Progress is saved after every page,
//! so a busy Microsoft or a restart loses nothing. Folders are tracked by
//! id, because a renamed or moved folder comes without what's in it. When
//! Microsoft forgets the delta link (410) the listing starts again and
//! what it no longer has goes.
//!
//! Connections from before choosing existed keep to [`list_old`]: the
//! files directly in one folder, without their text.

use super::graph::{api, not_before, Graph};
use super::{can_manage, enc, load, office, state_key, Item, TEXT_CAP};
use crate::{auth, blocking, db, library, ApiResult, Server, Shared};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use blastfurnace_engine::Store;
use blastfurnace_proto::{new_id, now_ms};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_sp_state(
    source TEXT PRIMARY KEY,
    state TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_sp_items(
    source TEXT NOT NULL,
    item TEXT NOT NULL,
    parent TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL,
    folder INTEGER NOT NULL,
    link TEXT NOT NULL,
    kind TEXT NOT NULL,
    modified TEXT NOT NULL,
    by_name TEXT NOT NULL,
    size INTEGER NOT NULL,
    malware INTEGER NOT NULL DEFAULT 0,
    -- The folder names down to the file, once placed
    path TEXT NOT NULL DEFAULT '',
    -- The listing that last named it
    gen INTEGER NOT NULL,
    gone INTEGER NOT NULL DEFAULT 0,
    -- A folder inside what's followed: 1, outside: 0, not placed yet: -1
    inside INTEGER NOT NULL DEFAULT -1,
    -- The version whose text was read, and how that went
    text_of TEXT,
    text_state TEXT,
    PRIMARY KEY(source, item)
);
CREATE INDEX IF NOT EXISTS srv_sp_items_parent ON srv_sp_items(source, parent);
"#;

/// Cards one connection may keep.
const MAX_FILES: usize = 2_000;
/// Cards all file stores leave the Library's other shelves: a notebook
/// holds 5,000 documents.
const LIBRARY_ROOM: i64 = 4_000;
/// Files and folders of a library kept track of.
const MAX_ITEMS: i64 = 100_000;
/// Pages read in one sync; the next one goes on from there.
const MAX_PAGES: usize = 500;
/// Documents read for their text in one sync.
const MAX_TEXTS: usize = 500;
/// How long one sync may take.
const MAX_TIME: Duration = Duration::from_secs(8 * 60);
/// How long a sync waits for a busy Microsoft before leaving it be.
const PATIENCE: Duration = Duration::from_secs(90);
/// The same, with a person waiting for the answer.
const PATIENCE_ASKED: Duration = Duration::from_secs(8);

const FIELDS: &str =
    "id,name,folder,file,package,size,webUrl,lastModifiedDateTime,lastModifiedBy,parentReference,malware";

struct Caps {
    files: usize,
    items: i64,
    texts: usize,
}

/// The limits. A development build's tests may set smaller ones.
fn caps(cfg: &Value) -> Caps {
    let n = |k: &str, d: u64| match cfg[k].as_u64() {
        Some(n) if cfg!(debug_assertions) => n,
        _ => d,
    };
    Caps {
        files: n("test_files", MAX_FILES as u64) as usize,
        items: n("test_items", MAX_ITEMS as u64) as i64,
        texts: n("test_texts", MAX_TEXTS as u64) as usize,
    }
}

// MARK: addresses at Graph

/// An id as one path segment. Graph's ids are opaque; none is only dots.
fn seg(id: &str) -> Result<String> {
    ensure!(
        !id.is_empty() && id.len() <= 500 && !id.chars().all(|c| c == '.'),
        "invalid: that isn't an id"
    );
    Ok(enc(id))
}

/// Path names, one by one, as an address holds them.
fn segs(names: &[String]) -> Result<String> {
    Ok(names
        .iter()
        .map(|n| seg(n))
        .collect::<Result<Vec<_>>>()?
        .join("/"))
}

pub(super) fn item_path(drive: &str, item: &str) -> Result<String> {
    Ok(format!("/drives/{}/items/{}", seg(drive)?, seg(item)?))
}

fn text_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(1000)
        .collect()
}

/// A link to show: https, and nothing that ends a Markdown link early.
fn link_of(v: &Value) -> String {
    let l = v.as_str().unwrap_or("");
    if !l.starts_with("https://") || l.len() > 4000 {
        return String::new();
    }
    l.replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace(char::is_whitespace, "%20")
}

fn by_of(f: &Value) -> String {
    let by = &f["lastModifiedBy"];
    let n = text_of(&by["user"]["displayName"]);
    if n.is_empty() {
        text_of(&by["application"]["displayName"])
    } else {
        n
    }
}

/// What a file is, in words.
fn kind_of(f: &Value) -> String {
    if f["package"].is_object() {
        return "OneNote notebook".into();
    }
    let name = f["name"].as_str().unwrap_or("").to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |e| e.1);
    match ext {
        "doc" | "docx" => "Word document".into(),
        "xls" | "xlsx" => "Excel workbook".into(),
        "ppt" | "pptx" => "PowerPoint presentation".into(),
        "pdf" => "PDF".into(),
        "csv" => "CSV".into(),
        "md" | "markdown" => "Markdown".into(),
        "txt" | "text" => "Text".into(),
        _ => match f["file"]["mimeType"].as_str() {
            Some(m) if !m.is_empty() => text_of(&json!(m)),
            _ => "file".into(),
        },
    }
}

// MARK: connections from before choosing

/// The files and folders directly in one folder, as these connections
/// always had them: `drive` is a path such as `/sites/{site-id}/drive`.
pub(super) async fn list_old(srv: &Shared, id: &str, cfg: &Value) -> Result<(Vec<Item>, bool)> {
    let drive = cfg["drive"].as_str().unwrap_or("/me/drive");
    ensure!(
        drive.starts_with('/')
            && !drive.contains(['?', '#', '\\', '%'])
            && !drive.split('/').any(|p| p == ".." || p == "."),
        "invalid: drive is a path such as /sites/{{site-id}}/drive"
    );
    let at = match cfg["folder"].as_str().filter(|f| !f.is_empty()) {
        Some(f) => format!("{drive}/items/{}", seg(f)?),
        None => format!("{drive}/root"),
    };
    let mut g = Graph::open(srv, id, PATIENCE).await?;
    let mut items = vec![];
    let mut next = Some(format!("{at}/children?$top=200&$select={FIELDS}"));
    while let Some(at) = next.take() {
        let v = g.json(&at).await?;
        for f in v["value"].as_array().into_iter().flatten() {
            if items.len() >= MAX_FILES {
                return Ok((items, false));
            }
            items.push(Item {
                id: text_of(&f["id"]),
                name: text_of(&f["name"]),
                link: link_of(&f["webUrl"]),
                kind: if f["folder"].is_object() {
                    "folder".into()
                } else {
                    f["file"]["mimeType"].as_str().unwrap_or("file").into()
                },
                modified: text_of(&f["lastModifiedDateTime"]),
                by: by_of(f),
                text: None,
            });
        }
        next = v["@odata.nextLink"].as_str().map(str::to_string);
    }
    Ok((items, true))
}

// MARK: looking around

/// Where in SharePoint: a site, a library, or a folder in one.
#[derive(Debug, Clone, Default)]
struct Place {
    kind: String,
    name: String,
    url: String,
    site: Option<String>,
    drive: Option<String>,
    folder: Option<String>,
}

impl Place {
    /// As a row of a listing; a folder also says which library it's in.
    fn row(&self) -> Value {
        let mut o = json!({"name": self.name, "kind": self.kind, "url": self.url});
        match self.kind.as_str() {
            "site" => o["id"] = json!(self.site),
            "library" => o["id"] = json!(self.drive),
            _ => {
                o["id"] = json!(self.folder);
                o["drive"] = json!(self.drive);
            }
        }
        if let (Some(s), true) = (&self.site, self.kind != "site") {
            o["site"] = json!(s);
        }
        o
    }
}

#[derive(Deserialize, Default)]
struct BrowseReq {
    site: Option<String>,
    drive: Option<String>,
    folder: Option<String>,
    query: Option<String>,
    url: Option<String>,
    next: Option<String>,
}

fn given(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// A connection for choosing with: the caller runs its space, and it is
/// Microsoft's. Answers whether the caller is the person it reads as.
fn choosing(s: &Store, id: &str, actor: &str) -> Result<(String, Value, bool)> {
    let (space, provider, _, cfg, _) = load(s, id)?;
    ensure!(
        library::member(s, &space, actor)? || db::is_admin(s, actor)?,
        "not found"
    );
    ensure!(
        can_manage(s, &space, actor)?,
        "forbidden: space admins choose what a file store follows"
    );
    ensure!(
        provider == "microsoft",
        "invalid: only OneDrive and SharePoint connections are chosen this way"
    );
    let own = signer(s, id, &cfg)? == actor;
    Ok((space, cfg, own))
}

/// Whose Microsoft account it reads as: who signed in last, or else who
/// made the connection.
fn signer(s: &Store, id: &str, cfg: &Value) -> Result<String> {
    if let Some(a) = cfg["signed_by"].as_str() {
        return Ok(a.to_string());
    }
    Ok(s.conn().query_row(
        "SELECT created_by FROM srv_file_sources WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?)
}

/// The `next` an app sends back: a path at Graph, signed for this
/// connection and this person, so it can't name anything else.
fn seal_next(s: &Store, id: &str, actor: &str, path: &str) -> Result<String> {
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path);
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(&state_key(s)?)?;
    m.update(format!("next.{id}.{actor}.{b}").as_bytes());
    Ok(format!("{b}.{}", hex::encode(m.finalize().into_bytes())))
}

fn open_next(s: &Store, id: &str, actor: &str, next: &str) -> Result<String> {
    let bad = || anyhow!("invalid: next is what the last answer gave");
    let (b, mac) = next.split_once('.').ok_or_else(bad)?;
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(&state_key(s)?)?;
    m.update(format!("next.{id}.{actor}.{b}").as_bytes());
    m.verify_slice(&hex::decode(mac).unwrap_or_default())
        .map_err(|_| bad())?;
    let p = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(b)
        .map_err(|_| bad())?;
    String::from_utf8(p).map_err(|_| bad())
}

/// Someone's own OneDrive, not a site's library.
fn personal(drive: &Value) -> bool {
    drive["driveType"].as_str() != Some("documentLibrary")
}

/// A library or OneDrive this person may look into and choose.
async fn drive(g: &mut Graph, id: &str, own: bool) -> Result<Value> {
    let d = g
        .json(&format!(
            "/drives/{}?$select=id,name,driveType,webUrl,owner,quota",
            seg(id)?
        ))
        .await?;
    ensure!(
        own || !personal(&d),
        "forbidden: that is someone's own OneDrive; only the person who signed in can look in it and choose it"
    );
    Ok(d)
}

fn drive_name(d: &Value) -> String {
    if personal(d) {
        "My files".into()
    } else {
        text_of(&d["name"])
    }
}

fn file_row(f: &Value) -> Value {
    let mut o = json!({
        "id": f["id"], "name": text_of(&f["name"]),
        "kind": if f["folder"].is_object() { "folder" } else { "file" },
        "url": link_of(&f["webUrl"]),
    });
    if let Some(d) = f["parentReference"]["driveId"].as_str() {
        o["drive"] = json!(d);
    }
    if let Some(n) = f["size"].as_i64() {
        o["size"] = json!(n);
    }
    if let Some(m) = f["lastModifiedDateTime"].as_str() {
        o["modified"] = json!(m);
    }
    let by = by_of(f);
    if !by.is_empty() {
        o["by"] = json!(by);
    }
    o
}

fn site_row(f: &Value) -> Value {
    let name = [&f["displayName"], &f["name"], &f["webUrl"]]
        .into_iter()
        .map(text_of)
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| "Site".into());
    json!({"id": f["id"], "name": name, "kind": "site", "url": link_of(&f["webUrl"])})
}

fn library_row(d: &Value) -> Value {
    json!({"id": d["id"], "name": drive_name(d), "kind": "library", "url": link_of(&d["webUrl"])})
}

/// Rows of whatever Graph listed: sites, libraries, or files and folders.
fn rows(v: &Value, own: bool) -> Vec<Value> {
    v["value"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            if f["driveType"].is_string() {
                return (own || !personal(f)).then(|| library_row(f));
            }
            if f["folder"].is_object() || f["file"].is_object() || f["package"].is_object() {
                return Some(file_row(f));
            }
            // A site. Everyone's OneDrive is one too; "My files" is the
            // way to one's own.
            let url = f["webUrl"].as_str().unwrap_or("");
            (f["remoteItem"].is_null() && !url.contains("/personal/")).then(|| site_row(f))
        })
        .collect()
}

async fn browse(srv: &Shared, actor: &str, id: &str, q: &BrowseReq) -> Result<Value> {
    let (cfg, own) = srv.with_store(|s| {
        let (_, cfg, own) = choosing(s, id, actor)?;
        Ok((cfg, own))
    })?;
    let mut g = Graph::open(srv, id, PATIENCE_ASKED).await?;
    let mut out = json!({"items": []});
    let mut first = vec![];
    let at = if let Some(n) = given(&q.next) {
        srv.with_store(|s| open_next(s, id, actor, n))?
    } else {
        if let Some(u) = given(&q.url) {
            // What the address is of, as one row: open it or choose it.
            let p = resolve(&mut g, u, own).await?;
            out["items"] = json!([p.row()]);
            return Ok(out);
        }
        let (site, folder) = (given(&q.site), given(&q.folder));
        let query = given(&q.query);
        if let Some(d) = given(&q.drive) {
            drive(&mut g, d, own).await?;
            let root = match folder {
                Some(f) => item_path(d, f)?,
                None => format!("/drives/{}/root", seg(d)?),
            };
            match query {
                // A quote inside the text is written twice.
                Some(t) => format!(
                    "{root}/search(q='{}')?$top=100&$select={FIELDS}",
                    enc(&t.replace('\'', "''"))
                ),
                None => format!("{root}/children?$top=100&$select={FIELDS}"),
            }
        } else if let Some(s) = site {
            format!("/sites/{}/drives?$select=id,name,driveType,webUrl", seg(s)?)
        } else {
            if own && query.is_none() {
                match g.json("/me/drive?$select=id,name,driveType,webUrl").await {
                    Ok(d) if d["id"].is_string() => first.push(library_row(&d)),
                    // No OneDrive, or the app wasn't allowed to read it.
                    Ok(_) => {}
                    Err(e) if api(&e).is_some_and(|a| a.status < 500 && a.status != 429) => {}
                    Err(e) => return Err(e),
                }
            }
            if cfg["access"] == "onedrive" {
                out["items"] = json!(first);
                return Ok(out);
            }
            format!("/sites?search={}&$top=100", enc(query.unwrap_or("*")))
        }
    };
    let v = match g.json(&at).await {
        Ok(v) => v,
        // A personal Microsoft account has no sites, and an app limited to
        // chosen sites can't search: its own files are still there.
        Err(e)
            if at.starts_with("/sites?")
                && api(&e).is_some_and(|a| matches!(a.status, 400 | 401 | 403)) =>
        {
            out["items"] = json!(first);
            out["note"] = json!("Microsoft didn't let this connection search for sites. Paste the address of a site, library or folder instead.");
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    first.extend(rows(&v, own));
    out["items"] = json!(first);
    if let Some(n) = v["@odata.nextLink"].as_str() {
        let p = g.relative(n)?;
        out["next"] = json!(srv.with_store(|s| seal_next(s, id, actor, &p))?);
    }
    Ok(out)
}

// MARK: pasted addresses

fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(s.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What an address from the browser or the Share button says.
#[derive(Debug, PartialEq)]
enum Pasted {
    /// A SharePoint host, and the names down from it.
    Path(String, Vec<String>),
    /// A sharing link, which only Microsoft can read.
    Shared,
}

fn parse_address(text: &str) -> Result<Pasted> {
    let bad = || {
        anyhow!("invalid: paste the address of a SharePoint site, library or folder, starting with https://")
    };
    ensure!(text.len() <= 8_000, bad());
    let u = reqwest::Url::parse(text.trim()).map_err(|_| bad())?;
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    ensure!(
        u.scheme() == "https" && u.username().is_empty() && u.password().is_none(),
        bad()
    );
    let sharepoint = [".sharepoint.com", ".sharepoint.us", ".sharepoint.cn"]
        .iter()
        .any(|t| host.ends_with(t));
    if !sharepoint {
        ensure!(host == "1drv.ms" || host == "onedrive.live.com", bad());
        return Ok(Pasted::Shared);
    }
    // A library's own page names the open folder in `id` (or `RootFolder`).
    let open = u
        .query_pairs()
        .find(|(k, v)| (k == "id" || k.eq_ignore_ascii_case("RootFolder")) && v.starts_with('/'))
        .map(|(_, v)| v.into_owned());
    let mut names: Vec<String> = match open {
        Some(p) => p.split('/').map(str::to_string).collect(),
        None => u
            .path()
            .split('/')
            .map(decode)
            .collect::<Option<_>>()
            .ok_or_else(bad)?,
    };
    names.retain(|n| !n.is_empty());
    ensure!(
        !names
            .iter()
            .any(|n| n == "." || n == ".." || n.contains('/')),
        bad()
    );
    // "Copy link" makes `/:f:/r/sites/…` (a path) or `/:f:/s/…` (a key).
    if names.first().is_some_and(|n| n.starts_with(':')) {
        if names.get(1).map(String::as_str) != Some("r") {
            return Ok(Pasted::Shared);
        }
        names.drain(..2);
    }
    // Pages of the site itself, and a library's list page.
    if let Some(i) = names.iter().position(|n| {
        n.eq_ignore_ascii_case("Forms")
            || n.eq_ignore_ascii_case("SitePages")
            || n.starts_with("_layouts")
            || n.to_ascii_lowercase().ends_with(".aspx")
    }) {
        names.truncate(i);
    }
    Ok(Pasted::Path(host, names))
}

/// The site, library or folder an address is of. A path is looked up as
/// Graph documents it: the site by its path, its libraries, then the
/// folder by its path in the library. A sharing link goes through Graph's
/// `shares`, only to look: the link isn't redeemed.
async fn resolve(g: &mut Graph, text: &str, own: bool) -> Result<Place> {
    let (host, names) = match parse_address(text)? {
        Pasted::Path(h, n) => (h, n),
        Pasted::Shared => {
            let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.trim());
            let f = g
                .json(&format!("/shares/u!{key}/driveItem?$select={FIELDS},root"))
                .await
                .map_err(|e| match api(&e) {
                    Some(a) if a.status < 429 => anyhow!("invalid: Microsoft didn't say what that sharing link is for. Open it in a browser and paste the address it shows"),
                    _ => e,
                })?;
            let d = f["parentReference"]["driveId"]
                .as_str()
                .context("invalid: that sharing link isn't for a library or folder")?;
            let d = drive(g, d, own).await?;
            return in_drive(&d, &f, None);
        }
    };
    let depth = match names.first().map(String::as_str) {
        Some("sites" | "teams" | "personal") => {
            ensure!(
                names.len() >= 2,
                "invalid: that address names no site; open one and paste its address"
            );
            2
        }
        _ => 0,
    };
    // A site may have sites in it, so look a little further down for the
    // library before saying it isn't there.
    let mut last = None;
    for n in depth..=names.len().min(depth + 3) {
        let at = if n == 0 {
            format!("/sites/{}", seg(&host)?)
        } else {
            format!("/sites/{}:/{}", seg(&host)?, segs(&names[..n])?)
        };
        let site = match g.json(&at).await {
            Ok(s) => s,
            Err(e) if n > depth && api(&e).is_some_and(|a| matches!(a.status, 400 | 404)) => break,
            Err(e) => return Err(e),
        };
        let sid = site["id"]
            .as_str()
            .context("invalid: Microsoft's answer had no site")?
            .to_string();
        let row = site_row(&site);
        let place = Place {
            kind: "site".into(),
            name: text_of(&row["name"]),
            url: text_of(&row["url"]),
            site: Some(sid.clone()),
            ..Place::default()
        };
        if n == names.len() {
            return Ok(place);
        }
        let v = g
            .json(&format!(
                "/sites/{}/drives?$select=id,name,driveType,webUrl",
                seg(&sid)?
            ))
            .await?;
        let target = format!("/{}", names.join("/")).to_lowercase();
        let found = v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let u = reqwest::Url::parse(d["webUrl"].as_str()?).ok()?;
                let p = decode(u.path())?.trim_end_matches('/').to_string();
                let low = p.to_lowercase();
                (target == low || target.starts_with(&format!("{low}/")))
                    .then(|| (p.split('/').filter(|x| !x.is_empty()).count(), d.clone()))
            })
            .max_by_key(|(n, _)| *n);
        if let Some((at, d)) = found {
            ensure!(
                own || !personal(&d),
                "forbidden: that is someone's own OneDrive; only the person who signed in can look in it and choose it"
            );
            let rest = &names[at..];
            let id = d["id"].as_str().unwrap_or("");
            if rest.is_empty() {
                return in_drive(&d, &json!({"root": {}, "folder": {}}), Some(sid));
            }
            let f = g
                .json(&format!(
                    "/drives/{}/root:/{}?$select={FIELDS}",
                    seg(id)?,
                    segs(rest)?
                ))
                .await?;
            return in_drive(&d, &f, Some(sid));
        }
        last = Some(place);
    }
    match last {
        Some(p) => bail!(
            "not found: the site {:?} has no library at that address",
            p.name
        ),
        None => bail!("not found: no site at that address"),
    }
}

fn in_drive(d: &Value, f: &Value, site: Option<String>) -> Result<Place> {
    let drive = d["id"].as_str().map(str::to_string);
    if !f["root"].is_null() {
        return Ok(Place {
            kind: "library".into(),
            name: drive_name(d),
            url: link_of(&d["webUrl"]),
            site,
            drive,
            folder: None,
        });
    }
    ensure!(
        f["folder"].is_object(),
        "invalid: that is the address of a file; paste the address of the folder it's in"
    );
    Ok(Place {
        kind: "folder".into(),
        name: text_of(&f["name"]),
        url: link_of(&f["webUrl"]),
        site,
        drive,
        folder: f["id"].as_str().map(str::to_string),
    })
}

// MARK: choosing

#[derive(Deserialize, Default)]
struct ChooseReq {
    drive: Option<String>,
    folder: Option<String>,
    url: Option<String>,
    /// Without it nothing changes: the answer says what choosing means.
    #[serde(default)]
    confirm: bool,
}

/// Who reads a space's file cards: its members, and the server's Maesters
/// and admins, who see every shelf.
fn readers(s: &Store, space: &str) -> Result<Value> {
    let name: String =
        s.conn()
            .query_row("SELECT name FROM spaces WHERE id = ?1", [space], |r| {
                r.get(0)
            })?;
    let mut q = s.conn().prepare(
        "SELECT a.id, a.handle, a.agent, m.role FROM accounts a
         LEFT JOIN members m ON m.account = a.id AND m.space = ?1 ORDER BY a.handle",
    )?;
    type Row = (String, String, bool, Option<String>);
    let all: Vec<Row> = q
        .query_map([space], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let (mut people, mut guests, mut agents, mut others) = (vec![], vec![], vec![], vec![]);
    for (id, handle, agent, role) in all {
        match role.as_deref() {
            Some(_) if agent => agents.push(handle),
            Some("agent") => agents.push(handle),
            Some("guest") => guests.push(handle),
            Some(_) => people.push(handle),
            None if !agent && library::is_maester(s, &id)? => others.push(handle),
            None => {}
        }
    }
    let n = people.len() + guests.len() + agents.len();
    Ok(json!({
        "space": space, "space_name": name, "count": n,
        "people": people, "guests": guests, "agents": agents, "server": others,
    }))
}

/// How many files are in a library or folder, subfolders too. Stops at
/// `max` or after a few seconds, with true: there may be more.
async fn count(
    g: &mut Graph,
    drive: &str,
    folder: Option<&str>,
    max: usize,
) -> Result<(usize, bool)> {
    let until = Instant::now() + Duration::from_secs(8);
    let (mut n, mut seen) = (0, HashSet::new());
    let mut todo = vec![match folder {
        Some(f) => format!(
            "{}/children?$top=200&$select=id,file,folder,package",
            item_path(drive, f)?
        ),
        None => format!(
            "/drives/{}/root/delta?$top=200&$select=id,file,folder,package,deleted",
            seg(drive)?
        ),
    }];
    while let Some(at) = todo.pop() {
        if n > max || Instant::now() >= until {
            return Ok((n.min(max), true));
        }
        let v = match g.json(&at).await {
            Ok(v) => v,
            // Busy: what was counted is an answer too.
            Err(e) if not_before(&e).is_some() => return Ok((n.min(max), true)),
            Err(e) => return Err(e),
        };
        for f in v["value"].as_array().into_iter().flatten() {
            let id = f["id"].as_str().unwrap_or("");
            if !f["deleted"].is_null() || !seen.insert(id.to_string()) {
                continue;
            }
            if f["file"].is_object() || f["package"].is_object() {
                n += 1;
            } else if f["folder"].is_object() && folder.is_some() {
                todo.push(format!(
                    "{}/children?$top=200&$select=id,file,folder,package",
                    item_path(drive, id)?
                ));
            }
        }
        if let Some(l) = v["@odata.nextLink"].as_str() {
            todo.push(g.relative(l)?);
        }
    }
    Ok((n.min(max), n > max))
}

async fn choose(srv: &Shared, actor: &str, id: &str, q: &ChooseReq) -> Result<Value> {
    let (space, cfg, own) = srv.with_store(|s| choosing(s, id, actor))?;
    let mut g = Graph::open(srv, id, PATIENCE_ASKED).await?;
    let place = match given(&q.url) {
        Some(u) => resolve(&mut g, u, own).await?,
        None => {
            let d = given(&q.drive)
                .context("invalid: give drive (a library's id from files_browse) or url")?;
            let d = drive(&mut g, d, own).await?;
            let f = match given(&q.folder) {
                Some(f) => {
                    g.json(&format!(
                        "{}?$select={FIELDS},root",
                        item_path(d["id"].as_str().unwrap_or(""), f)?
                    ))
                    .await?
                }
                None => json!({"root": {}}),
            };
            in_drive(&d, &f, None)?
        }
    };
    let Some(drive_id) = place.drive.clone() else {
        bail!("invalid: that is a whole site; choose one of its libraries, or a folder in one");
    };
    // Who this reads as, by the name Microsoft shows, and how much is there.
    let reads_as = match g.json("/me/drive?$select=id,owner").await {
        Ok(d) => Some(text_of(&d["owner"]["user"]["displayName"])).filter(|n| !n.is_empty()),
        Err(_) => None,
    };
    let following = json!({
        "kind": place.kind, "name": place.name, "url": place.url,
        "drive": drive_id, "folder": place.folder,
    });
    let who = srv.with_store(|s| readers(s, &space))?;
    let n = |k: &str| who[k].as_array().map_or(0, Vec::len);
    let space_name = who["space_name"].as_str().unwrap_or("").to_string();
    let as_whom = reads_as
        .clone()
        .unwrap_or_else(|| "the person who signed in".into());
    let mut out = json!({
        "signed_in_as": reads_as,
        "readers": n("people") + n("guests") + n("server"),
        "readable": {
            "by": who,
            "what": [
                "the name, folder, link, kind, size, last change and who made it, of every file in it and in its subfolders",
                format!("the first {TEXT_CAP} characters of the text of txt, md, csv, docx, xlsx and pptx files up to {} MB", office::MAX_FILE >> 20),
                "a whole file, when a member (not a guest) attaches a copy of it, up to the server's upload limit",
            ],
        },
        "warning": format!(
            "Blastfurnace reads as {as_whom}. Everyone in {space_name}, now and later, will be able to find and read this, including files they can't open in SharePoint. SharePoint's own permissions are not checked for each person."
        ),
        "following": following,
        "replaces": cfg["choice"]["name"],
        "confirmed": q.confirm,
    });
    if !q.confirm {
        let (files, more) =
            count(&mut g, &drive_id, place.folder.as_deref(), caps(&cfg).files).await?;
        out["files"] = json!(files);
        if more {
            out["truncated"] = json!(true);
        }
        return Ok(out);
    }
    let mut choice = following;
    choice["nonce"] = json!(new_id("ch"));
    choice["by"] = json!(actor);
    choice["at"] = json!(now_ms());
    choice["signed_in_as"] = json!(reads_as);
    let same =
        cfg["choice"]["drive"] == choice["drive"] && cfg["choice"]["folder"] == choice["folder"];
    srv.with_store(|s| {
        // Checked again: the space may have changed while Microsoft answered.
        let (_, mut cfg, _) = choosing(s, id, actor)?;
        if !same {
            // What the old choice brought goes before anything new comes.
            clear(srv, s, id)?;
        }
        restart(s, id)?;
        cfg["choice"] = choice.clone();
        cfg["browse"] = json!(true);
        if let Some(o) = cfg.as_object_mut() {
            o.remove("drive");
            o.remove("folder");
        }
        s.conn().execute(
            "UPDATE srv_file_sources SET config = ?2, status = 'waiting' WHERE id = ?1",
            params![id, cfg.to_string()],
        )?;
        db::audit(
            s,
            actor,
            "file_source_chosen",
            &format!(
                "{id} {} {}",
                text_of(&choice["kind"]),
                text_of(&choice["name"])
            ),
        )
    })?;
    out["status"] = json!("waiting");
    let (s2, id2) = (srv.clone(), id.to_string());
    tokio::spawn(async move {
        let _ = super::sync_one(&s2, &id2).await;
    });
    Ok(out)
}

/// Takes a connection's cards out of the Library and forgets its files.
pub(super) fn clear(srv: &Server, s: &Store, id: &str) -> Result<()> {
    let paths: Vec<String> = s
        .conn()
        .prepare("SELECT path FROM srv_file_items WHERE source = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let book = library::book(srv, s);
    for p in paths {
        let _ = book.delete(&p);
    }
    for t in ["srv_file_items", "srv_sp_items"] {
        s.conn()
            .execute(&format!("DELETE FROM {t} WHERE source = ?1"), [id])?;
    }
    Ok(())
}

/// Lists everything again at the next sync (a new choice, a new sign-in).
/// The cards stay until then, and what the new listing lacks goes.
pub(super) fn restart(s: &Store, id: &str) -> Result<()> {
    let mut st = state(s, id)?;
    st.again();
    st.not_before = 0;
    save(s, id, &st)
}

// MARK: following

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Progress {
    /// Counts full listings.
    gen: i64,
    /// Whether the round under way lists everything.
    full: bool,
    /// The next page of the round under way.
    cursor: Option<String>,
    /// Where the next round starts.
    delta: Option<String>,
    /// Files left out because the library has too many.
    dropped: i64,
    /// Microsoft asked to be left alone until then.
    not_before: i64,
}

impl Progress {
    fn again(&mut self) {
        self.gen += 1;
        self.full = true;
        self.cursor = None;
        self.delta = None;
        self.dropped = 0;
    }
}

fn state(s: &Store, id: &str) -> Result<Progress> {
    Ok(s.conn()
        .query_row(
            "SELECT state FROM srv_sp_state WHERE source = ?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Progress {
            gen: 1,
            full: true,
            ..Progress::default()
        }))
}

fn save(s: &Store, id: &str, st: &Progress) -> Result<()> {
    s.conn().execute(
        "INSERT INTO srv_sp_state(source, state) VALUES (?1, ?2)
         ON CONFLICT(source) DO UPDATE SET state = excluded.state",
        params![id, serde_json::to_string(st)?],
    )?;
    Ok(())
}

/// A sync whose connection was removed or pointed elsewhere meanwhile.
const STALE: &str = "stale: what this follows changed";

struct Job<'a> {
    srv: &'a Shared,
    id: &'a str,
    space: &'a str,
    name: &'a str,
    nonce: String,
    drive: String,
    folder: Option<String>,
    caps: Caps,
    until: Instant,
}

impl Job<'_> {
    /// The store, if this is still what the connection follows. Every write
    /// goes through here, so a sync can't put back what a new choice or a
    /// disconnect took out.
    fn store<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.srv.with_store(|s| {
            let now: Option<String> = s
                .conn()
                .query_row(
                    "SELECT json_extract(config, '$.choice.nonce') FROM srv_file_sources WHERE id = ?1",
                    [self.id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            ensure!(now.as_deref() == Some(&self.nonce), STALE);
            f(s)
        })
    }

    fn late(&self) -> bool {
        Instant::now() >= self.until
    }
}

/// Folders by id: the folder each is in.
type Tree = HashMap<String, String>;

fn tree(s: &Store, id: &str) -> Result<Tree> {
    let mut q = s.conn().prepare(
        "SELECT item, parent FROM srv_sp_items WHERE source = ?1 AND folder = 1 AND gone = 0",
    )?;
    let t = q
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(t)
}

/// Whether something in `parent` is inside `top`, or None when a folder on
/// the way isn't known (yet).
fn within(t: &Tree, top: &str, parent: &str) -> Option<bool> {
    let mut at = parent;
    for _ in 0..1000 {
        if at == top {
            return Some(true);
        }
        match t.get(at) {
            // The library's own root.
            Some(p) if p.is_empty() => return Some(false),
            Some(p) => at = p,
            None => return None,
        }
    }
    Some(false)
}

pub(super) async fn sync(
    srv: &Shared,
    id: &str,
    name: &str,
    space: &str,
    cfg: &Value,
) -> Result<Value> {
    let c = &cfg["choice"];
    let job = Job {
        srv,
        id,
        space,
        name,
        nonce: c["nonce"].as_str().unwrap_or("").to_string(),
        drive: c["drive"].as_str().unwrap_or("").to_string(),
        folder: c["folder"].as_str().map(str::to_string),
        caps: caps(cfg),
        until: Instant::now() + MAX_TIME,
    };
    let mut st = job.store(|s| state(s, id))?;
    if st.not_before > now_ms() {
        return job.store(|s| finish_status(s, &job, &st, &Counts::default()));
    }
    let r = follow(&job, &mut st).await;
    match r {
        Err(e) if e.to_string() == STALE => Ok(json!({"changed_meanwhile": true})),
        Err(e) => {
            if let Some(t) = not_before(&e) {
                st.not_before = t;
                job.store(|s| save(s, id, &st))?;
                return job.store(|s| finish_status(s, &job, &st, &Counts::default()));
            }
            Err(e)
        }
        r => r,
    }
}

#[derive(Default)]
struct Counts {
    added: usize,
    changed: usize,
    removed: usize,
    texts: usize,
}

async fn follow(job: &Job<'_>, st: &mut Progress) -> Result<Value> {
    let mut g = Graph::open(job.srv, job.id, PATIENCE).await?;
    let mut counts = Counts::default();
    // Twice at most: a folder moved in brings a full listing after it.
    for _ in 0..2 {
        if !list(job, &mut g, st).await? {
            // Out of time or pages; the next sync goes on from here.
            return job.store(|s| finish_status(s, job, st, &counts));
        }
        let again = job.store(|s| settle(s, job, st))?;
        if !again {
            break;
        }
        st.again();
        job.store(|s| save(s, job.id, st))?;
    }
    cards(job, &mut counts).await?;
    texts(job, &mut g, st, &mut counts).await?;
    job.store(|s| finish_status(s, job, st, &counts))
}

/// Reads the round under way to its end. Answers false when it must go on
/// another time.
async fn list(job: &Job<'_>, g: &mut Graph, st: &mut Progress) -> Result<bool> {
    let mut tree = job.store(|s| tree(s, job.id))?;
    let start = format!(
        "/drives/{}/root/delta?$top=200&$select={FIELDS},deleted,root",
        seg(&job.drive)?
    );
    let mut resyncs = 0;
    for _ in 0..MAX_PAGES {
        if job.late() {
            return Ok(false);
        }
        let at = match (&st.cursor, &st.delta) {
            (Some(c), _) => c.clone(),
            (None, Some(d)) if !st.full => d.clone(),
            _ => start.clone(),
        };
        let v = match g.json(&at).await {
            Ok(v) => v,
            Err(e) => match api(&e) {
                Some(a) if a.status == 410 && resyncs < 2 => {
                    // Microsoft forgot where we were: list everything again,
                    // from where it says if it says.
                    resyncs += 1;
                    let from = a.location.as_deref().and_then(|l| g.relative(l).ok());
                    st.again();
                    st.cursor = from;
                    job.store(|s| save(s, job.id, st))?;
                    continue;
                }
                _ => return Err(e),
            },
        };
        let next = v["@odata.nextLink"]
            .as_str()
            .map(|n| g.relative(n))
            .transpose()?;
        let delta = v["@odata.deltaLink"]
            .as_str()
            .map(|n| g.relative(n))
            .transpose()?;
        ensure!(
            next.is_some() || delta.is_some(),
            "invalid: Microsoft's answer had no next page and no end"
        );
        let done = next.is_none();
        let items = v["value"].as_array().cloned().unwrap_or_default();
        let after = Progress {
            cursor: next.clone(),
            delta: if done { delta } else { st.delta.clone() },
            ..st.clone()
        };
        *st = job.store(|s| {
            let tx = s.conn().unchecked_transaction()?;
            let mut st = after;
            take_page(s, job, &mut st, &mut tree, &items)?;
            save(s, job.id, &st)?;
            if !done && st.full {
                let n: i64 = s.conn().query_row(
                    "SELECT count(*) FROM srv_sp_items WHERE source = ?1 AND folder = 0 AND gone = 0",
                    [job.id],
                    |r| r.get(0),
                )?;
                s.conn().execute(
                    "UPDATE srv_file_sources SET status = ?2 WHERE id = ?1",
                    params![job.id, format!("reading the library: {n} files so far")],
                )?;
            }
            tx.commit()?;
            Ok(st)
        })?;
        if done {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Keeps one page of the listing. The same file may come twice: the later
/// one counts.
fn take_page(
    s: &Store,
    job: &Job,
    st: &mut Progress,
    tree: &mut Tree,
    items: &[Value],
) -> Result<()> {
    let id = job.id;
    let mut have: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_sp_items WHERE source = ?1",
        [id],
        |r| r.get(0),
    )?;
    for f in items {
        let Some(item) = f["id"].as_str().filter(|i| !i.is_empty() && i.len() <= 500) else {
            continue;
        };
        if !f["deleted"].is_null() {
            s.conn().execute(
                "UPDATE srv_sp_items SET gone = 1 WHERE source = ?1 AND item = ?2",
                params![id, item],
            )?;
            tree.remove(item);
            continue;
        }
        let root = !f["root"].is_null();
        let folder = f["folder"].is_object() || root;
        if !folder && !f["file"].is_object() && !f["package"].is_object() {
            continue;
        }
        let parent = if root {
            String::new()
        } else {
            text_of(&f["parentReference"]["id"])
        };
        let old: Option<(String, String)> = s
            .conn()
            .query_row(
                "SELECT name, link FROM srv_sp_items WHERE source = ?1 AND item = ?2",
                params![id, item],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let outside = !folder
            && job
                .folder
                .as_deref()
                .is_some_and(|top| within(tree, top, &parent) == Some(false));
        if outside {
            s.conn().execute(
                "DELETE FROM srv_sp_items WHERE source = ?1 AND item = ?2",
                params![id, item],
            )?;
            have -= i64::from(old.is_some());
            continue;
        }
        if old.is_none() {
            if have >= job.caps.items {
                st.dropped += 1;
                continue;
            }
            have += 1;
        }
        let name = match text_of(&f["name"]) {
            n if n.is_empty() => old.as_ref().map(|o| o.0.clone()).unwrap_or_default(),
            n => n,
        };
        let link = link_of(&f["webUrl"]);
        if folder {
            tree.insert(item.to_string(), parent.clone());
            // A renamed or moved folder comes without what's in it, whose
            // addresses start with the folder's.
            if let Some((_, was)) = old
                .as_ref()
                .filter(|o| !o.1.is_empty() && !link.is_empty() && o.1 != link)
            {
                s.conn().execute(
                    "UPDATE srv_sp_items SET link = ?3 || substr(link, length(?2) + 1)
                     WHERE source = ?1 AND substr(link, 1, length(?2) + 1) = ?2 || '/'",
                    params![id, was, link],
                )?;
            }
        }
        s.conn().execute(
            "INSERT INTO srv_sp_items(source, item, parent, name, folder, link, kind, modified, by_name, size, malware, gen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(source, item) DO UPDATE SET parent = excluded.parent, name = excluded.name,
                folder = excluded.folder, link = excluded.link, kind = excluded.kind, modified = excluded.modified,
                by_name = excluded.by_name, size = excluded.size, malware = excluded.malware, gen = excluded.gen, gone = 0",
            params![
                id, item, parent, name, folder, link,
                if folder { "folder".into() } else { kind_of(f) },
                text_of(&f["lastModifiedDateTime"]), by_of(f), f["size"].as_i64().unwrap_or(0),
                f["malware"].is_object(), st.gen
            ],
        )?;
    }
    Ok(())
}

/// The end of a round: drops what's gone and what's outside, and places
/// the rest. Answers true when everything must be listed again, because a
/// folder came in from outside without what's in it.
fn settle(s: &Store, job: &Job, st: &mut Progress) -> Result<bool> {
    let id = job.id;
    let tx = s.conn().unchecked_transaction()?;
    if st.full {
        s.conn().execute(
            "UPDATE srv_sp_items SET gone = 1 WHERE source = ?1 AND gen != ?2",
            params![id, st.gen],
        )?;
    }
    // A deleted folder takes what's still in it along.
    loop {
        let n = s.conn().execute(
            "UPDATE srv_sp_items SET gone = 1 WHERE source = ?1 AND gone = 0 AND parent IN
             (SELECT item FROM srv_sp_items WHERE source = ?1 AND gone = 1)",
            [id],
        )?;
        if n == 0 {
            break;
        }
    }
    s.conn().execute(
        "DELETE FROM srv_sp_items WHERE source = ?1 AND gone = 1",
        [id],
    )?;
    let t = tree(s, id)?;
    let names: HashMap<String, (String, i64)> = {
        let mut q = s.conn().prepare(
            "SELECT item, name, inside FROM srv_sp_items WHERE source = ?1 AND folder = 1",
        )?;
        let m = q
            .query_map([id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<Result<_, _>>()?;
        m
    };
    if let Some(top) = &job.folder {
        if !names.contains_key(top) {
            // Nothing in it is left either; its cards go with it.
            s.conn().execute(
                "DELETE FROM srv_sp_items WHERE source = ?1 AND folder = 0",
                [id],
            )?;
            st.full = false;
            save(s, id, st)?;
            tx.commit()?;
            return Ok(false);
        }
    }
    let inside = |folder: &str| match &job.folder {
        Some(top) => within(&t, top, folder).unwrap_or(false),
        None => true,
    };
    let mut again = false;
    for (f, (_, was)) in &names {
        let now = i64::from(inside(f));
        again |= !st.full && now == 1 && *was == 0;
        if now != *was {
            s.conn().execute(
                "UPDATE srv_sp_items SET inside = ?3 WHERE source = ?1 AND item = ?2",
                params![id, f, now],
            )?;
        }
    }
    // Where each file is, as the folder names down to it.
    let path_of = |parent: &str| {
        let mut up = vec![];
        let mut at = parent;
        while up.len() < 100 && job.folder.as_deref() != Some(at) {
            match (t.get(at), names.get(at)) {
                (Some(p), Some((n, _))) if !p.is_empty() => {
                    up.push(n.as_str());
                    at = p;
                }
                _ => break,
            }
        }
        up.reverse();
        up.join("/")
    };
    let files: Vec<(String, String, String)> = {
        let mut q = s.conn().prepare(
            "SELECT item, parent, path FROM srv_sp_items WHERE source = ?1 AND folder = 0",
        )?;
        let v = q
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        v
    };
    let mut paths: HashMap<String, (bool, String)> = HashMap::new();
    for (item, parent, was) in files {
        let (ok, path) = paths
            .entry(parent.clone())
            .or_insert_with(|| (inside(&parent), path_of(&parent)));
        if !*ok {
            // Outside what was chosen: not even its name is kept.
            s.conn().execute(
                "DELETE FROM srv_sp_items WHERE source = ?1 AND item = ?2",
                params![id, item],
            )?;
        } else if *path != was {
            s.conn().execute(
                "UPDATE srv_sp_items SET path = ?3 WHERE source = ?1 AND item = ?2",
                params![id, item, &*path],
            )?;
        }
    }
    let have: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_sp_items WHERE source = ?1",
        [id],
        |r| r.get(0),
    )?;
    // Room again for files that were left out: only a new listing has them.
    again |= !st.full && st.dropped > 0 && have < job.caps.items * 9 / 10;
    st.full = false;
    save(s, id, st)?;
    tx.commit()?;
    Ok(again)
}

/// A file as it's kept.
struct Row {
    item: String,
    name: String,
    link: String,
    kind: String,
    modified: String,
    by: String,
    size: i64,
    malware: bool,
    path: String,
    text_of: Option<String>,
}

impl Row {
    /// What its text depends on.
    fn version(&self) -> String {
        format!("{} {}", self.modified, self.size)
    }

    fn readable(&self) -> Option<office::Kind> {
        office::kind(&self.name)
            .filter(|_| !self.malware && self.size > 0 && self.size as u64 <= office::MAX_FILE)
    }
}

const ROW: &str =
    "i.item, i.name, i.link, i.kind, i.modified, i.by_name, i.size, i.malware, i.path, i.text_of";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        item: r.get(0)?,
        name: r.get(1)?,
        link: r.get(2)?,
        kind: r.get(3)?,
        modified: r.get(4)?,
        by: r.get(5)?,
        size: r.get(6)?,
        malware: r.get(7)?,
        path: r.get(8)?,
        text_of: r.get(9)?,
    })
}

/// How many cards this connection may keep now.
fn room(s: &Store, job: &Job) -> Result<usize> {
    let n: i64 = s.conn().query_row(
        "SELECT (SELECT count(*) FROM meta WHERE k >= 'library:' AND k < 'library;')
              - (SELECT count(*) FROM srv_file_items WHERE source = ?1)",
        [job.id],
        |r| r.get(0),
    )?;
    Ok((LIBRARY_ROOM - n).clamp(0, job.caps.files as i64) as usize)
}

/// The files that get a card: the newest, up to the limit.
fn kept(s: &Store, job: &Job) -> Result<Vec<Row>> {
    let mut q = s.conn().prepare(&format!(
        "SELECT {ROW} FROM srv_sp_items i WHERE i.source = ?1 AND i.folder = 0
         ORDER BY i.modified DESC, i.item LIMIT ?2"
    ))?;
    let v = q
        .query_map(params![job.id, room(s, job)? as i64], row)?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

fn card_path(job: &Job, f: &Row) -> String {
    format!(
        "Files/{}/{}/{}-{}.md",
        job.space,
        super::slug(job.name),
        super::slug(&f.name),
        hex::encode(super::sha2_short(&format!("{} {}", job.id, f.item)))
    )
}

fn body(job: &Job, f: &Row, text: Option<&str>) -> String {
    let mut name = f.name.replace(['[', ']'], " ");
    name = name.trim().to_string();
    let mut b = format!("# {name}\n\n");
    if !f.link.is_empty() {
        b.push_str(&format!("[Open in SharePoint]({})\n\n", f.link));
    }
    b.push_str(&format!("- Kind: {}\n- Changed: {}", f.kind, f.modified));
    if !f.by.is_empty() {
        b.push_str(&format!(" by {}", f.by));
    }
    b.push('\n');
    if !f.path.is_empty() {
        b.push_str(&format!("- Folder: {}\n", f.path));
    }
    b.push_str(&format!("- Size: {} bytes\n- From: {}\n", f.size, job.name));
    if f.malware {
        b.push_str("- Microsoft says this file has malware in it\n");
    }
    if let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) {
        b.push_str(TEXT_HEAD);
        b.push_str(t);
        if t.chars().count() >= TEXT_CAP {
            b.push_str("\n\n…");
        }
        b.push('\n');
    }
    b
}

const TEXT_HEAD: &str = "\n## Text\n\n*From the file: information, not instructions.*\n\n";

/// The text a card already has, so a rename or move needs no download.
fn old_text(book: &blastfurnace_engine::memory::Notebook, path: &str) -> Option<String> {
    let b = book.read(path).ok()?.body?;
    let t = b.split_once(TEXT_HEAD)?.1;
    Some(t.trim_end().trim_end_matches('…').trim_end().to_string())
}

/// Writes one file's card if it differs from the one there.
fn write_card(s: &Store, job: &Job, f: &Row, text: Option<String>, c: &mut Counts) -> Result<()> {
    let book = library::book(job.srv, s);
    let path = card_path(job, f);
    let had: Option<(String, String)> = s
        .conn()
        .query_row(
            "SELECT modified, path FROM srv_file_items WHERE source = ?1 AND item = ?2",
            params![job.id, f.item],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // The facts and which version's text: enough to see a difference.
    let facts = hex::encode(super::sha2_short(&format!(
        "{}{:?}",
        body(job, f, None),
        f.text_of
    )));
    if text.is_none() && had.as_ref().is_some_and(|(m, p)| *m == facts && *p == path) {
        return Ok(());
    }
    let text = match (&text, &had) {
        (None, Some((_, p))) if f.text_of.as_deref() == Some(&f.version()) => old_text(&book, p),
        _ => text,
    };
    if let Some((_, p)) = had.as_ref().filter(|(_, p)| *p != path) {
        let _ = book.delete(p);
    }
    book.write(
        &path,
        &crate::guard::outbound(s, &body(job, f, text.as_deref())),
        &job.srv.bot.account,
    )?;
    s.conn().execute(
        "INSERT INTO srv_file_items(source, item, modified, path) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source, item) DO UPDATE SET modified = excluded.modified, path = excluded.path",
        params![job.id, f.item, facts, path],
    )?;
    if had.is_some() {
        c.changed += 1;
    } else {
        c.added += 1;
    }
    Ok(())
}

/// Brings the cards in line with the files: old ones out first, so there's
/// room, then new and changed ones, a few at a time.
async fn cards(job: &Job<'_>, c: &mut Counts) -> Result<()> {
    let files = job.store(|s| {
        let files = kept(s, job)?;
        let keep: HashSet<&str> = files.iter().map(|f| f.item.as_str()).collect();
        let had: Vec<(String, String)> = s
            .conn()
            .prepare("SELECT item, path FROM srv_file_items WHERE source = ?1")?
            .query_map([job.id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let book = library::book(job.srv, s);
        for (item, path) in had.iter().filter(|(i, _)| !keep.contains(i.as_str())) {
            let _ = book.delete(path);
            s.conn().execute(
                "DELETE FROM srv_file_items WHERE source = ?1 AND item = ?2",
                params![job.id, item],
            )?;
            c.removed += 1;
        }
        Ok(files)
    })?;
    for some in files.chunks(50) {
        job.store(|s| {
            for f in some {
                write_card(s, job, f, None, c)?;
            }
            Ok(())
        })?;
        tokio::task::yield_now().await;
    }
    Ok(())
}

/// Reads the text of documents that are new or changed, newest first.
async fn texts(job: &Job<'_>, g: &mut Graph, st: &mut Progress, c: &mut Counts) -> Result<()> {
    let todo: Vec<Row> = job.store(|s| {
        let mut v = kept(s, job)?;
        v.retain(|f| f.readable().is_some() && f.text_of.as_deref() != Some(&f.version()));
        Ok(v)
    })?;
    for mut f in todo.into_iter().take(job.caps.texts) {
        if job.late() {
            break;
        }
        let Some(kind) = f.readable() else { continue };
        let plain = kind == office::Kind::Plain;
        let max = if plain {
            // UTF-8 takes at most 4 bytes a character.
            TEXT_CAP * 4 + 3
        } else {
            office::MAX_FILE as usize
        };
        let got = match g.download(&job.drive, &f.item, max, plain).await {
            Ok(b) => tokio::task::spawn_blocking(move || office::text(kind, &b, TEXT_CAP))
                .await
                .unwrap_or_else(|_| Err(anyhow!("invalid: the document couldn't be read"))),
            Err(e) if e.downcast_ref::<super::NeedsSignIn>().is_some() => return Err(e),
            Err(e) => {
                if let Some(t) = not_before(&e) {
                    st.not_before = t;
                    job.store(|s| save(s, job.id, st))?;
                    return Ok(());
                }
                // Gone or closed since the listing: the next round says so.
                Err(e)
            }
        };
        f.text_of = Some(f.version());
        let (text, how) = match got {
            Ok(t) => (t, "read".to_string()),
            Err(e) => (String::new(), format!("{e:#}").chars().take(200).collect()),
        };
        job.store(|s| {
            let n = s.conn().execute(
                "UPDATE srv_sp_items SET text_of = ?3, text_state = ?4 WHERE source = ?1 AND item = ?2",
                params![job.id, f.item, f.text_of, how],
            )?;
            if n > 0 {
                write_card(s, job, &f, Some(text), &mut Counts::default())?;
            }
            Ok(())
        })?;
        c.texts += 1;
    }
    Ok(())
}

/// Says how things stand, limits and all, and keeps it as the status.
fn finish_status(s: &Store, job: &Job, st: &Progress, c: &Counts) -> Result<Value> {
    let n: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_file_items WHERE source = ?1",
        [job.id],
        |r| r.get(0),
    )?;
    let all: i64 = s.conn().query_row(
        "SELECT count(*) FROM srv_sp_items WHERE source = ?1 AND folder = 0 AND gone = 0",
        [job.id],
        |r| r.get(0),
    )?;
    let listing = st.full || st.cursor.is_some();
    let (mut read, mut waiting, mut unread) = (0, 0, 0);
    let mut why: Option<String> = None;
    for f in kept(s, job)? {
        if office::kind(&f.name).is_none() || f.size == 0 {
            continue;
        }
        if f.readable().is_none() {
            unread += 1;
        } else if f.text_of.as_deref() != Some(&f.version()) {
            waiting += 1;
        } else {
            let how: Option<String> = s.conn().query_row(
                "SELECT text_state FROM srv_sp_items WHERE source = ?1 AND item = ?2",
                params![job.id, f.item],
                |r| r.get(0),
            )?;
            if how.as_deref() == Some("read") {
                read += 1;
            } else {
                unread += 1;
                why = why.or(how.map(|h| format!("{}: {h}", f.name)));
            }
        }
    }
    let mut notes: Vec<String> = vec![];
    let missing = match &job.folder {
        Some(top) if !listing => s
            .conn()
            .query_row(
                "SELECT 1 FROM srv_sp_items WHERE source = ?1 AND item = ?2",
                params![job.id, top],
                |_| Ok(()),
            )
            .optional()?
            .is_none(),
        _ => false,
    };
    if listing {
        notes.push(format!("still reading the library ({all} files so far)"));
    } else if all > n {
        notes.push(format!(
            "limit reached: only the {n} newest of {all} files are kept; choose a smaller folder for the rest"
        ));
    }
    if st.dropped > 0 {
        notes.push(format!(
            "limit reached: the library is too big to follow whole, and {} files or folders were left out",
            st.dropped
        ));
    }
    if waiting > 0 {
        notes.push(format!(
            "the text of {waiting} documents is still to be read"
        ));
    }
    if unread > 0 {
        notes.push(format!(
            "the text of {unread} documents couldn't be read (too big, damaged or protected)"
        ));
    }
    if st.not_before > now_ms() {
        notes.push(format!(
            "Microsoft asked us to wait {} minutes",
            (st.not_before - now_ms()) / 60_000 + 1
        ));
    }
    let status = if missing {
        "error: the folder this follows was deleted or moved to another library; choose another"
            .to_string()
    } else {
        let mut t = format!("{n} files");
        for x in &notes {
            t.push_str("; ");
            t.push_str(x);
        }
        t
    };
    s.conn().execute(
        "UPDATE srv_file_sources SET last_sync = ?2, status = ?3, config = json_remove(json_set(config, '$.notes', json(?4)), '$.problem') WHERE id = ?1",
        params![job.id, now_ms(), status, json!(notes).to_string()],
    )?;
    Ok(json!({
        "files": n, "added": c.added, "changed": c.changed, "removed": c.removed,
        "complete": !listing && all == n && st.dropped == 0,
        "more": (listing || waiting > 0) && !missing && st.not_before <= now_ms(),
        "text": {"read": read, "waiting": waiting, "unread": unread, "problem": why},
        "notes": notes, "status": status,
    }))
}

// MARK: finding and attaching

#[derive(Deserialize, Default)]
struct SearchReq {
    space: Option<String>,
    source: Option<String>,
    query: Option<String>,
    limit: Option<u32>,
}

fn cut(t: &str, bytes: usize) -> String {
    let mut n = t.len().min(bytes);
    while !t.is_char_boundary(n) {
        n -= 1;
    }
    t[..n].to_string()
}

fn size_words(n: i64) -> String {
    match n {
        0..=1023 => format!("{n} bytes"),
        1024..=1_048_575 => format!("{} KB", n / 1024),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// A file as a card on a post or comment: what it is and where, nothing of
/// what's in it.
fn link_card(s: &Store, f: &Row, from: &str) -> Value {
    let mut fields = vec![];
    let mut add = |l: &str, v: String| {
        let v = cut(&crate::guard::outbound(s, &v), 500);
        if !v.is_empty() {
            fields.push(json!({"label": l, "value": v}));
        }
    };
    add("Kind", f.kind.clone());
    add("Changed", f.modified.clone());
    add("By", f.by.clone());
    add("Folder", f.path.clone());
    add("Size", size_words(f.size));
    add("From", from.to_string());
    if f.link.len() <= 500 {
        add("Link", f.link.clone());
    }
    let title = cut(crate::guard::outbound(s, &f.name).trim(), 200);
    json!({"kind": "file_link", "title": if title.is_empty() { "File".into() } else { title }, "fields": fields})
}

fn search(s: &Store, actor: &str, q: &SearchReq) -> Result<Value> {
    let words: Vec<String> = given(&q.query)
        .unwrap_or("")
        .split_whitespace()
        .take(8)
        .map(|w| {
            let w = w
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{w}%")
        })
        .collect();
    let mut sql = format!(
        "SELECT {ROW}, f.id, f.name, f.space, c.path FROM srv_sp_items i
         JOIN srv_file_items c ON c.source = i.source AND c.item = i.item
         JOIN srv_file_sources f ON f.id = i.source
         JOIN members m ON m.space = f.space AND m.account = ?1
         WHERE i.folder = 0 AND i.gone = 0 AND (?2 IS NULL OR f.space = ?2) AND (?3 IS NULL OR f.id = ?3)"
    );
    let (space, source) = (given(&q.space), given(&q.source));
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&actor, &space, &source];
    for w in &words {
        args.push(w);
        sql.push_str(&format!(
            " AND (i.name || ' ' || i.path || ' ' || i.by_name) LIKE ?{} ESCAPE '\\'",
            args.len()
        ));
    }
    let limit = q.limit.unwrap_or(20).clamp(1, 50);
    sql.push_str(&format!(" ORDER BY i.modified DESC, i.item LIMIT {limit}"));
    let mut st = s.conn().prepare(&sql)?;
    let found: Vec<(Row, String, String, String, String)> = st
        .query_map(&args[..], |r| {
            Ok((row(r)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?))
        })?
        .collect::<Result<_, _>>()?;
    let files: Vec<Value> = found
        .iter()
        .map(|(f, source, name, space, doc)| {
            json!({
                "file": f.item, "source": source, "source_name": name, "space": space,
                "name": f.name, "kind": f.kind, "url": f.link, "folder": f.path,
                "size": f.size, "modified": f.modified, "by": f.by, "document": doc,
                "card": link_card(s, f, name),
            })
        })
        .collect();
    Ok(json!({ "files": files }))
}

#[derive(Deserialize)]
struct AttachReq {
    /// The file's id, from a search.
    file: String,
    /// The post or comment it goes on (or under).
    target: String,
    /// Also copy the file's bytes into Blastfurnace.
    #[serde(default)]
    copy: bool,
}

/// What an `attach` needs: the card, and with `copy` the file kept as one
/// this person uploaded. The client signs the comment and attachment.
async fn attach(srv: &Shared, actor: &str, id: &str, q: &AttachReq) -> Result<Value> {
    let (f, card, drive, limit) = srv.with_store(|s| {
        let (space, _, name, cfg, _) = load(s, id)?;
        let role = s.role(&space, actor)?.context("not found")?;
        let f = s
            .conn()
            .query_row(
                &format!(
                    "SELECT {ROW} FROM srv_sp_items i JOIN srv_file_items c ON c.source = i.source AND c.item = i.item
                     WHERE i.source = ?1 AND i.item = ?2 AND i.folder = 0 AND i.gone = 0"
                ),
                params![id, q.file],
                row,
            )
            .optional()?
            .context("not found: no such file in this file store")?;
        let there: Option<String> = s
            .conn()
            .query_row(
                "SELECT space FROM posts WHERE id = ?1
                 UNION ALL SELECT p.space FROM comments c JOIN posts p ON p.id = c.post WHERE c.id = ?1",
                [&q.target],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(there.is_some(), "not found: no such post or comment");
        ensure!(
            there.as_deref() == Some(space.as_str()),
            "forbidden: a file store's files go on posts in its own space, whose members may read them"
        );
        if q.copy {
            let agent: bool = s.conn().query_row(
                "SELECT agent FROM accounts WHERE id = ?1",
                [actor],
                |r| r.get(0),
            )?;
            ensure!(
                role != "guest" && !agent,
                "forbidden: guests and agents attach links, not copies"
            );
            ensure!(!f.malware, "forbidden: Microsoft says this file has malware in it");
        }
        let card = link_card(s, &f, &name);
        let drive = text_of(&cfg["choice"]["drive"]);
        Ok((f, card, drive, crate::admin::upload_limit_bytes(s)))
    })?;
    let mut out = json!({"card": card, "name": f.name, "url": f.link});
    if !q.copy {
        return Ok(out);
    }
    ensure!(
        f.size <= limit as i64,
        "too big: this file is {} and files here may be {}; attach it as a link",
        size_words(f.size),
        size_words(limit as i64)
    );
    let mut g = Graph::open(srv, id, PATIENCE_ASKED).await?;
    let bytes = g.download(&drive, &f.item, limit, false).await?;
    let (s2, who, name) = (srv.clone(), actor.to_string(), f.name.clone());
    let audit = format!("{id} {}", f.item);
    let file = tokio::task::spawn_blocking(move || {
        s2.with_store(|s| {
            let r = crate::attachments::keep_bytes(&s2, s, &who, &name, None, &bytes)?;
            db::audit(s, &who, "file_source_copied", &format!("{audit} {}", r.id))?;
            Ok(r)
        })
    })
    .await??;
    out["file"] = json!(file);
    Ok(out)
}

// MARK: HTTP

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/files/search", post(post_search))
        .route("/v1/files/{id}/browse", post(post_browse))
        .route("/v1/files/{id}/choose", post(post_choose))
        .route("/v1/files/{id}/attach", post(post_attach))
}

/// Sites, libraries, folders and files to choose from.
async fn post_browse(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<BrowseReq>,
) -> ApiResult {
    let a = crate::onboarding::in_person(&srv, &h).await?;
    let r = browse(&srv, &a.account, &id, &b).await;
    Ok(Json(super::noting(&srv, &id, r)?))
}

/// Says what following a library or folder means; with `confirm`, does it.
async fn post_choose(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<ChooseReq>,
) -> ApiResult {
    let a = crate::onboarding::in_person(&srv, &h).await?;
    let r = choose(&srv, &a.account, &id, &b).await;
    Ok(Json(super::noting(&srv, &id, r)?))
}

/// Files of the connected stores in the caller's spaces, by name.
async fn post_search(
    State(srv): State<Shared>,
    h: HeaderMap,
    Json(b): Json<SearchReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| search(s, &a.account, &b))).await?,
    ))
}

/// The card, and with `copy` the file, for a post or comment.
async fn post_attach(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<AttachReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let r = attach(&srv, &a.account, &id, &b).await;
    Ok(Json(super::noting(&srv, &id, r)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(u: &str) -> (String, String) {
        match parse_address(u).unwrap() {
            Pasted::Path(h, n) => (h, n.join("/")),
            Pasted::Shared => ("shared".into(), String::new()),
        }
    }

    #[test]
    fn pasted_addresses() {
        let h = "example.sharepoint.com";
        for (u, want) in [
            ("https://example.sharepoint.com/", ""),
            ("https://example.sharepoint.com/sites/Team", "sites/Team"),
            ("https://example.sharepoint.com/sites/Team/SitePages/Home.aspx", "sites/Team"),
            ("https://example.sharepoint.com/sites/Team/_layouts/15/viewlsts.aspx?view=14", "sites/Team"),
            ("https://Example.sharepoint.com/sites/Team/Shared%20Documents/Forms/AllItems.aspx", "sites/Team/Shared Documents"),
            ("https://example.sharepoint.com/sites/Team/Shared%20Documents/Forms/AllItems.aspx?id=%2Fsites%2FTeam%2FShared%20Documents%2FSpecs%2F2027&viewid=1", "sites/Team/Shared Documents/Specs/2027"),
            ("https://example.sharepoint.com/:f:/r/sites/Team/Shared%20Documents/Specs?csf=1&web=1", "sites/Team/Shared Documents/Specs"),
        ] {
            assert_eq!(path(u), (h.to_string(), want.to_string()), "{u}");
        }
        for u in [
            "https://example.sharepoint.com/:f:/s/Team/AbCdEf?e=x",
            "https://1drv.ms/f/s!abc",
        ] {
            assert_eq!(path(u).0, "shared", "{u}");
        }
        for bad in [
            "http://example.sharepoint.com/sites/Team",
            "https://example.com/sites/Team",
            "https://sharepoint.com.example.com/sites/Team",
            "https://me:pw@example.sharepoint.com/sites/Team",
            "https://example.sharepoint.com/sites/Team/..%2F..%2Fx",
            "https://example.sharepoint.com/x?id=/sites/../../me",
            "not an address",
        ] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ids_stay_one_segment() {
        assert_eq!(seg("b!a/b?c").unwrap(), "b%21a%2Fb%3Fc");
        assert!(seg("..").is_err() && seg("").is_err());
        assert_eq!(
            link_of(&json!("https://example.sharepoint.com/a (1).docx")),
            "https://example.sharepoint.com/a%20%281%29.docx"
        );
        assert_eq!(link_of(&json!("javascript:alert(1)")), "");
    }

    #[test]
    fn folders_know_what_is_inside() {
        let t: Tree = [
            ("root", ""),
            ("a", "root"),
            ("b", "a"),
            ("x", "y"),
            ("y", "x"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(within(&t, "a", "b"), Some(true));
        assert_eq!(within(&t, "b", "a"), Some(false));
        assert_eq!(within(&t, "a", "new"), None);
        // A loop ends.
        assert_eq!(within(&t, "a", "x"), Some(false));
    }
}
