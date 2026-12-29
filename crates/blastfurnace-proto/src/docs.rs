// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Docs & Files (feature `docs`): a space's shelf of files, which keep
//! their earlier versions, and of links to documents kept in Google Docs,
//! Dropbox and the like.
//!
//! A link is only an address. Nothing here, and no server or app, opens it
//! to look for a title or a preview: that could show people the name of a
//! document they can't open. What it is called is what a person typed, or
//! what the address itself says ([`link_name`]).

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// The longest name, in bytes.
pub const MAX_NAME: usize = 255;
/// The longest note, in bytes.
pub const MAX_NOTE: usize = 2000;
/// The longest folder path, in bytes, and how deep it goes.
pub const MAX_FOLDER: usize = 255;
pub const MAX_DEPTH: usize = 8;
/// The longest address, in bytes.
pub const MAX_URL: usize = 2048;
/// The most versions of one file a host takes, those deleted counted in.
pub const MAX_VERSIONS: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    /// A file kept on the server, with its versions (`doc_version`).
    File,
    /// An address of a document kept somewhere else.
    Link,
}

/// Marks that reorder or hide text, so a name can't pose as another.
fn bad_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{feff}')
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// A folder is a path of names joined by `/`; empty is the shelf itself.
pub fn check_folder(folder: &str) -> Result<()> {
    if folder.is_empty() {
        return Ok(());
    }
    ensure!(
        folder.len() <= MAX_FOLDER && folder.split('/').count() <= MAX_DEPTH,
        "a folder is at most {MAX_FOLDER} bytes and {MAX_DEPTH} deep"
    );
    ensure!(
        !folder.chars().any(bad_char)
            && folder
                .split('/')
                .all(|p| !p.is_empty() && p.trim() == p && p != "." && p != ".."),
        "a folder is names joined by /, none of them empty"
    );
    Ok(())
}

pub fn check_doc(
    doc: &str,
    kind: DocKind,
    name: &str,
    url: Option<&str>,
    note: &str,
    folder: &str,
) -> Result<()> {
    crate::check_id(doc)?;
    ensure!(doc.starts_with("dc_"), "a doc's id starts with dc_");
    ensure!(
        !name.trim().is_empty() && name.len() <= MAX_NAME && !name.chars().any(bad_char),
        "a name is 1 to {MAX_NAME} bytes on one line"
    );
    ensure!(note.len() <= MAX_NOTE, "a note is at most {MAX_NOTE} bytes");
    check_folder(folder)?;
    match (kind, url) {
        (DocKind::Link, Some(u)) => check_url(u),
        (DocKind::File, None) => Ok(()),
        (DocKind::Link, None) => anyhow::bail!("a link has an address"),
        (DocKind::File, Some(_)) => anyhow::bail!("a file has no address"),
    }
}

/// Host (lower case, no port) and the rest of an address.
fn split(url: &str) -> Option<(String, &str)> {
    let rest = url
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..])?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(end);
    let host = match host.split_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => host,
    };
    let ok = host.contains('.')
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    ok.then(|| (host.to_ascii_lowercase(), tail))
}

/// An address a link may have: `https`, with a plain host name (one with
/// other letters as `xn--…`, as browsers copy it) and no sign-in in it.
pub fn check_url(url: &str) -> Result<()> {
    ensure!(
        url.len() <= MAX_URL,
        "an address is at most {MAX_URL} bytes"
    );
    ensure!(
        !url.chars()
            .any(|c| bad_char(c) || c.is_whitespace() || matches!(c, '\\' | '<' | '>' | '"')),
        "an address has no spaces, quotes or hidden characters"
    );
    ensure!(
        split(url).is_some(),
        "an address starts with https:// and names a website, without a user name or password"
    );
    Ok(())
}

/// Where a linked document is kept, by its address alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Service {
    /// For an icon: `google_docs`, `dropbox`, … or `other`.
    pub id: &'static str,
    /// What to call it: `Google Docs`; the website's name for `other`.
    pub name: String,
    /// `document`, `spreadsheet`, `slides`, `form`, `folder`, `design`,
    /// `board`, `page` or `file`, as far as the address says.
    pub what: &'static str,
    /// The website the link opens.
    pub host: String,
    /// Where the service itself shows the document's earlier versions, in
    /// words: none of them has an address for it. Only what its own help
    /// says; empty when unknown.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub versions: &'static str,
}

const GOOGLE_VERSIONS: &str =
    "Open it on a computer and choose the version history button at the top right.";
const DROPBOX_VERSIONS: &str =
    "On dropbox.com, open the file's … menu, then Activity, then Version history.";
const ONEDRIVE_VERSIONS: &str =
    "In OneDrive on the web, right-click the file and choose Version history.";

