// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first server admin. Registering first makes nobody an admin: a
//! fresh server waits for setup, which needs access to its machine.
//!
//! Two ways, both local:
//!
//! - `blastfurnace-server admin create --handle me` on the server's
//!   machine, with its data folder (whoever can read `db.key` owns the
//!   server anyway).
//! - The **setup token**: at each start while setup is waiting, the server
//!   makes a random single-use token (`bfsetup_…`), prints it on its own
//!   console and log, and writes it to `setup-token` (mode 0600) in the
//!   data folder. Registering with it (`setup_token`, or as the `invite`
//!   for apps from before setup existed) makes that account the admin. It
//!   lasts 24 hours; a restart or `blastfurnace-server setup-token` makes
//!   a new one. It is kept only as a hash, compared in constant time, and
//!   used up in the same transaction that makes the account, so of two
//!   racing uses one wins.
//!
//! Until then registration is refused to everyone else (`setup_required`),
//! the capability document says `"setup": {"needed": true}`, and the
//! server listens on loopback only (`main.rs`): Tailscale, `--https-listen`
//! and a non-loopback `--listen` start once setup is done, without a
//! restart. Loopback alone isn't trusted to mean "this machine's owner"
//! (a reverse proxy or another account on a shared machine connects from
//! there too), so the token is still needed.
//!
//! Who is a server admin lives in the server's own `srv_accounts`, not in
//! the event log, so this rule is the server's, not the engine's.

