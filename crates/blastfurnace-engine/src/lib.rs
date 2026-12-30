// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The Blastfurnace engine.
//!
//! One SQLite database, always encrypted with SQLCipher (AES-256, a raw
//! 256-bit key the caller keeps in the Keychain or a key file). The same
//! engine runs on the host server, which orders events, and on every client
//! replica, which applies the host's events in the same order, so every copy
//! computes the same comment paths, bumps and branches.

mod activity;
mod apply;
mod attach;
mod checks;
mod commissions;
mod docs;
mod floor;
pub mod ical;
pub mod kept;
pub mod memory;
mod noise;
mod origin;
mod plan;
mod progress;
mod projects;
mod query;
mod roles;
mod schema;
mod signoffs;
mod tools_down;
mod tracking;
mod versions;
mod views;

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::{AccountInfo, DeviceInfo, PublicDeviceKey, Signed};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub use activity::*;
pub use apply::{Applied, Mode};
pub use attach::Attached;
pub use checks::{CheckInput, CheckOut, ChecksSummary, RunChecks, Signer};
pub use commissions::*;
pub use docs::*;
pub use floor::*;
pub use noise::{Noise, NOISE_BOTS_KEY, NOISE_KEY};
pub use origin::Brought;
pub use plan::*;
pub use progress::*;
pub use projects::*;
pub use query::*;
pub use roles::{EmojiInfo, ModEntry, PollInfo, RoleInfo};
pub use signoffs::{
    SignoffInfo, SignoffNews, SignoffPerson, SignoffQuery, SignoffRound, SignoffRule,
};
pub use tools_down::*;
pub use tracking::*;
pub use versions::*;
pub use views::*;

pub struct Store {
    pub(crate) conn: Connection,
}

fn key_pragma(key: &[u8; 32]) -> zeroize::Zeroizing<String> {
    zeroize::Zeroizing::new(format!("\"x'{}'\"", hex::encode(key)))
}

