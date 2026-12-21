// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the database key is kept.
//!
//! Whoever has the database and its key can read everything the server can,
//! so the key belongs somewhere the database isn't: the macOS Keychain, a
//! systemd credential, a Docker secret, or wrapped by a cloud key service.
//! `db.key` in the data folder stays the default for trying the server out,
//! and the dashboard says so.
//!
//! A place is written as on the command line ([`Place::parse`]). In order,
//! the server takes: `--db-key`, the key itself in `BLASTFURNACE_DB_KEY`,
//! the place noted in `<data>/key-place` by [`move_key`], then `db.key`.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub type Key = Zeroizing<[u8; 32]>;

pub const DB: &str = "blastfurnace.db";
const NOTE: &str = "key-place";
/// Written before the database is given a new key, removed after.
const NEXT: &str = "key-place.next";
/// How long another program (the Keychain, a cloud tool) may take.
const LIMIT: Duration = Duration::from_secs(60);

/// Which key is meant: some places can hold one of each.
#[derive(Debug, Clone, Copy)]
pub enum For<'a> {
    /// The key of the database in this data folder.
    Server(&'a Path),
    /// The key backups are written with, whichever server's.
    Backup,
}

impl For<'_> {
    fn variable(self) -> &'static str {
        match self {
            Self::Server(_) => "BLASTFURNACE_DB_KEY",
            Self::Backup => "BLASTFURNACE_BACKUP_KEY",
        }
    }

    /// The Keychain item: its service and account. Each data folder has
    /// its own, so two servers don't share a key.
    fn item(self) -> (&'static str, String) {
        match self {
            Self::Server(d) => ("Blastfurnace database key", real(d).display().to_string()),
            Self::Backup => ("Blastfurnace backup key", "backup".into()),
        }
    }

    fn file(self, place: &Place) -> Option<PathBuf> {
        match self {
            Self::Server(d) => place.plain_file(d),
            Self::Backup if *place == Place::Data => None,
            Self::Backup => place.plain_file(Path::new("")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cloud {
    Aws,
    Google,
    Azure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// `db.key` in the data folder.
    Data,
    /// `BLASTFURNACE_DB_KEY` holds the key itself.
    Env,
    File(PathBuf),
    /// The Keychain of the account the server runs as, or the keychain file
    /// named.
    Keychain(Option<PathBuf>),
    /// A credential systemd hands the service, by name.
    Systemd(String),
    /// The key wrapped by a key in a cloud key service, kept in a file.
    Wrapped {
        cloud: Cloud,
        key: String,
        file: PathBuf,
    },
}

fn absolute(p: &str) -> Result<PathBuf> {
    let p = PathBuf::from(p);
    ensure!(
        p.is_absolute(),
        "{} must be a whole path, starting with /",
        p.display()
    );
    Ok(p)
}

impl Place {
    /// `data`, `env`, `file:/path`, `keychain[:/path/to.keychain-db]`,
    /// `systemd[:name]`, or `aws-kms:`, `gcp-kms:` or `azure-kms:` with
    /// `<key id>@/path/to/wrapped`.
    pub fn parse(t: &str) -> Result<Self> {
        let (kind, rest) = t.trim().split_once(':').unwrap_or((t.trim(), ""));
        let wrapped = |cloud| -> Result<Self> {
            let (key, file) = rest
                .rsplit_once('@')
                .context("write it as <key id>@/path/to/wrapped-key")?;
            ensure!(
                !key.is_empty() && !key.starts_with('-') && !key.contains(char::is_whitespace),
                "bad key id"
            );
            Ok(Self::Wrapped {
                cloud,
                key: key.into(),
                file: absolute(file)?,
            })
        };
        Ok(match kind {
            "data" if rest.is_empty() => Self::Data,
            "env" if rest.is_empty() => Self::Env,
            "file" => Self::File(absolute(rest)?),
            "keychain" if rest.is_empty() => Self::Keychain(None),
            "keychain" => Self::Keychain(Some(absolute(rest)?)),
            "systemd" => {
                let name = if rest.is_empty() { "blastfurnace-db-key" } else { rest };
                ensure!(
                    name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                        && !name.starts_with('.'),
                    "bad credential name"
                );
                Self::Systemd(name.into())
            }
            "aws-kms" => wrapped(Cloud::Aws)?,
            "gcp-kms" => wrapped(Cloud::Google)?,
            "azure-kms" => wrapped(Cloud::Azure)?,
            _ => bail!("a key's place is data, env, file:/path, keychain, systemd, aws-kms:, gcp-kms: or azure-kms:, not {t:?}"),
        })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Env => "env",
            Self::File(_) => "file",
            Self::Keychain(_) => "keychain",
            Self::Systemd(_) => "systemd",
            Self::Wrapped {
                cloud: Cloud::Aws, ..
            } => "aws-kms",
            Self::Wrapped {
                cloud: Cloud::Google,
                ..
            } => "gcp-kms",
            Self::Wrapped {
                cloud: Cloud::Azure,
                ..
            } => "azure-kms",
        }
    }

    /// The file the key itself lies in, readable as it is.
    pub fn plain_file(&self, data: &Path) -> Option<PathBuf> {
        match self {
            Self::Data => Some(data.join("db.key")),
            Self::File(p) => Some(p.clone()),
            _ => None,
        }
    }

    /// Whether a copy of `folder` would hold the key as well.
    pub fn inside(&self, data: &Path, folder: &Path) -> bool {
        self.plain_file(data)
            .is_some_and(|p| real(&p).starts_with(real(folder)))
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let k = self.kind();
        match self {
            Self::Data | Self::Env | Self::Keychain(None) => f.write_str(k),
            Self::File(p) | Self::Keychain(Some(p)) => write!(f, "{k}:{}", p.display()),
            Self::Systemd(n) => write!(f, "{k}:{n}"),
            Self::Wrapped { key, file, .. } => write!(f, "{k}:{key}@{}", file.display()),
        }
    }
}

/// `p` without links, as far as it exists.
pub(crate) fn real(p: &Path) -> PathBuf {
    if let Ok(r) = p.canonicalize() {
        return r;
    }
    match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) if d != p && !d.as_os_str().is_empty() => real(d).join(n),
        _ => std::env::current_dir().unwrap_or_default().join(p),
    }
}

