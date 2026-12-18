// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Profile pictures (feature `avatars`).
//!
//! A picture is a PNG, JPEG, GIF or WebP of at most [`MAX_BYTES`] and
//! [`MAX_SIDE`] pixels a side. [`clean`] walks the file's structure and
//! writes it again with only what draws the image: text, EXIF, XMP,
//! comments, application blocks, a GIF's later frames and an APNG's
//! animation go; anything after the image's end, a structure it doesn't
//! understand, markup inside, or an animated WebP is refused. It is
//! idempotent (`clean(clean(x)) == clean(x)`), so the device can clean a
//! picture before it leaves (EXIF never reaches the server), the server
//! cleans again, and a partner server checks that bytes it fetched are
//! already clean.
//!
//! A picture is named by the SHA-256 of its cleaned bytes, in hex, and
//! served at [`url`]; anyone holding bytes can check them against the
//! name.

use anyhow::{bail, ensure, Result};
use sha2::{Digest, Sha256};

/// The largest picture, in bytes.
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// The widest and tallest picture, in pixels.
pub const MAX_SIDE: u32 = 1024;

/// A cleaned picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// The SHA-256 of the bytes, in hex: the picture's name.
    pub fn hash(&self) -> String {
        hex::encode(Sha256::digest(&self.bytes))
    }
}

/// Whether `h` is a picture's name (64 lower-case hex digits).
pub fn valid_hash(h: &str) -> bool {
    h.len() == 64
        && h.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Where a server serves the picture named `hash`, relative to its base.
pub fn url(hash: &str) -> String {
    format!("/v1/avatars/{hash}")
}

/// What a payload carries for a picture: `{url, hash}`.
pub fn json(hash: &str) -> serde_json::Value {
    serde_json::json!({ "url": url(hash), "hash": hash })
}

/// Checks a picture and writes it again without metadata. See the module.
pub fn clean(input: &[u8]) -> Result<Picture> {
    ensure!(!input.is_empty(), "invalid: the picture is empty");
    ensure!(
        input.len() <= MAX_BYTES,
        "too big: a picture is at most {} MiB",
        MAX_BYTES >> 20
    );
    let (bytes, mime, (w, h)) = if input.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (b, d) = png(input)?;
        (b, "image/png", d)
    } else if input.starts_with(&[0xff, 0xd8, 0xff]) {
        let (b, d) = jpeg(input)?;
        (b, "image/jpeg", d)
    } else if input.starts_with(b"GIF87a") || input.starts_with(b"GIF89a") {
        let (b, d) = gif(input)?;
        (b, "image/gif", d)
    } else if input.len() >= 12 && &input[..4] == b"RIFF" && &input[8..12] == b"WEBP" {
        let (b, d) = webp(input)?;
        (b, "image/webp", d)
    } else {
        bail!("invalid: a picture is a PNG, JPEG, GIF or WebP image (not SVG)")
    };
    ensure!(
        (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h),
        "too large: a picture is at most {MAX_SIDE}×{MAX_SIDE} pixels; this one is {w}×{h}"
    );
    ensure!(
        !has_markup(&bytes),
        "invalid: this picture carries a web page or script inside it"
    );
    Ok(Picture {
        bytes,
        mime,
        width: w,
        height: h,
    })
}

/// Markup a browser could be talked into running, anywhere in the bytes.
fn has_markup(b: &[u8]) -> bool {
    const BAD: &[&[u8]] = &[
        b"<script",
        b"<html",
        b"<svg",
        b"<iframe",
        b"<?xml",
        b"<!doctype",
        b"<body",
        b"<object",
        b"<embed",
        b"javascript:",
    ];
    (0..b.len()).any(|i| {
        (b[i] == b'<' || b[i] | 0x20 == b'j')
            && BAD
                .iter()
                .any(|m| b.len() - i >= m.len() && b[i..i + m.len()].eq_ignore_ascii_case(m))
    })
}

