// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A small, strict ZIP reader for exports people upload.
//!
//! Nothing is ever written to disk: entries are read into memory one at a
//! time, by name. The archive is refused as a whole when any entry's name
//! could climb out of a folder (`..`, an absolute path, a drive letter, a
//! backslash, a NUL), when it is encrypted, ZIP64, or packed with anything
//! but stored or deflate, when an entry or the whole is bigger than the
//! limits, or when an entry is packed suspiciously tightly (a ZIP bomb).
//! Inflating stops at the size the directory declared, and the CRC must
//! match.

use anyhow::{bail, ensure, Context, Result};
use std::io::{Read, Seek, SeekFrom};

/// Limits on one archive.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes one entry may unpack to.
    pub entry: u64,
    /// Bytes all entries together may unpack to.
    pub total: u64,
    /// Entries in the archive.
    pub entries: usize,
    /// Unpacked bytes per packed byte, for entries over 1 MiB.
    pub ratio: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            entry: 64 << 20,
            total: 1 << 30,
            entries: 100_000,
            ratio: 200,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    packed: u64,
    pub size: u64,
    local: u64,
}

pub struct Archive<R> {
    r: R,
    pub entries: Vec<Entry>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// Whether an entry name stays inside the folder it's unpacked to.
pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.bytes().any(|b| b < 0x20)
        && !(name.len() >= 2 && name.as_bytes()[1] == b':')
        && name.split('/').all(|p| p != ".." && p != ".")
}