/// The service an address belongs to. Only the host decides, so an address
/// that merely looks like one (`docs.google.com.example.net`) is `other`.
pub fn service(url: &str) -> Service {
    let (host, tail) = split(url).unwrap_or_default();
    let of = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let has = |p: &str| path.contains(p);
    let (id, name, what, versions) = if host == "docs.google.com" {
        if has("/spreadsheets/") {
            (
                "google_sheets",
                "Google Sheets",
                "spreadsheet",
                GOOGLE_VERSIONS,
            )
        } else if has("/presentation/") {
            ("google_slides", "Google Slides", "slides", GOOGLE_VERSIONS)
        } else if has("/forms/") {
            ("google_forms", "Google Forms", "form", "")
        } else if has("/document/") {
            ("google_docs", "Google Docs", "document", GOOGLE_VERSIONS)
        } else {
            ("google_drive", "Google Drive", "file", "")
        }
    } else if host == "drive.google.com" {
        let what = if has("/folders/") { "folder" } else { "file" };
        ("google_drive", "Google Drive", what, "")
    } else if of("dropbox.com") {
        if has("/scl/fo/") || has("/sh/") {
            ("dropbox", "Dropbox", "folder", "")
        } else if host == "paper.dropbox.com" {
            ("dropbox", "Dropbox Paper", "document", "")
        } else {
            ("dropbox", "Dropbox", "file", DROPBOX_VERSIONS)
        }
    } else if of("sharepoint.com") || of("sharepoint.us") || of("sharepoint.cn") {
        // Sharing links say what they open: /:w:/ Word, /:x:/ Excel, …
        let what = match path.split('/').nth(1).unwrap_or("") {
            ":w:" => "document",
            ":x:" => "spreadsheet",
            ":p:" => "slides",
            ":f:" => "folder",
            _ => "file",
        };
        // Someone's own OneDrive for work is a site at <company>-my.
        if host.split('.').next().is_some_and(|l| l.ends_with("-my")) {
            let v = if what == "folder" {
                ""
            } else {
                ONEDRIVE_VERSIONS
            };
            ("onedrive", "OneDrive", what, v)
        } else {
            ("sharepoint", "SharePoint", what, "")
        }
    } else if host == "onedrive.live.com" || host == "1drv.ms" {
        if has("/f/") {
            ("onedrive", "OneDrive", "folder", "")
        } else {
            ("onedrive", "OneDrive", "file", ONEDRIVE_VERSIONS)
        }
    } else if of("box.com") {
        let what = if has("/folder/") { "folder" } else { "file" };
        ("box", "Box", what, "")
    } else if of("icloud.com") {
        if has("/pages/") {
            ("icloud", "iCloud Pages", "document", "")
        } else if has("/numbers/") {
            ("icloud", "iCloud Numbers", "spreadsheet", "")
        } else if has("/keynote/") {
            ("icloud", "iCloud Keynote", "slides", "")
        } else {
            ("icloud", "iCloud Drive", "file", "")
        }
    } else if of("notion.so") || of("notion.site") || host == "app.notion.com" {
        ("notion", "Notion", "page", "")
    } else if of("atlassian.net") && has("/wiki") {
        ("confluence", "Confluence", "page", "")
    } else if of("figma.com") {
        ("figma", "Figma", "design", "")
    } else if of("canva.com") {
        ("canva", "Canva", "design", "")
    } else if of("miro.com") {
        ("miro", "Miro", "board", "")
    } else if of("airtable.com") {
        ("airtable", "Airtable", "spreadsheet", "")
    } else {
        let site = host.strip_prefix("www.").unwrap_or(&host).to_string();
        return Service {
            id: "other",
            name: site,
            what: "page",
            host,
            versions: "",
        };
    };
    Service {
        id,
        name: name.to_string(),
        what,
        host,
        versions,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1), b.get(i + 2)) {
            (b'%', Some(h), Some(l)) if hex(*h).is_some() && hex(*l).is_some() => {
                out.push(hex(*h).unwrap_or(0) * 16 + hex(*l).unwrap_or(0));
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A name for a link nobody has named yet, from the address alone: the
/// file's name where the address has one (Dropbox, SharePoint), a Notion
/// page's title, else the service (`Google Docs document`).
pub fn link_name(url: &str) -> String {
    let sv = service(url);
    let tail = split(url).map(|x| x.1).unwrap_or("");
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let last = percent_decode(path.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
    let clean = |n: &str| -> Option<String> {
        let n: String = n.chars().filter(|c| !bad_char(*c)).collect();
        let n = n.trim();
        (!n.is_empty() && n.len() <= MAX_NAME).then(|| n.to_string())
    };
    let named = match sv.id {
        "notion" => last
            .rsplit_once('-')
            .filter(|(t, id)| {
                !t.is_empty() && id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|(t, _)| clean(&t.replace('-', " "))),
        _ => last
            .rsplit_once('.')
            .filter(|(stem, ext)| {
                !stem.trim().is_empty()
                    && (1..=5).contains(&ext.len())
                    && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                    && !matches!(*ext, "aspx" | "html" | "htm" | "php")
            })
            .and_then(|_| clean(&last)),
    };
    named.unwrap_or_else(|| match sv.id {
        "other" => sv.name,
        _ => format!("{} {}", sv.name, sv.what),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_decides_the_service() {
        for (url, id, what) in [
            (
                "https://docs.google.com/document/d/1AbC/edit?usp=sharing",
                "google_docs",
                "document",
            ),
            (
                "https://docs.google.com/a/enfour.co.jp/spreadsheets/d/1/edit#gid=0",
                "google_sheets",
                "spreadsheet",
            ),
            (
                "https://docs.google.com/presentation/d/1/edit",
                "google_slides",
                "slides",
            ),
            (
                "https://drive.google.com/drive/folders/1a?usp=sharing",
                "google_drive",
                "folder",
            ),
            (
                "https://drive.google.com/file/d/1a/view",
                "google_drive",
                "file",
            ),
            (
                "https://www.dropbox.com/scl/fi/abc/Plan.pdf?rlkey=x&dl=0",
                "dropbox",
                "file",
            ),
            (
                "https://www.dropbox.com/scl/fo/abc/h?rlkey=x",
                "dropbox",
                "folder",
            ),
            (
                "https://enfour.sharepoint.com/:x:/s/Team/Ab?e=1",
                "sharepoint",
                "spreadsheet",
            ),
            (
                "https://enfour-my.sharepoint.com/:w:/g/personal/a/Ab",
                "onedrive",
                "document",
            ),
            ("https://1drv.ms/w/s!Abc", "onedrive", "file"),
            ("https://enfour.app.box.com/folder/12", "box", "folder"),
            (
                "https://www.icloud.com/numbers/0ab",
                "icloud",
                "spreadsheet",
            ),
            (
                "https://WWW.Notion.so/team/Roadmap-0123456789abcdef0123456789abcdef",
                "notion",
                "page",
            ),
            (
                "https://enfour.atlassian.net/wiki/spaces/A/pages/1",
                "confluence",
                "page",
            ),
            ("https://enfour.atlassian.net/browse/A-1", "other", "page"),
            // Look-alikes are only a website.
            (
                "https://docs.google.com.example.net/document/d/1",
                "other",
                "page",
            ),
            ("https://notdropbox.com/scl/fi/a/b.pdf", "other", "page"),
            (
                "https://example.net/docs.google.com/document/",
                "other",
                "page",
            ),
        ] {
            check_url(url).unwrap();
            let s = service(url);
            assert_eq!((s.id, s.what), (id, what), "{url}");
        }
        assert_eq!(
            service("https://docs.google.com.example.net/x").name,
            "docs.google.com.example.net"
        );
    }

    #[test]
    fn addresses_that_are_refused() {
        for url in [
            "",
            "http://docs.google.com/document/d/1",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://docs.google.com@example.net/",
            "https://ken:pw@example.net/",
            "https://example.net\\@docs.google.com/",
            "https://localhost/",
            "https://ex\u{430}mple.com/",
            "https://example.net/a b",
            "https://example.net/\u{202e}fdp",
            "https://example.net:x/",
            "https://",
            "あいうえお",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
        assert!(check_url(&format!("https://a.example/{}", "x".repeat(MAX_URL))).is_err());
        check_url("https://files.example:8443/a").unwrap();
    }

    #[test]
    fn names_from_the_address() {
        for (url, name) in [
            (
                "https://www.dropbox.com/scl/fi/abc/Brand%20Guide.pdf?rlkey=x&dl=0",
                "Brand Guide.pdf",
            ),
            (
                "https://www.dropbox.com/scl/fi/abc/%E5%A5%91%E7%B4%84%E6%9B%B8.docx?rlkey=x",
                "契約書.docx",
            ),
            (
                "https://a.sharepoint.com/sites/T/Shared%20Documents/Budget.xlsx",
                "Budget.xlsx",
            ),
            (
                "https://www.notion.so/team/Launch-plan-0123456789abcdef0123456789abcdef",
                "Launch plan",
            ),
            (
                "https://docs.google.com/document/d/1AbC/edit",
                "Google Docs document",
            ),
            (
                "https://drive.google.com/drive/folders/1a",
                "Google Drive folder",
            ),
            ("https://www.example.net/", "example.net"),
        ] {
            assert_eq!(link_name(url), name, "{url}");
        }
        // Nothing hidden comes through the decoding.
        assert_eq!(
            link_name("https://www.dropbox.com/scl/fi/a/x%E2%80%AEfdp.exe"),
            "xfdp.exe"
        );
    }

    #[test]
    fn folders() {
        for ok in ["", "Contracts", "Contracts/2026", "資料/契約"] {
            check_folder(ok).unwrap();
        }
        for bad in [
            "/",
            "a/",
            "/a",
            "a//b",
            "../a",
            " a",
            "a\nb",
            "a/b/c/d/e/f/g/h/i",
        ] {
            assert!(check_folder(bad).is_err(), "{bad:?}");
        }
    }
}
