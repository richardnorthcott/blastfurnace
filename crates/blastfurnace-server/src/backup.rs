// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Backups that can be read only with a key of their own.
//!
//! A backup is a folder: the database under the backup key, the files that
//! were encrypted already (attachments and logs, whose keys are in the
//! database), and `manifest.json`, which lists every file with its hash and
//! is authenticated with the backup key. It is made while the server runs.
//! The backup key never goes on the same disk unless asked, and never in
//! the same folder.
//!
//! Not in it: memory and Library vaults kept as plain files, TLS
//! certificates, uploads that weren't finished, and search indexes.

use crate::keys::{self, For, Key, Place};
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";

#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The server that made it.
    pub version: String,
    pub made_at: i64,
    /// Which backup key opens it, not the key.
    pub key: String,
    pub events: i64,
    pub files: Vec<Entry>,
    /// HMAC-SHA256 with the backup key over everything above.
    #[serde(default)]
    pub mac: String,
}

impl Manifest {
    fn sum(&self, key: &Key) -> Result<Hmac<Sha256>> {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&key[..])
            .map_err(|_| anyhow::anyhow!("bad key"))?;
        m.update(b"blastfurnace-backup-v1:");
        m.update(&serde_json::to_vec(&json!([
            self.format,
            self.version,
            self.made_at,
            self.key,
            self.events,
            self.files
        ]))?);
        Ok(m)
    }
}

/// Small databases of the server's own clients (connectors, integrations
/// and apps), whose keys are in the main one: `(path, key)`.
fn side_databases(s: &Store, data: &Path) -> Result<Vec<(String, Key)>> {
    let mut out = vec![];
    for (folder, table) in [
        ("connectors", "srv_connectors"),
        ("integrations", "srv_integrations"),
        ("integrations", "srv_apps"),
    ] {
        let mut st = s
            .conn()
            .prepare(&format!("SELECT id, library_key FROM {table}"))?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, hexed) = row?;
            let rel = format!("{folder}/{id}/library.db");
            let safe = id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !safe || !data.join(&rel).exists() {
                continue;
            }
            let raw = zeroize::Zeroizing::new(hex::decode(hexed).unwrap_or_default());
            if raw.len() == 32 {
                let mut k = Key::default();
                k.copy_from_slice(&raw);
                out.push((rel, k));
            }
        }
    }
    Ok(out)
}

fn literal(key: &Key) -> zeroize::Zeroizing<String> {
    zeroize::Zeroizing::new(format!("\"x'{}'\"", hex::encode(&key[..])))
}

/// Writes the database as it is at this moment to `to`, under `key`. Others
/// go on using it meanwhile.
fn export(c: &Connection, to: &Path, key: &Key) -> Result<()> {
    ensure!(!to.exists(), "{} is there already", to.display());
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    let sql = zeroize::Zeroizing::new(format!(
        "ATTACH DATABASE ?1 AS copy KEY {}",
        literal(key).as_str()
    ));
    c.execute(&sql, [to.to_str().context("a path that isn't text")?])?;
    let done = (|| -> Result<()> {
        c.execute_batch("BEGIN")?;
        c.query_row("SELECT sqlcipher_export('copy')", [], |_| Ok(()))?;
        let v: i64 = c.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
        c.execute_batch(&format!("PRAGMA copy.user_version = {v}; COMMIT"))?;
        Ok(())
    })();
    if done.is_err() {
        let _ = c.execute_batch("ROLLBACK");
    }
    let _ = c.execute_batch("DETACH DATABASE copy");
    done.with_context(|| format!("couldn't copy the database to {}", to.display()))?;
    private(to)
}

