// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Outside agents (feature `agents.outside`): agents that live on other
//! platforms (Grok Bot, an MCP client, a webhook, a mail address) joined
//! to a space as one of its agents.
//!
//! Each is a bot app ([`crate::apps`]) made for it: an account and device
//! of its own, a token it uses for the REST API and MCP (scopes `read` and
//! `post`), and `mention` events. When someone in the space mentions it,
//! the server wakes it: a signed webhook (`wake.url`), or for `mcp` and
//! `email` agents a waiting interaction it picks up by polling. What it
//! writes back shows as comments by it.
//!
//! A platform whose webhooks ask for a key of their own (Grok Bot's
//! routines do: `Authorization: Bearer`) gives it as `wake.key`. It is kept
//! in the server's encrypted database, sent only to `wake.url`, and never
//! answered: rows say only `wake.has_key`.
//!
//! A space admin connects one; it waits for a server admin's approval
//! where the server asks for that for bot apps. Joining the space is the
//! admin's client's part (it signs the agent in, then installs the app,
//! as `app_install` does); `joined` says whether that has happened. Its row says how it is doing: `waiting_approval`, `ready`,
//! `waiting_reply` (woken, not answered yet) or `failing` (the last wake
//! failed or ran out of time, with the error in plain words).

use crate::{apps, auth, blocking, db, ApiResult, Shared};
use anyhow::{ensure, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use blastfurnace_engine::Store;
use blastfurnace_proto::now_ms;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS srv_outside_agents(
    app TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    platform TEXT NOT NULL,
    wake TEXT NOT NULL,
    address TEXT,
    connected_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    wake_key TEXT
);
CREATE INDEX IF NOT EXISTS srv_outside_agents_space ON srv_outside_agents(space);
"#;

/// Adds what tables made before wake keys lack.
pub(crate) fn upgrade(s: &Store) -> Result<()> {
    let has: i64 = s.conn().query_row(
        "SELECT count(*) FROM pragma_table_info('srv_outside_agents') WHERE name = 'wake_key'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        s.conn()
            .execute_batch("ALTER TABLE srv_outside_agents ADD COLUMN wake_key TEXT")?;
    }
    Ok(())
}

/// The key an outside agent's webhook asks for, if it has one.
pub(crate) fn wake_key(s: &Store, app: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT wake_key FROM srv_outside_agents WHERE app = ?1",
            [app],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// The space an app was connected to as an outside agent.
pub(crate) fn space_of(s: &Store, app: &str) -> Result<Option<String>> {
    Ok(s.conn()
        .query_row(
            "SELECT space FROM srv_outside_agents WHERE app = ?1",
            [app],
            |r| r.get(0),
        )
        .optional()?)
}

/// Whether an app's webhook is told of cancelled mentions. Every call to a
/// Grok Bot routine's webhook starts a run, so there one would only wake it
/// again.
pub(crate) fn hears_cancels(s: &Store, app: &str) -> Result<bool> {
    let platform: Option<String> = s
        .conn()
        .query_row(
            "SELECT platform FROM srv_outside_agents WHERE app = ?1",
            [app],
            |r| r.get(0),
        )
        .optional()?;
    Ok(platform.as_deref() != Some("grokbot"))
}

/// Takes `key` out of `wake`, checked: the key itself, or the whole
/// `Authorization: Bearer …` header it is often copied as.
fn take_key(wake: &mut Value) -> Result<Option<String>> {
    let Some(v) = wake.as_object_mut().and_then(|o| o.remove("key")) else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let mut k = v.as_str().context("invalid: wake.key is text")?.trim();
    for p in ["authorization:", "bearer "] {
        if k.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)) {
            k = k[p.len()..].trim_start();
        }
    }
    ensure!(
        !k.is_empty() && k.len() <= 1000 && k.bytes().all(|b| b.is_ascii_graphic()),
        "invalid: wake.key is the webhook's key, up to 1000 characters with no spaces"
    );
    let url = wake["url"].as_str().unwrap_or("");
    ensure!(
        url.starts_with("https://")
            || (cfg!(debug_assertions) && url.starts_with("http://127.0.0.1:")),
        "invalid: wake.key goes with an https wake.url"
    );
    Ok(Some(k.to_string()))
}

/// The platforms an outside agent may be on.
pub const PLATFORMS: &[&str] = &["grokbot", "mcp", "webhook", "email", "other"];

fn space_admin(s: &Store, space: &str, actor: &str) -> Result<()> {
    ensure!(
        matches!(s.role(space, actor)?.as_deref(), Some("admin" | "owner")),
        "forbidden: only the space's admins connect outside agents"
    );
    Ok(())
}

/// `{url}` wakes by webhook; anything else by polling.
fn delivery_of(s: &Store, wake: &Value) -> Result<Value> {
    Ok(match wake["url"].as_str() {
        Some(u) => {
            apps::check_outbound_url(s, u)?;
            json!({"mode": "webhook", "url": u})
        }
        None => json!({"mode": "poll"}),
    })
}

