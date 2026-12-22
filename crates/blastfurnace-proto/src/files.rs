// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! File attachments (feature `files.attachments`): what an `attach` event
//! says about a file, and the rules for its name and type.
//!
//! The bytes live on the host server (uploaded in pieces, kept encrypted);
//! the signed event carries only this reference, so the author vouches for
//! the exact content by its SHA-256.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// The longest file name, in bytes.
pub const MAX_NAME: usize = 255;
/// The largest size a reference may state (1 TiB; hosts cap far lower).
pub const MAX_SIZE: u64 = 1 << 40;

/// A file as an `attach` event names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// `f_…`, given by the host when the upload finished.
    pub id: String,
    /// The file's name, as [`sanitize_name`] leaves it.
    pub name: String,
    /// `type/subtype`, lower case, no parameters.
    pub mime: String,
    /// Bytes.
    pub size: u64,
    /// SHA-256 of the content, 64 lower-case hex digits.
    pub sha256: String,
    /// Pixels, for images whose header says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl FileRef {
    pub fn validate(&self) -> Result<()> {
        crate::check_id(&self.id)?;
        ensure!(self.id.starts_with("f_"), "a file id starts with f_");
        ensure!(name_ok(&self.name), "bad file name");
        ensure!(mime_ok(&self.mime), "bad file type");
        ensure!(self.size <= MAX_SIZE, "file is too big");
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "sha256 is 64 lower-case hex digits"
        );
        for d in [self.width, self.height].into_iter().flatten() {
            ensure!((1..=1_000_000).contains(&d), "bad image size");
        }
        Ok(())
    }
}

/// Characters a file name may not hold: controls, and the marks that
/// reorder text (so `exe.txt` can't pose as `txt.exe`).
fn bad_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '/' | '\\' | '\u{200e}' | '\u{200f}' | '\u{feff}')
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// A name as a reference must carry it: 1 to 255 bytes, no path, no
/// controls, no surrounding spaces, not `.` or `..`.
pub fn name_ok(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_NAME
        && n.trim() == n
        && n != "."
        && n != ".."
        && !n.chars().any(bad_char)
}

/// Makes any name safe to keep and to save under: the last part of a
/// path, without controls or reordering marks, trimmed, at most 255 bytes
/// (keeping the extension when it can), and `file` when nothing is left.
pub fn sanitize_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut n: String = base.chars().filter(|c| !bad_char(*c)).collect();
    n = n.trim().trim_start_matches('.').trim().to_string();
    if n.len() > MAX_NAME {
        let ext = n
            .rfind('.')
            .map(|i| n[i..].to_string())
            .filter(|e| e.len() <= 16)
            .unwrap_or_default();
        let mut cut = MAX_NAME - ext.len();
        while !n.is_char_boundary(cut) {
            cut -= 1;
        }
        n = format!("{}{ext}", n[..cut].trim_end());
    }
    if n.is_empty() || n == "." || n == ".." {
        "file".into()
    } else {
        n
    }
}

/// `type/subtype` in lower case, of the characters RFC 6838 allows.
pub fn mime_ok(m: &str) -> bool {
    let tok = |t: &str| {
        !t.is_empty()
            && t.len() <= 63
            && t.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(
                        b,
                        b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                    )
            })
    };
    matches!(m.split_once('/'), Some((t, s)) if tok(t) && tok(s))
}

/// Types a browser would run or lay out as a page if shown from the
/// server's own address. Hosts send them only as downloads, as
/// `application/octet-stream`.
pub fn active_type(m: &str) -> bool {
    matches!(
        m,
        "text/html"
            | "application/xhtml+xml"
            | "image/svg+xml"
            | "text/xml"
            | "application/xml"
            | "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-shockwave-flash"
            | "text/xsl"
            | "application/xslt+xml"
            | "multipart/x-mixed-replace"
    ) || m.ends_with("+xml")
}

