// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Blastfurnace client core.
//!
//! Holds the device's secret key and an encrypted replica of the spaces the
//! account belongs to. Every change is signed here, queued in an outbox (so
//! the app works offline), sent to the host, and comes back in the host's
//! order through sync, where its signature is checked again like everyone
//! else's.
//!
//! Apps talk to it with JSON actions (`{"action": "feed", ...}`), the same
//! surface the CLI and agents use, so a feature added here reaches every
//! client.

mod access;
pub mod acp;
pub mod actions;
mod ai_lend;
pub mod apphelp;
mod attach;
mod avatars;
pub mod capability;
mod cards;
mod chat;
mod checks;
mod coderabbit_cli;
mod commissions;
mod communities;
pub mod devicetrust;
mod diff;
pub mod discover;
mod docs;
mod e2ee;
mod everyday;
pub mod git_server;
pub mod imessage;
pub mod isolation;
pub mod jj;
pub mod jobs;
mod keys;
pub mod locks;
pub mod logs;
pub mod machines;
mod mail_asks;
pub mod mcp;
mod moderation;
mod needs;
mod net;
mod newer;
mod onboarding;
mod progress;
mod projects;
mod reach;
mod readsync;
pub mod sandbox;
mod scheduled;
pub mod search;
pub mod secrets;
mod signoffs;
pub mod skills;
pub mod terminal;
mod timework;
pub mod tools;
pub mod transcripts;
pub mod uimap;
mod versions;
mod voice;
pub mod worktree;

use anyhow::{anyhow, bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_proto::{b64, unb64, DeviceKey, Event, Op, Signed};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use actions::ACTIONS;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub server: String,
    pub token: String,
    pub account: String,
    pub handle: String,
    pub name: String,
    pub device: String,
    #[serde(default)]
    pub admin: bool,
}