/// Only zero bytes may follow an image's end (some cameras pad); anything
/// else makes the file two things at once.
fn trailing_ok(rest: &[u8]) -> Result<()> {
    ensure!(
        rest.iter().all(|b| *b == 0),
        "invalid: something follows the image's end (a file that is two things at once)"
    );
    Ok(())
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for p in parts {
        for &b in *p {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
    }
    !c
}

// MARK: PNG

/// Chunks kept besides IHDR, PLTE, IDAT and IEND: they change how the
/// pixels look, and carry no words.
const PNG_KEEP: &[&[u8; 4]] = &[
    b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"bKGD", b"sBIT",
];

fn png(b: &[u8]) -> Result<(Vec<u8>, (u32, u32))> {
    let bad = || anyhow::anyhow!("invalid: the PNG is damaged");
    let mut out = b[..8].to_vec();
    let mut i = 8;
    let mut dims = None;
    let mut idat = false;
    loop {
        ensure!(i + 12 <= b.len(), bad());
        let len = be32(&b[i..]) as usize;
        let ty: [u8; 4] = b[i + 4..i + 8].try_into().map_err(|_| bad())?;
        ensure!(len <= b.len() && i + 12 + len <= b.len(), bad());
        let data = &b[i + 8..i + 8 + len];
        let crc = be32(&b[i + 8 + len..]);
        ensure!(crc32(&[&ty, data]) == crc, bad());
        let whole = &b[i..i + 12 + len];
        i += 12 + len;
        match &ty {
            b"IHDR" => {
                ensure!(dims.is_none() && out.len() == 8 && len == 13, bad());
                dims = Some((be32(data), be32(&data[4..])));
                out.extend_from_slice(whole);
            }
            b"PLTE" | b"IDAT" => {
                ensure!(dims.is_some(), bad());
                idat |= &ty == b"IDAT";
                out.extend_from_slice(whole);
            }
            b"IEND" => {
                ensure!(dims.is_some() && idat, bad());
                out.extend_from_slice(whole);
                trailing_ok(&b[i..])?;
                return Ok((out, dims.ok_or_else(bad)?));
            }
            t if PNG_KEEP.contains(&t) => {
                ensure!(dims.is_some(), bad());
                out.extend_from_slice(whole);
            }
            // Text, EXIF, time, an APNG's frames and anything unknown and
            // safe to drop (lower-case first letter) go.
            t if t[0].is_ascii_lowercase() => {}
            _ => bail!("invalid: the PNG has a part this server doesn't know"),
        }
    }
}

// MARK: JPEG

fn jpeg(b: &[u8]) -> Result<(Vec<u8>, (u32, u32))> {
    let bad = || anyhow::anyhow!("invalid: the JPEG is damaged");
    let mut out = vec![0xff, 0xd8];
    let mut i = 2;
    let mut dims = None;
    let mut scanned = false;
    loop {
        ensure!(i + 2 <= b.len(), bad());
        ensure!(b[i] == 0xff, bad());
        let m = b[i + 1];
        if m == 0xff {
            // Fill bytes before a marker.
            i += 1;
            continue;
        }
        match m {
            0xd9 => {
                ensure!(dims.is_some() && scanned, bad());
                out.extend_from_slice(&[0xff, 0xd9]);
                trailing_ok(&b[i + 2..])?;
                return Ok((out, dims.ok_or_else(bad)?));
            }
            0xd8 | 0x01 | 0xd0..=0xd7 => bail!(bad()),
            _ => {}
        }
        ensure!(i + 4 <= b.len(), bad());
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        ensure!(len >= 2 && i + 2 + len <= b.len(), bad());
        let seg = &b[i..i + 2 + len];
        let data = &b[i + 4..i + 2 + len];
        i += 2 + len;
        match m {
            // JFIF; colour profiles; Adobe's colour transform.
            0xe0 if data.starts_with(b"JFIF\0") => out.extend_from_slice(seg),
            0xe2 if data.starts_with(b"ICC_PROFILE\0") => out.extend_from_slice(seg),
            0xee if data.starts_with(b"Adobe") => out.extend_from_slice(seg),
            // Other application blocks (EXIF, XMP, IPTC…) and comments.
            0xe0..=0xef | 0xfe => {}
            0xc0..=0xcf if !matches!(m, 0xc4 | 0xc8 | 0xcc) => {
                ensure!(data.len() >= 6, bad());
                let h = u16::from_be_bytes([data[1], data[2]]) as u32;
                let w = u16::from_be_bytes([data[3], data[4]]) as u32;
                dims.get_or_insert((w, h));
                out.extend_from_slice(seg);
            }
            0xda => {
                ensure!(dims.is_some(), bad());
                out.extend_from_slice(seg);
                // The entropy-coded data runs to the next marker that isn't
                // a stuffed 0xff or a restart.
                let start = i;
                loop {
                    ensure!(i + 1 < b.len(), bad());
                    if b[i] == 0xff && !matches!(b[i + 1], 0x00 | 0xd0..=0xd7 | 0xff) {
                        break;
                    }
                    i += 1;
                }
                out.extend_from_slice(&b[start..i]);
                scanned = true;
            }
            // Tables and the rest of what decodes the image.
            0xc4 | 0xcc | 0xdb | 0xdd | 0xdc | 0xde | 0xdf => out.extend_from_slice(seg),
            _ => bail!("invalid: the JPEG has a part this server doesn't know"),
        }
    }
}

// MARK: GIF

/// Sub-blocks from `i` to their terminator; answers the index after it.
fn gif_blocks(b: &[u8], mut i: usize) -> Result<usize> {
    loop {
        ensure!(i < b.len(), "invalid: the GIF is damaged");
        let n = b[i] as usize;
        i += 1 + n;
        if n == 0 {
            return Ok(i);
        }
    }
}

fn gif(b: &[u8]) -> Result<(Vec<u8>, (u32, u32))> {
    let bad = || anyhow::anyhow!("invalid: the GIF is damaged");
    ensure!(b.len() >= 13, bad());
    let w = u16::from_le_bytes([b[6], b[7]]) as u32;
    let h = u16::from_le_bytes([b[8], b[9]]) as u32;
    let packed = b[10];
    let mut i = 13;
    if packed & 0x80 != 0 {
        i += 3 << ((packed & 7) + 1);
    }
    ensure!(i <= b.len(), bad());
    let mut out = b[..i].to_vec();
    loop {
        ensure!(i < b.len(), bad());
        match b[i] {
            0x21 => {
                ensure!(i + 1 < b.len(), bad());
                let end = gif_blocks(b, i + 2)?;
                // The graphic control (transparency) is kept; comments,
                // application blocks and plain text go.
                if b[i + 1] == 0xf9 {
                    out.extend_from_slice(&b[i..end]);
                }
                i = end;
            }
            0x2c => {
                ensure!(i + 10 <= b.len(), bad());
                let p = b[i + 9];
                let mut end = i + 10;
                if p & 0x80 != 0 {
                    end += 3 << ((p & 7) + 1);
                }
                // The LZW code size, then the image data.
                end = gif_blocks(b, end + 1)?;
                out.extend_from_slice(&b[i..end]);
                // The first frame only.
                out.push(0x3b);
                return Ok((out, (w, h)));
            }
            0x3b => bail!("invalid: the GIF has no image"),
            _ => bail!(bad()),
        }
    }
}

// MARK: WebP

fn webp(b: &[u8]) -> Result<(Vec<u8>, (u32, u32))> {
    let bad = || anyhow::anyhow!("invalid: the WebP is damaged");
    let size = le32(&b[4..]) as usize;
    ensure!(
        size >= 4 && size.is_multiple_of(2) && 8 + size <= b.len(),
        bad()
    );
    trailing_ok(&b[8 + size..])?;
    let end = 8 + size;
    let mut i = 12;
    let mut body = Vec::new();
    let mut canvas = None;
    let mut image = None;
    let mut vp8x_at = None;
    while i < end {
        ensure!(i + 8 <= end, bad());
        let ty: [u8; 4] = b[i..i + 4].try_into().map_err(|_| bad())?;
        let len = le32(&b[i + 4..]) as usize;
        let padded = len + (len & 1);
        ensure!(len <= end && i + 8 + padded <= end, bad());
        let data = &b[i + 8..i + 8 + len];
        let whole = &b[i..i + 8 + padded];
        i += 8 + padded;
        match &ty {
            b"VP8X" => {
                ensure!(body.is_empty() && len == 10, bad());
                ensure!(
                    data[0] & 0x02 == 0,
                    "invalid: animated WebP pictures aren't taken; send a still"
                );
                let w = (data[4] as u32 | (data[5] as u32) << 8 | (data[6] as u32) << 16) + 1;
                let h = (data[7] as u32 | (data[8] as u32) << 8 | (data[9] as u32) << 16) + 1;
                canvas = Some((w, h));
                vp8x_at = Some(body.len());
                body.extend_from_slice(whole);
            }
            b"ANIM" | b"ANMF" => {
                bail!("invalid: animated WebP pictures aren't taken; send a still")
            }
            b"ICCP" | b"ALPH" => {
                ensure!(canvas.is_some(), bad());
                body.extend_from_slice(whole);
            }
            b"VP8 " => {
                ensure!(image.is_none() && len >= 10, bad());
                ensure!(data[3..6] == [0x9d, 0x01, 0x2a], bad());
                let w = u16::from_le_bytes([data[6], data[7]]) as u32 & 0x3fff;
                let h = u16::from_le_bytes([data[8], data[9]]) as u32 & 0x3fff;
                image = Some((w, h));
                body.extend_from_slice(whole);
            }
            b"VP8L" => {
                ensure!(image.is_none() && len >= 5 && data[0] == 0x2f, bad());
                let bits = le32(&data[1..]);
                image = Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1));
                body.extend_from_slice(whole);
            }
            // EXIF, XMP and anything unknown go.
            _ => {}
        }
    }
    let image = image.ok_or_else(|| anyhow::anyhow!("invalid: the WebP has no image"))?;
    if let Some(at) = vp8x_at {
        // Say there is no EXIF or XMP any more.
        body[at + 8] &= !0x0c;
    }
    let mut out = Vec::with_capacity(body.len() + 12);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Ok((out, canvas.unwrap_or(image)))
}