fn private(p: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if p.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn hash(p: &Path) -> Result<(u64, String)> {
    let mut f = std::fs::File::open(p)?;
    let (mut h, mut n, mut b) = (Sha256::new(), 0u64, vec![0u8; 1 << 16]);
    loop {
        let got = f.read(&mut b)?;
        if got == 0 {
            return Ok((n, hex::encode(h.finalize())));
        }
        h.update(&b[..got]);
        n += got as u64;
    }
}

/// Every file under `dir/rel`, as paths from `dir`. Links aren't followed.
fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) -> Result<()> {
    let rd = match std::fs::read_dir(dir.join(rel)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for e in rd {
        let e = e?;
        let t = e.file_type()?;
        let name = e.file_name();
        let p = match rel {
            "" => name.to_string_lossy().into_owned(),
            _ => format!("{rel}/{}", name.to_string_lossy()),
        };
        if t.is_dir() {
            walk(dir, &p, out)?;
        } else if t.is_file() {
            out.push(p);
        }
    }
    out.sort();
    Ok(())
}

#[cfg(unix)]
fn disk(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut p = keys::real(p);
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    std::fs::metadata(p).ok().map(|m| m.dev())
}
#[cfg(not(unix))]
fn disk(_: &Path) -> Option<u64> {
    None
}

/// Refuses a backup key that would be lost, or stolen, with the backup.
fn apart(data: &Path, to: &Path, key: &Place, same_disk: bool) -> Result<()> {
    ensure!(
        *key != Place::Data,
        "db.key opens the server's own database; give the backup a key of its own"
    );
    let Some(file) = key.plain_file(data) else {
        return Ok(());
    };
    ensure!(
        !key.inside(data, to) && !key.inside(data, data),
        "keep the backup key out of the backup's folder and the server's data folder: whoever copies the folder would have both"
    );
    ensure!(
        same_disk || disk(&file).is_none() || disk(&file) != disk(to),
        "the backup key would be on the same disk as the backup. Keep it elsewhere (keychain, a cloud key service, another disk), or add --same-disk"
    );
    Ok(())
}

pub struct Made {
    pub folder: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

/// Makes a backup in a new folder under `to`.
pub fn make(
    data: &Path,
    asked: Option<&str>,
    to: &Path,
    key_at: &Place,
    same_disk: bool,
) -> Result<Made> {
    ensure!(
        !keys::real(to).starts_with(keys::real(data)),
        "a backup inside the data folder is lost with it"
    );
    apart(data, to, key_at, same_disk)?;
    let key = keys::read(For::Backup, key_at)
        .context("couldn't read the backup key (make one with `backup new-key`)")?;
    let own = keys::read(For::Server(data), &keys::place(data, asked)?)?;
    ensure!(
        key != own,
        "that is the server's own key; give the backup a key of its own"
    );
    let s = keys::open(data, asked)?;
    crate::db::migrate(&s)?;
    let made_at = now_ms();
    let name = format!(
        "blastfurnace-{}",
        blastfurnace_proto::time::rfc3339_secs(made_at)
            .context("no time")?
            .replace([':', '-'], "")
    );
    let folder = to.join(&name);
    ensure!(!folder.exists(), "{} is there already", folder.display());
    // Under another name until it is whole.
    let part = to.join(format!(".{name}.part"));
    std::fs::create_dir_all(&part)?;
    private(&part)?;
    let made = (|| -> Result<Made> {
        export(s.conn(), &part.join(keys::DB), &key)?;
        for (rel, k) in side_databases(&s, data)? {
            let c = Connection::open(data.join(&rel))?;
            c.execute_batch(&format!("PRAGMA key = {};", literal(&k).as_str()))?;
            c.execute_batch("PRAGMA busy_timeout = 5000;")?;
            export(&c, &part.join(&rel), &k)?;
        }
        // Encrypted already, each under a key in the database.
        let mut rels = vec![];
        walk(data, "attachments/blobs", &mut rels)?;
        walk(data, "logs", &mut rels)?;
        for rel in &rels {
            let dest = part.join(rel);
            if let Some(d) = dest.parent() {
                std::fs::create_dir_all(d)?;
            }
            match std::fs::copy(data.join(rel), &dest) {
                Ok(_) => {}
                // Removed since: the server goes on working meanwhile.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("couldn't copy {rel}")),
            }
        }
        let mut all = vec![];
        walk(&part, "", &mut all)?;
        let mut m = Manifest {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").into(),
            made_at,
            key: keys::fingerprint(&key),
            events: s.last_seq()?,
            files: vec![],
            mac: String::new(),
        };
        for path in all {
            let (size, sha256) = hash(&part.join(&path))?;
            m.files.push(Entry { path, size, sha256 });
        }
        m.mac = hex::encode(m.sum(&key)?.finalize().into_bytes());
        keys::write_private(&part.join(MANIFEST), &serde_json::to_vec_pretty(&m)?)?;
        std::fs::rename(&part, &folder)?;
        Ok(Made {
            folder: folder.clone(),
            files: m.files.len(),
            bytes: m.files.iter().map(|f| f.size).sum(),
        })
    })();
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&part);
    }
    let made = made?;
    s.meta_set("backup_made_at", &made_at.to_string())?;
    crate::db::audit(
        &s,
        "cli",
        "backup_made",
        &json!({"files": made.files, "bytes": made.bytes, "key": key_at.kind()}).to_string(),
    )?;
    Ok(made)
}

/// Reads a backup's list and checks it and every file against it.
fn whole(folder: &Path, key: &Key) -> Result<Manifest> {
    let text = std::fs::read(folder.join(MANIFEST))
        .with_context(|| format!("{} isn't a backup", folder.display()))?;
    let m: Manifest = serde_json::from_slice(&text).context("the backup's list is damaged")?;
    ensure!(m.format == FORMAT, "a newer Blastfurnace made this backup");
    ensure!(
        m.key == keys::fingerprint(key),
        "this backup was made with another key ({})",
        m.key
    );
    m.sum(key)?
        .verify_slice(&hex::decode(&m.mac).unwrap_or_default())
        .map_err(|_| anyhow::anyhow!("the backup's list was changed"))?;
    let mut there = vec![];
    walk(folder, "", &mut there)?;
    there.retain(|p| p != MANIFEST);
    for f in &m.files {
        let (size, sha) =
            hash(&folder.join(&f.path)).with_context(|| format!("{} is missing", f.path))?;
        ensure!(
            size == f.size && sha == f.sha256,
            "{} is damaged or was changed",
            f.path
        );
    }
    ensure!(
        there.len() == m.files.len(),
        "there are files in the backup that aren't on its list"
    );
    Ok(m)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub made_at: i64,
    pub files: usize,
    pub events: u64,
    pub audit_entries: i64,
    pub attachments: i64,
}

