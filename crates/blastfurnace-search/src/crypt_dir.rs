// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! An encrypted tantivy [`Directory`] (format "BIX1").
//!
//! Every index file is stored as `"BIX1" || salt[16] || blocks`. The file key is
//! HKDF-SHA256(index key, salt, "blastfurnace-index-file-v1"). Plaintext is cut into
//! 16 KiB blocks, each sealed with AES-256-GCM: nonce = 4 zero bytes || block
//! number (u64 BE), aad = file name || final-flag. The final flag sits on the last
//! block only, so a file cut short at a block boundary does not open, and the
//! name in the aad stops one file being swapped for another.
//!
//! Storage, locks and change watching are delegated to an inner [`MmapDirectory`]
//! that only ever sees ciphertext. Small files are decrypted once and served as
//! slices; big ones (postings, doc store) are decrypted a block at a time with a
//! small cache, so a large archive does not need its whole index in memory.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    AntiCallToken, Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, OwnedBytes,
    TerminatingWrite, WatchCallback, WatchHandle, WritePtr,
};
use tantivy::HasLen;

const MAGIC: &[u8; 4] = b"BIX1";
const SALT: usize = 16;
const HEADER: usize = MAGIC.len() + SALT;
const BLOCK: usize = 16 * 1024;
const TAG: usize = 16;
/// Files up to this size are decrypted whole, once.
const WHOLE_FILE: usize = 4 * 1024 * 1024;
/// Decrypted blocks kept per big file.
const CACHE_BLOCKS: usize = 64;

fn bad(msg: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("encrypted index: {msg}"),
    )
}

fn file_cipher(key: &[u8; 32], salt: &[u8]) -> Aes256Gcm {
    let mut k = [0u8; 32];
    Hkdf::<Sha256>::new(Some(salt), key)
        .expand(b"blastfurnace-index-file-v1", &mut k)
        .expect("32 bytes is a valid HKDF length");
    Aes256Gcm::new(&k.into())
}

fn nonce(i: u64) -> Nonce<aes_gcm::aead::consts::U12> {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&i.to_be_bytes());
    n.into()
}

fn aad(name: &[u8], last: bool) -> Vec<u8> {
    let mut a = Vec::with_capacity(name.len() + 1);
    a.extend_from_slice(name);
    a.push(last as u8);
    a
}

