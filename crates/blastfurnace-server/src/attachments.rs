// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! File attachments (feature `files.attachments`): files on posts,
//! comments and Library items.
//!
//! A file comes in pieces, each under the server's upload limit, the whole
//! under `upload_limit_mb` (`/v1/files/uploads`, like the Smelter's). Each
//! piece is encrypted as it lands. Finishing checks the SHA-256 the sender
//! gives, then re-encrypts the file into a content-addressed blob under
//! `<data>/attachments/blobs` (owner-only): AES-256-GCM in 64 KiB chunks
//! with a random key per blob, wrapped by the server's file key, which
//! lives in the encrypted database. The blob's name is an HMAC of its
//! hash, so the same file twice is kept once and the disk says nothing
//! about what's in it.
//!
//! A file is attached by a signed `attach` event naming its id, name,
//! type, size and hash; this module checks such events against what was
//! uploaded. A person may read a file that is on a post or comment of a
//! space they belong to, on a Library document they may read, or that they
//! uploaded and haven't attached yet. Deleting the post or comment
//! redacts the attach events, which ends access; a file nothing holds any
//! more is deleted, blob and all. Files are always sent as downloads, with
//! `nosniff` and a sandbox, so nothing uploaded runs from the server's
//! address.

use crate::{auth, blocking, db, library, ApiError, ApiResult, Shared};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::files::{active_type, mime_ok, sanitize_name};
use blastfurnace_proto::{b64, new_id, now_ms, unb64, FileRef, Op, Signed};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_att_uploads(
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    size INTEGER NOT NULL,
    pieces INTEGER NOT NULL,
    disk INTEGER NOT NULL,
    key TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_att_blobs(
    name TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    key TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_att_files(
    id TEXT PRIMARY KEY,
    blob TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size INTEGER NOT NULL,
    mime TEXT NOT NULL,
    name TEXT NOT NULL,
    width INTEGER,
    height INTEGER,
    uploader TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    -- 1 once a Library document held it
    held INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS srv_att_files_blob ON srv_att_files(blob);
CREATE TABLE IF NOT EXISTS srv_att_library(
    file TEXT NOT NULL,
    path TEXT NOT NULL,
    added_by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY(file, path)
);
CREATE INDEX IF NOT EXISTS srv_att_events_file
    ON events(json_extract(json, '$.event.op.file.id')) WHERE kind = 'attach';
"#;

/// Plaintext bytes per encrypted chunk of a blob.
const CHUNK: usize = 64 * 1024;
/// AES-GCM tag.
const TAG: usize = 16;
const MAGIC: &[u8; 4] = b"BFA1";
/// Incomplete uploads, and files never attached, go after a day.
pub const TTL: i64 = 24 * 3_600_000;
/// Uploads one person may have open at once.
const MAX_UPLOADS: i64 = 20;
/// The most of a file a text extract reads.
const MAX_TEXT: usize = 256 * 1024;

// MARK: keys and encryption

fn master(s: &Store) -> Result<[u8; 32]> {
    let k = match s.meta_get("files_key")? {
        Some(k) => unb64(&k)?,
        None => {
            let k = blastfurnace_proto::random_key();
            s.meta_set("files_key", &b64(&k[..]))?;
            k.to_vec()
        }
    };
    ensure!(k.len() == 32, "the file key is damaged");
    let mut out = [0u8; 32];
    out.copy_from_slice(&k);
    Ok(out)
}

fn cipher(k: &[u8]) -> Result<Aes256Gcm> {
    Aes256Gcm::new_from_slice(k).map_err(|_| anyhow!("bad key"))
}

/// A fresh key, wrapped by the server's file key for `what` (a blob or
/// upload name): nonce ‖ ciphertext, base64.
fn wrap(s: &Store, what: &str, key: &[u8; 32]) -> Result<String> {
    let n = blastfurnace_proto::random_key();
    let ct = cipher(&master(s)?)?
        .encrypt(
            Nonce::from_slice(&n[..12]),
            Payload {
                msg: key,
                aad: format!("blastfurnace-file-key-v1:{what}").as_bytes(),
            },
        )
        .map_err(|_| anyhow!("can't wrap a key"))?;
    let mut v = n[..12].to_vec();
    v.extend(ct);
    Ok(b64(&v))
}

fn unwrap(s: &Store, what: &str, wrapped: &str) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    let v = unb64(wrapped)?;
    ensure!(v.len() > 12, "a file key is damaged");
    let k = cipher(&master(s)?)?
        .decrypt(
            Nonce::from_slice(&v[..12]),
            Payload {
                msg: &v[12..],
                aad: format!("blastfurnace-file-key-v1:{what}").as_bytes(),
            },
        )
        .map_err(|_| anyhow!("a file key doesn't open"))?;
    Ok(zeroize::Zeroizing::new(k))
}

fn nonce(i: u64, tag: u8) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(&i.to_be_bytes());
    n[11] = tag;
    n
}

/// The blob's name: an HMAC of the content's hash, so equal files share
/// a blob and the name says nothing to someone with only the disk.
fn blob_name(s: &Store, sha: &str) -> Result<String> {
    let mut m =
        <Hmac<Sha256> as Mac>::new_from_slice(&master(s)?).map_err(|_| anyhow!("bad key"))?;
    m.update(b"blastfurnace-file-blob-v1:");
    m.update(sha.as_bytes());
    Ok(hex::encode(m.finalize().into_bytes()))
}

// MARK: places

fn dir(srv: &crate::Server) -> PathBuf {
    match &srv.config.data_dir {
        Some(d) => d.join("attachments"),
        None => std::env::temp_dir().join(format!(
            "blastfurnace-attachments-{}",
            &srv.bot.key.public().id()[..12.min(srv.bot.key.public().id().len())]
        )),
    }
}

fn make_dir(p: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn safe(id: &str, prefix: &str) -> bool {
    id.starts_with(prefix)
        && id.len() < 80
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn upload_path(srv: &crate::Server, id: &str) -> Result<PathBuf> {
    ensure!(safe(id, "fu_"), "not found: no such upload");
    Ok(dir(srv).join("uploads").join(id))
}

/// Where a blob is kept. The full path, for tests that look at the disk.
pub fn blob_path(srv: &crate::Server, name: &str) -> Result<PathBuf> {
    ensure!(
        name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()),
        "bad blob"
    );
    Ok(dir(srv).join("blobs").join(name))
}

fn new_file(path: &std::path::Path) -> Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.open(path)?)
}

// MARK: uploads