/// A key as 32 raw bytes, 64 hex digits or base64.
fn from_text(v: &[u8]) -> Result<Key> {
    let mut key = Key::default();
    if v.len() == 32 {
        key.copy_from_slice(v);
        return Ok(key);
    }
    let t = std::str::from_utf8(v).unwrap_or("").trim();
    let raw = Zeroizing::new(
        hex::decode(t)
            .ok()
            .or_else(|| {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(t).ok()
            })
            .unwrap_or_default(),
    );
    ensure!(
        raw.len() == 32,
        "it must be 32 bytes, as they are, as 64 hex digits or as base64"
    );
    key.copy_from_slice(&raw);
    Ok(key)
}

/// Which key this is, without saying what it is.
pub fn fingerprint(key: &Key) -> String {
    let mut h = Sha256::new();
    h.update(b"blastfurnace-key-fingerprint-v1:");
    h.update(&key[..]);
    hex::encode(&h.finalize()[..8])
}

pub fn new_key() -> Key {
    let mut key = Key::default();
    rand::rngs::OsRng.fill_bytes(&mut key[..]);
    key
}

/// Runs another program with `input` on its standard input, never on its
/// command line, where every program on the machine could read it.
fn run(program: &str, args: &[&str], input: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't start {program}"))?;
    let mut stdin = child.stdin.take().context("no input")?;
    // A tool that quits early closes it; what it said then matters more.
    let _ = stdin.write_all(input);
    drop(stdin);
    let mut out = child.stdout.take().context("no output")?;
    let mut err = child.stderr.take().context("no output")?;
    let out = std::thread::spawn(move || {
        let mut b = Zeroizing::new(Vec::with_capacity(4096));
        let _ = out.by_ref().take(65_536).read_to_end(&mut b);
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = String::new();
        let _ = err.by_ref().take(4096).read_to_string(&mut b);
        b
    });
    let since = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if since.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} didn't answer within {} seconds", LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    ensure!(
        status.success(),
        "{program} failed: {}",
        err.trim().lines().last().unwrap_or("it didn't say why")
    );
    Ok(out)
}

const SECURITY: &str = "/usr/bin/security";