use crate::db;
use anyhow::{bail, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_setup(
    id INTEGER PRIMARY KEY CHECK (id = 1),
    hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
"#;

/// Setup tokens start with this.
pub const TOKEN_PREFIX: &str = "bfsetup_";
/// How long a setup token lasts.
pub const TOKEN_TTL_MS: i64 = 24 * 3_600_000;
/// The token's file in the data folder.
pub const FILE: &str = "setup-token";

/// What a refused registration says before setup.
pub const REFUSED: &str = "setup_required: this server isn't set up yet. On its machine, run \
`blastfurnace-server admin create --handle <you>`, or register with the setup token from the \
file setup-token in its data folder";

pub fn migrate(s: &Store) -> Result<()> {
    s.conn().execute_batch(SCHEMA)?;
    Ok(())
}

/// Whether the server still waits for its first admin.
pub fn needed(s: &Store) -> Result<bool> {
    let any: Option<i64> = s
        .conn()
        .query_row(
            "SELECT 1 FROM srv_accounts WHERE admin = 1 AND disabled = 0 AND id != 'a_furnace' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(any.is_none())
}

/// A new setup token (any earlier one stops working), valid for a day.
pub fn issue_at(s: &Store, now: i64) -> Result<String> {
    issue_for(s, now, TOKEN_TTL_MS)
}

/// [`issue_at`], valid for `ttl` milliseconds.
pub fn issue_for(s: &Store, now: i64, ttl: i64) -> Result<String> {
    let token = format!("{TOKEN_PREFIX}{}", db::random_token());
    s.conn().execute(
        "INSERT INTO srv_setup(id, hash, created_at, expires_at) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET hash = excluded.hash, created_at = excluded.created_at,
           expires_at = excluded.expires_at",
        params![crate::sessions::sha(&token), now, now + ttl],
    )?;
    Ok(token)
}

/// Whether `token` would work now, without using it up.
pub fn valid_at(s: &Store, token: &str, now: i64) -> Result<bool> {
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT hash, expires_at FROM srv_setup WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let given = crate::sessions::sha(token.trim());
    Ok(row.is_some_and(|(hash, expires)| {
        expires > now
            && bool::from(subtle::ConstantTimeEq::ct_eq(
                given.as_bytes(),
                hash.as_bytes(),
            ))
    }))
}

pub fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Writes the token to `setup-token` in `dir`, readable only by its owner.
pub fn write_file(dir: &Path, token: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = file(dir);
    let tmp = dir.join(format!(".{FILE}.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(format!("{token}\n").as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Checks a setup token and uses it up, in the caller's transaction. Of
/// two uses at once, one wins: the row goes only if it still holds the hash.
pub fn take_at(s: &Store, token: &str, now: i64) -> Result<()> {
    let row: Option<(String, i64)> = s
        .conn()
        .query_row(
            "SELECT hash, expires_at FROM srv_setup WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let given = crate::sessions::sha(token.trim());
    let Some((hash, expires)) = row else {
        bail!("forbidden: setup_required: that setup token was used or has expired; run `blastfurnace-server setup-token` on the server's machine for a new one");
    };
    let same: bool = subtle::ConstantTimeEq::ct_eq(given.as_bytes(), hash.as_bytes()).into();
    if !same {
        bail!("forbidden: setup_required: that isn't this server's setup token");
    }
    if expires <= now {
        bail!("forbidden: setup_required: that setup token has expired; restart the server or run `blastfurnace-server setup-token` for a new one");
    }
    let n = s
        .conn()
        .execute("DELETE FROM srv_setup WHERE id = 1 AND hash = ?1", [&hash])?;
    if n != 1 {
        bail!("forbidden: setup_required: that setup token was just used");
    }
    Ok(())
}

/// Setup is done: no token any more, nor its file.
pub fn finish(s: &Store, dir: Option<&Path>) -> Result<()> {
    s.conn().execute("DELETE FROM srv_setup", [])?;
    if let Some(d) = dir {
        let _ = std::fs::remove_file(file(d));
    }
    Ok(())
}

/// The capability document's `setup` member.
pub fn well_known(needed: bool) -> Value {
    if needed {
        json!({
            "needed": true,
            "message": "This server isn't set up yet. Its owner finishes setup on its machine: \
                        `blastfurnace-server admin create`, or registering with the setup token \
                        from the file setup-token in its data folder.",
        })
    } else {
        json!({"needed": false})
    }
}

/// At start, while setup waits: a new token, printed on the console (not
/// kept in the in-app log) and written to the data folder.
pub fn announce(srv: &crate::Server) -> Result<()> {
    if !srv.setup_needed() {
        return Ok(());
    }
    if crate::hosting::hosted() {
        // Whoever made the team has its link; a restart keeps it working.
        // It isn't printed: the main server shows it.
        let Some(d) = &srv.config.data_dir else {
            return Ok(());
        };
        let have = std::fs::read_to_string(file(d)).unwrap_or_default();
        if !srv.with_store(|s| valid_at(s, &have, now_ms()))? {
            let ttl = crate::hosting::LINK_DAYS * crate::sessions::DAY;
            write_file(d, &srv.with_store(|s| issue_for(s, now_ms(), ttl))?)?;
        }
        return Ok(());
    }
    let token = srv.with_store(|s| issue_at(s, now_ms()))?;
    crate::report!(
        "setup: this server has no admin yet, so it listens on loopback only and refuses registration"
    );
    let file = match &srv.config.data_dir {
        Some(d) => Some(write_file(d, &token)?),
        None => None,
    };
    // The token itself goes to the console only.
    eprintln!("setup: setup token (single use, valid 24 hours): {token}");
    match file {
        Some(f) => crate::report!(
            "setup: the token is also in {} (readable only by this account). Finish with \
             `blastfurnace register server=<this server> handle=<you> setup_token=<token>`, or run \
             `blastfurnace-server admin create --handle <you>`; Tailscale and other listeners start then",
            f.display()
        ),
        None => crate::report!("setup: finish by registering with the token above"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("t.db"), &[1u8; 32]).unwrap();
        db::migrate(&s).unwrap();
        (d, s)
    }

    #[test]
    fn a_token_works_once_until_it_expires() {
        let (_d, s) = store();
        assert!(needed(&s).unwrap());
        let t0 = 1_000_000;
        let t = issue_at(&s, t0).unwrap();
        assert!(t.starts_with(TOKEN_PREFIX));
        assert!(take_at(&s, "bfsetup_not-it", t0).is_err());
        assert!(take_at(&s, &t, t0 + TOKEN_TTL_MS).is_err(), "expired");
        let t = issue_at(&s, t0).unwrap();
        let t2 = issue_at(&s, t0).unwrap();
        assert!(take_at(&s, &t, t0).is_err(), "a newer token replaces it");
        take_at(&s, &t2, t0 + 1).unwrap();
        assert!(take_at(&s, &t2, t0 + 2).is_err(), "single use");
    }

    #[test]
    fn racing_uses_one_wins() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::open(&d.path().join("t.db"), &[1u8; 32]).unwrap();
        let srv = crate::Server::new(
            store,
            crate::Config {
                name: "t".into(),
                open_registration: true,
                public_url: String::new(),
                memory_vault: None,
                library_vault: None,
                signpost: false,
                signpost_keys: vec![],
                data_dir: None,
                dht_peers: vec![],
            },
        )
        .unwrap();
        let t = srv.with_store(|s| issue_at(s, now_ms())).unwrap();
        let wins: usize = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|_| sc.spawn(|| srv.with_store(|s| take_at(s, &t, now_ms())).is_ok()))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap() as usize).sum()
        });
        assert_eq!(wins, 1);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = write_file(d.path(), "bfsetup_example").unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap().trim(),
            "bfsetup_example"
        );
        // Written again (a restart): still 0600, new content.
        write_file(d.path(), "bfsetup_again").unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap().trim(), "bfsetup_again");
    }

    fn fresh_server(dir: &Path) -> crate::Shared {
        let store = Store::open(&dir.join("t.db"), &[1u8; 32]).unwrap();
        crate::Server::new(
            store,
            crate::Config {
                name: "t".into(),
                open_registration: true,
                public_url: String::new(),
                memory_vault: None,
                library_vault: None,
                signpost: false,
                signpost_keys: vec![],
                data_dir: Some(dir.to_path_buf()),
                dht_peers: vec![],
            },
        )
        .unwrap()
    }

    #[test]
    fn the_first_start_writes_a_token_that_registers() {
        let d = tempfile::tempdir().unwrap();
        let srv = fresh_server(d.path());
        assert!(srv.setup_needed());
        announce(&srv).unwrap();
        let t = std::fs::read_to_string(file(d.path())).unwrap();
        let t = t.trim();
        assert!(t.starts_with(TOKEN_PREFIX));
        srv.with_store(|s| take_at(s, t, now_ms())).unwrap();
        // Setup done: the file goes, and a later start announces nothing.
        srv.with_store(|s| {
            db::create_account(s, "boss", "", Some("a long test password"), true, false)?;
            Ok(())
        })
        .unwrap();
        srv.mark_setup_done();
        assert!(!file(d.path()).exists());
        announce(&srv).unwrap();
        assert!(!file(d.path()).exists());
    }

    /// Before setup only the loopback stand-in answers; once an admin
    /// exists it stops and the waiting listeners start, with no restart.
    #[test]
    fn waiting_listeners_start_after_setup() {
        let d = tempfile::tempdir().unwrap();
        let srv = fresh_server(d.path());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let stand_in = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let stand_in_port = stand_in.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<u16>();
        let later: crate::Later = Box::pin(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(l.local_addr().unwrap().port()).unwrap();
            vec![(l, None)]
        });
        let s2 = srv.clone();
        rt.spawn(async move {
            let _ = crate::serve_staged(s2, vec![], vec![(stand_in, None)], Some(later)).await;
        });
        let get = |port: u16| {
            reqwest::blocking::Client::new()
                .get(format!("http://127.0.0.1:{port}/.well-known/blastfurnace"))
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .ok()
                .and_then(|r| r.json::<Value>().ok())
        };
        let hello = get(stand_in_port).expect("the stand-in answers");
        assert_eq!(hello["setup"]["needed"], true, "{hello}");
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "nothing else listens before setup"
        );

        // `blastfurnace-server admin create` beside the running server.
        srv.with_store(|s| {
            db::create_account(s, "boss", "", Some("a long test password"), true, false)?;
            Ok(())
        })
        .unwrap();
        let port = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the waiting listener starts");
        let hello = get(port).expect("it answers");
        assert_eq!(hello["setup"]["needed"], false, "{hello}");
        let mut gone = false;
        for _ in 0..50 {
            if get(stand_in_port).is_none() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(gone, "the stand-in stops");
        rt.shutdown_timeout(std::time::Duration::from_secs(2));
    }

    #[test]
    fn an_admin_ends_setup() {
        let (_d, s) = store();
        db::create_account(
            &s,
            "someone",
            "",
            Some("a long test password"),
            false,
            false,
        )
        .unwrap();
        assert!(
            needed(&s).unwrap(),
            "an account that isn't an admin doesn't"
        );
        db::create_account(&s, "boss", "", Some("a long test password"), true, false).unwrap();
        assert!(!needed(&s).unwrap());
    }
}