fn name_of(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

/// Seal `data` whole (for atomic writes and small helpers).
pub fn seal(key: &[u8; 32], path: &Path, data: &[u8]) -> Vec<u8> {
    let mut w = BlockWriter::new(key, path, Vec::new());
    w.write_all(data).expect("writing to a Vec");
    w.finish().expect("writing to a Vec")
}

/// Open data sealed by [`seal`] or written through the directory.
pub fn open(key: &[u8; 32], path: &Path, data: &[u8]) -> io::Result<Vec<u8>> {
    let f = Sealed::parse(key, path, data)?;
    f.decrypt_blocks(data, 0, f.blocks)
}

struct Sealed {
    cipher: Aes256Gcm,
    name: Vec<u8>,
    blocks: u64,
    plain_len: usize,
}

impl Sealed {
    fn parse(key: &[u8; 32], path: &Path, data: &[u8]) -> io::Result<Self> {
        if data.len() < HEADER + TAG || &data[..4] != MAGIC {
            return Err(bad("not an encrypted index file"));
        }
        let body = data.len() - HEADER;
        let blocks = body.div_ceil(BLOCK + TAG) as u64;
        Ok(Self {
            cipher: file_cipher(key, &data[4..HEADER]),
            name: name_of(path),
            blocks,
            plain_len: body - blocks as usize * TAG,
        })
    }

    fn decrypt_block(&self, data: &[u8], i: u64) -> io::Result<Vec<u8>> {
        let start = HEADER + i as usize * (BLOCK + TAG);
        let end = (start + BLOCK + TAG).min(data.len());
        let last = i + 1 == self.blocks;
        self.cipher
            .decrypt(
                &nonce(i),
                Payload {
                    msg: &data[start..end],
                    aad: &aad(&self.name, last),
                },
            )
            .map_err(|_| bad("a block failed to decrypt (wrong key or damaged file)"))
    }

    fn decrypt_blocks(&self, data: &[u8], from: u64, to: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(((to - from) as usize) * BLOCK);
        for i in from..to {
            out.extend_from_slice(&self.decrypt_block(data, i)?);
        }
        Ok(out)
    }
}

/// Encrypts as it goes; the last block is written on [`BlockWriter::finish`].
struct BlockWriter<W: Write> {
    inner: W,
    cipher: Aes256Gcm,
    name: Vec<u8>,
    buf: Vec<u8>,
    next: u64,
    header: Option<[u8; HEADER]>,
}

impl<W: Write> BlockWriter<W> {
    fn new(key: &[u8; 32], path: &Path, inner: W) -> Self {
        let mut header = [0u8; HEADER];
        header[..4].copy_from_slice(MAGIC);
        rand::thread_rng().fill_bytes(&mut header[4..]);
        Self {
            inner,
            cipher: file_cipher(key, &header[4..]),
            name: name_of(path),
            buf: Vec::with_capacity(BLOCK * 2),
            next: 0,
            header: Some(header),
        }
    }

    fn emit(&mut self, upto: usize, last: bool) -> io::Result<()> {
        if let Some(h) = self.header.take() {
            self.inner.write_all(&h)?;
        }
        let ct = self
            .cipher
            .encrypt(
                &nonce(self.next),
                Payload {
                    msg: &self.buf[..upto],
                    aad: &aad(&self.name, last),
                },
            )
            .map_err(|_| bad("encryption failed"))?;
        self.inner.write_all(&ct)?;
        self.buf.drain(..upto);
        self.next += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        self.emit(self.buf.len(), true)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for BlockWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        // Keep at least one byte back: a full block is only written once we know
        // it is not the last one.
        while self.buf.len() > BLOCK {
            self.emit(BLOCK, false)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Partial blocks stay buffered until terminate.
        Ok(())
    }
}

/// The writer handed to tantivy: wraps the inner directory's writer.
struct EncWrite {
    w: Option<BlockWriter<WritePtr>>,
}

impl Write for EncWrite {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.w
            .as_mut()
            .ok_or_else(|| bad("write after terminate"))?
            .write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TerminatingWrite for EncWrite {
    fn terminate_ref(&mut self, _: AntiCallToken) -> io::Result<()> {
        match self.w.take() {
            Some(w) => w.finish()?.terminate(),
            None => Ok(()),
        }
    }
}

struct EncFile {
    raw: OwnedBytes,
    f: Sealed,
    whole: OnceLock<OwnedBytes>,
    cache: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
}

impl std::fmt::Debug for EncFile {
    fn fmt(&self, fm: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(fm, "EncFile({} bytes)", self.f.plain_len)
    }
}

impl HasLen for EncFile {
    fn len(&self) -> usize {
        self.f.plain_len
    }
}

impl EncFile {
    fn block(&self, i: u64) -> io::Result<Arc<Vec<u8>>> {
        if let Some(b) = self.cache.lock().unwrap().get(&i) {
            return Ok(b.clone());
        }
        let b = Arc::new(self.f.decrypt_block(self.raw.as_slice(), i)?);
        let mut c = self.cache.lock().unwrap();
        if c.len() >= CACHE_BLOCKS {
            c.clear();
        }
        c.insert(i, b.clone());
        Ok(b)
    }
}

impl FileHandle for EncFile {
    fn read_bytes(&self, range: Range<usize>) -> io::Result<OwnedBytes> {
        if range.end > self.f.plain_len || range.start > range.end {
            return Err(bad("read past the end of a file"));
        }
        if range.is_empty() {
            return Ok(OwnedBytes::empty());
        }
        if self.f.plain_len <= WHOLE_FILE {
            if self.whole.get().is_none() {
                let all = self
                    .f
                    .decrypt_blocks(self.raw.as_slice(), 0, self.f.blocks)?;
                let _ = self.whole.set(OwnedBytes::new(all));
            }
            return Ok(self.whole.get().expect("set above").slice(range));
        }
        let first = (range.start / BLOCK) as u64;
        let last = ((range.end - 1) / BLOCK) as u64;
        if first == last {
            let b = self.block(first)?;
            let off = first as usize * BLOCK;
            return Ok(OwnedBytes::new(
                b[range.start - off..range.end - off].to_vec(),
            ));
        }
        let mut out = Vec::with_capacity(range.len());
        for i in first..=last {
            let b = self.block(i)?;
            let off = i as usize * BLOCK;
            let s = range.start.max(off) - off;
            let e = range.end.min(off + b.len()) - off;
            out.extend_from_slice(&b[s..e]);
        }
        Ok(OwnedBytes::new(out))
    }
}

#[derive(Clone)]
pub struct EncryptedDirectory {
    inner: MmapDirectory,
    key: Arc<[u8; 32]>,
}

impl std::fmt::Debug for EncryptedDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EncryptedDirectory({:?})", self.inner)
    }
}

impl EncryptedDirectory {
    pub fn open(dir: &Path, key: &[u8; 32]) -> tantivy::Result<Self> {
        Ok(Self {
            inner: MmapDirectory::open(dir)?,
            key: Arc::new(*key),
        })
    }
}

impl Directory for EncryptedDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        let raw = self.inner.get_file_handle(path)?;
        let raw = raw
            .read_bytes(0..raw.len())
            .map_err(|e| OpenReadError::wrap_io_error(e, path.to_owned()))?;
        let f = Sealed::parse(&self.key, path, raw.as_slice())
            .map_err(|e| OpenReadError::wrap_io_error(e, path.to_owned()))?;
        Ok(Arc::new(EncFile {
            raw,
            f,
            whole: OnceLock::new(),
            cache: Default::default(),
        }))
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        self.inner.delete(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.inner.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        let inner = self.inner.open_write(path)?;
        let w = EncWrite {
            w: Some(BlockWriter::new(&self.key, path, inner)),
        };
        Ok(io::BufWriter::with_capacity(BLOCK, Box::new(w)))
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        let data = self.inner.atomic_read(path)?;
        open(&self.key, path, &data).map_err(|e| OpenReadError::wrap_io_error(e, path.to_owned()))
    }

    fn atomic_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.inner.atomic_write(path, &seal(&self.key, path, data))
    }

    fn sync_directory(&self) -> io::Result<()> {
        self.inner.sync_directory()
    }

    fn acquire_lock(&self, lock: &Lock) -> Result<DirectoryLock, LockError> {
        self.inner.acquire_lock(lock)
    }

    fn watch(&self, cb: WatchCallback) -> tantivy::Result<WatchHandle> {
        self.inner.watch(cb)
    }
}

