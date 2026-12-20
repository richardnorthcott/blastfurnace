// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The text of a document from a file store: plain text, Markdown, CSV,
//! Word (docx), Excel (xlsx) and PowerPoint (pptx).
//!
//! These files come from outside, so everything is bounded. The ZIP goes
//! through the Smelter's strict reader ([`crate::smelter::zip`]): no
//! encryption, no ZIP64, at most [`ENTRIES`] entries, [`PART`] bytes a part
//! and [`UNPACKED`] in all, and no entry packed too tightly (a ZIP bomb).
//! Only the parts that hold text are unpacked, in memory. The XML is read
//! by a small scanner that knows tags, attributes and the five built-in
//! entities: a document type declaration (the way to define entities, and
//! to name outside files) refuses the file. It keeps no tree and doesn't
//! recurse, stops at the number of characters wanted, and gives up at a
//! deadline. Nothing in a document is run, fetched or followed.
//!
//! What people hid stays out: hidden sheets, hidden slides, hidden and
//! deleted text. Speaker notes and comments aren't read either. Old binary
//! Office files (doc, xls, ppt) and PDF have no reader here.

use crate::smelter::zip::{Archive, Limits};
use anyhow::{bail, ensure, Context, Result};
use std::io::Cursor;
use std::time::{Duration, Instant};

/// The biggest file whose text is read.
pub const MAX_FILE: u64 = 20 << 20;
/// Entries one document may have.
const ENTRIES: usize = 5_000;
/// Bytes one part may unpack to.
const PART: u64 = 32 << 20;
/// Bytes a document may unpack to.
const UNPACKED: u64 = 128 << 20;
/// How long one document may take.
const TIME: Duration = Duration::from_secs(5);

/// How a file's text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Docx,
    Xlsx,
    Pptx,
}

/// Whether a file of this name has text to read, and how. The name's
/// ending decides; the bytes must then be what it says.
pub fn kind(name: &str) -> Option<Kind> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "txt" | "text" | "md" | "markdown" | "csv" => Kind::Plain,
        "docx" => Kind::Docx,
        "xlsx" => Kind::Xlsx,
        "pptx" => Kind::Pptx,
        _ => return None,
    })
}

/// The first `max` characters of the document's text.
pub fn text(kind: Kind, bytes: &[u8], max: usize) -> Result<String> {
    text_until(kind, bytes, max, Instant::now() + TIME)
}

fn text_until(kind: Kind, bytes: &[u8], max: usize, until: Instant) -> Result<String> {
    ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "too big: the file is over {MAX_FILE} bytes"
    );
    let mut out = Out {
        text: String::new(),
        left: max,
        until,
    };
    match kind {
        Kind::Plain => return plain(bytes, max),
        Kind::Docx => docx(bytes, &mut out)?,
        Kind::Xlsx => xlsx(bytes, &mut out)?,
        Kind::Pptx => pptx(bytes, &mut out)?,
    }
    Ok(out.text.trim().to_string())
}

/// UTF-8, or UTF-16 that says so with a byte order mark.
fn plain(bytes: &[u8], max: usize) -> Result<String> {
    let wide = |le: bool| -> String {
        let units = bytes[2..].chunks_exact(2).map(|c| {
            if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        });
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .take(max)
            .collect()
    };
    let t = match bytes {
        [0xFF, 0xFE, ..] => wide(true),
        [0xFE, 0xFF, ..] => wide(false),
        _ => {
            let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
            let t = match std::str::from_utf8(b) {
                Ok(t) => t,
                // Cut in the middle of a character, at the very end.
                Err(e) if e.error_len().is_none() => {
                    std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or("")
                }
                Err(_) => bail!("invalid: the text isn't UTF-8"),
            };
            t.chars().take(max).collect()
        }
    };
    ensure!(!t.contains('\0'), "invalid: that isn't text");
    Ok(t)
}

/// Text gathered so far, how much more is wanted, and by when.
struct Out {
    text: String,
    left: usize,
    until: Instant,
}

impl Out {
    fn push(&mut self, s: &str) {
        for c in s.chars().take(self.left) {
            self.text.push(if c.is_control() && c != '\n' && c != '\t' {
                ' '
            } else {
                c
            });
            self.left -= 1;
        }
    }

    fn line(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.push("\n");
        }
    }

    fn full(&self) -> bool {
        self.left == 0
    }
}

// MARK: XML