fn upload_row(s: &Store, id: &str) -> Result<(String, u64, u64, u64, String, i64)> {
    s.conn()
        .query_row(
            "SELECT account, size, pieces, disk, key, created_at FROM srv_att_uploads WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u64,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .context("not found: no such upload")
}

/// Encrypts one piece as a record: length ‖ ciphertext.
fn seal_piece(key: &[u8], id: &str, index: u64, bytes: &[u8]) -> Result<Vec<u8>> {
    let ct = cipher(key)?
        .encrypt(
            Nonce::from_slice(&nonce(index, 2)),
            Payload {
                msg: bytes,
                aad: id.as_bytes(),
            },
        )
        .map_err(|_| anyhow!("can't encrypt"))?;
    let mut rec = (ct.len() as u32).to_be_bytes().to_vec();
    rec.extend(ct);
    Ok(rec)
}

/// Bytes per sealed record of an upload. A request's body is cut into
/// records of this size as it arrives, so no upload is ever held whole in
/// memory, however big the request.
const RECORD: usize = 1024 * 1024;

/// Video types served inline (so a player can stream them); everything
/// else is a download.
pub const INLINE_VIDEO: &[&str] = &["video/mp4", "video/quicktime", "video/webm"];

/// The most an upload may grow to: the larger of the upload limit and
/// the video limit (which file it is is known only when it finishes).
fn total_limit(s: &Store) -> u64 {
    crate::admin::file_limit_bytes(s).max(crate::admin::video_limit_bytes(s))
}

/// An open upload as it stands.
struct UpState {
    size: u64,
    pieces: u64,
    disk: u64,
    key: zeroize::Zeroizing<Vec<u8>>,
    limit: u64,
}

/// Uploaded by one account and not attached to anything yet, at most.
const MAX_WAITING: i64 = 2 * 1024 * 1024 * 1024;
/// No new uploads with less free than this: a full disk stops the database.
const MIN_FREE: u64 = 1024 * 1024 * 1024;

/// Free space where `dir` is.
fn room(dir: &std::path::Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: a valid C string, and a struct the call fills in.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            (libc::statvfs(p.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Starts an upload with nothing in it yet; answers its id.
fn upload_open(srv: &Shared, account: &str) -> Result<String> {
    let id = new_id("fu");
    let path = upload_path(srv, &id)?;
    let key = blastfurnace_proto::random_key();
    let wrapped = srv.with_store(|s| {
        let n: i64 = s.conn().query_row(
            "SELECT count(*) FROM srv_att_uploads WHERE account = ?1",
            [account],
            |r| r.get(0),
        )?;
        ensure!(
            n < MAX_UPLOADS,
            "slow down: you have {n} uploads open; finish or cancel one"
        );
        crate::quotas::check_storage(s, account, 0)?;
        let waiting: i64 = s.conn().query_row(
            "SELECT coalesce((SELECT sum(size) FROM srv_att_uploads WHERE account = ?1), 0)
                  + coalesce((SELECT sum(f.size) FROM srv_att_files f WHERE f.uploader = ?1 AND f.held = 0
                      AND f.created_at > ?2
                      AND NOT EXISTS (SELECT 1 FROM events e WHERE e.kind = 'attach'
                          AND json_extract(e.json, '$.event.op.file.id') = f.id)
                      AND NOT EXISTS (SELECT 1 FROM doc_versions v WHERE v.file = f.id)), 0)",
            params![account, now_ms() - TTL],
            |r| r.get(0),
        )?;
        ensure!(
            waiting < MAX_WAITING,
            "slow down: you have over 2 GB of files uploaded but not attached to anything; attach them, or wait a day"
        );
        wrap(s, &id, &key)
    })?;
    make_dir(&dir(srv).join("uploads"))?;
    ensure!(
        room(&dir(srv)).is_none_or(|b| b > MIN_FREE),
        "busy: the server's disk is almost full; tell its admin"
    );
    new_file(&path)?;
    srv.with_store(|s| {
        s.conn().execute(
            "INSERT INTO srv_att_uploads(id, account, size, pieces, disk, key, created_at)
             VALUES (?1, ?2, 0, 0, 0, ?3, ?4)",
            params![id, account, wrapped, now_ms()],
        )?;
        Ok(())
    })?;
    Ok(id)
}

fn upload_state(srv: &Shared, account: &str, id: &str) -> Result<UpState> {
    srv.with_store(|s| {
        let (owner, size, pieces, disk, wrapped, _) = upload_row(s, id)?;
        ensure!(owner == account, "not found: no such upload");
        Ok(UpState {
            size,
            pieces,
            disk,
            key: unwrap(s, id, &wrapped)?,
            limit: total_limit(s),
        })
    })
}

/// Seals `bytes` (at most a [`RECORD`]) as the upload's next record.
fn upload_append(
    srv: &Shared,
    account: &str,
    id: &str,
    st: &mut UpState,
    bytes: &[u8],
) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let total = st.size + bytes.len() as u64;
    if total > st.limit {
        upload_delete(srv, account, id)?;
        bail!(
            "too big: a file is at most {} bytes on this server",
            st.limit
        );
    }
    let path = upload_path(srv, id)?;
    let rec = seal_piece(&st.key, id, st.pieces, bytes)?;
    let mut f = std::fs::OpenOptions::new().write(true).open(&path)?;
    // Anything past what the database counts is a piece whose answer never
    // went out; drop it.
    f.set_len(st.disk)?;
    f.seek(SeekFrom::Start(st.disk))?;
    f.write_all(&rec)?;
    f.sync_data()?;
    st.size = total;
    st.pieces += 1;
    st.disk += rec.len() as u64;
    srv.with_store(|s| {
        s.conn().execute(
            "UPDATE srv_att_uploads SET size = ?2, pieces = ?3, disk = ?4 WHERE id = ?1",
            params![id, st.size as i64, st.pieces as i64, st.disk as i64],
        )?;
        Ok(())
    })
}

/// What an upload route answers: where it stands, and that the server
/// takes a whole file streamed in one request (`max` bytes in all).
fn upload_answer(id: &str, st: &UpState) -> Value {
    json!({"upload": id, "size": st.size, "stream": true, "max": st.limit})
}

pub fn upload_new(srv: &Shared, account: &str, bytes: &[u8]) -> Result<Value> {
    let id = upload_open(srv, account)?;
    let mut st = upload_state(srv, account, &id)?;
    for piece in bytes.chunks(RECORD) {
        upload_append(srv, account, &id, &mut st, piece)?;
    }
    Ok(upload_answer(&id, &st))
}

pub fn upload_more(
    srv: &Shared,
    account: &str,
    id: &str,
    offset: u64,
    bytes: &[u8],
) -> Result<Value> {
    let mut st = upload_state(srv, account, id)?;
    if offset + bytes.len() as u64 == st.size && offset < st.size {
        // A piece sent again after its answer was lost.
        return Ok(upload_answer(id, &st));
    }
    ensure!(
        offset == st.size,
        "invalid: offset is {}, the bytes received so far",
        st.size
    );
    for piece in bytes.chunks(RECORD) {
        upload_append(srv, account, id, &mut st, piece)?;
    }
    Ok(upload_answer(id, &st))
}

/// Streams a request's body into an upload (a new one when `id` is none),
/// a [`RECORD`] at a time. `offset` must be the bytes received so far; a
/// piece sent again whole (its answer lost) is taken as already there.
async fn upload_stream(
    srv: &Shared,
    account: &str,
    id: Option<String>,
    offset: u64,
    length: Option<u64>,
    mut body: Body,
) -> Result<Value, ApiError> {
    use http_body::Body as _;
    let (s2, a2) = (srv.clone(), account.to_string());
    let id = match id {
        Some(i) => i,
        None => blocking(move || upload_open(&s2, &a2)).await?,
    };
    let (s2, a2, i2) = (srv.clone(), account.to_string(), id.clone());
    let mut st = blocking(move || upload_state(&s2, &a2, &i2)).await?;
    if length.is_some_and(|n| n > 0 && offset.checked_add(n) == Some(st.size)) {
        // Read it to the end (the sender is still sending), keep nothing.
        while let Some(Ok(_)) =
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await
        {}
        return Ok(upload_answer(&id, &st));
    }
    if offset != st.size {
        return Err(ApiError::from(anyhow!(
            "invalid: offset is {}, the bytes received so far",
            st.size
        )));
    }
    if length.is_some_and(|n| st.size.saturating_add(n) > st.limit) {
        let (s2, a2, i2) = (srv.clone(), account.to_string(), id.clone());
        let _ = blocking(move || upload_delete(&s2, &a2, &i2)).await;
        return Err(ApiError::from(anyhow!(
            "too big: a file is at most {} bytes on this server",
            st.limit
        )));
    }
    let mut buf: Vec<u8> = Vec::with_capacity(RECORD);
    loop {
        let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
        let done = match frame {
            None => true,
            Some(Err(e)) => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "invalid: the upload broke off ({e}); send it again from offset {}",
                        st.size
                    ),
                ))
            }
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    buf.extend_from_slice(&data);
                }
                false
            }
        };
        while buf.len() >= RECORD || (done && !buf.is_empty()) {
            let n = buf.len().min(RECORD);
            let piece: Vec<u8> = buf.drain(..n).collect();
            let (s2, a2, i2) = (srv.clone(), account.to_string(), id.clone());
            st = blocking(move || {
                let mut st = st;
                upload_append(&s2, &a2, &i2, &mut st, &piece)?;
                Ok(st)
            })
            .await?;
        }
        if done {
            break;
        }
    }
    Ok(upload_answer(&id, &st))
}