impl Store {
    /// Open (or create) the database at `path` with a 256-bit key. Errors
    /// starting "locked:" mean the key is wrong.
    pub fn open(path: &Path, key: &[u8; 32]) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn, key)
    }

    /// An encrypted in-memory database, for tests.
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, &[7u8; 32])
    }

    fn init(conn: Connection, key: &[u8; 32]) -> Result<Self> {
        conn.execute_batch("PRAGMA cipher_log_level = NONE;").ok();
        conn.execute_batch(&format!("PRAGMA key = {};", key_pragma(key).as_str()))?;
        let cipher: Option<String> = conn
            .query_row("PRAGMA cipher_version", [], |r| r.get(0))
            .optional()?;
        ensure!(
            cipher.is_some(),
            "this build of SQLite has no encryption; refusing to store data in the clear"
        );
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|_| {
            anyhow::anyhow!("locked: the database key is wrong, or the file is damaged")
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON; PRAGMA busy_timeout = 5000;",
        )?;
        let s = Self { conn };
        schema::migrate(&s.conn)?;
        s.conn
            .execute_batch("CREATE TEMP TABLE IF NOT EXISTS lent_runs(run TEXT PRIMARY KEY);")?;
        Ok(s)
    }

    /// Lets a guest ask for this one new run: the server has checked that
    /// someone lends them their own AI for it, naming them. Kept only while
    /// this store is open, and used up by the run.
    pub fn lend_run(&self, run: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO temp.lent_runs(run) VALUES (?1)",
            [run],
        )?;
        Ok(())
    }

    /// Re-encrypt the database under a new key.
    pub fn rekey(&self, key: &[u8; 32]) -> Result<()> {
        self.conn
            .execute_batch(&format!("PRAGMA rekey = {};", key_pragma(key).as_str()))?;
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn meta_get(&self, k: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0))
            .optional()?)
    }

    pub fn meta_set(&self, k: &str, v: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![k, v],
        )?;
        Ok(())
    }

    pub fn meta_delete(&self, k: &str) -> Result<()> {
        self.conn.execute("DELETE FROM meta WHERE k = ?1", [k])?;
        Ok(())
    }

    // ---- Directory: accounts and devices ----

    pub fn upsert_account(&self, a: &AccountInfo) -> Result<()> {
        blastfurnace_proto::check_id(&a.id)?;
        ensure!(
            valid_handle(&a.handle) || valid_remote_handle(&a.handle),
            "bad handle"
        );
        // A picture's name that isn't one is dropped, not stored.
        let avatar = a
            .avatar
            .as_deref()
            .filter(|h| blastfurnace_proto::avatar::valid_hash(h));
        self.conn.execute(
            "INSERT INTO accounts(id, handle, name, agent, avatar) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET handle = excluded.handle, name = excluded.name, agent = excluded.agent,
                                           avatar = excluded.avatar",
            params![a.id, a.handle.to_lowercase(), a.name, a.agent, avatar],
        )?;
        Ok(())
    }

    pub fn account(&self, id: &str) -> Result<Option<AccountInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, handle, name, agent, avatar FROM accounts WHERE id = ?1",
                [id],
                |r| {
                    Ok(AccountInfo {
                        id: r.get(0)?,
                        handle: r.get(1)?,
                        name: r.get(2)?,
                        agent: r.get(3)?,
                        avatar: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn account_by_handle(&self, handle: &str) -> Result<Option<AccountInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, handle, name, agent, avatar FROM accounts WHERE handle = ?1",
                [handle.trim_start_matches('@').to_lowercase()],
                |r| {
                    Ok(AccountInfo {
                        id: r.get(0)?,
                        handle: r.get(1)?,
                        name: r.get(2)?,
                        agent: r.get(3)?,
                        avatar: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn accounts(&self) -> Result<Vec<AccountInfo>> {
        let mut st = self
            .conn
            .prepare("SELECT id, handle, name, agent, avatar FROM accounts ORDER BY handle")?;
        let rows = st.query_map([], |r| {
            Ok(AccountInfo {
                id: r.get(0)?,
                handle: r.get(1)?,
                name: r.get(2)?,
                agent: r.get(3)?,
                avatar: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn upsert_device(&self, d: &DeviceInfo) -> Result<()> {
        let pk = PublicDeviceKey::from_b64(&d.public)?;
        ensure!(pk.id() == d.id, "device id does not match its key");
        // A device's key can never move to another account, and a revoked
        // device stays revoked.
        if let Some(existing) = self.device(&d.id)? {
            ensure!(
                existing.account == d.account,
                "device belongs to another account"
            );
        }
        self.conn.execute(
            "INSERT INTO devices(id, account, public, name, revoked) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, revoked = max(devices.revoked, excluded.revoked)",
            params![d.id, d.account, d.public, d.name, d.revoked],
        )?;
        Ok(())
    }

    pub fn device(&self, id: &str) -> Result<Option<DeviceInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, account, public, name, revoked FROM devices WHERE id = ?1",
                [id],
                |r| {
                    Ok(DeviceInfo {
                        id: r.get(0)?,
                        account: r.get(1)?,
                        public: r.get(2)?,
                        name: r.get(3)?,
                        revoked: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn devices_of(&self, account: &str) -> Result<Vec<DeviceInfo>> {
        let mut st = self.conn.prepare(
            "SELECT id, account, public, name, revoked FROM devices WHERE account = ?1 ORDER BY id",
        )?;
        let rows = st.query_map([account], |r| {
            Ok(DeviceInfo {
                id: r.get(0)?,
                account: r.get(1)?,
                public: r.get(2)?,
                name: r.get(3)?,
                revoked: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Check an event's signature against the device directory: the device
    /// must exist, belong to the author and not be revoked.
    pub fn verify(&self, s: &Signed) -> Result<()> {
        self.verify_by(s, false)
    }

    /// [`Store::verify`]; `revoked`: a device revoked since will do, for an
    /// event that was verified before it was.
    pub(crate) fn verify_by(&self, s: &Signed, revoked: bool) -> Result<()> {
        let Some(d) = self.device(&s.event.device)? else {
            bail!("unknown device {}", s.event.device);
        };
        ensure!(
            d.account == s.event.author,
            "device does not belong to the author"
        );
        ensure!(revoked || !d.revoked, "device has been revoked");
        s.verify(&PublicDeviceKey::from_b64(&d.public)?)
    }

    /// Highest sequence number applied.
    pub fn last_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT coalesce(max(seq), 0) FROM events", [], |r| r.get(0))?)
    }

    pub fn has_event(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM events WHERE id = ?1", [id], |r| {
                r.get::<_, i64>(0)
            })?
            > 0)
    }

    /// Checks the signature of every event in the log, from its author's
    /// device as registered here. For a restored copy: it takes a while on
    /// a long log.
    pub fn verify_log(&self) -> Result<LogCheck> {
        let mut st = self
            .conn
            .prepare("SELECT seq, json, redacted FROM events ORDER BY seq")?;
        let mut rows = st.query([])?;
        let mut out = LogCheck::default();
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            out.events += 1;
            // The signature no longer covers what is left of it.
            if r.get(2)? {
                out.erased += 1;
                continue;
            }
            let ok = serde_json::from_str::<Signed>(r.get_ref(1)?.as_str()?)
                .map_err(anyhow::Error::from)
                .and_then(|s| self.verify_by(&s, true));
            if ok.is_err() {
                out.bad += 1;
                out.first_bad.get_or_insert(seq);
            }
        }
        Ok(out)
    }

    /// Events in spaces `account` belongs to, after `since`, oldest first.
    pub fn events_for(&self, account: &str, since: i64, limit: i64) -> Result<Vec<LogEntry>> {
        // Space by space, each from its own index and no further than the
        // limit: one query over all of them walks the whole log for
        // someone in quiet spaces.
        let spaces: Vec<String> = self
            .conn
            .prepare("SELECT space FROM members WHERE account = ?1")?
            .query_map([account], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        // The events that removed them, so their replica knows.
        let mut seqs: Vec<i64> = self
            .conn
            .prepare(
                "SELECT seq FROM events
                 WHERE kind IN ('member_set', 'member_remove') AND kind = 'member_remove'
                   AND json_extract(json, '$.event.op.account') = ?1 AND seq > ?2
                 ORDER BY seq LIMIT ?3",
            )?
            .query_map(params![account, since, limit], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut st = self.conn.prepare(
            "SELECT seq FROM events WHERE space = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        for space in &spaces {
            for seq in st.query_map(params![space, since, limit], |r| r.get(0))? {
                seqs.push(seq?);
            }
        }
        seqs.sort_unstable();
        seqs.dedup();
        seqs.truncate(limit.max(0) as usize);
        let mut st = self.conn.prepare(
            "SELECT e.seq, e.json, e.redacted,
                    (SELECT d.json FROM events d WHERE d.id = e.redacted_by) FROM events e
             WHERE e.seq = ?1",
        )?;
        let mut out = Vec::with_capacity(seqs.len());
        for seq in seqs {
            out.extend(collect_log(st.query([seq])?)?);
        }
        Ok(out)
    }

    /// All events of one space after `since` (for a new member's backfill).
    pub fn space_events(&self, space: &str, since: i64, limit: i64) -> Result<Vec<LogEntry>> {
        let mut st = self.conn.prepare(
            "SELECT e.seq, e.json, e.redacted,
                        (SELECT d.json FROM events d WHERE d.id = e.redacted_by)
                 FROM events e WHERE e.space = ?1 AND e.seq > ?2 ORDER BY e.seq LIMIT ?3",
        )?;
        let out = collect_log(st.query(params![space, since, limit])?);
        out
    }
}

/// What [`Store::verify_log`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogCheck {
    pub events: u64,
    /// Erased since by a delete: nothing left to check.
    pub erased: u64,
    pub bad: u64,
    pub first_bad: Option<i64>,
}

/// One entry of the host's log, as it is sent to replicas.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogEntry {
    pub seq: i64,
    pub event: Signed,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted: bool,
    /// On a redacted entry: the signed `delete` that redacted it, which a
    /// replica checks in place of the entry's own signature (spec §4.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redaction: Option<Signed>,
}

fn collect_log(mut rows: rusqlite::Rows<'_>) -> Result<Vec<LogEntry>> {
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let json: String = r.get(1)?;
        let redaction: Option<String> = r.get(3)?;
        let redacted: bool = r.get(2)?;
        out.push(LogEntry {
            seq: r.get(0)?,
            event: serde_json::from_str(&json)?,
            redacted,
            redaction: match redaction {
                Some(j) if redacted => Some(serde_json::from_str(&j)?),
                _ => None,
            },
        });
    }
    Ok(out)
}

/// The handle of an account that lives on another server (federation,
/// spec §14.1): its handle there, `@`, and that server's domain.
pub fn valid_remote_handle(h: &str) -> bool {
    h.split_once('@').is_some_and(|(local, domain)| {
        valid_handle(local) && blastfurnace_proto::federation::valid_domain(domain)
    })
}

pub fn valid_handle(h: &str) -> bool {
    (2..=40).contains(&h.len())
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && h.as_bytes()[0].is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests;

/// An end-to-end encrypted space's MLS state as the log has it (feature
/// `e2ee`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct MlsRoster {
    /// The group's epoch: the number of commits the host has taken.
    pub epoch: u64,
    /// `(device, account)` of every leaf in the group.
    pub devices: Vec<(String, String)>,
    /// Devices in the group whose account left or that were revoked: the
    /// next sealed event waits for a commit that removes them.
    pub leftovers: Vec<String>,
}

impl Store {
    /// Whether a space is end-to-end encrypted (`None`: no such space here).
    pub fn space_e2ee(&self, space: &str) -> Result<Option<bool>> {
        Ok(self
            .conn
            .query_row("SELECT e2ee FROM spaces WHERE id = ?1", [space], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// The MLS roster of an encrypted space.
    pub fn mls_roster(&self, space: &str) -> Result<MlsRoster> {
        let epoch: i64 = self.conn.query_row(
            "SELECT mls_epoch FROM spaces WHERE id = ?1 AND e2ee = 1",
            [space],
            |r| r.get(0),
        )?;
        let mut st = self
            .conn
            .prepare("SELECT device, account FROM mls_roster WHERE space = ?1 ORDER BY device")?;
        let devices = st
            .query_map([space], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(MlsRoster {
            epoch: epoch as u64,
            devices,
            leftovers: apply::roster_leftovers(&self.conn, space)?,
        })
    }
}