/// Tiny test pictures, for this crate's tests and others'.
pub mod samples {
    use super::crc32;

    fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ty);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&[ty, data]).to_be_bytes());
    }

    /// A `w`×`h` grey PNG (the pixel data needn't decode for the checks
    /// here), with a text chunk saying `text` when it isn't empty.
    pub fn png(w: u32, h: u32, text: &str) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        if !text.is_empty() {
            chunk(&mut out, b"tEXt", format!("Comment\0{text}").as_bytes());
        }
        // A stored zlib block of one zero row, enough for these checks.
        chunk(
            &mut out,
            b"IDAT",
            &[
                0x78, 0x01, 0x01, 0x02, 0x00, 0xfd, 0xff, 0x00, 0x80, 0x00, 0x81, 0x00, 0x81,
            ],
        );
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A JPEG skeleton of `w`×`h` with an EXIF block saying `exif`.
    pub fn jpeg(w: u16, h: u16, exif: &str) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        let mut seg = |m: u8, data: &[u8]| {
            out.extend_from_slice(&[0xff, m]);
            out.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(data);
        };
        seg(0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        if !exif.is_empty() {
            seg(0xe1, format!("Exif\0\0{exif}").as_bytes());
        }
        seg(0xdb, &[0u8; 65]);
        let mut sof = vec![8];
        sof.extend_from_slice(&h.to_be_bytes());
        sof.extend_from_slice(&w.to_be_bytes());
        sof.extend_from_slice(&[1, 1, 0x11, 0]);
        seg(0xc0, &sof);
        seg(0xc4, &[0u8; 20]);
        seg(0xda, &[1, 1, 0, 0, 0x3f, 0]);
        out.extend_from_slice(&[0x12, 0x34, 0xff, 0x00, 0x56]);
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    /// A two-frame GIF of `w`×`h` with a comment.
    pub fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        out.extend_from_slice(&[0x21, 0xfe, 5, b'h', b'e', b'l', b'l', b'o', 0]);
        for _ in 0..2 {
            out.extend_from_slice(&[0x21, 0xf9, 4, 0, 0, 0, 0, 0]);
            out.push(0x2c);
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&w.to_le_bytes());
            out.extend_from_slice(&h.to_le_bytes());
            out.extend_from_slice(&[0, 2, 2, 0x44, 0x01, 0]);
        }
        out.push(0x3b);
        out
    }

    /// A lossless WebP of `w`×`h`, with an EXIF chunk when `exif`.
    pub fn webp(w: u32, h: u32, exif: bool) -> Vec<u8> {
        let mut body = Vec::new();
        let mut chunk = |ty: &[u8; 4], data: &[u8]| {
            body.extend_from_slice(ty);
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        };
        if exif {
            let (cw, ch) = (w - 1, h - 1);
            chunk(
                b"VP8X",
                &[
                    0x08,
                    0,
                    0,
                    0,
                    cw as u8,
                    (cw >> 8) as u8,
                    (cw >> 16) as u8,
                    ch as u8,
                    (ch >> 8) as u8,
                    (ch >> 16) as u8,
                ],
            );
        }
        let bits = (w - 1) | (h - 1) << 14;
        let mut l = vec![0x2f];
        l.extend_from_slice(&bits.to_le_bytes());
        l.extend_from_slice(&[0, 0, 0]);
        chunk(b"VP8L", &l);
        if exif {
            chunk(b"EXIF", b"MM\0*camera serial 12345");
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::samples;
    use super::*;

    fn contains(h: &[u8], n: &[u8]) -> bool {
        h.windows(n.len()).any(|w| w == n)
    }

    #[test]
    fn each_type_is_cleaned_and_cleaning_is_idempotent() {
        for (input, mime, dims, secret) in [
            (
                samples::png(64, 48, "shot on a phone"),
                "image/png",
                (64, 48),
                &b"shot on"[..],
            ),
            (
                samples::jpeg(300, 200, "GPS 35.6N"),
                "image/jpeg",
                (300, 200),
                b"GPS",
            ),
            (samples::gif(16, 16), "image/gif", (16, 16), b"hello"),
            (
                samples::webp(40, 30, true),
                "image/webp",
                (40, 30),
                b"serial",
            ),
        ] {
            assert!(contains(&input, secret));
            let p = clean(&input).unwrap();
            assert_eq!(p.mime, mime);
            assert_eq!((p.width, p.height), dims);
            assert!(!contains(&p.bytes, secret), "{mime} kept its metadata");
            assert_eq!(clean(&p.bytes).unwrap(), p, "{mime} isn't idempotent");
            assert_eq!(p.hash().len(), 64);
            assert!(valid_hash(&p.hash()));
        }
        // A GIF keeps its first frame only.
        let g = clean(&samples::gif(16, 16)).unwrap();
        assert_eq!(g.bytes.iter().filter(|b| **b == 0x2c).count(), 1);
        // The WebP no longer says it has EXIF.
        let w = clean(&samples::webp(40, 30, true)).unwrap();
        assert_eq!(w.bytes[20] & 0x08, 0);
    }

    #[test]
    fn refuses_what_isnt_a_plain_picture() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
        assert!(clean(svg).unwrap_err().to_string().contains("not SVG"));
        assert!(clean(b"%PDF-1.7").is_err());
        assert!(clean(b"").is_err());
        // Too many pixels.
        let e = clean(&samples::png(2000, 10, "")).unwrap_err().to_string();
        assert!(e.starts_with("too large"), "{e}");
        assert!(clean(&samples::png(0, 10, "")).is_err());
        // Too many bytes.
        let mut big = samples::png(10, 10, "");
        big.resize(MAX_BYTES + 1, 0);
        assert!(clean(&big).unwrap_err().to_string().starts_with("too big"));
        // A polyglot: a zip or a web page after the image's end.
        let mut poly = samples::png(10, 10, "");
        poly.extend_from_slice(b"PK\x03\x04 and more");
        assert!(clean(&poly).unwrap_err().to_string().contains("two things"));
        let mut poly = samples::jpeg(10, 10, "");
        poly.extend_from_slice(b"<html><script>x</script>");
        assert!(clean(&poly).is_err());
        // Zero padding after the end is fine (and dropped).
        let mut padded = samples::jpeg(10, 10, "");
        padded.extend_from_slice(&[0; 32]);
        assert_eq!(
            clean(&padded).unwrap(),
            clean(&samples::jpeg(10, 10, "")).unwrap()
        );
        // Markup inside the image data itself.
        let mut j = samples::jpeg(10, 10, "");
        let at = j.len() - 2;
        j.splice(at..at, b"<script>".iter().copied());
        assert!(clean(&j).unwrap_err().to_string().contains("web page"));
        // A damaged PNG (bad checksum).
        let mut p = samples::png(10, 10, "");
        p[30] ^= 1;
        assert!(clean(&p).is_err());
        // An animated WebP.
        let mut a = samples::webp(10, 10, true);
        a[20] |= 0x02;
        assert!(clean(&a).unwrap_err().to_string().contains("animated"));
    }
}