pub fn upload_delete(srv: &Shared, account: &str, id: &str) -> Result<()> {
    let path = upload_path(srv, id)?;
    srv.with_store(|s| {
        let (owner, ..) = upload_row(s, id)?;
        ensure!(owner == account, "not found: no such upload");
        s.conn()
            .execute("DELETE FROM srv_att_uploads WHERE id = ?1", [id])?;
        Ok(())
    })?;
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct Finish {
    pub sha256: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: Option<String>,
    /// Sent in one request (`?name=`): held to `upload_limit_mb`, not the
    /// larger limit for files sent in pieces.
    #[serde(skip)]
    pub one_request: bool,
}

/// Writes a blob: chunks of [`CHUNK`] bytes, each sealed with the blob key.
struct BlobWriter {
    f: std::fs::File,
    c: Aes256Gcm,
    aad: Vec<u8>,
    buf: Vec<u8>,
    index: u64,
}

impl BlobWriter {
    fn new(f: std::fs::File, key: &[u8], name: &str) -> Result<Self> {
        let mut w = Self {
            f,
            c: cipher(key)?,
            aad: name.as_bytes().to_vec(),
            buf: Vec::with_capacity(CHUNK),
            index: 0,
        };
        w.f.write_all(MAGIC)?;
        Ok(w)
    }

    fn seal(&mut self, last: bool) -> Result<()> {
        let ct = self
            .c
            .encrypt(
                Nonce::from_slice(&nonce(self.index, last as u8)),
                Payload {
                    msg: &self.buf,
                    aad: &self.aad,
                },
            )
            .map_err(|_| anyhow!("can't encrypt"))?;
        self.f.write_all(&ct)?;
        self.buf.clear();
        self.index += 1;
        Ok(())
    }

    fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let n = (CHUNK - self.buf.len()).min(bytes.len());
            self.buf.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            // A full chunk is sealed once more bytes come, so the last one
            // is always marked last.
            if self.buf.len() == CHUNK && !bytes.is_empty() {
                self.seal(false)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.seal(true)?;
        self.f.sync_all()?;
        Ok(())
    }
}

/// What the first bytes say a file is. Markup is only noticed, to refuse
/// it under a type a browser would show.
fn sniff(head: &[u8]) -> Option<&'static str> {
    let starts = |m: &[u8]| head.starts_with(m);
    if starts(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if starts(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return Some("image/gif");
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if starts(b"%PDF-") {
        return Some("application/pdf");
    }
    if starts(b"PK\x03\x04") {
        return Some("application/zip");
    }
    if starts(&[0x1f, 0x8b]) {
        return Some("application/gzip");
    }
    // ISO media (MP4, QuickTime, and the audio and image kinds of it).
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(match &head[8..12] {
            b"qt  " => "video/quicktime",
            b"M4A " | b"M4B " => "audio/mp4",
            b"heic" | b"heix" | b"mif1" | b"msf1" => "image/heic",
            _ => "video/mp4",
        });
    }
    if starts(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/webm");
    }
    if looks_like_markup(head) {
        return Some("text/html");
    }
    None
}

/// A program or script, by its first bytes: Mach-O (thin and universal),
/// ELF, Windows PE, Java classes, and scripts with a `#!` line.
fn program(head: &[u8]) -> Option<&'static str> {
    let starts = |m: &[u8]| head.starts_with(m);
    for m in [
        &[0xfe, 0xed, 0xfa, 0xce][..],
        &[0xfe, 0xed, 0xfa, 0xcf],
        &[0xce, 0xfa, 0xed, 0xfe],
        &[0xcf, 0xfa, 0xed, 0xfe],
        &[0xca, 0xfe, 0xba, 0xbe],
        &[0xbe, 0xba, 0xfe, 0xca],
    ] {
        if starts(m) {
            return Some("a program for a Mac or a Java program");
        }
    }
    if starts(b"\x7fELF") {
        return Some("a Linux program");
    }
    if starts(b"MZ") {
        return Some("a Windows program");
    }
    let t = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    if t.starts_with(b"#!") {
        return Some("a script");
    }
    None
}

/// HTML, SVG or XML at the start (after a BOM and white space).
fn looks_like_markup(head: &[u8]) -> bool {
    let t = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let t: Vec<u8> = t
        .iter()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(32)
        .map(|b| b.to_ascii_lowercase())
        .collect();
    [
        &b"<!doctype"[..],
        b"<html",
        b"<head",
        b"<body",
        b"<script",
        b"<svg",
        b"<?xml",
        b"<iframe",
        b"<!--",
        b"<meta",
        b"<object",
        b"<embed",
    ]
    .iter()
    .any(|m| t.starts_with(m))
}

fn by_extension(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => return None,
    })
}

/// The type to keep: what the sender said (if well formed), else what the
/// bytes or the name say. A type a browser shows inline over bytes that
/// are really markup is refused.
fn choose_mime(declared: Option<&str>, name: &str, head: &[u8]) -> Result<String> {
    let declared = declared
        .map(|m| {
            m.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|m| mime_ok(m) && m != "application/octet-stream");
    let sniffed = sniff(head);
    let m = declared
        .or_else(|| sniffed.filter(|m| *m != "text/html").map(str::to_string))
        .or_else(|| by_extension(name).map(str::to_string))
        .unwrap_or_else(|| "application/octet-stream".into());
    let shown_inline = m.starts_with("image/")
        || m.starts_with("audio/")
        || m.starts_with("video/")
        || matches!(
            m.as_str(),
            "text/plain"
                | "text/css"
                | "text/csv"
                | "text/markdown"
                | "application/pdf"
                | "application/json"
        );
    if shown_inline && !active_type(&m) && looks_like_markup(head) {
        bail!("invalid: this file says it is {m} but it is a web page, SVG or XML; send it as what it is (it's only ever downloaded)");
    }
    // A program under another name or type would look safe to clients,
    // which decide by both ([`blastfurnace_proto::files::runs_code`]). A
    // script kept as text is only read, so that may stay.
    if let Some(p) = program(head) {
        let as_text = p == "a script" && m.starts_with("text/");
        ensure!(
            as_text || blastfurnace_proto::files::runs_code(name, &m).is_some(),
            "invalid: this file says it is {m} but it is {p}; send it under its real name (people are asked before opening one)"
        );
    }
    if let (Some(s), true) = (sniffed, m.starts_with("image/")) {
        ensure!(
            !s.starts_with("application/") || s == "application/octet-stream",
            "invalid: this file says it is {m} but it is {s}"
        );
    }
    Ok(m)
}

/// Width and height from an image's header, when that's easy to read.
fn dimensions(mime: &str, head: &[u8]) -> Option<(u32, u32)> {
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let d = match mime {
        "image/png" if head.len() >= 24 && &head[12..16] == b"IHDR" => {
            (be32(&head[16..20]), be32(&head[20..24]))
        }
        "image/gif" if head.len() >= 10 => (
            u16::from_le_bytes([head[6], head[7]]) as u32,
            u16::from_le_bytes([head[8], head[9]]) as u32,
        ),
        "image/jpeg" => {
            let mut i = 2;
            loop {
                if i + 9 > head.len() || head[i] != 0xff {
                    return None;
                }
                let m = head[i + 1];
                if m == 0xff {
                    i += 1;
                    continue;
                }
                let len = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
                if (0xc0..=0xcf).contains(&m) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
                    let h = u16::from_be_bytes([head[i + 5], head[i + 6]]) as u32;
                    let w = u16::from_be_bytes([head[i + 7], head[i + 8]]) as u32;
                    break (w, h);
                }
                i += 2 + len;
            }
        }
        _ => return None,
    };
    ((1..=1_000_000).contains(&d.0) && (1..=1_000_000).contains(&d.1)).then_some(d)
}