enum Token<'a> {
    /// A start tag: its name without a prefix, its attributes as written,
    /// and whether it ends itself (`<a/>`).
    Open(&'a str, &'a str, bool),
    Close(&'a str),
    /// Text as written, entities and all.
    Text(&'a str),
    /// A CDATA section: no entities in it.
    Raw(&'a str),
}

struct Xml<'a> {
    rest: &'a str,
    until: Instant,
    n: u32,
}

fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |n| n.1)
}

impl<'a> Xml<'a> {
    fn new(bytes: &'a [u8], until: Instant) -> Result<Xml<'a>> {
        let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let rest = std::str::from_utf8(b).context("invalid: the document isn't UTF-8")?;
        Ok(Xml { rest, until, n: 0 })
    }

    fn after(&mut self, skip: usize, end: &str) -> Result<&'a str> {
        let body = &self.rest[skip..];
        let i = body
            .find(end)
            .context("invalid: the document's XML is cut short")?;
        self.rest = &body[i + end.len()..];
        Ok(&body[..i])
    }

    fn next(&mut self) -> Result<Option<Token<'a>>> {
        loop {
            self.n = self.n.wrapping_add(1);
            if self.n.is_multiple_of(1024) {
                ensure!(
                    Instant::now() < self.until,
                    "too slow: the document takes too long to read"
                );
            }
            if self.rest.is_empty() {
                return Ok(None);
            }
            if !self.rest.starts_with('<') {
                let i = self.rest.find('<').unwrap_or(self.rest.len());
                let (t, r) = self.rest.split_at(i);
                self.rest = r;
                return Ok(Some(Token::Text(t)));
            }
            if self.rest.starts_with("<!--") {
                self.after(4, "-->")?;
                continue;
            }
            if self.rest.starts_with("<?") {
                self.after(2, "?>")?;
                continue;
            }
            if self.rest.starts_with("<![CDATA[") {
                return Ok(Some(Token::Raw(self.after(9, "]]>")?)));
            }
            if self.rest.starts_with("<!") {
                bail!("unsafe: the document declares its own XML types or entities");
            }
            if self.rest.starts_with("</") {
                let n = self.after(2, ">")?;
                return Ok(Some(Token::Close(local(n.trim()))));
            }
            // A `>` may sit inside a quoted attribute.
            let mut quote = None;
            let end = self
                .rest
                .bytes()
                .position(|b| match quote {
                    Some(q) => {
                        if b == q {
                            quote = None;
                        }
                        false
                    }
                    None if b == b'"' || b == b'\'' => {
                        quote = Some(b);
                        false
                    }
                    None => b == b'>',
                })
                .context("invalid: the document's XML is cut short")?;
            let tag = &self.rest[1..end];
            self.rest = &self.rest[end + 1..];
            let (tag, empty) = match tag.strip_suffix('/') {
                Some(t) => (t, true),
                None => (tag, false),
            };
            let i = tag
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(tag.len());
            return Ok(Some(Token::Open(local(&tag[..i]), &tag[i..], empty)));
        }
    }
}

/// Undoes `&lt; &gt; &amp; &quot; &apos;` and numbered characters. Any other
/// entity stays as it's written: a document can't define one.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let c = end.and_then(|e| match &rest[1..e] {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n => n
                .strip_prefix("#x")
                .map(|h| u32::from_str_radix(h, 16))
                .or_else(|| n.strip_prefix('#').map(str::parse))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// An attribute's value, by its name without a prefix.
fn attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let v = rest[eq + 1..].trim_start();
        let q = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let v = &v[1..];
        let end = v.find(q)?;
        if local(key) == name {
            return Some(unescape(&v[..end]));
        }
        rest = &v[end + 1..];
    }
    None
}

/// An on/off attribute or element (`<w:vanish/>`, `show="0"`).
fn off(v: Option<String>) -> bool {
    matches!(v.as_deref(), Some("0" | "false" | "off"))
}

// MARK: documents

type Zip<'a> = Archive<Cursor<&'a [u8]>>;

fn open(bytes: &[u8]) -> Result<Zip<'_>> {
    Archive::open(
        Cursor::new(bytes),
        Limits {
            entry: PART,
            total: UNPACKED,
            entries: ENTRIES,
            ..Limits::default()
        },
    )
}

