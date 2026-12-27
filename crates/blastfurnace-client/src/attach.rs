// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Files on posts, comments and Library items (feature `files.attachments`):
//! uploading in pieces, attaching with a signed `attach` event,
//! downloading, and listing.

use crate::{Client, Session};
use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_proto::files::sanitize_name;
use blastfurnace_proto::{new_id, Card, FileRef, Op};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Duration;

/// Bytes per request: under the smallest upload limit a server may set (1 MB).
const PIECE: usize = 900 * 1024;

fn path_enc(v: &str) -> String {
    let mut o = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

impl Client {
    /// Sends a file on this device, then finishes it with its SHA-256.
    /// The first piece goes as one small request (every server takes it);
    /// a server that answers `stream: true` then takes the rest in one
    /// streamed request, read from the file as it goes, so nothing is held
    /// whole in memory (a screen recording can be hundreds of MB). Older
    /// servers get pieces under their request limit. Answers `{file}`,
    /// the reference an `attach` event carries.
    pub(crate) fn file_upload(
        &self,
        sess: &Session,
        local: &str,
        name: Option<&str>,
        mime: Option<&str>,
    ) -> Result<Value> {
        crate::secrets::refuse_file(self, local)?;
        let mut f = std::fs::File::open(local).with_context(|| format!("not found: {local}"))?;
        let total = f.metadata()?.len();
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let sha = hex::encode(hasher.finalize());
        f.seek(SeekFrom::Start(0))?;
        let mut buf = vec![0u8; PIECE];
        let mut id: Option<String> = None;
        let mut sent: u64 = 0;
        let mut stream = false;
        let fail = |id: &Option<String>, e: anyhow::Error| -> anyhow::Error {
            if let Some(i) = id {
                let _ = self.delete(sess, &format!("/v1/files/uploads/{i}"));
            }
            e
        };
        loop {
            if stream && sent < total {
                // The rest in one request, straight from the file.
                let i = id.clone().context("no upload")?;
                let mut g = std::fs::File::open(local)?;
                g.seek(SeekFrom::Start(sent))?;
                let left = total - sent;
                let r = self.send(
                    self.http
                        .post(self.url(
                            &sess.server,
                            &format!("/v1/files/uploads/{i}?offset={sent}"),
                        ))
                        .bearer_auth(&sess.token)
                        .header("content-type", "application/octet-stream")
                        .body(reqwest::blocking::Body::sized(g.take(left), left))
                        .timeout(Duration::from_secs(3600)),
                );
                let last = self
                    .on_signed_out(&sess.token, r)
                    .map_err(|e| fail(&id, e))?;
                ensure!(
                    last["size"].as_u64() == Some(total),
                    "the server didn't take the whole file"
                );
                break;
            }
            let mut n = 0;
            while n < PIECE {
                let k = f.read(&mut buf[n..])?;
                if k == 0 {
                    break;
                }
                n += k;
            }
            if n == 0 && id.is_some() {
                break;
            }
            let path = match &id {
                None => "/v1/files/uploads".to_string(),
                Some(i) => format!("/v1/files/uploads/{i}?offset={sent}"),
            };
            let r = self.send(
                self.http
                    .post(self.url(&sess.server, &path))
                    .bearer_auth(&sess.token)
                    .header("content-type", "application/octet-stream")
                    .body(buf[..n].to_vec())
                    .timeout(Duration::from_secs(120)),
            );
            let last = self
                .on_signed_out(&sess.token, r)
                .map_err(|e| fail(&id, e))?;
            id = last["upload"].as_str().map(str::to_string);
            ensure!(id.is_some(), "the server didn't take the upload");
            stream = last["stream"].as_bool().unwrap_or(false);
            if let Some(max) = last["max"].as_u64() {
                if total > max {
                    return Err(fail(
                        &id,
                        anyhow!("too big: a file is at most {max} bytes on this server"),
                    ));
                }
            }
            sent += n as u64;
            if n < PIECE {
                break;
            }
        }
        let id = id.context("nothing was sent")?;
        let name = name
            .map(str::to_string)
            .unwrap_or_else(|| sanitize_name(local));
        self.post_long(
            sess,
            &format!("/v1/files/uploads/{id}/finish"),
            &json!({"sha256": sha, "name": name, "mime": mime}),
            Duration::from_secs(900),
        )
    }

    /// A file's reference from an object, an id (asked of the server) or a
    /// path on this device (uploaded first).
    pub(crate) fn file_ref(&self, sess: &Session, v: &Value) -> Result<FileRef> {
        match v {
            Value::Object(_) => {
                let f: FileRef = serde_json::from_value(v.get("file").unwrap_or(v).clone())
                    .map_err(|e| anyhow!("invalid: file: {e}"))?;
                f.validate().map_err(|e| anyhow!("invalid: {e}"))?;
                Ok(f)
            }
            Value::String(s) if s.starts_with("f_") => {
                let info = self.get(
                    sess,
                    &format!("/v1/files/{}/info", path_enc(s)),
                    Duration::from_secs(30),
                )?;
                Ok(serde_json::from_value(info["file"].clone())?)
            }
            Value::String(_) if self.is_server_side() => bail!(
                "forbidden: files here are f_ ids from an upload (POST /v1/files/uploads) or file objects; a path would name a file on the server's machine"
            ),
            Value::String(local) => {
                let up = self.file_upload(sess, local, None, None)?;
                Ok(serde_json::from_value(up["file"].clone())?)
            }
            _ => bail!("invalid: a file is an object from file_upload, an f_ id, or a path"),
        }
    }

    /// Refuses files for an encrypted space. Asked before anything is
    /// uploaded: the server would hold the file readable until it refused
    /// the event that names it, and a day after.
    pub(crate) fn may_hold_files(&self, space: &str) -> Result<()> {
        ensure!(
            !self.space_is_e2ee(space)?,
            "e2ee: files can't be attached in an end-to-end encrypted space yet (the server would hold them readable); nothing was sent"
        );
        Ok(())
    }

    /// Signs one attach event per file on `target` (a post or comment).
    pub(crate) fn attach_files(
        &self,
        space: &str,
        target: &str,
        files: &[Value],
        on: bool,
    ) -> Result<Vec<Value>> {
        let sess = self.require_session()?;
        if on {
            self.may_hold_files(space)?;
        }
        let mut out = vec![];
        for v in files {
            let file = self.file_ref(&sess, v)?;
            let r = self.submit_now(
                space,
                Op::Attach {
                    target: target.to_string(),
                    file: file.clone(),
                    on,
                },
            )?;
            out.push(json!({"file": file, "event": r["event"], "pending": r["pending"]}));
        }
        Ok(out)
    }

    /// The files given as `files` on a post or comment action, resolved
    /// (and uploaded, for paths) before the post or comment is signed, so
    /// a file that can't be sent stops it.
    pub(crate) fn files_from_request(&self, space: &str, r: &Value) -> Result<Vec<Value>> {
        let given = match r.get("files") {
            None | Some(Value::Null) => return Ok(vec![]),
            Some(Value::Array(a)) => a.clone(),
            Some(v) => vec![v.clone()],
        };
        if !given.is_empty() {
            self.may_hold_files(space)?;
        }
        let sess = self.require_session()?;
        given
            .iter()
            .map(|v| Ok(json!(self.file_ref(&sess, v)?)))
            .collect()
    }

    /// Saves a file to `to` (a file, or a folder to save it in under its
    /// own name). Checks the SHA-256 of a whole file against the server's,
    /// and against `expect` when given (the hash a signed record states):
    /// a mismatch keeps nothing and is an error.
    pub(crate) fn file_download(
        &self,
        sess: &Session,
        id: &str,
        to: &str,
        range: Option<&str>,
        expect: Option<&str>,
        allow_code: bool,
    ) -> Result<Value> {
        if let Some(e) = expect {
            ensure!(
                range.is_none(),
                "invalid: a range can't be checked against a sha256; leave one out"
            );
            ensure!(
                e.len() == 64 && e.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid: sha256 is 64 hex digits"
            );
        }
        let mut rb = self
            .http
            .get(self.url(&sess.server, &format!("/v1/files/{}", path_enc(id))))
            .bearer_auth(&sess.token)
            .timeout(Duration::from_secs(600));
        if let Some(r) = range {
            rb = rb.header("range", r);
        }
        let mut resp = rb
            .send()
            .map_err(|_| anyhow!("offline: can't reach the server"))?;
        let status = resp.status();
        if !status.is_success() {
            let body: Value = resp.json().unwrap_or_else(|_| json!({}));
            let msg = body["error"]
                .as_str()
                .unwrap_or("the server refused")
                .to_string();
            return self.on_signed_out(
                &sess.token,
                Err(match status.as_u16() {
                    401 => anyhow!("signed_out: {}", msg.trim_start_matches("unauthorized: ")),
                    404 => anyhow!("not found: no such file"),
                    416 => anyhow!("invalid: that range is outside the file"),
                    _ => anyhow!("{msg}"),
                }),
            );
        }
        let header = |k: &str| {
            resp.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let sha = header("x-blastfurnace-sha256");
        let content_range = header("content-range");
        let mime = header("content-type");
        let name = header("content-disposition")
            .and_then(|d| {
                d.split("filename*=UTF-8''")
                    .nth(1)
                    .map(|e| percent_decode(e.split(';').next().unwrap_or("")))
            })
            .map(|n| sanitize_name(&n))
            .unwrap_or_else(|| "file".into());
        let mut dest = std::path::PathBuf::from(to);
        if dest.is_dir() {
            dest = dest.join(&name);
        }
        // A file that would run code when opened is saved only when asked
        // for by name, never executable, and marked as downloaded.
        let saved_as = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let runs = blastfurnace_proto::files::runs_code(&name, mime.as_deref().unwrap_or(""))
            .or_else(|| blastfurnace_proto::files::runs_code(&saved_as, ""));
        if let (Some(why), false) = (runs, allow_code) {
            bail!("forbidden: {name} is {why}, which can run code on this computer when opened; send allow_code: true to save it anyway (it is saved as downloaded, not executable)");
        }
        let tmp = dest.with_file_name(format!(
            "{}.part",
            dest.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into())
        ));
        let mut out = std::fs::File::create(&tmp)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            total += n as u64;
        }
        out.sync_all()?;
        drop(out);
        let got = hex::encode(hasher.finalize());
        if let Some(want) = expect {
            if !want.eq_ignore_ascii_case(&got) || status.as_u16() != 200 {
                let _ = std::fs::remove_file(&tmp);
                bail!("invalid: the file's SHA-256 is {got}, not the {want} its record states; it was not kept");
            }
        }
        if status.as_u16() == 200 {
            if let Some(want) = &sha {
                if *want != got {
                    let _ = std::fs::remove_file(&tmp);
                    bail!("the file didn't arrive whole (its SHA-256 differs); try again");
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
        }
        std::fs::rename(&tmp, &dest)?;
        if runs.is_some() {
            quarantine(&dest);
        }
        Ok(json!({
            "runs_code": runs,
            "path": dest.display().to_string(),
            "size": total,
            "sha256": sha,
            "mime": mime,
            "range": content_range,
            "verified": status.as_u16() == 200 && sha.as_deref() == Some(got.as_str()),
        }))
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn s<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("invalid: {k} is required"))
}

/// Runs a file action (`file_upload`, `attach`, `file_download`, `attachments`,
/// `file_info`, `library_file`).
pub(crate) fn action(c: &Client, name: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match name {
        "file_upload" => {
            let target = r["comment"].as_str().or(r["post"].as_str());
            if let Some(t) = target {
                c.may_hold_files(&c.space_of_target(t)?)?;
            }
            let mut up = c.file_upload(
                &sess,
                s(r, "local_file")?,
                r["name"].as_str(),
                r["mime"].as_str(),
            )?;
            if let Some(t) = target {
                let space = c.space_of_target(t)?;
                let done = c.attach_files(&space, t, &[up["file"].clone()], true)?;
                up["attached"] = json!({"target": t, "event": done[0]["event"]});
            }
            Ok(up)
        }
        "attach" => {
            let target = r["target"]
                .as_str()
                .or(r["comment"].as_str())
                .or(r["post"].as_str())
                .ok_or_else(|| anyhow!("invalid: target (a post or comment) is required"))?;
            let space = c.space_of_target(target)?;
            let files: Vec<Value> = match (r.get("files"), r.get("file")) {
                (Some(Value::Array(a)), _) => a.clone(),
                (_, Some(f)) if !f.is_null() => vec![f.clone()],
                _ => bail!("invalid: file is required"),
            };
            let off = r["off"].as_bool().unwrap_or(false) || r["on"].as_bool() == Some(false);
            Ok(json!({"target": target, "files": c.attach_files(&space, target, &files, !off)?}))
        }
        "files_attach" => {
            let target = r["target"]
                .as_str()
                .or(r["comment"].as_str())
                .or(r["post"].as_str())
                .ok_or_else(|| anyhow!("invalid: target (a post or comment) is required"))?;
            let space = c.space_of_target(target)?;
            // Under a comment, it's a reply to it.
            let under: Option<String> = c.with_store(|st| {
                Ok(st
                    .conn()
                    .query_row("SELECT post FROM comments WHERE id = ?1", [target], |r| {
                        r.get(0)
                    })
                    .optional()?)
            })?;
            let copy = r["copy"].as_bool().unwrap_or(false);
            let got = c.post_long(
                &sess,
                &format!("/v1/files/{}/attach", path_enc(s(r, "source")?)),
                &json!({"file": s(r, "file")?, "target": target, "copy": copy}),
                Duration::from_secs(600),
            )?;
            let card: Card = serde_json::from_value(got["card"].clone())
                .context("the server's answer had no card")?;
            card.validate().map_err(|e| anyhow!("invalid: {e}"))?;
            // Only ever a file the server has just kept, never a path here.
            let file: Option<FileRef> = match copy {
                true => Some(
                    serde_json::from_value(got["file"].clone())
                        .context("the server didn't copy the file")?,
                ),
                false => None,
            };
            let url = got["url"].as_str().unwrap_or("");
            let name = card.title.replace(['[', ']'], " ");
            let link = if url.starts_with("https://") {
                format!("[{}]({url})", name.trim())
            } else {
                name.trim().to_string()
            };
            let body = match r["body"].as_str().map(str::trim).filter(|b| !b.is_empty()) {
                Some(b) => format!("{b}\n\n{link}"),
                None => link,
            };
            let comment = new_id("c");
            let mut out = c.submit_now(
                &space,
                Op::CommentCreate {
                    comment: comment.clone(),
                    post: under.clone().unwrap_or_else(|| target.to_string()),
                    parent: under.map(|_| target.to_string()),
                    body,
                    comment_kind: Default::default(),
                    anchor: None,
                    card: Some(card),
                },
            )?;
            out["comment"] = json!(comment);
            if let Some(f) = file {
                out["files"] = json!(c.attach_files(&space, &comment, &[json!(f)], true)?);
            }
            Ok(out)
        }
        "file_download" => {
            let id = s(r, "file")?;
            if r["text"].as_bool().unwrap_or(false) {
                return c.get(
                    &sess,
                    &format!("/v1/files/{}/text", path_enc(id)),
                    Duration::from_secs(60),
                );
            }
            c.file_download(
                &sess,
                id,
                s(r, "to")?,
                r["range"].as_str(),
                r["sha256"].as_str(),
                r["allow_code"].as_bool().unwrap_or(false),
            )
        }
        "attachments" => {
            let mut q = vec![];
            if let Some(sp) = r["space"].as_str() {
                q.push(format!("space={}", path_enc(sp)));
            }
            if let Some(p) = r["post"].as_str() {
                q.push(format!("post={}", path_enc(p)));
            }
            let path = if q.is_empty() {
                "/v1/files/attached".to_string()
            } else {
                format!("/v1/files/attached?{}", q.join("&"))
            };
            c.get(&sess, &path, Duration::from_secs(30))
        }
        "file_info" => c.get(
            &sess,
            &format!("/v1/files/{}/info", path_enc(s(r, "file")?)),
            Duration::from_secs(30),
        ),
        "library_file" => {
            let id = match r.get("file") {
                Some(Value::String(f)) if f.starts_with("f_") => f.clone(),
                Some(v) if !v.is_null() => c.file_ref(&sess, v)?.id,
                _ => match r["local_file"].as_str() {
                    Some(l) => c.file_ref(&sess, &json!(l))?.id,
                    None => bail!("invalid: file or local_file is required"),
                },
            };
            c.post(
                &sess,
                &format!("/v1/files/{}/library", path_enc(&id)),
                &json!({"path": s(r, "path")?, "note": r["note"]}),
            )
        }
        _ => bail!("unknown action {name}"),
    }
}

/// Marks a saved file as downloaded, so macOS checks it (Gatekeeper)
/// before it opens. Elsewhere there is nothing to mark.
fn quarantine(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = std::process::Command::new("/usr/bin/xattr")
            .arg("-w")
            .arg("com.apple.quarantine")
            .arg(format!("0081;{secs:x};Blastfurnace;"))
            .arg(path)
            .status();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
}