/// Features this client core understands, each with its version. When the
/// server lacks one, apps hide what needs it (see the `capabilities` action).
pub const CLIENT_FEATURES: &[(&str, u32)] = &[
    ("access.areas", 1),
    ("accounts.hidden", 1),
    ("acp", 1),
    ("admin.health", 1),
    ("admin.keys", 1),
    ("admin.logs", 1),
    ("admin.settings", 1),
    ("admin.upkeep", 1),
    ("agent_transcripts", 1),
    ("agents.outside", 1),
    ("agents.secret_requests", 1),
    ("ai.complete", 1),
    ("ai.lend", 1),
    ("ai.providers", 2),
    ("anchoring", 1),
    ("anchoring.export", 1),
    ("anchoring.hierarchical", 1),
    ("anchoring.multi_provider", 1),
    ("anchoring.receipts", 1),
    ("anchoring.switches", 1),
    ("anchoring.verification", 1),
    ("approvals.clients", 1),
    ("apps", 1),
    ("apps.commands", 1),
    ("apps.mentions", 1),
    ("apps.queue", 1),
    ("audit", 1),
    ("automod", 1),
    ("avatars", 1),
    ("basecamp", 1),
    ("bellows", 1),
    ("bellows.digest", 1),
    ("bellows.when_build", 1),
    ("boosts", 1),
    ("branching", 1),
    ("budgets", 1),
    ("calendar", 1),
    ("calendar.bookings", 1),
    ("calendar.events", 1),
    ("calendar.free", 1),
    ("calendar.resources", 1),
    ("calendar.subjects", 1),
    ("cards", 1),
    ("cards.links", 1),
    ("carriers", 1),
    ("categories", 1),
    ("changes", 1),
    ("channels", 1),
    ("channels.inbound", 1),
    ("code_workspace", 1),
    ("coderabbit", 1),
    ("coderabbit.cli", 1),
    ("comments", 1),
    ("commissions", 1),
    ("community", 1),
    ("community.directory", 2),
    ("community.templates", 1),
    ("counter", 1),
    ("counter.mail", 1),
    ("counter.reports", 1),
    ("counter.sdk", 1),
    ("counter.sla", 1),
    ("counter.widget", 1),
    ("daily_reports", 1),
    ("daily_reports.basecamp", 1),
    ("dashboard", 1),
    ("devices.log", 1),
    ("devices.verify", 1),
    ("dht", 1),
    ("discovery.names", 1),
    ("docs", 1),
    ("e2ee", 1),
    ("e2ee.high_security", 1),
    ("emoji", 1),
    ("epics", 1),
    ("events.rsvp", 1),
    ("federation", 2),
    ("fields", 1),
    ("files", 1),
    ("files.attachments", 2),
    ("files.browse", 1),
    ("floor", 1),
    ("flux", 1),
    ("folders", 1),
    ("forecourt", 1),
    ("forge_webhooks", 1),
    ("forge.auto_merge", 1),
    ("forge.gitcafe", 1),
    ("forge.merge", 2),
    ("forge.priority", 1),
    ("forge.queue", 1),
    ("forge.radicle", 1),
    ("forge.releases", 1),
    ("forge.review", 1),
    ("forge.stacks", 1),
    ("forge.swarms", 1),
    ("forge.tasks", 1),
    ("forge.write", 1),
    ("forms", 1),
    ("gauges", 1),
    ("goals", 1),
    ("hills", 1),
    ("hosting", 1),
    ("hub", 2),
    ("integrations", 1),
    ("integrations.events", 1),
    ("invites", 2),
    ("isolation", 1),
    ("keywords", 1),
    ("library", 1),
    ("lists", 1),
    ("logs", 1),
    ("machines.jobs", 1),
    ("machines.search", 1),
    ("mail", 2),
    ("mail.asks", 1),
    ("mcp", 1),
    ("mcp.changes", 1),
    ("mcp.remote", 1),
    ("meetings", 1),
    ("memory", 1),
    ("moderation", 1),
    ("mute", 1),
    ("needs", 1),
    ("nodes", 1),
    ("noise", 1),
    ("pairing", 1),
    ("pins", 1),
    ("pins.mine", 1),
    ("polls", 1),
    ("portfolios", 1),
    ("posts", 1),
    ("quotas", 1),
    ("reach", 1),
    ("readstate", 1),
    ("receipts", 1),
    ("recurring", 1),
    ("reminders", 2),
    ("rest.writes", 1),
    ("roles", 1),
    ("routing", 1),
    ("run.chat", 1),
    ("run.checks", 1),
    ("run.diff", 1),
    ("runs", 1),
    ("sandboxes", 1),
    ("saved", 2),
    ("scheduled", 3),
    ("scheduled.repeat", 1),
    ("scim", 1),
    ("search", 2),
    ("server.hidden", 1),
    ("signin.code", 1),
    ("signin.email", 1),
    ("signin.mfa", 1),
    ("signin.passkey", 1),
    ("signin.sso", 1),
    ("signoffs", 1),
    ("signup.git", 1),
    ("skills", 1),
    ("slack", 1),
    ("smelter", 2),
    ("sms.send", 2),
    ("space_export", 1),
    ("space_hooks", 1),
    ("space_hooks.dash0", 1),
    ("space_hooks.frontierstack", 1),
    ("spend", 1),
    ("sprints", 1),
    ("sprints.schedule", 1),
    ("status", 1),
    ("t3code", 1),
    ("tasks", 1),
    ("tasks.dependencies", 1),
    ("tasks.lists", 1),
    ("tasks.numbers", 1),
    ("tasks.subtask_rules", 1),
    ("tasks.triage", 1),
    ("tasks.versions", 1),
    ("tasks.views", 1),
    ("teams", 1),
    ("terminals", 1),
    ("time", 2),
    ("tongs", 1),
    ("tongs.kintone", 1),
    ("tools", 1),
    ("tools_down", 1),
    ("translate", 2),
    ("unfurl", 1),
    ("usergroups", 1),
    ("view", 2),
    ("voice", 2),
    ("voice.sfu", 1),
    ("voice.stage", 1),
    ("weld", 1),
    ("workflows", 2),
    ("workflows.bellows", 1),
    ("workflows.forms", 1),
    ("workflows.owner_check", 1),
    ("workflows.simulate", 1),
    ("workflows.standing", 1),
    ("workload", 1),
    ("worktrees", 1),
];

/// This client core's capabilities.
pub fn client_capabilities() -> blastfurnace_proto::capabilities::Capabilities {
    blastfurnace_proto::capabilities::Capabilities::new(
        concat!("blastfurnace-client/", env!("CARGO_PKG_VERSION")),
        CLIENT_FEATURES.iter().copied(),
    )
}