fn part(z: &mut Zip, name: &str) -> Result<Vec<u8>> {
    let e = z
        .find(name)
        .with_context(|| format!("invalid: the document has no {name}"))?
        .clone();
    z.read(&e)
}

fn docx(bytes: &[u8], out: &mut Out) -> Result<()> {
    let mut z = open(bytes)?;
    let doc = part(&mut z, "word/document.xml")?;
    let mut x = Xml::new(&doc, out.until)?;
    let (mut in_text, mut hidden, mut in_run) = (false, false, false);
    // A text box comes twice: as it is, and again for old readers.
    let mut again = false;
    while let Some(t) = x.next()? {
        if out.full() {
            break;
        }
        match t {
            Token::Open("Fallback", _, false) => again = true,
            Token::Close("Fallback") => again = false,
            _ if again => {}
            Token::Open("r", _, false) => (hidden, in_run) = (false, true),
            Token::Open("vanish", a, _) if in_run => hidden = !off(attr(a, "val")),
            Token::Open("t", _, false) => in_text = true,
            Token::Open("tab", _, _) if in_run => out.push("\t"),
            Token::Open("br" | "cr", _, _) => out.line(),
            Token::Close("r") => in_run = false,
            Token::Close("t") => in_text = false,
            Token::Close("p") => out.line(),
            Token::Text(t) if in_text && !hidden => out.push(&unescape(t)),
            Token::Raw(t) if in_text && !hidden => out.push(t),
            _ => {}
        }
    }
    Ok(())
}

fn pptx(bytes: &[u8], out: &mut Out) -> Result<()> {
    let mut z = open(bytes)?;
    let mut slides: Vec<(u32, String)> = z
        .entries
        .iter()
        .filter_map(|e| {
            let n = e.name.strip_prefix("ppt/slides/slide")?;
            Some((n.strip_suffix(".xml")?.parse().ok()?, e.name.clone()))
        })
        .collect();
    slides.sort();
    ensure!(
        !slides.is_empty() || z.find("ppt/presentation.xml").is_some(),
        "invalid: that isn't a presentation"
    );
    for (n, name) in slides {
        let xml = part(&mut z, &name)?;
        let mut x = Xml::new(&xml, out.until)?;
        let mut in_text = false;
        while let Some(t) = x.next()? {
            if out.full() {
                return Ok(());
            }
            match t {
                Token::Open("sld", a, _) => {
                    if off(attr(a, "show")) {
                        break;
                    }
                    out.line();
                    out.push(&format!("Slide {n}\n"));
                }
                Token::Open("t", _, false) => in_text = true,
                Token::Open("br", _, _) => out.line(),
                Token::Close("t") => in_text = false,
                Token::Close("p") => out.line(),
                Token::Text(t) if in_text => out.push(&unescape(t)),
                Token::Raw(t) if in_text => out.push(t),
                _ => {}
            }
        }
    }
    Ok(())
}

/// The shown sheets, in order: `(name, part)`.
fn sheets(z: &mut Zip, until: Instant) -> Result<Vec<(String, String)>> {
    let rels = part(z, "xl/_rels/workbook.xml.rels")?;
    let mut targets = std::collections::HashMap::new();
    let mut x = Xml::new(&rels, until)?;
    while let Some(t) = x.next()? {
        if let Token::Open("Relationship", a, _) = t {
            if let (Some(id), Some(t)) = (attr(a, "Id"), attr(a, "Target")) {
                let t = match t.strip_prefix('/') {
                    Some(abs) => abs.to_string(),
                    None => format!("xl/{t}"),
                };
                targets.insert(id, t);
            }
        }
    }
    let book = part(z, "xl/workbook.xml")?;
    let mut out = vec![];
    let mut x = Xml::new(&book, until)?;
    while let Some(t) = x.next()? {
        if let Token::Open("sheet", a, _) = t {
            let shown = attr(a, "state").is_none_or(|s| s == "visible");
            let at = attr(a, "id").and_then(|i| targets.get(&i).cloned());
            if let (true, Some(at)) = (shown, at) {
                out.push((attr(a, "name").unwrap_or_default(), at));
            }
        }
    }
    Ok(out)
}