fn check(s: &Store, folder: &Path, m: &Manifest) -> Result<Checked> {
    let sound: String = s
        .conn()
        .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    ensure!(sound == "ok", "the database is damaged: {sound}");
    let mut st = s.conn().prepare("PRAGMA cipher_integrity_check")?;
    let bad: Option<String> = st.query_row([], |r| r.get(0)).optional()?;
    ensure!(
        bad.is_none(),
        "the database is damaged: {}",
        bad.unwrap_or_default()
    );
    let log = s.verify_log()?;
    if let Some(seq) = log.first_bad {
        bail!(
            "{} events don't match their signatures, first number {seq}",
            log.bad
        );
    }
    ensure!(s.last_seq()? >= m.events, "events are missing from the log");
    let audit_entries = crate::db::verify_audit(s)?;
    let mut st = s.conn().prepare("SELECT name FROM srv_att_blobs")?;
    let mut attachments = 0;
    for name in st.query_map([], |r| r.get::<_, String>(0))? {
        let name = name?;
        ensure!(
            folder.join("attachments/blobs").join(&name).exists(),
            "an attachment is missing ({})",
            &name[..12.min(name.len())]
        );
        attachments += 1;
    }
    Ok(Checked {
        made_at: m.made_at,
        files: m.files.len(),
        events: log.events,
        audit_entries,
        attachments,
    })
}

/// Checks that a backup can be restored: every file against the list, then
/// a copy of the database opened, its pages, every event's signature and
/// the audit log's chain. The backup itself isn't changed.
pub fn verify(folder: &Path, key: &Key) -> Result<Checked> {
    let m = whole(folder, key)?;
    let tmp = Scratch::new()?;
    let db = tmp.0.join(keys::DB);
    std::fs::copy(folder.join(keys::DB), &db)?;
    check(&Store::open(&db, key)?, folder, &m)
}

/// Notes on the running server that its backup was checked.
pub fn note_checked(s: &Store, c: &Checked) -> Result<()> {
    s.meta_set("backup_checked_at", &now_ms().to_string())?;
    s.meta_set("backup_checked_made_at", &c.made_at.to_string())?;
    crate::db::audit(
        s,
        "cli",
        "backup_checked",
        &json!({"made_at": c.made_at, "events": c.events}).to_string(),
    )
}

/// Restores a backup into an empty data folder, under a server key kept at
/// `place` (a new one unless there is a key there).
pub fn restore(folder: &Path, key: &Key, data: &Path, place: &Place) -> Result<Checked> {
    let empty = match std::fs::read_dir(data) {
        Ok(mut d) => d.all(|e| {
            // A key put there first is fine.
            e.is_ok_and(|e| e.file_name() == "db.key")
        }),
        Err(_) => true,
    };
    ensure!(
        empty,
        "{} isn't empty; restore into a new folder",
        data.display()
    );
    let m = whole(folder, key)?;
    std::fs::create_dir_all(data)?;
    private(data)?;
    let own = match keys::read(For::Server(data), place) {
        Ok(k) => k,
        Err(_) => {
            let k = keys::new_key();
            keys::write(For::Server(data), place, &k)?;
            k
        }
    };
    ensure!(
        own != *key,
        "that is the backup's key; give the server a key of its own"
    );
    {
        let tmp = Scratch::new()?;
        let db = tmp.0.join(keys::DB);
        std::fs::copy(folder.join(keys::DB), &db)?;
        export(Store::open(&db, key)?.conn(), &data.join(keys::DB), &own)?;
    }
    for f in &m.files {
        if f.path == keys::DB {
            continue;
        }
        // The list is authenticated; a path that leaves the folder isn't ours.
        ensure!(
            Path::new(&f.path)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
            "bad path in the backup's list"
        );
        let to = data.join(&f.path);
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::copy(folder.join(&f.path), &to)?;
        private(&to)?;
    }
    keys::remember(data, place)?;
    let s = Store::open(&data.join(keys::DB), &own)?;
    let c = check(&s, data, &m)?;
    crate::db::migrate(&s)?;
    crate::db::audit(
        &s,
        "cli",
        "backup_restored",
        &json!({"made_at": c.made_at}).to_string(),
    )?;
    Ok(c)
}

/// What the dashboard shows about backups made with `backup`.
pub(crate) fn status(s: &Store) -> Result<serde_json::Value> {
    let at = |k: &str| -> Result<Option<i64>> { Ok(s.meta_get(k)?.and_then(|v| v.parse().ok())) };
    Ok(json!({"made_at": at("backup_made_at")?, "checked_at": at("backup_checked_at")?}))
}

/// A folder only this account can read, removed after.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(blastfurnace_proto::new_id("bfb"));
        std::fs::create_dir(&p)?;
        private(&p)?;
        Ok(Self(p))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