fn manifest(name: &str, handle: &str, platform: &str, delivery: Value) -> Value {
    json!({
        "name": name,
        "handle": handle,
        "description": format!("Outside agent on {platform}"),
        "delivery": delivery,
        "scopes": ["read", "post"],
        "commands": [],
        "events": ["mention"],
    })
}

/// `outside_agent_add`: makes the agent's app, joins it to the space when
/// it is approved, and answers its token and webhook secret, once.
pub fn add(srv: &crate::Server, s: &Store, actor: &str, device: &str, b: &Value) -> Result<Value> {
    let space = b["space"].as_str().context("invalid: space is required")?;
    space_admin(s, space, actor)?;
    let platform = b["platform"].as_str().unwrap_or("other");
    ensure!(
        PLATFORMS.contains(&platform),
        "invalid: platform is one of {}",
        PLATFORMS.join(", ")
    );
    let name = b["name"].as_str().map(str::trim).unwrap_or("");
    ensure!(
        !name.is_empty() && name.chars().count() <= 80,
        "invalid: name is 1 to 80 characters"
    );
    let handle = match b["handle"].as_str() {
        Some(h) => h.trim_start_matches('@').to_string(),
        None => name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
            .trim_matches('_')
            .to_string(),
    };
    let mut wake = b.get("wake").cloned().unwrap_or(json!({}));
    let key = take_key(&mut wake)?;
    let address = wake["address"].as_str().map(str::trim).map(str::to_string);
    if platform == "email" {
        let a = address.as_deref().unwrap_or("");
        ensure!(
            crate::desk::valid_email(a),
            "invalid: an email agent needs wake.address"
        );
    }
    if platform == "webhook" {
        ensure!(
            wake["url"].is_string(),
            "invalid: a webhook agent needs wake.url"
        );
    }
    let delivery = delivery_of(s, &wake)?;
    let made = apps::create(
        srv,
        s,
        actor,
        device,
        &json!({"manifest": manifest(name, &handle, platform, delivery)}),
    )?;
    let app = made["app"]["id"].as_str().context("no app id")?.to_string();
    s.conn().execute(
        "INSERT INTO srv_outside_agents(app, space, platform, wake, address, connected_by, created_at, wake_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![app, space, platform, wake.to_string(), address, actor, now_ms(), key],
    )?;
    db::audit(
        s,
        actor,
        "outside_agent_add",
        &format!("{app} {platform} in {space}"),
    )?;
    let mut out = row(s, &app)?;
    out["token"] = made["token"].clone();
    out["secret"] = made["secret"].clone();
    Ok(out)
}