/// The workbook's shared strings. Each is cut at what's wanted, so a huge
/// one can't be copied into many cells.
fn shared(z: &mut Zip, until: Instant, max: usize) -> Result<Vec<String>> {
    if z.find("xl/sharedStrings.xml").is_none() {
        return Ok(vec![]);
    }
    let xml = part(z, "xl/sharedStrings.xml")?;
    let mut x = Xml::new(&xml, until)?;
    let mut all = vec![];
    let mut cur = Out {
        text: String::new(),
        left: max,
        until,
    };
    // Phonetic guides (`rPh`) repeat the text in kana.
    let (mut in_text, mut phonetic) = (false, false);
    while let Some(t) = x.next()? {
        match t {
            Token::Open("si", _, true) => all.push(String::new()),
            Token::Open("rPh", _, false) => phonetic = true,
            Token::Open("t", _, false) => in_text = true,
            Token::Close("rPh") => phonetic = false,
            Token::Close("t") => in_text = false,
            Token::Close("si") => {
                all.push(std::mem::take(&mut cur.text));
                cur.left = max;
            }
            Token::Text(t) if in_text && !phonetic => cur.push(&unescape(t)),
            Token::Raw(t) if in_text && !phonetic => cur.push(t),
            _ => {}
        }
    }
    Ok(all)
}