pub struct Client {
    dir: PathBuf,
    /// The library key, kept to derive the search index's own key.
    key: zeroize::Zeroizing<[u8; 32]>,
    index: Mutex<Option<blastfurnace_search::SearchIndex>>,
    store: Mutex<Store>,
    sync_lock: Mutex<()>,
    http: reqwest::blocking::Client,
    /// The way requests take when it isn't the session's own address.
    pub(crate) route: Mutex<Option<reach::Route>>,
    /// Set for one call when the person has seen the firewall's warning and
    /// chosen to send anyway (warn mode only).
    pub(crate) allow_secrets: Mutex<bool>,
    /// When the second lock was last opened (or used), if it's open.
    pub(crate) unlocked_at: Mutex<Option<std::time::Instant>>,
    /// MLS state for end-to-end encrypted spaces, loaded on first use.
    pub(crate) mls: Mutex<Option<e2ee::Mls>>,
    /// Leaves of encrypted groups whose credential was checked against the
    /// key their device has in the directory, by a hash of all three.
    pub(crate) good_leaves: Mutex<std::collections::HashSet<[u8; 32]>>,
    /// Searches from other machines that this one took (feature
    /// `machines.search`).
    pub(crate) machine_asks: Mutex<machines::Held>,
    /// Which Claude account this machine uses, as a tag, and when asked.
    pub(crate) claude_tag: Mutex<Option<(std::time::Instant, Option<String>)>>,
    /// Values given to agents' runs here, taken out of whatever leaves this
    /// device, and the requests this person was shown (feature
    /// `agents.secret_requests`).
    pub(crate) secrets: Mutex<secrets::Kept>,
    /// Set when this client runs inside a server (a connector's `/mcp`):
    /// then nothing may name a path on that machine (see
    /// [`capability::local_only`]).
    server_side: std::sync::atomic::AtomicBool,
    /// Makes this client an older one, in tests: for an op it isn't to know,
    /// answers whether it knows the kind (and not some member of it).
    #[cfg(test)]
    pub(crate) older: Mutex<Option<Older>>,
}

/// See [`Client::older`].
#[cfg(test)]
pub(crate) type Older = fn(&Value) -> Option<bool>;

const OUTBOX: &str = "CREATE TABLE IF NOT EXISTS outbox(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT
);";