#[cfg(test)]
mod tests {
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("blastfurnace-cd-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    use super::*;

    #[test]
    fn seal_roundtrip_and_tamper() {
        let k = [3u8; 32];
        let p = Path::new("a.idx");
        for n in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK, 3 * BLOCK + 7] {
            let data: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            let s = seal(&k, p, &data);
            assert_eq!(open(&k, p, &s).unwrap(), data, "len {n}");
            assert!(open(&[4u8; 32], p, &s).is_err());
            assert!(open(&k, Path::new("b.idx"), &s).is_err());
            if n > BLOCK {
                // Drop the last block: the new last block has no final flag.
                let cut = HEADER + (n.div_ceil(BLOCK) - 1) * (BLOCK + TAG);
                assert!(open(&k, p, &s[..cut]).is_err(), "truncated len {n}");
            }
        }
    }

    #[test]
    fn ranged_reads_of_big_files() {
        let k = [5u8; 32];
        let dir = TempDir::new();
        let d = EncryptedDirectory::open(dir.path(), &k).unwrap();
        let p = Path::new("big.bin");
        let data: Vec<u8> = (0..WHOLE_FILE + 5 * BLOCK + 11)
            .map(|i| (i * 7 % 256) as u8)
            .collect();
        let mut w = d.open_write(p).unwrap();
        for c in data.chunks(1000) {
            w.write_all(c).unwrap();
        }
        w.terminate().unwrap();
        let raw = std::fs::read(dir.path().join(p)).unwrap();
        assert!(!raw.windows(64).any(|x| x == &data[1000..1064]));
        let h = d.get_file_handle(p).unwrap();
        assert_eq!(h.len(), data.len());
        for r in [
            0..1,
            BLOCK - 3..BLOCK + 3,
            5..3 * BLOCK + 9,
            data.len() - 20..data.len(),
        ] {
            assert_eq!(h.read_bytes(r.clone()).unwrap().as_slice(), &data[r]);
        }
        d.atomic_write(Path::new("meta.json"), b"{}").unwrap();
        assert_eq!(d.atomic_read(Path::new("meta.json")).unwrap(), b"{}");
    }
}