/// Checks the hash, keeps the file (once per content) and answers its
/// reference.
pub fn upload_finish(srv: &Shared, account: &str, id: &str, req: &Finish) -> Result<Value> {
    let path = upload_path(srv, id)?;
    let want = req.sha256.trim().to_ascii_lowercase();
    ensure!(
        want.len() == 64 && want.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid: sha256 is the file's SHA-256 in 64 hex digits"
    );
    let name = sanitize_name(&req.name);
    let (owner, size, pieces, disk, key) = srv.with_store(|s| {
        let (owner, size, pieces, disk, wrapped, _) = upload_row(s, id)?;
        Ok((owner, size, pieces, disk, unwrap(s, id, &wrapped)?))
    })?;
    ensure!(owner == account, "not found: no such upload");
    srv.with_store(|s| crate::quotas::check_storage(s, account, size as i64))?;

    let blobs = dir(srv).join("blobs");
    make_dir(&blobs)?;
    let tmp = blobs.join(format!(".tmp-{}", new_id("t")));
    // Each blob has its own key, so a fixed AAD is enough.
    let blob_key = blastfurnace_proto::random_key();
    let aad = "blob";
    let result = (|| -> Result<(String, Vec<u8>)> {
        let mut src = std::fs::File::open(&path)?;
        let mut w = BlobWriter::new(new_file(&tmp)?, &blob_key[..], aad)?;
        let mut hasher = Sha256::new();
        let mut head: Vec<u8> = Vec::new();
        let mut read = 0u64;
        let mut total = 0u64;
        let c = cipher(&key)?;
        for i in 0..pieces {
            let mut len = [0u8; 4];
            src.read_exact(&mut len)?;
            let n = u32::from_be_bytes(len) as usize;
            ensure!(read + 4 + n as u64 <= disk, "the upload is damaged");
            let mut ct = vec![0u8; n];
            src.read_exact(&mut ct)?;
            read += 4 + n as u64;
            let pt = c
                .decrypt(
                    Nonce::from_slice(&nonce(i, 2)),
                    Payload {
                        msg: &ct,
                        aad: id.as_bytes(),
                    },
                )
                .map_err(|_| anyhow!("the upload is damaged"))?;
            if head.len() < CHUNK {
                let k = (CHUNK - head.len()).min(pt.len());
                head.extend_from_slice(&pt[..k]);
            }
            hasher.update(&pt);
            total += pt.len() as u64;
            w.write(&pt)?;
        }
        ensure!(total == size, "the upload is damaged");
        w.finish()?;
        Ok((hex::encode(hasher.finalize()), head))
    })();
    let (got, head) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if got != want {
        let _ = std::fs::remove_file(&tmp);
        upload_delete(srv, account, id)?;
        bail!("invalid: the file's SHA-256 is {got}, not {want}; it changed or was damaged on the way; upload it again");
    }
    let mime = match choose_mime(req.mime.as_deref(), &name, &head) {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            upload_delete(srv, account, id)?;
            return Err(e);
        }
    };
    // Videos go up to the video limit, everything else the upload limit.
    let (upload_limit, video_limit) = srv.with_store(|s| {
        Ok((
            if req.one_request {
                crate::admin::upload_limit_bytes(s) as u64
            } else {
                crate::admin::file_limit_bytes(s)
            },
            crate::admin::video_limit_bytes(s),
        ))
    })?;
    let video = INLINE_VIDEO.contains(&mime.as_str());
    let cap = if video { video_limit } else { upload_limit };
    if size > cap {
        let _ = std::fs::remove_file(&tmp);
        upload_delete(srv, account, id)?;
        bail!(
            "too big: {} is at most {cap} bytes on this server",
            if video { "a video" } else { "a file" }
        );
    }
    let dims = dimensions(&mime, &head);
    let file = FileRef {
        id: new_id("f"),
        name,
        mime,
        size,
        sha256: got.clone(),
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
    };
    file.validate()?;
    let blob = srv.with_store(|s| blob_name(s, &got))?;
    let dest = blob_path(srv, &blob)?;
    srv.with_store(|s| {
        let have: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM srv_att_blobs WHERE name = ?1)",
            [&blob],
            |r| r.get(0),
        )?;
        if have && dest.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else {
            std::fs::rename(&tmp, &dest)?;
            s.conn().execute(
                "INSERT OR REPLACE INTO srv_att_blobs(name, size, key, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![blob, size as i64, wrap(s, &blob, &blob_key)?, now_ms()],
            )?;
        }
        s.conn().execute(
            "INSERT INTO srv_att_files(id, blob, sha256, size, mime, name, width, height, uploader, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                file.id, blob, file.sha256, size as i64, file.mime, file.name,
                file.width, file.height, account, now_ms()
            ],
        )?;
        s.conn()
            .execute("DELETE FROM srv_att_uploads WHERE id = ?1", [id])?;
        Ok(())
    })?;
    let _ = std::fs::remove_file(&path);
    Ok(json!({ "file": file }))
}

// MARK: files from other servers

/// Keeps a file that came from another server over federation
/// (`federation::files`): checks the bytes against the reference (size,
/// SHA-256, and that the type is what this server would choose), then
/// stores them encrypted like an upload, under the same id. A file kept
/// already with the same hash is left as it is.
pub(crate) fn store_remote(
    srv: &crate::Server,
    file: &FileRef,
    bytes: &[u8],
    uploader: &str,
) -> Result<()> {
    ensure!(safe(&file.id, "f_"), "invalid: bad file id");
    file.validate()?;
    ensure!(
        bytes.len() as u64 == file.size,
        "invalid: the file's size isn't the one its reference gives"
    );
    let got = hex::encode(Sha256::digest(bytes));
    ensure!(
        got == file.sha256,
        "invalid: the file's SHA-256 isn't the one its reference gives"
    );
    let head = &bytes[..bytes.len().min(CHUNK)];
    let mime = choose_mime(Some(&file.mime), &file.name, head)?;
    ensure!(
        mime == file.mime && dimensions(&mime, head) == file.width.zip(file.height),
        "invalid: the file's type isn't the one its reference gives"
    );
    if let Some(have) = srv.with_store(|s| file_row(s, &file.id))? {
        ensure!(
            have.file.sha256 == file.sha256,
            "forbidden: another file has that id here"
        );
        return Ok(());
    }
    let blobs = dir(srv).join("blobs");
    make_dir(&blobs)?;
    let blob = srv.with_store(|s| blob_name(s, &got))?;
    let dest = blob_path(srv, &blob)?;
    let blob_key = blastfurnace_proto::random_key();
    let tmp = blobs.join(format!(".tmp-{}", new_id("t")));
    let written = (|| -> Result<()> {
        let mut w = BlobWriter::new(new_file(&tmp)?, &blob_key[..], "blob")?;
        w.write(bytes)?;
        w.finish()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    srv.with_store(|s| {
        let have: bool = s.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM srv_att_blobs WHERE name = ?1)",
            [&blob],
            |r| r.get(0),
        )?;
        if have && dest.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else {
            std::fs::rename(&tmp, &dest)?;
            s.conn().execute(
                "INSERT OR REPLACE INTO srv_att_blobs(name, size, key, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![blob, file.size as i64, wrap(s, &blob, &blob_key)?, now_ms()],
            )?;
        }
        s.conn().execute(
            "INSERT OR IGNORE INTO srv_att_files(id, blob, sha256, size, mime, name, width, height, uploader, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                file.id, blob, file.sha256, file.size as i64, file.mime, file.name,
                file.width, file.height, uploader, now_ms()
            ],
        )?;
        Ok(())
    })
}

/// Who uploaded a file this server keeps.
pub(crate) fn uploader_of(s: &Store, id: &str) -> Result<Option<String>> {
    Ok(file_row(s, id)?.map(|f| f.uploader))
}

/// Whether this server keeps the file's bytes.
pub(crate) fn have(s: &Store, id: &str) -> Result<bool> {
    Ok(file_row(s, id)?.is_some())
}

/// A file's reference and every byte of it, for sending to another
/// server.
pub(crate) fn read_all(srv: &crate::Server, id: &str) -> Result<(FileRef, Vec<u8>)> {
    let (f, mut r) = srv.with_store(|s| {
        let f = file_row(s, id)?.context("not found: no such file")?;
        let r = BlobReader::open(srv, s, &f.blob)?;
        Ok((f, r))
    })?;
    let mut out = Vec::with_capacity(f.file.size as usize);
    if f.file.size > 0 {
        for i in 0..r.chunks() {
            out.extend(r.chunk(i)?);
        }
    }
    ensure!(out.len() as u64 == f.file.size, "a stored file is damaged");
    Ok((f.file, out))
}

/// Keeps bytes the server already has (an import's media) as a file
/// uploaded by `uploader`, like a finished upload, with the store already
/// held. Answers its reference for an `attach` event.
pub(crate) fn keep_bytes(
    srv: &crate::Server,
    s: &Store,
    uploader: &str,
    name: &str,
    declared: Option<&str>,
    bytes: &[u8],
) -> Result<FileRef> {
    let limit = crate::admin::upload_limit_bytes(s) as u64;
    ensure!(
        bytes.len() as u64 <= limit,
        "too big: a file is at most {limit} bytes on this server"
    );
    let name = sanitize_name(name);
    let head = &bytes[..bytes.len().min(CHUNK)];
    let mime = choose_mime(declared, &name, head)?;
    let sha = hex::encode(Sha256::digest(bytes));
    let dims = dimensions(&mime, head);
    let file = FileRef {
        id: new_id("f"),
        name,
        mime,
        size: bytes.len() as u64,
        sha256: sha.clone(),
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
    };
    file.validate()?;
    let blob = blob_name(s, &sha)?;
    let dest = blob_path(srv, &blob)?;
    let have: bool = s.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM srv_att_blobs WHERE name = ?1)",
        [&blob],
        |r| r.get(0),
    )?;
    if !(have && dest.exists()) {
        let blobs = dir(srv).join("blobs");
        make_dir(&blobs)?;
        let tmp = blobs.join(format!(".tmp-{}", new_id("t")));
        let key = blastfurnace_proto::random_key();
        let r = (|| -> Result<()> {
            let mut w = BlobWriter::new(new_file(&tmp)?, &key[..], "blob")?;
            w.write(bytes)?;
            w.finish()?;
            std::fs::rename(&tmp, &dest)?;
            Ok(())
        })();
        if let Err(e) = r {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        s.conn().execute(
            "INSERT OR REPLACE INTO srv_att_blobs(name, size, key, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![blob, file.size as i64, wrap(s, &blob, &key)?, now_ms()],
        )?;
    }
    s.conn().execute(
        "INSERT INTO srv_att_files(id, blob, sha256, size, mime, name, width, height, uploader, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            file.id, blob, file.sha256, file.size as i64, file.mime, file.name,
            file.width, file.height, uploader, now_ms()
        ],
    )?;
    Ok(file)
}

