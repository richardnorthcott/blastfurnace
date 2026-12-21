// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server-only tables: passwords, tokens, invites, the audit chain and forge hooks.
//!
//! They live in the same SQLCipher database as the event log, so they are
//! encrypted at rest with it.

use anyhow::{ensure, Context, Result};
use argon2::password_hash::{
    rand_core::OsRng as PhOsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::Argon2;
use blastfurnace_engine::Store;
use blastfurnace_proto::{
    b64, new_id, now_ms, AccountInfo, DeviceInfo, DeviceKey, PublicDeviceKey,
};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_accounts(
    id TEXT PRIMARY KEY,
    password TEXT,
    admin INTEGER NOT NULL DEFAULT 0,
    disabled INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_tokens(
    hash TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    device TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS srv_tokens_account ON srv_tokens(account);
CREATE TABLE IF NOT EXISTS srv_invites(
    hash TEXT PRIMARY KEY,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_by TEXT
);
CREATE TABLE IF NOT EXISTS srv_audit(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL,
    hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_hooks(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    forge TEXT NOT NULL,
    secret TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_forge_links(
    hook TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    post TEXT NOT NULL,
    sha TEXT,
    PRIMARY KEY(hook, kind, key)
);
CREATE INDEX IF NOT EXISTS srv_forge_links_sha ON srv_forge_links(hook, sha);
CREATE TABLE IF NOT EXISTS srv_cal_events(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    start TEXT NOT NULL,
    end TEXT NOT NULL,
    tz TEXT NOT NULL,
    all_day INTEGER NOT NULL DEFAULT 0,
    location TEXT NOT NULL DEFAULT '',
    notes TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS srv_cal_feeds(
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    url TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    secret TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL,
    last_fetch INTEGER,
    error TEXT
);
CREATE TABLE IF NOT EXISTS srv_cal_cache(
    feed TEXT NOT NULL,
    uid TEXT NOT NULL,
    title TEXT NOT NULL,
    start TEXT NOT NULL,
    end TEXT NOT NULL,
    tz TEXT NOT NULL,
    all_day INTEGER NOT NULL,
    location TEXT NOT NULL,
    PRIMARY KEY(feed, uid, start)
);
"#;

/// Session tokens last 90 days from their last use.
pub const TOKEN_TTL_MS: i64 = 90 * 24 * 3600 * 1000;
pub const BOT_HANDLE: &str = "furnace";

pub fn migrate(s: &Store) -> Result<()> {
    s.conn().execute_batch(SCHEMA)?;
    s.conn().execute_batch(crate::anchor::SCHEMA)?;
    s.conn().execute_batch(crate::chat::SCHEMA)?;
    s.conn().execute_batch(&crate::everyday::schema())?;
    s.conn().execute_batch(crate::scheduled::SCHEMA)?;
    s.conn().execute_batch(crate::unfurl::SCHEMA)?;
    s.conn().execute_batch(crate::dht::SCHEMA)?;
    s.conn().execute_batch(crate::desk::SCHEMA)?;
    s.conn().execute_batch(crate::spend::SCHEMA)?;
    s.conn().execute_batch(crate::budgets::SCHEMA)?;
    s.conn().execute_batch(crate::ai_lend::SCHEMA)?;
    s.conn().execute_batch(crate::workflow::SCHEMA)?;
    s.conn().execute_batch(crate::forms::SCHEMA)?;
    crate::files::migrate(s)?;
    s.conn().execute_batch(crate::tools::SCHEMA)?;
    s.conn().execute_batch(crate::skills::SCHEMA)?;
    s.conn().execute_batch(crate::sandboxes::SCHEMA)?;
    s.conn().execute_batch(crate::isolation::SCHEMA)?;
    s.conn().execute_batch(crate::bellows::SCHEMA)?;
    s.conn().execute_batch(crate::forge_write::SCHEMA)?;
    s.conn().execute_batch(crate::forge_prs::SCHEMA)?;
    s.conn().execute_batch(crate::forge_heat::SCHEMA)?;
    s.conn().execute_batch(crate::forge_flow::SCHEMA)?;
    s.conn().execute_batch(crate::forge_queue::SCHEMA)?;
    s.conn().execute_batch(crate::forge_gitcafe::SCHEMA)?;
    s.conn().execute_batch(crate::forge_releases::SCHEMA)?;
    s.conn().execute_batch(crate::forge_stacks::SCHEMA)?;
    s.conn().execute_batch(crate::readstate::SCHEMA)?;
    s.conn().execute_batch(crate::changes::SCHEMA)?;
    s.conn().execute_batch(crate::mcp::SCHEMA)?;
    s.conn().execute_batch(crate::basecamp::SCHEMA)?;
    s.conn().execute_batch(crate::tongs::SCHEMA)?;
    s.conn().execute_batch(crate::slack::SCHEMA)?;
    s.conn().execute_batch(crate::teams::SCHEMA)?;
    s.conn().execute_batch(crate::flux::SCHEMA)?;
    s.conn().execute_batch(crate::connect::SCHEMA)?;
    s.conn().execute_batch(crate::integrations::SCHEMA)?;
    s.conn().execute_batch(crate::admin::SCHEMA)?;
    s.conn().execute_batch(crate::meetings::SCHEMA)?;
    s.conn().execute_batch(crate::portfolios::SCHEMA)?;
    s.conn().execute_batch(crate::workload::SCHEMA)?;
    s.conn().execute_batch(crate::tuyeres::SCHEMA)?;
    s.conn().execute_batch(crate::radicle::SCHEMA)?;
    s.conn().execute_batch(crate::smelter::SCHEMA)?;
    s.conn().execute_batch(crate::federation::SCHEMA)?;
    s.conn().execute_batch(crate::e2ee::SCHEMA)?;
    s.conn().execute_batch(crate::hub::SCHEMA)?;
    s.conn().execute_batch(crate::t3code::SCHEMA)?;
    s.conn().execute_batch(crate::weld::SCHEMA)?;
    s.conn().execute_batch(crate::attachments::SCHEMA)?;
    s.conn().execute_batch(crate::avatars::SCHEMA)?;
    s.conn().execute_batch(crate::roles::SCHEMA)?;
    s.conn().execute_batch(crate::automod::SCHEMA)?;
    s.conn().execute_batch(crate::calendar::RSVP_SCHEMA)?;
    s.conn().execute_batch(crate::mail::SCHEMA)?;
    s.conn().execute_batch(crate::voice::SCHEMA)?;
    s.conn().execute_batch(crate::apps::SCHEMA)?;
    s.conn().execute_batch(crate::community::SCHEMA)?;
    s.conn().execute_batch(crate::onboarding::SCHEMA)?;
    s.conn().execute_batch(crate::dashboard::SCHEMA)?;
    crate::mail::upgrade(s)?;
    crate::desk::upgrade(s)?;
    // Columns added after the first release of the schema.
    for (table, col, ty) in [
        ("srv_hooks", "repo", "TEXT"),
        ("srv_hooks", "repo_url", "TEXT"),
        ("srv_hooks", "last_delivery_at", "INTEGER"),
        ("srv_hooks", "api_token", "TEXT"),
        ("srv_hooks", "repo_id", "TEXT"),
        ("srv_spend", "run", "TEXT"),
        ("srv_spend", "estimated", "INTEGER NOT NULL DEFAULT 0"),
        (
            "srv_sandbox_providers",
            "ai_key",
            "INTEGER NOT NULL DEFAULT 0",
        ),
    ]
    .iter()
    .chain(crate::onboarding::invites::COLUMNS)
    {
        let has: bool = s
            .conn()
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
            ))?
            .exists([col])?;
        if !has {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"))?;
        }
    }
    Ok(())
}

fn hasher() -> Argon2<'static> {
    // OWASP's argon2id recommendation: 19 MiB, 2 passes, 1 lane.
    Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        argon2::Params::new(19 * 1024, 2, 1, None).expect("valid argon2 params"),
    )
}

pub fn hash_password(pw: &str) -> Result<String> {
    ensure!(
        pw.chars().count() >= 10,
        "passwords need at least 10 characters"
    );
    ensure!(pw.len() <= 1024, "password is too long");
    let salt = SaltString::generate(&mut PhOsRng);
    Ok(hasher()
        .hash_password(pw.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

fn sha_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b64(&b)
}

pub fn account_count(s: &Store) -> Result<i64> {
    Ok(s.conn().query_row(
        "SELECT count(*) FROM srv_accounts WHERE id != 'a_furnace'",
        [],
        |r| r.get(0),
    )?)
}

pub fn create_account(
    s: &Store,
    handle: &str,
    name: &str,
    password: Option<&str>,
    admin: bool,
    agent: bool,
) -> Result<AccountInfo> {
    let handle = handle.trim().trim_start_matches('@').to_lowercase();
    ensure!(
        blastfurnace_engine::valid_handle(&handle),
        "handles are 2–40 letters, digits, '.', '_' or '-'"
    );
    ensure!(handle != BOT_HANDLE || agent, "that handle is reserved");
    ensure!(
        !crate::chat::group_handle_taken(s, &handle)?,
        "that handle is taken"
    );
    ensure!(
        s.account_by_handle(&handle)?.is_none(),
        "that handle is taken"
    );
    let name = if name.trim().is_empty() {
        handle.clone()
    } else {
        name.trim().chars().take(80).collect()
    };
    let id = if handle == BOT_HANDLE {
        "a_furnace".to_string()
    } else {
        new_id("a")
    };
    let pw = password.map(hash_password).transpose()?;
    let a = AccountInfo {
        id: id.clone(),
        handle,
        name,
        agent,
        avatar: None,
    };
    s.upsert_account(&a)?;
    s.conn().execute(
        "INSERT INTO srv_accounts(id, password, admin, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![id, pw, admin, now_ms()],
    )?;
    bump_directory(s)?;
    Ok(a)
}

pub fn set_password(s: &Store, account: &str, password: &str) -> Result<()> {
    let pw = hash_password(password)?;
    let n = s.conn().execute(
        "UPDATE srv_accounts SET password = ?2 WHERE id = ?1",
        params![account, pw],
    )?;
    ensure!(n == 1, "no such account");
    // A new password signs out every device.
    s.conn()
        .execute("DELETE FROM srv_tokens WHERE account = ?1", [account])?;
    Ok(())
}

/// The account for a handle and password, or None. Takes the same time
/// whether or not the handle exists.
pub fn check_password(s: &Store, handle: &str, password: &str) -> Result<Option<String>> {
    let row: Option<(String, Option<String>, bool)> = s
        .conn()
        .query_row(
            "SELECT a.id, s.password, s.disabled FROM accounts a JOIN srv_accounts s ON s.id = a.id WHERE a.handle = ?1",
            [handle.trim().trim_start_matches('@').to_lowercase()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    // A real hash of a throwaway password, so unknown handles cost the same.
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let dummy = DUMMY.get_or_init(|| hash_password("not-a-real-password").unwrap_or_default());
    let (id, hash, disabled) = match row {
        Some((id, Some(h), d)) => (Some(id), h, d),
        _ => (None, dummy.clone(), true),
    };
    let ok = PasswordHash::new(&hash)
        .map(|h| hasher().verify_password(password.as_bytes(), &h).is_ok())
        .unwrap_or(false);
    Ok(if ok && !disabled { id } else { None })
}

pub fn is_admin(s: &Store, account: &str) -> Result<bool> {
    Ok(s.conn()
        .query_row(
            "SELECT admin FROM srv_accounts WHERE id = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Register a device key for an account (or confirm it is already theirs).
pub fn register_device(s: &Store, account: &str, public: &str, name: &str) -> Result<String> {
    let pk = PublicDeviceKey::from_b64(public).context("bad device key")?;
    let id = pk.id();
    if let Some(d) = s.device(&id)? {
        ensure!(
            d.account == account,
            "that device key belongs to another account"
        );
        ensure!(
            !d.revoked,
            "that device was signed out for good; make a new key"
        );
        return Ok(id);
    }
    let name: String = name.chars().take(80).collect();
    s.upsert_device(&DeviceInfo {
        id: id.clone(),
        account: account.into(),
        public: pk.to_b64(),
        name,
        revoked: false,
    })?;
    bump_directory(s)?;
    Ok(id)
}

pub fn revoke_device(s: &Store, account: &str, device: &str) -> Result<()> {
    let d = s.device(device)?.context("no such device")?;
    ensure!(d.account == account, "no such device");
    s.upsert_device(&DeviceInfo { revoked: true, ..d })?;
    s.conn()
        .execute("DELETE FROM srv_tokens WHERE device = ?1", [device])?;
    bump_directory(s)?;
    Ok(())
}

pub fn issue_token(s: &Store, account: &str, device: &str) -> Result<String> {
    let t = random_token();
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_tokens(hash, account, device, created_at, last_used, expires_at) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![sha_hex(&t), account, device, now, now + TOKEN_TTL_MS],
    )?;
    Ok(t)
}

/// (account, device) for a bearer token; refreshes its expiry.
pub fn authenticate(s: &Store, token: &str) -> Result<Option<(String, String)>> {
    let h = sha_hex(token);
    let now = now_ms();
    let row: Option<(String, String, i64, i64, bool)> = s
        .conn()
        .query_row(
            "SELECT t.account, t.device, t.expires_at, t.last_used, a.disabled FROM srv_tokens t
             JOIN srv_accounts a ON a.id = t.account WHERE t.hash = ?1",
            [&h],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((account, device, expires, last_used, disabled)) = row else {
        return Ok(None);
    };
    if expires < now || disabled {
        s.conn()
            .execute("DELETE FROM srv_tokens WHERE hash = ?1", [&h])?;
        return Ok(None);
    }
    // Write at most once a minute.
    if now - last_used > 60_000 {
        s.conn().execute(
            "UPDATE srv_tokens SET last_used = ?2, expires_at = ?3 WHERE hash = ?1",
            params![h, now, now + TOKEN_TTL_MS],
        )?;
    }
    Ok(Some((account, device)))
}

pub fn drop_token(s: &Store, token: &str) -> Result<()> {
    s.conn()
        .execute("DELETE FROM srv_tokens WHERE hash = ?1", [sha_hex(token)])?;
    Ok(())
}

pub fn create_invite(s: &Store, by: &str, days: i64) -> Result<String> {
    let code = random_token();
    let now = now_ms();
    s.conn().execute(
        "INSERT INTO srv_invites(hash, created_by, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            sha_hex(&code),
            by,
            now,
            now + days.clamp(1, 30) * 86_400_000
        ],
    )?;
    Ok(code)
}

/// Append to the tamper-evident audit log: each entry's hash covers the
/// previous hash, so editing or removing an entry breaks the chain.
pub fn audit(s: &Store, actor: &str, action: &str, detail: &str) -> Result<()> {
    let prev: String = s
        .conn()
        .query_row(
            "SELECT hash FROM srv_audit ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let at = now_ms();
    let hash = hex::encode(Sha256::digest(
        format!("{prev}\n{at}\n{actor}\n{action}\n{detail}").as_bytes(),
    ));
    s.conn().execute(
        "INSERT INTO srv_audit(at, actor, action, detail, hash) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![at, actor, action, detail, hash],
    )?;
    Ok(())
}

/// Check the whole audit chain. Returns the number of entries.
pub fn verify_audit(s: &Store) -> Result<i64> {
    let mut st = s
        .conn()
        .prepare("SELECT seq, at, actor, action, detail, hash FROM srv_audit ORDER BY seq")?;
    let mut rows = st.query([])?;
    let mut prev = String::new();
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let (seq, at, actor, action, detail, hash): (i64, i64, String, String, String, String) = (
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        );
        let want = hex::encode(Sha256::digest(
            format!("{prev}\n{at}\n{actor}\n{action}\n{detail}").as_bytes(),
        ));
        ensure!(want == hash, "audit log entry {seq} was altered");
        prev = hash;
        n += 1;
    }
    Ok(n)
}

pub fn audit_tail(s: &Store, limit: i64) -> Result<Vec<serde_json::Value>> {
    let mut st = s.conn().prepare(
        "SELECT seq, at, actor, action, detail FROM srv_audit ORDER BY seq DESC LIMIT ?1",
    )?;
    let rows = st.query_map([limit], |r| {
        Ok(serde_json::json!({"seq": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "actor": r.get::<_, String>(2)?,
                               "action": r.get::<_, String>(3)?, "detail": r.get::<_, String>(4)?}))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A counter clients watch to know when to fetch the directory again.
pub fn directory_version(s: &Store) -> Result<i64> {
    Ok(s.meta_get("directory_version")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

pub(crate) fn bump_directory(s: &Store) -> Result<()> {
    let v = directory_version(s)? + 1;
    s.meta_set("directory_version", &v.to_string())
}

/// The server's own agent account, which signs events from integrations.
pub struct Bot {
    pub account: String,
    pub key: DeviceKey,
}

pub fn bot(s: &Store) -> Result<Bot> {
    let key = match s.meta_get("bot_key")? {
        Some(k) => DeviceKey::from_secret_bytes(&blastfurnace_proto::unb64(&k)?)?,
        None => {
            let k = DeviceKey::generate();
            s.meta_set("bot_key", &b64(&k.to_secret_bytes()))?;
            k
        }
    };
    if s.account("a_furnace")?.is_none() {
        create_account(s, BOT_HANDLE, "Furnace", None, false, true)?;
    }
    // The engine lets this account, alone of the agents, make commissions
    // for groups it brings in (T3 Code's).
    s.meta_set(blastfurnace_engine::INTEGRATION_KEY, "a_furnace")?;
    register_device(s, "a_furnace", &key.public().to_b64(), "server")?;
    Ok(Bot {
        account: "a_furnace".into(),
        key,
    })
}