impl<R: Read + Seek> Archive<R> {
    /// Reads and checks the central directory.
    pub fn open(mut r: R, lim: Limits) -> Result<Archive<R>> {
        let len = r.seek(SeekFrom::End(0))?;
        ensure!(len >= 22, "invalid: that isn't a ZIP file");
        let tail = len.min(22 + 65_535);
        r.seek(SeekFrom::Start(len - tail))?;
        let mut buf = vec![0; tail as usize];
        r.read_exact(&mut buf)?;
        let eocd = (0..=buf.len() - 22)
            .rev()
            .find(|&i| buf[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
            .context("invalid: that isn't a ZIP file")?;
        let e = &buf[eocd..];
        let count = u16_at(e, 10) as usize;
        let cd_size = u32_at(e, 12) as u64;
        let cd_off = u32_at(e, 16) as u64;
        ensure!(
            count != 0xFFFF && cd_size != 0xFFFF_FFFF && cd_off != 0xFFFF_FFFF,
            "invalid: ZIP64 archives aren't supported; split the export"
        );
        ensure!(
            count <= lim.entries,
            "invalid: the ZIP has too many entries ({count})"
        );
        ensure!(
            cd_off + cd_size <= len && cd_size <= 64 << 20,
            "invalid: the ZIP's directory is damaged"
        );
        r.seek(SeekFrom::Start(cd_off))?;
        let mut cd = vec![0; cd_size as usize];
        r.read_exact(&mut cd)?;
        let mut entries = Vec::with_capacity(count);
        let mut i = 0;
        let mut total = 0u64;
        for _ in 0..count {
            ensure!(
                i + 46 <= cd.len() && u32_at(&cd, i) == 0x0201_4b50,
                "invalid: the ZIP's directory is damaged"
            );
            let flags = u16_at(&cd, i + 8);
            let method = u16_at(&cd, i + 10);
            let crc = u32_at(&cd, i + 16);
            let packed = u32_at(&cd, i + 20) as u64;
            let size = u32_at(&cd, i + 24) as u64;
            let nlen = u16_at(&cd, i + 28) as usize;
            let xlen = u16_at(&cd, i + 30) as usize;
            let clen = u16_at(&cd, i + 32) as usize;
            let local = u32_at(&cd, i + 42) as u64;
            ensure!(
                i + 46 + nlen <= cd.len(),
                "invalid: the ZIP's directory is damaged"
            );
            let name = String::from_utf8_lossy(&cd[i + 46..i + 46 + nlen]).to_string();
            i += 46 + nlen + xlen + clen;
            if !safe_name(&name) {
                bail!("unsafe: the ZIP has an entry that points outside its folder ({name:?}); nothing was imported");
            }
            ensure!(
                flags & 1 == 0,
                "invalid: encrypted ZIP entries aren't supported"
            );
            ensure!(
                packed != 0xFFFF_FFFF && size != 0xFFFF_FFFF && local != 0xFFFF_FFFF,
                "invalid: ZIP64 archives aren't supported; split the export"
            );
            if name.ends_with('/') {
                continue;
            }
            ensure!(
                method == 0 || method == 8,
                "invalid: {name} is packed in a way we don't read (only stored and deflate)"
            );
            ensure!(
                size <= lim.entry,
                "too big: {name} unpacks to {size} bytes; the most one entry may be is {}",
                lim.entry
            );
            ensure!(
                size <= 1 << 20 || size <= packed.max(1) * lim.ratio,
                "unsafe: {name} is packed too tightly to be a real export (a ZIP bomb?); nothing was imported"
            );
            total += size;
            ensure!(
                total <= lim.total,
                "too big: the ZIP unpacks to more than {} bytes",
                lim.total
            );
            ensure!(local + 30 + packed <= len, "invalid: the ZIP is cut short");
            entries.push(Entry {
                name,
                method,
                crc,
                packed,
                size,
                local,
            });
        }
        Ok(Archive { r, entries })
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// An entry's bytes, checked.
    pub fn read(&mut self, e: &Entry) -> Result<Vec<u8>> {
        self.r.seek(SeekFrom::Start(e.local))?;
        let mut h = [0u8; 30];
        self.r.read_exact(&mut h)?;
        ensure!(
            u32_at(&h, 0) == 0x0403_4b50,
            "invalid: the ZIP is damaged at {}",
            e.name
        );
        let skip = u16_at(&h, 26) as i64 + u16_at(&h, 28) as i64;
        self.r.seek(SeekFrom::Current(skip))?;
        let mut packed = vec![0; e.packed as usize];
        self.r.read_exact(&mut packed)?;
        let out = match e.method {
            0 => packed,
            _ => miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, e.size as usize)
                .map_err(|_| {
                    anyhow::anyhow!("invalid: {} is damaged or bigger than it says", e.name)
                })?,
        };
        ensure!(
            out.len() as u64 == e.size,
            "invalid: {} isn't the size the ZIP says",
            e.name
        );
        ensure!(
            crc32fast::hash(&out) == e.crc,
            "invalid: {} is damaged (CRC)",
            e.name
        );
        Ok(out)
    }
}

/// Writes a ZIP of `(name, bytes)`, deflated, for tests and tools. Names
/// are written as given (so tests can make unsafe ones).
pub fn write(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![];
    let mut cd = vec![];
    for (name, data) in entries {
        let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
        let crc = crc32fast::hash(data);
        let off = out.len() as u32;
        let head = |sig: u32, central: bool| {
            let mut h = vec![];
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes());
            }
            h.extend(20u16.to_le_bytes());
            h.extend(0u16.to_le_bytes());
            h.extend(8u16.to_le_bytes());
            h.extend(0u32.to_le_bytes());
            h.extend(crc.to_le_bytes());
            h.extend((packed.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            if central {
                h.extend([0u8; 6]);
                h.extend(0u32.to_le_bytes());
                h.extend(off.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(head(0x0403_4b50, false));
        out.extend(&packed);
        cd.extend(head(0x0201_4b50, true));
    }
    let cd_off = out.len() as u32;
    out.extend(&cd);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((cd.len() as u32).to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_what_it_writes() {
        let z = write(&[("a/b.json", &b"[1,2,3]"[..]), ("c.txt", &b"hello"[..])]);
        let mut a = Archive::open(Cursor::new(z), Limits::default()).unwrap();
        assert_eq!(a.entries.len(), 2);
        let e = a.find("a/b.json").unwrap().clone();
        assert_eq!(a.read(&e).unwrap(), b"[1,2,3]");
    }

    #[test]
    fn refuses_traversal_and_bombs() {
        for bad in ["../evil.json", "/etc/passwd", "a/../../b", "C:/x", "a\\b"] {
            let z = write(&[("ok.json", &b"{}"[..]), (bad, &b"x"[..])]);
            let e = Archive::open(Cursor::new(z), Limits::default())
                .err()
                .unwrap();
            assert!(e.to_string().starts_with("unsafe"), "{bad}: {e}");
        }
        let zeros = vec![0u8; 4 << 20];
        let z = write(&[("big.json", &zeros[..])]);
        let e = Archive::open(Cursor::new(z.clone()), Limits::default())
            .err()
            .unwrap();
        assert!(e.to_string().contains("bomb"), "{e}");
        let small = Limits {
            entry: 1000,
            ..Limits::default()
        };
        let e = Archive::open(Cursor::new(write(&[("x", &[7u8; 2000][..])])), small)
            .err()
            .unwrap();
        assert!(e.to_string().starts_with("too big"), "{e}");
        assert!(Archive::open(Cursor::new(b"not a zip at all, sorry".to_vec()), small).is_err());
    }

    #[test]
    fn a_lying_size_is_caught() {
        let mut z = write(&[("x.txt", &b"hello world"[..])]);
        // Claim 5 bytes in the central directory: inflating stops there.
        let cd = z.len() - 22 - (46 + 5);
        z[cd + 24..cd + 28].copy_from_slice(&5u32.to_le_bytes());
        let mut a = Archive::open(Cursor::new(z), Limits::default()).unwrap();
        let e = a.entries[0].clone();
        assert!(a.read(&e).is_err());
    }
}