/// A stored file's bytes, whole (exports), if it is at most `max` bytes.
pub(crate) fn read_bytes(
    srv: &crate::Server,
    s: &Store,
    id: &str,
    max: u64,
) -> Result<Option<Vec<u8>>> {
    let Some(f) = file_row(s, id)? else {
        return Ok(None);
    };
    if f.file.size > max {
        return Ok(None);
    }
    let mut r = BlobReader::open(srv, s, &f.blob)?;
    let mut out = Vec::with_capacity(f.file.size as usize);
    if f.file.size > 0 {
        for i in 0..r.chunks() {
            out.extend(r.chunk(i)?);
        }
    }
    Ok(Some(out))
}

// MARK: files and access

struct FileRow {
    file: FileRef,
    blob: String,
    uploader: String,
    created_at: i64,
}

fn file_row(s: &Store, id: &str) -> Result<Option<FileRow>> {
    Ok(s.conn()
        .query_row(
            "SELECT id, name, mime, size, sha256, width, height, blob, uploader, created_at
             FROM srv_att_files WHERE id = ?1",
            [id],
            |r| {
                Ok(FileRow {
                    file: FileRef {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        mime: r.get(2)?,
                        size: r.get::<_, i64>(3)? as u64,
                        sha256: r.get(4)?,
                        width: r.get(5)?,
                        height: r.get(6)?,
                    },
                    blob: r.get(7)?,
                    uploader: r.get(8)?,
                    created_at: r.get(9)?,
                })
            },
        )
        .optional()?)
}