/// `security -i` reads commands from its input: a word in double quotes,
/// with `\` before `"` and `\`.
fn quoted(t: &str) -> Result<String> {
    ensure!(!t.contains(['\n', '\r', '\0']), "bad path");
    Ok(format!(
        "\"{}\"",
        t.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn keychain_read(what: For, chain: Option<&Path>) -> Result<Key> {
    ensure!(cfg!(target_os = "macos"), "the Keychain is macOS only");
    let ((service, account), chain) = (what.item(), chain.map(|c| c.display().to_string()));
    let mut args = vec!["find-generic-password", "-s", service, "-a", &account, "-w"];
    args.extend(chain.as_deref());
    from_text(&run(SECURITY, &args, b"").with_context(|| {
        format!("no key for {account} in the Keychain, or it is locked (a server started at boot needs keychain:/Library/Keychains/System.keychain)")
    })?)
}

fn keychain_write(what: For, chain: Option<&Path>, key: &Key) -> Result<()> {
    ensure!(cfg!(target_os = "macos"), "the Keychain is macOS only");
    let (service, account) = what.item();
    let hexed = Zeroizing::new(hex::encode(&key[..]));
    let line = Zeroizing::new(format!(
        "add-generic-password -s {} -a {} -w {} {}\n",
        quoted(service)?,
        quoted(&account)?,
        hexed.as_str(),
        match chain {
            Some(c) => quoted(&c.display().to_string())?,
            None => String::new(),
        }
    ));
    run(SECURITY, &["-i"], line.as_bytes())?;
    Ok(())
}

fn cloud_read(cloud: &Cloud, id: &str, file: &Path) -> Result<Key> {
    let wrapped = std::fs::read(file)
        .with_context(|| format!("couldn't read the wrapped key {}", file.display()))?;
    let out = match cloud {
        Cloud::Aws => {
            let blob = format!("fileb://{}", file.display());
            run(
                "aws",
                &[
                    "kms",
                    "decrypt",
                    "--key-id",
                    id,
                    "--ciphertext-blob",
                    &blob,
                    "--output",
                    "text",
                    "--query",
                    "Plaintext",
                ],
                b"",
            )?
        }
        Cloud::Google => run(
            "gcloud",
            &[
                "kms",
                "decrypt",
                "--key",
                id,
                "--ciphertext-file=-",
                "--plaintext-file=-",
            ],
            &wrapped,
        )?,
        Cloud::Azure => {
            let v = String::from_utf8(wrapped).context("the wrapped key isn't text")?;
            run(
                "az",
                &[
                    "keyvault",
                    "key",
                    "decrypt",
                    "--id",
                    id,
                    "--algorithm",
                    "RSA-OAEP-256",
                    "--data-type",
                    "base64",
                    "--value",
                    v.trim(),
                    "--query",
                    "result",
                    "--output",
                    "tsv",
                ],
                b"",
            )?
        }
    };
    from_text(&out)
}

/// Wraps the key and keeps what comes back. AWS and Azure take the key only
/// from a file or the command line, so it passes through a file only this
/// account can read, in memory where the system has such a folder.
fn cloud_write(cloud: &Cloud, id: &str, file: &Path, key: &Key) -> Result<()> {
    let wrapped = match cloud {
        Cloud::Google => run(
            "gcloud",
            &[
                "kms",
                "encrypt",
                "--key",
                id,
                "--plaintext-file=-",
                "--ciphertext-file=-",
            ],
            &key[..],
        )?,
        Cloud::Aws => {
            use base64::Engine;
            let t = Passing::new(&key[..])?;
            let plain = format!("fileb://{}", t.0.display());
            let out = run(
                "aws",
                &[
                    "kms",
                    "encrypt",
                    "--key-id",
                    id,
                    "--plaintext",
                    &plain,
                    "--output",
                    "text",
                    "--query",
                    "CiphertextBlob",
                ],
                b"",
            )?;
            Zeroizing::new(
                base64::engine::general_purpose::STANDARD
                    .decode(out.trim_ascii())
                    .context("aws gave no wrapped key")?,
            )
        }
        Cloud::Azure => bail!(
            "az takes a key to wrap only on its command line, where other programs can read it. \
             Wrap it another way, save the base64 result in {}, and start with --db-key",
            file.display()
        ),
    };
    ensure!(!wrapped.is_empty(), "no wrapped key came back");
    write_private(file, &wrapped)
}

struct Passing(PathBuf);

impl Passing {
    fn new(b: &[u8]) -> Result<Self> {
        let shm = Path::new("/dev/shm");
        let dir = match shm.is_dir() {
            true => shm.to_path_buf(),
            false => std::env::temp_dir(),
        };
        let p = dir.join(blastfurnace_proto::new_id("bfk"));
        write_private(&p, b)?;
        Ok(Self(p))
    }
}

impl Drop for Passing {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A new file only this account can read. Never over one that's there.
pub(crate) fn write_private(p: &Path, b: &[u8]) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o
        .open(p)
        .with_context(|| format!("couldn't make {}", p.display()))?;
    f.write_all(b)?;
    f.sync_all()?;
    Ok(())
}

/// Files handed over by Docker, Kubernetes or systemd have the mode those
/// give them; any other must be its owner's alone.
fn check_mode(p: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(p)?.permissions().mode();
        ensure!(
            mode & 0o077 == 0 || p.starts_with("/run/") || p.starts_with("/var/run/"),
            "{} must be readable only by its owner (chmod 600)",
            p.display()
        );
    }
    Ok(())
}

fn read_file(p: &Path) -> Result<Key> {
    check_mode(p)?;
    let v = Zeroizing::new(
        std::fs::read(p).with_context(|| format!("couldn't read the key in {}", p.display()))?,
    );
    from_text(&v).with_context(|| format!("{} is damaged", p.display()))
}

/// The key kept at `place`.
pub fn read(what: For, place: &Place) -> Result<Key> {
    match place {
        Place::Data | Place::File(_) => {
            let p = what
                .file(place)
                .context("a backup key has no place in a data folder")?;
            ensure!(p.exists(), "there is no key at {}", p.display());
            read_file(&p)
        }
        Place::Env => {
            let v = Zeroizing::new(
                std::env::var(what.variable())
                    .with_context(|| format!("{} isn't set", what.variable()))?,
            );
            from_text(v.as_bytes()).with_context(|| format!("{} isn't a key", what.variable()))
        }
        Place::Keychain(c) => keychain_read(what, c.as_deref()),
        Place::Systemd(name) => {
            let dir = std::env::var_os("CREDENTIALS_DIRECTORY").with_context(|| {
                format!("systemd gave no credentials: put LoadCredentialEncrypted={name}:/path in the service, and run other commands with systemd-run and the same setting")
            })?;
            let p = PathBuf::from(dir).join(name);
            let v = Zeroizing::new(
                std::fs::read(&p).with_context(|| format!("systemd gave no credential {name}"))?,
            );
            from_text(&v).with_context(|| format!("the credential {name} isn't a key"))
        }
        Place::Wrapped { cloud, key, file } => cloud_read(cloud, key, file),
    }
}

/// Keeps `key` at `place`, unless it is there already. A different key
/// there is never replaced.
pub fn write(what: For, place: &Place, key: &Key) -> Result<()> {
    if let Ok(there) = read(what, place) {
        ensure!(
            there == *key,
            "there is another key at {place}; move or remove it first"
        );
        return Ok(());
    }
    match place {
        Place::Data | Place::File(_) => write_private(
            &what
                .file(place)
                .context("a backup key has no place in a data folder")?,
            &key[..],
        )?,
        Place::Keychain(c) => keychain_write(what, c.as_deref(), key)?,
        Place::Wrapped {
            cloud,
            key: id,
            file,
        } => cloud_write(cloud, id, file, key)?,
        Place::Env | Place::Systemd(_) => bail!(
            "a program can't put a key at {place} for you. Set it up there yourself (docs/RUNNING.md, Database key), then run this again"
        ),
    }
    ensure!(
        read(what, place)? == *key,
        "the key read back from {place} isn't the one put there"
    );
    Ok(())
}

fn note(data: &Path, name: &str) -> Result<Option<Place>> {
    match std::fs::read_to_string(data.join(name)) {
        Ok(t) => Ok(Some(
            Place::parse(&t).with_context(|| format!("{name} in the data folder"))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("couldn't read {name}")),
    }
}

fn set_note(data: &Path, name: &str, p: &Place) -> Result<()> {
    let tmp = data.join(format!("{name}.new"));
    let _ = std::fs::remove_file(&tmp);
    write_private(&tmp, format!("{p}\n").as_bytes())?;
    std::fs::rename(&tmp, data.join(name))?;
    Ok(())
}

/// Notes where the key is, for the next start.
pub(crate) fn remember(data: &Path, p: &Place) -> Result<()> {
    match p {
        // Nothing to note: found without.
        Place::Data | Place::Env => Ok(()),
        _ => set_note(data, NOTE, p),
    }
}

/// Where this server's key is, from what was asked for and what is noted.
pub fn place(data: &Path, asked: Option<&str>) -> Result<Place> {
    if let Some(a) = asked.filter(|a| !a.trim().is_empty()) {
        return Place::parse(a).context("--db-key");
    }
    if std::env::var_os("BLASTFURNACE_DB_KEY").is_some() {
        return Ok(Place::Env);
    }
    Ok(note(data, NOTE)?.unwrap_or(Place::Data))
}

/// Opens the server's database with the key at its place. Only a new server
/// gets a new key: a missing one is never made up for data that exists.
pub fn open(data: &Path, asked: Option<&str>) -> Result<Store> {
    let place = place(data, asked)?;
    let db = data.join(DB);
    let fresh = !db.exists();
    if fresh && matches!(place, Place::Data | Place::File(_) | Place::Keychain(_)) {
        let missing = match place.plain_file(data) {
            Some(p) => !p.exists(),
            None => read(For::Server(data), &place).is_err(),
        };
        if missing {
            write(For::Server(data), &place, &new_key())?;
            eprintln!(
                "Created a new database key at {}. Back it up: without it the data can't be read.",
                match place.plain_file(data) {
                    Some(p) => p.display().to_string(),
                    None => place.to_string(),
                }
            );
        }
    }
    let opened = read(For::Server(data), &place).and_then(|k| Store::open(&db, &k));
    let store = match (opened, note(data, NEXT)?) {
        (Ok(s), _) => s,
        // A move stopped halfway: the database may have its new key.
        (Err(e), Some(next)) if next != place => {
            let s = read(For::Server(data), &next)
                .and_then(|k| Store::open(&db, &k))
                .map_err(|_| e)?;
            set_note(data, NOTE, &next)?;
            let _ = std::fs::remove_file(data.join(NEXT));
            say(data, &next);
            return Ok(s);
        }
        (Err(e), _) => return Err(e),
    };
    say(data, &place);
    Ok(store)
}

/// For the dashboard.
fn say(data: &Path, p: &Place) {
    crate::admin::set_status("db_key", described(data, p));
}

pub(crate) fn described(data: &Path, p: &Place) -> serde_json::Value {
    let beside = match p {
        // Whoever set it knows where it came from; this process doesn't.
        Place::Env => None,
        _ => Some(p.inside(data, data)),
    };
    serde_json::json!({"place": p.kind(), "beside_database": beside})
}

pub struct Moved {
    pub from: Place,
    pub to: Place,
    pub new_key: bool,
}

/// Moves the key to `to`: writes it there, reads it back, opens the
/// database with it, and only then removes `db.key`. With `change` the
/// database gets a new key as well, so older copies of the old key open
/// only older copies of the database. Needs the server stopped for that.
pub fn move_key(data: &Path, asked: Option<&str>, to: &Place, change: bool) -> Result<Moved> {
    ensure!(
        data.join(DB).exists(),
        "there is no database in {}",
        data.display()
    );
    let from = place(data, asked)?;
    ensure!(
        *to != Place::Env,
        "set BLASTFURNACE_DB_KEY yourself; a program can't"
    );
    ensure!(from != *to, "the key is at {to} already");
    let old = read(For::Server(data), &from)?;
    let store = Store::open(&data.join(DB), &old)?;
    let key = if change { new_key() } else { old.clone() };
    write(For::Server(data), to, &key)?;
    if change {
        // Fails while a server has the database open.
        store
            .conn()
            .query_row("PRAGMA journal_mode = DELETE", [], |r| {
                r.get::<_, String>(0)
            })
            .ok()
            .filter(|m| m == "delete")
            .context("stop the server first: its database is in use")?;
        set_note(data, NEXT, to)?;
        store.rekey(&key)?;
    }
    drop(store);
    let now = read(For::Server(data), to)?;
    let s = Store::open(&data.join(DB), &now)?;
    crate::db::migrate(&s)?;
    set_note(data, NOTE, to)?;
    let _ = std::fs::remove_file(data.join(NEXT));
    if from == Place::Data {
        std::fs::remove_file(data.join("db.key"))?;
    }
    crate::db::audit(
        &s,
        "cli",
        "db_key_moved",
        &serde_json::json!({"from": from.kind(), "to": to.kind(), "new_key": change}).to_string(),
    )?;
    Ok(Moved {
        from,
        to: to.clone(),
        new_key: change,
    })
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