/// One agent's row, with how it is doing.
fn row(s: &Store, app: &str) -> Result<Value> {
    type R = (
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
    );
    let (space, platform, address, wake, by, handle, name, state, created, account): R = s.conn().query_row(
        "SELECT o.space, o.platform, o.address, o.wake, o.connected_by, a.handle, a.name, a.state, o.created_at, a.account
         FROM srv_outside_agents o JOIN srv_apps a ON a.id = o.app WHERE o.app = ?1",
        [app],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        },
    )?;
    let last: Option<(String, Option<String>, i64)> = s
        .conn()
        .query_row(
            "SELECT state, error, coalesce(finished_at, dispatched_at, created_at) FROM srv_app_invocations
             WHERE app = ?1 ORDER BY created_at DESC LIMIT 1",
            [app],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (status, status_at, error) = match (state.as_str(), &last) {
        ("pending", _) => ("waiting_approval", created, None),
        (_, Some((st, err, at))) if st == "failed" || st == "expired" => (
            "failing",
            *at,
            Some(
                err.clone()
                    .unwrap_or_else(|| "it didn't answer in time".into()),
            ),
        ),
        (_, Some((st, _, at))) if matches!(st.as_str(), "new" | "queued" | "running") => {
            ("waiting_reply", *at, None)
        }
        (_, Some((_, _, at))) => ("ready", *at, None),
        (_, None) => ("ready", created, None),
    };
    let person = |id: &str| -> Value {
        s.person(id)
            .map(|p| json!({"id": p.id, "handle": p.handle, "name": p.name}))
            .unwrap_or(Value::Null)
    };
    let joined: bool = s
        .conn()
        .query_row(
            "SELECT 1 FROM srv_app_installs WHERE app = ?1 AND space = ?2",
            params![app, space],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    let wake: Value = serde_json::from_str(&wake).unwrap_or(json!({}));
    // The URL is the agent's own; the secret is never shown again.
    let wake_out = match wake["url"].as_str() {
        Some(u) => json!({"kind": "webhook", "url": u, "has_key": wake_key(s, app)?.is_some()}),
        None if platform == "email" => json!({"kind": "email"}),
        None => json!({"kind": "poll"}),
    };
    Ok(json!({
        "id": app,
        "member": account,
        "handle": handle,
        "name": name,
        "space": space,
        "platform": platform,
        "status": status,
        "joined": joined,
        "status_at": status_at,
        "error": error,
        "connected_by": person(&by),
        "address": address,
        "wake": wake_out,
    }))
}

/// `outside_agents {space}`: the space's outside agents (people in it).
pub fn list(s: &Store, actor: &str, space: &str) -> Result<Value> {
    s.role(space, actor)?.context("not found: no such space")?;
    let apps: Vec<String> = {
        let mut q = s
            .conn()
            .prepare("SELECT app FROM srv_outside_agents WHERE space = ?1 ORDER BY created_at")?;
        let rows = q
            .query_map([space], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    let mut out = vec![];
    for a in apps {
        out.push(row(s, &a)?);
    }
    Ok(json!(out))
}

fn owned(s: &Store, actor: &str, app: &str) -> Result<String> {
    let space: String = s
        .conn()
        .query_row(
            "SELECT space FROM srv_outside_agents WHERE app = ?1",
            [app],
            |r| r.get(0),
        )
        .optional()?
        .context("not found: no such outside agent")?;
    space_admin(s, &space, actor)?;
    Ok(space)
}

/// `outside_agent_update {agent, rotate_token?, wake?}`. A `wake` with the
/// same `url` and no `key` keeps the key it has; another `url` drops it, so
/// a key never goes to an address it wasn't given for. `key: null` takes it
/// away.
pub fn update(srv: &crate::Server, s: &Store, actor: &str, app: &str, b: &Value) -> Result<Value> {
    owned(s, actor, app)?;
    let mut out = json!({});
    if let Some(wake) = b.get("wake") {
        let mut wake = wake.clone();
        let kept = wake.get("key").is_none();
        let key = take_key(&mut wake)?;
        let old: String = s.conn().query_row(
            "SELECT wake FROM srv_outside_agents WHERE app = ?1",
            [app],
            |r| r.get(0),
        )?;
        let old: Value = serde_json::from_str(&old).unwrap_or(json!({}));
        let same = wake["url"].is_string() && wake["url"] == old["url"];
        let key = if kept && same { wake_key(s, app)? } else { key };
        let (name, handle, platform): (String, String, String) = s.conn().query_row(
            "SELECT a.name, a.handle, o.platform FROM srv_apps a JOIN srv_outside_agents o ON o.app = a.id
             WHERE a.id = ?1",
            [app],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let delivery = delivery_of(s, &wake)?;
        apps::update(
            srv,
            s,
            Some(actor),
            app,
            &json!({"manifest": manifest(&name, &handle, &platform, delivery)}),
        )?;
        s.conn().execute(
            "UPDATE srv_outside_agents SET wake = ?2, address = coalesce(?3, address), wake_key = ?4 WHERE app = ?1",
            params![app, wake.to_string(), wake["address"].as_str(), key],
        )?;
    }
    if b["rotate_token"].as_bool().unwrap_or(false) {
        let r = apps::rotate(s, actor, app)?;
        // An outside agent's old token stops at once: it is rotated when
        // it may have leaked, and the agent is given the new one.
        s.conn().execute(
            "UPDATE srv_apps SET prev_token_hash = NULL, prev_until = NULL WHERE id = ?1",
            [app],
        )?;
        out["token"] = r["token"].clone();
        out["secret"] = r["secret"].clone();
    }
    db::audit(s, actor, "outside_agent_update", app)?;
    let mut row = row(s, app)?;
    for k in ["token", "secret"] {
        if !out[k].is_null() {
            row[k] = out[k].clone();
        }
    }
    Ok(row)
}

#[derive(Deserialize)]
struct SpaceQ {
    space: String,
}

async fn r_list(State(srv): State<Shared>, h: HeaderMap, Query(q): Query<SpaceQ>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    Ok(Json(
        blocking(move || srv.with_store(|s| list(s, &a.account, &q.space))).await?,
    ))
}

async fn r_add(State(srv): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| add(&s2, s, &a.account, &a.device, &b))).await?,
    ))
}

async fn r_update(
    State(srv): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    Ok(Json(
        blocking(move || s2.with_store(|s| update(&s2, s, &a.account, &id, &b))).await?,
    ))
}

/// `outside_agent_remove {agent}`: the agent leaves and its app is gone.
async fn r_remove(State(srv): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let a = auth(&srv, &h).await?;
    let s2 = srv.clone();
    blocking(move || {
        let (spaces, client) = s2.with_store(|s| {
            owned(s, &a.account, &id)?;
            // The app's maker deletes it; a space admin who isn't removes
            // it on their behalf.
            let maker: String =
                s.conn()
                    .query_row("SELECT owner FROM srv_apps WHERE id = ?1", [&id], |r| {
                        r.get(0)
                    })?;
            let r = apps::delete(&s2, s, &maker, &id)?;
            s.conn()
                .execute("DELETE FROM srv_outside_agents WHERE app = ?1", [&id])?;
            db::audit(s, &a.account, "outside_agent_remove", &id)?;
            Ok(r)
        })?;
        let _ = client.call(&json!({"action": "sync"}));
        for sp in spaces {
            let _ = client.call(&json!({"action": "leave", "space": sp}));
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/v1/outside-agents", get(r_list).post(r_add))
        .route(
            "/v1/outside-agents/{id}",
            axum::routing::put(r_update).delete(r_remove),
        )
}