/// Library documents holding the file that still exist.
fn library_paths(srv: &crate::Server, s: &Store, file: &str) -> Result<Vec<String>> {
    let paths: Vec<String> = s
        .conn()
        .prepare("SELECT path FROM srv_att_library WHERE file = ?1")?
        .query_map([file], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let book = library::book(srv, s);
    Ok(paths.into_iter().filter(|p| book.read(p).is_ok()).collect())
}

/// Whether `account` may read the file.
fn readable(srv: &crate::Server, s: &Store, account: &str, f: &FileRow) -> Result<bool> {
    if f.uploader == account && !s.file_ever_attached(&f.file.id)? {
        return Ok(true);
    }
    if s.file_readable(account, &f.file.id)?
        || crate::roles::emoji_file_readable(s, account, &f.file.id)?
    {
        return Ok(true);
    }
    for p in library_paths(srv, s, &f.file.id)? {
        if library::can_read(s, account, &p)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn readable_file(srv: &crate::Server, s: &Store, account: &str, id: &str) -> Result<FileRow> {
    let f = file_row(s, id)?.context("not found: no such file")?;
    ensure!(readable(srv, s, account, &f)?, "not found: no such file");
    Ok(f)
}

/// Checks an `attach` event against what was uploaded, before the host
/// orders it (called from the guard, so every way in checks it).
pub fn check_event(srv_store: &Store, ev: &Signed) -> Result<()> {
    // A custom emoji's image is checked like an attached file.
    if let Op::EmojiSet {
        file: Some(file), ..
    } = &ev.event.op
    {
        return check_uploaded(srv_store, &ev.event.author, file);
    }
    // Evidence on a run check names files by id and SHA-256: they must be
    // the ones uploaded, and the author must be able to use them.
    if let Op::RunCheck { evidence, .. } = &ev.event.op {
        for e in evidence {
            if let Some(f) = &e.file {
                check_evidence_file(
                    srv_store,
                    &ev.event.author,
                    f,
                    e.sha256.as_deref(),
                    e.size,
                    e.mime.as_deref(),
                )?;
            }
            if let Some(p) = &e.poster {
                check_evidence_file(srv_store, &ev.event.author, p, None, None, None)?;
            }
        }
        return Ok(());
    }
    let file = match &ev.event.op {
        Op::Attach { file, on: true, .. } | Op::DocVersion { file, .. } => file,
        _ => return Ok(()),
    };
    // In a space shared with other companies the file goes to the host
    // before the event, and from there to the partners (§14.9).
    let shared = crate::federation::replica_link(srv_store, &ev.event.space)?.is_some()
        || crate::federation::is_shared_host(srv_store, &ev.event.space)?;
    if shared {
        ensure!(
            file.size <= crate::federation::files::MAX_FILE,
            "too large: files shared with other companies are at most {} MiB",
            crate::federation::files::MAX_FILE >> 20
        );
    }
    check_uploaded(srv_store, &ev.event.author, file)
}

/// The file an event names is the one uploaded, and its author may use it.
pub(crate) fn check_uploaded(s: &Store, author: &str, file: &FileRef) -> Result<()> {
    let row = file_row(s, &file.id)?
        .context("not found: no such file on this server; upload it first")?;
    let have = &row.file;
    ensure!(
        have.sha256 == file.sha256
            && have.size == file.size
            && have.mime == file.mime
            && have.width == file.width
            && have.height == file.height,
        "invalid: that isn't the file that was uploaded (its hash, size or type differ)"
    );
    // The uploader attaches; someone who can read a file already may put
    // it on something else of theirs.
    let mine = row.uploader == author;
    if !mine {
        let ok = s.file_readable(author, &file.id)?
            || s.conn()
                .prepare("SELECT path FROM srv_att_library WHERE file = ?1")?
                .query_map([&file.id], |r| r.get::<_, String>(0))?
                .filter_map(|p| p.ok())
                .any(|p| library::can_read(s, author, &p).unwrap_or(false));
        ensure!(
            ok,
            "not found: no such file on this server; upload it first"
        );
    }
    Ok(())
}

/// A file evidence names: uploaded, with the SHA-256 (and size and type,
/// when given) the check states, by its author or readable by them.
fn check_evidence_file(
    s: &Store,
    author: &str,
    id: &str,
    sha256: Option<&str>,
    size: Option<u64>,
    mime: Option<&str>,
) -> Result<()> {
    let row = file_row(s, id)?
        .with_context(|| format!("not found: no file {id} on this server; upload it first"))?;
    let have = &row.file;
    ensure!(
        sha256.is_none_or(|h| h == have.sha256),
        "invalid: evidence {id}'s sha256 isn't the uploaded file's ({}); upload it again",
        have.sha256
    );
    ensure!(
        size.is_none_or(|n| n == have.size) && mime.is_none_or(|m| m == have.mime),
        "invalid: evidence {id}'s size or type isn't the uploaded file's ({} bytes, {})",
        have.size,
        have.mime
    );
    ensure!(
        row.uploader == author || s.file_readable(author, id)?,
        "not found: no file {id} on this server; upload it first"
    );
    Ok(())
}

// MARK: deleting what nothing holds

/// Deletes incomplete uploads and finished files never attached past
/// their day, files nothing holds any more, and blobs no file uses.
/// Answers how many files went.
pub fn sweep(srv: &crate::Server, now: i64) -> Result<usize> {
    let old: Vec<String> = srv.with_store(|s| {
        let v = s
            .conn()
            .prepare("SELECT id FROM srv_att_uploads WHERE created_at < ?1")?
            .query_map([now - TTL], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    for id in old {
        if let Ok(p) = upload_path(srv, &id) {
            let _ = std::fs::remove_file(p);
        }
        srv.with_store(|s| {
            s.conn()
                .execute("DELETE FROM srv_att_uploads WHERE id = ?1", [&id])?;
            Ok(())
        })?;
    }
    let files: Vec<(String, i64)> = srv.with_store(|s| {
        let v = s
            .conn()
            .prepare("SELECT id, created_at FROM srv_att_files")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    // A few at a time, so everyone else gets the store in between.
    let mut gone = 0;
    for some in files.chunks(50) {
        gone += sweep_files(srv, some, now)?;
    }
    let blobs: Vec<String> = srv.with_store(|s| {
        let v = s
            .conn()
            .prepare(
                "SELECT name FROM srv_att_blobs b
                 WHERE NOT EXISTS (SELECT 1 FROM srv_att_files f WHERE f.blob = b.name)",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    })?;
    for b in blobs {
        if let Ok(p) = blob_path(srv, &b) {
            let _ = std::fs::remove_file(p);
        }
        srv.with_store(|s| {
            s.conn()
                .execute("DELETE FROM srv_att_blobs WHERE name = ?1", [&b])?;
            Ok(())
        })?;
    }
    Ok(gone)
}

/// [`sweep`] for these files (id, when it was made).
fn sweep_files(srv: &crate::Server, files: &[(String, i64)], now: i64) -> Result<usize> {
    srv.with_store(|s| {
        let mut gone = 0;
        for (id, created) in files {
            let live = !s.attachments(None, None, Some(id))?.is_empty();
            let lib = library_paths(srv, s, id)?;
            s.conn().execute(
                "DELETE FROM srv_att_library WHERE file = ?1 AND path NOT IN (SELECT value FROM json_each(?2))",
                params![id, serde_json::to_string(&lib)?],
            )?;
            // Files kept with mail held for moderation wait for its answer.
            if live
                || !lib.is_empty()
                || s.check_holds_file(id)?
                || crate::mail::holds_file(s, id)?
                || crate::roles::emoji_holds_file(s, id)?
                || crate::avatars::holds_file(s, id)?
            {
                continue;
            }
            let held_before: bool = s.conn().query_row(
                "SELECT held FROM srv_att_files WHERE id = ?1",
                [id],
                |r| r.get(0),
            )? || s.file_ever_attached(id)?;
            if held_before || *created < now - TTL {
                s.conn()
                    .execute("DELETE FROM srv_att_files WHERE id = ?1", [id])?;
                gone += 1;
            }
        }
        Ok(gone)
    })
}

/// Forgets a finished file that was never attached (its blob goes at the
/// next sweep). Answers whether it went.
pub fn forget_unattached(s: &Store, id: &str) -> Result<bool> {
    if !s.attachments(None, None, Some(id))?.is_empty()
        || s.file_ever_attached(id)?
        || s.check_holds_file(id)?
    {
        return Ok(false);
    }
    Ok(s.conn()
        .execute("DELETE FROM srv_att_files WHERE id = ?1", [id])?
        > 0)
}

/// Sweeps hourly, and soon after any delete, so an erased post's files
/// don't outlive it.
pub fn spawn(srv: Shared) {
    tokio::spawn(async move {
        let mut rx = srv.stir.subscribe();
        let mut last_delete = -1i64;
        let mut last_sweep = 0i64;
        loop {
            let s2 = srv.clone();
            let latest: i64 = tokio::task::spawn_blocking(move || {
                s2.with_store(|s| {
                    Ok(s.conn().query_row(
                        "SELECT coalesce(max(seq), 0) FROM events WHERE kind = 'delete'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap_or(0)
            })
            .await
            .unwrap_or(0);
            let now = now_ms();
            if latest != last_delete || now - last_sweep > 3_600_000 {
                last_delete = latest;
                last_sweep = now;
                let s2 = srv.clone();
                let _ = tokio::task::spawn_blocking(move || sweep(&s2, now_ms())).await;
            }
            let _ = tokio::time::timeout(std::time::Duration::from_secs(600), rx.changed()).await;
            // Let a burst of events settle.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
}

// MARK: reading

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` (one range) → (start, end inclusive).
fn parse_range(h: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // several ranges: send the whole file
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let r = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 || size == 0 {
            return Some(Err(()));
        }
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end: u64 = if b.is_empty() {
            size.saturating_sub(1)
        } else {
            b.parse::<u64>().ok()?.min(size.saturating_sub(1))
        };
        if start >= size || end < start {
            return Some(Err(()));
        }
        (start, end)
    };
    Some(Ok(r))
}

/// Reads plaintext bytes `start..=end` of a blob, a chunk at a time.
struct BlobReader {
    f: std::fs::File,
    c: Aes256Gcm,
    size: u64,
}

impl BlobReader {
    fn open(srv: &crate::Server, s: &Store, blob: &str) -> Result<Self> {
        let (size, wrapped): (i64, String) = s.conn().query_row(
            "SELECT size, key FROM srv_att_blobs WHERE name = ?1",
            [blob],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let key = unwrap(s, blob, &wrapped)?;
        let mut f = std::fs::File::open(blob_path(srv, blob)?)?;
        let mut m = [0u8; 4];
        f.read_exact(&mut m)?;
        ensure!(&m == MAGIC, "a stored file is damaged");
        Ok(Self {
            f,
            c: cipher(&key)?,
            size: size as u64,
        })
    }

    /// The writer seals the last bytes (none, for an empty file) as the
    /// last chunk.
    fn chunks(&self) -> u64 {
        self.size.div_ceil(CHUNK as u64).max(1)
    }

    fn chunk(&mut self, i: u64) -> Result<Vec<u8>> {
        let n = self.chunks();
        ensure!(i < n, "past the end");
        let plain = if i + 1 == n {
            (self.size - i * CHUNK as u64) as usize
        } else {
            CHUNK
        };
        self.f.seek(SeekFrom::Start(4 + i * (CHUNK + TAG) as u64))?;
        let mut ct = vec![0u8; plain + TAG];
        self.f.read_exact(&mut ct)?;
        self.c
            .decrypt(
                Nonce::from_slice(&nonce(i, (i + 1 == n) as u8)),
                Payload {
                    msg: &ct,
                    aad: b"blob",
                },
            )
            .map_err(|_| anyhow!("a stored file is damaged"))
    }
}

struct ChanBody(tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>);

impl http_body::Body for ChanBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|o| o.map(|r| r.map(http_body::Frame::data)))
    }
}

/// `filename*` for Content-Disposition, with a plain fallback.
fn disposition(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut enc = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{enc}")
}

/// A file attached in a space another server hosts is fetched from that
/// host the first time one of our people reads it (§14.9).
async fn fetch_remote(srv: &Shared, account: &str, id: &str) -> Result<(), ApiError> {
    match crate::federation::files::ensure_local(srv, account, id).await {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().starts_with("offline") => {
            Err(ApiError(StatusCode::BAD_GATEWAY, e.to_string()))
        }
        Err(e) => Err(ApiError::from(e)),
    }
}

// MARK: short-lived file links

/// The longest and default life of a file link, in seconds.
pub const URL_TTL_MAX: u64 = 3600;
pub const URL_TTL_DEFAULT: u64 = 300;

/// The key file links are signed with, derived from the server's file key.
fn url_key(s: &Store) -> Result<Vec<u8>> {
    let mut m =
        <Hmac<Sha256> as Mac>::new_from_slice(&master(s)?).map_err(|_| anyhow!("bad key"))?;
    m.update(b"blastfurnace-file-url-v1");
    Ok(m.finalize().into_bytes().to_vec())
}

fn url_mac(s: &Store, file: &str, account: &str, exp: i64) -> Result<Hmac<Sha256>> {
    let mut m =
        <Hmac<Sha256> as Mac>::new_from_slice(&url_key(s)?).map_err(|_| anyhow!("bad key"))?;
    m.update(format!("{file}\n{account}\n{exp}").as_bytes());
    Ok(m)
}

/// A link to the file that works without the bearer token until it
/// expires, for players (AVPlayer) that can't send headers. It reads as
/// `account`, who must still be able to read the file when it is used.
pub fn signed_url(
    srv: &crate::Server,
    s: &Store,
    account: &str,
    file: &str,
    ttl: u64,
) -> Result<(String, i64)> {
    let exp = now_ms() + (ttl.clamp(1, URL_TTL_MAX) * 1000) as i64;
    let sig = hex::encode(url_mac(s, file, account, exp)?.finalize().into_bytes());
    let base = srv.config.public_url.trim_end_matches('/');
    Ok((
        format!("{base}/v1/files/{file}?exp={exp}&by={account}&sig={sig}"),
        exp,
    ))
}

/// The account a file link reads as, if it is good and hasn't expired.
fn check_signed(s: &Store, file: &str, q: &DownloadQ) -> Result<String> {
    let (Some(exp), Some(by), Some(sig)) = (q.exp, q.by.as_deref(), q.sig.as_deref()) else {
        bail!("unauthorized: sign in, or use a file link");
    };
    let raw = hex::decode(sig).map_err(|_| anyhow!("unauthorized: that file link isn't good"))?;
    url_mac(s, file, by, exp)?
        .verify_slice(&raw)
        .map_err(|_| anyhow!("unauthorized: that file link isn't good"))?;
    ensure!(
        exp > now_ms(),
        "unauthorized: that file link has expired; ask for a new one"
    );
    ensure!(
        exp <= now_ms() + (URL_TTL_MAX * 1000) as i64 + 60_000,
        "unauthorized: that file link isn't good"
    );
    Ok(by.to_string())
}

#[derive(Deserialize, Default)]
pub(crate) struct DownloadQ {
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    sig: Option<String>,
}

async fn download(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    q: DownloadQ,
) -> Result<Response, ApiError> {
    if !id.starts_with("f_") {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    let account = if q.sig.is_some() {
        let (s2, id2) = (srv.clone(), id.clone());
        blocking(move || s2.with_store(|s| check_signed(s, &id2, &q))).await?
    } else {
        auth(&srv, &h).await?.account
    };
    fetch_remote(&srv, &account, &id).await?;
    let s2 = srv.clone();
    let id2 = id.clone();
    let (f, mut reader) = blocking(move || {
        s2.with_store(|s| {
            let f = readable_file(&s2, s, &account, &id2)?;
            let r = BlobReader::open(&s2, s, &f.blob)?;
            Ok((f, r))
        })
    })
    .await?;
    let size = f.file.size;
    let etag = format!("\"{}\"", f.file.sha256);
    // If-Range: the range only if the file is still the one asked about
    // (by its ETag, the SHA-256); else the whole of it.
    let if_range_ok = h
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| v.trim() == etag);
    let range = h
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .filter(|_| if_range_ok)
        .and_then(|v| parse_range(v, size));
    let (status, start, end) = match range {
        Some(Err(())) => {
            let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}"))
                    .unwrap_or(HeaderValue::from_static("")),
            );
            return Ok(r);
        }
        Some(Ok((a, b))) => (StatusCode::PARTIAL_CONTENT, a, b),
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    if len > 0 {
        tokio::task::spawn_blocking(move || {
            let first = start / CHUNK as u64;
            let last = end / CHUNK as u64;
            for i in first..=last {
                let r = reader.chunk(i).map(|pt| {
                    let base = i * CHUNK as u64;
                    let from = start.saturating_sub(base) as usize;
                    let to = ((end + 1 - base) as usize).min(pt.len());
                    Bytes::copy_from_slice(&pt[from..to])
                });
                let failed = r.is_err();
                if tx
                    .blocking_send(r.map_err(|e| std::io::Error::other(e.to_string())))
                    .is_err()
                    || failed
                {
                    break;
                }
            }
        });
    } else {
        drop(tx);
    }
    let shown = if active_type(&f.file.mime) {
        "application/octet-stream"
    } else {
        f.file.mime.as_str()
    };
    // Only a video of a type a player plays is shown inline (so it can
    // stream); everything else is a download.
    let inline = INLINE_VIDEO.contains(&shown);
    let mut r = Response::new(Body::new(ChanBody(rx)));
    *r.status_mut() = status;
    let hs = r.headers_mut();
    let hv = |s: &str| {
        HeaderValue::from_str(s).unwrap_or(HeaderValue::from_static("application/octet-stream"))
    };
    hs.insert(header::CONTENT_TYPE, hv(shown));
    hs.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    hs.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&if inline {
            disposition(&f.file.name).replacen("attachment", "inline", 1)
        } else {
            disposition(&f.file.name)
        })
        .unwrap_or(HeaderValue::from_static("attachment")),
    );
    hs.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    hs.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(if inline {
            "default-src 'none'; media-src 'self'; sandbox"
        } else {
            "default-src 'none'; sandbox"
        }),
    );
    hs.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    hs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    hs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    hs.insert(header::ETAG, hv(&etag));
    hs.insert("x-blastfurnace-sha256", hv(&f.file.sha256));
    if status == StatusCode::PARTIAL_CONTENT {
        hs.insert(
            header::CONTENT_RANGE,
            hv(&format!("bytes {start}-{end}/{size}")),
        );
    }
    Ok(r)
}

/// What a reader sees of a file: its reference, and where it is.
fn info_json(srv: &crate::Server, s: &Store, account: &str, f: &FileRow) -> Result<Value> {
    let on: Vec<Value> = s
        .attachments(None, None, Some(&f.file.id))?
        .into_iter()
        .filter(|a| library::member(s, &a.space, account).unwrap_or(false))
        .map(|a| match a.post.starts_with("dc_") {
            // A file on Docs & Files, not on a post.
            true => json!({"space": a.space, "doc": a.post, "by": a.by, "at": a.at}),
            false => json!({"space": a.space, "target": a.target, "post": a.post, "by": a.by, "at": a.at}),
        })
        .collect();
    let lib: Vec<String> = library_paths(srv, s, &f.file.id)?
        .into_iter()
        .filter(|p| library::can_read(s, account, p).unwrap_or(false))
        .collect();
    Ok(json!({
        "file": f.file,
        "uploader": f.uploader,
        "created_at": f.created_at,
        "on": on,
        "library": lib,
    }))
}

async fn info(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    fetch_remote(&srv, &a.account, &id).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let f = readable_file(&s2, s, &a.account, &id)?;
                info_json(&s2, s, &a.account, &f)
            })
        })
        .await?,
    ))
}

/// The start of a text file, as text, through the firewall: what an agent
/// may read of an attachment. Never run, never rendered.
async fn text(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    fetch_remote(&srv, &a.account, &id).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let f = readable_file(&s2, s, &a.account, &id)?;
                let textual = f.file.mime.starts_with("text/")
                    || matches!(
                        f.file.mime.as_str(),
                        "application/json"
                            | "application/xml"
                            | "application/x-yaml"
                            | "application/toml"
                    )
                    || f.file.mime == "application/octet-stream";
                ensure!(textual, "invalid: {} isn't text", f.file.mime);
                let mut r = BlobReader::open(&s2, s, &f.blob)?;
                let mut buf = Vec::new();
                let mut i = 0;
                while buf.len() < MAX_TEXT && i < r.chunks() && f.file.size > 0 {
                    buf.extend(r.chunk(i)?);
                    i += 1;
                }
                let truncated = buf.len() > MAX_TEXT || (f.file.size as usize) > buf.len();
                buf.truncate(MAX_TEXT);
                let text = match std::str::from_utf8(&buf) {
                    Ok(t) => t.to_string(),
                    // Cut in the middle of a character at the end.
                    Err(e) if e.error_len().is_none() && truncated => {
                        String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned()
                    }
                    Err(_) => bail!("invalid: that file isn't UTF-8 text"),
                };
                Ok(json!({
                    "file": f.file,
                    "text": crate::guard::outbound(s, &text),
                    "truncated": truncated,
                    "untrusted": true,
                }))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct ListQ {
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    post: Option<String>,
}

/// Files on posts and comments in your spaces, newest first.
async fn list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<ListQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let space = match (&q.space, &q.post) {
                    (Some(sp), _) => Some(sp.clone()),
                    (None, Some(p)) => s
                        .conn()
                        .query_row("SELECT space FROM posts WHERE id = ?1", [p], |r| r.get(0))
                        .optional()?,
                    _ => None,
                };
                if let Some(sp) = &space {
                    ensure!(library::member(s, sp, &a.account)?, "not found: no such space");
                }
                let mut out: Vec<Value> = s
                    .attachments(space.as_deref(), q.post.as_deref(), None)?
                    .into_iter()
                    .filter(|x| library::member(s, &x.space, &a.account).unwrap_or(false))
                    .map(|x| json!({"file": x.file, "space": x.space, "target": x.target, "post": x.post, "by": x.by, "at": x.at}))
                    .collect();
                out.reverse();
                // Your own, not attached yet.
                let mine: Vec<Value> = if space.is_none() {
                    let ids: Vec<String> = s
                        .conn()
                        .prepare("SELECT id FROM srv_att_files WHERE uploader = ?1 ORDER BY created_at DESC")?
                        .query_map([&a.account], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    let mut v = vec![];
                    for id in ids {
                        if !s.file_ever_attached(&id)? {
                            if let Some(f) = file_row(s, &id)? {
                                v.push(json!({"file": f.file, "created_at": f.created_at}));
                            }
                        }
                    }
                    v
                } else {
                    vec![]
                };
                Ok(json!({"files": out, "unattached": mine}))
            })
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct LibraryReq {
    path: String,
    #[serde(default)]
    note: Option<String>,
}

/// A Library item for a file: a document at `path` that links to it.
/// Anyone who may read the document may read the file.
async fn to_library(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<LibraryReq>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                let f = readable_file(&s2, s, &a.account, &id)?;
                let path = req.path.trim().trim_start_matches('/').to_string();
                ensure!(
                    !path.is_empty() && !path.contains("..") && path.len() <= 300,
                    "invalid: give the document's path in the Library"
                );
                let size = if f.file.size >= 1 << 20 {
                    format!("{:.1} MB", f.file.size as f64 / 1_048_576.0)
                } else {
                    format!("{} KB", f.file.size.div_ceil(1024))
                };
                let mut body = format!(
                    "# {}\n\nFile: [{}](blastfurnace-file:{}) ({}, {})\n\nSHA-256: `{}`\n",
                    f.file.name, f.file.name, f.file.id, f.file.mime, size, f.file.sha256
                );
                if let Some(n) = req.note.as_deref().filter(|n| !n.trim().is_empty()) {
                    body.push_str(&format!("\n{}\n", n.trim()));
                }
                library::write(&s2, s, &a.account, &path, &body)?;
                s.conn().execute(
                    "INSERT OR REPLACE INTO srv_att_library(file, path, added_by, at) VALUES (?1, ?2, ?3, ?4)",
                    params![f.file.id, path, a.account, now_ms()],
                )?;
                s.conn()
                    .execute("UPDATE srv_att_files SET held = 1 WHERE id = ?1", [&f.file.id])?;
                db::audit(s, &a.account, "file_library", &format!("{} {path}", f.file.id))?;
                Ok(json!({"file": f.file, "path": path}))
            })
        })
        .await?,
    ))
}

// MARK: upload routes

/// With `?name=` the request is the whole file (`files.attachments` 2):
/// it is finished at once, checked against `sha256` when given, and
/// answered `{file, url}`.
#[derive(Deserialize, Default)]
struct OneShotQ {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

/// The body's length, when the sender said it.
fn content_length(h: &HeaderMap) -> Option<u64> {
    h.get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

/// `POST /v1/files/uploads`: starts an upload with the body (streamed in,
/// up to the server's limit). With `name`, it is finished at once.
async fn upload_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Query(q): Query<OneShotQ>,
    body: Body,
) -> ApiResult {
    let account = crate::integrations::upload_account(&srv, &h).await?;
    let up = upload_stream(&srv, &account, None, 0, content_length(&h), body).await?;
    let Some(name) = q.name.filter(|n| !n.trim().is_empty()) else {
        return Ok(Json(up));
    };
    let mime = q.mime.filter(|m| !m.trim().is_empty()).or_else(|| {
        h.get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .filter(|m| *m != "application/octet-stream")
            .map(str::to_string)
    });
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            let id = up["upload"].as_str().context("no upload")?.to_string();
            let sha256 = match q.sha256.filter(|v| !v.trim().is_empty()) {
                Some(v) => v,
                // No hash given: the server's own, read back from the upload.
                None => upload_sha256(&s2, &account, &id)?,
            };
            let mut out = upload_finish(
                &s2,
                &account,
                &id,
                &Finish {
                    sha256,
                    name,
                    mime,
                    one_request: true,
                },
            )?;
            let base = s2.config.public_url.trim_end_matches('/').to_string();
            out["url"] = json!(format!(
                "{base}/v1/files/{}",
                out["file"]["id"].as_str().unwrap_or("")
            ));
            Ok(out)
        })
        .await?,
    ))
}

/// The SHA-256 of what an upload holds so far, a record at a time.
fn upload_sha256(srv: &Shared, account: &str, id: &str) -> Result<String> {
    let st = upload_state(srv, account, id)?;
    let mut src = std::fs::File::open(upload_path(srv, id)?)?;
    let c = cipher(&st.key)?;
    let mut hasher = Sha256::new();
    for i in 0..st.pieces {
        let mut len = [0u8; 4];
        src.read_exact(&mut len)?;
        let mut ct = vec![0u8; u32::from_be_bytes(len) as usize];
        src.read_exact(&mut ct)?;
        let pt = c
            .decrypt(
                Nonce::from_slice(&nonce(i, 2)),
                Payload {
                    msg: &ct,
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("the upload is damaged"))?;
        hasher.update(&pt);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[derive(Deserialize)]
struct OffsetQ {
    #[serde(default)]
    offset: u64,
}

/// `POST /v1/files/uploads/{id}?offset=`: more of an upload, streamed in.
async fn upload_more_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<OffsetQ>,
    body: Body,
) -> ApiResult {
    let account = crate::integrations::upload_account(&srv, &h).await?;
    Ok(Json(
        upload_stream(&srv, &account, Some(id), q.offset, content_length(&h), body).await?,
    ))
}

async fn upload_delete_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let account = crate::integrations::upload_account(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || upload_delete(&s2, &account, &id)).await?;
    Ok(Json(json!({"ok": true})))
}

async fn finish_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Finish>,
) -> ApiResult {
    let account = crate::integrations::upload_account(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || upload_finish(&s2, &account, &id, &req)).await?,
    ))
}

/// `GET /v1/files/{id}` is mounted with the file stores' routes, which
/// share the path (see `files::routes`).
pub(crate) async fn download_route(
    srv: State<Shared>,
    h: HeaderMap,
    id: Path<String>,
    Query(q): Query<DownloadQ>,
) -> Result<Response, ApiError> {
    download(srv, h, id, q).await
}

#[derive(Deserialize, Default)]
struct UrlB {
    /// Seconds, 1 to an hour; 5 minutes when left out.
    #[serde(default)]
    ttl: Option<u64>,
}

/// `POST /v1/files/{id}/url {ttl?}` → `{url, expires_at, ttl}`: a link to
/// a file the caller may read that works without the bearer token.
async fn url_route(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let b: UrlB = if body.iter().all(u8::is_ascii_whitespace) {
        UrlB::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid: {e}")))?
    };
    fetch_remote(&srv, &a.account, &id).await?;
    let ttl = b.ttl.unwrap_or(URL_TTL_DEFAULT).clamp(1, URL_TTL_MAX);
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || {
            s2.with_store(|s| {
                readable_file(&s2, s, &a.account, &id)?;
                let (url, exp) = signed_url(&s2, s, &a.account, &id, ttl)?;
                Ok(json!({"url": url, "expires_at": exp, "ttl": ttl}))
            })
        })
        .await?,
    ))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/files/uploads", post(upload_route))
        .route(
            "/v1/files/uploads/{id}",
            post(upload_more_route).delete(upload_delete_route),
        )
        .route("/v1/files/uploads/{id}/finish", post(finish_route))
        .route("/v1/files/attached", get(list))
        .route("/v1/files/{id}/info", get(info))
        .route("/v1/files/{id}/text", get(text))
        .route("/v1/files/{id}/library", post(to_library))
        .route("/v1/files/{id}/url", post(url_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some(Ok((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=50-500", 100), Some(Ok((50, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn types_and_sizes() {
        let png = {
            let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            v.extend(640u32.to_be_bytes());
            v.extend(480u32.to_be_bytes());
            v
        };
        assert_eq!(choose_mime(None, "a.bin", &png).unwrap(), "image/png");
        assert_eq!(dimensions("image/png", &png), Some((640, 480)));
        assert!(choose_mime(Some("image/png"), "x.png", b"  <svg onload=alert(1)>").is_err());
        // Programs and scripts under another name or type are refused...
        let macho = [0xcf, 0xfa, 0xed, 0xfe, 7, 0, 0, 1];
        assert!(choose_mime(Some("application/pdf"), "report.pdf", &macho).is_err());
        assert!(choose_mime(None, "photo.jpg", b"\x7fELF\x02\x01").is_err());
        assert!(choose_mime(Some("application/pdf"), "invoice.pdf", b"MZ\x90\x00").is_err());
        assert!(choose_mime(None, "notes", &macho).is_err());
        assert!(choose_mime(Some("application/pdf"), "a.pdf", b"#!/bin/sh\nrm -rf ~").is_err());
        // ...but not under their own, and a script kept as text may stay.
        assert!(choose_mime(None, "tool.exe", b"MZ\x90\x00").is_ok());
        assert!(choose_mime(Some("application/x-mach-binary"), "tool", &macho).is_ok());
        assert!(choose_mime(None, "deploy.sh", b"#!/bin/sh\n").is_ok());
        assert!(choose_mime(Some("text/plain"), "deploy.txt", b"#!/bin/sh\n").is_ok());
        assert!(choose_mime(Some("text/plain"), "x.txt", b"<!DOCTYPE html><p>").is_err());
        assert_eq!(
            choose_mime(Some("text/html"), "x.html", b"<html>").unwrap(),
            "text/html"
        );
        assert_eq!(
            choose_mime(None, "notes.md", b"# hi").unwrap(),
            "text/markdown"
        );
        assert_eq!(
            choose_mime(Some("Text/Plain; charset=utf-8"), "a", b"hi").unwrap(),
            "text/plain"
        );
        assert_eq!(
            disposition("plan \"v2\".pdf"),
            "attachment; filename=\"plan _v2_.pdf\"; filename*=UTF-8''plan%20%22v2%22.pdf"
        );
    }
}