impl Client {
    /// Open the local library in `dir` with its 256-bit key (kept by the app
    /// in the Keychain).
    pub fn open(dir: &Path, key: &[u8; 32]) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let store = Store::open(&dir.join("library.db"), key)?;
        store.conn().execute_batch(OUTBOX)?;
        store.conn().execute_batch(readsync::SCHEMA)?;
        store.conn().execute_batch(e2ee::SCHEMA)?;
        store.conn().execute_batch(keys::SCHEMA)?;
        // An event of an encrypted space waits in the outbox as written;
        // `sealed` is the copy sealed for sending (feature `e2ee`).
        let has_sealed: bool = store.conn().query_row(
            "SELECT count(*) FROM pragma_table_info('outbox') WHERE name = 'sealed'",
            [],
            |r| r.get::<_, i64>(0),
        )? > 0;
        if !has_sealed {
            store
                .conn()
                .execute_batch("ALTER TABLE outbox ADD COLUMN sealed TEXT;")?;
        }
        let http = reqwest::blocking::Client::builder()
            .user_agent(concat!("Blastfurnace/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(net::patient(std::time::Duration::from_secs(10)))
            .timeout(net::patient(std::time::Duration::from_secs(80)))
            .https_only(false)
            // A server doesn't send this device's requests elsewhere, say
            // to a program on this computer.
            .redirect(reqwest::redirect::Policy::custom(|a| {
                let same = a
                    .previous()
                    .last()
                    .is_some_and(|p| p.origin() == a.url().origin());
                match same && a.previous().len() < 5 {
                    true => a.follow(),
                    false => a.error("the server redirects to another address"),
                }
            }))
            .build()?;
        Ok(Self {
            dir: dir.to_path_buf(),
            key: zeroize::Zeroizing::new(*key),
            index: Mutex::new(None),
            store: Mutex::new(store),
            sync_lock: Mutex::new(()),
            http,
            allow_secrets: Mutex::new(false),
            unlocked_at: Mutex::new(None),
            mls: Mutex::new(None),
            good_leaves: Default::default(),
            machine_asks: Default::default(),
            claude_tag: Default::default(),
            route: Default::default(),
            secrets: Default::default(),
            server_side: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            older: Mutex::new(None),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn with_store<T>(&self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let mut s = self
            .store
            .lock()
            .map_err(|_| anyhow!("library lock poisoned"))?;
        f(&mut s)
    }

    pub fn session(&self) -> Result<Option<Session>> {
        self.with_store(|s| {
            Ok(s.meta_get("session")?
                .map(|j| serde_json::from_str(&j))
                .transpose()?)
        })
    }

    pub(crate) fn require_session(&self) -> Result<Session> {
        self.session()?
            .ok_or_else(|| anyhow!("signed_out: sign in first"))
    }

    /// Takes on a session and device key made elsewhere: the server does
    /// this for a connector (Claude or ChatGPT) it signs in as a person.
    pub fn adopt(&self, sess: &Session, device_key: &DeviceKey) -> Result<()> {
        self.with_store(|s| {
            s.meta_set("device_key", &b64(&device_key.to_secret_bytes()))?;
            s.meta_set("session", &serde_json::to_string(sess)?)?;
            Ok(())
        })
    }

    /// Replaces the session (a fresh token, say), keeping the device key.
    pub fn adopt_session(&self, sess: &Session) -> Result<()> {
        self.with_store(|s| s.meta_set("session", &serde_json::to_string(sess)?))
    }

    /// This device's key, made on first use and kept in the encrypted library.
    pub(crate) fn device_key(&self) -> Result<DeviceKey> {
        self.with_store(|s| match s.meta_get("device_key")? {
            Some(k) => DeviceKey::from_secret_bytes(&unb64(&k)?),
            None => {
                let k = DeviceKey::generate();
                s.meta_set("device_key", &b64(&k.to_secret_bytes()))?;
                Ok(k)
            }
        })
    }

    /// Sign an op as this device and queue it. Returns the event id.
    pub(crate) fn submit(&self, space: &str, mut op: Op) -> Result<String> {
        let sess = self.require_session()?;
        secrets::scrub_op(self, &mut op)?;
        self.firewall(space, &mut op)?;
        op.validate()?;
        if op.sealable() && self.seal_needed(space)? {
            ensure!(
                self.e2ee_allowed(),
                "e2ee: this space is end-to-end encrypted and this library can't hold its keys"
            );
        }
        let key = self.device_key()?;
        let ev: Signed = Event::new(space, &sess.account, &sess.device, op).sign(&key);
        let id = ev.id.clone();
        self.with_store(|s| {
            s.conn().execute(
                "INSERT INTO outbox(id, space, json, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![
                    id,
                    space,
                    serde_json::to_string(&ev)?,
                    blastfurnace_proto::now_ms()
                ],
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    /// Checks an op before it is signed, and takes known secrets out.
    pub(crate) fn clean(&self, space: &str, op: &mut Op) -> Result<()> {
        secrets::scrub_op(self, op)?;
        self.firewall(space, op)?;
        op.validate()
    }

    /// Sign an op as this device, dated `ts`, without queueing it: a
    /// scheduled message the server keeps until then (feature `scheduled`).
    pub(crate) fn sign_at(&self, space: &str, mut op: Op, ts: i64) -> Result<Signed> {
        let sess = self.require_session()?;
        ensure!(
            !self.seal_needed(space)?,
            "invalid: an end-to-end encrypted space can't schedule; its server can't hold your words"
        );
        self.clean(space, &mut op)?;
        let key = self.device_key()?;
        let mut ev = Event::new(space, &sess.account, &sess.device, op);
        ev.ts = ts;
        Ok(ev.sign(&key))
    }

    /// The team's firewall policy, as the server last said (asked at most every
    /// five minutes; the strictest setting until it has answered).
    pub fn firewall_policy(&self) -> blastfurnace_proto::firewall::Policy {
        let cached: Option<(i64, blastfurnace_proto::firewall::Policy)> = self
            .with_store(|s| s.meta_get("firewall_policy"))
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str(&v).ok());
        let fresh = cached
            .as_ref()
            .is_some_and(|(at, _)| blastfurnace_proto::now_ms() - at < 300_000);
        if !fresh {
            if let Ok(sess) = self.require_session() {
                if let Ok(v) = self.get(&sess, "/v1/firewall", std::time::Duration::from_secs(10)) {
                    if let Ok(p) = serde_json::from_value::<blastfurnace_proto::firewall::Policy>(v)
                    {
                        let _ = self.with_store(|s| {
                            s.meta_set(
                                "firewall_policy",
                                &serde_json::to_string(&(blastfurnace_proto::now_ms(), &p))?,
                            )
                        });
                        return p;
                    }
                }
            }
        }
        cached.map(|c| c.1).unwrap_or_default()
    }

    /// Checks an op for secrets before it's signed: refuses it, redacts it
    /// or (warn mode) asks the person to confirm, as the team's policy says.
    fn firewall(&self, space: &str, op: &mut Op) -> Result<()> {
        use blastfurnace_proto::firewall::{describe, Mode};
        if op.secrets().is_empty() {
            return Ok(());
        }
        let p = self.firewall_policy();
        if p.exempt_dms {
            let people_only = self.with_store(|s| {
                let kind: Option<String> =
                    s.conn().query_row("SELECT kind FROM spaces WHERE id = ?1", [space], |r| r.get(0)).ok();
                let agents: i64 = s.conn().query_row(
                    "SELECT count(*) FROM members m JOIN accounts a ON a.id = m.account WHERE m.space = ?1 AND a.agent = 1",
                    [space],
                    |r| r.get(0),
                )?;
                Ok(kind.as_deref() == Some("dm") && agents == 0)
            })?;
            if people_only {
                return Ok(());
            }
        }
        let found = op.secrets();
        match p.mode {
            Mode::Off => Ok(()),
            Mode::Redact => {
                op.redact_secrets();
                Ok(())
            }
            Mode::Warn
                if *self
                    .allow_secrets
                    .lock()
                    .map_err(|_| anyhow::anyhow!("lock"))? =>
            {
                Ok(())
            }
            Mode::Warn => bail!(
                "secret: this has {} in it. Send it anyway only if you mean to share it",
                describe(&found)
            ),
            Mode::Block => bail!(
                "secret: this has {} in it; take it out, or keep it in a direct message",
                describe(&found)
            ),
        }
    }

    /// Whether events with words in `space` must be sealed: it is an
    /// encrypted space, or one this device just made encrypted.
    pub(crate) fn seal_needed(&self, space: &str) -> Result<bool> {
        self.with_store(|s| {
            Ok(s.space_e2ee(space)?.unwrap_or(false)
                || s.meta_get(&format!("e2ee_space:{space}"))?.is_some())
        })
    }

    /// Run one JSON action. See `actions.rs` for the list.
    /// Marks this client as running inside a server, on its behalf
    /// (connectors). From then on every action or parameter that reads or
    /// writes the local file system is refused. It can't be turned off.
    pub fn set_server_side(&self) {
        self.server_side
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_server_side(&self) -> bool {
        self.server_side.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn call(&self, req: &Value) -> Result<Value> {
        actions::dispatch(self, req)
    }

    /// The envelope apps and the CLI use: `{"ok": true, "result": …}` or
    /// `{"ok": false, "error": "…", "code": "…"}`. Error codes: signed_out,
    /// offline, locked, forbidden, not_found, invalid, reauth_required
    /// (call `reauthenticate`, then retry), setup_required (the server
    /// needs its setup token), server_too_old and app_too_old (one side
    /// needs updating; `needs` names the feature where there is one).
    pub fn call_json(&self, input: &str) -> String {
        let out = match serde_json::from_str::<Value>(input) {
            Ok(req) => match self.call(&req) {
                Ok(v) => json!({ "ok": true, "result": v }),
                Err(e) => error_json(&e),
            },
            Err(e) => {
                json!({ "ok": false, "error": format!("bad request: {e}"), "code": "invalid" })
            }
        };
        out.to_string()
    }

    pub(crate) fn pending_count(&self) -> Result<(i64, i64)> {
        self.with_store(|s| {
            Ok(s.conn().query_row(
                "SELECT count(*) FILTER (WHERE error IS NULL), count(*) FILTER (WHERE error IS NOT NULL) FROM outbox",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
    }

    /// Forget the session and the device key. With `wipe`, delete the library.
    pub(crate) fn sign_out_local(&self, wipe: bool) -> Result<()> {
        self.with_store(|s| {
            s.meta_delete("session")?;
            s.meta_delete(blastfurnace_engine::TOOLS_DOWN_KEY)?;
            // Notification text, from encrypted spaces too.
            s.meta_delete(crate::net::KEPT_NOTES)?;
            s.meta_delete(crate::access::KEY)?;
            if wipe {
                s.meta_delete("device_key")?;
                let mut tables = Store::space_tables();
                tables.extend(["outbox", "accounts", "devices", "mls_kv", "e2ee_sent"]);
                for t in tables {
                    s.conn().execute(&format!("DELETE FROM {t}"), [])?;
                }
                for k in [
                    "cursor",
                    "directory_version",
                    "hidden_accounts",
                    "last_sync",
                    "mls_sig_pub",
                    "e2ee_upkeep_at",
                ] {
                    s.meta_delete(k)?;
                }
                s.conn().execute(
                    "DELETE FROM meta WHERE k LIKE 'e2ee\\_%' ESCAPE '\\' AND k != 'e2ee_off'
                        OR k LIKE 'replay:%' OR k LIKE 'left:%'",
                    [],
                )?;
                s.conn().execute_batch("VACUUM;").ok();
            }
            Ok(())
        })?;
        if wipe {
            if let Ok(mut m) = self.mls.lock() {
                *m = None;
            }
        }
        Ok(())
    }
}

pub fn error_json(e: &anyhow::Error) -> Value {
    let msg = e.to_string();
    let (code, text) = if let Some(rest) = msg.strip_prefix("signed_out: ") {
        ("signed_out", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("offline: ") {
        ("offline", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("locked: ") {
        ("locked", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("secret: ") {
        ("secret", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("reauth_required: ") {
        // Sensitive admin work: `reauthenticate` with the password, then retry.
        ("reauth_required", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("mfa_required: ") {
        // Signing in or reauthenticating: send the second factor's code too.
        ("mfa_required", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("mfa_setup_required: ") {
        // An admin on a server that requires it: turn a second factor on.
        ("mfa_setup_required", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("setup_required: ") {
        // A server without an admin yet: register with its setup token.
        ("setup_required", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("confirm: ") {
        // A card button that needs the person's yes first (cards.rs).
        ("confirm", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("server_too_old: ") {
        ("server_too_old", rest.to_string())
    } else if let Some(rest) = msg.strip_prefix("app_too_old: ") {
        ("app_too_old", rest.to_string())
    } else if msg.starts_with("too old: ") {
        // No protocol version in common (`capabilities::negotiate`).
        ("server_too_old", msg.clone())
    } else if msg.starts_with("too new: ") {
        ("app_too_old", msg.clone())
    } else if msg.starts_with("forbidden") {
        (
            "forbidden",
            msg.trim_start_matches("forbidden: ").to_string(),
        )
    } else if msg.starts_with("not found") || msg.starts_with("no such") {
        ("not_found", msg.clone())
    } else {
        ("invalid", msg.clone())
    };
    let mut out = json!({ "ok": false, "error": text, "code": code });
    // Exactly what `worktree_remove` would lose.
    if let Some(w) = e.downcast_ref::<worktree::WouldLose>() {
        out["lost"] = w.lost.clone();
    }
    // Which feature the server is too old for.
    if let Some(t) = e.downcast_ref::<needs::ServerTooOld>() {
        out["needs"] = json!(t.missing);
    }
    out
}

/// Accept `https://` anywhere and `http://` only for this machine, so a
/// password never crosses a network in the clear.
pub fn normalize_server(url: &str) -> Result<String> {
    let mut u = url.trim().trim_end_matches('/').to_string();
    ensure!(!u.is_empty(), "enter the server's address");
    if !u.contains("://") {
        let host = u.split(['/', ':']).next().unwrap_or("");
        let local = matches!(host, "localhost" | "127.0.0.1" | "[") || u.starts_with("[::1]");
        u = format!("{}://{u}", if local { "http" } else { "https" });
    }
    let (scheme, rest) = u.split_once("://").context("bad address")?;
    let host = rest.split('/').next().unwrap_or("");
    let host_only = if host.starts_with('[') {
        host.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or("")
    };
    match scheme {
        "https" => {}
        "http" if matches!(host_only, "localhost" | "127.0.0.1" | "::1") => {}
        "http" => bail!("use https:// for a server on another machine"),
        _ => bail!("the address must start with https://"),
    }
    Ok(u)
}

#[cfg(test)]
mod apps_tests;
#[cfg(test)]
mod attach_tests;
#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod forge_flow_tests;
#[cfg(test)]
mod generated_docs;
#[cfg(test)]
mod integrations_tests;
#[cfg(test)]
mod local_paths_tests;
#[cfg(test)]
mod skills_tests;
#[cfg(test)]
mod smelter_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_access;
#[cfg(test)]
mod tests_acp;
#[cfg(test)]
mod tests_ai_lend;
#[cfg(test)]
mod tests_avatars;
#[cfg(test)]
mod tests_bfproof;
#[cfg(test)]
mod tests_bookings;
#[cfg(test)]
mod tests_calendar_events;
#[cfg(test)]
mod tests_calendar_personal;
#[cfg(test)]
mod tests_checks;
#[cfg(test)]
mod tests_client_approvals;
#[cfg(test)]
mod tests_commissions;
#[cfg(test)]
mod tests_connectors;
#[cfg(test)]
mod tests_counter;
#[cfg(test)]
mod tests_daily_reports;
#[cfg(test)]
mod tests_dashboard;
#[cfg(test)]
mod tests_devicelog;
#[cfg(test)]
mod tests_docs;
#[cfg(test)]
mod tests_e2ee;
#[cfg(test)]
mod tests_floor;
#[cfg(test)]
mod tests_flux;
#[cfg(test)]
mod tests_frontierstack;
#[cfg(test)]
mod tests_gitcafe;
#[cfg(test)]
mod tests_hidden;
#[cfg(test)]
mod tests_imessage;
#[cfg(test)]
mod tests_integration_events;
#[cfg(all(test, unix))]
mod tests_jobs;
#[cfg(test)]
mod tests_kintone;
#[cfg(test)]
mod tests_linear;
#[cfg(test)]
mod tests_machines;
#[cfg(test)]
mod tests_mail;
#[cfg(test)]
mod tests_mail_asks;
#[cfg(test)]
mod tests_needs;
#[cfg(test)]
mod tests_newer;
#[cfg(test)]
mod tests_noise;
#[cfg(test)]
mod tests_onboarding;
#[cfg(test)]
mod tests_parity;
#[cfg(test)]
mod tests_parity2;
#[cfg(test)]
mod tests_prheat;
#[cfg(test)]
mod tests_progress;
#[cfg(test)]
mod tests_projects;
#[cfg(test)]
mod tests_reach;
#[cfg(test)]
mod tests_roles;
#[cfg(test)]
mod tests_routing;
#[cfg(test)]
mod tests_sandboxes;
#[cfg(test)]
mod tests_scheduled;
#[cfg(test)]
mod tests_scion;
#[cfg(test)]
mod tests_secrets;
#[cfg(test)]
mod tests_security;
#[cfg(test)]
mod tests_sharepoint;
#[cfg(test)]
mod tests_signoffs;
#[cfg(test)]
mod tests_sso;
#[cfg(test)]
mod tests_standing;
#[cfg(test)]
mod tests_teams;
#[cfg(all(test, unix))]
mod tests_terminals;
#[cfg(test)]
mod tests_time;
#[cfg(test)]
mod tests_tools_down;
#[cfg(test)]
mod tests_unlisted;
#[cfg(test)]
mod tests_upgrade_050;
#[cfg(test)]
mod tests_upkeep;
#[cfg(test)]
mod tests_versions;
#[cfg(test)]
mod tests_voice;
#[cfg(test)]
mod transcripts_tests;