/// Why opening this file on a computer could run code: a program, a
/// script, an installer or disk image, a shortcut, a document with
/// macros, or a web page. `None` for files that are only read (PDF,
/// pictures, plain documents). Clients ask before saving or opening one,
/// and never mark it executable. Decided by the name and the type, so
/// every client gives the same answer.
pub fn runs_code(name: &str, mime: &str) -> Option<&'static str> {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let why = match ext.as_str() {
        "app" | "exe" | "com" | "scr" | "msi" | "msix" | "appx" | "dll" | "so" | "dylib"
        | "run" | "elf" | "apk" | "ipa" | "jar" | "class" | "wasm" => "a program",
        "sh" | "bash" | "zsh" | "fish" | "csh" | "ksh" | "command" | "tool" | "bat" | "cmd"
        | "ps1" | "psm1" | "vbs" | "vbe" | "js" | "jse" | "mjs" | "cjs" | "wsf" | "wsh" | "hta"
        | "py" | "pyw" | "rb" | "pl" | "php" | "lua" | "applescript" | "scpt" | "scptd"
        | "workflow" | "action" | "shortcut" | "reg" | "inf" => "a script",
        "pkg" | "mpkg" | "dmg" | "iso" | "img" | "deb" | "rpm" | "appimage" | "snap"
        | "flatpak" | "crx" | "xpi" | "vsix" | "prefpane" | "kext" | "plugin" | "mobileconfig"
        | "terminal" => "an installer or disk image",
        "lnk" | "url" | "webloc" | "inetloc" | "desktop" | "library-ms" | "searchconnector-ms"
        | "settingcontent-ms" | "scf" => "a shortcut",
        "docm" | "dotm" | "xlsm" | "xltm" | "xlam" | "pptm" | "potm" | "ppam" | "ppsm" | "sldm"
        | "xll" => "a document with macros",
        "html" | "htm" | "xhtml" | "mht" | "mhtml" | "svg" | "svgz" | "xml" | "xsl" => "a web page",
        _ => "",
    };
    if !why.is_empty() {
        return Some(why);
    }
    if active_type(mime) {
        return Some("a web page");
    }
    match mime {
        "application/x-msdownload"
        | "application/x-executable"
        | "application/x-mach-binary"
        | "application/x-sh"
        | "application/x-apple-diskimage"
        | "application/vnd.microsoft.portable-executable" => Some("a program"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_code() {
        assert_eq!(runs_code("report.pdf", "application/pdf"), None);
        assert_eq!(runs_code("photo.JPG", "image/jpeg"), None);
        assert_eq!(
            runs_code(
                "notes.docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            ),
            None
        );
        assert_eq!(
            runs_code("install.command", "application/octet-stream"),
            Some("a script")
        );
        assert_eq!(
            runs_code("Setup.EXE", "application/octet-stream"),
            Some("a program")
        );
        assert_eq!(
            runs_code("budget.xlsm", "application/octet-stream"),
            Some("a document with macros")
        );
        assert_eq!(
            runs_code("invoice.pdf.html", "text/html"),
            Some("a web page")
        );
        assert_eq!(
            runs_code("Tool.dmg", "application/octet-stream"),
            Some("an installer or disk image")
        );
        assert_eq!(
            runs_code("noname", "application/x-mach-binary"),
            Some("a program")
        );
        assert_eq!(runs_code("picture", "image/svg+xml"), Some("a web page"));
    }

    #[test]
    fn names() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\Users\\a\\plan.pdf"), "plan.pdf");
        assert_eq!(sanitize_name("  .hidden  "), "hidden");
        assert_eq!(sanitize_name("a\u{202e}fdp.exe"), "afdp.exe");
        assert_eq!(sanitize_name("x\n\0y.txt"), "xy.txt");
        assert_eq!(sanitize_name(".."), "file");
        assert_eq!(sanitize_name(""), "file");
        let long = format!("{}.tar.gz", "あ".repeat(200));
        let s = sanitize_name(&long);
        assert!(
            s.len() <= MAX_NAME && s.ends_with(".gz") && name_ok(&s),
            "{s}"
        );
        assert!(name_ok("[deleted]"));
        assert!(!name_ok("a/b") && !name_ok(" a") && !name_ok(".."));
    }

    #[test]
    fn types() {
        assert!(mime_ok("image/png") && mime_ok("application/vnd.ms-excel"));
        assert!(!mime_ok("Image/PNG") && !mime_ok("text/plain; charset=utf-8") && !mime_ok("png"));
        assert!(active_type("text/html") && active_type("image/svg+xml"));
        assert!(!active_type("image/png") && !active_type("application/pdf"));
    }
}