fn xlsx(bytes: &[u8], out: &mut Out) -> Result<()> {
    let mut z = open(bytes)?;
    let sheets = sheets(&mut z, out.until)?;
    let strings = shared(&mut z, out.until, out.left)?;
    for (name, at) in sheets {
        // A chart sheet has no cells, and may have no part we read.
        if !at.starts_with("xl/worksheets/") || z.find(&at).is_none() {
            continue;
        }
        let xml = part(&mut z, &at)?;
        out.line();
        out.push(&format!("Sheet {name}\n"));
        let mut x = Xml::new(&xml, out.until)?;
        let (mut by_index, mut in_value, mut first) = (false, false, true);
        let mut cell = String::new();
        while let Some(t) = x.next()? {
            if out.full() {
                return Ok(());
            }
            match t {
                Token::Open("row", _, false) => first = true,
                Token::Open("c", a, false) => {
                    by_index = attr(a, "t").as_deref() == Some("s");
                    cell.clear();
                }
                Token::Open("v" | "t", _, false) => in_value = true,
                Token::Close("v" | "t") => in_value = false,
                Token::Text(t) if in_value && cell.len() < 64 * 1024 => {
                    cell.push_str(&unescape(t));
                }
                Token::Raw(t) if in_value && cell.len() < 64 * 1024 => cell.push_str(t),
                Token::Close("c") => {
                    let v = if by_index {
                        cell.trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| strings.get(i))
                            .map_or("", String::as_str)
                    } else {
                        cell.as_str()
                    };
                    if !v.is_empty() {
                        if !first {
                            out.push(" | ");
                        }
                        first = false;
                        out.push(v);
                    }
                }
                Token::Close("row") if !first => out.line(),
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smelter::zip;

    fn read(k: Kind, parts: &[(&str, &str)]) -> Result<String> {
        let p: Vec<(&str, &[u8])> = parts.iter().map(|(n, x)| (*n, x.as_bytes())).collect();
        text(k, &zip::write(&p), 1000)
    }

    #[test]
    fn word_text_without_what_is_hidden() {
        let t = read(
            Kind::Docx,
            &[(
                "word/document.xml",
                r#"<?xml version="1.0"?><w:document xmlns:w="x"><w:body>
                <w:p><w:pPr><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:t>Plan &amp; budget</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> 2027 &#x65E5;</w:t></w:r></w:p>
                <w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>hidden</w:t></w:r><w:r><w:rPr><w:vanish w:val="0"/></w:rPr><w:t>shown</w:t></w:r></w:p>
                <w:p><w:del><w:r><w:delText>deleted</w:delText></w:r></w:del><w:r><w:t><![CDATA[a < b]]></w:t></w:r></w:p></w:body></w:document>"#,
            )],
        )
        .unwrap();
        assert_eq!(t, "Plan & budget\t 2027 日\nshown\na < b");
    }

    #[test]
    fn excel_cells_of_shown_sheets() {
        let t = read(
            Kind::Xlsx,
            &[
                ("xl/workbook.xml", r#"<workbook><sheets><sheet name="Costs" sheetId="1" r:id="rId1"/><sheet name="Pay" sheetId="2" state="hidden" r:id="rId2"/></sheets></workbook>"#),
                ("xl/_rels/workbook.xml.rels", r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/></Relationships>"#),
                ("xl/sharedStrings.xml", "<sst><si><t>Kiln</t></si><si><r><t>Cl</t></r><r><t>ay</t></r><rPh><t>x</t></rPh></si></sst>"),
                ("xl/worksheets/sheet1.xml", r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>1200.5</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"/><c r="C2" t="inlineStr"><is><t>per kg</t></is></c><c r="D2" t="s"><v>99</v></c></row></sheetData></worksheet>"#),
                ("xl/worksheets/sheet2.xml", r#"<worksheet><sheetData><row><c><v>777</v></c></row></sheetData></worksheet>"#),
            ],
        )
        .unwrap();
        assert_eq!(t, "Sheet Costs\nKiln | 1200.5\nClay | per kg");
    }

    #[test]
    fn slides_in_order_without_hidden_ones() {
        let s = |show: &str, t: &str| {
            format!(
                "<p:sld{show}><p:txBody><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:txBody></p:sld>"
            )
        };
        let t = read(
            Kind::Pptx,
            &[
                ("ppt/slides/slide10.xml", &s("", "Last")),
                ("ppt/slides/slide2.xml", &s(r#" show="0""#, "Secret")),
                ("ppt/slides/slide1.xml", &s("", "First")),
            ],
        )
        .unwrap();
        assert_eq!(t, "Slide 1\nFirst\n\nSlide 10\nLast");
    }

    #[test]
    fn entities_cannot_be_defined() {
        let lol = r#"<!DOCTYPE d [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;">]><w:document><w:p><w:r><w:t>&b;</w:t></w:r></w:p></w:document>"#;
        let e = read(Kind::Docx, &[("word/document.xml", lol)]).unwrap_err();
        assert!(e.to_string().starts_with("unsafe"), "{e}");
        // One nobody defined stays as written.
        let x = "<d><r><t>&b; &#xD800; &</t></r></d>";
        assert_eq!(
            read(Kind::Docx, &[("word/document.xml", x)]).unwrap(),
            "&b; &#xD800; &"
        );
    }

    #[test]
    fn bombs_lies_and_junk_are_refused() {
        let zeros = vec![b'a'; 8 << 20];
        let bomb = zip::write(&[("word/document.xml", &zeros[..])]);
        assert!(bomb.len() < 100_000);
        let e = text(Kind::Docx, &bomb, 10).unwrap_err();
        assert!(e.to_string().contains("bomb"), "{e}");
        let names: Vec<String> = (0..=ENTRIES).map(|i| format!("{i}")).collect();
        let many: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        let e = text(Kind::Docx, &zip::write(&many), 10).unwrap_err();
        assert!(e.to_string().contains("too many entries"), "{e}");
        assert!(text(Kind::Docx, b"not a document", 10).is_err());
        assert!(read(Kind::Docx, &[("other.xml", "<a/>")]).is_err());
        for cut in ["<w:t", "<a b=\"", "<!-- x", "<![CDATA[x", "</a"] {
            assert!(
                read(Kind::Docx, &[("word/document.xml", cut)]).is_err(),
                "{cut}"
            );
        }
        let big = vec![b'x'; MAX_FILE as usize + 1];
        assert!(text(Kind::Plain, &big, 10).is_err());
    }

    #[test]
    fn it_stops_at_what_is_wanted_and_at_the_deadline() {
        let xml = format!("<d>{}</d>", "<r><t>word </t></r>".repeat(20_000));
        let z = zip::write(&[("word/document.xml", xml.as_bytes())]);
        assert_eq!(text(Kind::Docx, &z, 9).unwrap(), "word word");
        let e = text_until(Kind::Docx, &z, 1 << 20, Instant::now()).unwrap_err();
        assert!(e.to_string().starts_with("too slow"), "{e}");
    }

    #[test]
    fn plain_text_in_the_encodings_we_know() {
        assert_eq!(
            text(Kind::Plain, "\u{FEFF}日本".as_bytes(), 1).unwrap(),
            "日"
        );
        assert_eq!(text(Kind::Plain, b"\xFF\xFEh\0i\0", 9).unwrap(), "hi");
        assert!(text(Kind::Plain, b"\x93\xFA\x96\x7B", 9).is_err());
        assert!(text(Kind::Plain, b"a\0b", 9).is_err());
        assert_eq!(kind("Plan.DOCX"), Some(Kind::Docx));
        assert_eq!(kind("a.pdf"), None);
        assert_eq!(kind("README"), None);
    }
}
